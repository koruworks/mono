// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::ProfileId;
use koru_store_core::collaboration::BindingEvidenceId;
use koru_store_core::presence::{FollowTarget, Pointer, PresenceV1, TextEndpoint};

fn workspace() -> WorkspaceId {
    WorkspaceId::from_uuid(PresenceId::from_bytes([3; 16]))
}
fn document() -> DocumentId {
    DocumentId::from_uuid(PresenceId::from_bytes([4; 16]))
}
fn actor(byte: u8) -> Actor {
    Actor {
        profile: ProfileId::from_uuid(PresenceId::from_bytes([byte; 16])),
        device: [byte; 16],
        binding: BindingEvidenceId([byte; 32]),
    }
}
fn metadata(window: u8, who: u8) -> SourceMeta {
    SourceMeta {
        workspace: workspace(),
        document: document(),
        window: PresenceId::from_bytes([window; 16]),
        actor: actor(who),
        generation: Generation::Initial,
        endpoint: [who; 32],
        member: None,
    }
}

/// A caret at the start of a fresh text container.
fn caret() -> Presence {
    let doc = loro::LoroDoc::new();
    let text = doc.get_text("t");
    text.insert(0, "héllo").unwrap();
    let cursor = text
        .get_cursor(1, loro::cursor::Side::default())
        .unwrap()
        .encode();
    let node = PresenceId::from_bytes([9; 16]);
    let endpoint = TextEndpoint::new(node, &cursor).unwrap();
    PresenceV1::Text {
        anchor: endpoint.clone(),
        focus: endpoint,
    }
    .into()
}

/// A local window: its connection, its frames, its allocation.
struct Window {
    who: ConnectionId,
    frames: mpsc::UnboundedReceiver<QueuedFrame>,
    sender: mpsc::UnboundedSender<QueuedFrame>,
    subscription: PresenceId,
}

fn open(hub: &Hub, who: u64, window: u8, person: u8) -> Window {
    let (sender, mut frames) = mpsc::unbounded_channel();
    let who = ConnectionId(who);
    hub.join_local(
        who,
        &sender,
        Subscription::speaking(Room::Document(document()), None, CRDT),
        workspace(),
        document(),
        metadata(window, person),
        Instant::now(),
    )
    .unwrap();
    let reply = frames.try_recv().unwrap();
    let Ok(ProtocolMessage::JoinResponseOk { extra, .. }) = loro_protocol::encoding::decode(&reply)
    else {
        panic!("not a join response");
    };
    let allocation = SourceAllocation::decode(&extra.unwrap()).unwrap();
    Window {
        who,
        frames,
        sender,
        subscription: allocation.subscription,
    }
}

/// Every observation waiting for a window, decoded.
fn observed(window: &mut Window) -> Vec<ServerObservation> {
    let mut out = Vec::new();
    while let Ok(frame) = window.frames.try_recv() {
        let Ok(ProtocolMessage::DocUpdate { updates, .. }) =
            loro_protocol::encoding::decode(&frame)
        else {
            panic!("not an observation");
        };
        out.push(ServerObservation::decode(&updates[0]).unwrap());
    }
    out
}

fn update(subscription: PresenceId, sequence: u64, privacy: u64) -> OwnRequest {
    OwnRequest {
        subscription,
        change: OwnChange::Update {
            sequence,
            privacy,
            state: caret(),
        },
    }
}

/// What the app's receiving model accepts (`koru-workspace`'s
/// `DocumentPresence`): an admission, then sequences that only grow, an
/// Update at the current privacy, a Clear at a newer one.
fn replay_as_the_app_would(observations: &[ServerObservation]) -> Result<(), String> {
    let mut state: HashMap<(PresenceId, PresenceId), (u64, u64)> = HashMap::new();
    for observation in observations {
        match observation {
            ServerObservation::Admitted {
                owner,
                subscription,
                ..
            } => {
                if state.insert((*owner, *subscription), (0, 0)).is_some() {
                    return Err("admitted twice".into());
                }
            }
            ServerObservation::Update {
                owner,
                subscription,
                sequence,
                privacy,
                ..
            } => {
                let (last, current) = state
                    .get_mut(&(*owner, *subscription))
                    .ok_or("update before admission")?;
                if *sequence <= *last || *privacy != *current {
                    return Err(format!("stale update {sequence}/{privacy}"));
                }
                *last = *sequence;
            }
            ServerObservation::Clear {
                owner,
                subscription,
                sequence,
                privacy,
            } => {
                let (last, current) = state
                    .get_mut(&(*owner, *subscription))
                    .ok_or("clear before admission")?;
                if *sequence <= *last || *privacy <= *current {
                    return Err(format!("stale clear {sequence}/{privacy}"));
                }
                *last = *sequence;
                *current = *privacy;
            }
            ServerObservation::Retired {
                owner,
                subscription,
            } => {
                state.remove(&(*owner, *subscription));
            }
        }
    }
    Ok(())
}

#[test]
fn a_window_sees_the_others_but_never_itself() {
    let hub = Hub::default();
    let mut a = open(&hub, 1, 11, 1);
    let mut b = open(&hub, 2, 12, 2);
    // B's catch-up named A; A was told of B.
    let a_saw = observed(&mut a);
    assert!(
        matches!(&a_saw[..], [ServerObservation::Admitted { metadata, .. }] if metadata.actor == actor(2))
    );
    hub.change_local(
        a.who,
        document(),
        update(a.subscription, 1, 0),
        Instant::now(),
    )
    .unwrap();
    assert!(
        observed(&mut a).is_empty(),
        "a window is not sent its own caret"
    );
    let b_saw = observed(&mut b);
    assert!(matches!(
        b_saw.last(),
        Some(ServerObservation::Update { sequence: 1, .. })
    ));
    replay_as_the_app_would(&b_saw).unwrap();
}

