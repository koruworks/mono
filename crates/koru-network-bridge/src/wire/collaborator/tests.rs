// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_device::ReplicationEndpointSecret;
use koru_network_edge::{CollaboratorAddress, CollaboratorPrincipal, PathKind};
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(5);

fn collaborator_principal(endpoint_id: koru_device::ReplicationEndpointId) -> NetworkPrincipal {
    NetworkPrincipal::Collaborator {
        collaborator: CollaboratorPrincipal { endpoint_id },
    }
}

fn remote() -> NetworkPrincipal {
    collaborator_principal(ReplicationEndpointSecret::generate().endpoint_id())
}

fn protocol() -> ProtocolToken {
    koru_network_edge::collaborator::collaborator_protocol()
}

/// Counts an open future dropped before it answered: the cancelled dial.
struct DialGuard {
    dropped: Arc<AtomicUsize>,
    answered: bool,
}

impl Drop for DialGuard {
    fn drop(&mut self) {
        if !self.answered {
            self.dropped.fetch_add(1, Ordering::SeqCst);
        }
    }
}

/// The Agent's transport owner, as far as the bridge can see it: it records
/// every registration and every open, confirms a registration only once
/// `confirmations` has a permit, answers an open only once `answers` has one,
/// and ends every registration it confirmed when `lost` is set.
struct Owner {
    address: Mutex<Option<CollaboratorAddress>>,
    address_ready: tokio::sync::Semaphore,
    listens: Mutex<Vec<(u64, bool)>>,
    confirmations: Arc<tokio::sync::Semaphore>,
    answers: Arc<tokio::sync::Semaphore>,
    targets: Mutex<Vec<NetworkTarget>>,
    held: Mutex<Vec<TransportSession>>,
    abandoned: Arc<AtomicUsize>,
    lost: tokio::sync::watch::Sender<bool>,
    known: Mutex<Vec<(u64, u64, Vec<koru_device::ReplicationEndpointId>)>>,
}

impl Owner {
    fn new(confirmations: usize, answers: usize) -> Arc<Self> {
        Arc::new(Self {
            address: Mutex::new(None),
            address_ready: tokio::sync::Semaphore::new(4),
            listens: Mutex::new(Vec::new()),
            confirmations: Arc::new(tokio::sync::Semaphore::new(confirmations)),
            answers: Arc::new(tokio::sync::Semaphore::new(answers)),
            targets: Mutex::new(Vec::new()),
            held: Mutex::new(Vec::new()),
            abandoned: Arc::new(AtomicUsize::new(0)),
            lost: tokio::sync::watch::channel(false).0,
            known: Mutex::new(Vec::new()),
        })
    }

    fn listens(&self) -> Vec<(u64, bool)> {
        self.listens.lock().unwrap().clone()
    }
}

