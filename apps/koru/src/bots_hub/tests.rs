// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn independently_advertised_queue_features_are_part_of_the_clock() {
    let boot = Uuid::new_v4().to_string();
    let queue = koru_api_client::QUEUE_CAPABILITY.to_owned();
    let old = Clock::decode(Some(&boot), Some(1), std::slice::from_ref(&queue)).unwrap();
    assert_eq!(old.features, Features::default());
    let rooms = Clock::decode(
        Some(&boot),
        Some(1),
        &[
            queue.clone(),
            koru_api_client::CREATE_ROOM_CAPABILITY.into(),
        ],
    )
    .unwrap();
    assert_ne!(old, rooms);
    assert_eq!(
        rooms.features,
        Features {
            create_room: true,
            ..Default::default()
        }
    );
    let importance = Clock::decode(
        Some(&boot),
        Some(1),
        &[
            queue.clone(),
            koru_ai_core::bots::IMPORTANCE_CAPABILITY.into(),
        ],
    )
    .unwrap();
    assert!(importance.features.importance && !importance.features.history);
    let history = Clock::decode(
        Some(&boot),
        Some(1),
        &[queue, koru_ai_core::bots::HISTORY_CAPABILITY.into()],
    )
    .unwrap();
    assert!(history.features.history && !history.features.importance);
    assert_ne!(importance, history);
}
use queue::*;

const A: Option<Uuid> = Some(Uuid::from_u128(1));
const B: Option<Uuid> = Some(Uuid::from_u128(2));

fn result(n: usize) -> GroupMark {
    GroupMark {
        bot: A,
        mark: Mark::Card(CardId::Result(Uuid::from_u128(n as u128))),
    }
}

fn pause(bot: Option<Uuid>, handover: u128) -> GroupMark {
    GroupMark {
        bot,
        mark: Mark::Card(CardId::Pause {
            thread: Uuid::from_u128(100),
            target: Uuid::from_u128(handover),
        }),
    }
}

fn reply(thread: u128, position: u64) -> GroupMark {
    GroupMark {
        bot: A,
        mark: Mark::Reply {
            thread: Uuid::from_u128(thread),
            position,
        },
    }
}

/// Model the wire boundary with the same digest format as the service.
struct Service {
    clock: Clock,
    room: Option<koru_ai_core::bots::references::RoomThread>,
    problem: Option<Problem>,
    marks: Vec<GroupMark>,
    at_ms: i64,
    level: Level,
    signals: usize,
    summaries: Vec<Scope>,
    requests: Vec<Marks>,
    reverse: bool,
    failures: usize,
    cut: bool,
    duplicate: bool,
    late: Option<Stamp>,
    during: Option<Box<dyn FnOnce(&mut Service)>>,
}

impl Service {
    fn stamp(&self) -> Stamp {
        self.clock.stamp.unwrap()
    }

    fn advance(&mut self) {
        self.clock.stamp.as_mut().unwrap().assign_summary_rev += 1;
    }

    fn restart(&mut self, rev: u64) {
        self.clock.stamp = Some(Stamp {
            membership: None,
            engine_boot: Uuid::new_v4(),
            assign_summary_rev: rev,
        });
    }

    fn rows(&self) -> Rows {
        let mut total = Count::default();
        let groups = [None, A, B].map(|bot| {
            let group = marks::summarize(
                bot,
                self.marks.iter().filter(|m| m.bot == bot).map(|m| m.mark),
            );
            total.to_answer += group.count.to_answer;
            total.to_read += group.count.to_read;
            group
        });
        let rows: Vec<_> = self
            .marks
            .iter()
            .filter_map(|entry| {
                let Mark::Card(id) = entry.mark else {
                    return None;
                };
                Some(Row {
                    first: Address {
                        order: Order {
                            level: self.level,
                            to_read: true,
                            at_ms: self.at_ms,
                            id,
                        },
                        bot: entry.bot,
                        thread: Uuid::nil(),
                        room: false,
                        routine: None,
                        result_sequence: None,
                    },
                    count: 1,
                    title: String::new(),
                    preview: String::new(),
                })
            })
            .take(200)
            .collect();
        let stamp = self.stamp();
        let next = (total.to_read > 200).then(|| Cursor {
            stamp,
            after: rows.last().unwrap().first.order,
        });
        Rows {
            stamp,
            rows,
            total,
            groups: groups.into(),
            next,
            listed: vec![],
            routines: vec![],
        }
    }
}

impl Reader for Service {
    fn signal(&mut self) -> Result<Clock, Problem> {
        self.signals += 1;
        self.problem.map_or(Ok(self.clock), Err)
    }

