// SPDX-License-Identifier: MPL-2.0
use super::*;
use koru_store_core::ProfileId;
use koru_store_core::collaboration::{Actor, BindingEvidenceId, Generation};
use koru_store_core::presence::envelope::SourceMeta;
use std::cell::Cell;

fn id(n: u128) -> PresenceId {
    PresenceId::from_u128(n)
}
fn workspace() -> WorkspaceId {
    WorkspaceId::from_uuid(id(1))
}
fn document() -> DocumentId {
    DocumentId::from_uuid(id(2))
}
fn allocation(window: PresenceId, sub: u128) -> SourceAllocation {
    SourceAllocation {
        receive_owner: id(10),
        subscription: id(sub),
        metadata: SourceMeta {
            workspace: workspace(),
            document: document(),
            window,
            actor: Actor {
                profile: ProfileId::from_uuid(id(4)),
                device: [5; 16],
                binding: BindingEvidenceId([6; 32]),
            },
            generation: Generation::Initial,
            endpoint: [7; 32],
            member: None,
        },
    }
}
fn joined(window: PresenceId, sub: u128) -> ProtocolMessage {
    ProtocolMessage::JoinResponseOk {
        crdt: CrdtType::LoroEphemeralStore,
        room_id: room_name(document()),
        permission: Permission::Write,
        version: vec![],
        extra: Some(allocation(window, sub).encode().unwrap()),
    }
}
fn active() -> State {
    let mut state = State::new(id(3)).unwrap();
    state.join(workspace(), document()).unwrap();
    state.receive(joined(id(3), 11)).unwrap();
    state
}
fn selection(privacy: u64) -> Publication {
    Publication::Selection {
        privacy,
        state: PresenceV1::OnlineOnly,
    }
}
fn own(message: ProtocolMessage) -> OwnRequest {
    match message {
        ProtocolMessage::DocUpdate {
            crdt: CrdtType::LoroEphemeralStore,
            updates,
            ..
        } => {
            assert_eq!(updates.len(), 1);
            OwnRequest::decode(&updates[0]).unwrap()
        }
        _ => panic!("expected one ephemeral update"),
    }
}

#[test]
fn cancelled_pending_join_waits_for_its_reply_before_same_room_rejoin() {
    let mut state = State::new(id(3)).unwrap();
    state.join(workspace(), document()).unwrap();
    state.leave(document());
    assert!(state.join(workspace(), document()).is_err());
    assert!(state.receive(joined(id(3), 11)).unwrap().is_none());
    assert!(
        state
            .publication(document(), selection(0), || true)
            .is_err()
    );
    state.join(workspace(), document()).unwrap();
    let event = state.receive(joined(id(3), 12)).unwrap().unwrap();
    assert!(matches!(event, Event::Joined { allocation, .. } if allocation.subscription == id(12)));
    assert_eq!(
        own(state
            .publication(document(), selection(0), || true)
            .unwrap())
        .subscription,
        id(12)
    );
}

#[test]
fn queued_candidate_keeps_original_subscription_and_connection_incarnation() {
    let mut state = State::new(id(3)).unwrap();
    state.join(workspace(), document()).unwrap();
    let source = match state.receive(joined(id(3), 11)).unwrap().unwrap() {
        Event::Joined { source, .. } => source,
        _ => panic!("joined source expected"),
    };
    let queued = source.selection(0, PresenceV1::OnlineOnly);
    state.leave(document());
    state.join(workspace(), document()).unwrap();
    let replacement_source = match state.receive(joined(id(3), 12)).unwrap().unwrap() {
        Event::Joined { source, .. } => source,
        _ => panic!("joined source expected"),
    };
    let emitted = Cell::new(false);
    assert!(
        state
            .publication_with(
                queued,
                || true,
                |_| {
                    emitted.set(true);
                    Ok(())
                }
            )
            .is_err()
    );
    assert!(!emitted.get());
    assert_eq!(state.rooms[&room_name(document())].sequence, 0);
    let message = state
        .publication_with(
            replacement_source.selection(0, PresenceV1::OnlineOnly),
            || true,
            |_| Ok(()),
        )
        .unwrap();
    assert_eq!(own(message).subscription, id(12));
    // Even a server response reusing every wire ID cannot rebind an old
    // candidate onto another locally owned connection incarnation.
    let mut other_connection = active();
    assert!(
        other_connection
            .publication_with(
                source.selection(0, PresenceV1::OnlineOnly),
                || true,
                |_| panic!("old connection candidate must not emit")
            )
            .is_err()
    );
}

