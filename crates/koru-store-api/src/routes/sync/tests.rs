// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::service::Store;
use koru_store_core::{Locale, Scope};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use std::sync::mpsc as std_mpsc;
use std::time::Duration;

#[test]
fn sync_join_registration_and_initial_frames_cannot_miss_a_serialized_invalidation() {
    let bound = Duration::from_secs(10);
    let mut store = Store::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let profile = store
        .create_profile("Owner", None, None, Locale::default(), Timestamp::now())
        .unwrap();
    let workspace = store
        .create_workspace(profile.id, "Private", Timestamp::now())
        .unwrap()
        .id;
    let state = Arc::new(AppState::new(store, "memory".into(), "join-race".into(), 1));
    let room = Room::Manifest(workspace);
    let who = state.rooms.next_connection();
    let (outgoing, mut received) = mpsc::unbounded_channel();
    let (captured_tx, captured_rx) = std_mpsc::channel();
    let (release_tx, release_rx) = std_mpsc::channel();
    let (finished_tx, finished_rx) = std_mpsc::channel();
    let joining = state.clone();
    let request = ProtocolMessage::JoinRequest {
        crdt: CrdtType::Loro,
        room_id: room.to_id(),
        auth: vec![],
        version: vec![],
    };
    let join = std::thread::spawn(move || {
        JOIN_SNAPSHOT_HOOK.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                captured_tx.send(()).unwrap();
                release_rx.recv_timeout(bound).unwrap();
            }))
        });
        let caller = Caller {
            scopes: vec![Scope::ReadDocuments],
            label: "join fixture".into(),
        };
        let result = handle_and_register(&joining, &caller, request, who, &outgoing);
        finished_tx.send(result.is_ok()).unwrap();
    });
    captured_rx.recv_timeout(bound).unwrap();
    assert!(
        state.store.try_lock().is_err(),
        "snapshot publication released Store before room registration"
    );
    assert_eq!(state.rooms.subscribers(&room), 0);
    assert!(received.try_recv().is_err());
    let (invalidation_tx, invalidation_rx) = std_mpsc::channel();
    let activating = state.clone();
    let target = room.clone();
    let activation = std::thread::spawn(move || {
        // The real activation worker holds this same Store serialization
        // guard through durable commit and its payload-free invalidation.
        let _store = activating.store.lock().unwrap();
        activating
            .rooms
            .broadcast(&target, crate::rooms::ConnectionId(u64::MAX), vec![99]);
        invalidation_tx.send(()).unwrap();
    });
    release_tx.send(()).unwrap();
    assert!(finished_rx.recv_timeout(bound).unwrap());
    invalidation_rx.recv_timeout(bound).unwrap();
    let reply = received.try_recv().unwrap();
    let catchup = received.try_recv().unwrap();
    assert_ne!(reply, vec![99]);
    assert_ne!(catchup, vec![99]);
    assert_eq!(
        received.try_recv().unwrap(),
        vec![99],
        "invalidation overtook initial reply/catchup"
    );
    assert!(received.try_recv().is_err());
    join.join().unwrap();
    activation.join().unwrap();
}
