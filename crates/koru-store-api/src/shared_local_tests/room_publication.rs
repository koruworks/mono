// SPDX-License-Identifier: MPL-2.0

use super::*;
use axum::extract::ws::Message;
use futures_util::{Sink, Stream, StreamExt};
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::sync::mpsc;

#[derive(Clone, Default)]
pub(crate) struct Wire {
    pub(crate) sent: Arc<Mutex<Vec<Vec<u8>>>>,
    stall: Arc<AtomicBool>,
}

impl Stream for Wire {
    type Item = ();
    fn poll_next(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<()>> {
        Poll::Pending
    }
}

impl Sink<Message> for Wire {
    type Error = ();
    fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
        Poll::Ready(Ok(()))
    }
    fn start_send(self: Pin<&mut Self>, message: Message) -> Result<(), ()> {
        if let Message::Binary(bytes) = message {
            self.sent.lock().unwrap().push(bytes.to_vec());
        }
        Ok(())
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
        if self.stall.load(Ordering::SeqCst) {
            Poll::Pending
        } else {
            Poll::Ready(Ok(()))
        }
    }
    fn poll_close(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), ()>> {
        self.poll_flush(cx)
    }
}

fn packet(room: &Room, value: u8) -> Vec<u8> {
    loro_protocol::encoding::encode(&ProtocolMessage::DocUpdate {
        crdt: CrdtType::Loro,
        room_id: room.to_id(),
        updates: vec![vec![value]],
        batch_id: BatchId([value; 8]),
    })
    .unwrap()
}

fn queue(
    f: &Fixture,
    room: Room,
    values: &[u8],
) -> (
    crate::rooms::ConnectionId,
    mpsc::UnboundedReceiver<crate::rooms::QueuedFrame>,
) {
    let permit = {
        let mut store = f.store();
        let target = protocol::resolve(&mut store.local_client(), &room)
            .unwrap()
            .unwrap();
        store
            .local_client()
            .prepare_local_read_publication(target.workspace, target.document)
            .unwrap()
    };
    let who = f.state.rooms.next_connection();
    let (sender, receiver) = mpsc::unbounded_channel();
    assert!(f.state.rooms.join_with_read(
        room.clone(),
        who,
        sender,
        values.iter().map(|value| packet(&room, *value)).collect(),
        Some(permit)
    ));
    (who, receiver)
}

fn messages(wire: &Wire) -> Vec<ProtocolMessage> {
    wire.sent
        .lock()
        .unwrap()
        .iter()
        .map(|bytes| loro_protocol::encoding::try_decode(bytes).unwrap())
        .collect()
}

fn hint(message: &ProtocolMessage) -> bool {
    matches!(
        message,
        ProtocolMessage::RoomError {
            code: loro_protocol::protocol::RoomErrorCode::RejoinSuggested,
            ..
        }
    )
}

#[tokio::test]
async fn a_fallible_slot_admission_is_fatal_without_retrying_an_empty_body() {
    #[derive(Default)]
    struct Fails {
        attempted: Vec<Vec<u8>>,
    }
    impl Sink<Message> for Fails {
        type Error = ();
        fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
            Poll::Ready(Ok(()))
        }
        fn start_send(mut self: Pin<&mut Self>, message: Message) -> Result<(), ()> {
            if let Message::Binary(bytes) = message {
                self.attempted.push(bytes.to_vec());
            }
            Err(())
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
            panic!("failed admission must not flush")
        }
        fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
            Poll::Ready(Ok(()))
        }
    }
    let f = Fixture::new();
    let (_, mut frames) = queue(&f, Room::Document(f.page), &[1]);
    let mut sink = Fails::default();
    assert!(
        crate::routes::sync::write_frame(&mut sink, &f.state, frames.try_recv().unwrap())
            .await
            .is_err()
    );
    assert_eq!(
        sink.attempted.len(),
        1,
        "transport failure is not stale authority"
    );
    assert!(!sink.attempted[0].is_empty());
}

