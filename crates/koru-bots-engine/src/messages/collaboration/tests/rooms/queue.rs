// SPDX-License-Identifier: MPL-2.0
use super::*;
use crate::person::Query;
use koru_ai_core::bots::queue::*;

fn rows(f: &mut Fixture) -> Rows {
    serde_json::from_value(
        f.action(Command::Read {
            query: Query::Waiting(Waiting {
                workspace: f.workspace,
                filter: None,
                cursor: None,
            }),
        })
        .unwrap(),
    )
    .unwrap()
}

fn marked(f: &mut Fixture, bot: Option<Uuid>) -> Vec<Mark> {
    let page: MarksPage = serde_json::from_value(
        f.action(Command::Read {
            query: Query::Marks(Marks {
                workspace: f.workspace,
                groups: vec![bot],
                cursor: None,
            }),
        })
        .unwrap(),
    )
    .unwrap();
    page.marks.into_iter().map(|m| m.mark).collect()
}

fn check(f: &mut Fixture, thread: Uuid, bot: Option<Uuid>, card: CardId) {
    let summary = rows(f);
    let total = summary.total.to_answer;
    assert_eq!(
        summary
            .groups
            .iter()
            .map(|g| g.count.to_answer)
            .sum::<u64>(),
        total
    );
    assert_eq!(
        summary
            .listed
            .iter()
            .map(|g| g.count.to_answer)
            .sum::<u64>(),
        total
    );
    assert_eq!(summary.rows.len() as u64, total);
    let listed = summary
        .listed
        .iter()
        .find(|l| match card {
            CardId::Pause { .. } => l.room == Some(thread) && l.bot.is_none(),
            _ => l.bot == bot && l.room.is_none(),
        })
        .unwrap();
    assert_eq!(listed.count.to_answer, 1);
    assert_eq!(
        summary
            .rows
            .iter()
            .filter(|r| r.first.order.id == card && r.first.bot == bot)
            .count(),
        1
    );
    assert!(marked(f, bot).contains(&Mark::Card(card)));
    let req = WaitingCards {
        workspace: f.workspace,
        filter: None,
        cursor: None,
        start: Some(card),
    };
    let page: Cards<crate::routines::review::Item> = serde_json::from_value(
        f.action(Command::Read {
            query: Query::WaitingCards(req),
        })
        .unwrap(),
    )
    .unwrap();
    assert_eq!(page.cards[0].address.order.id, card);
    assert_eq!(page.cards[0].address.thread, thread);
    let owner = std::mem::replace(&mut f.person.owner, "foreign".into());
    assert_eq!(rows(f).total, Count::default());
    assert!(marked(f, None).is_empty());
    if bot.is_some() {
        assert_eq!(
            f.action(Command::Read {
                query: Query::Marks(Marks {
                    workspace: f.workspace,
                    groups: vec![bot],
                    cursor: None
                })
            })
            .err(),
            Some(Error::NotAllowed)
        );
    }
    assert_eq!(
        f.action(Command::Read {
            query: Query::WaitingCards(req)
        })
        .err(),
        Some(Error::NotAllowed)
    );
    if matches!(card, CardId::Pause { .. }) {
        assert_eq!(
            f.action(Command::Read {
                query: Query::Waiting(Waiting {
                    workspace: f.workspace,
                    filter: Some(Filter::Room(thread)),
                    cursor: None
                })
            })
            .err(),
            Some(Error::NotAllowed)
        );
    }
    f.person.owner = owner;
}

#[test]
fn approval_between_bots_visible_to_owner_who_never_joined() {
    let mut f = Fixture::new(2);
    let (a, b) = (f.bots[0], f.bots[1]);
    f.send("Start".into());
    let d = f.claim(a.0, a.1);
    let (_, sent) = f.ask(&d, a, b.0);
    let side = serde_json::from_value(sent["thread"].clone()).unwrap();
    f.publish(&d);
    let work = f.claim(b.0, side);
    let key = Uuid::new_v4();
    let c = &f.db.connection;
    assert_eq!(
        c.query_row(
            "SELECT count(*) FROM participants WHERE thread=?1 AND kind='person'",
            [side.to_string()],
            |r| r.get::<_, usize>(0)
        )
        .unwrap(),
        0
    );
    c.execute(
        "UPDATE turns SET state='needs_you' WHERE id=?1",
        [work.turn.id.to_string()],
    )
    .unwrap();
    c.execute(
        "INSERT INTO questions(id,turn,prompt,state) VALUES(?1,?2,?3,'open')",
        params![
            key.to_string(),
            work.turn.id.to_string(),
            serde_json::to_vec(&json!({"kind":"approval","summary":"Proceed?", "choices":[]}))
                .unwrap()
        ],
    )
    .unwrap();
    check(&mut f, side, Some(b.0), CardId::Question(key));
    for count in [1, 0] {
        assert_eq!(
            f.db.connection
                .execute(
                    "UPDATE questions SET state='answered' WHERE id=?1 AND state='open'",
                    [key.to_string()]
                )
                .unwrap(),
            count
        );
        assert_eq!(rows(&mut f).total, Count::default());
        assert!(!marked(&mut f, Some(b.0)).contains(&Mark::Card(CardId::Question(key))));
    }
}

