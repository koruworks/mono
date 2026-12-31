// SPDX-License-Identifier: MPL-2.0
use super::*;
use crate::messages::{Delivery, Resume, tests::Fixture};
use koru_session_protocol::cloud_seat::{SeatId, SeatTurnError};
use std::io::Cursor;

fn seat(id: Uuid) -> SeatId {
    SeatId::new(id).unwrap()
}

fn row(f: &Fixture, turn: Uuid, state: SeatReceiptState, reply: Option<&str>) -> SeatReceiptRow {
    SeatReceiptRow {
        bot_id: seat(f.bot),
        thread_id: seat(f.thread),
        turn_id: seat(turn),
        request_digest: "ab".repeat(32),
        state,
        reply_text: reply.map(str::to_owned),
        reply_file: None,
        error_code: (state == SeatReceiptState::Failed).then_some(SeatTurnError::Provider),
        accepted_at_ms: 10,
        terminal_at_ms: (state != SeatReceiptState::Accepted).then_some(20),
    }
}

fn completed(f: &Fixture, turn: Uuid) -> SeatReceiptRow {
    row(f, turn, SeatReceiptState::Completed, Some("From the seat."))
}

/// An export of these rows, in the order the seat sends them.
fn export(mut rows: Vec<SeatReceiptRow>) -> (SeatReceiptManifest, Vec<SeatReceiptRow>) {
    rows.sort_by_key(|row| (row.bot_id, row.turn_id));
    let transfer_id = seat(Uuid::new_v4());
    let total_sha256 = Sha256::digest(receipt_digest_preimage(transfer_id, &rows).unwrap())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let manifest = SeatReceiptManifest {
        version: 1,
        transfer_id,
        total_count: rows.len() as u32,
        total_sha256,
    };
    (manifest, rows)
}

fn batches(manifest: &SeatReceiptManifest, rows: &[SeatReceiptRow]) -> Vec<SeatReceiptBatch> {
    rows.chunks(2)
        .enumerate()
        .map(|(index, chunk)| SeatReceiptBatch {
            transfer_id: manifest.transfer_id,
            offset: index as u32 * 2,
            rows: chunk.to_vec(),
        })
        .collect()
}

/// One whole transfer, two rows to a batch.
fn transfer(
    f: &mut Fixture,
    rows: impl FnOnce(&Fixture) -> Vec<SeatReceiptRow>,
) -> Result<Adopted, Error> {
    let (manifest, rows) = export(rows(f));
    for batch in batches(&manifest, &rows) {
        f.db.stage_seat_receipts(f.bot, &batch, 30)?;
    }
    f.db.adopt_seat_receipts(f.bot, &manifest, 31)
}

/// A turn the seat took and this device lost track of: the engine went away
/// while it ran.
fn interrupted(f: &mut Fixture, body: &str) -> Delivery {
    f.send(body);
    let delivery = f.claim(Resume::Rebuilt);
    f.db.delivery_accepted(delivery.turn, delivery.id).unwrap();
    f.db.recover_interrupted_turns().unwrap();
    delivery
}

fn turn_state(f: &Fixture, turn: Uuid) -> String {
    f.db.connection
        .query_row(
            "SELECT state FROM turns WHERE id=?1",
            [turn.to_string()],
            |row| row.get(0),
        )
        .unwrap()
}

