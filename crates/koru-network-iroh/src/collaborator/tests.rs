// SPDX-License-Identifier: MPL-2.0

//! Two in-process endpoints, isolated (no address lookup, no relay unless the
//! test starts its own), exchanging collaborator sessions. Deadlines in the
//! shortened limits keep a factor of two or more between any two that a test
//! tells apart, because this machine is often loaded.

use super::*;
use koru_device::{
    DeviceDescriptorV1, DeviceId, DeviceSigningKey, RelationshipId, ReplicationEndpointSecret,
};
use koru_network_edge::collaborator::{CollaboratorError, CollaboratorSession, encode_frame};
use koru_network_edge::{ConnectionMetadata, EdgeError, NetworkPrincipal};
use koru_store_core::WorkspaceId;
use koru_sync_control::{AuthorizationSnapshot, AuthorizedPeer, ControlSessionId};

const WAIT: Duration = Duration::from_secs(10);

/// The Store as far as the transport can tell: every session and connection
/// event it was handed.
#[derive(Default)]
struct Ingress {
    sessions: Mutex<Vec<TransportSession>>,
    connected: Mutex<Vec<ConnectionMetadata>>,
}

impl NetworkIngress for Ingress {
    fn admit(&self, session: TransportSession) -> Result<(), EdgeError> {
        self.sessions.lock().unwrap().push(session);
        Ok(())
    }

    fn connected(&self, connection: ConnectionMetadata) -> Result<(), EdgeError> {
        self.connected.lock().unwrap().push(connection);
        Ok(())
    }
}

impl Ingress {
    fn count(&self) -> usize {
        self.sessions.lock().unwrap().len()
    }