    fn summary(
        &mut self,
        scope: Scope,
        clock: Clock,
        directory: bool,
    ) -> Result<Snapshot, Problem> {
        self.summaries.push(scope);
        self.marks.sort_unstable();
        Ok(Snapshot {
            progress: directory.then(|| koru_ai_core::bots::threads::Page {
                stamp: self.stamp(),
                selection: Uuid::nil(),
                total: 0,
                in_progress: 0,
                items: vec![],
                next: None,
            }),
            room_replies: vec![],
            rooms: self.room.clone().into_iter().collect(),
            features: clock.features,
            bots: Vec::new(),
            creations: Listing::all(Vec::new()),
            activity: BotActivityPage {
                entries: vec![],
                rooms: vec![],
                truncated: false,
                next_cursor: None,
            },
            waiting: clock.supports_queue.then(|| self.rows()),
        })
    }

    fn marks(&mut self, ask: Marks) -> Result<MarksPage, Problem> {
        self.requests.push(ask.clone());
        if self.failures > 0 {
            self.failures -= 1;
            return Err(Problem::Offline);
        }
        let mut items = self.marks.iter().copied().filter(|m| {
            ask.groups.contains(&m.bot) && ask.cursor.is_none_or(|cursor| *m > cursor.after)
        });
        let mut marks: Vec<_> = items.by_ref().take(4096).collect();
        let continued = items.next().is_some();
        if self.duplicate && ask.cursor.is_none() {
            marks[1] = marks[0];
        }
        if self.reverse {
            assert!(!continued);
            marks.reverse();
        }
        let stamp = if ask.cursor.is_some() {
            self.late.take().unwrap_or_else(|| self.stamp())
        } else {
            self.stamp()
        };
        let next = (continued && !self.cut).then(|| MarksCursor {
            stamp,
            after: *marks.last().unwrap(),
        });
        if let Some(during) = self.during.take() {
            during(self);
        }
        Ok(MarksPage { stamp, marks, next })
    }
}

struct Fixture {
    scope: Scope,
    service: Service,
    hub: BotsHub,
    tx: mpsc::Sender<Command>,
    rx: mpsc::Receiver<Command>,
}

impl Fixture {
    fn new(n: usize) -> Self {
        let (tx, rx) = mpsc::channel();
        let scope = Scope {
            owner: 0,
            profile: Uuid::new_v4(),
            workspace: WorkspaceId::new(),
        };
        let mut service = Service {
            room: None,
            clock: Clock {
                features: Default::default(),
                stamp: None,
                supports_queue: true,
                supports_threads: true,
            },
            problem: None,
            signals: 0,
            summaries: vec![],
            requests: vec![],
            at_ms: 1000,
            level: Level::Normal,
            marks: (1..=n).map(result).collect(),
            reverse: false,
            failures: 0,
            cut: false,
            duplicate: false,
            late: None,
            during: None,
        };
        service.restart(17);
        Self {
            tx,
            rx,
            scope,
            hub: BotsHub::default(),
            service,
        }
    }

    fn join(&self, scope: Scope, interest: Interest) -> Listener {
        Listener::join(self.tx.clone(), scope, interest).unwrap()
    }

    fn list(&self) -> Listener {
        self.join(self.scope, Interest::List)
    }

    fn step(&mut self) {
        for command in self.rx.try_iter() {
            self.hub.command(command);
        }
        self.hub.tick(&mut self.service);
    }

    fn changed(&mut self) {
        self.service.advance();
        self.step();
    }

    fn book(&self) -> &Book {
        &self.hub.visits[&self.scope].book
    }

    fn shown(&self) -> &Rows {
        self.hub.visits[&self.scope]
            .snapshot
            .as_ref()
            .unwrap()
            .waiting
            .as_ref()
            .unwrap()
    }

    fn hide(&self, listener: &Listener, bot: Option<Uuid>) {
        listener.hide(Groups::One(bot), self.shown());
    }

    fn watching(&mut self) -> Listener {
        let listener = self.list();
        self.step();
        self.hide(&listener, A);
        self.step();
        assert!(!woke(&listener));
        assert_eq!(self.book().held(), Some(self.service.marks.len()));
        listener
    }
}

#[test]
fn progress_page_is_shared_only_while_an_open_directory_asks_for_it() {
    let mut f = Fixture::new(0);
    let clock = f.join(f.scope, Interest::Clock);
    f.step();
    assert!(clock.take().unwrap().snapshot.is_none());
    assert!(f.service.summaries.is_empty());
    let pill = f.list();
    f.step();
    assert!(pill.take().unwrap().snapshot.unwrap().progress.is_none());
    let a = f.join(f.scope, Interest::Directory);
    let b = f.join(f.scope, Interest::Directory);
    f.step();
    let first = a.take().unwrap().snapshot.unwrap();
    assert!(Arc::ptr_eq(&first, &b.take().unwrap().snapshot.unwrap()));
    assert_eq!(first.progress.as_ref().unwrap().stamp, f.service.stamp());
    let reads = f.service.summaries.len();
    f.step();
    f.step();
    assert_eq!(f.service.summaries.len(), reads);
    drop((a, b));
    f.changed();
    assert!(pill.take().unwrap().snapshot.unwrap().progress.is_none());
    drop(pill);
    f.changed();
    assert_eq!(f.service.summaries.len(), reads + 1);
    f.service.clock.supports_threads = false;
    let old = f.join(f.scope, Interest::Directory);
    f.changed();
    assert!(old.take().unwrap().snapshot.unwrap().progress.is_none());
}
fn woke(listener: &Listener) -> bool {
    let wake = listener.take().is_some_and(|u| u.wake.is_some());
    assert!(listener.take().is_none());
    wake
}

