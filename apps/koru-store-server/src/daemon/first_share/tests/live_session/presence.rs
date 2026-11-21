// SPDX-License-Identifier: MPL-2.0

//! Presence between two real Stores (package W12): a window's caret crosses
//! the live session to the other member's window, under the identity the
//! session proved; it goes when the member is removed; an older peer that has
//! not shown it understands presence is sent none of it.

use super::*;
use koru_store_api::auth::Caller;
use koru_store_api::rooms::ConnectionId;
use koru_store_core::presence::envelope::{
    JoinAuth, LIVE_PREFIX, OwnChange, OwnRequest, ServerObservation, SourceAllocation,
};
use koru_store_core::presence::{
    FollowTarget, Pointer, Presence, PresenceId, PresenceV1, TextEndpoint, View,
};
use loro_protocol::protocol::{BatchId, CrdtType, ProtocolMessage};

/// One window's presence connection to its own Store, as the app's worker
/// holds it, driven through the sync route's own presence handler.
struct Window {
    state: Arc<koru_store_api::AppState>,
    who: ConnectionId,
    sender: tokio::sync::mpsc::UnboundedSender<QueuedFrame>,
    frames: tokio::sync::mpsc::UnboundedReceiver<QueuedFrame>,
    room: String,
    subscription: PresenceId,
    sequence: u64,
}

fn caller() -> Caller {
    Caller {
        scopes: vec![
            koru_store_core::model::Scope::ReadDocuments,
            koru_store_core::model::Scope::EditDocuments,
        ],
        label: "presence test".into(),
    }
}

impl Window {
    fn open(node: &LiveNode, document: DocumentId, window: u8) -> Self {
        let state = node.fixture.state.clone();
        let (sender, mut frames) = tokio::sync::mpsc::unbounded_channel();
        let who = state.rooms.next_connection();
        let room = format!("document:{}", document.to_storage());
        koru_store_api::presence::handle(
            &state,
            &caller(),
            who,
            &sender,
            ProtocolMessage::JoinRequest {
                crdt: CrdtType::LoroEphemeralStore,
                room_id: room.clone(),
                auth: JoinAuth {
                    window: PresenceId::from_bytes([window; 16]),
                    views: true,
                    canvas: true,
                }
                .encode()
                .unwrap(),
                version: Vec::new(),
            },
        )
        .unwrap();
        let reply = frames.try_recv().expect("an answer to the join");
        let Ok(ProtocolMessage::JoinResponseOk { extra, .. }) =
            loro_protocol::encoding::decode(&reply)
        else {
            panic!("the presence join was refused");
        };
        let allocation = SourceAllocation::decode(&extra.unwrap()).unwrap();
        Self {
            state,
            who,
            sender,
            frames,
            room,
            subscription: allocation.subscription,
            sequence: 0,
        }
    }

    fn publish(&mut self, state: impl Into<Presence>) {
        let state = state.into();
        self.sequence += 1;
        let request = OwnRequest {
            subscription: self.subscription,
            change: OwnChange::Update {
                sequence: self.sequence,
                privacy: 0,
                state,
            },
        };
        koru_store_api::presence::handle(
            &self.state,
            &caller(),
            self.who,
            &self.sender,
            ProtocolMessage::DocUpdate {
                crdt: CrdtType::LoroEphemeralStore,
                room_id: self.room.clone(),
                updates: vec![request.encode().unwrap()],
                batch_id: BatchId([0; 8]),
            },
        )
        .unwrap();
    }

    /// The next observation, or a room error (`None` on silence).
    async fn next(&mut self, wait: Duration) -> Option<std::result::Result<ServerObservation, ()>> {
        let frame = tokio::time::timeout(wait, self.frames.recv())
            .await
            .ok()??;
        match loro_protocol::encoding::decode(&frame).ok()? {
            ProtocolMessage::DocUpdate { updates, .. } => {
                Some(Ok(ServerObservation::decode(&updates[0]).unwrap()))
            }
            ProtocolMessage::RoomError { .. } => Some(Err(())),
            other => panic!("unexpected presence frame {other:?}"),
        }
    }