#[test]
fn active_join_cannot_be_overwritten_and_a_late_room_error_does_not_end_a_pending_join() {
    for reply_before_error in [false, true] {
        let mut state = active();
        assert!(state.join(workspace(), document()).is_err());
        assert_eq!(
            state.rooms[&room_name(document())]
                .allocation
                .as_ref()
                .unwrap()
                .subscription,
            id(11)
        );
        state.leave(document());
        state.join(workspace(), document()).unwrap();
        if reply_before_error {
            state.receive(joined(id(3), 12)).unwrap();
        }
        state
            .join(workspace(), DocumentId::from_uuid(id(90)))
            .unwrap();
        let old_control = ProtocolMessage::RoomError {
            crdt: CrdtType::LoroEphemeralStore,
            room_id: room_name(document()),
            code: RoomErrorCode::RejoinSuggested,
            message: String::new(),
        };
        let other = state.rooms.len();
        if reply_before_error {
            // Joined: the error is this subscription's, and ends this room
            // alone, as a refused join; the other room and the connection go
            // on, and the room can be joined again.
            assert!(matches!(
                state.receive(old_control).unwrap(),
                Some(Event::JoinRefused { .. })
            ));
            assert_eq!(state.rooms.len(), other - 1);
            assert!(
                state
                    .publication(document(), selection(0), || true)
                    .is_err()
            );
            state.join(workspace(), document()).unwrap();
        } else {
            // Unanswered: possibly an older subscription's; the Join stands.
            assert!(state.receive(old_control).unwrap().is_none());
            assert_eq!(state.rooms.len(), other);
            assert!(state.receive(joined(id(3), 12)).unwrap().is_some());
        }
        assert!(!state.retired);
    }
}

#[test]
fn allocation_pins_workspace_document_window_and_requires_positive_typed_extra() {
    for altered in 0..4 {
        let mut state = State::new(id(3)).unwrap();
        state.join(workspace(), document()).unwrap();
        let mut response = joined(id(3), 11);
        if let ProtocolMessage::JoinResponseOk { extra, .. } = &mut response {
            if altered == 3 {
                *extra = None;
            } else {
                let mut alloc = allocation(id(3), 11);
                match altered {
                    0 => alloc.metadata.workspace = WorkspaceId::from_uuid(id(90)),
                    1 => alloc.metadata.document = DocumentId::from_uuid(id(91)),
                    _ => alloc.metadata.window = id(92),
                }
                *extra = Some(alloc.encode().unwrap());
            }
        }
        assert!(state.receive(response).is_err());
        assert!(
            state
                .publication(document(), selection(0), || true)
                .is_err()
        );
    }
    let mut first = State::new(id(3)).unwrap();
    for doc in [document(), DocumentId::from_uuid(id(8))] {
        let request = first.join(workspace(), doc).unwrap();
        match request {
            ProtocolMessage::JoinRequest {
                crdt: CrdtType::LoroEphemeralStore,
                auth,
                version,
                ..
            } => {
                assert_eq!(JoinAuth::decode(&auth).unwrap().window, id(3));
                assert!(version.is_empty());
            }
            _ => panic!("ephemeral join expected"),
        }
    }
    let mut second = State::new(id(9)).unwrap();
    second.join(workspace(), document()).unwrap();
    assert!(second.receive(joined(id(3), 11)).is_err());
}

#[test]
fn final_lease_privacy_recheck_precedes_sequence_and_stale_callbacks_are_not_relabeled() {
    let mut state = active();
    let eligibility = Cell::new(true);
    let queued = selection(0);
    eligibility.set(false); // source restored/hidden after command capture
    assert!(
        state
            .publication(document(), queued, || eligibility.get())
            .is_err()
    );
    assert_eq!(state.rooms[&room_name(document())].sequence, 0);
    let clear = own(state
        .publication(document(), Publication::Clear { privacy: 1 }, || true)
        .unwrap());
    assert!(matches!(
        clear.change,
        OwnChange::Clear {
            sequence: 1,
            privacy: 1
        }
    ));
    let called = Cell::new(false);
    assert!(
        state
            .publication(document(), selection(0), || {
                called.set(true);
                true
            })
            .is_err()
    );
    assert!(!called.get());
    let update = own(state
        .publication(document(), selection(1), || true)
        .unwrap());
    assert!(matches!(
        update.change,
        OwnChange::Update {
            sequence: 2,
            privacy: 1,
            ..
        }
    ));
}