impl NetworkEgress for Owner {
    fn collaborator_local_address(
        &self,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<CollaboratorAddress, EdgeError>> + Send + '_>,
    > {
        Box::pin(async {
            let _ready = self
                .address_ready
                .acquire()
                .await
                .map_err(|_| EdgeError::Closed)?;
            self.address
                .lock()
                .unwrap()
                .clone()
                .ok_or(EdgeError::Closed)
        })
    }
    fn open(
        &self,
        target: NetworkTarget,
        protocol: ProtocolToken,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<TransportSession, EdgeError>> + Send + '_>,
    > {
        Box::pin(async move {
            let mut guard = DialGuard {
                dropped: Arc::clone(&self.abandoned),
                answered: false,
            };
            let endpoint_id = match &target {
                NetworkTarget::Collaborator { address } => address.endpoint_id,
                _ => return Err(EdgeError::Closed),
            };
            self.targets.lock().unwrap().push(target);
            let _answer = self
                .answers
                .acquire()
                .await
                .map_err(|_| EdgeError::Closed)?;
            guard.answered = true;
            let principal = collaborator_principal(endpoint_id);
            let (held, mut opened) =
                TransportSession::pair(principal.clone(), principal, protocol, LOCAL_QUEUE);
            opened.path.outbound = true;
            self.held.lock().unwrap().push(held);
            Ok(opened)
        })
    }

    fn listen_collaborators(
        &self,
        owner: u64,
        listening: bool,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u64, EdgeError>> + Send + 'static>>
    {
        let token = {
            let mut listens = self.listens.lock().unwrap();
            listens.push((owner, listening));
            listens.len() as u64
        };
        let confirmations = Arc::clone(&self.confirmations);
        Box::pin(async move {
            confirmations
                .acquire()
                .await
                .map(|permit| permit.forget())
                .map_err(|_| EdgeError::Closed)?;
            Ok(token)
        })
    }

    fn collaborator_registration_ended(
        &self,
        _owner: u64,
        _token: u64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>> {
        let mut lost = self.lost.subscribe();
        Box::pin(async move {
            let _ = lost.wait_for(|lost| *lost).await;
        })
    }

    fn set_known_collaborators(
        &self,
        owner: u64,
        sequence: u64,
        endpoints: Vec<koru_device::ReplicationEndpointId>,
    ) {
        self.known
            .lock()
            .unwrap()
            .push((owner, sequence, endpoints));
    }
}

fn known_frame(sequence: u64, endpoints: Vec<koru_device::ReplicationEndpointId>) -> WireFrame {
    WireFrame {
        kind: Kind::CollaboratorKnown,
        session_id: sequence,
        body: serde_json::to_vec(&KnownBody {
            sequence,
            endpoints,
        })
        .unwrap(),
    }
}

/// G2: the Store's known set crosses the bridge whole, with the Store's own
/// sequence, and is applied to the Link's registration (the Agent stamps its
/// Link, not the Store's owner).
#[tokio::test(flavor = "multi_thread")]
async fn the_known_set_crosses_the_bridge_for_the_links_registration() {
    let owner = Owner::new(0, 0);
    let (agent, gateway) = links(owner.clone());
    let members = vec![
        ReplicationEndpointSecret::generate().endpoint_id(),
        ReplicationEndpointSecret::generate().endpoint_id(),
    ];
    gateway.set_known_collaborators(777, 5, members.clone());
    eventually(|| !owner.known.lock().unwrap().is_empty()).await;
    assert_eq!(
        owner.known.lock().unwrap().clone(),
        vec![(agent.core.link_id, 5, members)]
    );
    // Too many ids are never sent.
    let too_many: Vec<_> = (0..=koru_network_edge::collaborator::MAX_KNOWN_ENDPOINTS)
        .map(|_| ReplicationEndpointSecret::generate().endpoint_id())
        .collect();
    gateway.set_known_collaborators(777, 6, too_many);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(owner.known.lock().unwrap().len(), 1);
}

/// G2: a known set arriving after the Link closed is not applied, and one
/// over the bound is a malformed frame.
#[tokio::test(flavor = "multi_thread")]
async fn a_known_set_is_refused_after_close_and_over_its_bound() {
    let owner = Owner::new(0, 0);
    let (agent, _gateway) = links(owner.clone());
    let egress: Arc<dyn NetworkEgress> = owner.clone();
    let too_many: Vec<_> = (0..=koru_network_edge::collaborator::MAX_KNOWN_ENDPOINTS)
        .map(|_| ReplicationEndpointSecret::generate().endpoint_id())
        .collect();
    assert!(dispatch(&agent.core, Some(&egress), known_frame(1, too_many)).is_err());
    agent.close();
    dispatch(
        &agent.core,
        Some(&egress),
        known_frame(2, vec![ReplicationEndpointSecret::generate().endpoint_id()]),
    )
    .unwrap();
    assert!(owner.known.lock().unwrap().is_empty());
}

fn links(owner: Arc<Owner>) -> (Link, Link) {
    let (agent_stream, gateway_stream) = tokio::io::duplex(DATA_CHUNK * 2);
    (
        Link::attach(agent_stream, Side::Agent, Some(owner)).unwrap(),
        Link::attach(gateway_stream, Side::Gateway, None).unwrap(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn local_address_crosses_the_bridge_and_closed_links_refuse() {
    let owner = Owner::new(0, 0);
    let expected = CollaboratorAddress {
        endpoint_id: ReplicationEndpointSecret::generate().endpoint_id(),
        relay_url: Some("https://relay.example.invalid./".into()),
        direct_addresses: vec!["192.0.2.31:4433".parse().unwrap()],
    };
    *owner.address.lock().unwrap() = Some(expected.clone());
    let (agent, gateway) = links(owner);
    assert_eq!(
        gateway.collaborator_local_address().await.unwrap(),
        expected
    );
    assert!(
        gateway
            .core
            .collaborator
            .address_calls
            .lock()
            .unwrap()
            .is_empty()
    );
    agent.close();
    eventually(|| gateway.is_closed()).await;
    assert!(gateway.collaborator_local_address().await.is_err());
}

#[tokio::test]
async fn local_address_replies_reject_malformed_oversize_and_unknown_fields() {
    let owner = Owner::new(0, 0);
    let (agent, gateway) = links(owner);
    for body in [
        vec![0; ADDRESS_MAX_BYTES + 1],
        b"{}".to_vec(),
        b"null trailing".to_vec(),
        b"{\"endpoint_id\":null,\"extra\":true}".to_vec(),
    ] {
        assert!(
            dispatch(
                &gateway.core,
                None,
                WireFrame {
                    kind: Kind::CollaboratorAddressReply,
                    session_id: 1,
                    body
                }
            )
            .is_err()
        );
    }
    assert!(
        dispatch(
            &agent.core,
            None,
            WireFrame {
                kind: Kind::CollaboratorAddressRequest,
                session_id: 1,
                body: vec![1]
            }
        )
        .is_err()
    );
    assert!(
        dispatch(
            &gateway.core,
            None,
            WireFrame {
                kind: Kind::CollaboratorAddressReply,
                session_id: 999,
                body: b"null".to_vec()
            }
        )
        .is_ok()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn canceled_address_queries_cannot_close_a_saturated_bridge() {
    let owner = Owner::new(0, 0);
    *owner.address.lock().unwrap() = Some(CollaboratorAddress::new(
        ReplicationEndpointSecret::generate().endpoint_id(),
    ));
    let blocked = owner.address_ready.acquire_many(4).await.unwrap();
    let (agent, gateway) = links(owner.clone());
    let mut queries = Vec::new();
    for _ in 0..4 {
        let gateway = gateway.clone();
        queries.push(tokio::spawn(async move {
            gateway.collaborator_local_address().await
        }));
    }
    eventually(|| agent.core.collaborator.address_places.taken() == 4).await;
    for query in queries {
        query.abort();
        let _ = query.await;
    }
    assert!(
        gateway
            .core
            .collaborator
            .address_calls
            .lock()
            .unwrap()
            .is_empty()
    );
    assert!(
        tokio::time::timeout(WAIT, gateway.collaborator_local_address())
            .await
            .unwrap()
            .is_err()
    );
    assert!(!agent.is_closed() && !gateway.is_closed());
    drop(blocked);
    eventually(|| agent.core.collaborator.address_places.taken() == 0).await;
    assert!(gateway.collaborator_local_address().await.is_ok());
    assert!(!agent.is_closed() && !gateway.is_closed());
}

fn listen_frame(sequence: u64, listening: bool) -> WireFrame {
    WireFrame {
        kind: Kind::CollaboratorListen,
        session_id: sequence,
        body: serde_json::to_vec(&ListenBody {
            sequence,
            listening,
        })
        .unwrap(),
    }
}

async fn eventually(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(WAIT, async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("condition not reached in time");
}

fn device_connection(connection_id: u64) -> ConnectionMetadata {
    ConnectionMetadata {
        connection_id,
        principal: koru_network_edge::DevicePrincipal {
            device_id: koru_device::DeviceId::new(),
            relationship_id: koru_device::RelationshipId::new(),
            endpoint_id: ReplicationEndpointSecret::generate().endpoint_id(),
            authorization_revision: 1,
        }
        .into(),
        path: koru_network_edge::PathMetadata {
            kind: PathKind::Direct,
            outbound: false,
            selected_is_ip: true,
        },
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_collaborator_arms_cross_the_bridge_unchanged() {
    let owner = Owner::new(0, 1);
    let (agent, gateway) = links(owner.clone());

    // Incoming: the Agent admits a session authenticated as a collaborator.
    let remote_id = ReplicationEndpointSecret::generate().endpoint_id();
    let (_peer, mut admitted) = TransportSession::pair(
        collaborator_principal(remote_id),
        collaborator_principal(remote_id),
        protocol(),
        LOCAL_QUEUE,
    );
    admitted.path.kind = PathKind::Relay;
    agent.admit(admitted).unwrap();
    let received = tokio::time::timeout(WAIT, gateway.accepted())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received.principal, collaborator_principal(remote_id));
    assert_eq!(received.protocol, protocol());
    assert_eq!(received.path.kind, PathKind::Relay);

    // Outgoing: the full address reaches the owner exactly as the Store gave it.
    let address = CollaboratorAddress {
        endpoint_id: remote_id,
        relay_url: Some("https://relay.example.invalid./".into()),
        direct_addresses: vec![
            "127.0.0.1:40001".parse().unwrap(),
            "[::1]:40002".parse().unwrap(),
        ],
    };
    let opened = tokio::time::timeout(
        WAIT,
        gateway.open(
            NetworkTarget::Collaborator {
                address: address.clone(),
            },
            protocol(),
        ),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(opened.principal, collaborator_principal(remote_id));
    assert_eq!(
        owner.targets.lock().unwrap().clone(),
        vec![NetworkTarget::Collaborator { address }]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_registration_is_the_links_and_withdraws_when_it_closes() {
    let owner = Owner::new(8, 0);
    let (agent, gateway) = links(owner.clone());
    let store_owner = 777;

    tokio::time::timeout(WAIT, gateway.listen_collaborators(store_owner, true))
        .await
        .unwrap()
        .unwrap();
    let listens = owner.listens();
    assert_eq!(listens.len(), 1);
    // The Agent registered its Link, not whatever the Store called itself.
    assert_eq!(listens[0], (agent.core.link_id, true));
    assert_ne!(listens[0].0, store_owner);

    tokio::time::timeout(WAIT, gateway.listen_collaborators(store_owner, false))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(owner.listens()[1], (agent.core.link_id, false));

    tokio::time::timeout(WAIT, gateway.listen_collaborators(store_owner, true))
        .await
        .unwrap()
        .unwrap();
    // The gateway goes away: the Agent's reader sees the end and withdraws.
    drop(gateway);
    eventually(|| owner.listens().last() == Some(&(agent.core.link_id, false))).await;
    assert_eq!(owner.listens().len(), 4);
    assert!(agent.is_closed());
}

/// Deterministic, with no wait: `close` is synchronous, so what it withdrew
/// (or did not) is visible the moment it returns.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_withdraws_exactly_the_registration_it_made() {
    // Never registered: closing withdraws nothing.
    let owner = Owner::new(1, 0);
    let (agent, _gateway) = links(owner.clone());
    agent.close();
    assert!(owner.listens().is_empty());

    // Registered: closing withdraws it before `close` returns.
    let owner = Owner::new(1, 0);
    let (agent, _gateway) = links(owner.clone());
    let egress: Arc<dyn NetworkEgress> = owner.clone();
    dispatch(&agent.core, Some(&egress), listen_frame(1, true)).unwrap();
    assert_eq!(owner.listens(), vec![(agent.core.link_id, true)]);
    agent.close();
    assert_eq!(
        owner.listens(),
        vec![(agent.core.link_id, true), (agent.core.link_id, false)]
    );
}

/// F4, deterministic: a listen request the reader decoded before the close
/// but applies after it never registers — the close already happened under
/// the guard the request takes — so no registration is left that no Link
/// would withdraw.
#[tokio::test(flavor = "multi_thread")]
async fn a_listen_request_that_loses_the_race_with_close_never_registers() {
    let owner = Owner::new(1, 0);
    let (agent, _gateway) = links(owner.clone());
    let egress: Arc<dyn NetworkEgress> = owner.clone();
    agent.close();
    dispatch(&agent.core, Some(&egress), listen_frame(1, true)).unwrap();
    assert!(owner.listens().is_empty(), "{:?}", owner.listens());
    assert!(!agent.core.collaborator.registered.load(Ordering::Acquire));
}

/// A reliable send can reorder requests; the Agent applies only a sequence
/// higher than the last, so a withdrawal is never undone by an older request.
#[tokio::test(flavor = "multi_thread")]
async fn an_older_request_never_undoes_a_newer_one() {
    let owner = Owner::new(4, 0);
    let (agent, _gateway) = links(owner.clone());
    let egress: Arc<dyn NetworkEgress> = owner.clone();
    dispatch(&agent.core, Some(&egress), listen_frame(2, false)).unwrap();
    dispatch(&agent.core, Some(&egress), listen_frame(1, true)).unwrap();
    assert_eq!(owner.listens(), vec![(agent.core.link_id, false)]);
    assert!(!agent.core.collaborator.registered.load(Ordering::Acquire));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_or_late_answer_neither_closes_the_link_nor_holds_anything() {
    // No confirmation is available: the owner never answers this one.
    let owner = Owner::new(0, 0);
    let (agent, gateway) = links(owner.clone());
    assert!(
        tokio::time::timeout(
            Duration::from_millis(200),
            gateway.listen_collaborators(1, true)
        )
        .await
        .is_err(),
        "the unanswered registration must not complete"
    );
    assert!(!gateway.is_closed() && !agent.is_closed());

    // The owner answers late; the waiter is gone and the answer is absorbed.
    owner.confirmations.add_permits(1);
    eventually(|| *gateway.core.collaborator.answered.borrow() == (1, true)).await;
    assert!(!gateway.is_closed() && !agent.is_closed());

    // Many abandoned requests later the Link still serves the next one: no
    // correlation table was filling up behind them.
    for _ in 0..(creation::CAPACITY * 2) {
        drop(gateway.listen_collaborators(1, true));
    }
    owner.confirmations.add_permits(creation::CAPACITY * 2 + 1);
    tokio::time::timeout(WAIT, gateway.listen_collaborators(1, false))
        .await
        .unwrap()
        .unwrap();
    assert!(!gateway.is_closed() && !agent.is_closed());

    // Ordinary sessions still cross.
    let (_peer, admitted) = TransportSession::pair(remote(), remote(), protocol(), LOCAL_QUEUE);
    agent.admit(admitted).unwrap();
    assert!(
        tokio::time::timeout(WAIT, gateway.accepted())
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_the_gateway_link_ends_a_pending_registration_wait_and_the_registration() {
    let owner = Owner::new(0, 0);
    let (_agent, gateway) = links(owner);
    let waiting = gateway.listen_collaborators(1, true);
    let ended = gateway.collaborator_registration_ended(1, 1);
    gateway.close();
    assert_eq!(
        tokio::time::timeout(WAIT, waiting).await.unwrap(),
        Err(EdgeError::Closed)
    );
    tokio::time::timeout(WAIT, ended)
        .await
        .expect("a closed Link ends every registration");
    assert_eq!(
        tokio::time::timeout(WAIT, gateway.listen_collaborators(1, true))
            .await
            .unwrap(),
        Err(EdgeError::Closed)
    );
}

/// F8: when the Agent's owner lets a registration go on its own, the gateway
/// hears it, for exactly that registration and not a newer one.
#[tokio::test(flavor = "multi_thread")]
async fn the_agent_tells_the_gateway_when_its_registration_ended() {
    let owner = Owner::new(8, 0);
    let (_agent, gateway) = links(owner.clone());
    let old = tokio::time::timeout(WAIT, gateway.listen_collaborators(1, true))
        .await
        .unwrap()
        .unwrap();
    let newer = tokio::time::timeout(WAIT, gateway.listen_collaborators(1, true))
        .await
        .unwrap()
        .unwrap();
    assert!(newer > old);
    let old_ended = gateway.collaborator_registration_ended(1, old);
    let newer_ended = gateway.collaborator_registration_ended(1, newer);
    tokio::pin!(old_ended, newer_ended);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut newer_ended)
            .await
            .is_err()
    );
    owner.lost.send_replace(true);
    tokio::time::timeout(WAIT, &mut newer_ended)
        .await
        .expect("the gateway did not hear the registration end");
    tokio::time::timeout(WAIT, &mut old_ended).await.unwrap();
    assert!(!gateway.is_closed());
}

/// F7: an open whose caller gave up leaves no pending entry, and is cancelled
/// at the Agent: the dial future is dropped, unanswered, and nothing is
/// opened behind the caller's back.
#[tokio::test(flavor = "multi_thread")]
async fn an_abandoned_open_cancels_the_dial() {
    let owner = Owner::new(0, 0);
    let (agent, gateway) = links(owner.clone());
    let remote_id = ReplicationEndpointSecret::generate().endpoint_id();
    let target = NetworkTarget::Collaborator {
        address: CollaboratorAddress::new(remote_id),
    };
    assert!(
        tokio::time::timeout(
            Duration::from_millis(200),
            gateway.open(target.clone(), protocol())
        )
        .await
        .is_err()
    );
    assert!(gateway.core.pending.lock().unwrap().is_empty());
    eventually(|| owner.abandoned.load(Ordering::SeqCst) == 1).await;
    assert!(agent.core.opening.lock().unwrap().is_empty());
    owner.answers.add_permits(1);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        owner.held.lock().unwrap().is_empty(),
        "the abandoned dial answered"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), gateway.accepted())
            .await
            .is_err()
    );
    assert!(!gateway.is_closed() && !agent.is_closed());

    // And the next open is answered normally.
    let opened = tokio::time::timeout(WAIT, gateway.open(target, protocol()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(opened.principal, collaborator_principal(remote_id));
}

/// F11: a reset, a late-answer reset included, waits for room on a full
/// control lane instead of being dropped.
#[tokio::test(flavor = "multi_thread")]
async fn a_reset_is_never_dropped_for_a_full_lane() {
    let (writer, _outgoing) = mpsc::channel(1);
    let (control, mut controls) = mpsc::channel(1);
    let core = Arc::new(Core {
        tasks: Mutex::new(Vec::new()),
        side: Side::Gateway,
        current: RwLock::new(()),
        creation: creation::State::new().0,
        collaborator: State::new(),
        signer: super::signer::State::new(None),
        link_id: next_owner(),
        egress: None,
        opening: Mutex::new(HashMap::new()),
        writer,
        control,
        routes: Arc::new(Mutex::new(HashMap::new())),
        pending: Arc::new(Mutex::new(HashMap::new())),
        next_session: AtomicU64::new(1),
        closed: AtomicBool::new(false),
        runtime: tokio::runtime::Handle::current(),
    });
    core.control
        .try_send(WireFrame {
            kind: Kind::Disconnected,
            session_id: 0,
            body: Vec::new(),
        })
        .unwrap();
    send_reset(&core, 3, 0x4c41_5445);
    assert_eq!(controls.recv().await.unwrap().kind, Kind::Disconnected);
    let reset = tokio::time::timeout(WAIT, controls.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!((reset.kind, reset.session_id), (Kind::Reset, 3));
}

/// F1, remote to Store: a collaborator session whose consumer does not read
/// cannot hold the gateway's reader. The Agent's pump stops at the credit
/// window, the backpressure reaches the source, own-device events keep
/// flowing, and nothing is lost once the consumer reads.
#[tokio::test(flavor = "multi_thread")]
async fn an_unread_collaborator_session_holds_nothing_shared() {
    let owner = Owner::new(0, 0);
    let (agent, gateway) = links(owner);
    let (source, admitted) = TransportSession::pair(remote(), remote(), protocol(), LOCAL_QUEUE);
    agent.admit(admitted).unwrap();
    let mut unread = tokio::time::timeout(WAIT, gateway.accepted())
        .await
        .unwrap()
        .unwrap();

    // The source fills until the bridge stops taking its chunks.
    let mut sent = 0usize;
    loop {
        match tokio::time::timeout(
            Duration::from_millis(300),
            source.send.send(vec![sent as u8; DATA_CHUNK]),
        )
        .await
        {
            Ok(Ok(())) => sent += 1,
            Ok(Err(error)) => panic!("the session failed: {error:?}"),
            Err(_) => break,
        }
        assert!(sent < 64, "nothing held the source back");
    }
    // Bounded by what is in flight: local queues and the credit window.
    assert!(sent <= 2 * LOCAL_QUEUE + CREDIT_WINDOW + 2, "sent {sent}");

    // Meanwhile own-device traffic on the same Link is not held.
    NetworkIngress::connected(&agent, device_connection(9)).unwrap();
    tokio::time::timeout(WAIT, gateway.connection_event())
        .await
        .expect("an unread collaborator session stalled the Link")
        .unwrap();
    let (_peer, other) = TransportSession::pair(remote(), remote(), protocol(), LOCAL_QUEUE);
    agent.admit(other).unwrap();
    tokio::time::timeout(WAIT, gateway.accepted())
        .await
        .expect("an unread collaborator session stalled the Link")
        .unwrap();

    // The slow reader is not punished: everything arrives, in order.
    for expected in 0..sent {
        let chunk = tokio::time::timeout(WAIT, unread.receive.recv())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(chunk, vec![expected as u8; DATA_CHUNK]);
    }
    source
        .send
        .send(vec![0xee; 10])
        .await
        .expect("the session still works after the stall");
    assert_eq!(
        tokio::time::timeout(WAIT, unread.receive.recv())
            .await
            .unwrap()
            .unwrap(),
        Some(vec![0xee; 10])
    );
}

/// F1, Store to remote: a Store writing to a remote that does not read
/// cannot hold the Agent's reader: the gateway's pump stops at the credit
/// window, and the Agent still serves the next open.
#[tokio::test(flavor = "multi_thread")]
async fn a_store_writing_to_a_remote_that_does_not_read_holds_nothing_shared() {
    let owner = Owner::new(0, 2);
    let (agent, gateway) = links(owner.clone());
    let target = NetworkTarget::Collaborator {
        address: CollaboratorAddress::new(ReplicationEndpointSecret::generate().endpoint_id()),
    };
    let writer = tokio::time::timeout(WAIT, gateway.open(target.clone(), protocol()))
        .await
        .unwrap()
        .unwrap();
    let mut sent = 0usize;
    loop {
        match tokio::time::timeout(
            Duration::from_millis(300),
            writer.send.send(vec![0x57; DATA_CHUNK]),
        )
        .await
        {
            Ok(Ok(())) => sent += 1,
            Ok(Err(error)) => panic!("the session failed: {error:?}"),
            Err(_) => break,
        }
        assert!(sent < 64, "nothing held the Store back");
    }
    assert!(sent <= 2 * LOCAL_QUEUE + CREDIT_WINDOW + 2, "sent {sent}");
    // The Agent's reader is free: a second open is served.
    let second = tokio::time::timeout(WAIT, gateway.open(target, protocol()))
        .await
        .expect("a stalled collaborator session held the Agent's reader")
        .unwrap();
    assert!(second.principal.collaborator().is_some());
    assert!(!agent.is_closed() && !gateway.is_closed());
}

/// A sender that exceeds the credit it was given is a broken peer: that
/// session is reset, the Link and every other session carry on.
#[tokio::test(flavor = "multi_thread")]
async fn a_sender_over_its_credit_loses_only_that_session() {
    let owner = Owner::new(0, 0);
    let (agent, gateway) = links(owner);
    let (_source, admitted) = TransportSession::pair(remote(), remote(), protocol(), LOCAL_QUEUE);
    agent.admit(admitted).unwrap();
    let mut victim = tokio::time::timeout(WAIT, gateway.accepted())
        .await
        .unwrap()
        .unwrap();
    // Bypass the pump: more chunks than any credit allows.
    for _ in 0..(CREDIT_WINDOW + LOCAL_QUEUE + 4) {
        agent
            .core
            .writer
            .send(WireFrame {
                kind: Kind::Data,
                session_id: victim.session_id,
                body: vec![1; 16],
            })
            .await
            .unwrap();
    }
    let outcome = tokio::time::timeout(WAIT, async {
        loop {
            match victim.receive.recv().await {
                Ok(Some(_)) => continue,
                other => break other,
            }
        }
    })
    .await
    .unwrap();
    assert!(matches!(outcome, Err(EdgeError::Reset(_))), "{outcome:?}");
    let (_peer, other) = TransportSession::pair(remote(), remote(), protocol(), LOCAL_QUEUE);
    agent.admit(other).unwrap();
    assert!(
        tokio::time::timeout(WAIT, gateway.accepted())
            .await
            .unwrap()
            .is_some()
    );
    assert!(!agent.is_closed() && !gateway.is_closed());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_registration_frame_in_the_wrong_direction_closes_like_any_bad_frame() {
    let owner = Owner::new(1, 0);
    let (agent, gateway) = links(owner);
    // The Agent never sends a listen request; one arriving at the gateway is a
    // broken peer, handled as the bridge handles any malformed frame.
    agent.core.control.try_send(listen_frame(1, true)).unwrap();
    eventually(|| gateway.is_closed()).await;
}

/// Input this build does not know is handled exactly as before the
/// collaborator kinds existed: an unknown frame kind stops the reader and
/// closes the Link, and a collaborator arm with a field it does not define is
/// refused like any other malformed open.
#[tokio::test(flavor = "multi_thread")]
async fn unknown_kinds_and_shapes_are_refused_as_before() {
    use tokio::io::AsyncWriteExt as _;
    assert_eq!(Kind::parse(11).unwrap(), Kind::CollaboratorListen);
    assert_eq!(Kind::parse(12).unwrap(), Kind::CollaboratorListenReply);
    assert_eq!(Kind::parse(13).unwrap(), Kind::CollaboratorCredit);
    assert_eq!(Kind::parse(14).unwrap(), Kind::CollaboratorEnded);
    assert_eq!(Kind::parse(15).unwrap(), Kind::CollaboratorKnown);
    // 16 and 17 are the signer family's; 18 and 19 ask the Agent for this
    // device's collaborator address; 20 is the first kind nobody knows.
    assert_eq!(Kind::parse(16).unwrap(), Kind::SignerRequest);
    assert_eq!(Kind::parse(17).unwrap(), Kind::SignerReply);
    assert_eq!(Kind::parse(18).unwrap(), Kind::CollaboratorAddressRequest);
    assert_eq!(Kind::parse(19).unwrap(), Kind::CollaboratorAddressReply);
    assert!(Kind::parse(20).is_err());

    let (mut raw, gateway_stream) = tokio::io::duplex(DATA_CHUNK * 2);
    let gateway = Link::attach(gateway_stream, Side::Gateway, None).unwrap();
    let mut header = [0u8; HEADER_LEN];
    header[..4].copy_from_slice(&MAGIC);
    header[4] = WIRE_VERSION;
    header[5] = 20;
    raw.write_all(&header).await.unwrap();
    eventually(|| gateway.is_closed()).await;

    let metadata = OpenMetadata {
        principal: remote(),
        protocol: protocol(),
        path: koru_network_edge::PathMetadata {
            kind: PathKind::Direct,
            outbound: false,
            selected_is_ip: true,
        },
        connection_id: 3,
    };
    let mut encoded = serde_json::to_value(&metadata).unwrap();
    assert!(serde_json::from_value::<OpenMetadata>(encoded.clone()).is_ok());
    encoded["principal"]["collaborator"]["relationship_id"] = serde_json::json!("x");
    assert!(serde_json::from_value::<OpenMetadata>(encoded).is_err());

    let request = OpenRequest {
        target: NetworkTarget::Collaborator {
            address: CollaboratorAddress::new(ReplicationEndpointSecret::generate().endpoint_id()),
        },
        protocol: protocol(),
    };
    let mut encoded = serde_json::to_value(&request).unwrap();
    assert!(serde_json::from_value::<OpenRequest>(encoded.clone()).is_ok());
    encoded["target"]["address"]["credential"] = serde_json::json!("x");
    assert!(serde_json::from_value::<OpenRequest>(encoded).is_err());
}

#[test]
fn listen_and_ended_bodies_refuse_unknown_fields() {
    assert!(serde_json::from_slice::<ListenBody>(br#"{"sequence":1,"listening":true}"#).is_ok());
    assert!(
        serde_json::from_slice::<ListenBody>(br#"{"sequence":1,"listening":true,"owner":3}"#)
            .is_err()
    );
    assert!(serde_json::from_slice::<EndedBody>(br#"{"sequence":1}"#).is_ok());
    assert!(serde_json::from_slice::<EndedBody>(br#"{"sequence":1,"owner":3}"#).is_err());
}

/// The owner as the real runtime answers a Link that asks again while it
/// already holds the registration: the same token every time, and an end
/// that comes only when the test says.
struct SameRegistration {
    ended: tokio::sync::watch::Sender<bool>,
}

impl NetworkEgress for SameRegistration {
    fn open(
        &self,
        _: NetworkTarget,
        _: ProtocolToken,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<TransportSession, EdgeError>> + Send + '_>,
    > {
        Box::pin(async { Err(EdgeError::Closed) })
    }
    fn listen_collaborators(
        &self,
        _: u64,
        _: bool,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u64, EdgeError>> + Send + 'static>>
    {
        Box::pin(async { Ok(1) })
    }
    fn collaborator_registration_ended(
        &self,
        _: u64,
        _: u64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>> {
        let mut ended = self.ended.subscribe();
        Box::pin(async move {
            let _ = ended.wait_for(|ended| *ended).await;
        })
    }
}

/// Review round: listen requests repeated for a registration the Link
/// already holds leave one watcher, not one per request, and the end is
/// still reported, under the highest sequence, which answers every wait.
#[tokio::test(flavor = "multi_thread")]
async fn repeated_listen_requests_leave_one_watcher_per_registration() {
    let owner = Arc::new(SameRegistration {
        ended: tokio::sync::watch::channel(false).0,
    });
    let (agent_stream, gateway_stream) = tokio::io::duplex(DATA_CHUNK * 2);
    let agent = Link::attach(agent_stream, Side::Agent, Some(owner.clone())).unwrap();
    let gateway = Link::attach(gateway_stream, Side::Gateway, None).unwrap();
    let egress: Arc<dyn NetworkEgress> = owner.clone();
    const REQUESTS: u64 = 50;
    // One at a time, as the Store asks: each answered before the next.
    for sequence in 1..=REQUESTS {
        dispatch(&agent.core, Some(&egress), listen_frame(sequence, true)).unwrap();
        eventually(|| gateway.core.collaborator.answered.borrow().0 == sequence).await;
    }
    let live = || {
        agent
            .core
            .tasks
            .lock()
            .unwrap()
            .iter()
            .filter(|task| !task.is_finished())
            .count()
    };
    // The reader, the writer, the creation queue and one watcher remain.
    eventually(|| live() <= 8).await;
    owner.ended.send_replace(true);
    eventually(|| *gateway.core.collaborator.ended.borrow() == REQUESTS).await;
}

/// Review round: listen requests whose answers are not taken up are bounded.
/// With the owner never confirming, `LISTEN_PLACES` requests hold every
/// place and one more closes the Link, instead of one more task per request.
#[tokio::test(flavor = "multi_thread")]
async fn listen_requests_beyond_their_places_close_the_link() {
    let owner = Owner::new(0, 0);
    let (agent, _gateway) = links(owner.clone());
    let egress: Arc<dyn NetworkEgress> = owner.clone();
    for sequence in 1..=LISTEN_PLACES as u64 {
        dispatch(&agent.core, Some(&egress), listen_frame(sequence, true)).unwrap();
    }
    assert_eq!(
        agent.core.collaborator.listening_places.taken(),
        LISTEN_PLACES
    );
    assert!(!agent.is_closed());
    dispatch(
        &agent.core,
        Some(&egress),
        listen_frame(LISTEN_PLACES as u64 + 1, true),
    )
    .unwrap();
    assert!(
        agent.is_closed(),
        "one request too many did not close the Link"
    );
}

/// H3 (review attack, renamed): a bridge peer that writes Data for routes the
/// Agent never had and does not read its side of the socket cannot make the
/// Agent hold one waiting reset per frame: past the reset places the Link
/// closes, and its tasks with it.
#[tokio::test(flavor = "multi_thread")]
async fn stale_data_from_a_peer_that_does_not_read_is_bounded() {
    use tokio::io::AsyncWriteExt;
    let owner = Owner::new(0, 0);
    let (agent_stream, mut raw) = tokio::io::duplex(1024);
    let agent = Link::attach(agent_stream, Side::Agent, Some(owner)).unwrap();
    const FRAMES: u64 = 20_000;
    let mut bytes = Vec::new();
    for index in 0..FRAMES {
        crate::wire::write_wire(
            &mut bytes,
            WireFrame {
                kind: Kind::Data,
                session_id: 2 * index + 1,
                body: vec![0],
            },
        )
        .unwrap();
    }
    // The Agent's reader keeps reading until it gives up on the peer.
    let _ = tokio::time::timeout(Duration::from_secs(30), raw.write_all(&bytes)).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let pending = agent
        .core
        .tasks
        .lock()
        .unwrap()
        .iter()
        .filter(|task| !task.is_finished())
        .count();
    assert!(
        pending < RESET_PLACES,
        "{pending} reset tasks wait on the control lane for {FRAMES} stale frames"
    );
    assert!(
        agent.is_closed(),
        "a peer provoking resets it never read kept its Link"
    );
    drop(raw);
}

/// H3: a peer that does read is never closed for a burst of stale Data.
#[tokio::test(flavor = "multi_thread")]
async fn stale_data_from_a_reading_peer_never_closes_the_link() {
    let owner = Owner::new(0, 0);
    let (agent, gateway) = links(owner);
    for index in 0..2_000u64 {
        gateway
            .core
            .writer
            .send(WireFrame {
                kind: Kind::Data,
                session_id: 2 * index + 1_000_001,
                body: vec![0],
            })
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!agent.is_closed() && !gateway.is_closed());
}