#[test]
fn a_room_without_activity_appears_on_both_open_lists_and_a_downgrade_retires_creation() {
    use koru_ai_core::bots::references::{ReferenceParticipant, RoomInfo, RoomThread};
    let mut f = Fixture::new(0);
    f.service.clock.features.create_room = true;
    let a = f.list();
    let b = f.list();
    f.step();
    for listener in [&a, &b] {
        let s = listener.take().unwrap().snapshot.unwrap();
        assert!(s.features.create_room && s.rooms.is_empty());
    }
    let thread = Uuid::new_v4();
    f.service.room = Some(RoomThread {
        thread,
        bot: B,
        settings_revision: Some(1),
        title: "Review".into(),
        revision: 1,
        lifecycle: "active".into(),
        held_by: None,
        updated_at_ms: 1,
        room: RoomInfo {
            workspace_id: f.scope.workspace.as_uuid(),
            lead_bot: B,
            last_active_bot: None,
            hop_count: 0,
            hop_limit: 4,
            paused_reason: None,
            pause_target: None,
            queue_target: None,
            participants: [B.unwrap(), A.unwrap()]
                .into_iter()
                .map(|bot_id| ReferenceParticipant {
                    bot_id,
                    name: "Bot".into(),
                    avatar: None,
                    active: true,
                    deleted: false,
                })
                .collect(),
        },
    });
    f.changed();
    let snapshot = a.take().unwrap().snapshot.unwrap();
    assert!(Arc::ptr_eq(&snapshot, &b.take().unwrap().snapshot.unwrap()));
    assert_eq!(snapshot.rooms[0].thread, thread);
    assert!(snapshot.activity.rooms.is_empty() && snapshot.activity.entries.is_empty());
    f.step();
    assert_eq!(f.service.summaries.len(), 2);
    f.service.clock.features.create_room = false;
    f.step();
    for listener in [&a, &b] {
        let s = listener.take().unwrap().snapshot.unwrap();
        assert!(!s.features.create_room);
        assert_eq!(s.rooms[0].thread, thread);
    }
}

#[test]
fn one_clock_seven_listeners_and_a_page_without_a_list() {
    let mut f = Fixture::new(2);
    f.step();
    assert_eq!(f.service.signals, 0);
    let listeners: Vec<_> = (0..7).map(|_| f.list()).collect();
    let page = f.join(
        Scope {
            workspace: WorkspaceId::new(),
            ..f.scope
        },
        Interest::Clock,
    );
    f.step();
    let snapshot = listeners[0].take().unwrap().snapshot.unwrap();
    for listener in &listeners[1..] {
        assert!(Arc::ptr_eq(
            &snapshot,
            &listener.take().unwrap().snapshot.unwrap()
        ));
    }
    assert_eq!(page.take().unwrap().revision, f.service.clock.stamp);
    let late = f.list();
    f.step();
    assert!(Arc::ptr_eq(
        &snapshot,
        &late.take().unwrap().snapshot.unwrap()
    ));
    assert_eq!(f.service.signals, 2);
    assert_eq!(f.service.summaries, [f.scope]);
    assert!(f.service.requests.is_empty());
    for listener in &listeners {
        listener.refresh();
    }
    f.step();
    assert_eq!(f.service.summaries.len(), 2);
    drop((listeners, late));
    f.changed();
    let update = page.take().unwrap();
    assert_eq!(update.revision, f.service.clock.stamp);
    assert!(update.snapshot.is_none());
    assert_eq!(f.service.summaries.len(), 2);
    drop(page);
    f.step();
    assert!(f.hub.visits.is_empty());
    assert_eq!(f.service.signals, 4);
}

