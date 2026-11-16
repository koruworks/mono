// SPDX-License-Identifier: MPL-2.0

use super::super::protocol::Frame;
use super::*;
use koru_store_core::presence::PresenceId;
use koru_store_core::presence::envelope::{LiveObservation, LiveOperation};

/// The document a presence capability statement names: version nibble 0, so
/// no generated document id (v4 or v7) is ever this one. Its last two bytes
/// are the frame kind (12) and the presence version (1).
const CAPABILITY: [u8; 16] = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x0c, 0x01];

/// The capability statement's exact bytes, and how a build that predates
/// presence reads it: an ordinary Have for a document it does not hold.
#[test]
fn the_capability_statement_is_a_have_an_older_build_ignores() {
    let bytes = capability();
    let encoded = Frame::ResourceHave {
        document: DocumentId::from_uuid(uuid::Uuid::from_bytes(CAPABILITY)),
        version: None,
    }
    .encode()
    .unwrap();
    assert_eq!(bytes, encoded);
    let mut golden = vec![0x01, 0x12, 0x01, 0x08];
    golden.extend_from_slice(&[0; 14]);
    golden.extend_from_slice(&[0x0c, 0x01, 0x02, 0x00, 0x00]);
    assert_eq!(bytes, golden);
    assert_eq!(bytes.len(), 23);
    let Ok(Frame::ResourceHave { document, version }) = Frame::decode(&bytes) else {
        panic!("an older build does not read it as a Have");
    };
    assert_eq!(document.as_uuid().as_bytes(), &CAPABILITY);
    assert!(version.is_none());
    // No generated id is ever this one: version nibble 0.
    assert_eq!(document.as_uuid().get_version_num(), 0);
}

/// The view statement (W16): the same Have for `00..00 0C 02`, which a
/// build without following reads as a Have of a document it does not hold.
#[test]
fn the_view_statement_is_a_have_an_older_build_ignores() {
    let bytes = view_capability();
    let mut golden = vec![0x01, 0x12, 0x01, 0x08];
    golden.extend_from_slice(&[0; 14]);
    golden.extend_from_slice(&[0x0c, 0x02, 0x02, 0x00, 0x00]);
    assert_eq!(bytes, golden);
    let Ok(Frame::ResourceHave { document, version }) = Frame::decode(&bytes) else {
        panic!("an older build does not read it as a Have");
    };
    assert!(version.is_none());
    assert_eq!(document.as_uuid().get_version_num(), 0);
    assert_ne!(bytes, capability());
}

/// A session states the view first and presence second, and only a peer
/// that states the view is sent it whole.
/// A session as `Session::start` makes it, without an app state.
fn bare_session() -> Session {
    let now = Instant::now();
    Session {
        remote: RemotePresence::new(
            koru_store_api::presence::Hub::new(),
            WorkspaceId::from_uuid(PresenceId::from_u128(4)),
            Actor {
                profile: koru_store_core::ProfileId::from_uuid(PresenceId::from_u128(1)),
                device: [2; 16],
                binding: koru_store_core::collaboration::BindingEvidenceId([3; 32]),
            },
            Generation::Initial,
            [5; 32],
            None,
        ),
        queue: LiveQueue::default(),
        announce: statements(),
        peer_understands: false,
        peer: koru_store_core::ProfileId::from_uuid(PresenceId::from_u128(1)),
        in_flight: None,
        retries: REFUSED_RETRIES,
        next_at: now,
        expire_at: now + EXPIRY_CHECK,
    }
}

/// W18: a statement the session's read fence refused (the governance moved
/// as the session started) is sent again, in its place before the next,
/// and only a bounded number of times.
#[test]
fn a_refused_statement_is_sent_again_a_bounded_number_of_times() {
    let mut session = bare_session();
    // Each of the three, refused once, goes again before the next.
    for statement in [canvas_capability(), view_capability(), capability()] {
        session.next_at = Instant::now();
        assert_eq!(session.due(), Some(statement.clone()));
        session.sent(false, None);
        assert!(session.due().is_none(), "not before the fence may pass");
        session.next_at = Instant::now();
        assert_eq!(session.due(), Some(statement), "sent again");
        session.sent(true, None);
    }
    assert!(!session.waiting());
    // Refused for good: at most the bound in all.
    session.announce.push(capability());
    session.next_at = Instant::now();
    assert!(session.due().is_some());
    let mut sent = 0;
    loop {
        session.sent(false, None);
        session.next_at = Instant::now();
        match session.due() {
            Some(_) => sent += 1,
            None => break,
        }
    }
    assert_eq!(sent, REFUSED_RETRIES - 3, "at most the bound");
    assert!(!session.waiting());
}