#[test]
fn final_serialized_check_or_emit_failure_never_consumes_a_clear_barrier() {
    let mut state = active();
    let source = state.source(document()).unwrap();
    let checks = Cell::new(0);
    let emitted = Cell::new(false);
    assert!(
        state
            .publication_with(
                source.clear(1),
                || {
                    checks.set(checks.get() + 1);
                    checks.get() == 1
                },
                |_| {
                    emitted.set(true);
                    Ok(())
                }
            )
            .is_err()
    );
    assert_eq!(checks.get(), 2);
    assert!(!emitted.get());
    assert_eq!(state.rooms[&room_name(document())].sequence, 0);
    assert_eq!(state.rooms[&room_name(document())].privacy, 0);
    assert!(
        state
            .publication(document(), selection(1), || true)
            .is_err()
    );
    assert!(
        state
            .publication_with(
                source.clear(1),
                || true,
                |_| Err(Error::bare(Code::StorageFailed))
            )
            .is_err()
    );
    assert_eq!(state.rooms[&room_name(document())].privacy, 0);
    let clear = own(state
        .publication(document(), Publication::Clear { privacy: 1 }, || true)
        .unwrap());
    assert!(matches!(
        clear.change,
        OwnChange::Clear {
            sequence: 1,
            privacy: 1
        }
    ));
}

#[test]
fn room_error_leave_retirement_and_counter_exhaustion_stop_publication() {
    let mut state = active();
    let event = state
        .receive(ProtocolMessage::RoomError {
            crdt: CrdtType::LoroEphemeralStore,
            room_id: room_name(document()),
            code: RoomErrorCode::Evicted,
            message: String::new(),
        })
        .unwrap();
    assert!(matches!(event, Some(Event::JoinRefused { .. })));
    assert!(!state.retired);
    assert!(
        state
            .publication(document(), selection(0), || true)
            .is_err()
    );
    let mut state = active();
    state.leave(document());
    assert!(
        state
            .publication(document(), selection(0), || true)
            .is_err()
    );
    let mut state = active();
    state
        .publication(document(), Publication::Retire { privacy: 0 }, || true)
        .unwrap();
    assert!(
        state
            .publication(document(), selection(0), || true)
            .is_err()
    );
    let mut state = active();
    state
        .rooms
        .get_mut(&room_name(document()))
        .unwrap()
        .sequence = u64::MAX - 1;
    assert!(
        state
            .publication(document(), selection(0), || true)
            .is_err()
    );
    assert!(state.exhausted);
}

#[test]
fn strict_preflight_refuses_foreign_crdt_fragments_acks_and_speculative_counts() {
    let mut state = active();
    let message = state
        .publication(document(), selection(0), || true)
        .unwrap();
    let mut bytes = encoding::encode(&message).unwrap();
    // Same frame shape but an actual server observation body for reception.
    if let ProtocolMessage::DocUpdate {
        room_id, batch_id, ..
    } = message
    {
        let observation = ServerObservation::Retired {
            owner: id(10),
            subscription: id(11),
        };
        bytes = encoding::encode(&ProtocolMessage::DocUpdate {
            crdt: CrdtType::LoroEphemeralStore,
            room_id,
            batch_id,
            updates: vec![observation.encode().unwrap()],
        })
        .unwrap();
    }
    assert!(decode(&bytes).is_ok());
    let mut foreign = bytes.clone();
    foreign[..4].copy_from_slice(&CrdtType::Loro.magic_bytes());
    assert!(decode(&foreign).is_err());
    let mut header = loro_protocol::bytes::BytesWriter::new();
    header.push_bytes(&CrdtType::LoroEphemeralStore.magic_bytes());
    header.push_var_bytes(room_name(document()).as_bytes());
    let header = header.finalize();
    let mut speculative = header.clone();
    speculative.push(MessageType::DocUpdate as u8);
    speculative.extend_from_slice(&[255, 255, 255, 255, 255, 255, 255, 255, 255, 1]);
    assert!(decode(&speculative).is_err());
    for tag in [
        MessageType::Ack,
        MessageType::DocUpdateFragmentHeader,
        MessageType::DocUpdateFragment,
    ] {
        let mut invalid = header.clone();
        invalid.push(tag as u8);
        assert!(decode(&invalid).is_err());
    }
    let mut trailing = bytes;
    trailing.push(0);
    assert!(decode(&trailing).is_err());
    assert!(decode(&vec![0; MAX_FRAME_BYTES + 1]).is_err());
}