    /// Wait for an observation `matches` takes.
    async fn wait_for(
        &mut self,
        what: &str,
        mut matches: impl FnMut(&ServerObservation) -> bool,
    ) -> ServerObservation {
        let until = Instant::now() + Duration::from_secs(20);
        loop {
            let left = until.saturating_duration_since(Instant::now());
            match self.next(left).await {
                Some(Ok(observation)) if matches(&observation) => return observation,
                Some(_) => continue,
                None => panic!("no {what} within 20 s"),
            }
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.state.presence.close(self.who);
    }
}

/// A caret in some text, after `at` Unicode scalars.
fn caret_at(text: &str, at: usize) -> (PresenceV1, Vec<u8>) {
    let doc = loro::LoroDoc::new();
    let body = doc.get_text("body");
    body.insert(0, text).unwrap();
    let cursor = body
        .get_cursor(at, loro::cursor::Side::default())
        .unwrap()
        .encode();
    let endpoint = TextEndpoint::new(PresenceId::from_bytes([42; 16]), &cursor).unwrap();
    (
        PresenceV1::Text {
            anchor: endpoint.clone(),
            focus: endpoint,
        },
        cursor,
    )
}

fn cursor_of(observation: &ServerObservation) -> Option<&[u8]> {
    match observation {
        ServerObservation::Update {
            state:
                Presence {
                    selection: PresenceV1::Text { focus, .. },
                    ..
                },
            ..
        } => Some(focus.cursor()),
        _ => None,
    }
}

/// The Owner and a Viewer each have the shared page open. The Viewer's caret
/// reaches the Owner's window (a Viewer is present too), the Owner's reaches
/// the Viewer's, each under the actor, endpoint and name the session and the
/// receiver's own governance give it, byte for byte. Removing the Viewer
/// takes its caret off the Owner's window, and the Viewer's own window is
/// told to join again (which its Store now refuses).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live presence gate"]
async fn live_carets_cross_both_ways_under_the_sessions_identity_and_go_on_removal() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Viewer).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    let mut on_a = Window::open(&a, document, 1);
    let mut on_b = Window::open(&b, document, 2);

    let started = Instant::now();
    let (viewer_caret, viewer_cursor) = caret_at("naïve 👋 text", 7);
    on_b.publish(viewer_caret);
    let admitted = on_a
        .wait_for("the Viewer's admission", |seen| {
            matches!(seen, ServerObservation::Admitted { .. })
        })
        .await;
    let ServerObservation::Admitted { metadata, .. } = admitted else {
        unreachable!()
    };
    assert_eq!(metadata.actor, actor_of_persona(&b.persona));
    assert_eq!(metadata.endpoint, b.endpoint());
    assert_eq!(metadata.workspace, workspace);
    assert_eq!(metadata.document, document);
    assert_eq!(metadata.window, PresenceId::from_bytes([2; 16]));
    let named = metadata.member.as_ref().map(|member| member.name.clone());
    let update = on_a
        .wait_for("the Viewer's caret", |seen| cursor_of(seen).is_some())
        .await;
    let took = started.elapsed();
    assert_eq!(cursor_of(&update), Some(viewer_cursor.as_slice()));

    let (owner_caret, owner_cursor) = caret_at("¡Hola! naïve", 3);
    on_a.publish(owner_caret);
    let back = on_b
        .wait_for("the Owner's caret", |seen| cursor_of(seen).is_some())
        .await;
    assert_eq!(cursor_of(&back), Some(owner_cursor.as_slice()));
    eprintln!(
        "Live presence: the Viewer's caret reached the Owner's window in {took:?}; the Viewer's name there: {}",
        if named.is_some() { "present" } else { "none" }
    );
    assert_eq!(named.as_deref(), Some("Person 82"));
    // No caret is sent back to where it came from.
    assert!(
        a.fixture.state.presence.sources(document) == 2
            && b.fixture.state.presence.sources(document) == 2,
        "each Store holds its own window's source and the peer's"
    );

    remove(&a, b.profile()).await;
    // The removed Viewer's caret goes from the Owner's Store (its window is
    // told Retired, or told to join again by the membership change itself).
    eventually(|| a.fixture.state.presence.remote_sources(document) == 0).await;
    // The removed side: its Owner's caret goes there too, and a window may
    // not join again. (That a removed window's room ends on its next frame
    // is shown on a real socket in the test below.)
    eventually(|| b.fixture.state.presence.remote_sources(document) == 0).await;
    let (sender, mut frames) = tokio::sync::mpsc::unbounded_channel();
    koru_store_api::presence::handle(
        &b.fixture.state,
        &caller(),
        ConnectionId(u64::MAX - 1),
        &sender,
        ProtocolMessage::JoinRequest {
            crdt: CrdtType::LoroEphemeralStore,
            room_id: format!("document:{}", document.to_storage()),
            auth: JoinAuth {
                window: PresenceId::from_bytes([3; 16]),
                views: true,
                canvas: true,
            }
            .encode()
            .unwrap(),
            version: Vec::new(),
        },
    )
    .unwrap();
    assert!(matches!(
        loro_protocol::encoding::decode(&frames.try_recv().unwrap()),
        Ok(ProtocolMessage::JoinError { .. })
    ));
    assert_eq!(b.fixture.state.presence.remote_sources(document), 0);
    drop(on_a);
    drop(on_b);
    b.stop().await;
    a.stop().await;
}

