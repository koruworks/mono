// SPDX-License-Identifier: MPL-2.0
use super::*;

/// **A message sent while a Bot answers waits for the Bot's next turn.** It
/// stops nothing: the answer in progress is published, and the message is
/// the next turn's work. A Bot in the cloud follows the same rule; from
/// 2026-12-14 to 2026-12-31 it stopped its answer instead.
#[test]
fn a_message_sent_while_a_turn_runs_waits_for_the_next_turn() {
    let (mut f, first) = running();
    let later = f.send("later");
    assert_eq!(f.state(later.message), "owed");
    assert_eq!(
        f.db.publish_reply(&reply(&first), 4)
            .unwrap()
            .answer
            .answered,
        1
    );
    assert_eq!(f.state(later.message), "owed");
    let next = f.claim(Resume::Rebuilt);
    assert_eq!(next.work.len(), 1);
    assert_eq!(next.work[0].id, later.message);
    assert!(next.context.iter().all(|message| {
        message
            .content
            .references
            .iter()
            .all(|reference| reference["notice"] != "turn_stopped")
    }));
}

fn running() -> (Fixture, Delivery) {
    let mut f = Fixture::new();
    f.send("first");
    let first = f.claim(Resume::Rebuilt);
    f.db.delivery_accepted(first.turn, first.id).unwrap();
    (f, first)
}
#[test]
fn a_foreign_message_cannot_be_replayed_or_steered_into_a_local_turn() {
    let (mut f, first) = running();
    let envelope = f.envelope("later");
    let mut foreign = serde_json::to_value(&envelope).unwrap();
    foreign["workspace"] = serde_json::json!(Uuid::new_v4());
    assert!(serde_json::from_value::<Envelope>(foreign).is_err());
    let accepted = f.db.accept_message(&f.person, &envelope, 2).unwrap().answer;
    f.db.connection.execute("UPDATE messages SET payload=CAST(json_set(CAST(payload AS TEXT),'$.workspace','b') AS BLOB) WHERE id=?1",
        [accepted.message.to_string()]).unwrap();
    let changes = f.db.connection.total_changes();
    assert_eq!(
        f.db.message_receipt(&f.person, &envelope, None).err(),
        Some(Error::SchemaTooNew)
    );
    assert_eq!(
        f.db.accept_message(&f.person, &envelope, 3).err(),
        Some(Error::SchemaTooNew)
    );
    assert_eq!(
        f.db.offer_steer(first.turn, 64 * 1024, 3).err(),
        Some(Error::SchemaTooNew)
    );
    assert_eq!(f.db.connection.total_changes(), changes);
    assert_eq!(f.state(accepted.message), "owed");
}