#[test]
fn offline_switch_late_answer_and_denial_are_scoped_to_one_visit() {
    let mut f = Fixture::new(17);
    let a = f.list();
    f.step();
    let first = a.take().unwrap().snapshot.unwrap();
    f.service.problem = Some(Problem::Offline);
    let others = [
        Scope {
            workspace: WorkspaceId::new(),
            ..f.scope
        },
        Scope {
            owner: 1,
            ..f.scope
        },
        Scope {
            profile: Uuid::new_v4(),
            ..f.scope
        },
    ]
    .map(|scope| f.join(scope, Interest::List));
    f.step();
    let stale = a.take().unwrap();
    assert!(Arc::ptr_eq(&first, &stale.snapshot.unwrap()));
    assert_eq!(stale.problem, Some(Problem::Offline));
    // The previous visit's completion owns only its retired mailbox.
    let late = a.mail.clone();
    drop(a);
    let again = f.list();
    f.step();
    *late.lock().unwrap() = Some(Update {
        snapshot: Some(first),
        ..Default::default()
    });
    for other in others.iter().chain([&again]) {
        let update = other.take().unwrap();
        assert_eq!(update.problem, Some(Problem::Offline));
        assert!(update.snapshot.is_none() && update.revision.is_none());
    }
    f.service.problem = None;
    f.step();
    assert!(again.take().unwrap().snapshot.is_some());
    for problem in [Problem::Denied, Problem::Update] {
        f.service.problem = Some(problem);
        f.step();
        let update = again.take().unwrap();
        assert_eq!(update.problem, Some(problem));
        assert!(update.snapshot.is_none() && update.revision.is_none());
    }
}

#[test]
fn clock_negotiates_the_service_before_requesting_any_queue_pages() {
    let boot = Uuid::new_v4().to_string();
    let capability = [koru_api_client::QUEUE_CAPABILITY.to_string()];
    let before = Clock::decode(None, None, &[]).unwrap();
    assert!(before.stamp.is_none() && !before.supports_queue);
    let legacy = Clock::decode(Some(&boot), Some(5), &[]).unwrap();
    assert!(legacy.stamp.is_some() && !legacy.supports_queue);
    assert_eq!(
        Clock::decode(None, Some(6), &capability),
        Err(Problem::Offline)
    );
    assert!(
        Clock::decode(Some(&boot), Some(6), &capability)
            .unwrap()
            .supports_queue
    );
}

#[test]
fn older_service_can_list_but_cannot_report_an_empty_queue() {
    let mut f = Fixture::new(2);
    let list = f.list();
    for stamp in [None, f.service.clock.stamp] {
        f.service.clock = Clock {
            features: Default::default(),
            stamp,
            supports_queue: false,
            supports_threads: false,
        };
        f.step();
        let update = list.take().unwrap();
        assert_eq!(update.problem, Some(Problem::Older));
        assert!(update.snapshot.unwrap().waiting.is_none());
    }
    assert_eq!(
        Problem::from(crate::bots::link::Failure::Refused("schema_too_new".into())),
        Problem::Update
    );
}

#[test]
fn restart_same_or_lower_revision_reads_once_and_rejects_late_old_page() {
    for rev in [17, 2] {
        let mut f = Fixture::new(4097);
        let listener = f.watching();
        let old = f.service.stamp();
        f.service.restart(rev);
        f.step();
        f.step();
        assert_eq!(f.service.summaries, [f.scope, f.scope]);
        assert_eq!(f.service.requests.len(), 2);
        assert_eq!(f.shown().stamp, f.service.stamp());
        assert_eq!(f.shown().rows.len(), 200);
        assert!(!woke(&listener));
        f.service.marks.pop();
        f.service.marks.push(result(5000));
        f.service.late = Some(old);
        f.changed();
        assert_eq!(f.book().held(), Some(4097));
        assert!(f.book().pending());
        assert!(!woke(&listener));
        f.step();
        assert!(woke(&listener));
        f.step();
        assert!(!woke(&listener));
        assert_eq!(f.service.summaries.len(), 3);
        assert_eq!(f.shown().rows.len(), 200);
    }
}

#[test]
fn tied_settlements_and_replacements_beyond_the_first_page_do_not_use_time() {
    for (cards, settled) in [(2, 0), (2, 1), (17, 12), (201, 200)] {
        let mut f = Fixture::new(cards);
        let listener = f.watching();
        if cards <= 17 {
            f.service.marks.remove(settled);
            f.changed();
            assert!(!woke(&listener));
        }
        if cards == 201 {
            assert_eq!(f.shown().rows.len(), 200);
            assert!(f.shown().next.is_some());
            f.service.marks.pop();
        }
        f.service.marks.push(result(cards + 1));
        f.changed();
        assert!(woke(&listener));
        assert_eq!(f.book().held(), None);
        let requests = f.service.requests.len();
        f.service.marks.push(result(cards + 2));
        f.changed();
        assert!(!woke(&listener));
        assert_eq!(f.service.requests.len(), requests);
    }
    for restart in [false, true] {
        let mut f = Fixture::new(17);
        let listener = f.watching();
        f.service.marks[5] = result(99);
        if restart {
            f.service.restart(0);
        }
        f.changed();
        assert_eq!(f.shown().total.to_read, 17);
        assert!(woke(&listener));
    }
}

#[test]
fn changing_importance_refreshes_rows_without_reading_marks_or_waking() {
    let mut f = Fixture::new(1);
    let listener = f.watching();
    for level in [Level::High, Level::Low, Level::Normal] {
        f.service.level = level;
        f.changed();
        assert_eq!(f.shown().rows[0].first.order.level, level);
        assert!(!woke(&listener));
        assert_eq!(f.service.requests.len(), 1);
    }
}