/// Two current builds (W16): where a window looks, its pointer and whom it
/// follows cross the live session whole, since each side stated it reads
/// the view payload; a view naming a document the receiving side does not
/// hold arrives as "away", naming nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live presence gate"]
async fn live_a_view_crosses_whole_between_current_builds() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    let mut on_a = Window::open(&a, document, 1);
    let mut on_b = Window::open(&b, document, 2);
    let (caret, _) = caret_at("follow me", 3);
    let here = Presence {
        navigator: None,
        viewport: None,
        task_caret: None,
        selection: caret,
        view: View::Here {
            top: PresenceId::from_bytes([42; 16]),
            offset: -8,
        },
        pointer: Some(Pointer::Row {
            node: PresenceId::from_bytes([42; 16]),
            x: 40,
            y: 2,
        }),
        following: Some(FollowTarget {
            profile: a.profile().as_uuid(),
            window: PresenceId::from_bytes([1; 16]),
        }),
    };
    on_b.publish(here.clone());
    let seen = on_a
        .wait_for("the Editor's view", |seen| {
            matches!(seen, ServerObservation::Update { state, .. } if !state.is_first_rung())
        })
        .await;
    let ServerObservation::Update { state, .. } = seen else {
        unreachable!()
    };
    assert_eq!(state, here);
    // A document this side does not hold (it names no real one here).
    on_b.publish(Presence {
        navigator: None,
        viewport: None,
        task_caret: None,
        selection: PresenceV1::OnlineOnly,
        view: View::Elsewhere {
            document: PresenceId::from_u128(99),
        },
        pointer: None,
        following: None,
    });
    let seen = on_a
        .wait_for("the Editor's next view", |seen| {
            matches!(seen, ServerObservation::Update { state, .. } if state.view != here.view)
        })
        .await;
    let ServerObservation::Update { state, .. } = seen else {
        unreachable!()
    };
    assert_eq!(state.view, View::Away);
    drop(on_a);
    drop(on_b);
    b.stop().await;
    a.stop().await;
}

