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
    CollaboratorAddress, CollaboratorError, CollaboratorPort, EdgeCollaboratorPort,
};
use koru_network_edge::{
    ConnectionMetadata, EdgeError, NetworkEgress, NetworkIngress, NetworkTarget, ProtocolToken,
    TransportSession,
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
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), EdgeError>> + Send + 'static>>
    {
        match self.0.get() {
            Some(runtime) => Box::pin(runtime.listen_collaborators(owner, listening)),
            None => Box::pin(std::future::ready(Err(EdgeError::Closed))),
        }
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