#[test]
fn clock_set_back_new_card_and_replies_in_two_conversations() {
    for entry in [result(2), reply(1, 7), reply(2, 7), reply(3, 1)] {
        let mut f = Fixture::new(1);
        f.service.marks.extend([reply(1, 6), reply(2, 6)]);
        let listener = f.watching();
        // A display-only change leaves the identity digest alone.
        f.service.at_ms = 5;
        f.changed();
        assert!(!woke(&listener));
        assert_eq!(f.service.requests.len(), 1);
        if let Mark::Reply { thread, .. } = entry.mark {
            f.service
                .marks
                .retain(|m| !matches!(m.mark, Mark::Reply { thread: t, .. } if t == thread));
        }
        f.service.marks.push(entry);
        f.changed();
        assert!(woke(&listener));
    }
}

#[test]
fn late_pause_restart_continue_and_no_lead_wake_only_the_right_listener() {
    for restart in [false, true] {
        for lead in [A, None] {
            let mut f = Fixture::new(1);
            let waiting_handover = pause(lead, 10);
            // A newer card has already arrived. No reply accompanies the pause.
            f.service.marks.push(result(77));
            let bot = f.list();
            let shared = f.list();
            f.step();
            f.hide(&bot, A);
            shared.hide(Groups::SharedExcept(vec![A.unwrap()]), f.shown());
            f.step();
            if restart {
                f.service.restart(1);
                if lead == A {
                    f.service.marks[0] = result(100);
                }
            }
            f.service.marks.push(waiting_handover);
            f.changed();
            assert_eq!(woke(&bot), lead == A);
            assert_eq!(woke(&shared), lead.is_none());
            f.step();
            assert!(!woke(&bot) && !woke(&shared));
            if lead == A {
                f.hide(&bot, A);
            } else {
                shared.hide(Groups::SharedExcept(vec![A.unwrap()]), f.shown());
            }
            f.step();
            let old = f
                .service
                .marks
                .iter_mut()
                .find(|item| **item == waiting_handover)
                .unwrap();
            old.bot = B;
            f.changed();
            assert!(!woke(&bot) && !woke(&shared));
            f.service.marks.retain(|m| *m != pause(B, 10));
            f.changed();
            assert!(!woke(&shared));
            f.service.marks.push(pause(B, 11));
            f.changed();
            assert!(!woke(&bot) && woke(&shared));
        }
    }
}

#[test]
fn changes_of_lead_are_compared_as_one_set_in_both_orders() {
    for reverse in [false, true] {
        let mut f = Fixture::new(0);
        f.service.reverse = reverse;
        f.service
            .marks
            .extend([pause(A, 1), result(1), pause(B, 2), pause(None, 3)]);
        let listeners = [A, B, None].map(|bot| (bot, f.list()));
        f.step();
        for (bot, listener) in &listeners {
            f.hide(listener, *bot);
        }
        f.step();
        for lead in [B, None, A] {
            f.service
                .marks
                .iter_mut()
                .find(|m| m.mark == pause(A, 1).mark)
                .unwrap()
                .bot = lead;
            f.changed();
            assert_eq!(f.service.requests.last().unwrap().groups.len(), 2);
            for (_, listener) in &listeners {
                assert!(!woke(listener));
            }
        }
    }
}

#[test]
fn trash_removes_a_card_and_restoring_it_wakes_once_despite_a_workspace_switch() {
    let mut f = Fixture::new(1);
    let listener = f.watching();
    let other = f.join(
        Scope {
            workspace: WorkspaceId::new(),
            ..f.scope
        },
        Interest::List,
    );
    f.step();
    assert!(!woke(&listener));
    f.service.marks.clear();
    f.changed();
    assert!(!woke(&listener));
    assert_eq!(f.book().held(), Some(0));
    f.service.marks.push(result(1));
    f.changed();
    assert!(woke(&listener) && !woke(&other));
    f.step();
    assert!(!woke(&listener));
}

#[test]
fn first_read_drops_mixed_stamps_and_late_pages_then_restarts_at_the_top() {
    for restart in [false, true] {
        for arrival in [false, true] {
            let mut f = Fixture::new(4097);
            let listener = f.list();
            f.step();
            f.hide(&listener, A);
            let old = f.service.stamp();
            f.service.during = Some(Box::new(move |s| {
                if restart {
                    s.restart(17);
                } else {
                    s.advance();
                }
                if arrival {
                    s.marks.push(result(5000));
                }
            }));
            f.step();
            assert!(f.book().pending());
            assert_eq!(f.book().held(), None);
            assert!(!woke(&listener));
            f.service.late = Some(old);
            f.step();
            assert!(f.book().pending());
            assert_eq!(f.book().held(), None);
            assert!(!woke(&listener));
            f.step();
            assert_eq!(woke(&listener), arrival);
            assert!(!f.book().pending());
            assert_eq!(f.service.requests.len(), 6);
            for attempt in f.service.requests.chunks_exact(2) {
                assert!(attempt[0].cursor.is_none() && attempt[1].cursor.is_some());
            }
            if !arrival {
                assert_eq!(f.book().held(), Some(4097));
                f.service.marks.push(result(5001));
                f.changed();
                assert!(woke(&listener));
            }
        }
    }
}