/// An older peer, by hand: a session that reaches Ready and never says it
/// understands presence is sent no kind-12 frame, though the Owner's window
/// has a caret, while it receives the Owner's capability statement (which
/// it reads as an ordinary Have). Once it sends the statement, the caret
/// follows; and its own malformed presence frame ends nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live presence gate"]
async fn live_presence_goes_only_to_a_peer_that_shows_it_understands() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let mut on_a = Window::open(&a, document, 1);
    let (caret, cursor) = caret_at("words", 2);
    // The Owner's window says where it looks and whom it follows too (W16):
    // the older peer must still get the caret, as the first rung alone.
    on_a.publish(Presence {
        navigator: None,
        viewport: None,
        task_caret: None,
        selection: caret,
        view: View::Here {
            top: PresenceId::from_bytes([42; 16]),
            offset: 12,
        },
        pointer: Some(Pointer::Row {
            node: PresenceId::from_bytes([42; 16]),
            x: 5,
            y: 6,
        }),
        following: Some(FollowTarget {
            profile: PresenceId::from_u128(77),
            window: PresenceId::from_u128(78),
        }),
    });
    let (mut older, reply) = review_honest_by_hand(&a, &a, &b, 31).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let capability = crate::daemon::invitations::live::presence::capability();
    let view_capability = crate::daemon::invitations::live::presence::view_capability();
    let mut announced = false;
    let mut view_announced = false;
    let until = Instant::now() + Duration::from_secs(3);
    while let Ok(Ok(Some(bytes))) = tokio::time::timeout(
        until.saturating_duration_since(Instant::now()),
        older.recv_frame(),
    )
    .await
    {
        assert_ne!(
            bytes.get(..4),
            Some(&LIVE_PREFIX[..]),
            "a kind-12 frame went to a peer that never said it understands"
        );
        // Everything else is a frame an older build decodes.
        let frame = Frame::decode(&bytes).expect("an older build reads every frame");
        announced |=
            bytes == capability && matches!(frame, Frame::ResourceHave { version: None, .. });
        // The view statement comes first, and an older build reads it as
        // an ordinary Have of a document it does not hold.
        view_announced |= !announced
            && bytes == view_capability
            && matches!(frame, Frame::ResourceHave { version: None, .. });
    }
    assert!(announced, "the Owner did not state it understands presence");
    assert!(view_announced, "the view statement did not come first");

    // A malformed presence frame from the peer is dropped; the session
    // lives on (its Haves keep arriving and the caret comes next).
    let mut garbage = LIVE_PREFIX.to_vec();
    garbage.extend_from_slice(&[0xff; 9]);
    older.send_frame(&garbage).await.unwrap();
    older.send_frame(&capability).await.unwrap();
    let mut admitted = false;
    let mut caret_seen = false;
    let until = Instant::now() + Duration::from_secs(10);
    while !(admitted && caret_seen)
        && let Ok(Ok(Some(bytes))) = tokio::time::timeout(
            until.saturating_duration_since(Instant::now()),
            older.recv_frame(),
        )
        .await
    {
        if bytes.get(..4) != Some(&LIVE_PREFIX[..]) {
            continue;
        }
        // What an older build would have done with it: refuse it, and end
        // the session.
        assert!(Frame::decode(&bytes).is_err());
        match koru_store_core::presence::envelope::LiveObservation::decode(&bytes)
            .unwrap()
            .operation
        {
            koru_store_core::presence::envelope::LiveOperation::Admit => admitted = true,
            koru_store_core::presence::envelope::LiveOperation::Change(OwnChange::Update {
                state,
                ..
            }) => {
                // The first rung alone, byte for byte what the build before
                // following decodes (`PresenceV1::decode`, payload at 71).
                assert_eq!(bytes[71], 1, "a view payload went to an older peer");
                let PresenceV1::Text { focus, .. } = PresenceV1::decode(&bytes[71..]).unwrap()
                else {
                    panic!("the older peer lost the caret");
                };
                assert_eq!(focus.cursor(), cursor.as_slice());
                assert!(state.is_first_rung());
                caret_seen = true;
            }
            _ => {}
        }
    }
    assert!(admitted && caret_seen, "{admitted} {caret_seen}");
    assert_eq!(a.held().len(), 1, "the session survived the bad frame");
    drop(on_a);
    drop(older);
    b.stop().await;
    a.stop().await;
}