fn paused(lead: bool, archived: bool) {
    let mut f = Fixture::new(3);
    let (a, b, c) = (f.bots[0], f.bots[1], f.bots[2]);
    let thread = f.submit(f.assignment(2));
    let (worker, secret) = f.session(thread, a.0);
    let session = f.db.session_head(worker, thread).unwrap().unwrap();
    let d =
        f.db.claim_session_messages(worker, session, Resume::Rebuilt, 65536, 3)
            .unwrap()
            .unwrap();
    f.db.delivery_accepted(d.turn, d.id).unwrap();
    for _ in 0..3 {
        f.invoke(
            worker,
            &secret,
            "handoff_in_room",
            &json!({"request_id":Uuid::new_v4(),"to":b.0,"body":"Review"}),
        )
        .unwrap();
    }
    f.publish(&d);
    // Shorten the budget to exercise two successive real pauses.
    f.db.connection
        .execute(
            "UPDATE room_floor SET hop_limit=1 WHERE thread=?1",
            [thread.to_string()],
        )
        .unwrap();
    let d = f.claim(b.0, thread);
    if !lead {
        f.db.connection
            .execute(
                "UPDATE room_floor SET lead_bot=NULL WHERE thread=?1",
                [thread.to_string()],
            )
            .unwrap();
    }
    let newer = if archived { b } else { a };
    let late = Uuid::new_v4();
    f.db.connection
        .execute(
            "INSERT INTO turns(id,thread,bot,grant,state,generation,details,created_at_ms)
        VALUES(?1,?2,?3,x'7b7d','needs_you',1,?4,100)",
            params![
                late.to_string(),
                newer.1.to_string(),
                newer.0.to_string(),
                serde_json::to_vec(&json!({"setup_failure":"provider"})).unwrap()
            ],
        )
        .unwrap();
    if archived {
        f.db.connection
            .execute(
                "UPDATE bots SET lifecycle='archived' WHERE id=?1",
                [a.0.to_string()],
            )
            .unwrap();
    }
    let group = (lead && !archived).then_some(a.0);
    assert_eq!(rows(&mut f).total.to_answer, 1);
    let old = marked(&mut f, group);
    f.publish(&d);
    let target = crate::messages::room::pause_target(&f.db.connection, thread)
        .unwrap()
        .unwrap();
    let key = CardId::Pause { thread, target };
    assert!(!old.contains(&Mark::Card(key)));
    assert_eq!(rows(&mut f).total.to_answer, 2);
    check(&mut f, thread, group, key);
    if archived {
        f.action(Command::ContinueRoom {
            id: Uuid::new_v4(),
            thread,
            target,
        })
        .unwrap();
        assert!(!marked(&mut f, None).contains(&Mark::Card(key)));
        assert_eq!(rows(&mut f).total.to_answer, 1);
        return;
    }
    f.action(Command::SetRoomLead {
        id: Uuid::new_v4(),
        thread,
        bot: b.0,
    })
    .unwrap();
    f.action(Command::AddParticipant {
        id: Uuid::new_v4(),
        thread,
        bot: c.0,
    })
    .unwrap();
    assert!(!marked(&mut f, group).contains(&Mark::Card(key)));
    check(&mut f, thread, Some(b.0), key);
    {
        use koru_ai_core::bots::threads as model;
        let raw = f
            .action(Command::Read {
                query: Query::WorkspaceThreads(model::Threads {
                    workspace: f.workspace,
                    tab: model::Tab::All,
                    search: String::new(),
                    cursor: None,
                }),
            })
            .unwrap();
        let page: model::Page = serde_json::from_value(raw).unwrap();
        let room = page
            .items
            .iter()
            .filter(|r| r.thread == thread)
            .collect::<Vec<_>>();
        assert_eq!(room.len(), 1);
        assert!(room[0].room);
        assert_eq!(room[0].state, model::State::NeedsYou);
        let cards = rows(&mut f);
        for row in &page.items {
            assert_eq!(
                row.state == model::State::NeedsYou,
                cards.rows.iter().any(|c| c.first.thread == row.thread)
            );
        }
        for bot in [a.0, b.0, c.0] {
            let raw = f
                .action(Command::Read {
                    query: Query::RankedConversations {
                        bot,
                        limit: 50,
                        view: model::View {
                            workspace: f.workspace,
                            filter: model::Filter::Assigned,
                            search: String::new(),
                            cursor: None,
                        },
                    },
                })
                .unwrap();
            let list: crate::person::RankedConversations = serde_json::from_value(raw).unwrap();
            assert_eq!(list.view.total, 1);
            assert_eq!(list.items[0].1.thread, thread);
            assert_eq!(list.items[0].1.state, model::State::NeedsYou);
            assert!(list.items[0].1.origin.is_some());
        }
    }
    f.action(Command::ContinueRoom {
        id: Uuid::new_v4(),
        thread,
        target,
    })
    .unwrap();
    assert!(!marked(&mut f, Some(b.0)).contains(&Mark::Card(key)));
    assert_eq!(rows(&mut f).total.to_answer, 1);
    assert_eq!(
        f.action(Command::ContinueRoom {
            id: Uuid::new_v4(),
            thread,
            target
        })
        .err(),
        Some(Error::StaleTurn)
    );
    let d = f.claim(b.0, thread);
    f.publish(&d);
    let later = crate::messages::room::pause_target(&f.db.connection, thread)
        .unwrap()
        .unwrap();
    assert_ne!(target, later);
    check(
        &mut f,
        thread,
        Some(b.0),
        CardId::Pause {
            thread,
            target: later,
        },
    );
}

#[test]
fn pause_under_lead() {
    paused(true, false)
}
#[test]
fn pause_without_lead() {
    paused(false, false)
}
#[test]
fn pause_with_archived_lead_and_another_member_waiting() {
    paused(true, true)
}