/// The decisive guard: a frame that names a source this connection was not
/// allocated, another window's or another member's, changes nothing.
#[test]
fn a_frame_naming_another_source_is_refused() {
    let hub = Hub::default();
    let a = open(&hub, 1, 11, 1);
    let b = open(&hub, 2, 12, 2);
    let mut c = open(&hub, 3, 13, 3);
    observed(&mut c);
    // A speaks with B's subscription.
    assert_eq!(
        hub.change_local(
            a.who,
            document(),
            update(b.subscription, 1, 0),
            Instant::now()
        ),
        Err(Refused::Unknown)
    );
    // Nor a remote member's source, by its handle.
    let hub = Arc::new(hub);
    let mut remote = peer(&hub, 4);
    remote
        .receive(&live(1, LiveOperation::Admit), Instant::now(), |_| true)
        .unwrap();
    let ServerObservation::Admitted { subscription, .. } = observed(&mut c)[0].clone() else {
        panic!("no admission");
    };
    assert_eq!(
        hub.change_local(
            a.who,
            document(),
            update(subscription, 1, 0),
            Instant::now()
        ),
        Err(Refused::Unknown)
    );
    assert!(observed(&mut c).is_empty(), "nobody saw a change");
    drop(b);
}

/// The decisive guard: an old sequence or an old privacy never revives a
/// caret, and a retired source's handle names nothing.
#[test]
fn old_sequences_do_not_revive_a_caret() {
    let hub = Hub::default();
    let a = open(&hub, 1, 11, 1);
    let mut b = open(&hub, 2, 12, 2);
    let now = Instant::now();
    hub.change_local(a.who, document(), update(a.subscription, 5, 0), now)
        .unwrap();
    assert_eq!(
        hub.change_local(a.who, document(), update(a.subscription, 5, 0), now),
        Err(Refused::Stale)
    );
    assert_eq!(
        hub.change_local(a.who, document(), update(a.subscription, 3, 0), now),
        Err(Refused::Stale)
    );
    let clear = OwnRequest {
        subscription: a.subscription,
        change: OwnChange::Clear {
            sequence: 6,
            privacy: 1,
        },
    };
    hub.change_local(a.who, document(), clear, now).unwrap();
    // A position captured before the Clear, sent late, is refused.
    assert_eq!(
        hub.change_local(a.who, document(), update(a.subscription, 7, 0), now),
        Err(Refused::Stale)
    );
    let retire = OwnRequest {
        subscription: a.subscription,
        change: OwnChange::Retire {
            sequence: 7,
            privacy: 1,
        },
    };
    hub.change_local(a.who, document(), retire, now).unwrap();
    assert_eq!(
        hub.change_local(a.who, document(), update(a.subscription, 8, 1), now),
        Err(Refused::Unknown)
    );
    let saw = observed(&mut b);
    replay_as_the_app_would(&saw).unwrap();
    assert!(matches!(
        saw.last(),
        Some(ServerObservation::Retired { .. })
    ));
}

/// A window that joins late is brought to where each source stands, in an
/// order the app's model accepts: the Clear that set the privacy, then the
/// last Update.
#[test]
fn a_late_window_catches_up_in_an_order_the_app_accepts() {
    let hub = Hub::default();
    let a = open(&hub, 1, 11, 1);
    let now = Instant::now();
    hub.change_local(a.who, document(), update(a.subscription, 1, 0), now)
        .unwrap();
    let clear = OwnRequest {
        subscription: a.subscription,
        change: OwnChange::Clear {
            sequence: 2,
            privacy: 3,
        },
    };
    hub.change_local(a.who, document(), clear, now).unwrap();
    hub.change_local(a.who, document(), update(a.subscription, 9, 3), now)
        .unwrap();
    let mut late = open(&hub, 2, 12, 2);
    let saw = observed(&mut late);
    assert_eq!(saw.len(), 3, "{saw:?}");
    replay_as_the_app_would(&saw).unwrap();
    assert!(matches!(
        saw[2],
        ServerObservation::Update {
            sequence: 9,
            privacy: 3,
            ..
        }
    ));
}

#[test]
fn a_closed_window_retires() {
    let hub = Hub::default();
    let a = open(&hub, 1, 11, 1);
    let mut b = open(&hub, 2, 12, 2);
    observed(&mut b);
    hub.close(a.who);
    assert!(matches!(
        &observed(&mut b)[..],
        [ServerObservation::Retired { .. }]
    ));
    assert_eq!(hub.sources(document()), 1);
    drop(b.sender);
}

fn live(subscription: u128, operation: LiveOperation) -> Vec<u8> {
    LiveObservation {
        document: document(),
        window: PresenceId::from_bytes([21; 16]),
        subscription: PresenceId::from_u128(subscription),
        operation,
    }
    .encode()
    .unwrap()
}

fn live_update(subscription: u128, sequence: u64, privacy: u64) -> Vec<u8> {
    live(
        subscription,
        LiveOperation::Change(OwnChange::Update {
            sequence,
            privacy,
            state: caret(),
        }),
    )
}

fn peer(hub: &Arc<Hub>, who: u8) -> RemotePresence {
    RemotePresence::new(
        hub.clone(),
        workspace(),
        actor(who),
        Generation::Initial,
        [who; 32],
        Some(MemberProfile {
            icon: None,
            name: format!("Person {who}"),
            color: None,
        }),
    )
}

/// A peer's source carries the session's proved actor and the name from
/// this side's governance; the frame names neither.
#[test]
fn a_peers_caret_reaches_a_window_under_the_sessions_identity() {
    let hub = Arc::new(Hub::default());
    let mut window = open(&hub, 1, 11, 1);
    let mut remote = peer(&hub, 7);
    let now = Instant::now();
    remote
        .receive(&live(1, LiveOperation::Admit), now, |_| true)
        .unwrap();
    remote
        .receive(&live_update(1, 1, 0), now, |_| true)
        .unwrap();
    let saw = observed(&mut window);
    replay_as_the_app_would(&saw).unwrap();
    let ServerObservation::Admitted { metadata, .. } = &saw[0] else {
        panic!("{saw:?}");
    };
    assert_eq!(metadata.actor, actor(7));
    assert_eq!(metadata.endpoint, [7; 32]);
    assert_eq!(metadata.member.as_ref().unwrap().name, "Person 7");
    assert!(matches!(saw[1], ServerObservation::Update { .. }));
    // The session ends: the caret goes.
    drop(remote);
    assert!(matches!(
        &observed(&mut window)[..],
        [ServerObservation::Retired { .. }]
    ));
    assert_eq!(hub.sources(document()), 1);
}