#[test]
fn read_only_join_can_receive_but_never_publishes_and_room_capacity_does_not_evict() {
    let mut state = State::new(id(3)).unwrap();
    state.join(workspace(), document()).unwrap();
    let mut response = joined(id(3), 11);
    if let ProtocolMessage::JoinResponseOk { permission, .. } = &mut response {
        *permission = Permission::Read;
    }
    state.receive(response).unwrap();
    assert!(
        state
            .publication(document(), selection(0), || true)
            .is_err()
    );
    let observation = ServerObservation::Retired {
        owner: id(10),
        subscription: id(11),
    };
    assert!(matches!(
        state
            .receive(ProtocolMessage::DocUpdate {
                crdt: CrdtType::LoroEphemeralStore,
                room_id: room_name(document()),
                updates: vec![observation.encode().unwrap()],
                batch_id: BatchId([0; 8])
            })
            .unwrap(),
        Some(Event::Observation { .. })
    ));
    for n in 1..MAX_SOURCES_PER_CONNECTION {
        state
            .join(workspace(), DocumentId::from_uuid(id(n as u128 + 100)))
            .unwrap();
    }
    assert!(
        state
            .join(workspace(), DocumentId::from_uuid(id(1000)))
            .is_err()
    );
    assert_eq!(state.rooms.len(), MAX_SOURCES_PER_CONNECTION);
}
#[test]
#[ignore = "explicit disposable loopback handshake fixture; no Store"]
fn presence_upgrade_deadline_and_cancel_bound_stalled_or_slow_peer() {
    use std::{
        io::Write,
        net::{Ipv4Addr, TcpListener},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
        time::{Duration, Instant},
    };
    for (slow, cancel) in [(false, false), (true, false), (false, true)] {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let done = Arc::new(AtomicBool::new(false));
        let server_done = done.clone();
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(2);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline);
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("loopback accept: {error}"),
                }
            };
            stream
                .set_write_timeout(Some(Duration::from_millis(50)))
                .unwrap();
            let mut header = b"HTTP/1.1 101 Switching Protocols\r\n".iter();
            while !server_done.load(Ordering::Acquire) && Instant::now() < deadline {
                if slow && let Some(byte) = header.next() {
                    if stream.write_all(&[*byte]).is_err() {
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let cancelled = AtomicBool::new(false);
        let mut abort = None;
        let start = Instant::now();
        let result = PresenceConnection::open_cancellable(
            &Discovery {
                port,
                token: "isolated-fixture".into(),
                expires_at_millis: 0,
            },
            PresenceId::new_v4(),
            Duration::from_millis(150),
            || cancelled.load(Ordering::Acquire),
            |stream| {
                abort = Some(stream);
                if cancel {
                    cancelled.store(true, Ordering::Release);
                }
                true
            },
        );
        assert!(result.is_err());
        assert!(abort.is_some(), "abort must be registered before upgrade");
        assert!(start.elapsed() < Duration::from_secs(1));
        done.store(true, Ordering::Release);
        drop(abort);
        server.join().unwrap();
    }
}

/// REVIEW (adversarial, round 2): the Store's answer to a Join is itself a
/// presence frame written under the room's read check (`join_local` queues
/// the `JoinResponseOk` as a subscribed frame). When that check refuses (the
/// member was removed between the Join's turn and the write, or the
/// governance moved twice so the renewal went stale), the Store sends a
/// `RoomError` in place of the reply and nothing else for the room. This is
/// the first and only subscription of the room on this connection, so the
/// error can be no older subscription's; yet it is ignored, the Join stays
/// pending, and the worker waits out `JOIN_TIMEOUT` (15 s) and then ends the
/// whole presence connection, every other room with it.
#[test]
fn review_a_first_join_answered_only_by_a_room_error_is_reported() {
    let mut state = State::new(id(3)).unwrap();
    state.join(workspace(), document()).unwrap();
    let refused = ProtocolMessage::RoomError {
        crdt: CrdtType::LoroEphemeralStore,
        room_id: room_name(document()),
        code: RoomErrorCode::RejoinSuggested,
        message: String::new(),
    };
    assert!(
        state.receive(refused).unwrap().is_some(),
        "the only answer to a first Join was swallowed; the room stays pending"
    );
}