fn records(f: &Fixture) -> u64 {
    f.db.connection
        .query_row(
            "SELECT count(*) FROM receipts WHERE sender LIKE 'cloud-seat%'",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn a_reply_this_device_never_stored_comes_home_once() {
    let mut f = Fixture::new();
    let lost = interrupted(&mut f, "work");
    let before = f.count("messages");
    let adopted = transfer(&mut f, |f| vec![completed(f, lost.turn.id)]).unwrap();
    assert_eq!((adopted.rows, adopted.published), (1, 1));
    assert_eq!(turn_state(&f, lost.turn.id), "answered");
    assert_eq!(f.count("messages"), before + 1);
    // The move was given up after the fence and is tried again: the same
    // row, a new transfer, and no second reply.
    let again = transfer(&mut f, |f| vec![completed(f, lost.turn.id)]).unwrap();
    assert_eq!((again.published, again.kept), (0, 1));
    assert_eq!(f.count("messages"), before + 1);
    // Nothing of a transfer is left behind once it is adopted.
    assert_eq!(records(&f), 1);
}

#[test]
fn a_reply_stored_before_the_seat_was_told_is_left_alone() {
    let mut f = Fixture::new();
    f.send("work");
    let delivery = f.claim(Resume::Rebuilt);
    f.db.delivery_accepted(delivery.turn, delivery.id).unwrap();
    f.db.publish_reply(
        &Publish {
            command: Uuid::new_v4(),
            turn: delivery.turn,
            body: "From the seat.".into(),
            outputs: vec![],
            stats: None,
        },
        5,
    )
    .unwrap();
    // The worker died after the reply was stored and before `ack_turn`.
    let before = f.count("messages");
    let adopted = transfer(&mut f, |f| vec![completed(f, delivery.turn.id)]).unwrap();
    assert_eq!((adopted.published, adopted.kept), (0, 1));
    assert_eq!(f.count("messages"), before);
}

#[test]
fn a_row_that_was_still_running_may_come_back_finished() {
    let mut f = Fixture::new();
    f.send("work");
    let delivery = f.claim(Resume::Rebuilt);
    let running = row(&f, delivery.turn.id, SeatReceiptState::Accepted, None);
    let first = transfer(&mut f, |_| vec![running.clone()]).unwrap();
    assert_eq!(first.uncertain, 1);
    // Nothing sends that work again by itself.
    let offered: String =
        f.db.connection
            .query_row(
                "SELECT state FROM deliveries WHERE id=?1",
                [delivery.id.to_string()],
                |row| row.get(0),
            )
            .unwrap();
    assert_eq!(offered, "unknown");
    assert_eq!(transfer(&mut f, |_| vec![running]).unwrap().kept, 1);
    f.db.recover_interrupted_turns().unwrap();
    let before = f.count("messages");
    let second = transfer(&mut f, |f| vec![completed(f, delivery.turn.id)]).unwrap();
    assert_eq!(second.published, 1);
    assert_eq!(f.count("messages"), before + 1);
    assert_eq!(turn_state(&f, delivery.turn.id), "answered");
}

#[test]
fn a_stopped_turn_and_a_turn_answered_since_get_no_second_reply() {
    let mut f = Fixture::new();
    f.send("work");
    let stopped = f.claim(Resume::Rebuilt);
    f.db.stop_turn(&f.person, Uuid::new_v4(), stopped.turn, 3)
        .unwrap();
    let before = f.count("messages");
    let adopted = transfer(&mut f, |f| vec![completed(f, stopped.turn.id)]).unwrap();
    assert_eq!((adopted.published, adopted.passed), (0, 1));
    assert_eq!(f.count("messages"), before);

    let mut f = Fixture::new();
    let old = interrupted(&mut f, "work");
    let new = f.claim(Resume::Rebuilt);
    f.db.delivery_accepted(new.turn, new.id).unwrap();
    f.db.publish_reply(
        &Publish {
            command: Uuid::new_v4(),
            turn: new.turn,
            body: "The second attempt.".into(),
            outputs: vec![],
            stats: None,
        },
        5,
    )
    .unwrap();
    let before = f.count("messages");
    let adopted = transfer(&mut f, |f| vec![completed(f, old.turn.id)]).unwrap();
    assert_eq!((adopted.published, adopted.passed), (0, 1));
    assert_eq!(f.count("messages"), before);
    assert_eq!(turn_state(&f, old.turn.id), "interrupted");
}

#[test]
fn a_transfer_that_stops_in_batch_two_changes_nothing_and_the_next_one_adopts() {
    let mut f = Fixture::new();
    let lost = interrupted(&mut f, "work");
    let unknown = [Uuid::new_v4(), Uuid::new_v4()];
    let rows = |f: &Fixture| {
        vec![
            completed(f, lost.turn.id),
            row(f, unknown[0], SeatReceiptState::Cancelled, None),
            row(f, unknown[1], SeatReceiptState::Failed, None),
        ]
    };
    let before = f.count("messages");
    let (manifest, sorted) = export(rows(&f));
    let all = batches(&manifest, &sorted);
    assert_eq!(all.len(), 2);
    f.db.stage_seat_receipts(f.bot, &all[0], 30).unwrap();
    // The second batch never arrived. What the helper verified is not here.
    assert_eq!(
        f.db.adopt_seat_receipts(f.bot, &manifest, 31).err(),
        Some(Error::Conflict)
    );
    assert_eq!(f.count("messages"), before);
    assert_eq!(turn_state(&f, lost.turn.id), "interrupted");
    // The next transfer has a new id and starts from the first row.
    let adopted = transfer(&mut f, &rows).unwrap();
    assert_eq!((adopted.rows, adopted.published, adopted.passed), (3, 1, 2));
    assert_eq!(f.count("messages"), before + 1);
    assert_eq!(records(&f), 3);
}

#[test]
fn a_changed_request_for_a_known_turn_keeps_the_first_record() {
    let mut f = Fixture::new();
    let lost = interrupted(&mut f, "work");
    transfer(&mut f, |f| vec![completed(f, lost.turn.id)]).unwrap();
    let mut other = completed(&f, lost.turn.id);
    other.request_digest = "cd".repeat(32);
    other.reply_text = Some("Something else.".into());
    let before = f.count("messages");
    let adopted = transfer(&mut f, |_| vec![other]).unwrap();
    assert_eq!((adopted.conflicts, adopted.published), (1, 0));
    assert_eq!(f.count("messages"), before);
}

/// The helper's lines of one conversation, and what the engine wrote back.
fn converse(f: &mut Fixture, helper: &[Value]) -> (Outcome, Vec<Value>) {
    let script: String = helper.iter().map(|line| format!("{line}\n")).collect();
    let mut written = Vec::new();
    let bot = f.bot;
    let outcome = consume(
        &mut Cursor::new(script.into_bytes()),
        &mut written,
        |step| match step {
            Step::Stage(batch) => {
                f.db.stage_seat_receipts(bot, &batch, 30)
                    .map(|()| Adopted::default())
            }
            Step::Adopt(manifest) => f.db.adopt_seat_receipts(bot, &manifest, 31),
        },
    );
    let written = String::from_utf8(written)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    (outcome, written)
}

fn hello() -> Value {
    json!({"carrier": "seat/3", "caps": ["activity-v1", "errors-v2", "query-turn-v1", "receipt-export-v1"]})
}

#[test]
fn a_bot_that_took_turns_on_a_seat_with_receipts_comes_home_with_them() {
    let mut f = Fixture::new();
    let lost = interrupted(&mut f, "work");
    let (manifest, rows) = export(vec![
        completed(&f, lost.turn.id),
        row(&f, Uuid::new_v4(), SeatReceiptState::Cancelled, None),
        row(&f, Uuid::new_v4(), SeatReceiptState::Failed, None),
    ]);
    let mut helper = vec![hello(), json!({"manifest": manifest})];
    helper.extend(
        batches(&manifest, &rows)
            .into_iter()
            .map(|batch| json!({"batch": batch})),
    );
    helper.push(json!({"verified": manifest.total_sha256}));
    helper.push(json!({"released": true}));
    let before = f.count("messages");
    let (outcome, written) = converse(&mut f, &helper);
    let Outcome::Released { adopted } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!((adopted.rows, adopted.published), (3, 1));
    assert_eq!(f.count("messages"), before + 1);
    // Each batch is answered once it is kept, and `fenced` comes last.
    assert_eq!(
        written,
        [
            json!({"committed": 2}),
            json!({"committed": 3}),
            json!({"fenced": manifest.total_sha256}),
        ]
    );
}

#[test]
fn a_conversation_that_breaks_off_in_batch_two_never_says_fenced() {
    let mut f = Fixture::new();
    let lost = interrupted(&mut f, "work");
    let (manifest, rows) = export(vec![
        completed(&f, lost.turn.id),
        row(&f, Uuid::new_v4(), SeatReceiptState::Cancelled, None),
        row(&f, Uuid::new_v4(), SeatReceiptState::Failed, None),
    ]);
    let first = batches(&manifest, &rows).remove(0);
    let before = f.count("messages");
    // The connection ends where the second batch should be.
    let (outcome, written) = converse(
        &mut f,
        &[
            hello(),
            json!({"manifest": manifest}),
            json!({"batch": first}),
        ],
    );
    assert_eq!(outcome, Outcome::Failed { fenced: false });
    // The seat was told one batch is kept and nothing more, so it releases
    // nothing; and nothing was adopted here.
    assert_eq!(written, [json!({"committed": 2})]);
    assert_eq!(f.count("messages"), before);
    assert_eq!(turn_state(&f, lost.turn.id), "interrupted");
    // A `verified` that arrives before every row did is not believed.
    let (outcome, written) = converse(
        &mut f,
        &[
            hello(),
            json!({"manifest": manifest}),
            json!({"batch": batches(&manifest, &rows).remove(0)}),
            json!({"verified": manifest.total_sha256}),
            json!({"released": true}),
        ],
    );
    assert_eq!(outcome, Outcome::Failed { fenced: false });
    assert_eq!(written, [json!({"committed": 2})]);
    assert_eq!(f.count("messages"), before);
}

#[test]
fn a_move_given_up_after_the_fence_does_not_block_the_next_one() {
    let mut f = Fixture::new();
    let lost = interrupted(&mut f, "work");
    let (manifest, rows) = export(vec![completed(&f, lost.turn.id)]);
    let helper = |manifest: &SeatReceiptManifest, rows: &[SeatReceiptRow], end: Value| {
        vec![
            hello(),
            json!({"manifest": manifest}),
            json!({"batch": batches(manifest, rows).remove(0)}),
            json!({"verified": manifest.total_sha256}),
            end,
        ]
    };
    let before = f.count("messages");
    let (outcome, _) = converse(
        &mut f,
        &helper(&manifest, &rows, json!({"aborted": "routines"})),
    );
    assert_eq!(
        outcome,
        Outcome::Aborted {
            reason: "routines".into(),
            fenced: true
        }
    );
    assert_eq!(f.count("messages"), before + 1);
    // The Bot is still in the cloud. The next transfer brings the same row.
    let (manifest, rows) = export(vec![completed(&f, lost.turn.id)]);
    let (outcome, _) = converse(&mut f, &helper(&manifest, &rows, json!({"released": true})));
    let Outcome::Released { adopted } = outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!((adopted.kept, adopted.published), (1, 0));
    assert_eq!(f.count("messages"), before + 1);
}

#[test]
fn a_seat_without_receipts_and_a_refused_move_are_told_apart() {
    let mut f = Fixture::new();
    let (outcome, written) = converse(
        &mut f,
        &[
            json!({"carrier": "seat/2", "caps": []}),
            json!({"manifest": null}),
            json!({"released": true}),
        ],
    );
    assert_eq!(
        outcome,
        Outcome::Released {
            adopted: Adopted::default()
        }
    );
    assert!(written.is_empty());
    let (outcome, _) = converse(&mut f, &[hello(), json!({"aborted": "busy"})]);
    assert_eq!(
        outcome,
        Outcome::Aborted {
            reason: "busy".into(),
            fenced: false
        }
    );
    assert_eq!(
        converse(&mut f, &[hello()]).0,
        Outcome::Failed { fenced: false }
    );
}
