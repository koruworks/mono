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
        known: 2,
        per_endpoint: 1,
        admitted_per_endpoint: 2,
        fallback_admitted: 2,
        outgoing: 4,
        closing: 4,
        eviction_waiters: 2,
        handshake: Duration::from_millis(1500),
        queue: Duration::from_secs(30),
        admission: Duration::from_secs(30),
        eviction_age: Duration::from_millis(1500),
        backoff: Duration::from_secs(30),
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
        endpoint_alpns(crate::default_alpns(), false),
        vec![
            b"koru/replication/1".to_vec(),
            b"koru/pairing/1".to_vec(),
            b"koru/enrollment/1".to_vec(),
        ]
    );
    assert!(endpoint_alpns(crate::default_alpns(), true).contains(&COLLABORATOR_ALPN_V1.to_vec()));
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

/// Smoke run 3: after about four minutes of Work offline the two copies
/// never reconnected. The Store names a member by endpoint id alone; with
/// no Internet there is no lookup and no relay, and iroh forgets a remote a
/// minute after its last connection closes. Both sides of a session that got
/// through its handshake now remember where the other was, and an id-only
/// address is dialed on those addresses, so B reaches A by A's id alone with
/// lookup off. An address that brings its own direct addresses is dialed as
/// given, and where loopback is refused a remembered loopback address is
/// left out rather than turning the dial into a refusal.
#[tokio::test(flavor = "multi_thread")]
async fn an_id_only_dial_uses_the_addresses_a_session_last_reached() {
    let a = Node::start(Limits::default()).await;
    let b = Node::start(Limits::default()).await;
    a.listen().await;
    b.listen().await;
    // B's Store names A as a member's endpoint: an incoming session is
    // remembered only for one of those.
    b.runtime.collaborators.set_known(1, 1, &[a.endpoint]);

    let to_b = a
        .open(b.address())
        .await
        .expect("A dials B by full address");
    let at_b = b.ingress.next().await;
    let a_direct = a.address().direct_addresses;
    eventually(|| !b.runtime.collaborators.remembered(&a.endpoint).is_empty()).await;
    let remembered = b.runtime.collaborators.remembered(&a.endpoint);
    assert!(
        remembered
            .iter()
            .any(|seen| a_direct.iter().any(|own| own.port() == seen.port())),
        "B remembers the address A reached it from: {remembered:?} of {a_direct:?}"
    );
    assert!(!a.runtime.collaborators.remembered(&b.endpoint).is_empty());
    drop(to_b);
    drop(at_b);

    // What the Store hands the dialer: the id and nothing else.
    let id_only = CollaboratorAddress::new(a.endpoint);
    let routed = b.runtime.collaborators.route(&id_only, &[]);
    assert_eq!(routed.direct_addresses, remembered);
    let (_, exact) = dial_target(&routed, None, true).expect("dialable");
    assert!(!exact.addrs.is_empty(), "routed without lookup");
    let to_a = b
        .open(id_only)
        .await
        .expect("B dials A by id alone, no lookup");
    assert_eq!(remote_of(&to_a), a.endpoint);
    drop(to_a);

    // A stranger's incoming session leaves nothing behind.
    let c = Node::start(Limits::default()).await;
    c.listen().await;
    let _ = c.open(b.address()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(b.runtime.collaborators.remembered(&c.endpoint).is_empty());
    c.runtime.clear();

    // An address with its own routes is left as it is.
    let given = a.address();
    assert_eq!(b.runtime.collaborators.route(&given, &[]), given);
    // A remote nobody was in a session with stays id-only.
    let stranger_id = ReplicationEndpointSecret::generate().endpoint_id();
    let unknown = CollaboratorAddress::new(stranger_id);
    assert!(
        b.runtime
            .collaborators
            .route(&unknown, &[])
            .direct_addresses
            .is_empty()
    );
    // Where loopback is refused, a remembered loopback address is dropped.
    b.runtime.collaborators.set_allow_loopback(false);
    let loopback_only = b
        .runtime
        .collaborators
        .route(&CollaboratorAddress::new(a.endpoint), &[])
        .direct_addresses;
    assert!(
        loopback_only
            .iter()
            .all(|direct| !koru_network_edge::collaborator::is_loopback(direct)),
        "{loopback_only:?}"
    );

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
            alpns: crate::default_alpns(),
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
            alpns: crate::default_alpns(),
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
            own_device: true,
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
    // An eviction age well above the time it takes to fill the pool on a
    // loaded machine, so "younger than it" is true when it is checked.
    let limits = Limits {
        eviction_age: Duration::from_secs(4),
        idle: Duration::from_secs(30),
        ..short_limits()
    };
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

    // A pool of sessions younger than the eviction age refuses a newcomer:
    // each of them still has its window for the Store to admit it.
    let early = stranger().await;
    if let Ok(connection) = early.connect(b_addr.clone(), COLLABORATOR_ALPN_V1).await {
        assert!(
            closed_within(&connection, WAIT).await,
            "a newcomer evicted a session younger than the eviction age"
        );
    }
    assert!(first.close_reason().is_none());
    tokio::time::sleep(limits.eviction_age).await;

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
    // The Store takes it: the admission clock starts here.
    unadmitted.mark_taken().await.unwrap();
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
    for (index, session) in outgoing
        .iter_mut()
        .chain(incoming_at_a.iter_mut())
        .enumerate()
    {
        let seen = tokio::time::timeout(WAIT, session.recv_frame()).await;
        assert!(
            matches!(seen, Ok(Err(_))),
            "session {index} did not end with an error: {seen:?}"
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
        // The Store takes it and reads promptly, so nothing is ever
        // back-pressured and the admission clock runs.
        store_side.mark_taken().await.unwrap();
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
            alpns: crate::default_alpns(),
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

/// G1 (review attack, renamed): the IPv4-mapped spelling of 127.0.0.1 is
/// loopback too, so a runtime that refuses loopback refuses it before a
/// packet is sent.
#[tokio::test(flavor = "multi_thread")]
async fn a_mapped_loopback_address_is_refused_where_loopback_is_refused() {
    let a = Node::start(Limits {
        dial: Duration::from_secs(3),
        open: Duration::from_secs(5),
        ..Limits::default()
    })
    .await;
    a.listen().await;
    a.runtime.set_collaborator_loopback(false);
    let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let port = udp.local_addr().unwrap().port();
    let mapped: std::net::SocketAddr = format!("[::ffff:127.0.0.1]:{port}").parse().unwrap();
    let mut address = CollaboratorAddress::new(ReplicationEndpointSecret::generate().endpoint_id());
    address.direct_addresses = vec![mapped];
    let accepted_by_gate = dial_target(&address, None, false).is_ok();
    let runtime = a.runtime.clone();
    let dial = tokio::spawn(async move {
        runtime
            .open_product_session(
                koru_network_edge::NetworkTarget::Collaborator { address },
                collaborator_protocol(),
            )
            .await
    });
    let mut datagram = [0u8; 1500];
    let hit = tokio::time::timeout(Duration::from_secs(3), udp.recv_from(&mut datagram))
        .await
        .ok()
        .and_then(Result::ok)
        .map(|(len, from)| (len, from));
    let _ = dial.await;
    assert!(
        !accepted_by_gate && hit.is_none(),
        "a published build dialed ::ffff:127.0.0.1 (gate accepted={accepted_by_gate}, \
         datagram={hit:?})"
    );
    a.runtime.clear();
}

/// G1 (review attack, renamed): the IPv4-mapped spellings of unspecified,
/// multicast, broadcast and loopback addresses are refused at the Agent.
#[test]
fn mapped_special_addresses_are_refused_at_the_agent() {
    let mut passed = Vec::new();
    for spelled in [
        "[::ffff:0.0.0.0]:4433",
        "[::ffff:224.0.0.1]:4433",
        "[::ffff:255.255.255.255]:4433",
        "[::ffff:127.0.0.1]:4433",
        "[::127.0.0.1]:4433",
    ] {
        let mut address =
            CollaboratorAddress::new(ReplicationEndpointSecret::generate().endpoint_id());
        address.direct_addresses = vec![spelled.parse().unwrap()];
        if dial_target(&address, None, false).is_ok() {
            passed.push(spelled);
        }
    }
    assert!(
        passed.is_empty(),
        "published-build rules let these through: {passed:?}"
    );
}

/// G1 (review test, renamed): a relay outside the configured relays, without
/// credentials, is never contacted through the runtime.
#[tokio::test(flavor = "multi_thread")]
async fn an_unconfigured_relay_is_never_contacted() {
    let relay = koru_relay_test_support::TestRelayServer::start()
        .await
        .expect("in-memory relay starts");
    let node = Node::start_with(
        IrohNetworkConfig {
            relay_provider: RelayProviderConfig::CustomUrls(vec![relay.url().to_string()]),
            address_lookup: AddressLookupConfig::Disabled,
            direct_paths: DirectPathPolicy::Prefer,
            alpns: crate::default_alpns(),
        },
        Limits {
            dial: Duration::from_secs(3),
            open: Duration::from_secs(5),
            ..Limits::default()
        },
    )
    .await;
    node.listen().await;
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tcp_port = tcp.local_addr().unwrap().port();
    let udp = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut address = CollaboratorAddress::new(ReplicationEndpointSecret::generate().endpoint_id());
    address.relay_url = Some(format!("http://127.0.0.1:{tcp_port}/"));
    address.direct_addresses = vec![udp.local_addr().unwrap()];
    assert!(address.validate().is_ok());
    let runtime = node.runtime.clone();
    let dial = tokio::spawn(async move {
        runtime
            .open_product_session(
                koru_network_edge::NetworkTarget::Collaborator { address },
                collaborator_protocol(),
            )
            .await
    });
    let tcp_hit = tokio::time::timeout(Duration::from_secs(4), tcp.accept())
        .await
        .is_ok();
    let _ = dial.await;
    assert!(!tcp_hit, "the unconfigured relay was contacted");
    node.runtime.clear();
    relay.shutdown().await.expect("relay shuts down");
}

/// G1: under the default relay provider, the relays that count as configured
/// are iroh's default map — the ones the runtime itself would use.
#[test]
fn the_default_provider_counts_its_own_relays_as_configured() {
    let defaults: Vec<iroh::RelayUrl> = iroh::RelayMode::Default.relay_map().urls();
    let first = defaults.first().expect("iroh has default relays").clone();
    let mut address = CollaboratorAddress::new(ReplicationEndpointSecret::generate().endpoint_id());
    address.relay_url = Some(first.to_string());
    let (_, target) = dial_target(&address, Some(&defaults), true).unwrap();
    assert_eq!(target.relay_urls().collect::<Vec<_>>(), vec![&first]);
}

/// Never resolves; the surrounding timeout decides.
async fn futures_never<T>() -> T {
    std::future::pending().await
}

/// G3 (review attack, renamed): newcomers waiting for an evicted slot are
/// counted. With one evictable session and many newcomers at once, at most
/// the waiter cap waits; the rest are refused at once, and what the open
/// connections hold stays within the pool's budget.
#[tokio::test(flavor = "multi_thread")]
async fn newcomers_waiting_for_an_evicted_slot_stay_within_the_caps() {
    let limits = Limits {
        incoming: 4,
        pending: 2,
        per_endpoint: 1,
        handshake: Duration::from_secs(5),
        admission: Duration::from_secs(30),
        ..short_limits()
    };
    let b = Node::start(limits).await;
    b.listen().await;
    let b_addr = node_addr(&b);
    // Three admitted members and one unadmitted session past the eviction
    // age: every newcomer would evict that same one.
    let mut fillers = Vec::new();
    let mut members = Vec::new();
    for index in 0..limits.incoming {
        let endpoint = stranger().await;
        let opened = stranger_session(&endpoint, b_addr.clone()).await;
        let session = CollaboratorSession::from_transport(b.ingress.next().await).unwrap();
        if index > 0 {
            session.admit().await.unwrap();
        }
        members.push(session);
        fillers.push((endpoint, opened));
    }
    eventually(|| {
        b.runtime
            .collaborators
            .state()
            .live
            .values()
            .filter(|entry| entry.admitted)
            .count()
            == limits.incoming - 1
    })
    .await;
    tokio::time::sleep(limits.eviction_age).await;
    const WAITERS: usize = 40;
    let mut endpoints = Vec::new();
    for _ in 0..WAITERS {
        endpoints.push(stranger().await);
    }
    let mut connections = Vec::new();
    let mut tasks = Vec::new();
    let connecting: Vec<_> = endpoints
        .iter()
        .map(|endpoint| {
            let endpoint = endpoint.clone();
            let to = b_addr.clone();
            async move { endpoint.connect(to, COLLABORATOR_ALPN_V1).await }
        })
        .collect();
    for connected in join_all(connecting).await {
        let Ok(connection) = connected else { continue };
        // One stream: a valid hello and 1 MiB of valid frames, so the one
        // that wins a slot holds it (the Store does not read).
        let connection_for_task = connection.clone();
        tasks.push(tokio::spawn(async move {
            let (mut send, recv) = connection_for_task.open_bi().await.ok()?;
            send.write_all(&HELLO).await.ok()?;
            let frame = encode_frame(&vec![7u8; 64 * 1024 - 8]).unwrap();
            for _ in 0..16 {
                send.write_all(&frame).await.ok()?;
            }
            Some((send, recv))
        }));
        connections.push(connection);
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let open: Vec<_> = connections
        .iter()
        .filter(|connection| connection.close_reason().is_none())
        .collect();
    let in_pool = b.runtime.collaborators.live();
    let sent: u64 = open
        .iter()
        .map(|connection| connection.stats().udp_tx.bytes)
        .sum();
    eprintln!(
        "eviction waiters: connected={} still_open={} in_pool={in_pool} bytes_sent_by_open={sent}",
        connections.len(),
        open.len()
    );
    assert!(
        open.len() <= limits.eviction_waiters + 1,
        "{} newcomers were left open against one evictable slot",
        open.len()
    );
    // The per-stranger worst case is about 2.7 MiB; the pool is 4.
    let budget = (limits.incoming as u64) * 2_831_155;
    assert!(
        sent < budget,
        "{} connections outside the pool's count held {sent} bytes (> {budget})",
        open.len().saturating_sub(in_pool)
    );
    for task in tasks {
        task.abort();
    }
    b.runtime.clear();
}

/// Join without an extra dependency.
async fn join_all<F: Future + Send + 'static>(futures: Vec<F>) -> Vec<F::Output>
where
    F::Output: Send + 'static,
{
    let handles: Vec<_> = futures.into_iter().map(tokio::spawn).collect();
    let mut out = Vec::new();
    for handle in handles {
        out.push(handle.await.unwrap());
    }
    out
}

/// G2: an endpoint the Store named as known takes the known pool. Strangers
/// filling the stranger pool cannot keep it out, cannot evict it, and its
/// slots come back; the set is applied only from the registration's owner,
/// only when newer, and is cleared with the registration.
#[tokio::test(flavor = "multi_thread")]
async fn known_members_have_a_pool_strangers_cannot_fill_or_evict_from() {
    let limits = Limits {
        eviction_age: Duration::from_millis(200),
        ..short_limits()
    };
    let b = Node::start(limits).await;
    b.listen().await;
    let b_addr = node_addr(&b);

    let member = stranger().await;
    let member_id = ReplicationEndpointId::from_bytes(*member.id().as_bytes());
    // A stale set and another owner's set are both ignored.
    b.runtime.set_known_collaborators(1, 5, vec![member_id]);
    b.runtime.set_known_collaborators(1, 4, Vec::new());
    b.runtime.set_known_collaborators(9, 6, Vec::new());
    eventually(|| b.runtime.collaborators.state().known.len() == 1).await;

    // Strangers fill every stranger slot (the Store holds their sessions).
    let mut strangers = Vec::new();
    let mut held = Vec::new();
    for _ in 0..limits.incoming {
        let endpoint = stranger().await;
        let opened = stranger_session(&endpoint, b_addr.clone()).await;
        held.push(b.ingress.next().await);
        strangers.push((endpoint, opened));
    }
    tokio::time::sleep(limits.eviction_age * 2).await;

    // The member still gets in, without evicting anyone.
    let (member_connection, _s, _r) = stranger_session(&member, b_addr.clone()).await;
    let at_b = b.ingress.next().await;
    assert_eq!(remote_of(&at_b), member_id);
    assert_eq!(b.runtime.collaborators.free_known(), limits.known - 1);
    assert!(
        strangers
            .iter()
            .all(|(_, (c, _, _))| c.close_reason().is_none())
    );

    // Strangers keep arriving and evicting each other; none of them can
    // touch the member, whose pool they cannot reach.
    let mut later = Vec::new();
    for _ in 0..3 {
        let endpoint = stranger().await;
        if let Ok(connection) = endpoint.connect(b_addr.clone(), COLLABORATOR_ALPN_V1).await
            && let Ok((mut send, _recv)) = connection.open_bi().await
        {
            let _ = send.write_all(&HELLO).await;
            tokio::time::sleep(Duration::from_millis(300)).await;
            later.push((connection, send));
        }
    }
    assert!(
        member_connection.close_reason().is_none(),
        "a stranger evicted a member"
    );

    // The registration ends: the set goes with it.
    b.runtime.listen_collaborators(1, false).await.unwrap();
    assert!(b.runtime.collaborators.state().known.is_empty());
    drop(at_b);
    eventually(|| b.runtime.collaborators.free_known() == limits.known).await;
    b.runtime.clear();
}

/// G4: a connection authenticated as an own device (replication) or reached
/// by the Agent's own Cloud dial is raised to the window it had before the
/// stranger bound — the raise reaches the remote as a MAX_DATA frame — and a
/// stranger's collaborator connection is not.
#[tokio::test(flavor = "multi_thread")]
async fn authenticated_connections_get_the_raised_window_and_strangers_do_not() {
    let b = Node::start(Limits::default()).await;
    b.listen().await;
    let b_addr = node_addr(&b);

    // An own device of B's, on replication.
    let own_secret = iroh::SecretKey::generate();
    let own_id = ReplicationEndpointId::from_bytes(*own_secret.public().as_bytes());
    let own = Endpoint::builder(presets::Minimal)
        .secret_key(own_secret)
        .relay_mode(iroh::RelayMode::Disabled)
        .bind()
        .await
        .unwrap();
    b.runtime.replace_authorization(AuthorizationSnapshot {
        evidence_fingerprint: [0; 32],
        session_id: ControlSessionId::new(),
        sequence: 1,
        local_device: DeviceId::new(),
        peers: vec![AuthorizedPeer {
            relationship_id: RelationshipId::new(),
            device_id: DeviceId::new(),
            endpoint_id: own_id,
            all_data: true,
            authorized_profiles: Vec::new(),
            workspaces: vec![WorkspaceId::new()],
            via: None,
            display_name: None,
            build: None,
            own_device: true,
        }],
        local_build: None,
    });
    let replication = own
        .connect(b_addr.clone(), REPLICATION_ALPN_V1)
        .await
        .unwrap();
    eventually(|| replication.stats().frame_rx.max_data >= 1).await;

    // The Agent's own Cloud dial.
    let worker_secret = iroh::SecretKey::generate();
    let worker_id = ReplicationEndpointId::from_bytes(*worker_secret.public().as_bytes());
    let worker = Endpoint::builder(presets::Minimal)
        .secret_key(worker_secret)
        .relay_mode(iroh::RelayMode::Disabled)
        .alpns(vec![koru_replication::cloud::CLOUD_ALPN_V1.to_vec()])
        .bind()
        .await
        .unwrap();
    let accepting = worker.clone();
    let accepted = tokio::spawn(async move { accepting.accept().await?.await.ok() });
    let route = CloudRoute {
        endpoint_id: worker_id,
        direct_addresses: worker.addr().ip_addrs().copied().collect(),
        relay_url: None,
    };
    let _cloud = b.runtime.connect_cloud(route).await.unwrap();
    let at_worker = tokio::time::timeout(WAIT, accepted)
        .await
        .unwrap()
        .unwrap()
        .expect("the worker accepted the dial");
    eventually(|| at_worker.stats().frame_rx.max_data >= 1).await;

    // A stranger on the collaborator channel: no raise.
    let s = stranger().await;
    let (strange, _send, _recv) = stranger_session(&s, b_addr.clone()).await;
    let _ = b.ingress.next().await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        strange.stats().frame_rx.max_data,
        0,
        "a stranger's connection window was raised"
    );
    b.runtime.clear();
    own.close().await;
    worker.close().await;
    s.close().await;
}

/// The reason the other side gave when it closed `connection`, once closed.
fn close_reason(connection: &iroh::endpoint::Connection) -> Option<Vec<u8>> {
    match connection.close_reason() {
        Some(iroh::endpoint::ConnectionError::ApplicationClosed(close)) => {
            Some(close.reason.to_vec())
        }
        _ => None,
    }
}

/// Connect and say hello; the connection, whether or not it is kept.
async fn try_session(endpoint: &Endpoint, to: EndpointAddr) -> Option<iroh::endpoint::Connection> {
    let connection = endpoint.connect(to, COLLABORATOR_ALPN_V1).await.ok()?;
    if let Ok((mut send, recv)) = connection.open_bi().await {
        let _ = send.write_all(&HELLO).await;
        // Keep the stream alive with the connection.
        std::mem::forget((send, recv));
    }
    Some(connection)
}

/// H1 (review attack, renamed): an endpoint evicted because the Store had not
/// admitted it yet is not backed off. Its immediate retry is refused only for
/// capacity — the newcomer that took its slot is still inside its own
/// eviction age — and once that passes it gets back in.
#[tokio::test(flavor = "multi_thread")]
async fn an_evicted_endpoint_is_not_backed_off() {
    let limits = Limits {
        incoming: 1,
        pending: 1,
        per_endpoint: 2,
        backoff: Duration::from_secs(60),
        ..short_limits()
    };
    let b = Node::start(limits).await;
    b.listen().await;
    let b_addr = node_addr(&b);
    let honest = stranger().await;
    let honest_id = ReplicationEndpointId::from_bytes(*honest.id().as_bytes());
    let (first, _s, _r) = stranger_session(&honest, b_addr.clone()).await;
    let _store_side = b.ingress.next().await; // the Store is slow: not taken
    tokio::time::sleep(limits.eviction_age + Duration::from_millis(300)).await;

    let newcomer = stranger().await;
    let (_n, _ns, _nr) = stranger_session(&newcomer, b_addr.clone()).await;
    let _newcomer_side = b.ingress.next().await;
    assert!(
        closed_within(&first, WAIT).await,
        "the honest session was not evicted"
    );
    assert_eq!(
        close_reason(&first).as_deref(),
        Some(b"collaborator session evicted".as_slice())
    );

    // At once: refused for capacity, never for back-off.
    if let Some(retry) = try_session(&honest, b_addr.clone()).await {
        assert!(closed_within(&retry, WAIT).await);
        assert_ne!(
            close_reason(&retry).as_deref(),
            Some(b"collaborator endpoint backing off".as_slice()),
            "being evicted backed the endpoint off"
        );
    }
    // Once the newcomer is past its eviction age, the honest one gets back in.
    tokio::time::sleep(limits.eviction_age + Duration::from_millis(300)).await;
    let again = try_session(&honest, b_addr.clone()).await.unwrap();
    let delivered = b.ingress.next().await;
    assert_eq!(remote_of(&delivered), honest_id);
    assert!(again.close_reason().is_none());
    b.runtime.clear();
}

/// H1: a protocol violation — here a second stream — backs the endpoint off:
/// its retry is refused for the back-off.
#[tokio::test(flavor = "multi_thread")]
async fn a_protocol_violation_backs_the_endpoint_off() {
    let b = Node::start(short_limits()).await;
    b.listen().await;
    let b_addr = node_addr(&b);
    let rude = stranger().await;
    let (connection, _send, _recv) = stranger_session(&rude, b_addr.clone()).await;
    let _store_side = b.ingress.next().await;
    let (mut extra, _) = connection.open_bi().await.unwrap();
    extra.write_all(b"more").await.unwrap();
    assert!(closed_within(&connection, WAIT).await);
    let retry = try_session(&rude, b_addr.clone()).await.unwrap();
    assert!(closed_within(&retry, WAIT).await);
    assert_eq!(
        close_reason(&retry).as_deref(),
        Some(b"collaborator endpoint backing off".as_slice())
    );

    // A broken hello counts as well.
    let garbled = stranger().await;
    let connection = garbled
        .connect(b_addr.clone(), COLLABORATOR_ALPN_V1)
        .await
        .unwrap();
    let (mut send, _recv) = connection.open_bi().await.unwrap();
    send.write_all(b"NOPE").await.unwrap();
    assert!(closed_within(&connection, WAIT).await);
    let retry = try_session(&garbled, b_addr.clone()).await.unwrap();
    assert!(closed_within(&retry, WAIT).await);
    assert_eq!(
        close_reason(&retry).as_deref(),
        Some(b"collaborator endpoint backing off".as_slice())
    );
    b.runtime.clear();
}

/// H1: a session the Store never takes is reset at the queue bound, without
/// holding it against the remote, which may come straight back.
#[tokio::test(flavor = "multi_thread")]
async fn an_untaken_session_is_reset_at_the_queue_bound_without_back_off() {
    let limits = Limits {
        queue: Duration::from_secs(1),
        ..short_limits()
    };
    let b = Node::start(limits).await;
    b.listen().await;
    let b_addr = node_addr(&b);
    let waiting = stranger().await;
    let waiting_id = ReplicationEndpointId::from_bytes(*waiting.id().as_bytes());
    let (connection, _send, _recv) = stranger_session(&waiting, b_addr.clone()).await;
    let _untaken = b.ingress.next().await;
    assert!(closed_within(&connection, WAIT).await);
    assert_eq!(
        close_reason(&connection).as_deref(),
        Some(b"collaborator session not taken".as_slice())
    );
    let retry = try_session(&waiting, b_addr.clone()).await.unwrap();
    let held = b.ingress.next().await;
    assert_eq!(remote_of(&held), waiting_id);
    assert!(
        !closed_within(&retry, Duration::from_millis(300)).await,
        "the retry was refused: {:?}",
        close_reason(&retry).map(|reason| String::from_utf8_lossy(&reason).into_owned())
    );
    b.runtime.clear();
}

/// H1: the admission clock starts when the Store takes the session, not when
/// it was queued: a session queued longer than the admission deadline is
/// still fine, and is reset — with back-off — only that long after it was
/// taken without being admitted.
#[tokio::test(flavor = "multi_thread")]
async fn the_admission_clock_starts_when_the_store_takes_the_session() {
    let limits = Limits {
        queue: Duration::from_secs(10),
        admission: Duration::from_secs(1),
        ..short_limits()
    };
    let b = Node::start(limits).await;
    b.listen().await;
    let b_addr = node_addr(&b);
    let slow = stranger().await;
    let (connection, _send, _recv) = stranger_session(&slow, b_addr.clone()).await;
    let session = CollaboratorSession::from_transport(b.ingress.next().await).unwrap();
    tokio::time::sleep(limits.admission * 2).await;
    assert!(
        connection.close_reason().is_none(),
        "time in the Store's queue counted against the remote"
    );
    session.mark_taken().await.unwrap();
    let started = std::time::Instant::now();
    assert!(closed_within(&connection, WAIT).await);
    assert!(started.elapsed() >= limits.admission / 2);
    assert_eq!(
        close_reason(&connection).as_deref(),
        Some(b"collaborator session not admitted".as_slice())
    );
    let retry = try_session(&slow, b_addr.clone()).await.unwrap();
    assert!(closed_within(&retry, WAIT).await);
    assert_eq!(
        close_reason(&retry).as_deref(),
        Some(b"collaborator endpoint backing off".as_slice())
    );
    drop(session);
    b.runtime.clear();
}

/// H5: a known endpoint reset at the admission deadline backs off too: it
/// cannot take a known slot again until the back-off passes, and it never
/// falls into the stranger pool instead.
#[tokio::test(flavor = "multi_thread")]
async fn a_known_endpoint_reset_unadmitted_backs_off_from_the_known_pool() {
    let limits = Limits {
        admission: Duration::from_secs(1),
        ..short_limits()
    };
    let b = Node::start(limits).await;
    b.listen().await;
    let b_addr = node_addr(&b);
    let wrongly_named = stranger().await;
    let id = ReplicationEndpointId::from_bytes(*wrongly_named.id().as_bytes());
    b.runtime.set_known_collaborators(1, 1, vec![id]);
    eventually(|| b.runtime.collaborators.state().known.len() == 1).await;

    let (connection, _send, _recv) = stranger_session(&wrongly_named, b_addr.clone()).await;
    let session = CollaboratorSession::from_transport(b.ingress.next().await).unwrap();
    session.mark_taken().await.unwrap();
    assert!(closed_within(&connection, WAIT).await);
    eventually(|| b.runtime.collaborators.free_known() == limits.known).await;

    let retry = try_session(&wrongly_named, b_addr.clone()).await.unwrap();
    assert!(closed_within(&retry, WAIT).await);
    assert_eq!(
        close_reason(&retry).as_deref(),
        Some(b"collaborator member backing off".as_slice())
    );
    assert_eq!(
        b.runtime.collaborators.live(),
        0,
        "it fell into the stranger pool"
    );
    assert_eq!(b.runtime.collaborators.free_known(), limits.known);
    drop(session);
    b.runtime.clear();
}

/// G2/H1: eviction churn from a few reused endpoint ids cannot keep a known
/// member out: its pool is one strangers cannot reach. (Strangers joining
/// for the first time can still be kept out by such churn; that is the
/// accepted limit, now that being evicted no longer backs anyone off.)
#[tokio::test(flavor = "multi_thread")]
async fn eviction_churn_cannot_keep_a_known_member_out() {
    let limits = Limits {
        incoming: 4,
        pending: 2,
        per_endpoint: 2,
        handshake: Duration::from_secs(3),
        ..short_limits()
    };
    let b = Node::start(limits).await;
    b.listen().await;
    let b_addr = node_addr(&b);
    let member = stranger().await;
    let member_id = ReplicationEndpointId::from_bytes(*member.id().as_bytes());
    b.runtime.set_known_collaborators(1, 1, vec![member_id]);
    eventually(|| b.runtime.collaborators.state().known.len() == 1).await;

    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut churners = Vec::new();
    for _ in 0..4 {
        let endpoint = stranger().await;
        let to = b_addr.clone();
        let stop = Arc::clone(&stop);
        churners.push(tokio::spawn(async move {
            let mut held = Vec::new();
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                if let Ok(Ok(connection)) = tokio::time::timeout(
                    Duration::from_secs(2),
                    endpoint.connect(to.clone(), COLLABORATOR_ALPN_V1),
                )
                .await
                    && let Ok((mut send, recv)) = connection.open_bi().await
                {
                    let _ = send.write_all(&HELLO).await;
                    held.push((connection, send, recv));
                }
                held.retain(|(connection, _, _)| connection.close_reason().is_none());
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            drop(held);
            endpoint
        }));
    }
    tokio::time::sleep(Duration::from_secs(2)).await;

    let (connection, _send, _recv) = stranger_session(&member, b_addr.clone()).await;
    let found = tokio::time::timeout(WAIT, async {
        loop {
            {
                let mut sessions = b.ingress.sessions.lock().unwrap();
                if let Some(index) = sessions.iter().position(|s| remote_of(s) == member_id) {
                    return sessions.remove(index);
                }
            }
            if connection.close_reason().is_some() {
                return futures_never().await;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the member was never delivered");
    let session = CollaboratorSession::from_transport(found).unwrap();
    session.mark_taken().await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    session.admit().await.unwrap();
    assert!(
        !closed_within(&connection, Duration::from_secs(2)).await,
        "churning strangers disturbed a known member"
    );
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    for churner in churners {
        churner.abort();
    }
    drop(session);
    b.runtime.clear();
}

/// H2: where loopback is refused, a direct address that is one of this
/// endpoint's own addresses is refused too, on any port.
#[test]
fn an_address_naming_this_machine_is_recognised() {
    let own: Vec<std::net::IpAddr> =
        vec!["192.0.2.5".parse().unwrap(), "2001:db8::5".parse().unwrap()];
    let address = |direct: &str| {
        let mut address =
            CollaboratorAddress::new(ReplicationEndpointSecret::generate().endpoint_id());
        address.direct_addresses = vec![direct.parse().unwrap()];
        address
    };
    assert!(names_this_machine(&address("192.0.2.5:4433"), &own));
    assert!(names_this_machine(&address("192.0.2.5:9"), &own));
    assert!(names_this_machine(&address("[::ffff:192.0.2.5]:9"), &own));
    assert!(names_this_machine(&address("[2001:db8::5]:1"), &own));
    assert!(!names_this_machine(&address("192.0.2.6:4433"), &own));
}

/// H2 (review attack, renamed): this machine's own non-loopback interface
/// address does not get past a published build's gate.
#[tokio::test(flavor = "multi_thread")]
async fn an_own_interface_address_is_refused_where_loopback_is_refused() {
    let probe = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    if probe.connect("10.255.255.254:9").is_err() {
        eprintln!("own interface: no route, skipped");
        return;
    }
    let local_ip = probe.local_addr().unwrap().ip();
    if local_ip.is_loopback() || local_ip.is_unspecified() {
        eprintln!("own interface: no non-loopback interface, skipped");
        return;
    }
    let a = Node::start(Limits {
        dial: Duration::from_secs(3),
        open: Duration::from_secs(5),
        ..Limits::default()
    })
    .await;
    a.listen().await;
    a.runtime.set_collaborator_loopback(false);
    let udp = tokio::net::UdpSocket::bind("0.0.0.0:0").await.unwrap();
    let port = udp.local_addr().unwrap().port();
    let mut address = CollaboratorAddress::new(ReplicationEndpointSecret::generate().endpoint_id());
    address.direct_addresses = vec![std::net::SocketAddr::new(local_ip, port)];
    let runtime = a.runtime.clone();
    let dial = tokio::spawn(async move {
        runtime
            .open_product_session(
                koru_network_edge::NetworkTarget::Collaborator { address },
                collaborator_protocol(),
            )
            .await
    });
    let mut datagram = [0u8; 1500];
    let hit = tokio::time::timeout(Duration::from_secs(3), udp.recv_from(&mut datagram))
        .await
        .ok()
        .and_then(Result::ok)
        .map(|(len, _)| len);
    let _ = dial.await;
    assert!(
        hit.is_none(),
        "a published build sent a QUIC Initial to this machine through its own interface address"
    );
    a.runtime.clear();
}

// --- Slots of ended sessions -------------------------------------------------

/// A stranger's session as far as both ends go: the stranger's connection and
/// stream halves, and the Store's half from the ingress.
struct Both {
    connection: iroh::endpoint::Connection,
    send: iroh::endpoint::SendStream,
    recv: iroh::endpoint::RecvStream,
    store: TransportSession,
}

async fn both(stranger: &Endpoint, node: &Node) -> Both {
    let (connection, send, recv) = stranger_session(stranger, node_addr(node)).await;
    let store = node.ingress.next().await;
    Both {
        connection,
        send,
        recv,
        store,
    }
}

/// End a session cleanly from both sides, as the invitation channel does: the
/// stranger finishes, the Store finishes and reads to the end, the stranger
/// reads to the end. The stranger's connection stays open (it is returned).
async fn end_cleanly(session: Both) -> iroh::endpoint::Connection {
    let Both {
        connection,
        mut send,
        mut recv,
        store,
    } = session;
    let TransportSession {
        send: store_send,
        mut receive,
        ..
    } = store;
    send.finish().unwrap();
    drop(store_send);
    tokio::time::timeout(WAIT, async {
        loop {
            match receive.recv().await {
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(error) => panic!("the Store's side was cut: {error:?}"),
            }
        }
    })
    .await
    .expect("the Store never read the stranger's end");
    tokio::time::timeout(WAIT, recv.read_to_end(1024))
        .await
        .expect("the stranger never read the Store's end")
        .expect("the stranger read an error, not the end");
    connection
}

fn endpoint_of(stranger: &Endpoint) -> ReplicationEndpointId {
    ReplicationEndpointId::from_bytes(*stranger.id().as_bytes())
}

fn slot_limits() -> Limits {
    Limits {
        per_endpoint: 2,
        ..short_limits()
    }
}

/// Everything given back: no live entry, every permit free, no endpoint
/// counted.
async fn all_back(node: &Node, limits: Limits) {
    let hub = &node.runtime.collaborators;
    eventually(|| {
        hub.live() == 0
            && hub.free_permits() == (limits.incoming, limits.pending, limits.outgoing)
            && hub.free_known() == limits.known
            && hub.free_closing() == limits.closing
            && hub.endpoint_counts_empty()
    })
    .await;
}

/// What a Join does to an Owner: two sessions that both sides have already
/// seen end cleanly, then a third from the same endpoint at once, while the
/// first two are still closing (here held there, as a slow acknowledgement
/// of their end holds them for tens of milliseconds). The third is taken.
#[tokio::test(flavor = "multi_thread")]
async fn two_cleanly_ended_sessions_do_not_keep_their_endpoint_from_a_third() {
    let limits = slot_limits();
    let node = Node::start(limits).await;
    node.listen().await;
    let hub = &node.runtime.collaborators;
    hub.set_hold_closing(true);
    let stranger = stranger().await;
    let remote = endpoint_of(&stranger);
    let mut kept = Vec::new();
    for ended in 1..=2 {
        let session = both(&stranger, &node).await;
        kept.push(end_cleanly(session).await);
        eventually(|| hub.closing_entries() == ended).await;
    }
    // Ended and closing: no slot, and they wait in the closing places.
    assert_eq!(hub.endpoint_counts(&remote), (0, 2));
    assert_eq!(hub.free_closing(), limits.closing - 2);
    let third = both(&stranger, &node).await;
    assert!(
        !closed_within(&third.connection, Duration::from_millis(500)).await,
        "the third session was refused: {:?}",
        close_reason(&third.connection)
    );
    assert_eq!(hub.endpoint_counts(&remote), (1, 2));
    hub.set_hold_closing(false);
    kept.push(end_cleanly(third).await);
    all_back(&node, limits).await;
    drop(kept);
    node.runtime.clear();
}

/// The same with the first two reset, by the stranger and by the Store.
#[tokio::test(flavor = "multi_thread")]
async fn two_reset_sessions_do_not_keep_their_endpoint_from_a_third() {
    let limits = slot_limits();
    let node = Node::start(limits).await;
    node.listen().await;
    let hub = &node.runtime.collaborators;
    let stranger = stranger().await;
    let remote = endpoint_of(&stranger);
    let first = both(&stranger, &node).await;
    let second = both(&stranger, &node).await;
    assert_eq!(hub.endpoint_counts(&remote), (2, 0));
    first.connection.close(9u32.into(), b"stranger resets");
    second.store.cancel();
    eventually(|| hub.endpoint_counts(&remote) == (0, 0)).await;
    let third = both(&stranger, &node).await;
    assert!(!closed_within(&third.connection, Duration::from_millis(500)).await);
    assert_eq!(hub.endpoint_counts(&remote), (1, 0));
    third.connection.close(9u32.into(), b"done");
    all_back(&node, limits).await;
    node.runtime.clear();
}

/// The cap itself is unchanged: two sessions that are really live keep a
/// third from the same endpoint out.
#[tokio::test(flavor = "multi_thread")]
async fn two_live_sessions_still_keep_their_endpoint_from_a_third() {
    let limits = slot_limits();
    let node = Node::start(limits).await;
    node.listen().await;
    let hub = &node.runtime.collaborators;
    let stranger = stranger().await;
    let remote = endpoint_of(&stranger);
    let first = both(&stranger, &node).await;
    let second = both(&stranger, &node).await;
    // The refusal may close the connection before the stream is even open.
    let connection = try_session(&stranger, node_addr(&node))
        .await
        .expect("the connection itself is accepted");
    assert!(closed_within(&connection, WAIT).await);
    assert_eq!(
        close_reason(&connection).as_deref(),
        Some(b"collaborator endpoint limit".as_slice())
    );
    assert_eq!(hub.endpoint_counts(&remote), (2, 0));
    assert_eq!(node.ingress.count(), 0);
    drop((first, second));
    all_back(&node, limits).await;
    node.runtime.clear();
}

/// At most `per_endpoint` ended sessions of one endpoint wait in closing
/// places, and at most `closing` in all. One that finds no place keeps its
/// slot and its per-endpoint share and waits for its end to be acknowledged
/// there: it is never closed early, and it still counts against the cap.
#[tokio::test(flavor = "multi_thread")]
async fn ended_sessions_without_a_closing_place_keep_their_slot_and_wait() {
    let limits = slot_limits();
    assert_eq!((limits.per_endpoint, limits.closing), (2, 4));
    let node = Node::start(limits).await;
    node.listen().await;
    let hub = &node.runtime.collaborators;
    hub.set_hold_closing(true);
    let mut kept = Vec::new();
    let strangers = [stranger().await, stranger().await, stranger().await];
    let first = endpoint_of(&strangers[0]);
    // Two ended sessions of one endpoint take its two closing places.
    for ended in 1..=2 {
        let session = both(&strangers[0], &node).await;
        kept.push(end_cleanly(session).await);
        eventually(|| hub.endpoint_counts(&first) == (0, ended)).await;
    }
    // Two more end with no place for that endpoint: they keep their slots.
    for ended in 1..=2 {
        let session = both(&strangers[0], &node).await;
        kept.push(end_cleanly(session).await);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(hub.endpoint_counts(&first), (ended, 2));
    }
    // So the cap still holds against the endpoint: a fifth is refused.
    let refused = try_session(&strangers[0], node_addr(&node)).await;
    if let Some(connection) = &refused {
        assert!(closed_within(connection, WAIT).await);
        assert_eq!(
            close_reason(connection).as_deref(),
            Some(b"collaborator endpoint limit".as_slice())
        );
    }
    // A second endpoint takes the last two places in all; a third endpoint's
    // ended session finds none and keeps its slot.
    for _ in 0..2 {
        let session = both(&strangers[1], &node).await;
        kept.push(end_cleanly(session).await);
    }
    eventually(|| hub.free_closing() == 0).await;
    let session = both(&strangers[2], &node).await;
    kept.push(end_cleanly(session).await);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(hub.endpoint_counts(&endpoint_of(&strangers[2])), (1, 0));
    assert_eq!(hub.closing_entries(), limits.closing);
    // None of them was closed early: all are waiting for the acknowledgement.
    assert!(
        kept.iter()
            .all(|connection| connection.close_reason().is_none())
    );
    hub.set_hold_closing(false);
    all_back(&node, limits).await;
    drop(kept);
    node.runtime.clear();
}

/// The Store's side of one session: read to the remote's end, answer with
/// `answer` frames of `size` bytes, finish.
async fn store_answers(store: TransportSession, answer: usize, size: usize) {
    let TransportSession {
        send: store_send,
        mut receive,
        ..
    } = store;
    loop {
        match receive.recv().await {
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => return,
        }
    }
    let frame = encode_frame(&vec![0x5a; size]).unwrap();
    for _ in 0..answer {
        if store_send.send(frame.clone()).await.is_err() {
            return;
        }
    }
    drop(store_send);
    // Keep the receiving half until the transport is done with the session.
    let _ = tokio::time::timeout(Duration::from_secs(40), receive.recv()).await;
}

/// An honest exchange: a request and its end, then the Store's whole answer
/// read to a clean end. Answers the bytes read, or the error.
async fn honest_exchange(
    stranger: &Endpoint,
    node: &Node,
    answer: usize,
    size: usize,
) -> std::result::Result<usize, String> {
    let (connection, mut send, mut recv) = stranger_session(stranger, node_addr(node)).await;
    send.write_all(&encode_frame(b"claim").unwrap())
        .await
        .unwrap();
    send.finish().unwrap();
    let store = node.ingress.next().await;
    tokio::spawn(store_answers(store, answer, size));
    let read = tokio::time::timeout(WAIT, recv.read_to_end(16 * 1024 * 1024))
        .await
        .map_err(|_| "timed out".to_owned())?
        .map(|bytes| bytes.len())
        .map_err(|error| format!("{error:?} / close {:?}", close_reason(&connection)));
    drop(connection);
    read
}

/// Remotes that each open `sessions` sessions, send a request and their end,
/// and then go silent for good: their runtime stops, so nothing they owe ever
/// comes back, acknowledgements included. Returns once every request is sent
/// and the remotes are gone.
fn silent_remotes(addr: EndpointAddr, remotes: usize, sessions: usize) {
    let (sent_tx, sent_rx) = std::sync::mpsc::channel::<()>();
    let (vanish_tx, vanish_rx) = std::sync::mpsc::channel::<()>();
    let vanish_rx = Arc::new(Mutex::new(vanish_rx));
    let mut threads = Vec::new();
    for _ in 0..remotes {
        let addr = addr.clone();
        let sent_tx = sent_tx.clone();
        let vanish_rx = Arc::clone(&vanish_rx);
        threads.push(std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .unwrap();
            let held = runtime.block_on(async move {
                let endpoint = stranger().await;
                let mut held = Vec::new();
                for _ in 0..sessions {
                    let (connection, mut send, recv) =
                        stranger_session(&endpoint, addr.clone()).await;
                    send.write_all(&encode_frame(b"preview").unwrap())
                        .await
                        .unwrap();
                    send.finish().unwrap();
                    held.push((connection, send, recv));
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
                (endpoint, held)
            });
            sent_tx.send(()).unwrap();
            vanish_rx.lock().unwrap().recv().unwrap();
            runtime.shutdown_background();
            // Dropping them would send a close; a vanished remote sends nothing.
            std::mem::forget(held);
        }));
    }
    for _ in 0..remotes {
        sent_rx.recv().unwrap();
    }
    for _ in 0..remotes {
        vanish_tx.send(()).unwrap();
    }
    for thread in threads {
        thread.join().unwrap();
    }
}

/// Review attack S1, renamed: silent remotes that never acknowledge hold
/// every closing place for the whole write deadline; an honest clean end in
/// the meantime finds no place, keeps its slot, and its remote still reads
/// the Store's whole answer (half a MiB) to a clean end.
#[tokio::test(flavor = "multi_thread")]
async fn an_honest_clean_end_keeps_its_last_bytes_while_silent_remotes_hold_every_closing_place() {
    let limits = Limits {
        write: Duration::from_secs(30),
        ..slot_limits()
    };
    assert_eq!((limits.closing, limits.per_endpoint), (4, 2));
    let node = Node::start(limits).await;
    node.listen().await;
    let hub = &node.runtime.collaborators;
    const ANSWER: usize = 8;
    const SIZE: usize = 64 * 1024;
    let expected = ANSWER * (SIZE + 4);
    let honest = stranger().await;
    assert_eq!(
        honest_exchange(&honest, &node, ANSWER, SIZE).await,
        Ok(expected),
        "control exchange"
    );
    all_back(&node, limits).await;
    silent_remotes(node_addr(&node), 2, 2);
    let mut stores = Vec::new();
    for _ in 0..4 {
        stores.push(node.ingress.next().await);
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    for store in stores {
        tokio::spawn(store_answers(store, 1, 100));
    }
    // A real stall: nothing comes back from the silent remotes.
    eventually(|| hub.free_closing() == 0).await;
    assert_eq!(hub.closing_entries(), limits.closing);
    assert_eq!(
        honest_exchange(&honest, &node, ANSWER, SIZE).await,
        Ok(expected),
        "an honest clean end lost its last bytes for want of a closing place"
    );
    node.runtime.clear();
}

/// A remote that ends and then stops acknowledging (no test hold: it is
/// gone) holds its closing place, not its slot, for at most the write
/// deadline; then everything is given back.
#[tokio::test(flavor = "multi_thread")]
async fn a_remote_that_stops_acknowledging_holds_a_closing_place_until_the_write_deadline() {
    let limits = slot_limits();
    let node = Node::start(limits).await;
    node.listen().await;
    let hub = &node.runtime.collaborators;
    silent_remotes(node_addr(&node), 1, 1);
    let store = node.ingress.next().await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let answered = std::time::Instant::now();
    tokio::spawn(store_answers(store, 1, 100));
    eventually(|| hub.closing_entries() == 1).await;
    assert_eq!(hub.free_closing(), limits.closing - 1);
    assert_eq!(hub.free_permits().0, limits.incoming);
    all_back(&node, limits).await;
    let waited = answered.elapsed();
    assert!(
        waited >= limits.write - Duration::from_millis(500),
        "the closing wait ended after {waited:?}, before the write deadline"
    );
    node.runtime.clear();
}

/// Review attack S2, renamed: a remote that opens another stream during the
/// closing wait breaks the one-stream rule: the connection closes at once and
/// the endpoint backs off.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_stream_during_the_closing_wait_closes_the_connection_and_backs_off() {
    let limits = slot_limits();
    let node = Node::start(limits).await;
    node.listen().await;
    let hub = &node.runtime.collaborators;
    hub.set_hold_closing(true);
    let stranger = stranger().await;
    let session = both(&stranger, &node).await;
    let connection = end_cleanly(session).await;
    eventually(|| hub.closing_entries() == 1).await;
    let pushed = tokio::spawn({
        let connection = connection.clone();
        async move {
            let (mut send, recv) = connection.open_bi().await.ok()?;
            send.write_all(&vec![1u8; 1024 * 1024]).await.ok()?;
            Some(recv)
        }
    });
    assert!(closed_within(&connection, WAIT).await);
    assert_eq!(
        close_reason(&connection).as_deref(),
        Some(b"unexpected collaborator stream".as_slice())
    );
    pushed.abort();
    hub.set_hold_closing(false);
    all_back(&node, limits).await;
    let again = try_session(&stranger, node_addr(&node)).await;
    if let Some(again) = &again {
        assert!(closed_within(again, WAIT).await);
        assert_eq!(
            close_reason(again).as_deref(),
            Some(b"collaborator endpoint backing off".as_slice())
        );
    }
    node.runtime.clear();
}

/// A session's slots go back exactly once on every way it can end: a clean
/// end, a reset by either side, the queue deadline, eviction, withdrawal (also
/// of sessions waiting to close) and a cleared runtime. After each, every
/// count is back to nothing; at no point does one exceed its cap.
#[tokio::test(flavor = "multi_thread")]
async fn every_ending_gives_a_sessions_slots_back_exactly_once() {
    let limits = Limits {
        incoming: 2,
        queue: Duration::from_secs(3),
        eviction_age: Duration::from_millis(300),
        ..slot_limits()
    };
    let node = Node::start(limits).await;
    node.listen().await;
    let hub = &node.runtime.collaborators;
    let stranger = stranger().await;
    let other = stranger_endpoint_pair().await;

    // Clean end.
    let session = both(&stranger, &node).await;
    let kept = end_cleanly(session).await;
    all_back(&node, limits).await;
    drop(kept);
    // Reset by the stranger, by the Store.
    let session = both(&stranger, &node).await;
    session.connection.close(9u32.into(), b"stranger resets");
    all_back(&node, limits).await;
    let session = both(&stranger, &node).await;
    session.store.cancel();
    all_back(&node, limits).await;
    // The queue deadline: never taken by the Store.
    let (connection, _send, _recv) = stranger_session(&stranger, node_addr(&node)).await;
    let untaken = node.ingress.next().await;
    assert!(closed_within(&connection, WAIT).await);
    drop(untaken);
    all_back(&node, limits).await;
    // Eviction: a full pool and a newcomer past the eviction age.
    let a = both(&stranger, &node).await;
    let b = both(&other.0, &node).await;
    tokio::time::sleep(limits.eviction_age * 2).await;
    let c = both(&other.1, &node).await;
    eventually(|| a.connection.close_reason().is_some() || b.connection.close_reason().is_some())
        .await;
    drop((a, b, c));
    all_back(&node, limits).await;
    // Withdrawal, with one session live and one waiting to close.
    hub.set_hold_closing(true);
    let ended = both(&stranger, &node).await;
    let kept = end_cleanly(ended).await;
    eventually(|| hub.closing_entries() == 1).await;
    let live = both(&other.0, &node).await;
    node.runtime.listen_collaborators(1, false).await.unwrap();
    all_back(&node, limits).await;
    hub.set_hold_closing(false);
    drop((kept, live));
    // A cleared runtime, with one session live and one waiting to close.
    node.listen().await;
    hub.set_hold_closing(true);
    let ended = both(&stranger, &node).await;
    let kept = end_cleanly(ended).await;
    eventually(|| hub.closing_entries() == 1).await;
    let live = both(&other.0, &node).await;
    node.runtime.clear();
    all_back(&node, limits).await;
    drop((kept, live));
}

async fn stranger_endpoint_pair() -> (Endpoint, Endpoint) {
    (stranger().await, stranger().await)
}

/// The Store admits a session, as `CollaboratorSession::admit` does: the
/// in-band marker on its own send half.
async fn admit(store: &TransportSession) {
    store
        .send
        .send(
            koru_network_edge::collaborator::ADMIT_MARKER
                .to_be_bytes()
                .to_vec(),
        )
        .await
        .unwrap();
}

/// The same promise under a random interleaving of openings, admissions and
/// endings from three endpoints, two of them known, from a fixed seed. The
/// known pool has one place, so known endpoints' sessions also fall back to
/// stranger slots, and the reserve for admitted fallback sessions is one, so
/// admissions run past both admitted limits. No count ever exceeds its cap,
/// every refused admission ends with its reason, and everything is given
/// back at the end. At several points the counts are checked against the
/// Agent itself: an endpoint the counts say has as many unadmitted sessions
/// as it may is refused a further session, and one below it is let in,
/// however many admitted sessions it holds.
#[tokio::test(flavor = "multi_thread")]
async fn slot_counts_stay_inside_their_caps_under_a_seeded_interleaving() {
    let limits = Limits {
        known: 1,
        admitted_per_endpoint: 1,
        fallback_admitted: 1,
        ..slot_limits()
    };
    let node = Node::start(limits).await;
    node.listen().await;
    let hub = &node.runtime.collaborators;
    let strangers = [stranger().await, stranger().await, stranger().await];
    let known = |who: usize| who < 2;
    node.runtime.set_known_collaborators(
        1,
        1,
        vec![endpoint_of(&strangers[0]), endpoint_of(&strangers[1])],
    );
    eventually(|| hub.state().known.len() == 2).await;
    // Each open session: whose, both ends, admitted, in the known pool.
    let mut open: Vec<(usize, Both, bool, bool)> = Vec::new();
    let mut kept = Vec::new();
    let mut held = false;
    let mut refusals = 0;
    let mut admissions = 0;
    let (mut admitted_ever, mut fallback_admitted_ever, mut known_pool_ever) = (0, 0, 0);
    let (mut past_cap, mut past_reserve) = (0, 0);
    let mut seed: u64 = 0x5eed_c011_ab0b;
    let mut next = |bound: usize| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((seed >> 33) as usize) % bound
    };
    let check = |hub: &CollaboratorHub| {
        let (incoming, pending, outgoing) = hub.free_permits();
        assert!(incoming <= limits.incoming && pending <= limits.pending);
        assert!(outgoing <= limits.outgoing && hub.free_closing() <= limits.closing);
        assert!(hub.free_known() <= limits.known);
        assert!(hub.fallback_admitted() <= limits.fallback_admitted);
        for stranger in &strangers {
            let (live, closing) = hub.endpoint_counts(&endpoint_of(stranger));
            assert!(live <= limits.per_endpoint && closing <= limits.per_endpoint);
            assert!(hub.endpoint_admitted(&endpoint_of(stranger)) <= limits.admitted_per_endpoint);
        }
        assert!(hub.closing_entries() <= limits.closing);
    };
    let count = |open: &Vec<(usize, Both, bool, bool)>, who: usize, admitted: bool| {
        open.iter()
            .filter(|(whose, _, is, _)| *whose == who && *is == admitted)
            .count()
    };
    let fallback_count = |open: &Vec<(usize, Both, bool, bool)>| {
        open.iter()
            .filter(|(who, _, admitted, in_known)| known(*who) && *admitted && !*in_known)
            .count()
    };
    for step in 0..100 {
        match next(8) {
            0 | 1 => {
                let who = next(strangers.len());
                let (live, _) = hub.endpoint_counts(&endpoint_of(&strangers[who]));
                // A slot must be free where the session will land: no
                // eviction here. Ended sessions that found no closing place
                // keep their slots, so the pools may be fuller than `open`.
                let room = hub.free_permits().0 > 0 || (known(who) && hub.free_known() > 0);
                if live < limits.per_endpoint && room {
                    let session = both(&strangers[who], &node).await;
                    let in_known = hub.in_known_pool(session.store.connection_id).unwrap();
                    assert!(known(who) || !in_known);
                    if in_known {
                        known_pool_ever += 1;
                    }
                    open.push((who, session, false, in_known));
                }
            }
            2 if !open.is_empty() => {
                let (_, session, _, _) = open.remove(next(open.len()));
                kept.push(end_cleanly(session).await);
            }
            3 if !open.is_empty() => {
                let (_, session, _, _) = open.remove(next(open.len()));
                session.connection.close(9u32.into(), b"stranger resets");
            }
            4 if !open.is_empty() => {
                let (_, session, _, _) = open.remove(next(open.len()));
                session.store.cancel();
            }
            5 => {
                held = next(2) == 0;
                hub.set_hold_closing(held);
            }
            6 | 7 => {
                // The Store admits one of the open sessions, room or not.
                let unadmitted: Vec<usize> = open
                    .iter()
                    .enumerate()
                    .filter(|(_, (_, _, admitted, _))| !*admitted)
                    .map(|(at, _)| at)
                    .collect();
                let at = (!unadmitted.is_empty()).then(|| unadmitted[next(unadmitted.len())]);
                // Only while the Agent's counts are the model's (no ending
                // still being torn down), so the outcome is certain.
                let settled = at.is_some_and(|at| {
                    let who = open[at].0;
                    hub.endpoint_admitted(&endpoint_of(&strangers[who])) == count(&open, who, true)
                        && hub.fallback_admitted() == fallback_count(&open)
                });
                if let Some(at) = at.filter(|_| settled) {
                    let (who, in_known) = (open[at].0, open[at].3);
                    let remote = endpoint_of(&strangers[who]);
                    let refusal: Option<&[u8]> =
                        if count(&open, who, true) >= limits.admitted_per_endpoint {
                            Some(b"collaborator endpoint admitted limit")
                        } else if known(who)
                            && !in_known
                            && fallback_count(&open) >= limits.fallback_admitted
                        {
                            Some(b"collaborator member admitted limit")
                        } else {
                            None
                        };
                    let before = hub.endpoint_admitted(&remote);
                    admit(&open[at].1.store).await;
                    match refusal {
                        None => {
                            open[at].2 = true;
                            eventually(|| hub.endpoint_admitted(&remote) == before + 1).await;
                            admitted_ever += 1;
                            if known(who) && !in_known {
                                fallback_admitted_ever += 1;
                            }
                        }
                        Some(reason) => {
                            let (_, session, _, _) = open.remove(at);
                            assert!(closed_within(&session.connection, WAIT).await);
                            assert_eq!(close_reason(&session.connection).as_deref(), Some(reason));
                            assert_eq!(hub.endpoint_admitted(&remote), before);
                            if reason == b"collaborator endpoint admitted limit" {
                                past_cap += 1;
                            } else {
                                past_reserve += 1;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        check(hub);
        tokio::time::sleep(Duration::from_millis(next(30) as u64)).await;
        check(hub);
        if step % 20 == 19 {
            // Checkpoint: let every ended session finish closing, so the
            // counts are exactly the open sessions.
            hub.set_hold_closing(false);
            eventually(|| hub.live() == open.len() && hub.closing_entries() == 0).await;
            assert_eq!(hub.fallback_admitted(), fallback_count(&open));
            // Bring one stranger endpoint, a different one each time, to its
            // cap of unadmitted sessions, resetting other endpoints' sessions
            // if the stranger pool has no room.
            let full = (step / 20) % strangers.len();
            let needed = limits.per_endpoint - count(&open, full, false);
            let free = |hub: &CollaboratorHub| {
                hub.free_permits().0 + if known(full) { hub.free_known() } else { 0 }
            };
            while free(hub) < needed {
                let at = open.iter().position(|(who, _, _, _)| *who != full).unwrap();
                let (_, session, _, _) = open.remove(at);
                session.connection.close(9u32.into(), b"stranger resets");
                eventually(|| hub.live() == open.len()).await;
            }
            for _ in 0..needed {
                let session = both(&strangers[full], &node).await;
                let in_known = hub.in_known_pool(session.store.connection_id).unwrap();
                open.push((full, session, false, in_known));
            }
            for (who, stranger) in strangers.iter().enumerate() {
                let (live, closing) = hub.endpoint_counts(&endpoint_of(stranger));
                assert_eq!((live, closing), (count(&open, who, false), 0));
                assert_eq!(
                    hub.endpoint_admitted(&endpoint_of(stranger)),
                    count(&open, who, true)
                );
                if live == limits.per_endpoint {
                    let refused = try_session(stranger, node_addr(&node))
                        .await
                        .expect("the connection itself is accepted");
                    assert!(closed_within(&refused, WAIT).await);
                    assert_eq!(
                        close_reason(&refused).as_deref(),
                        Some(b"collaborator endpoint limit".as_slice()),
                        "an endpoint at its cap was not refused for it"
                    );
                    refusals += 1;
                } else if hub.free_permits().0 > 0 {
                    let extra = both(stranger, &node).await;
                    assert_eq!(hub.endpoint_counts(&endpoint_of(stranger)).0, live + 1);
                    extra.connection.close(9u32.into(), b"stranger resets");
                    eventually(|| hub.live() == open.len()).await;
                    admissions += 1;
                }
                check(hub);
            }
            hub.set_hold_closing(held);
        }
    }
    eprintln!(
        "seeded: refusals {refusals}, let in {admissions}, admitted {admitted_ever} ({fallback_admitted_ever} fallback), known pool {known_pool_ever}, past the cap {past_cap}, past the reserve {past_reserve}"
    );
    assert!(refusals >= 4, "only {refusals} refusals checked");
    assert!(admissions >= 1, "only {admissions} admissions checked");
    assert!(admitted_ever >= 3, "only {admitted_ever} sessions admitted");
    assert!(known_pool_ever >= 1 && fallback_admitted_ever >= 1);
    assert!(
        past_cap >= 1,
        "no admission past the endpoint's admitted cap"
    );
    assert!(past_reserve >= 1, "no admission past the fallback reserve");
    hub.set_hold_closing(false);
    for (_, session, _, _) in open.drain(..) {
        kept.push(end_cleanly(session).await);
    }
    all_back(&node, limits).await;
    drop(kept);
    node.runtime.clear();
}

/// Sessions the Store admitted count apart from those awaiting admission:
/// an endpoint holding admitted sessions can still open as many unadmitted
/// ones as anyone (a preview, a claim, a Join beside held live sessions).
/// Admitted ones have their own cap; a session admitted past it ends, without
/// backing the endpoint off.
#[tokio::test(flavor = "multi_thread")]
async fn admitted_sessions_count_apart_and_have_their_own_cap() {
    let limits = Limits {
        incoming: 6,
        ..slot_limits()
    };
    assert_eq!((limits.per_endpoint, limits.admitted_per_endpoint), (2, 2));
    let node = Node::start(limits).await;
    node.listen().await;
    let hub = &node.runtime.collaborators;
    let stranger = stranger().await;
    let remote = endpoint_of(&stranger);
    let mut sessions = Vec::new();
    for admitted in 1..=2 {
        let session = both(&stranger, &node).await;
        admit(&session.store).await;
        eventually(|| hub.endpoint_admitted(&remote) == admitted).await;
        sessions.push(session);
    }
    assert_eq!(hub.endpoint_counts(&remote), (0, 0));
    // Two unadmitted beside the two admitted ones: let in.
    for live in 1..=2 {
        sessions.push(both(&stranger, &node).await);
        assert_eq!(hub.endpoint_counts(&remote), (live, 0));
    }
    // A third unadmitted one: refused for the endpoint's cap.
    let (refused, _send, _recv) = stranger_session(&stranger, node_addr(&node)).await;
    assert!(closed_within(&refused, WAIT).await);
    assert_eq!(
        close_reason(&refused).as_deref(),
        Some(b"collaborator endpoint limit".as_slice())
    );
    // Admitting a third: past the admitted cap, that session ends.
    let third = sessions.pop().unwrap();
    admit(&third.store).await;
    assert!(closed_within(&third.connection, WAIT).await);
    assert_eq!(
        close_reason(&third.connection).as_deref(),
        Some(b"collaborator endpoint admitted limit".as_slice())
    );
    eventually(|| hub.endpoint_counts(&remote) == (1, 0)).await;
    assert_eq!(hub.endpoint_admitted(&remote), 2);
    // Not backed off: once one admitted session ends, another is admitted.
    let first = sessions.remove(0);
    first.connection.close(9u32.into(), b"done");
    eventually(|| hub.endpoint_admitted(&remote) == 1).await;
    let again = both(&stranger, &node).await;
    admit(&again.store).await;
    eventually(|| hub.endpoint_admitted(&remote) == 2).await;
    assert!(again.connection.close_reason().is_none());
    drop((again, sessions));
    all_back(&node, limits).await;
    node.runtime.clear();
}

/// Being known is never worse than being a stranger: a known endpoint that
/// finds the known pool full takes a free stranger slot.
#[tokio::test(flavor = "multi_thread")]
async fn a_known_endpoint_whose_pool_is_full_takes_a_stranger_slot() {
    let limits = short_limits();
    let b = Node::start(limits).await;
    b.listen().await;
    let b_addr = node_addr(&b);
    let members = [stranger().await, stranger().await, stranger().await];
    let ids: Vec<ReplicationEndpointId> = members.iter().map(endpoint_of).collect();
    b.runtime.set_known_collaborators(1, 1, ids.clone());
    eventually(|| b.runtime.collaborators.state().known.len() == 3).await;
    let mut held = Vec::new();
    for member in &members[..2] {
        let opened = stranger_session(member, b_addr.clone()).await;
        held.push((opened, b.ingress.next().await));
    }
    assert_eq!(b.runtime.collaborators.free_known(), 0);
    let free = b.runtime.collaborators.free_permits().0;
    let (third, _send, _recv) = stranger_session(&members[2], b_addr.clone()).await;
    let at_b = b.ingress.next().await;
    assert_eq!(remote_of(&at_b), ids[2]);
    assert!(third.close_reason().is_none());
    assert_eq!(b.runtime.collaborators.free_permits().0, free - 1);
    drop((at_b, held));
    all_back(&b, limits).await;
    b.runtime.clear();
}

// ---------------------------------------------------------------------------
// From the second lifecycle review: admitted-session accounting.
// ---------------------------------------------------------------------------

/// An admission past the cap ends the session before anything the Store
/// writes after it reaches the remote: `admit` only queues a marker, and the
/// frame the Store writes right after it (the live answerer's Ready) is cut
/// with the session.
#[tokio::test(flavor = "multi_thread")]
async fn nothing_written_after_an_admission_past_the_cap_reaches_the_remote() {
    let limits = Limits {
        incoming: 6,
        ..slot_limits()
    };
    let node = Node::start(limits).await;
    node.listen().await;
    let hub = &node.runtime.collaborators;
    let stranger = stranger().await;
    let remote = endpoint_of(&stranger);
    let mut kept = Vec::new();
    for admitted in 1..=limits.admitted_per_endpoint {
        let session = both(&stranger, &node).await;
        admit(&session.store).await;
        eventually(|| hub.endpoint_admitted(&remote) == admitted).await;
        kept.push(session);
    }
    // Ten tries: the frame races the Agent's verdict on the admission, so a
    // single try would catch a leak only some of the time.
    let mut arrivals = 0;
    for _ in 0..10 {
        let (connection, _send, mut recv) = stranger_session(&stranger, node_addr(&node)).await;
        let store = CollaboratorSession::from_transport(node.ingress.next().await).unwrap();
        store.admit().await.unwrap();
        let _ = store.send_frame(b"ready").await;
        let framed = encode_frame(b"ready").unwrap();
        let mut buffer = vec![0u8; framed.len()];
        if matches!(
            tokio::time::timeout(WAIT, recv.read_exact(&mut buffer)).await,
            Ok(Ok(()))
        ) && buffer == framed
        {
            arrivals += 1;
        }
        assert!(closed_within(&connection, WAIT).await);
        assert_eq!(
            close_reason(&connection).as_deref(),
            Some(b"collaborator endpoint admitted limit".as_slice())
        );
        drop(store);
        eventually(|| hub.endpoint_counts(&remote).0 == 0).await;
    }
    drop(kept);
    node.runtime.clear();
    assert_eq!(
        arrivals, 0,
        "a frame the Store wrote after an admission the Agent refused reached the remote"
    );
}

/// Members' admitted sessions can never fill the stranger pool: once
/// admitted sessions of known endpoints hold half of it, a further one is
/// refused at its admission (and ends, backing nothing off), so a new person
/// always finds a stranger slot for a preview or a Join. Short limits: a
/// known pool of 2, a stranger pool of 4, so a reserve of 2; three members
/// try two admitted sessions each.
#[tokio::test(flavor = "multi_thread")]
async fn members_admitted_sessions_always_leave_stranger_slots_for_newcomers() {
    let limits = short_limits();
    assert_eq!(
        (limits.known, limits.incoming, limits.fallback_admitted),
        (2, 4, 2)
    );
    let b = Node::start(limits).await;
    b.listen().await;
    let hub = &b.runtime.collaborators;
    let members = [stranger().await, stranger().await, stranger().await];
    let ids: Vec<ReplicationEndpointId> = members.iter().map(endpoint_of).collect();
    b.runtime.set_known_collaborators(1, 1, ids.clone());
    eventually(|| hub.state().known.len() == 3).await;
    let mut held = Vec::new();
    let mut refused = 0;
    // Two each, one at a time (the unadmitted cap is 1).
    for member in &members {
        for _ in 0..limits.admitted_per_endpoint {
            let session = both(member, &b).await;
            let in_known = hub.in_known_pool(session.store.connection_id).unwrap();
            let before = hub.endpoint_admitted(&endpoint_of(member));
            let past = !in_known && hub.fallback_admitted() == limits.fallback_admitted;
            admit(&session.store).await;
            if past {
                assert!(closed_within(&session.connection, WAIT).await);
                assert_eq!(
                    close_reason(&session.connection).as_deref(),
                    Some(b"collaborator member admitted limit".as_slice())
                );
                refused += 1;
                eventually(|| hub.live() == held.len()).await;
            } else {
                eventually(|| hub.endpoint_admitted(&endpoint_of(member)) == before + 1).await;
                held.push(session);
            }
        }
    }
    assert_eq!(hub.free_known(), 0);
    assert_eq!(hub.fallback_admitted(), limits.fallback_admitted);
    assert_eq!(refused, 2);
    let free_strangers = hub.free_permits().0;
    assert_eq!(free_strangers, limits.incoming - limits.fallback_admitted);
    tokio::time::sleep(limits.eviction_age + Duration::from_millis(200)).await;
    // A newcomer is let in; so is a refused member, not backed off.
    let newcomer = stranger().await;
    let session = both(&newcomer, &b).await;
    assert!(!closed_within(&session.connection, Duration::from_millis(300)).await);
    let again = both(&members[2], &b).await;
    assert!(!closed_within(&again.connection, Duration::from_millis(300)).await);
    drop((session, again, held));
    all_back(&b, limits).await;
    b.runtime.clear();
}