/// The decisive guard on the wire: an admission must name a higher
/// subscription than any before it on the session, so a retired source never
/// comes back; old sequences change nothing.
#[test]
fn a_peers_old_subscription_or_sequence_never_revives_a_caret() {
    let hub = Arc::new(Hub::default());
    let mut window = open(&hub, 1, 11, 1);
    let mut remote = peer(&hub, 7);
    let now = Instant::now();
    remote
        .receive(&live(5, LiveOperation::Admit), now, |_| true)
        .unwrap();
    remote
        .receive(&live_update(5, 4, 0), now, |_| true)
        .unwrap();
    assert_eq!(
        remote.receive(&live_update(5, 4, 0), now, |_| true),
        Err(Refused::Stale)
    );
    assert_eq!(
        remote.receive(&live_update(5, 2, 0), now, |_| true),
        Err(Refused::Stale)
    );
    let retire = live(
        5,
        LiveOperation::Change(OwnChange::Retire {
            sequence: 5,
            privacy: 0,
        }),
    );
    remote.receive(&retire, now, |_| true).unwrap();
    assert_eq!(
        remote.receive(&live_update(5, 6, 0), now, |_| true),
        Err(Refused::Unknown)
    );
    assert_eq!(
        remote.receive(&live(5, LiveOperation::Admit), now, |_| true),
        Err(Refused::Stale)
    );
    assert_eq!(
        remote.receive(&live(4, LiveOperation::Admit), now, |_| true),
        Err(Refused::Stale)
    );
    let saw = observed(&mut window);
    replay_as_the_app_would(&saw).unwrap();
    assert_eq!(saw.len(), 3, "{saw:?}");
    assert_eq!(remote.active(), 0);
}

/// One peer cannot touch another peer's source, even by its live number,
/// and a document this side does not hold is refused before anything.
#[test]
fn a_peer_cannot_name_another_peers_source_or_an_unheld_document() {
    let hub = Arc::new(Hub::default());
    let mut window = open(&hub, 1, 11, 1);
    let mut first = peer(&hub, 7);
    let mut second = peer(&hub, 8);
    let now = Instant::now();
    first
        .receive(&live(1, LiveOperation::Admit), now, |_| true)
        .unwrap();
    observed(&mut window);
    assert_eq!(
        second.receive(&live_update(1, 1, 0), now, |_| true),
        Err(Refused::Unknown)
    );
    assert_eq!(
        second.receive(&live(1, LiveOperation::Admit), now, |_| false),
        Err(Refused::NotHeld)
    );
    assert!(observed(&mut window).is_empty());
    // The refused admission did not use up the number.
    second
        .receive(&live(1, LiveOperation::Admit), now, |_| true)
        .unwrap();
}