#[tokio::test]
async fn a_stalled_flush_may_finish_one_admitted_slot_but_not_the_queued_tail() {
    let f = Fixture::new();
    let (_, mut frames) = queue(&f, Room::Document(f.page), &[1, 2, 3]);
    let wire = Wire::default();
    wire.stall.store(true, Ordering::SeqCst);
    let (mut sink, _stream) = wire.clone().split();
    {
        let first =
            crate::routes::sync::write_frame(&mut sink, &f.state, frames.try_recv().unwrap());
        futures_util::pin_mut!(first);
        assert!(futures_util::poll!(&mut first).is_pending());
        assert_eq!(
            messages(&wire).len(),
            1,
            "exactly one actual SplitSink slot reached the underlying sink"
        );
        // No Store/authority guard survives the stalled flush.
        assert!(f.state.store.try_lock().is_ok());
        f.keys.current.store(false, Ordering::SeqCst);
        wire.stall.store(false, Ordering::SeqCst);
        first.await.unwrap();
    }
    for _ in 0..2 {
        crate::routes::sync::write_frame(&mut sink, &f.state, frames.try_recv().unwrap())
            .await
            .unwrap();
    }
    let sent = messages(&wire);
    assert_eq!(
        sent.len(),
        2,
        "one admitted data frame and one coalesced hint, never the queued tail"
    );
    assert!(
        matches!(&sent[0], ProtocolMessage::DocUpdate { updates, .. } if updates == &vec![vec![1]])
    );
    assert!(hint(&sent[1]));
}

#[tokio::test]
async fn leave_and_rejoin_cannot_transfer_the_old_queue_to_the_new_incarnation() {
    let f = Fixture::new();
    let room = Room::Document(f.page);
    let (who, mut old) = queue(&f, room.clone(), &[1]);
    f.state.rooms.leave(&room, who);
    let (_, mut new) = queue(&f, room, &[2]);
    let wire = Wire::default();
    let (mut sink, _stream) = wire.clone().split();
    crate::routes::sync::write_frame(&mut sink, &f.state, old.try_recv().unwrap())
        .await
        .unwrap();
    assert!(messages(&wire).is_empty());
    crate::routes::sync::write_frame(&mut sink, &f.state, new.try_recv().unwrap())
        .await
        .unwrap();
    assert!(
        matches!(&messages(&wire)[0], ProtocolMessage::DocUpdate { updates, .. } if updates == &vec![vec![2]])
    );
}

#[tokio::test]
async fn shared_binding_loss_does_not_stop_an_unrelated_private_room() {
    let f = Fixture::new();
    let (_, mut shared) = queue(&f, Room::Document(f.page), &[1]);
    let (_, mut private) = queue(&f, Room::Document(f.private_page), &[2]);
    f.keys.current.store(false, Ordering::SeqCst);
    let wire = Wire::default();
    let (mut sink, _stream) = wire.clone().split();
    crate::routes::sync::write_frame(&mut sink, &f.state, shared.try_recv().unwrap())
        .await
        .unwrap();
    crate::routes::sync::write_frame(&mut sink, &f.state, private.try_recv().unwrap())
        .await
        .unwrap();
    let sent = messages(&wire);
    assert_eq!(sent.len(), 2);
    assert!(hint(&sent[0]));
    assert!(
        matches!(&sent[1], ProtocolMessage::DocUpdate { updates, .. } if updates == &vec![vec![2]])
    );
}

#[tokio::test]
async fn viewer_read_survives_new_admission_but_old_governance_queue_does_not() {
    let f = Fixture::new();
    let (editor, grant) = f.member(Role::Editor);
    f.act_as(editor);
    let (old_who, mut old) = queue(&f, Room::Document(f.page), &[1]);
    let change = f.sign(
        &[grant],
        Action::SetRole {
            target: editor,
            expected: Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(grant),
            },
            role: Role::Viewer,
        },
    );
    f.store()
        .apply_governance_fact(&change, f.keys.as_ref(), at())
        .unwrap();
    let wire = Wire::default();
    let (mut sink, _stream) = wire.clone().split();
    crate::routes::sync::write_frame(&mut sink, &f.state, old.try_recv().unwrap())
        .await
        .unwrap();
    assert!(hint(&messages(&wire)[0]));
    f.state.rooms.leave(&Room::Document(f.page), old_who);
    let (_, mut fresh) = queue(&f, Room::Document(f.page), &[2]);
    crate::routes::sync::write_frame(&mut sink, &f.state, fresh.try_recv().unwrap())
        .await
        .unwrap();
    assert!(
        matches!(&messages(&wire)[1], ProtocolMessage::DocUpdate { updates, .. } if updates == &vec![vec![2]])
    );
    assert_eq!(
        acked(&f.update(&f.page_room(), f.type_into_page("refused"))),
        UpdateStatusCode::PermissionDenied
    );
}