    async fn next(&self) -> TransportSession {
        tokio::time::timeout(WAIT, async {
            loop {
                if let Some(session) = self.sessions.lock().unwrap().pop() {
                    return session;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("no collaborator session reached the Store")
    }
}

struct Node {
    runtime: RuntimeHandle,
    ingress: Arc<Ingress>,
    endpoint: ReplicationEndpointId,
}

impl Node {
    async fn start(limits: Limits) -> Self {
        Self::start_with(IrohNetworkConfig::isolated(), limits).await
    }

    async fn start_with(config: IrohNetworkConfig, limits: Limits) -> Self {
        let secret = ReplicationEndpointSecret::generate();
        let ingress = Arc::new(Ingress::default());
        let runtime =
            RuntimeHandle::spawn_with_opaque_ingress_and_limits(config, ingress.clone(), limits);
        runtime.provision_endpoint(secret.secret_bytes());
        eventually(|| runtime.endpoint_addr().is_some()).await;
        Self {
            runtime,
            ingress,
            endpoint: secret.endpoint_id(),
        }
    }

    /// The full address this node would publish in a code.
    fn address(&self) -> CollaboratorAddress {
        let addr = self.runtime.endpoint_addr().unwrap();
        CollaboratorAddress {
            endpoint_id: ReplicationEndpointId::from_bytes(*addr.id.as_bytes()),
            relay_url: addr.relay_urls().next().map(ToString::to_string),
            direct_addresses: addr.ip_addrs().copied().collect(),
        }
    }

    async fn listen(&self) -> u64 {
        self.runtime.listen_collaborators(1, true).await.unwrap()
    }

    async fn open(&self, to: CollaboratorAddress) -> Result<TransportSession, EdgeError> {
        tokio::time::timeout(
            WAIT * 3,
            self.runtime.open_product_session(
                koru_network_edge::NetworkTarget::Collaborator { address: to },
                collaborator_protocol(),
            ),
        )
        .await
        .expect("open neither succeeded nor failed")
    }
}

fn short_limits() -> Limits {
    Limits {
        incoming: 4,
        pending: 2,
        per_endpoint: 1,
        outgoing: 4,
        handshake: Duration::from_millis(1500),
        admission: Duration::from_secs(30),
        frame: Duration::from_secs(1),
        idle: Duration::from_secs(4),
        write: Duration::from_secs(3),
        dial: Duration::from_secs(3),
        open: Duration::from_secs(5),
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

/// Every session task has ended and given its slots back.
async fn slots_back(runtime: &RuntimeHandle, limits: Limits) {
    eventually(|| {
        runtime.collaborators.live() == 0
            && runtime.collaborators.free_permits()
                == (limits.incoming, limits.pending, limits.outgoing)
    })
    .await;
}

fn remote_of(session: &TransportSession) -> ReplicationEndpointId {
    session
        .principal
        .collaborator()
        .expect("a collaborator principal")
        .endpoint_id
}

/// A bare iroh endpoint standing in for a device this runtime has never
/// seen. It speaks the ALPN by hand, so a test can misbehave on purpose.
async fn stranger() -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .secret_key(iroh::SecretKey::generate())
        .relay_mode(iroh::RelayMode::Disabled)
        .bind()
        .await
        .expect("a bare endpoint binds")
}

fn node_addr(node: &Node) -> EndpointAddr {
    node.runtime.endpoint_addr().unwrap()
}

async fn stranger_session(
    stranger: &Endpoint,
    to: EndpointAddr,
) -> (
    iroh::endpoint::Connection,
    iroh::endpoint::SendStream,
    iroh::endpoint::RecvStream,
) {
    let connection = stranger.connect(to, COLLABORATOR_ALPN_V1).await.unwrap();
    let (mut send, recv) = connection.open_bi().await.unwrap();
    send.write_all(&HELLO).await.unwrap();
    (connection, send, recv)
}

/// Whether `connection` is closed by the other side within `within`.
async fn closed_within(connection: &iroh::endpoint::Connection, within: Duration) -> bool {
    tokio::time::timeout(within, connection.closed())
        .await
        .is_ok()
}

#[test]
fn the_endpoint_offers_the_collaborator_alpn_only_while_registered() {
    // What a production build, which registers nothing, offers: exactly the
    // three protocols it offered before this channel existed.
    assert_eq!(
        endpoint_alpns(false),
        vec![
            b"koru/replication/1".to_vec(),
            b"koru/pairing/1".to_vec(),
            b"koru/enrollment/1".to_vec(),
        ]
    );
    assert!(endpoint_alpns(true).contains(&COLLABORATOR_ALPN_V1.to_vec()));
    assert_eq!(COLLABORATOR_ALPN_V1, b"koru/collab/1");
    assert_eq!(
        collaborator_protocol().as_str().as_bytes(),
        COLLABORATOR_ALPN_V1
    );
}

#[test]
fn the_released_protocol_numbers_did_not_move() {
    assert_eq!(PEER_PROTOCOL_VERSION, 6);
    assert_eq!(REPLICATION_ALPN_V1, b"koru/replication/1");
    assert_eq!(PAIRING_ALPN_V1, b"koru/pairing/1");
    assert_eq!(ENROLLMENT_ALPN_V1, b"koru/enrollment/1");
}

/// Decisive test 1, direct path: full addresses, no lookup, no relay. Each
/// side sees the other's true endpoint id, in both directions of dialing.
#[tokio::test(flavor = "multi_thread")]
async fn two_endpoints_exchange_sessions_over_a_direct_path_by_full_address() {
    let a = Node::start(Limits::default()).await;
    let b = Node::start(Limits::default()).await;
    a.listen().await;
    b.listen().await;

    let to_b = a.open(b.address()).await.expect("A dials B");
    assert_eq!(remote_of(&to_b), b.endpoint);
    assert!(to_b.path.outbound);
    assert_eq!(to_b.path.kind, PathKind::Direct);
    let at_b = b.ingress.next().await;
    assert_eq!(remote_of(&at_b), a.endpoint);
    assert!(!at_b.path.outbound);

    let mut a_side = CollaboratorSession::from_transport(to_b).unwrap();
    let mut b_side = CollaboratorSession::from_transport(at_b).unwrap();
    b_side.admit().await.unwrap();
    a_side.send_frame(b"from A").await.unwrap();
    assert_eq!(b_side.recv_frame().await.unwrap(), Some(b"from A".to_vec()));
    b_side
        .send_frame(&vec![0x5a; MAX_FRAME_BYTES])
        .await
        .unwrap();
    assert_eq!(
        b_side.remote_endpoint(),
        a.endpoint,
        "B's view of who dialed"
    );
    assert_eq!(
        a_side.recv_frame().await.unwrap(),
        Some(vec![0x5a; MAX_FRAME_BYTES])
    );

    // A graceful end on both sides.
    a_side.finish();
    assert_eq!(b_side.recv_frame().await.unwrap(), None);
    b_side.finish();
    assert_eq!(a_side.recv_frame().await.unwrap(), None);
    drop(a_side);
    drop(b_side);

    // And the other way round.
    let to_a = b.open(a.address()).await.expect("B dials A");
    assert_eq!(remote_of(&to_a), a.endpoint);
    let at_a = a.ingress.next().await;
    assert_eq!(remote_of(&at_a), b.endpoint);

    a.runtime.clear();
    b.runtime.clear();
}

/// Decisive test 1, identity: an address whose routes lead to B but whose
/// endpoint id is someone else's is refused, and B's Store sees nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_whose_remote_is_not_the_dialed_endpoint_is_refused() {
    let a = Node::start(Limits::default()).await;
    let b = Node::start(Limits::default()).await;
    a.listen().await;
    b.listen().await;
    let mut wrong = b.address();
    wrong.endpoint_id = ReplicationEndpointSecret::generate().endpoint_id();
    assert_eq!(a.open(wrong).await.err(), Some(EdgeError::Closed));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(b.ingress.count(), 0);
    // Nothing of the refused dial stays in A's pool.
    slots_back(&a.runtime, Limits::default()).await;
}

/// Decisive test 1, relay-only: the other device has no IP transport at all,
/// so the relay is the only path, both when it dials us and when we dial it.
#[tokio::test(flavor = "multi_thread")]
async fn sessions_cross_a_relay_only_path_in_both_directions() {
    let relay = koru_relay_test_support::TestRelayServer::start()
        .await
        .expect("in-memory relay starts");
    let relay_url = relay.url().clone();
    let node = Node::start_with(
        IrohNetworkConfig {
            relay_provider: RelayProviderConfig::CustomUrls(vec![relay_url.to_string()]),
            address_lookup: AddressLookupConfig::Disabled,
            direct_paths: DirectPathPolicy::Prefer,
        },
        Limits::default(),
    )
    .await;
    node.listen().await;
    eventually(|| {
        matches!(
            node.runtime.status().relay,
            RelayConnectionStatus::Connected { .. }
        )
    })
    .await;

    let peer_secret = iroh::SecretKey::generate();
    let peer_id = ReplicationEndpointId::from_bytes(*peer_secret.public().as_bytes());
    let peer = relay_only_peer(peer_secret, &relay_url).await;

    // The peer dials us through the relay.
    let node_id = EndpointId::from_bytes(node.endpoint.as_bytes()).unwrap();
    let (_connection, mut send, _recv) = stranger_session(
        &peer,
        EndpointAddr::new(node_id).with_relay_url(relay_url.clone()),
    )
    .await;
    send.write_all(&encode_frame(b"over the relay").unwrap())
        .await
        .unwrap();
    let incoming = node.ingress.next().await;
    assert_eq!(remote_of(&incoming), peer_id);
    assert_eq!(incoming.path.kind, PathKind::Relay);
    let mut incoming = CollaboratorSession::from_transport(incoming).unwrap();
    assert_eq!(
        incoming.recv_frame().await.unwrap(),
        Some(b"over the relay".to_vec())
    );

    // We dial the peer by its relay alone; it echoes one frame.
    let echo = tokio::spawn(echo_one_frame(peer.clone()));
    let mut to_peer = CollaboratorAddress::new(peer_id);
    to_peer.relay_url = Some(relay_url.to_string());
    let outgoing = node.open(to_peer).await.expect("dial through the relay");
    assert_eq!(remote_of(&outgoing), peer_id);
    assert_eq!(outgoing.path.kind, PathKind::Relay);
    let mut outgoing = CollaboratorSession::from_transport(outgoing).unwrap();
    outgoing.send_frame(b"echo me").await.unwrap();
    assert_eq!(
        outgoing.recv_frame().await.unwrap(),
        Some(b"echo me".to_vec())
    );
    let (hello, _connection) = echo.await.unwrap().expect("the peer echoed");
    assert_eq!(hello, HELLO);

    node.runtime.clear();
    peer.close().await;
    relay.shutdown().await.expect("relay shuts down");
}

async fn relay_only_peer(secret: iroh::SecretKey, relay_url: &iroh::RelayUrl) -> Endpoint {
    let peer = Endpoint::builder(presets::Minimal)
        .secret_key(secret)
        .relay_mode(iroh::RelayMode::Custom(iroh::RelayMap::from(
            relay_url.clone(),
        )))
        .clear_ip_transports()
        .alpns(vec![COLLABORATOR_ALPN_V1.to_vec()])
        .bind()
        .await
        .expect("relay-only peer binds");
    peer.online().await;
    peer
}

async fn echo_one_frame(peer: Endpoint) -> Option<([u8; 4], iroh::endpoint::Connection)> {
    let connection = peer.accept().await?.await.ok()?;
    let (mut send, mut recv) = connection.accept_bi().await.ok()?;
    let mut hello = [0u8; 4];
    recv.read_exact(&mut hello).await.ok()?;
    let mut header = [0u8; 4];
    recv.read_exact(&mut header).await.ok()?;
    let mut body = vec![0u8; u32::from_be_bytes(header) as usize];
    recv.read_exact(&mut body).await.ok()?;
    send.write_all(&encode_frame(&body).unwrap()).await.ok()?;
    let _ = send.finish();
    let _ = send.stopped().await;
    Some((hello, connection))
}

/// F9: with relays switched off, a collaborator session only a relay carries
/// ends, and a new one arriving over the relay is refused, as own-device
/// connections are.
#[tokio::test(flavor = "multi_thread")]
async fn relay_only_collaborator_sessions_are_refused_while_relays_are_off() {
    let relay = koru_relay_test_support::TestRelayServer::start()
        .await
        .expect("in-memory relay starts");
    let relay_url = relay.url().clone();
    let node = Node::start_with(
        IrohNetworkConfig {
            relay_provider: RelayProviderConfig::CustomUrls(vec![relay_url.to_string()]),
            address_lookup: AddressLookupConfig::Disabled,
            direct_paths: DirectPathPolicy::Prefer,
        },
        Limits::default(),
    )
    .await;
    node.listen().await;
    eventually(|| {
        matches!(
            node.runtime.status().relay,
            RelayConnectionStatus::Connected { .. }
        )
    })
    .await;
    let peer = relay_only_peer(iroh::SecretKey::generate(), &relay_url).await;
    let node_id = EndpointId::from_bytes(node.endpoint.as_bytes()).unwrap();
    let via_relay = EndpointAddr::new(node_id).with_relay_url(relay_url.clone());
    let (first, _send, _recv) = stranger_session(&peer, via_relay.clone()).await;
    let mut session = CollaboratorSession::from_transport(node.ingress.next().await).unwrap();

    node.runtime
        .replace_relay_provider(RelayProviderConfig::Disabled);
    assert!(
        closed_within(&first, WAIT).await,
        "the relay-only session survived"
    );
    assert!(session.recv_frame().await.is_err());

    if let Ok(Ok(again)) =
        tokio::time::timeout(WAIT, peer.connect(via_relay, COLLABORATOR_ALPN_V1)).await
    {
        assert!(
            closed_within(&again, WAIT).await,
            "a relay-only collaborator connection was accepted with relays off"
        );
    }
    assert_eq!(node.ingress.count(), 0);
    node.runtime.clear();
    peer.close().await;
    relay.shutdown().await.expect("relay shuts down");
}

/// Decisive test 2: with no registration the protocol is refused at the
/// handshake, the runtime will not dial it either, and nothing reaches the
/// Store. This is the production state, since nothing registers.
#[tokio::test(flavor = "multi_thread")]
async fn without_a_registration_the_protocol_is_refused_and_nothing_reaches_the_store() {
    let a = Node::start(Limits::default()).await;
    let b = Node::start(Limits::default()).await;
    assert!(!b.runtime.collaborators_listening());

    // A stranger's handshake for the ALPN fails: B does not offer it.
    let stranger = stranger().await;
    assert!(
        tokio::time::timeout(WAIT, stranger.connect(node_addr(&b), COLLABORATOR_ALPN_V1))
            .await
            .unwrap()
            .is_err()
    );
    // B's own runtime refuses to dial on it.
    assert_eq!(b.open(a.address()).await.err(), Some(EdgeError::Closed));
    // A registered dialer is refused by unregistered B.
    a.listen().await;
    assert_eq!(a.open(b.address()).await.err(), Some(EdgeError::Closed));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(b.ingress.count(), 0);
    assert!(b.ingress.connected.lock().unwrap().is_empty());
    stranger.close().await;
}

/// Decisive test 2, withdrawal: open sessions end, the protocol is refused
/// again, a stale owner cannot withdraw someone else's registration, and a
/// new registration works.
#[tokio::test(flavor = "multi_thread")]
async fn withdrawal_ends_open_sessions_and_refuses_again() {
    let a = Node::start(Limits::default()).await;
    let b = Node::start(Limits::default()).await;
    a.listen().await;
    b.listen().await;
    let to_b = a.open(b.address()).await.unwrap();
    let at_b = b.ingress.next().await;
    let mut a_side = CollaboratorSession::from_transport(to_b).unwrap();
    let mut b_side = CollaboratorSession::from_transport(at_b).unwrap();

    // Another owner (an old bridge link) withdrawing changes nothing.
    b.runtime.listen_collaborators(2, false).await.unwrap();
    assert!(b.runtime.collaborators_listening());
    a_side.send_frame(b"still here").await.unwrap();
    assert_eq!(
        b_side.recv_frame().await.unwrap(),
        Some(b"still here".to_vec())
    );

    b.runtime.listen_collaborators(1, false).await.unwrap();
    assert!(!b.runtime.collaborators_listening());
    assert!(
        tokio::time::timeout(WAIT, a_side.recv_frame())
            .await
            .unwrap()
            .is_err()
    );
    assert!(
        tokio::time::timeout(WAIT, b_side.recv_frame())
            .await
            .unwrap()
            .is_err()
    );
    eventually(|| b.runtime.collaborators.live() == 0).await;
    assert_eq!(a.open(b.address()).await.err(), Some(EdgeError::Closed));

    b.listen().await;
    let again = a.open(b.address()).await.expect("registered again");
    assert_eq!(remote_of(&again), b.endpoint);
    a.runtime.clear();
    b.runtime.clear();
}

/// F8: a registration's token ends when its owner withdraws, when another
/// owner takes over, and when the runtime is cleared — so whoever holds it
/// can tell its Store.
#[tokio::test(flavor = "multi_thread")]
async fn a_registration_ends_on_withdrawal_takeover_and_clear() {
    let node = Node::start(Limits::default()).await;
    let ended = |token| {
        let wait = node.runtime.collaborator_registration_ended(1, token);
        async move { tokio::time::timeout(WAIT, wait).await.is_ok() }
    };

    let token = node.listen().await;
    let pending = node.runtime.collaborator_registration_ended(1, token);
    tokio::pin!(pending);
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut pending)
            .await
            .is_err(),
        "a held registration has not ended"
    );
    // The same owner asking again keeps the same registration.
    assert_eq!(node.listen().await, token);
    node.runtime.listen_collaborators(1, false).await.unwrap();
    assert!(tokio::time::timeout(WAIT, pending).await.is_ok());
    // A token that is no longer held has ended at once.
    assert!(ended(token).await);

    let token = node.listen().await;
    node.runtime.listen_collaborators(2, true).await.unwrap();
    assert!(ended(token).await, "a takeover ends the old registration");

    let token = node.runtime.listen_collaborators(2, true).await.unwrap();
    let after_clear = node.runtime.collaborator_registration_ended(2, token);
    node.runtime.clear();
    assert!(tokio::time::timeout(WAIT, after_clear).await.is_ok());
    assert!(!node.runtime.collaborators_listening());
}

/// Decisive test 3: a flood of half-open handshakes from strangers stays
/// inside the caps, does not hold up own-device replication on the same
/// endpoint, and is released on deadline.
#[tokio::test(flavor = "multi_thread")]
async fn a_flood_of_strangers_stays_inside_the_caps_and_does_not_starve_own_devices() {
    let limits = short_limits();
    let b = Node::start(limits).await;
    b.listen().await;
    let b_addr = node_addr(&b);

    // An own device of B's: authorized for replication.
    let own_secret = iroh::SecretKey::generate();
    let own_id = ReplicationEndpointId::from_bytes(*own_secret.public().as_bytes());
    let own = Endpoint::builder(presets::Minimal)
        .secret_key(own_secret)
        .relay_mode(iroh::RelayMode::Disabled)
        .bind()
        .await
        .unwrap();
    let own_device = DeviceId::new();
    b.runtime.replace_authorization(AuthorizationSnapshot {
        evidence_fingerprint: [0; 32],
        session_id: ControlSessionId::new(),
        sequence: 1,
        local_device: DeviceId::new(),
        peers: vec![AuthorizedPeer {
            relationship_id: RelationshipId::new(),
            device_id: own_device,
            endpoint_id: own_id,
            all_data: true,
            authorized_profiles: Vec::new(),
            workspaces: vec![WorkspaceId::new()],
            via: None,
            display_name: None,
            build: None,
        }],
        local_build: None,
    });

    // Strangers connect and never open their stream: half-open handshakes.
    let mut strangers = Vec::new();
    let mut held = Vec::new();
    for _ in 0..12 {
        let endpoint = stranger().await;
        if let Ok(Ok(connection)) = tokio::time::timeout(
            Duration::from_secs(2),
            endpoint.connect(b_addr.clone(), COLLABORATOR_ALPN_V1),
        )
        .await
        {
            held.push(connection);
        }
        strangers.push(endpoint);
        assert!(
            b.runtime.collaborators.live() <= limits.pending,
            "half-open sessions exceeded the handshake cap"
        );
    }

    // Own-device replication on the same endpoint is not held back.
    let replication = tokio::time::timeout(
        Duration::from_secs(5),
        own.connect(b_addr.clone(), REPLICATION_ALPN_V1),
    )
    .await
    .expect("own-device replication was held up by the flood")
    .expect("own-device replication connects");
    eventually(|| {
        b.ingress.connected.lock().unwrap().iter().any(|seen| {
            seen.principal
                .device()
                .is_some_and(|d| d.device_id == own_device)
        })
    })
    .await;
    assert!(b.runtime.collaborators.live() <= limits.pending);

    // Every half-open session is released on its deadline.
    slots_back(&b.runtime, limits).await;
    for connection in &held {
        let _ = tokio::time::timeout(WAIT, connection.closed()).await;
    }
    // The flood never reached the Store.
    assert_eq!(b.ingress.count(), 0);

    // A well-behaved stranger gets in once the flood is gone.
    let late = stranger().await;
    let (_c, _s, _r) = stranger_session(&late, b_addr.clone()).await;
    let session = b.ingress.next().await;
    assert_eq!(
        remote_of(&session),
        ReplicationEndpointId::from_bytes(*late.id().as_bytes())
    );

    drop(replication);
    b.runtime.clear();
    for endpoint in strangers {
        endpoint.close().await;
    }
    own.close().await;
    late.close().await;
}

struct EchoEnrollment;

impl EnrollmentHandler for EchoEnrollment {
    fn handle<'a>(&'a self, session: &'a mut EnrollmentSession) -> EnrollmentHandlerFuture<'a> {
        Box::pin(async move {
            let frame = session
                .receive_frame()
                .await
                .map_err(|_| EnrollmentHandlerError::refused("invalid_frame"))?;
            session
                .send_frame(&frame)
                .await
                .map_err(|_| EnrollmentHandlerError::refused("send_failed"))
        })
    }
}

/// Decisive test 3, with traffic: strangers fill every incoming slot with
/// established sessions that keep sending into a Store that does not read,
/// more wait half-open, and meanwhile an enrollment round trip and a whole
/// pairing exchange on the same endpoint complete.
#[tokio::test(flavor = "multi_thread")]
async fn pairing_and_enrollment_complete_while_strangers_send_into_every_slot() {
    let limits = Limits {
        handshake: Duration::from_secs(10),
        ..short_limits()
    };
    let b_endpoint_secret = ReplicationEndpointSecret::generate();
    let ingress = Arc::new(Ingress::default());
    let b = RuntimeHandle::spawn_with_opaque_ingress_and_limits(
        IrohNetworkConfig::isolated(),
        ingress.clone(),
        limits,
    );
    b.provision_endpoint(b_endpoint_secret.secret_bytes());
    eventually(|| b.endpoint_addr().is_some()).await;
    b.listen_collaborators(1, true).await.unwrap();
    b.set_enrollment_handler(Some(Arc::new(EchoEnrollment)));
    let b_addr = b.endpoint_addr().unwrap();

    // Established sessions, each writing frames until the Store's refusal to
    // read holds it back.
    let mut floods = Vec::new();
    let mut endpoints = Vec::new();
    for _ in 0..limits.incoming {
        let endpoint = stranger().await;
        let (connection, mut send, recv) = stranger_session(&endpoint, b_addr.clone()).await;
        floods.push(tokio::spawn(async move {
            let frame = encode_frame(&[0x46; 1024]).unwrap();
            let mut sent = 0usize;
            while let Ok(Ok(())) =
                tokio::time::timeout(Duration::from_secs(1), send.write_all(&frame)).await
            {
                sent += 1;
            }
            (sent, connection, send, recv)
        }));
        endpoints.push(endpoint);
    }
    eventually(|| ingress.count() == limits.incoming).await;
    // And more strangers half-open on top.
    let mut half_open = Vec::new();
    for _ in 0..limits.pending * 2 {
        let endpoint = stranger().await;
        if let Ok(Ok(connection)) = tokio::time::timeout(
            Duration::from_secs(2),
            endpoint.connect(b_addr.clone(), COLLABORATOR_ALPN_V1),
        )
        .await
        {
            half_open.push(connection);
        }
        endpoints.push(endpoint);
    }

    // Enrollment, on the same endpoint.
    let a_endpoint = ReplicationEndpointSecret::generate();
    let a = RuntimeHandle::spawn(IrohNetworkConfig::isolated());
    a.provision_endpoint(a_endpoint.secret_bytes());
    eventually(|| a.endpoint_addr().is_some()).await;
    let started = std::time::Instant::now();
    let mut enrollment = tokio::time::timeout(
        Duration::from_secs(5),
        a.open_enrollment_at(b_endpoint_secret.endpoint_id(), b_addr.clone()),
    )
    .await
    .expect("enrollment was held up by the flood")
    .expect("enrollment opens");
    let frame = koru_pairing::EnrollmentFrameV1::Error {
        code: "roundtrip".into(),
    };
    enrollment.send_frame(&frame).await.unwrap();
    assert_eq!(enrollment.receive_frame().await.unwrap(), frame);

    // Pairing, on the same endpoint.
    let inviter_key = DeviceSigningKey::generate();
    let joiner_key = DeviceSigningKey::generate();
    let invitation = koru_pairing::PairingInvitationV1::new(
        DeviceDescriptorV1::new(
            DeviceId::new(),
            "Windows".into(),
            &inviter_key,
            b_endpoint_secret.endpoint_id(),
            1,
        ),
        None,
    );
    b.begin_pairing(invitation.clone());
    let half = koru_pairing::PairingJoinV1::sign(
        &invitation,
        DeviceDescriptorV1::new(
            DeviceId::new(),
            "Android".into(),
            &joiner_key,
            a_endpoint.endpoint_id(),
            1,
        ),
        &joiner_key,
        42,
    )
    .unwrap();
    a.join_pairing_at(half.clone(), b_addr.clone());
    let (attempt_id, received) = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(PairingEvent::JoinRequested { attempt_id, join }) =
                b.take_pairing_events().into_iter().next()
            {
                break (attempt_id, join);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("pairing was held up by the flood");
    let prepared = received.complete(&invitation, &inviter_key).unwrap();
    b.complete_pairing(attempt_id, prepared.clone());
    let completed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(PairingEvent::Completed { prepared }) =
                a.take_pairing_events().into_iter().next()
            {
                break prepared;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the joiner did not complete pairing during the flood");
    assert_eq!(*completed, prepared);
    assert!(started.elapsed() < Duration::from_secs(10));

    // The strangers stayed inside the caps all along.
    assert!(b.collaborators.live() <= limits.incoming);
    a.clear();
    b.clear();
    for flood in floods {
        flood.abort();
    }
    for endpoint in endpoints {
        endpoint.close().await;
    }
}

/// F3: a newcomer finding the pool full evicts the oldest session the Store
/// has not admitted; sessions the Store admitted are never evicted, and when
/// every slot holds one the newcomer is refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_full_pool_evicts_the_oldest_unadmitted_session_and_never_an_admitted_one() {
    let limits = short_limits();
    let b = Node::start(limits).await;
    b.listen().await;
    let b_addr = node_addr(&b);

    // One endpoint holds at most its share.
    let one = stranger().await;
    let (first, _s1, _r1) = stranger_session(&one, b_addr.clone()).await;
    let mut oldest = CollaboratorSession::from_transport(b.ingress.next().await).unwrap();
    if let Ok(second) = one.connect(b_addr.clone(), COLLABORATOR_ALPN_V1).await {
        assert!(
            closed_within(&second, WAIT).await,
            "a second session from one endpoint must be refused"
        );
    }
    assert!(first.close_reason().is_none());

    // Fill the pool with distinct endpoints.
    let mut held = Vec::new();
    let mut sessions = Vec::new();
    for _ in 1..limits.incoming {
        let endpoint = stranger().await;
        let opened = stranger_session(&endpoint, b_addr.clone()).await;
        sessions.push(CollaboratorSession::from_transport(b.ingress.next().await).unwrap());
        held.push((endpoint, opened));
    }
    assert_eq!(b.runtime.collaborators.live(), limits.incoming);

    // A newcomer evicts the oldest unadmitted one: the first.
    let newcomer = stranger().await;
    let (newcomer_connection, _s, _r) = stranger_session(&newcomer, b_addr.clone()).await;
    assert!(
        closed_within(&first, WAIT).await,
        "the oldest was not evicted"
    );
    assert!(oldest.recv_frame().await.is_err());
    let newcomer_session = CollaboratorSession::from_transport(b.ingress.next().await).unwrap();
    assert!(!closed_within(&newcomer_connection, Duration::from_millis(300)).await);

    // Admit everything that is left; now nobody can be evicted.
    newcomer_session.admit().await.unwrap();
    for session in &sessions {
        session.admit().await.unwrap();
    }
    eventually(|| {
        b.runtime
            .collaborators
            .state()
            .live
            .values()
            .all(|entry| entry.admitted)
    })
    .await;
    let refused = stranger().await;
    if let Ok(connection) = refused.connect(b_addr.clone(), COLLABORATOR_ALPN_V1).await {
        assert!(
            closed_within(&connection, WAIT).await,
            "a full pool of admitted sessions must refuse a newcomer"
        );
    }
    assert!(!closed_within(&newcomer_connection, Duration::from_millis(300)).await);
    assert_eq!(b.runtime.collaborators.live(), limits.incoming);
    b.runtime.clear();
}

/// F3: an incoming session the Store does not admit is reset at the
/// admission deadline, even while the remote keeps it busy; an admitted one
/// lives past it.
#[tokio::test(flavor = "multi_thread")]
async fn an_unadmitted_session_is_reset_at_its_deadline_and_an_admitted_one_is_not() {
    let limits = Limits {
        admission: Duration::from_secs(2),
        idle: Duration::from_secs(10),
        ..short_limits()
    };
    let b = Node::start(limits).await;
    b.listen().await;
    let b_addr = node_addr(&b);

    let busy = stranger().await;
    let (busy_connection, mut busy_send, _r) = stranger_session(&busy, b_addr.clone()).await;
    let mut unadmitted = CollaboratorSession::from_transport(b.ingress.next().await).unwrap();
    let chatter = tokio::spawn(async move {
        // One-byte frames, well inside the idle deadline.
        let frame = encode_frame(&[1]).unwrap();
        while busy_send.write_all(&frame).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    });

    let kept = stranger().await;
    let (kept_connection, mut kept_send, _r2) = stranger_session(&kept, b_addr.clone()).await;
    let mut admitted = CollaboratorSession::from_transport(b.ingress.next().await).unwrap();
    admitted.admit().await.unwrap();

    let started = std::time::Instant::now();
    loop {
        match tokio::time::timeout(WAIT, unadmitted.recv_frame()).await {
            Ok(Ok(Some(_))) => continue,
            Ok(Err(_)) => break,
            other => panic!("the unadmitted session was not reset: {other:?}"),
        }
    }
    assert!(started.elapsed() >= limits.admission / 2);
    assert!(closed_within(&busy_connection, WAIT).await);

    tokio::time::sleep(limits.admission).await;
    assert!(
        kept_connection.close_reason().is_none(),
        "the admitted session was reset"
    );
    kept_send
        .write_all(&encode_frame(b"still here").unwrap())
        .await
        .unwrap();
    assert_eq!(
        admitted.recv_frame().await.unwrap(),
        Some(b"still here".to_vec())
    );
    chatter.abort();
    b.runtime.clear();
}

/// Decisive test 3, frames: an oversized frame, an empty frame, a frame that
/// stops halfway, a silent remote, and a second stream (during the
/// handshake and after) are each cut off, and the Store reads an error, never
/// a clean end.
#[tokio::test(flavor = "multi_thread")]
async fn oversized_empty_slow_silent_and_extra_stream_remotes_are_cut_off() {
    let limits = Limits {
        admission: Duration::from_secs(60),
        ..short_limits()
    };
    let b = Node::start(limits).await;
    b.listen().await;
    let b_addr = node_addr(&b);

    // Oversized: the header alone is enough to refuse it.
    let oversized = stranger().await;
    let (connection, mut send, _recv) = stranger_session(&oversized, b_addr.clone()).await;
    let mut session = CollaboratorSession::from_transport(b.ingress.next().await).unwrap();
    send.write_all(&((MAX_FRAME_BYTES + 1) as u32).to_be_bytes())
        .await
        .unwrap();
    assert!(session.recv_frame().await.is_err());
    assert!(closed_within(&connection, WAIT).await);

    // Empty: F10.
    let empty = stranger().await;
    let (connection, mut send, _recv) = stranger_session(&empty, b_addr.clone()).await;
    let mut session = CollaboratorSession::from_transport(b.ingress.next().await).unwrap();
    send.write_all(&0u32.to_be_bytes()).await.unwrap();
    assert!(session.recv_frame().await.is_err());
    assert!(closed_within(&connection, WAIT).await);

    // Slow: a header and half a body, then nothing.
    let slow = stranger().await;
    let (connection, mut send, _recv) = stranger_session(&slow, b_addr.clone()).await;
    let mut session = CollaboratorSession::from_transport(b.ingress.next().await).unwrap();
    let mut partial = encode_frame(&[1u8; 100]).unwrap();
    partial.truncate(50);
    send.write_all(&partial).await.unwrap();
    let started = std::time::Instant::now();
    assert!(session.recv_frame().await.is_err());
    assert!(started.elapsed() < limits.idle, "cut by the frame deadline");
    assert!(closed_within(&connection, WAIT).await);

    // Silent after the hello: the idle deadline.
    let silent = stranger().await;
    let (connection, _send, _recv) = stranger_session(&silent, b_addr.clone()).await;
    let mut session = CollaboratorSession::from_transport(b.ingress.next().await).unwrap();
    assert!(session.recv_frame().await.is_err());
    assert!(closed_within(&connection, WAIT).await);

    // A second stream on the connection is a protocol violation.
    let greedy = stranger().await;
    let (connection, _send, _recv) = stranger_session(&greedy, b_addr.clone()).await;
    let mut session = CollaboratorSession::from_transport(b.ingress.next().await).unwrap();
    let (mut extra, _) = connection.open_bi().await.unwrap();
    extra.write_all(b"more").await.unwrap();
    assert!(session.recv_frame().await.is_err());
    assert!(closed_within(&connection, WAIT).await);

    // So is a second stream before the hello: closed at once, not at the
    // handshake deadline.
    let early = stranger().await;
    let connection = early
        .connect(b_addr.clone(), COLLABORATOR_ALPN_V1)
        .await
        .unwrap();
    let (mut first, _) = connection.open_bi().await.unwrap();
    first.write_all(&HELLO[..2]).await.unwrap();
    let (mut second, _) = connection.open_bi().await.unwrap();
    second.write_all(b"more").await.unwrap();
    assert!(
        closed_within(&connection, limits.handshake / 2).await,
        "a second stream during the handshake waited for the deadline"
    );

    slots_back(&b.runtime, limits).await;
    assert_eq!(b.ingress.count(), 0);
    b.runtime.clear();
}

/// The local side's bytes are checked too: a malformed frame from the Store
/// side never reaches the remote, which sees the stream reset.
#[tokio::test(flavor = "multi_thread")]
async fn a_malformed_local_frame_never_reaches_the_remote() {
    let a = Node::start(Limits::default()).await;
    let b = Node::start(Limits::default()).await;
    a.listen().await;
    b.listen().await;
    let to_b = a.open(b.address()).await.unwrap();
    let mut b_side = CollaboratorSession::from_transport(b.ingress.next().await).unwrap();
    to_b.send
        .send(((MAX_FRAME_BYTES + 1) as u32).to_be_bytes().to_vec())
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(WAIT, b_side.recv_frame())
            .await
            .unwrap()
            .is_err()
    );
    drop(to_b);
    a.runtime.clear();
    b.runtime.clear();
}

/// Decisive test 6: dropping the Store-side handle resets the other side, in
/// both directions of dialing, and the pool gives the slots back.
#[tokio::test(flavor = "multi_thread")]
async fn dropping_a_store_handle_ends_the_remote_side() {
    let a = Node::start(Limits::default()).await;
    let b = Node::start(Limits::default()).await;
    a.listen().await;
    b.listen().await;

    let a_side = CollaboratorSession::from_transport(a.open(b.address()).await.unwrap()).unwrap();
    let mut b_side = CollaboratorSession::from_transport(b.ingress.next().await).unwrap();
    drop(a_side);
    assert!(
        tokio::time::timeout(WAIT, b_side.recv_frame())
            .await
            .unwrap()
            .is_err()
    );

    let mut a_side =
        CollaboratorSession::from_transport(a.open(b.address()).await.unwrap()).unwrap();
    let b_side = CollaboratorSession::from_transport(b.ingress.next().await).unwrap();
    drop(b_side);
    assert!(
        tokio::time::timeout(WAIT, a_side.recv_frame())
            .await
            .unwrap()
            .is_err()
    );
    drop(a_side);
    slots_back(&a.runtime, Limits::default()).await;
    slots_back(&b.runtime, Limits::default()).await;
    a.runtime.clear();
    b.runtime.clear();
}

/// F6: `cancel` on a held session resets the remote at once, in both
/// directions of dialing.
#[tokio::test(flavor = "multi_thread")]
async fn cancel_ends_a_held_session() {
    let a = Node::start(Limits::default()).await;
    let b = Node::start(Limits::default()).await;
    a.listen().await;
    b.listen().await;
    let a_side = CollaboratorSession::from_transport(a.open(b.address()).await.unwrap()).unwrap();
    let mut b_side = CollaboratorSession::from_transport(b.ingress.next().await).unwrap();
    a_side.cancel();
    let seen = tokio::time::timeout(Duration::from_secs(3), b_side.recv_frame()).await;
    assert!(
        matches!(seen, Ok(Err(_))),
        "the remote should see the cancelled session reset; it saw {seen:?} \
         (Err(Elapsed) = nothing happened)"
    );

    let mut a_side =
        CollaboratorSession::from_transport(a.open(b.address()).await.unwrap()).unwrap();
    let b_side = CollaboratorSession::from_transport(b.ingress.next().await).unwrap();
    b_side.cancel();
    let seen = tokio::time::timeout(Duration::from_secs(3), a_side.recv_frame()).await;
    assert!(matches!(seen, Ok(Err(_))), "{seen:?}");
    drop((a_side, b_side));
    a.runtime.clear();
    b.runtime.clear();
}

/// Decisive test 6: shutting the runtime down ends every collaborator
/// session and the registration with it, and nothing it started survives:
/// the pool is empty and every slot is back.
#[tokio::test(flavor = "multi_thread")]
async fn shutdown_ends_every_collaborator_session() {
    let a = Node::start(Limits::default()).await;
    let b = Node::start(Limits::default()).await;
    a.listen().await;
    b.listen().await;
    let mut outgoing = Vec::new();
    // B's halves stay held: dropping one would end its session early.
    let mut at_b = Vec::new();
    // As many as B takes from one endpoint.
    for _ in 0..Limits::default().per_endpoint {
        outgoing
            .push(CollaboratorSession::from_transport(a.open(b.address()).await.unwrap()).unwrap());
        at_b.push(b.ingress.next().await);
    }
    let mut incoming_at_a = Vec::new();
    let to_a = CollaboratorSession::from_transport(b.open(a.address()).await.unwrap()).unwrap();
    incoming_at_a.push(CollaboratorSession::from_transport(a.ingress.next().await).unwrap());
    assert_eq!(
        a.runtime.collaborators.live(),
        Limits::default().per_endpoint + 1
    );

    a.runtime.clear();
    for session in outgoing.iter_mut().chain(incoming_at_a.iter_mut()) {
        assert!(
            tokio::time::timeout(WAIT, session.recv_frame())
                .await
                .unwrap()
                .is_err()
        );
    }
    slots_back(&a.runtime, Limits::default()).await;
    assert!(!a.runtime.collaborators_listening());
    // B's side of the session A dialed ends as well.
    let mut to_a = to_a;
    assert!(
        tokio::time::timeout(WAIT, to_a.recv_frame())
            .await
            .unwrap()
            .is_err()
    );
    b.runtime.clear();
}

/// A collaborator target never carries a device protocol, and a device
/// target never carries the collaborator protocol.
#[tokio::test(flavor = "multi_thread")]
async fn protocols_and_targets_do_not_cross() {
    let a = Node::start(Limits::default()).await;
    let b = Node::start(Limits::default()).await;
    a.listen().await;
    b.listen().await;
    let wrong = a
        .runtime
        .open_product_session(
            koru_network_edge::NetworkTarget::Collaborator {
                address: b.address(),
            },
            replication_protocol(),
        )
        .await;
    assert_eq!(wrong.err(), Some(EdgeError::InvalidProtocol));
    let wrong = a
        .runtime
        .open_product_session(
            koru_network_edge::NetworkTarget::Device {
                device_id: DeviceId::new(),
            },
            collaborator_protocol(),
        )
        .await;
    assert_eq!(wrong.err(), Some(EdgeError::InvalidProtocol));
    let principal = NetworkPrincipal::Collaborator {
        collaborator: CollaboratorPrincipal {
            endpoint_id: a.endpoint,
        },
    };
    assert!(matches!(
        CollaboratorSession::from_transport(
            TransportSession::pair(principal.clone(), principal, replication_protocol(), 1).0
        ),
        Err(CollaboratorError::Unavailable)
    ));
    a.runtime.clear();
    b.runtime.clear();
}

/// A runtime without an opaque ingress (the in-process Store shape) has
/// nowhere to deliver a collaborator session and refuses to listen.
#[tokio::test(flavor = "multi_thread")]
async fn a_runtime_with_nowhere_to_deliver_refuses_to_listen() {
    let runtime = RuntimeHandle::spawn(IrohNetworkConfig::isolated());
    assert_eq!(
        runtime.listen_collaborators(1, true).await,
        Err(EdgeError::Closed)
    );
    assert!(!runtime.collaborators_listening());
    runtime.clear();
}

/// F2 (review attack, renamed): a stranger still in its handshake tries to
/// make the Agent buffer data on streams it never reads. Unidirectional
/// streams are refused by the transport limits (none are granted), so the
/// writes never start; the stranger stays in the pool, in its handshake, and
/// the Agent took almost nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_half_open_stranger_cannot_make_the_agent_buffer_megabytes() {
    let b = Node::start(Limits::default()).await;
    b.listen().await;
    let s = stranger().await;
    let connection = s
        .connect(node_addr(&b), COLLABORATOR_ALPN_V1)
        .await
        .unwrap();
    let mut writers = Vec::new();
    for _ in 0..64 {
        let connection = connection.clone();
        writers.push(tokio::spawn(async move {
            let mut send = connection.open_uni().await.ok()?;
            send.write_all(&vec![0u8; 1024 * 1024]).await.ok()
        }));
    }
    tokio::time::sleep(Duration::from_secs(7)).await;
    let (received, live) = {
        let state = b.runtime.collaborators.state();
        let received: u64 = state
            .live
            .values()
            .map(|entry| entry.connection.stats().udp_rx.bytes)
            .sum();
        (received, state.live.len())
    };
    let (_, pending_free, _) = b.runtime.collaborators.free_permits();
    eprintln!(
        "handshake buffering: live={live} pending_free={pending_free} udp_rx_bytes={received}"
    );
    assert_eq!(live, 1, "the stranger is still in the pool");
    assert_eq!(
        pending_free,
        Limits::default().pending - 1,
        "and still in its handshake"
    );
    assert!(
        received < 8 * 1024 * 1024,
        "one half-open stranger made the Agent accept {received} bytes of stream data it never \
         reads (the author's whole-channel budget is about 8 MiB)"
    );
    for writer in writers {
        writer.abort();
    }
    b.runtime.clear();
    s.close().await;
}

/// F2, bidirectional: the same stranger opening extra bidirectional streams
/// and writing a megabyte to each before its hello is closed at once, and
/// what it got the Agent to take is bounded by the connection window.
#[tokio::test(flavor = "multi_thread")]
async fn extra_bidi_streams_before_the_hello_close_the_stranger_at_once() {
    let b = Node::start(Limits::default()).await;
    b.listen().await;
    let s = stranger().await;
    let connection = s
        .connect(node_addr(&b), COLLABORATOR_ALPN_V1)
        .await
        .unwrap();
    for _ in 0..8 {
        let connection = connection.clone();
        tokio::spawn(async move {
            let (mut send, _recv) = connection.open_bi().await.ok()?;
            send.write_all(&vec![0u8; 1024 * 1024]).await.ok()
        });
    }
    assert!(closed_within(&connection, Duration::from_secs(5)).await);
    assert!(
        connection.stats().udp_tx.bytes < (CONNECTION_RECEIVE_WINDOW as u64) * 2,
        "the stranger got {} bytes out before it was closed",
        connection.stats().udp_tx.bytes
    );
    slots_back(&b.runtime, Limits::default()).await;
    b.runtime.clear();
    s.close().await;
}

/// F3 (review attack, renamed): throwaway endpoints trickling frames to keep
/// their sessions alive cannot hold the incoming slots. Empty frames are
/// refused outright; one-byte frames keep a session busy but not admitted,
/// so an honest newcomer evicts the oldest at once, and the rest are reset at
/// the admission deadline.
#[tokio::test(flavor = "multi_thread")]
async fn trickling_strangers_cannot_hold_the_incoming_slots() {
    let limits = Limits {
        admission: Duration::from_secs(6),
        idle: Duration::from_secs(2),
        ..short_limits()
    };
    let b = Node::start(limits).await;
    b.listen().await;
    let b_addr = node_addr(&b);

    // Empty frames: refused at once.
    let empty = stranger().await;
    let (connection, mut send, _recv) = stranger_session(&empty, b_addr.clone()).await;
    let _store_side = b.ingress.next().await;
    send.write_all(&0u32.to_be_bytes()).await.unwrap();
    assert!(closed_within(&connection, WAIT).await);
    slots_back(&b.runtime, limits).await;

    // One-byte frames from every slot.
    let mut holders = Vec::new();
    let mut readers = Vec::new();
    let mut endpoints = Vec::new();
    let mut first_connection = None;
    for _ in 0..limits.incoming {
        let endpoint = stranger().await;
        let (connection, mut send, recv) = stranger_session(&endpoint, b_addr.clone()).await;
        let mut store_side = CollaboratorSession::from_transport(b.ingress.next().await).unwrap();
        // The Store reads promptly, so nothing is ever back-pressured.
        readers.push(tokio::spawn(async move {
            while let Ok(Some(_)) = store_side.recv_frame().await {}
        }));
        first_connection.get_or_insert_with(|| connection.clone());
        holders.push(tokio::spawn(async move {
            loop {
                if send.write_all(&encode_frame(&[0]).unwrap()).await.is_err() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            drop((connection, recv));
        }));
        endpoints.push(endpoint);
    }
    // Several idle deadlines later the trickle kept them all alive...
    tokio::time::sleep(limits.idle * 2).await;
    assert_eq!(b.runtime.collaborators.live(), limits.incoming);

    // ...but an honest newcomer gets in at once, evicting the oldest.
    let honest = stranger().await;
    let connection = honest
        .connect(b_addr.clone(), COLLABORATOR_ALPN_V1)
        .await
        .unwrap();
    let (mut send, _recv) = connection.open_bi().await.unwrap();
    send.write_all(&HELLO).await.unwrap();
    // Honest, but not yet admitted: it talks within the idle rule too.
    let honest_talk = tokio::spawn(async move {
        let frame = encode_frame(&[1]).unwrap();
        while send.write_all(&frame).await.is_ok() {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });
    assert!(
        !closed_within(&connection, Duration::from_secs(3)).await,
        "trickling strangers still hold every incoming slot; an honest collaborator is refused"
    );
    assert!(closed_within(first_connection.as_ref().unwrap(), WAIT).await);

    // And the rest are reset at the admission deadline.
    tokio::time::sleep(limits.admission).await;
    for holder in &holders {
        assert!(
            holder.is_finished(),
            "a trickler outlived the admission deadline"
        );
    }
    for reader in readers {
        reader.abort();
    }
    honest_talk.abort();
    b.runtime.clear();
}

/// F5 (review attack, renamed): a Store-supplied address cannot point the
/// Agent at an arbitrary host. Credentials in the relay refuse the whole
/// address before anything is sent anywhere.
#[tokio::test(flavor = "multi_thread")]
async fn a_collaborator_address_cannot_reach_arbitrary_hosts() {
    let relay = koru_relay_test_support::TestRelayServer::start()
        .await
        .expect("in-memory relay starts");
    let node = Node::start_with(
        IrohNetworkConfig {
            relay_provider: RelayProviderConfig::CustomUrls(vec![relay.url().to_string()]),
            address_lookup: AddressLookupConfig::Disabled,
            direct_paths: DirectPathPolicy::Prefer,
        },
        Limits {
            dial: Duration::from_secs(6),
            ..Limits::default()
        },
    )
    .await;
    node.listen().await;
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tcp_port = tcp.local_addr().unwrap().port();
    let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let udp_addr = udp.local_addr().unwrap();
    let address = CollaboratorAddress {
        endpoint_id: ReplicationEndpointSecret::generate().endpoint_id(),
        relay_url: Some(format!("http://user:secret@127.0.0.1:{tcp_port}/")),
        direct_addresses: vec![udp_addr],
    };
    assert!(address.validate().is_err(), "credentials are refused");
    let runtime = node.runtime.clone();
    let dial = tokio::spawn(async move {
        runtime
            .open_product_session(
                koru_network_edge::NetworkTarget::Collaborator { address },
                collaborator_protocol(),
            )
            .await
    });
    let tcp_hit = tokio::time::timeout(Duration::from_secs(3), tcp.accept())
        .await
        .is_ok();
    let mut datagram = [0u8; 1500];
    let udp_hit = tokio::time::timeout(Duration::from_secs(2), udp.recv_from(&mut datagram))
        .await
        .is_ok();
    assert_eq!(dial.await.unwrap().err(), Some(EdgeError::Closed));
    assert!(
        !tcp_hit && !udp_hit,
        "the Agent connected where the address told it to: relay tcp={tcp_hit} udp={udp_hit}"
    );
    node.runtime.clear();
    relay.shutdown().await.expect("relay shuts down");
}

/// F5: a relay outside this runtime's configured relays is dropped from the
/// dial — never contacted — and the direct addresses are kept; with relays
/// off no relay is kept at all.
#[test]
fn a_relay_outside_the_configured_relays_is_dropped() {
    let configured: iroh::RelayUrl = "https://relay.configured.invalid/".parse().unwrap();
    let endpoint_id = ReplicationEndpointSecret::generate().endpoint_id();
    let direct: std::net::SocketAddr = "192.0.2.10:4433".parse().unwrap();
    let address = |relay: &str| CollaboratorAddress {
        endpoint_id,
        relay_url: Some(relay.to_owned()),
        direct_addresses: vec![direct],
    };
    let relays = vec![configured.clone()];

    let (_, kept) = dial_target(
        &address("https://relay.configured.invalid/"),
        Some(&relays),
        true,
    )
    .unwrap();
    assert_eq!(kept.relay_urls().collect::<Vec<_>>(), vec![&configured]);

    let (_, dropped) = dial_target(
        &address("https://relay.elsewhere.invalid/"),
        Some(&relays),
        true,
    )
    .unwrap();
    assert_eq!(dropped.relay_urls().count(), 0);
    assert_eq!(dropped.ip_addrs().collect::<Vec<_>>(), vec![&direct]);

    let (_, off) = dial_target(&address("https://relay.configured.invalid/"), None, true).unwrap();
    assert_eq!(off.relay_urls().count(), 0);

    let mut bad = address("https://relay.configured.invalid/");
    bad.direct_addresses = vec!["0.0.0.0:4433".parse().unwrap()];
    assert!(dial_target(&bad, Some(&relays), true).is_err());

    // Loopback only where the runtime allows it (the Agent allows it in
    // internal builds, for two roots on one machine).
    let mut local = address("https://relay.configured.invalid/");
    local.direct_addresses = vec!["127.0.0.1:4433".parse().unwrap()];
    assert!(dial_target(&local, Some(&relays), true).is_ok());
    assert_eq!(
        dial_target(&local, Some(&relays), false).err(),
        Some("loopback_refused")
    );
}

/// F5, through the runtime: with loopback switched off, a dial to a
/// loopback address is refused before a packet is sent.
#[tokio::test(flavor = "multi_thread")]
async fn a_runtime_without_loopback_refuses_a_loopback_address() {
    let a = Node::start(Limits::default()).await;
    let b = Node::start(Limits::default()).await;
    a.listen().await;
    b.listen().await;
    a.runtime.set_collaborator_loopback(false);
    let mut loopback = b.address();
    loopback
        .direct_addresses
        .retain(|direct| direct.ip().is_loopback());
    if loopback.direct_addresses.is_empty() {
        loopback.direct_addresses = vec![std::net::SocketAddr::from((
            [127, 0, 0, 1],
            b.address().direct_addresses[0].port(),
        ))];
    }
    assert_eq!(a.open(loopback).await.err(), Some(EdgeError::Closed));
    assert_eq!(b.ingress.count(), 0);
    a.runtime.set_collaborator_loopback(true);
    a.runtime.clear();
    b.runtime.clear();
}

/// A UDP socket that swallows everything: a dial to it neither connects nor
/// fails until a deadline does it.
async fn black_hole() -> (tokio::net::UdpSocket, CollaboratorAddress) {
    let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut address = CollaboratorAddress::new(ReplicationEndpointSecret::generate().endpoint_id());
    address.direct_addresses = vec![socket.local_addr().unwrap()];
    (socket, address)
}

/// F7: one deadline bounds the whole open, and it is shorter than the
/// Store's own wait, so the transport owner always answers first.
#[tokio::test(flavor = "multi_thread")]
async fn the_open_deadline_bounds_the_whole_open() {
    assert!(
        Limits::default().open < koru_network_edge::collaborator::OPEN_TIMEOUT,
        "the owner must answer before the Store stops waiting"
    );
    assert!(Limits::default().dial * 2 + Limits::default().handshake / 2 <= Limits::default().open);
    let limits = Limits {
        dial: Duration::from_secs(20),
        open: Duration::from_secs(2),
        ..short_limits()
    };
    let a = Node::start(limits).await;
    a.listen().await;
    let (_hole, address) = black_hole().await;
    let started = std::time::Instant::now();
    assert_eq!(a.open(address).await.err(), Some(EdgeError::Closed));
    assert!(started.elapsed() < limits.open * 3);
    slots_back(&a.runtime, limits).await;
    a.runtime.clear();
}

/// F7: an open nobody waits for any more stops dialing and gives its slot
/// back, long before its own deadline.
#[tokio::test(flavor = "multi_thread")]
async fn an_abandoned_open_stops_dialing() {
    let limits = Limits {
        dial: Duration::from_secs(30),
        open: Duration::from_secs(30),
        ..short_limits()
    };
    let a = Node::start(limits).await;
    a.listen().await;
    let (_hole, address) = black_hole().await;
    let open = a.runtime.open_product_session(
        koru_network_edge::NetworkTarget::Collaborator { address },
        collaborator_protocol(),
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(300), open)
            .await
            .is_err()
    );
    let started = std::time::Instant::now();
    slots_back(&a.runtime, limits).await;
    assert!(started.elapsed() < Duration::from_secs(5));
    a.runtime.clear();
}