/// The flood limit: past the burst, frames are dropped before decoding;
/// the allowance comes back with time.
#[test]
fn a_flood_of_peer_frames_is_dropped_before_it_is_read() {
    let hub = Arc::new(Hub::default());
    let mut remote = peer(&hub, 7);
    let now = Instant::now();
    let mut malformed = 0;
    let mut flood = 0;
    for _ in 0..(RECEIVE_BURST + 50) {
        match remote.receive(b"garbage", now, |_| true) {
            Err(Refused::Malformed) => malformed += 1,
            Err(Refused::Flood) => flood += 1,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(malformed, RECEIVE_BURST);
    assert_eq!(flood, 50);
    let later = now + Duration::from_secs(1);
    assert_eq!(
        remote.receive(b"garbage", later, |_| true),
        Err(Refused::Malformed)
    );
}

#[test]
fn a_peer_is_capped_and_a_quiet_peer_source_expires() {
    let hub = Arc::new(Hub::default());
    let mut remote = peer(&hub, 7);
    let mut now = Instant::now();
    let admit = |number: u128, document: DocumentId| {
        LiveObservation {
            document,
            window: PresenceId::from_u128(1000 + number),
            subscription: PresenceId::from_u128(number),
            operation: LiveOperation::Admit,
        }
        .encode()
        .unwrap()
    };
    // A share of a few windows per document, across enough documents to
    // reach the session's own cap.
    let spread = |number: u128| {
        DocumentId::from_uuid(PresenceId::from_u128(
            7000 + (number - 1) / PEER_SOURCES_PER_DOCUMENT as u128,
        ))
    };
    for number in 1..=MAX_SOURCES_PER_CONNECTION as u128 {
        remote
            .receive(&admit(number, spread(number)), now, |_| true)
            .unwrap();
        now += Duration::from_millis(20);
    }
    assert_eq!(
        remote.receive(&admit(9999, document()), now, |_| true),
        Err(Refused::Capacity)
    );
    assert_eq!(
        remote.expire(now + REMOTE_SILENCE + Duration::from_secs(5)),
        128
    );
    assert_eq!(remote.active(), 0);
    assert_eq!(hub.sources(spread(1)), 0);
}

/// Other members together never take the places kept for this device's own
/// windows, however many of them there are.
#[test]
fn many_peers_never_take_the_places_kept_for_this_devices_windows() {
    let hub = Arc::new(Hub::default());
    let mut peers: Vec<RemotePresence> = (1..=40).map(|who| peer(&hub, who)).collect();
    let now = Instant::now();
    let mut admitted = 0;
    for (index, remote) in peers.iter_mut().enumerate() {
        for number in 1..=PEER_SOURCES_PER_DOCUMENT as u128 {
            let frame = LiveObservation {
                document: document(),
                window: PresenceId::from_u128(100 * index as u128 + number),
                subscription: PresenceId::from_u128(number),
                operation: LiveOperation::Admit,
            }
            .encode()
            .unwrap();
            if remote.receive(&frame, now, |_| true).is_ok() {
                admitted += 1;
            }
        }
    }
    assert_eq!(admitted, MAX_SESSIONS_PER_DOCUMENT - LOCAL_PLACES);
    for who in 0..LOCAL_PLACES as u64 {
        let (sender, _frames) = mpsc::unbounded_channel();
        hub.join_local(
            ConnectionId(who),
            &sender,
            Subscription::speaking(Room::Document(document()), None, CRDT),
            workspace(),
            document(),
            metadata(who as u8 + 1, 1),
            now,
        )
        .unwrap();
    }
}

/// Nothing goes to a peer until it has shown it understands presence; then
/// what is present is sent in an order its Store accepts, and changes follow.
#[tokio::test]
async fn the_publisher_is_silent_until_enabled_then_catches_up_validly() {
    let hub = Arc::new(Hub::default());
    let mut publisher = LivePublisher::new(hub.clone(), workspace());
    let a = open(&hub, 1, 11, 1);
    let now = Instant::now();
    let clear = OwnRequest {
        subscription: a.subscription,
        change: OwnChange::Clear {
            sequence: 4,
            privacy: 2,
        },
    };
    hub.change_local(a.who, document(), clear, now).unwrap();
    hub.change_local(a.who, document(), update(a.subscription, 9, 2), now)
        .unwrap();
    // The events so far reach a publisher that is not enabled: nothing.
    assert!(publisher.next().await.is_empty());
    assert!(publisher.next().await.is_empty());
    assert!(publisher.next().await.is_empty());
    let frames = publisher.enable();
    assert!(publisher.enable().is_empty(), "once");
    // Replayed through a receiving Store: all accepted.
    let receiver = Arc::new(Hub::default());
    let mut window = open(&receiver, 5, 15, 5);
    let mut remote = peer(&receiver, 1);
    for frame in &frames {
        remote
            .receive(&frame.encode().unwrap(), now, |_| true)
            .unwrap();
    }
    hub.change_local(a.who, document(), update(a.subscription, 10, 2), now)
        .unwrap();
    for frame in publisher.next().await {
        remote
            .receive(&frame.encode().unwrap(), now, |_| true)
            .unwrap();
    }
    hub.close(a.who);
    for frame in publisher.next().await {
        remote
            .receive(&frame.encode().unwrap(), now, |_| true)
            .unwrap();
    }
    let saw = observed(&mut window);
    replay_as_the_app_would(&saw).unwrap();
    assert!(matches!(
        saw.first(),
        Some(ServerObservation::Admitted { .. })
    ));
    assert!(matches!(
        saw.last(),
        Some(ServerObservation::Retired { .. })
    ));
    assert_eq!(saw.len(), 5, "{saw:?}");
}

#[test]
fn the_queue_keeps_only_the_latest_motion_and_every_boundary() {
    let mut queue = LiveQueue::default();
    let frame = |subscription: u128, operation| LiveObservation {
        document: document(),
        window: PresenceId::from_bytes([21; 16]),
        subscription: PresenceId::from_u128(subscription),
        operation,
    };
    let up = |sequence| {
        LiveOperation::Change(OwnChange::Update {
            sequence,
            privacy: 0,
            state: Presence::online(),
        })
    };
    assert!(queue.push([
        frame(1, LiveOperation::Admit),
        frame(1, up(1)),
        frame(1, up(2)),
        frame(2, up(1)),
        frame(1, up(3)),
        frame(
            1,
            LiveOperation::Change(OwnChange::Clear {
                sequence: 4,
                privacy: 1
            })
        ),
        frame(1, up(5)),
    ]));
    // Admit, the latest Update of 1 before its Clear, 2's Update, the Clear,
    // and the Update after it.
    assert_eq!(queue.len(), 5);
}

/// REVIEW (adversarial): one peer session may hold as many sources as a
/// document holds in all (both caps are 128), so one member, a Viewer
/// included, can fill a shared page's every slot with carets under its own
/// name; this device's own windows are then refused the page's presence
/// (the app reads `PayloadTooLarge` and keeps retrying), and so is every
/// other member's caret arriving here.
#[test]
fn review_one_peer_cannot_take_every_slot_of_a_document() {
    let hub = Arc::new(Hub::default());
    let mut remote = peer(&hub, 7);
    let mut now = Instant::now();
    for number in 1..=MAX_SOURCES_PER_CONNECTION as u128 {
        let frame = LiveObservation {
            document: document(),
            window: PresenceId::from_u128(1000 + number),
            subscription: PresenceId::from_u128(number),
            operation: LiveOperation::Admit,
        }
        .encode()
        .unwrap();
        // Paced under the flood limit, as an honest sender would be.
        let _ = remote.receive(&frame, now, |_| true);
        now += Duration::from_millis(20);
    }
    let (sender, _frames) = mpsc::unbounded_channel();
    let joined = hub.join_local(
        ConnectionId(1),
        &sender,
        Subscription::speaking(Room::Document(document()), None, CRDT),
        workspace(),
        document(),
        metadata(11, 1),
        now,
    );
    assert_eq!(
        joined,
        Ok(()),
        "one peer's sources locked this device's own window out of the page"
    );
}

/// REVIEW (adversarial): the live session's queue overflowing
/// (`live::presence::Session::queue`: clear, then `resync`) drops a Clear
/// still waiting to go. `resync` then retires the old subscription at the
/// privacy generation the peer never saw, which the peer refuses as stale;
/// the fresh admission for the same window is refused because the old one
/// is still active, and every later Update names a subscription the peer
/// does not know. The peer shows the old caret frozen for 60 s, then none
/// for the rest of the session.
#[tokio::test]
async fn review_a_resync_after_an_overflow_keeps_the_caret_alive() {
    let sending = Arc::new(Hub::default());
    let mut publisher = LivePublisher::new(sending.clone(), workspace());
    publisher.enable();
    let a = open(&sending, 1, 11, 1);
    let receiving = Arc::new(Hub::default());
    let mut window = open(&receiving, 5, 15, 5);
    let mut remote = peer(&receiving, 1);
    let mut now = Instant::now();
    let mut queue = LiveQueue::default();
    let mut send = |queue: &mut LiveQueue, remote: &mut RemotePresence| {
        let mut results = Vec::new();
        while let Some(bytes) = queue.pop() {
            now += Duration::from_millis(20);
            results.push(remote.receive(&bytes, now, |_| true));
        }
        results
    };
    // The admission and a first caret reach the peer.
    assert!(queue.push(publisher.next().await));
    sending
        .change_local(
            a.who,
            document(),
            update(a.subscription, 1, 0),
            Instant::now(),
        )
        .unwrap();
    assert!(queue.push(publisher.next().await));
    assert!(send(&mut queue, &mut remote).iter().all(Result::is_ok));
    // The window clears its selection (a newer privacy generation)...
    let clear = OwnRequest {
        subscription: a.subscription,
        change: OwnChange::Clear {
            sequence: 2,
            privacy: 1,
        },
    };
    sending
        .change_local(a.who, document(), clear, Instant::now())
        .unwrap();
    // ...while the session's queue is full: exactly what `Session::queue`
    // does when `push` answers false.
    let clear_frames = publisher.next().await;
    let filler = (0..MAX_QUEUED as u128).map(|n| LiveObservation {
        document: document(),
        window: PresenceId::from_u128(50_000 + n),
        subscription: PresenceId::from_u128(50_000 + n),
        operation: LiveOperation::Admit,
    });
    if !queue.push(clear_frames.into_iter().chain(filler)) {
        queue.clear();
        queue.push(publisher.resync());
    }
    let resynced = send(&mut queue, &mut remote);
    // The window moves on; its caret must reach the peer.
    sending
        .change_local(
            a.who,
            document(),
            update(a.subscription, 3, 1),
            Instant::now(),
        )
        .unwrap();
    queue.push(publisher.next().await);
    let after = send(&mut queue, &mut remote);
    observed(&mut window);
    assert!(
        resynced.iter().chain(after.iter()).all(Result::is_ok),
        "the peer refused the resync and the caret after it: {resynced:?} then {after:?}"
    );
}

/// Positions are the CRDT's stable cursors, carried byte for byte from one
/// window through both Stores and the wire to the other member's window: a
/// position after multibyte text, resolved on a replica that took a
/// concurrent edit before it, lands after the same character.
#[tokio::test]
async fn a_unicode_position_survives_the_trip_and_a_concurrent_edit() {
    let sender_doc = loro::LoroDoc::new();
    sender_doc.set_peer_id(1).unwrap();
    let text = sender_doc.get_text("body");
    text.insert(0, "naïve ünïcödé 👋 text").unwrap();
    sender_doc.commit();
    // A caret just after the emoji: 15 Unicode scalars in.
    let at = 15;
    let cursor = text
        .get_cursor(at, loro::cursor::Side::default())
        .unwrap()
        .encode();
    let node = PresenceId::from_bytes([9; 16]);
    let endpoint = TextEndpoint::new(node, &cursor).unwrap();
    let state: Presence = PresenceV1::Text {
        anchor: endpoint.clone(),
        focus: endpoint,
    }
    .into();
    // Sender's Store, its publisher, the wire, the receiver's Store.
    let sending = Arc::new(Hub::default());
    let mut publisher = LivePublisher::new(sending.clone(), workspace());
    publisher.enable();
    let a = open(&sending, 1, 11, 1);
    let receiving = Arc::new(Hub::default());
    let mut window = open(&receiving, 5, 15, 5);
    let mut remote = peer(&receiving, 1);
    for frame in publisher.next().await {
        remote
            .receive(&frame.encode().unwrap(), Instant::now(), |_| true)
            .unwrap();
    }
    let request = OwnRequest {
        subscription: a.subscription,
        change: OwnChange::Update {
            sequence: 1,
            privacy: 0,
            state,
        },
    };
    sending
        .change_local(a.who, document(), request, Instant::now())
        .unwrap();
    for frame in publisher.next().await {
        remote
            .receive(&frame.encode().unwrap(), Instant::now(), |_| true)
            .unwrap();
    }
    let saw = observed(&mut window);
    let Some(ServerObservation::Update {
        state:
            Presence {
                selection: PresenceV1::Text { focus, .. },
                ..
            },
        ..
    }) = saw.last()
    else {
        panic!("{saw:?}");
    };
    assert_eq!(focus.cursor(), cursor.as_slice(), "carried byte for byte");
    // The receiving member's replica, with a concurrent edit before it.
    let receiver_doc = loro::LoroDoc::new();
    receiver_doc.set_peer_id(2).unwrap();
    receiver_doc
        .import(&sender_doc.export(loro::ExportMode::Snapshot).unwrap())
        .unwrap();
    receiver_doc.get_text("body").insert(0, "¡Hola! ").unwrap();
    receiver_doc.commit();
    let resolved = receiver_doc
        .get_cursor_pos(&focus.decode_cursor())
        .unwrap()
        .current
        .pos;
    assert_eq!(resolved, at + "¡Hola! ".chars().count());
    let body = receiver_doc.get_text("body").to_string();
    let before: String = body.chars().take(resolved).collect();
    assert!(before.ends_with("👋"), "{before}");
}

/// A view state: looking here, a pointer, following someone.
fn looking() -> Presence {
    Presence {
        view: View::Here {
            top: PresenceId::from_bytes([9; 16]),
            offset: 4,
        },
        pointer: Some(Pointer::Row {
            node: PresenceId::from_bytes([9; 16]),
            x: 1,
            y: 2,
        }),
        following: Some(FollowTarget {
            profile: PresenceId::from_bytes([1; 16]),
            window: PresenceId::from_bytes([11; 16]),
        }),
        ..caret()
    }
}

/// W16: until the peer states it reads the view payload, an Update leaves
/// as the first rung alone, the bytes the build before following decodes:
/// its caret keeps moving there. Once it has, the whole state goes.
#[test]
fn a_peer_that_has_not_stated_the_view_is_sent_the_first_rung() {
    // Each `caret()` is a fresh document's cursor: take one, compare to it.
    let state = looking();
    let frame = LiveObservation {
        document: document(),
        window: PresenceId::from_bytes([21; 16]),
        subscription: PresenceId::from_u128(1),
        operation: LiveOperation::Change(OwnChange::Update {
            sequence: 1,
            privacy: 0,
            state: state.clone(),
        }),
    };
    let mut queue = LiveQueue::default();
    assert!(queue.push([frame.clone()]));
    let bytes = queue.pop().unwrap();
    assert_eq!(bytes[71], 1, "version 1, the first rung");
    assert_eq!(PresenceV1::decode(&bytes[71..]).unwrap(), state.selection);
    queue.set_extended(true);
    assert!(queue.push([frame.clone()]));
    let bytes = queue.pop().unwrap();
    assert_eq!(LiveObservation::decode(&bytes).unwrap(), frame);
}

/// W16: a peer's view may name only another document this side holds in
/// the session's workspace. One it does not hold, or the room's own, is
/// passed to this side's windows as "away", naming nothing.
#[test]
fn a_peers_view_names_only_a_document_this_side_holds() {
    let hub = Arc::new(Hub::default());
    let mut window = open(&hub, 1, 11, 1);
    let mut remote = peer(&hub, 7);
    let now = Instant::now();
    let held = PresenceId::from_bytes([30; 16]);
    let holds = |named: DocumentId| named.as_uuid() == held || named == document();
    remote
        .receive(&live(1, LiveOperation::Admit), now, holds)
        .unwrap();
    for (sequence, named, expected) in [
        (1, held, View::Elsewhere { document: held }),
        (2, PresenceId::from_bytes([31; 16]), View::Away),
        (3, document().as_uuid(), View::Away),
    ] {
        let state = Presence {
            view: View::Elsewhere { document: named },
            pointer: None,
            ..looking()
        };
        remote
            .receive(
                &live(
                    1,
                    LiveOperation::Change(OwnChange::Update {
                        sequence,
                        privacy: 0,
                        state,
                    }),
                ),
                now,
                holds,
            )
            .unwrap();
        let saw = observed(&mut window);
        let Some(ServerObservation::Update { state, .. }) = saw.last() else {
            panic!("{saw:?}");
        };
        assert_eq!(state.view, expected, "{named}");
        assert_eq!(state.following, looking().following);
    }
}

/// REVIEW (adversarial): the check that a view names only a document of
/// the room's workspace is made by the sending app and by the receiving
/// Store, never by the sending Store, which holds the truth on its side
/// (the session knows the documents it shares, as the receiver's `holds`
/// does). A window that names a document of a private workspace (a bug, or
/// any local client holding `ReadDocuments`) has that id carried across the
/// session to the other member's Store as it was sent.
#[tokio::test]
async fn review_the_sending_store_never_carries_a_foreign_document_id() {
    let hub = Arc::new(Hub::default());
    let mut publisher = LivePublisher::new(hub.clone(), workspace());
    publisher.enable();
    let a = open(&hub, 1, 11, 1);
    let mut queue = LiveQueue::default();
    queue.set_extended(true);
    queue.push(publisher.next().await);
    let private = PresenceId::from_bytes([77; 16]);
    let state = Presence {
        navigator: None,
        view: View::Elsewhere { document: private },
        task_caret: None,
        viewport: None,
        pointer: None,
        following: None,
        selection: PresenceV1::OnlineOnly,
    };
    hub.change_local(
        a.who,
        document(),
        OwnRequest {
            subscription: a.subscription,
            change: OwnChange::Update {
                sequence: 1,
                privacy: 0,
                state,
            },
        },
        Instant::now(),
    )
    .unwrap();
    queue.push(publisher.next().await);
    let mut carried = false;
    while let Some(bytes) = queue.pop() {
        carried |= bytes.windows(16).any(|window| window == private.as_bytes());
    }
    assert!(
        !carried,
        "a document id the shared workspace does not hold went to the peer"
    );
}

/// W16 review: whom someone follows is told only to the members of the
/// room's workspace, about one of them. A target naming any other Profile
/// is dropped by the sending Store (on its way to the peer) and by the
/// receiving Store (on its way to this side's windows).
#[test]
fn a_follow_target_names_only_a_member_of_the_workspace() {
    let member = PresenceId::from_bytes([1; 16]);
    let stranger = FollowTarget {
        profile: PresenceId::from_bytes([5; 16]),
        window: PresenceId::from_bytes([6; 16]),
    };
    let members = Arc::new(HashSet::from([member]));
    let update = |sequence, following| {
        LiveOperation::Change(OwnChange::Update {
            sequence,
            privacy: 0,
            state: Presence {
                following,
                ..looking()
            },
        })
    };
    let mut queue = LiveQueue::default();
    queue.set_extended(true);
    queue.set_members(members.clone());
    for (following, kept) in [(looking().following, true), (Some(stranger), false)] {
        assert!(queue.push([LiveObservation {
            document: document(),
            window: PresenceId::from_bytes([21; 16]),
            subscription: PresenceId::from_u128(1),
            operation: update(1, following),
        }]));
        let sent = LiveObservation::decode(&queue.pop().unwrap()).unwrap();
        let LiveOperation::Change(OwnChange::Update { state, .. }) = sent.operation else {
            panic!("not an update");
        };
        assert_eq!(state.following.is_some(), kept, "sent: {following:?}");
    }

    let hub = Arc::new(Hub::default());
    let mut window = open(&hub, 1, 11, 1);
    let mut remote = peer(&hub, 7);
    remote.set_members(members);
    let now = Instant::now();
    remote
        .receive(&live(1, LiveOperation::Admit), now, |_| true)
        .unwrap();
    for (sequence, following, kept) in [(1, looking().following, true), (2, Some(stranger), false)]
    {
        remote
            .receive(&live(1, update(sequence, following)), now, |_| true)
            .unwrap();
        let saw = observed(&mut window);
        let Some(ServerObservation::Update { state, .. }) = saw.last() else {
            panic!("{saw:?}");
        };
        assert_eq!(state.following.is_some(), kept, "received: {following:?}");
    }
}

/// W16 review, the other half: a document this Store holds a presence room
/// for in the session's workspace (where a local window went) is named to
/// the peer as it was, so following still crosses documents.
#[tokio::test]
async fn the_sending_store_keeps_a_document_it_holds_in_the_workspace() {
    let hub = Arc::new(Hub::default());
    let mut publisher = LivePublisher::new(hub.clone(), workspace());
    publisher.enable();
    let a = open(&hub, 1, 11, 1);
    let held = DocumentId::from_uuid(PresenceId::from_bytes([78; 16]));
    let (sender, _frames) = mpsc::unbounded_channel();
    hub.join_local(
        ConnectionId(2),
        &sender,
        Subscription::speaking(Room::Document(held), None, CRDT),
        workspace(),
        held,
        SourceMeta {
            document: held,
            ..metadata(12, 1)
        },
        Instant::now(),
    )
    .unwrap();
    let mut queue = LiveQueue::default();
    queue.set_extended(true);
    queue.push(publisher.next().await);
    queue.push(publisher.next().await);
    hub.change_local(
        a.who,
        document(),
        OwnRequest {
            subscription: a.subscription,
            change: OwnChange::Update {
                sequence: 1,
                privacy: 0,
                state: Presence {
                    navigator: None,
                    view: View::Elsewhere {
                        document: held.as_uuid(),
                    },
                    task_caret: None,
                    viewport: None,
                    pointer: None,
                    following: None,
                    selection: PresenceV1::OnlineOnly,
                },
            },
        },
        Instant::now(),
    )
    .unwrap();
    queue.push(publisher.next().await);
    let mut named = false;
    while let Some(bytes) = queue.pop() {
        if let LiveOperation::Change(OwnChange::Update { state, .. }) =
            LiveObservation::decode(&bytes).unwrap().operation
        {
            named |= state.view
                == View::Elsewhere {
                    document: held.as_uuid(),
                };
        }
    }
    assert!(named, "a document held in the workspace was not named");
}

/// W16 review: a window of an older app joins with version 1 and is sent
/// every Update cut to the first rung (what its client decodes), in its
/// catch-up and afterwards; a current window gets the whole state.
#[test]
fn an_older_window_is_sent_only_the_first_rung() {
    let hub = Hub::default();
    let current = open(&hub, 1, 11, 1);
    let (sender, mut frames) = mpsc::unbounded_channel();
    hub.join_local_as(
        ConnectionId(2),
        &sender,
        Subscription::speaking(Room::Document(document()), None, CRDT),
        workspace(),
        document(),
        metadata(12, 2),
        false,
        Instant::now(),
    )
    .unwrap();
    let _ = frames.try_recv();
    let mut older = Window {
        who: ConnectionId(2),
        frames,
        sender,
        subscription: PresenceId::nil(),
    };
    observed(&mut older);
    hub.change_local(
        current.who,
        document(),
        OwnRequest {
            subscription: current.subscription,
            change: OwnChange::Update {
                sequence: 1,
                privacy: 0,
                state: looking(),
            },
        },
        Instant::now(),
    )
    .unwrap();
    let saw = observed(&mut older);
    let Some(ServerObservation::Update { state, .. }) = saw.last() else {
        panic!("{saw:?}");
    };
    assert!(state.is_first_rung(), "{state:?}");
    // And a later older window's catch-up is cut too.
    let (sender, mut frames) = mpsc::unbounded_channel();
    hub.join_local_as(
        ConnectionId(3),
        &sender,
        Subscription::speaking(Room::Document(document()), None, CRDT),
        workspace(),
        document(),
        metadata(13, 3),
        false,
        Instant::now(),
    )
    .unwrap();
    let _ = frames.try_recv();
    let mut late = Window {
        who: ConnectionId(3),
        frames,
        sender,
        subscription: PresenceId::nil(),
    };
    let caught = observed(&mut late);
    assert!(caught.iter().all(|seen| match seen {
        ServerObservation::Update { state, .. } => state.is_first_rung(),
        _ => true,
    }));
    assert!(
        caught
            .iter()
            .any(|seen| matches!(seen, ServerObservation::Update { .. }))
    );
}

/// W16 review: a peer that reads only the first rung is not sent an Update
/// the cut leaves byte-identical to the last one (a pointer move it cannot
/// see); one that reads the view payload is sent each.
#[test]
fn an_update_the_cut_leaves_unchanged_is_not_sent_again() {
    let base = looking();
    let frame = |sequence, x| LiveObservation {
        document: document(),
        window: PresenceId::from_bytes([21; 16]),
        subscription: PresenceId::from_u128(1),
        operation: LiveOperation::Change(OwnChange::Update {
            sequence,
            privacy: 0,
            state: Presence {
                pointer: Some(Pointer::Row {
                    node: PresenceId::from_bytes([9; 16]),
                    x,
                    y: 0,
                }),
                ..base.clone()
            },
        }),
    };
    let mut queue = LiveQueue::default();
    assert!(queue.push([frame(1, 1)]));
    assert!(queue.pop().is_some(), "the first goes");
    assert!(queue.push([frame(2, 2)]));
    assert!(queue.pop().is_none(), "the same caret again does not");
    queue.set_extended(true);
    assert!(queue.push([frame(3, 3)]));
    assert!(queue.pop().is_some(), "a peer that reads the view gets it");
}

// ------------------------------------------------------------------ W17

/// A member on a canvas: its camera, a pointer over it, following someone.
/// Each call is a fresh caret (see `caret`): move one with `pointed`.
fn on_canvas(x: i32) -> Presence {
    Presence {
        view: View::Canvas {
            center_x: 120,
            center_y: -40,
            zoom: 1500,
        },
        pointer: Some(Pointer::Canvas { x, y: 7 }),
        ..looking()
    }
}

/// The same state with its pointer at `x`.
fn pointed(state: &Presence, x: i32) -> Presence {
    Presence {
        pointer: Some(Pointer::Canvas { x, y: 7 }),
        ..state.clone()
    }
}

fn canvas_frame(sequence: u64, state: Presence) -> LiveObservation {
    LiveObservation {
        document: document(),
        window: PresenceId::from_bytes([21; 16]),
        subscription: PresenceId::from_u128(1),
        operation: LiveOperation::Change(OwnChange::Update {
            sequence,
            privacy: 0,
            state,
        }),
    }
}

fn sent_state(bytes: &[u8]) -> Presence {
    match LiveObservation::decode(bytes).unwrap().operation {
        LiveOperation::Change(OwnChange::Update { state, .. }) => state,
        other => panic!("not an update: {other:?}"),
    }
}

/// W17: a peer that stated the view payload (W16) but not the canvas reads a
/// member on a canvas as "away", in version 2's bytes, with no pointer and
/// whom they follow kept; one that stated the canvas gets the whole state;
/// one that stated neither gets the first rung. Undo the cut in
/// `LiveQueue::pop` and the W16 peer is sent a payload it refuses whole.
#[test]
fn a_peer_without_the_canvas_reads_a_member_on_one_as_away() {
    let state = on_canvas(3);
    let frame = canvas_frame(1, state.clone());
    let mut queue = LiveQueue::default();
    queue.set_extended(true);
    assert!(queue.push([frame.clone()]));
    let bytes = queue.pop().unwrap();
    assert_eq!(bytes[71], koru_store_core::presence::VIEW_VERSION);
    let cut = sent_state(&bytes);
    assert_eq!(cut.view, View::Away);
    assert_eq!(cut.pointer, None);
    assert_eq!(cut.following, state.following);
    assert_eq!(cut.selection, state.selection);

    queue.set_canvas(true);
    assert!(queue.push([frame.clone()]));
    let bytes = queue.pop().unwrap();
    assert_eq!(bytes[71], koru_store_core::presence::CANVAS_VERSION);
    assert_eq!(LiveObservation::decode(&bytes).unwrap(), frame);

    // The canvas statement alone does not stand for the view statement.
    let mut first = LiveQueue::default();
    first.set_canvas(true);
    assert!(first.push([frame]));
    let bytes = first.pop().unwrap();
    assert_eq!(bytes[71], koru_store_core::presence::VERSION);
}

/// W17: a camera or a pointer moving on a canvas, which a peer without the
/// canvas cannot see, is not sent again to it while the cut leaves it
/// unchanged; a state the cut does not touch goes, and resets that.
#[test]
fn a_canvas_motion_a_peer_cannot_see_is_not_sent_again() {
    let base = on_canvas(0);
    let page = Presence {
        view: View::Here {
            top: PresenceId::from_bytes([9; 16]),
            offset: 4,
        },
        pointer: None,
        ..base.clone()
    };
    let mut queue = LiveQueue::default();
    queue.set_extended(true);
    assert!(queue.push([canvas_frame(1, pointed(&base, 1))]));
    assert!(queue.pop().is_some(), "the first goes");
    assert!(queue.push([canvas_frame(2, pointed(&base, 2))]));
    assert!(queue.pop().is_none(), "the same 'away' again does not");
    assert!(queue.push([canvas_frame(3, page)]));
    assert!(queue.pop().is_some(), "a page view goes");
    assert!(queue.push([canvas_frame(4, pointed(&base, 3))]));
    assert!(queue.pop().is_some(), "and 'away' is new again after it");
    queue.set_canvas(true);
    assert!(queue.push([canvas_frame(5, pointed(&base, 4))]));
    assert!(
        queue.pop().is_some(),
        "a peer with the canvas gets each move"
    );
}

/// W17: a window that joined with version 2 (an app before the canvas) is
/// sent a member on a canvas as "away", in its catch-up and afterwards; a
/// window that joined with version 3 gets the camera and the pointer.
#[test]
fn a_window_without_the_canvas_reads_a_member_on_one_as_away() {
    let hub = Hub::default();
    let current = open(&hub, 1, 11, 1);
    let join = |who: u64, window: u8, person: u8, reads: Reads| {
        let (sender, mut frames) = mpsc::unbounded_channel();
        hub.join_local_reading(
            ConnectionId(who),
            &sender,
            Subscription::speaking(Room::Document(document()), None, CRDT),
            workspace(),
            document(),
            metadata(window, person),
            reads,
            Instant::now(),
        )
        .unwrap();
        let _ = frames.try_recv();
        let mut joined = Window {
            who: ConnectionId(who),
            frames,
            sender,
            subscription: PresenceId::nil(),
        };
        observed(&mut joined);
        joined
    };
    let mut older = join(2, 12, 2, Reads::Views);
    let mut newer = join(3, 13, 3, Reads::Canvas);
    let state = on_canvas(5);
    hub.change_local(
        current.who,
        document(),
        OwnRequest {
            subscription: current.subscription,
            change: OwnChange::Update {
                sequence: 1,
                privacy: 0,
                state: state.clone(),
            },
        },
        Instant::now(),
    )
    .unwrap();
    let last = |window: &mut Window| match observed(window).pop() {
        Some(ServerObservation::Update { state, .. }) => state,
        other => panic!("{other:?}"),
    };
    let seen = last(&mut older);
    assert_eq!(seen.view, View::Away);
    assert_eq!(seen.pointer, None);
    assert_eq!(seen.following, state.following);
    assert_eq!(seen.selection, state.selection);
    assert_eq!(last(&mut newer), state);
    // A later window's catch-up is cut the same way.
    let (sender, mut frames) = mpsc::unbounded_channel();
    hub.join_local_reading(
        ConnectionId(4),
        &sender,
        Subscription::speaking(Room::Document(document()), None, CRDT),
        workspace(),
        document(),
        metadata(14, 4),
        Reads::Views,
        Instant::now(),
    )
    .unwrap();
    let _ = frames.try_recv();
    let mut late = Window {
        who: ConnectionId(4),
        frames,
        sender,
        subscription: PresenceId::nil(),
    };
    let updates: Vec<_> = observed(&mut late)
        .into_iter()
        .filter_map(|seen| match seen {
            ServerObservation::Update { state, .. } => Some(state),
            _ => None,
        })
        .collect();
    assert!(!updates.is_empty());
    assert!(
        updates.iter().all(|state| !state.is_canvas()),
        "{updates:?}"
    );
}

/// W17: the guards hold for a member on a canvas. Whom they follow is kept
/// only when it is a member of the workspace, by the receiving Store and by
/// the sending one; and the camera names no document, so nothing of it is
/// checked against what this side holds.
#[test]
fn a_canvas_state_keeps_the_follow_guards() {
    let member = PresenceId::from_bytes([1; 16]);
    let stranger = FollowTarget {
        profile: PresenceId::from_bytes([5; 16]),
        window: PresenceId::from_bytes([6; 16]),
    };
    let members = Arc::new(HashSet::from([member]));
    let with = |following| Presence {
        following,
        ..on_canvas(9)
    };
    let mut queue = LiveQueue::default();
    queue.set_extended(true);
    queue.set_canvas(true);
    queue.set_members(members.clone());
    for (sequence, following, kept) in [(1, looking().following, true), (2, Some(stranger), false)]
    {
        assert!(queue.push([canvas_frame(sequence, with(following))]));
        let state = sent_state(&queue.pop().unwrap());
        assert_eq!(state.following.is_some(), kept, "sent: {following:?}");
        assert!(state.is_canvas());
    }

    let hub = Arc::new(Hub::default());
    let mut window = open(&hub, 1, 11, 1);
    let mut remote = peer(&hub, 7);
    remote.set_members(members);
    let now = Instant::now();
    remote
        .receive(&live(1, LiveOperation::Admit), now, |_| true)
        .unwrap();
    for (sequence, following, kept) in [(1, looking().following, true), (2, Some(stranger), false)]
    {
        let frame = canvas_frame(sequence, with(following)).encode().unwrap();
        // The canvas names no document: nothing of it asks what is held.
        remote
            .receive(&frame, now, |named| named == document())
            .unwrap();
        let saw = observed(&mut window);
        let Some(ServerObservation::Update { state, .. }) = saw.last() else {
            panic!("{saw:?}");
        };
        assert_eq!(state.following.is_some(), kept, "received: {following:?}");
        assert_eq!(state.view, on_canvas(9).view);
    }
}

#[test]
fn changed_local_appearance_rejoins_only_that_profiles_sources() {
    let hub = Hub::new();
    let mut a = open(&hub, 1, 1, 1);
    let mut b = open(&hub, 2, 2, 2);
    observed(&mut a);
    observed(&mut b);
    hub.refresh_local_profile(workspace(), actor(1).profile);
    let frame = a.frames.try_recv().expect("rejoin notice");
    assert!(matches!(
        loro_protocol::encoding::decode(&frame).unwrap(),
        ProtocolMessage::RoomError {
            code: loro_protocol::protocol::RoomErrorCode::RejoinSuggested,
            ..
        }
    ));
    assert_eq!(hub.sources(document()), 1);
    assert!(
        observed(&mut b)
            .iter()
            .any(|event| matches!(event, ServerObservation::Retired { .. }))
    );
}
