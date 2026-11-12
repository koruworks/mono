// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_device::ReplicationEndpointSecret;
use koru_network_edge::{CollaboratorAddress, CollaboratorPrincipal, PathKind};
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(5);

fn collaborator_principal(endpoint_id: koru_device::ReplicationEndpointId) -> NetworkPrincipal {
    NetworkPrincipal::Collaborator {
        collaborator: CollaboratorPrincipal { endpoint_id },
    }
}

fn protocol() -> ProtocolToken {
    koru_network_edge::collaborator::collaborator_protocol()
}

/// The Agent's transport owner, as far as the bridge can see it: it records
/// every registration and every open, confirms a registration only once
/// `confirmations` has a permit, and answers an open only once `answers` has
/// one.
struct Owner {
    listens: Mutex<Vec<(u64, bool)>>,
    confirmations: Arc<tokio::sync::Semaphore>,
    answers: Arc<tokio::sync::Semaphore>,
    targets: Mutex<Vec<NetworkTarget>>,
    held: Mutex<Vec<TransportSession>>,
}

impl Owner {
    fn new(confirmations: usize, answers: usize) -> Arc<Self> {
        Arc::new(Self {
            listens: Mutex::new(Vec::new()),
            confirmations: Arc::new(tokio::sync::Semaphore::new(confirmations)),
            answers: Arc::new(tokio::sync::Semaphore::new(answers)),
            targets: Mutex::new(Vec::new()),
            held: Mutex::new(Vec::new()),
        })
    }

    fn listens(&self) -> Vec<(u64, bool)> {
        self.listens.lock().unwrap().clone()
    }
}