/// REVIEW (adversarial): a member changing their display name is a
/// governance fact, not a membership change. The read permit a presence
/// window joined with names the governance version, so the next presence
/// frame written to the window (`routes::sync::publication::write_frame`)
/// finds it stale, retires it and sends a presence `RoomError`, which the
/// app's client takes as the end of the whole presence connection: every
/// caret in every document of that window goes, and comes back only after
/// the worker's reconnect back-off (1 s, doubling to 16 s, never reset).
/// Two of the Owner's own windows on a real socket, by the app's client.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live presence gate"]
async fn review_a_name_change_does_not_end_the_windows_presence() {
    use koru_store_client::sync::presence::{Event, PresenceConnection};
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = koru_store_api::router(a.fixture.state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let (token, expires_at_millis) = a.fixture.state.mint_session(
        "presence review",
        vec![
            koru_store_core::model::Scope::ReadDocuments,
            koru_store_core::model::Scope::EditDocuments,
        ],
    );
    let discovery = koru_store_client::http::Discovery {
        port,
        token,
        expires_at_millis,
    };
    let (first_caret, _) = caret_at("first words", 3);
    let (second_caret, second_cursor) = caret_at("second words", 5);
    // Both windows joined; the first one's caret reaches the second.
    let (mut one, source_one, mut two) = tokio::task::spawn_blocking(move || {
        let open = |window: u8| {
            let mut connection =
                PresenceConnection::open(&discovery, PresenceId::from_bytes([window; 16])).unwrap();
            connection
                .set_read_timeout(Some(Duration::from_millis(50)))
                .unwrap();
            connection.join(workspace, document).unwrap();
            let until = std::time::Instant::now() + Duration::from_secs(20);
            loop {
                assert!(
                    std::time::Instant::now() < until,
                    "window {window} never joined"
                );
                if let Some(Event::Joined { source, .. }) = connection.next_event().unwrap() {
                    return (connection, source);
                }
            }
        };
        let (mut one, source_one) = open(61);
        let (mut two, _) = open(62);
        one.publish_if_current(source_one.selection(0, first_caret.into()), || true)
            .unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(20);
        loop {
            assert!(
                std::time::Instant::now() < until,
                "the first caret never arrived"
            );
            let _ = one.next_event().unwrap();
            if let Some(Event::Observation {
                observation: observation @ ServerObservation::Update { .. },
                ..
            }) = two.next_event().unwrap()
                && cursor_of(&observation).is_some()
            {
                break;
            }
        }
        (one, source_one, two)
    })
    .await
    .unwrap();

    // The Owner changes their display name.
    rename(&a, workspace, "Owner, renamed").await;

    let outcome = tokio::task::spawn_blocking(move || {
        one.publish_if_current(source_one.selection(0, second_caret.into()), || true)
            .map_err(|error| format!("the first window could not publish: {error:?}"))?;
        let until = std::time::Instant::now() + Duration::from_secs(10);
        while std::time::Instant::now() < until {
            match two.next_event() {
                Ok(Some(Event::Observation { observation, .. }))
                    if cursor_of(&observation) == Some(second_cursor.as_slice()) =>
                {
                    return Ok(());
                }
                Ok(Some(Event::RoomProblem { code, .. })) => {
                    return Err(format!(
                        "after a name change the second window's whole presence connection was ended ({code:?})"
                    ));
                }
                Ok(_) => {}
                Err(error) => return Err(format!("the second window's connection failed: {error:?}")),
            }
        }
        Err("the second caret never arrived".into())
    })
    .await
    .unwrap();
    server.abort();
    b.stop().await;
    a.stop().await;
    outcome.unwrap();
}

/// The app's own presence client (`koru-store-client`, the one the window's
/// worker runs, with its strict decoder) on a real socket to the Editor's
/// Store: it joins, is allocated a source under the Editor's own identity,
/// publishes its caret, and sees the Owner's caret arrive across the live
/// session, byte for byte, while the Owner's window sees the Editor's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live presence gate"]
async fn live_the_apps_own_presence_client_trades_carets_with_the_other_member() {
    use koru_store_client::sync::presence::{Event, PresenceConnection};
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = koru_store_api::router(b.fixture.state.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await });
    let (token, expires_at_millis) = b.fixture.state.mint_session(
        "presence test",
        vec![
            koru_store_core::model::Scope::ReadDocuments,
            koru_store_core::model::Scope::EditDocuments,
        ],
    );
    let discovery = koru_store_client::http::Discovery {
        port,
        token,
        expires_at_millis,
    };
    let mut on_a = Window::open(&a, document, 1);
    let (owner_caret, owner_cursor) = caret_at("Ünïcode 👋 owner", 9);
    let (editor_caret, editor_cursor) = caret_at("editor ✓ text", 8);
    let a_actor = actor_of_persona(&a.persona);
    let b_actor = actor_of_persona(&b.persona);
    let client = tokio::task::spawn_blocking(move || {
        let window = PresenceId::from_bytes([7; 16]);
        let mut connection = PresenceConnection::open(&discovery, window).unwrap();
        connection
            .set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        connection.join(workspace, document).unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(30);
        let mut own = None;
        let mut seen_owner = None;
        let mut published = false;
        while std::time::Instant::now() < until && seen_owner.is_none() {
            match connection.next_event().unwrap() {
                Some(Event::Joined {
                    allocation, source, ..
                }) => {
                    own = Some(allocation.metadata.clone());
                    connection
                        .publish_if_current(
                            source.selection(0, editor_caret.clone().into()),
                            || true,
                        )
                        .unwrap();
                    published = true;
                }
                Some(Event::Observation { observation, .. }) => {
                    if let ServerObservation::Admitted { metadata, .. } = &observation {
                        assert_eq!(metadata.actor, a_actor, "only the Owner is here");
                    }
                    if let Some(cursor) = cursor_of(&observation) {
                        seen_owner = Some(cursor.to_vec());
                    }
                }
                Some(other) => panic!("{other:?}"),
                None => {}
            }
        }
        assert!(published, "the client was never allocated a source");
        (own.unwrap(), seen_owner, connection)
    });
    // The Owner's caret, once the client's source is there to see it.
    let editor_seen = on_a
        .wait_for("the Editor's caret", |seen| cursor_of(seen).is_some())
        .await;
    assert_eq!(cursor_of(&editor_seen), Some(editor_cursor.as_slice()));
    on_a.publish(owner_caret);
    let (own, seen_owner, mut connection) = client.await.unwrap();
    assert_eq!(
        own.actor, b_actor,
        "allocated under the Editor's own identity"
    );
    assert_eq!(own.endpoint, b.endpoint());
    assert_eq!(seen_owner.as_deref(), Some(owner_cursor.as_slice()));
    // The Editor is removed. Once its Store knows, the next frame it writes
    // to that window (a caret from the Editor's other window here) ends the
    // window's room, as a refused join, with nothing of it delivered; joining
    // again is refused.
    let mut other_window = Window::open(&b, document, 9);
    remove(&a, b.profile()).await;
    let b_state = b.fixture.state.clone();
    eventually(move || {
        b_state
            .store
            .lock()
            .unwrap()
            .local_client()
            .prepare_local_read_publication(workspace, document)
            .is_err()
    })
    .await;
    let (late_caret, _) = caret_at("after the removal", 2);
    other_window.publish(late_caret);
    let ended = tokio::task::spawn_blocking(move || {
        let until = std::time::Instant::now() + Duration::from_secs(30);
        while std::time::Instant::now() < until {
            match connection.next_event() {
                Ok(Some(Event::JoinRefused { .. })) => {
                    connection.join(workspace, document).unwrap();
                    let until = std::time::Instant::now() + Duration::from_secs(20);
                    while std::time::Instant::now() < until {
                        match connection.next_event() {
                            Ok(Some(Event::JoinRefused { .. })) => return Ok(()),
                            Ok(None) => {}
                            other => return Err(format!("joined again: {other:?}")),
                        }
                    }
                    return Err("no answer to joining again".into());
                }
                // Written before the removal was known here: the other
                // window's admission, the Owner's caret going.
                Ok(Some(Event::Observation {
                    observation:
                        ServerObservation::Admitted { .. } | ServerObservation::Retired { .. },
                    ..
                })) => {}
                Ok(Some(Event::Observation { observation, .. })) => {
                    return Err(format!("a removed window received {observation:?}"));
                }
                Ok(None) => {}
                other => return Err(format!("{other:?}")),
            }
        }
        Err("the removed window's room never ended".into())
    })
    .await
    .unwrap();
    ended.unwrap();
    eventually(|| a.fixture.state.presence.remote_sources(document) == 0).await;
    drop(other_window);
    server.abort();
    drop(on_a);
    b.stop().await;
    a.stop().await;
}
