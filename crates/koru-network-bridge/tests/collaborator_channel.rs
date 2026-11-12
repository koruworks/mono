// SPDX-License-Identifier: MPL-2.0

//! The whole desktop path of the collaborator channel, in process: two
//! "people", each an Iroh runtime (the Agent's endpoint) behind a bridge
//! Link pair, with the Store's collaborator port on the gateway half. The
//! Agent half is composed the way `koru-agent`'s network composition does it:
//! the runtime's ingress is the Agent Link, and the Link's egress is the
//! runtime.

use std::sync::Arc;
use std::time::Duration;

use koru_network_bridge::wire::{Link, Side};
use koru_network_edge::collaborator::{
    CollaboratorAddress, CollaboratorError, CollaboratorPort, EdgeCollaboratorPort, MAX_FRAME_BYTES,
};
use koru_network_edge::{
    ConnectionMetadata, DevicePrincipal, EdgeError, NetworkEgress, NetworkIngress, NetworkTarget,
    PathKind, PathMetadata, ProtocolToken, TransportSession,
};
use koru_network_iroh::{IrohNetworkConfig, RuntimeHandle};

const WAIT: Duration = Duration::from_secs(10);

/// The Agent's ingress: whatever the runtime accepts goes over the Link.
struct AgentIngress(Link);

impl NetworkIngress for AgentIngress {
    fn admit(&self, session: TransportSession) -> Result<(), EdgeError> {
        self.0.admit(session).map_err(|_| EdgeError::Closed)
    }

    fn connected(&self, connection: ConnectionMetadata) -> Result<(), EdgeError> {
        NetworkIngress::connected(&self.0, connection)
    }
}

struct Person {
    runtime: RuntimeHandle,
    agent: Link,
    gateway: Link,
    port: EdgeCollaboratorPort,
    forwarder: tokio::task::JoinHandle<()>,
}