impl NetworkEgress for Owner {
    fn open(
        &self,
        target: NetworkTarget,
        protocol: ProtocolToken,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<TransportSession, EdgeError>> + Send + '_>,
    > {
        Box::pin(async move {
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
            let principal = collaborator_principal(endpoint_id);
            let (held, mut opened) =
                TransportSession::pair(principal.clone(), principal, protocol, DATA_FRAME_CAPACITY);
            opened.path.outbound = true;
            self.held.lock().unwrap().push(held);
            Ok(opened)
        })
    }

    fn listen_collaborators(
        &self,
        owner: u64,
        listening: bool,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), EdgeError>> + Send + 'static>>
    {
        self.listens.lock().unwrap().push((owner, listening));
        let confirmations = Arc::clone(&self.confirmations);
        Box::pin(async move {
            confirmations
                .acquire()
                .await
                .map(|permit| permit.forget())
                .map_err(|_| EdgeError::Closed)
        })
    }
}

fn links(owner: Arc<Owner>) -> (Link, Link) {
    let (agent_stream, gateway_stream) = tokio::io::duplex(DATA_CHUNK * 2);
    (
        Link::attach(agent_stream, Side::Agent, Some(owner)).unwrap(),
        Link::attach(gateway_stream, Side::Gateway, None).unwrap(),
    )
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

#[tokio::test(flavor = "multi_thread")]
async fn the_collaborator_arms_cross_the_bridge_unchanged() {
    let owner = Owner::new(0, 1);
    let (agent, gateway) = links(owner.clone());

    // Incoming: the Agent admits a session authenticated as a collaborator.
    let remote = ReplicationEndpointSecret::generate().endpoint_id();
    let (_peer, mut admitted) = TransportSession::pair(
        collaborator_principal(remote),
        collaborator_principal(remote),
        protocol(),
        DATA_FRAME_CAPACITY,
    );
    admitted.path.kind = PathKind::Relay;
    agent.admit(admitted).unwrap();
    let received = tokio::time::timeout(WAIT, gateway.accepted())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(received.principal, collaborator_principal(remote));
    assert_eq!(received.protocol, protocol());
    assert_eq!(received.path.kind, PathKind::Relay);

    // Outgoing: the full address reaches the owner exactly as the Store gave it.
    let address = CollaboratorAddress {
        endpoint_id: remote,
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
    assert_eq!(opened.principal, collaborator_principal(remote));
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

#[tokio::test(flavor = "multi_thread")]
async fn a_link_that_never_registered_withdraws_nothing() {
    let owner = Owner::new(1, 0);
    let (agent, gateway) = links(owner.clone());
    agent.close();
    drop(gateway);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(owner.listens().is_empty());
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
    let (_peer, admitted) = TransportSession::pair(
        collaborator_principal(ReplicationEndpointSecret::generate().endpoint_id()),
        collaborator_principal(ReplicationEndpointSecret::generate().endpoint_id()),
        protocol(),
        DATA_FRAME_CAPACITY,
    );
    agent.admit(admitted).unwrap();
    assert!(
        tokio::time::timeout(WAIT, gateway.accepted())
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn closing_the_gateway_link_ends_a_pending_registration_wait() {
    let owner = Owner::new(0, 0);
    let (_agent, gateway) = links(owner);
    let waiting = gateway.listen_collaborators(1, true);
    gateway.close();
    assert_eq!(
        tokio::time::timeout(WAIT, waiting).await.unwrap(),
        Err(EdgeError::Closed)
    );
    assert_eq!(
        tokio::time::timeout(WAIT, gateway.listen_collaborators(1, true))
            .await
            .unwrap(),
        Err(EdgeError::Closed)
    );
}

/// The open half of the 32-slot trap: an open whose caller gave up leaves no
/// pending entry, and its late answer is reset rather than surfacing as an
/// incoming session.
#[tokio::test(flavor = "multi_thread")]
async fn an_abandoned_open_leaves_no_entry_and_its_late_answer_is_reset() {
    let owner = Owner::new(0, 0);
    let (agent, gateway) = links(owner.clone());
    let remote = ReplicationEndpointSecret::generate().endpoint_id();
    let target = NetworkTarget::Collaborator {
        address: CollaboratorAddress::new(remote),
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

    // The owner answers now. The answer reaches the gateway with no waiter.
    owner.answers.add_permits(1);
    eventually(|| !owner.held.lock().unwrap().is_empty()).await;
    let mut far = owner.held.lock().unwrap().pop().unwrap();
    assert!(matches!(
        tokio::time::timeout(WAIT, far.receive.recv())
            .await
            .unwrap(),
        Err(EdgeError::Reset(_))
    ));
    assert!(
        tokio::time::timeout(Duration::from_millis(100), gateway.accepted())
            .await
            .is_err(),
        "a late open answer must never be accepted as an incoming session"
    );
    eventually(|| {
        agent.core.routes.lock().unwrap().is_empty()
            && gateway.core.routes.lock().unwrap().is_empty()
    })
    .await;
    assert!(!gateway.is_closed() && !agent.is_closed());

    // And the next open is answered normally.
    owner.answers.add_permits(1);
    let opened = tokio::time::timeout(WAIT, gateway.open(target, protocol()))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(opened.principal, collaborator_principal(remote));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_registration_frame_in_the_wrong_direction_closes_like_any_bad_frame() {
    let owner = Owner::new(1, 0);
    let (agent, gateway) = links(owner);
    // The Agent never sends a listen request; one arriving at the gateway is a
    // broken peer, handled as the bridge handles any malformed frame.
    agent
        .core
        .control
        .try_send(WireFrame {
            kind: Kind::CollaboratorListen,
            session_id: 1,
            body: br#"{"sequence":1,"listening":true}"#.to_vec(),
        })
        .unwrap();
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
    assert!(Kind::parse(13).is_err());

    let (mut raw, gateway_stream) = tokio::io::duplex(DATA_CHUNK * 2);
    let gateway = Link::attach(gateway_stream, Side::Gateway, None).unwrap();
    let mut header = [0u8; HEADER_LEN];
    header[..4].copy_from_slice(&MAGIC);
    header[4] = WIRE_VERSION;
    header[5] = 13;
    raw.write_all(&header).await.unwrap();
    eventually(|| gateway.is_closed()).await;

    let metadata = OpenMetadata {
        principal: collaborator_principal(ReplicationEndpointSecret::generate().endpoint_id()),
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
fn listen_bodies_refuse_unknown_fields() {
    assert!(serde_json::from_slice::<ListenBody>(br#"{"sequence":1,"listening":true}"#).is_ok());
    assert!(
        serde_json::from_slice::<ListenBody>(br#"{"sequence":1,"listening":true,"owner":3}"#)
            .is_err()
    );
}
