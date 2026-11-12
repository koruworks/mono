// SPDX-License-Identifier: MPL-2.0

//! Two in-process endpoints, isolated (no address lookup, no relay unless the
//! test starts its own), exchanging collaborator sessions.

use super::*;
use koru_device::{DeviceId, RelationshipId, ReplicationEndpointSecret};
use koru_network_edge::collaborator::{
    CollaboratorError, CollaboratorSession, MAX_FRAME_BYTES, encode_frame,
};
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

    async fn listen(&self) {
        self.runtime.listen_collaborators(1, true).await.unwrap();
    }

    async fn open(&self, to: CollaboratorAddress) -> Result<TransportSession, EdgeError> {
        tokio::time::timeout(
            WAIT,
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
        handshake: Duration::from_millis(400),
        frame: Duration::from_millis(400),
        idle: Duration::from_millis(800),
        write: Duration::from_secs(2),
        dial: Duration::from_secs(5),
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
    let peer = Endpoint::builder(presets::Minimal)
        .secret_key(peer_secret)
        .relay_mode(iroh::RelayMode::Custom(iroh::RelayMap::from(
            relay_url.clone(),
        )))
        .clear_ip_transports()
        .alpns(vec![COLLABORATOR_ALPN_V1.to_vec()])
        .bind()
        .await
        .expect("relay-only peer binds");
    peer.online().await;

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
    let accept_peer = peer.clone();
    let echo = tokio::spawn(async move {
        let connection = accept_peer.accept().await?.await.ok()?;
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
    });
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

/// Decisive test 3: a flood of half-open handshakes from strangers stays
/// inside the caps, does not hold up own-device replication or enrollment on
/// the same endpoint, and is released on deadline.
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
    let started = std::time::Instant::now();
    let replication = tokio::time::timeout(
        Duration::from_secs(3),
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
    assert!(started.elapsed() < Duration::from_secs(3));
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

/// Decisive test 3, the other caps: one endpoint holds at most its share, and
/// the total of live incoming sessions is capped.
#[tokio::test(flavor = "multi_thread")]
async fn per_endpoint_and_total_caps_hold() {
    let limits = Limits {
        handshake: Duration::from_secs(5),
        idle: Duration::from_secs(30),
        ..short_limits()
    };
    let b = Node::start(limits).await;
    b.listen().await;
    let b_addr = node_addr(&b);

    let one = stranger().await;
    let (first, _s1, _r1) = stranger_session(&one, b_addr.clone()).await;
    let _first_session = b.ingress.next().await;
    // The same endpoint again: over its share, closed at once.
    let second = one.connect(b_addr.clone(), COLLABORATOR_ALPN_V1).await;
    if let Ok(second) = second {
        tokio::time::timeout(WAIT, second.closed())
            .await
            .expect("a second session from one endpoint must be refused");
    }
    assert!(first.close_reason().is_none());

    // Fill the total with distinct endpoints, then one more is refused.
    let mut others = Vec::new();
    let mut sessions = Vec::new();
    for _ in 1..limits.incoming {
        let endpoint = stranger().await;
        let opened = stranger_session(&endpoint, b_addr.clone()).await;
        sessions.push(b.ingress.next().await);
        others.push((endpoint, opened));
    }
    assert_eq!(b.runtime.collaborators.live(), limits.incoming);
    let extra = stranger().await;
    if let Ok(connection) = extra.connect(b_addr.clone(), COLLABORATOR_ALPN_V1).await {
        tokio::time::timeout(WAIT, connection.closed())
            .await
            .expect("a session over the total cap must be refused");
    }
    assert_eq!(b.runtime.collaborators.live(), limits.incoming);
    b.runtime.clear();
}

/// Decisive test 3, frames: an oversized frame, a frame that stops halfway
/// and a silent remote are each cut off, and the Store reads an error, never
/// a clean end.
#[tokio::test(flavor = "multi_thread")]
async fn oversized_slow_and_silent_remotes_are_cut_off() {
    let limits = short_limits();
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
    tokio::time::timeout(WAIT, connection.closed())
        .await
        .unwrap();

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
    tokio::time::timeout(WAIT, connection.closed())
        .await
        .unwrap();

    // Silent after the hello: the idle deadline.
    let silent = stranger().await;
    let (connection, _send, _recv) = stranger_session(&silent, b_addr.clone()).await;
    let mut session = CollaboratorSession::from_transport(b.ingress.next().await).unwrap();
    assert!(session.recv_frame().await.is_err());
    tokio::time::timeout(WAIT, connection.closed())
        .await
        .unwrap();

    // A second stream on the connection is a protocol violation.
    let greedy = stranger().await;
    let (connection, _send, _recv) = stranger_session(&greedy, b_addr.clone()).await;
    let mut session = CollaboratorSession::from_transport(b.ingress.next().await).unwrap();
    let (mut extra, _) = connection.open_bi().await.unwrap();
    extra.write_all(b"more").await.unwrap();
    assert!(session.recv_frame().await.is_err());
    tokio::time::timeout(WAIT, connection.closed())
        .await
        .unwrap();

    slots_back(&b.runtime, limits).await;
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
    assert!(matches!(
        CollaboratorSession::from_transport(
            TransportSession::pair(
                NetworkPrincipal::Collaborator {
                    collaborator: CollaboratorPrincipal {
                        endpoint_id: a.endpoint
                    }
                },
                NetworkPrincipal::Collaborator {
                    collaborator: CollaboratorPrincipal {
                        endpoint_id: a.endpoint
                    }
                },
                replication_protocol(),
                1
            )
            .0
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