impl Person {
    async fn start() -> Self {
        let (agent_stream, gateway_stream) = tokio::io::duplex(256 * 1024);
        // The runtime's ingress is the Agent Link and the Agent Link's egress
        // is the runtime, so the Link is attached first with an egress that
        // reaches the runtime once it exists — `koru-agent` breaks the same
        // cycle with its current-bridge slot.
        let runtime_slot: Arc<std::sync::OnceLock<RuntimeHandle>> = Arc::default();
        let egress = Arc::new(LateEgress(Arc::clone(&runtime_slot)));
        let agent = Link::attach(agent_stream, Side::Agent, Some(egress)).unwrap();
        let runtime = RuntimeHandle::spawn_with_opaque_ingress(
            IrohNetworkConfig::isolated(),
            Arc::new(AgentIngress(agent.clone())),
        );
        let secret = koru_device::ReplicationEndpointSecret::generate();
        runtime.provision_endpoint(secret.secret_bytes());
        let _ = runtime_slot.set(runtime.clone());
        let gateway = Link::attach(gateway_stream, Side::Gateway, None).unwrap();
        let port = EdgeCollaboratorPort::new(Arc::new(gateway.clone()));
        // The gateway's forwarder, reduced to the one route this test needs:
        // the Store's session runtime sends collaborator principals here.
        let forwarded = gateway.clone();
        let deliver = port.clone();
        let forwarder = tokio::spawn(async move {
            while let Some(session) = forwarded.accepted().await {
                deliver.deliver(session);
            }
        });
        tokio::time::timeout(WAIT, async {
            while runtime.endpoint_addr().is_none() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        Self {
            runtime,
            agent,
            gateway,
            port,
            forwarder,
        }
    }

    fn address(&self) -> CollaboratorAddress {
        let addr = self.runtime.endpoint_addr().unwrap();
        CollaboratorAddress {
            endpoint_id: koru_device::ReplicationEndpointId::from_bytes(*addr.id.as_bytes()),
            relay_url: None,
            direct_addresses: addr.ip_addrs().copied().collect(),
        }
    }
}

struct LateEgress(Arc<std::sync::OnceLock<RuntimeHandle>>);

impl NetworkEgress for LateEgress {
    fn open(
        &self,
        target: NetworkTarget,
        protocol: ProtocolToken,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<TransportSession, EdgeError>> + Send + '_>,
    > {
        let runtime = self.0.get().cloned();
        Box::pin(async move {
            match runtime {
                Some(runtime) => runtime.open_product_session(target, protocol).await,
                None => Err(EdgeError::Closed),
            }
        })
    }

    fn listen_collaborators(
        &self,
        owner: u64,
        listening: bool,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u64, EdgeError>> + Send + 'static>>
    {
        match self.0.get() {
            Some(runtime) => Box::pin(runtime.listen_collaborators(owner, listening)),
            None => Box::pin(std::future::ready(Err(EdgeError::Closed))),
        }
    }

    fn collaborator_registration_ended(
        &self,
        owner: u64,
        token: u64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>> {
        match self.0.get() {
            Some(runtime) => Box::pin(runtime.collaborator_registration_ended(owner, token)),
            None => Box::pin(std::future::ready(())),
        }
    }
}

fn device_connection(connection_id: u64) -> ConnectionMetadata {
    ConnectionMetadata {
        connection_id,
        principal: DevicePrincipal {
            device_id: koru_device::DeviceId::new(),
            relationship_id: koru_device::RelationshipId::new(),
            endpoint_id: koru_device::ReplicationEndpointSecret::generate().endpoint_id(),
            authorization_revision: 1,
        }
        .into(),
        path: PathMetadata {
            kind: PathKind::Direct,
            outbound: false,
            selected_is_ip: true,
        },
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

/// Two Stores open a session to each other across both bridges and both
/// endpoints; each sees the other's true endpoint id. Closing B's bridge link
/// withdraws B's registration, ends the session, and B refuses again.
#[tokio::test(flavor = "multi_thread")]
async fn two_stores_talk_across_both_bridges_and_a_closed_link_withdraws() {
    let a = Person::start().await;
    let b = Person::start().await;

    // Off by default: no listener, so B's Agent offers nothing.
    assert!(!b.runtime.collaborators_listening());
    assert_eq!(
        a.port.open(b.address()).await.err(),
        Some(CollaboratorError::Unavailable)
    );

    let _a_listener = a.port.listen().await.unwrap();
    let mut b_listener = b.port.listen().await.unwrap();
    assert!(a.runtime.collaborators_listening() && b.runtime.collaborators_listening());

    let mut a_side = tokio::time::timeout(WAIT, a.port.open(b.address()))
        .await
        .unwrap()
        .expect("A's Store opens a session to B");
    let mut b_side = tokio::time::timeout(WAIT, b_listener.accept())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(a_side.remote_endpoint(), b.address().endpoint_id);
    assert_eq!(b_side.remote_endpoint(), a.address().endpoint_id);

    a_side.send_frame(b"claim").await.unwrap();
    assert_eq!(b_side.recv_frame().await.unwrap(), Some(b"claim".to_vec()));
    let large = vec![0x42; koru_network_edge::collaborator::MAX_FRAME_BYTES];
    b_side.send_frame(&large).await.unwrap();
    assert_eq!(a_side.recv_frame().await.unwrap(), Some(large));

    // Dropping a Store-side handle ends the other side.
    drop(b_side);
    assert!(
        tokio::time::timeout(WAIT, a_side.recv_frame())
            .await
            .unwrap()
            .is_err()
    );

    let mut a_side = a.port.open(b.address()).await.unwrap();
    let _b_side = b_listener.accept().await.unwrap();

    // B's gateway goes away: its Agent Link closes and withdraws.
    b.gateway.close();
    eventually(|| !b.runtime.collaborators_listening()).await;
    assert!(
        tokio::time::timeout(WAIT, a_side.recv_frame())
            .await
            .unwrap()
            .is_err()
    );
    assert_eq!(
        a.port.open(b.address()).await.err(),
        Some(CollaboratorError::Unavailable)
    );
    assert!(b.agent.is_closed());

    a.runtime.clear();
    b.runtime.clear();
    a.forwarder.abort();
    b.forwarder.abort();
}

/// Dropping the listener withdraws through the bridge: B's Agent stops
/// offering the protocol and A can no longer reach B.
#[tokio::test(flavor = "multi_thread")]
async fn dropping_the_listener_withdraws_through_the_bridge() {
    let a = Person::start().await;
    let b = Person::start().await;
    let _a_listener = a.port.listen().await.unwrap();
    let b_listener = b.port.listen().await.unwrap();
    let mut a_side = a.port.open(b.address()).await.unwrap();
    drop(b_listener);
    eventually(|| !b.runtime.collaborators_listening()).await;
    assert!(
        tokio::time::timeout(WAIT, a_side.recv_frame())
            .await
            .unwrap()
            .is_err()
    );
    assert_eq!(
        a.port.open(b.address()).await.err(),
        Some(CollaboratorError::Unavailable)
    );
    // Listening again works on the same Link.
    let _again = b.port.listen().await.unwrap();
    assert!(a.port.open(b.address()).await.is_ok());
    a.runtime.clear();
    b.runtime.clear();
    a.forwarder.abort();
    b.forwarder.abort();
}

/// F8: when the registration goes away underneath the Store — the Agent's
/// runtime cleared, or the bridge Link lost — the listener's `accept` ends
/// with `RegistrationLost`, so the Store can register again.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_registration_ends_accept_whatever_took_it() {
    let a = Person::start().await;
    let mut listener = a.port.listen().await.unwrap();
    a.runtime.clear();
    assert_eq!(
        tokio::time::timeout(WAIT, listener.accept())
            .await
            .expect("the Store was not told its registration ended")
            .err(),
        Some(CollaboratorError::RegistrationLost)
    );
    drop(listener);

    let b = Person::start().await;
    let mut listener = b.port.listen().await.unwrap();
    b.gateway.close();
    assert_eq!(
        tokio::time::timeout(WAIT, listener.accept())
            .await
            .expect("a lost Link did not end the listener")
            .err(),
        Some(CollaboratorError::RegistrationLost)
    );
    b.runtime.clear();
    a.forwarder.abort();
    b.forwarder.abort();
}

/// F1 (review attack, renamed): the gateway's single bridge reader used to
/// await each Data frame into its session's channel, so a collaborator session
/// the Store had not taken from its listener queue yet stalled every other
/// family on the Link. Under credit it holds nothing shared: own-device
/// connection events still arrive.
#[tokio::test(flavor = "multi_thread")]
async fn an_unread_collaborator_session_does_not_stall_the_link() {
    let a = Person::start().await;
    let b = Person::start().await;
    let _a_listener = a.port.listen().await.unwrap();
    let b_listener = b.port.listen().await.unwrap();

    // Baseline: the event lane works.
    NetworkIngress::connected(&b.agent, device_connection(1)).unwrap();
    tokio::time::timeout(WAIT, b.gateway.connection_event())
        .await
        .expect("baseline connection event")
        .unwrap();

    let a_side = a.port.open(b.address()).await.unwrap();
    // "Stranger" A floods maximum frames; B's Store has not accepted yet.
    let flood = tokio::spawn(async move {
        let frame = vec![0x41; MAX_FRAME_BYTES];
        let mut sent = 0usize;
        while let Ok(Ok(())) =
            tokio::time::timeout(Duration::from_secs(3), a_side.send_frame(&frame)).await
        {
            sent += 1;
        }
        (sent, a_side)
    });
    tokio::time::sleep(Duration::from_secs(4)).await;

    // An own-device connection event on B's Link.
    let queued = NetworkIngress::connected(&b.agent, device_connection(2)).is_ok();
    let event = tokio::time::timeout(Duration::from_secs(5), b.gateway.connection_event()).await;
    let stalled = event.is_err();
    let (sent, _a_side) = flood.await.unwrap();
    eprintln!("link stall: frames_sent={sent} event_queued={queued} stalled={stalled}");
    assert!(
        !stalled,
        "one unread collaborator session stalled every other family on B's bridge Link"
    );
    assert!(
        sent < 64,
        "the flood met no backpressure: {sent} frames of 64 KiB taken for an unread session"
    );
    drop(b_listener);
    a.runtime.clear();
    b.runtime.clear();
    a.forwarder.abort();
    b.forwarder.abort();
}

/// F1, the other direction: a Store writing to a remote that does not read
/// holds neither its own Agent's bridge reader nor the remote's. A second
/// session opens and works while the first is stalled, and the slow reader,
/// once it reads, gets everything.
#[tokio::test(flavor = "multi_thread")]
async fn a_store_writing_to_a_remote_that_does_not_read_does_not_stall_either_link() {
    let a = Person::start().await;
    let b = Person::start().await;
    let _a_listener = a.port.listen().await.unwrap();
    let mut b_listener = b.port.listen().await.unwrap();

    let writer = a.port.open(b.address()).await.unwrap();
    let mut slow = tokio::time::timeout(WAIT, b_listener.accept())
        .await
        .unwrap()
        .unwrap();
    slow.admit().await.unwrap();
    let frame = vec![0x42; MAX_FRAME_BYTES];
    let mut sent = 0usize;
    while let Ok(Ok(())) =
        tokio::time::timeout(Duration::from_secs(2), writer.send_frame(&frame)).await
    {
        sent += 1;
        assert!(sent < 128, "the writer met no backpressure");
    }

    // A's Agent reader serves another open; B's gateway reader delivers it.
    let mut second = tokio::time::timeout(WAIT, a.port.open(b.address()))
        .await
        .expect("a stalled session held A's Agent reader")
        .unwrap();
    let mut second_at_b = tokio::time::timeout(WAIT, b_listener.accept())
        .await
        .expect("a stalled session held B's gateway reader")
        .unwrap();
    second.send_frame(b"through").await.unwrap();
    assert_eq!(
        second_at_b.recv_frame().await.unwrap(),
        Some(b"through".to_vec())
    );
    second_at_b.send_frame(b"back").await.unwrap();
    assert_eq!(second.recv_frame().await.unwrap(), Some(b"back".to_vec()));

    // The slow reader loses nothing.
    for _ in 0..sent {
        assert_eq!(
            tokio::time::timeout(WAIT, slow.recv_frame())
                .await
                .unwrap()
                .unwrap(),
            Some(frame.clone())
        );
    }
    a.runtime.clear();
    b.runtime.clear();
    a.forwarder.abort();
    b.forwarder.abort();
}