#[test]
fn first_set_five_failed_or_short_reads_and_four_followed_by_success() {
    for short in [false, true] {
        for attempts in [4, 5] {
            let mut f = Fixture::new(4097);
            let listener = f.list();
            f.step();
            f.hide(&listener, A);
            if short {
                f.service.cut = true;
            } else {
                f.service.failures = attempts;
            }
            for n in 1..=attempts {
                f.step();
                assert_eq!(f.book().held(), None);
                assert_eq!(f.book().pending(), n < 5);
                assert_eq!(woke(&listener), n == 5);
            }
            f.service.cut = false;
            f.step();
            assert!(!woke(&listener));
            if attempts == 4 {
                assert_eq!(f.book().held(), Some(4097));
                f.service.marks.push(result(5000));
                f.changed();
                assert!(woke(&listener));
            } else {
                assert_eq!(f.service.requests.len(), 5);
                assert_eq!(f.book().held(), None);
            }
        }
    }
}

#[test]
fn early_settlement_wakes_and_late_settlement_and_change_of_lead_do_not() {
    let mut f = Fixture::new(4097);
    f.service.marks.push(pause(A, 1));
    let listener = f.list();
    f.step();
    f.hide(&listener, A);
    f.service.during = Some(Box::new(|s| {
        s.marks.pop();
        s.advance();
    }));
    f.step();
    assert_eq!(f.book().held(), None);
    f.step();
    assert!(woke(&listener));
    f.hide(&listener, A);
    f.step();
    assert_eq!(f.book().held(), Some(4097));
    f.service.marks.pop();
    f.changed();
    assert!(!woke(&listener));
    f.service.marks[0].bot = B;
    f.changed();
    assert!(!woke(&listener));
}

#[test]
fn second_hide_issued_during_first_read_does_not_mask_an_arrival() {
    let mut f = Fixture::new(4097);
    let first = f.list();
    let second = Arc::new(f.list());
    f.step();
    f.hide(&first, A);
    let shown = f.shown().clone();
    let other = second.clone();
    f.service.during = Some(Box::new(move |s| {
        other.hide(Groups::One(B), &shown);
        s.marks.push(result(5000));
        s.advance();
    }));
    f.step();
    assert!(f.book().pending());
    f.step();
    assert!(woke(&first));
    assert!(!woke(&second));
    assert_eq!(f.book().held(), Some(4098));
    f.step();
    assert!(!woke(&first));
    second.show();
    f.step();
    assert_eq!(f.book().held(), None);
    f.changed();
    assert_eq!(f.service.requests.len(), 4);
}

#[test]
fn a_missing_reply_page_or_duplicated_card_is_never_a_complete_set() {
    for duplicate in [false, true] {
        let mut f = Fixture::new(4096);
        f.service.marks.push(reply(8, 3));
        let listener = f.list();
        f.step();
        f.hide(&listener, A);
        f.service.cut = !duplicate;
        f.service.duplicate = duplicate;
        f.step();
        assert_eq!(f.book().held(), None);
        assert!(f.book().pending() && !woke(&listener));
        f.service.cut = false;
        f.service.duplicate = false;
        f.step();
        assert_eq!(f.book().held(), Some(4097));
    }
}

#[test]
fn cost_of_4097_marks_in_three_groups() {
    let mut f = Fixture::new(4097);
    let listener = f.list();
    f.step();
    f.hide(&listener, B);
    let start = Instant::now();
    f.step();
    let elapsed = start.elapsed();
    let peak = f.book().peak_mark_bytes;
    assert_eq!(f.book().held(), Some(4097));
    assert!(peak >= 4097 * size_of::<GroupMark>());
    assert_eq!(f.service.requests.len(), 2);
    for request in &f.service.requests {
        assert_eq!(request.groups, [None, A, B]);
    }
    f.step();
    assert_eq!(f.service.signals, 3);
    assert_eq!(f.service.summaries.len(), 1);
    assert_eq!(f.service.requests.len(), 2);
    f.service.marks[0] = result(5000);
    f.changed();
    assert_eq!(f.service.requests.len(), 4);
    for request in &f.service.requests[2..] {
        assert_eq!(request.groups, [A]);
    }
    for pair in f.service.requests.chunks_exact(2) {
        assert!(pair[0].cursor.is_none());
        assert!(pair[1].cursor.is_some());
    }
    assert!(!woke(&listener));
    println!(
        "4097 marks, first read {elapsed:?}, mark size {} bytes, peak live mark buffers {peak} bytes, idle 1 signal only, full 3 groups + 1 continuation, changed 1 group + 1 continuation",
        size_of::<GroupMark>()
    );
}