#[tokio::test]
async fn normal_typing_and_unrelated_catalog_activity_do_not_cause_rejoin() {
    let f = Fixture::new();
    let room = Room::Document(f.page);
    let (_, mut frames) = queue(&f, room.clone(), &[]);
    let wire = Wire::default();
    let (mut sink, _stream) = wire.clone().split();
    for i in 0..24 {
        let bytes = f.type_into_page("x");
        assert_eq!(
            acked(&f.update(&f.page_room(), bytes.clone())),
            UpdateStatusCode::Ok
        );
        // This real best-effort tab-open projection writes the same catalog
        // connection. It must refresh the ORIGINAL basis, not rejoin.
        f.store()
            .touch(f.private, Timestamp::from_millis(at().millis() + i));
        let message = ProtocolMessage::DocUpdate {
            crdt: CrdtType::Loro,
            room_id: room.to_id(),
            updates: vec![bytes],
            batch_id: BatchId([7; 8]),
        };
        assert_eq!(
            f.state.rooms.broadcast(
                &room,
                crate::rooms::ConnectionId(u64::MAX),
                loro_protocol::encoding::encode(&message).unwrap()
            ),
            1
        );
        crate::routes::sync::write_frame(&mut sink, &f.state, frames.try_recv().unwrap())
            .await
            .unwrap();
    }
    let sent = messages(&wire);
    assert_eq!(sent.len(), 24);
    assert!(
        sent.iter()
            .all(|message| matches!(message, ProtocolMessage::DocUpdate { .. }))
    );
    assert_eq!(f.state.rooms.subscribers(&room), 1);
}

#[tokio::test]
async fn private_queued_bytes_do_not_cross_a_later_shared_activation() {
    let f = Fixture::new();
    let (_, mut frames) = queue(&f, Room::Document(f.private_page), &[1, 2]);
    let basis = ActivationBasis {
        workspace: f.private,
        actor: f.owner.clone(),
        authority_id: [6; 32],
    };
    {
        let mut store = f.store();
        let mut prep = store
            .begin_sealed_activation(
                basis.clone(),
                [9; 16],
                DocumentId::new(),
                f.keys.as_ref(),
                at(),
            )
            .unwrap()
            .decode()
            .unwrap();
        while let Some(id) = prep.next_resource() {
            let captured = store
                .capture_sealed_content(&basis, id, f.keys.as_ref())
                .unwrap();
            prep.extract(captured, &NoReferences).unwrap();
        }
        prep.enable_invitations(reference(f.owner.profile, f.owner.device))
            .unwrap();
        let body = prep.signing_body().unwrap();
        let genesis = SignedGenesis {
            signature: signature(&SignedGenesis::signing_bytes(&body).unwrap()),
            body,
        };
        let sealed = prep.stage(genesis, f.keys.as_ref(), at()).unwrap();
        store
            .commit_sealed_activation(&sealed, f.keys.as_ref())
            .unwrap();
    }
    let wire = Wire::default();
    let (mut sink, _stream) = wire.clone().split();
    for _ in 0..2 {
        crate::routes::sync::write_frame(&mut sink, &f.state, frames.try_recv().unwrap())
            .await
            .unwrap();
    }
    let sent = messages(&wire);
    assert_eq!(sent.len(), 1);
    assert!(
        hint(&sent[0]),
        "no pre-activation payload or repeated hints"
    );
}