#[test]
fn a_steer_that_never_reaches_the_agent_is_not_consumed_by_publish() {
    let (mut f, first) = running();
    let message = f.send("later");
    let steer = f.db.offer_steer(first.turn, 64 * 1024, 3).unwrap().unwrap();
    assert_eq!(steer.turn, first.turn);
    assert_eq!(steer.work.len(), 1);
    assert_eq!(steer.work[0].id, message.message);
    assert!(
        f.db.offer_steer(first.turn, 64 * 1024, 3)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        f.db.publish_reply(&reply(&first), 4)
            .unwrap()
            .answer
            .answered,
        1
    );
    assert_eq!(f.state(message.message), "delivered");
    let next = f.claim(Resume::Rebuilt);
    assert_eq!(next.work[0].id, message.message);
    assert!(next.uncertain);
}
#[test]
fn an_explicit_steer_acknowledgement_is_required_even_after_reply_text() {
    let (mut f, first) = running();
    let message = f.send("later");
    let steer = f.db.offer_steer(first.turn, 64 * 1024, 3).unwrap().unwrap();
    f.db.mark_delivery_unknown(first.turn, steer.id).unwrap();
    assert_eq!(
        f.db.publish_reply(&reply(&first), 4)
            .unwrap()
            .answer
            .answered,
        1
    );
    f.db.delivery_accepted(first.turn, steer.id).unwrap();
    assert_eq!(f.state(message.message), "delivered");
    let next = f.claim(Resume::Resumed {
        found_deliveries: vec![steer.id],
    });
    assert!(next.work.is_empty());
    assert_eq!(next.resume_accepted, vec![steer.id]);
    assert_eq!(
        f.db.publish_reply(&reply(&next), 5)
            .unwrap()
            .answer
            .answered,
        1
    );
}
#[test]
fn accepted_steer_and_initial_input_publish_together() {
    let (mut f, first) = running();
    let message = f.send("later");
    let steer = f.db.offer_steer(first.turn, 64 * 1024, 3).unwrap().unwrap();
    f.db.delivery_accepted(first.turn, steer.id).unwrap();
    assert_eq!(
        f.db.publish_reply(&reply(&first), 4)
            .unwrap()
            .answer
            .answered,
        2
    );
    assert_eq!(f.state(message.message), "answered");
}
#[test]
fn rejected_steer_stays_owed_and_is_not_reoffered_to_the_same_turn() {
    let (mut f, first) = running();
    let mut envelope = f.envelope("attachment waits");
    let file = crate::attachments::tests::record(f.thread, 5);
    f.db.stage_attachment(&f.person, &file).unwrap();
    envelope.attachments = vec![serde_json::json!(file.attachment.id.as_uuid())];
    let message = f.db.accept_message(&f.person, &envelope, 3).unwrap().answer;
    let steer = f.db.offer_steer(first.turn, 64 * 1024, 3).unwrap().unwrap();
    f.db.reject_steer(first.turn, steer.id).unwrap();
    f.db.reject_steer(first.turn, steer.id).unwrap();
    assert_eq!(f.state(message.message), "owed");
    assert!(
        f.db.offer_steer(first.turn, 64 * 1024, 3)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        f.db.delivery_accepted(first.turn, steer.id).err(),
        Some(Error::StaleTurn)
    );
    assert_eq!(
        f.db.publish_reply(&reply(&first), 4)
            .unwrap()
            .answer
            .answered,
        1
    );
    let next = f.claim(Resume::Rebuilt);
    let saved =
        f.db.read_attachment(&f.person, f.thread, file.attachment.id.as_uuid())
            .unwrap()
            .unwrap();
    assert_eq!(
        next.work[0].content.attachments,
        vec![serde_json::to_value(saved.attachment).unwrap()]
    );
}
#[test]
fn a_definite_rejection_survives_both_resume_paths_and_is_sent_as_fresh_work() {
    for rebuilt in [false, true] {
        let (mut f, first) = running();
        let message = f.send("next turn");
        let steer = f.db.offer_steer(first.turn, 64 * 1024, 3).unwrap().unwrap();
        f.db.reject_steer(first.turn, steer.id).unwrap();
        f.db.publish_reply(&reply(&first), 4).unwrap();
        let next = f.claim(if rebuilt {
            Resume::Rebuilt
        } else {
            Resume::Resumed {
                found_deliveries: vec![steer.id],
            }
        });
        let state: String =
            f.db.connection
                .query_row(
                    "SELECT state FROM deliveries WHERE id=?1",
                    [steer.id.to_string()],
                    |row| row.get(0),
                )
                .unwrap();
        assert_eq!(state, "rejected");
        assert!(next.resume_accepted.is_empty());
        assert_eq!(next.work.len(), 1);
        assert_eq!(next.work[0].id, message.message);
    }
}

#[test]
fn stop_and_replacement_fence_steering_and_offer_rolls_back_as_one_unit() {
    let (mut f, first) = running();
    f.send("later");
    f.db.connection.execute_batch("CREATE TEMP TRIGGER reject_offer BEFORE INSERT ON delivery_obligations BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    assert!(f.db.offer_steer(first.turn, 64 * 1024, 3).is_err());
    assert_eq!(f.count("deliveries"), 1);
    f.db.connection
        .execute_batch("DROP TRIGGER reject_offer;")
        .unwrap();
    let steer = f.db.offer_steer(first.turn, 64 * 1024, 3).unwrap().unwrap();
    let mut stale = first.turn;
    stale.worker = Uuid::new_v4();
    assert_eq!(
        f.db.reject_steer(stale, steer.id).err(),
        Some(Error::StaleTurn)
    );
    f.db.stop_turn(&f.person, Uuid::new_v4(), first.turn, 4)
        .unwrap();
    assert_eq!(
        f.db.offer_steer(first.turn, 64 * 1024, 4).err(),
        Some(Error::StaleTurn)
    );
    assert_eq!(
        f.db.reject_steer(first.turn, steer.id).err(),
        Some(Error::StaleTurn)
    );
}