#[test]
fn room_directory_drops_archives_and_rejects_stale_partial_or_foreign_pages() {
    use koru_ai_core::bots::references::{RoomInfo, RoomThread};
    let workspace = Uuid::new_v4();
    let room = |id, lifecycle: &str| RoomThread {
        thread: Uuid::from_u128(id),
        bot: None,
        settings_revision: None,
        title: "Room".into(),
        revision: 1,
        lifecycle: lifecycle.into(),
        held_by: None,
        updated_at_ms: 1,
        room: RoomInfo {
            workspace_id: workspace,
            lead_bot: None,
            last_active_bot: None,
            hop_count: 0,
            hop_limit: 4,
            paused_reason: None,
            pause_target: None,
            queue_target: None,
            participants: vec![],
        },
    };
    let active = room(1, "active");
    let archived = room(2, "archived");
    let second = room(3, "active");
    let first = || {
        Ok((
            vec![active.clone(), archived.clone()],
            Some(archived.thread),
        ))
    };
    let read = |page: Result<(Vec<RoomThread>, Option<Uuid>), Problem>| {
        worker::room_pages(workspace, |after| {
            if after.is_none() {
                return first();
            }
            assert_eq!(after, Some(archived.thread));
            page.clone()
        })
    };
    assert_eq!(
        read(Ok((vec![second.clone()], None))),
        Ok(vec![active.clone(), second.clone()])
    );
    assert_eq!(read(Err(Problem::Offline)), Err(Problem::Offline));
    assert_eq!(read(Err(Problem::Update)), Err(Problem::Update));
    assert_eq!(
        read(Ok((vec![active.clone()], None))),
        Err(Problem::Offline)
    );
    assert_eq!(
        read(Ok((vec![], Some(archived.thread)))),
        Err(Problem::Offline)
    );
    let mut foreign = second;
    foreign.room.workspace_id = Uuid::new_v4();
    assert_eq!(read(Ok((vec![foreign], None))), Err(Problem::Denied));

    use koru_ai_core::bots::{
        references::{MAX_REFERENCE_TARGETS, ReferenceStatus, ReferenceSummary},
        threads::ReplyPosition,
    };
    let rooms: Vec<_> = (1..=MAX_REFERENCE_TARGETS + 1)
        .map(|i| room(i as u128, "active"))
        .collect();
    let boot = Uuid::new_v4().to_string();
    let older = Clock::decode(Some(&boot), Some(5), &[]).unwrap();
    assert_eq!(
        worker::room_replies(older, &rooms, |_| unreachable!()),
        Ok(vec![])
    );
    let clock = Clock::decode(
        Some(&boot),
        Some(5),
        &[koru_api_client::THREADS_CAPABILITY.into()],
    )
    .unwrap();
    let mut batches = vec![];
    let replies = worker::room_replies(clock, &rooms, |targets| {
        batches.push(targets.len());
        let items = targets
            .into_iter()
            .map(|target| ReferenceSummary {
                target,
                status: ReferenceStatus::Idle,
                duration_ms: None,
                reply: None,
                newest_reply: (target.thread().as_uuid() != active.thread).then(|| ReplyPosition {
                    id: Uuid::new_v4(),
                    position: 19,
                }),
                artifact_count: 0,
                primary_artifact: None,
                title: String::new(),
                participants: vec![],
                origin: None,
                link_state: None,
                updated_at_ms: 42,
            })
            .collect();
        Ok((clock.stamp, items))
    })
    .unwrap();
    assert_eq!(batches, [MAX_REFERENCE_TARGETS, 1]);
    assert_eq!(replies[0].1, 0);
    assert_eq!(replies.last().unwrap().1, 19);
    assert_eq!(
        worker::room_replies(clock, &rooms, |_| Err(Problem::Denied)),
        Err(Problem::Denied)
    );
    assert_eq!(
        worker::room_replies(clock, &rooms, |_| Ok((clock.stamp, vec![]))),
        Err(Problem::Offline)
    );
}

use crate::bubble::Bubble;

impl Fixture {
    fn icon(&mut self) -> Bubble {
        let mut b = Bubble::new(self.scope);
        b.connect_fixture(self.list());
        self.step();
        b.collect_fixture(true, false);
        assert!(self.service.requests.is_empty());
        assert_eq!(self.hub.visits[&self.scope].listeners.len(), 1);
        b
    }
    fn hidden_icon(&mut self, total: u64) -> Bubble {
        let mut b = self.icon();
        b.hide_fixture(total);
        self.step();
        b.collect_fixture(false, false);
        assert_eq!(self.book().held(), Some(self.service.marks.len()));
        b
    }
    fn returns_once(&mut self, b: &mut Bubble) {
        self.changed();
        b.collect_fixture(true, true);
        assert_eq!(self.book().held(), None);
        let requests = self.service.requests.len();
        self.changed();
        b.collect_fixture(true, false);
        assert_eq!(self.service.requests.len(), requests);
    }
}