#[tokio::test]
async fn the_view_statement_goes_first_and_only_it_extends_the_queue() {
    let mut session = bare_session();
    // W17: the canvas statement leaves before it.
    assert_eq!(session.due(), Some(canvas_capability()));
    tokio::time::sleep(SEND_SPACING * 2).await;
    assert_eq!(session.due(), Some(view_capability()));
    tokio::time::sleep(SEND_SPACING * 2).await;
    assert_eq!(session.due(), Some(capability()));
    assert!(!session.waiting());

    assert_eq!(
        session.incoming(&capability(), None, || true, |_| true),
        Some(true)
    );
    assert!(!session.queue.is_extended(), "the presence statement alone");
    assert_eq!(
        session.incoming(&view_capability(), None, || true, |_| true),
        Some(true)
    );
    assert!(session.queue.is_extended());
    let mut fresh = bare_session();
    assert_eq!(
        fresh.incoming(&view_capability(), None, || true, |_| true),
        Some(true)
    );
    assert!(fresh.queue.is_extended());
}

/// Kind 12, exactly: what a build that predates presence refuses (and so
/// why nothing of it goes to a peer that has not said it understands).
#[test]
fn a_kind_12_frame_has_its_frozen_bytes_and_an_older_build_refuses_it() {
    let frame = LiveObservation {
        document: koru_store_core::DocumentId::from_uuid(PresenceId::from_bytes([4; 16])),
        window: PresenceId::from_bytes([5; 16]),
        subscription: PresenceId::from_u128(1),
        operation: LiveOperation::Admit,
    }
    .encode()
    .unwrap();
    let mut golden = vec![0x01, 0x12, 0x01, 0x0c];
    golden.extend_from_slice(&[4; 16]);
    golden.extend_from_slice(&[5; 16]);
    golden.extend_from_slice(&1u128.to_be_bytes());
    golden.push(1);
    golden.extend_from_slice(&[0; 18]);
    assert_eq!(frame, golden);
    assert_eq!(frame.len(), 71);
    assert!(Frame::decode(&frame).is_err());
}

/// The canvas statement (W17): the same Have for `00..00 0C 03`, which a
/// build of W16 or before reads as a Have of a document it does not hold.
#[test]
fn the_canvas_statement_is_a_have_an_older_build_ignores() {
    let bytes = canvas_capability();
    let mut golden = vec![0x01, 0x12, 0x01, 0x08];
    golden.extend_from_slice(&[0; 14]);
    golden.extend_from_slice(&[0x0c, 0x03, 0x02, 0x00, 0x00]);
    assert_eq!(bytes, golden);
    let Ok(Frame::ResourceHave { document, version }) = Frame::decode(&bytes) else {
        panic!("an older build does not read it as a Have");
    };
    assert!(version.is_none());
    assert_eq!(document.as_uuid().get_version_num(), 0);
    assert_ne!(bytes, capability());
    assert_ne!(bytes, view_capability());
}

/// W17: only the canvas statement says the peer reads a canvas; the view
/// statement alone leaves a member on a canvas cut to "away". Undo the
/// check in `Session::incoming` and a W16 peer is sent payloads it refuses.
#[test]
fn only_the_canvas_statement_lets_a_canvas_through() {
    let mut session = bare_session();
    assert_eq!(
        session.incoming(&view_capability(), None, || true, |_| true),
        Some(true)
    );
    assert!(session.queue.is_extended());
    assert!(!session.queue.is_canvas(), "the view statement alone");
    assert_eq!(
        session.incoming(&canvas_capability(), None, || true, |_| true),
        Some(true)
    );
    assert!(session.queue.is_canvas());
    // The canvas statement leaves first: on its own it already means the
    // peer reads the view payload, so a catch-up enabled by it goes whole.
    let mut fresh = bare_session();
    assert_eq!(
        fresh.incoming(&canvas_capability(), None, || true, |_| true),
        Some(true)
    );
    assert!(fresh.queue.is_canvas() && fresh.queue.is_extended());
}