#[test]
fn only_hidden_icon_uses_identities_across_services_and_past_two_hundred() {
    for (cards, settle, earlier) in [
        (0, None, false),
        (2, Some(0), false),
        (2, Some(1), false),
        (17, Some(3), true),
        (201, None, false),
    ] {
        let mut f = Fixture::new(cards);
        let mut b = f.hidden_icon(cards as u64);
        if let Some(index) = settle {
            f.service.marks.remove(index);
            f.changed();
            b.collect_fixture(false, false);
        }
        if earlier {
            f.service.at_ms -= 500;
        }
        f.service.marks.push(result(cards + 1));
        f.returns_once(&mut b);
    }
    for restart in [false, true] {
        let mut f = Fixture::new(201);
        let mut b = f.hidden_icon(201);
        f.service.marks[200] = result(1000);
        if restart {
            f.service.restart(0);
        }
        f.returns_once(&mut b);
        assert_eq!(f.shown().total.to_read, 201);
        assert_eq!(f.shown().rows.len(), 200);
    }
}

#[test]
fn only_hidden_icon_ignores_outages_levels_and_unchanged_restart_then_wakes_for_side_reply() {
    let mut f = Fixture::new(0);
    let side = Uuid::new_v4().as_u128();
    f.service.marks.extend([reply(100, 1), reply(side, 7)]);
    let mut b = f.hidden_icon(0);
    f.service.problem = Some(Problem::Offline);
    for _ in 0..6 {
        f.step();
        b.collect_fixture(false, false);
    }
    f.service.problem = None;
    f.service.restart(0);
    f.step();
    b.collect_fixture(false, false);
    f.service.level = Level::High;
    f.changed();
    b.collect_fixture(false, false);
    f.service.marks.retain(|m| m != &reply(side, 7));
    f.service.marks.push(reply(side, 8));
    f.returns_once(&mut b);
    b.assert_reply_dot(side, 8);
}

#[test]
fn only_hidden_icon_counts_late_leadless_pause_and_wakes_for_trash_restore() {
    // A handover is older than the displayed result and not a card until paused.
    let mut f = Fixture::new(1);
    f.service.at_ms = 5000;
    let mut b = f.hidden_icon(1);
    f.service.at_ms = 100;
    f.service.marks.push(pause(None, 1));
    f.returns_once(&mut b);
    b.hide_fixture(2);
    f.step();
    b.collect_fixture(false, false);
    f.service.marks.retain(|m| m != &result(1));
    f.changed();
    b.collect_fixture(false, false);
    f.service.marks.push(result(1));
    f.returns_once(&mut b);
}

#[test]
fn only_hidden_icon_arms_workspace_b_quietly_and_hears_its_next_reply() {
    let mut f = Fixture::new(1);
    let mut b = f.hidden_icon(1);
    // A's late wake was enqueued before switching but has not been consumed.
    f.service.marks.push(result(2));
    f.changed();
    let a = f.scope;
    f.scope.workspace = WorkspaceId::new();
    b.connect_fixture(f.list());
    f.service.marks = vec![result(3), reply(20, 1)];
    f.changed();
    b.collect_fixture(false, false);
    assert!(!f.hub.visits.contains_key(&a));
    f.step();
    b.collect_fixture(false, false);
    assert_eq!(f.book().held(), Some(2));
    f.service.marks = vec![result(3), reply(20, 2)];
    f.returns_once(&mut b);
    b.hide_fixture(1);
    drop(b);
    f.step();
    assert!(f.hub.visits.is_empty());
    let mut fresh = Bubble::new(f.scope);
    fresh.connect_fixture(f.list());
    f.step();
    fresh.collect_fixture(true, false);
}

#[test]
fn only_hidden_icon_early_arrival_or_settlement_and_five_failed_mark_reads() {
    for settle in [false, true] {
        let mut f = Fixture::new(4097);
        let mut b = f.icon();
        b.hide_fixture(4097);
        f.service.during = Some(Box::new(move |s| {
            if settle {
                s.marks.pop();
            } else {
                s.marks.push(result(5000));
            }
            s.advance();
        }));
        f.step();
        b.collect_fixture(false, false);
        f.step();
        b.collect_fixture(true, true);
        b.hide_fixture(f.service.marks.len() as u64);
        f.step();
        f.service.marks.pop();
        f.changed();
        b.collect_fixture(false, false);
    }
    let mut f = Fixture::new(1);
    let mut b = f.icon();
    b.hide_fixture(1);
    f.service.failures = 5;
    for _ in 0..4 {
        f.step();
        b.collect_fixture(false, false);
    }
    f.step();
    b.collect_fixture(true, true);
    f.step();
    b.collect_fixture(true, false);
}
