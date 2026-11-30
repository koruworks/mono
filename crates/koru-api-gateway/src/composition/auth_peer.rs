// SPDX-License-Identifier: MPL-2.0

//! Auth's membership session, hosted by the gateway (identity-access P17).
//!
//! The session itself is `koru_auth_server::peer`; it names no transport.
//! This is where it meets this host's: sessions from the collaborator
//! channel's auth route ([`super::collaborators::AUTH`]), dials on the same
//! route, and the device signer over the Agent Link (bridge kinds 16/17, as
//! the Store's signer). Because the gateway holds all three and not the
//! Store worker, membership changes made on other members' devices reach
//! auth whether or not the Store worker is running.
//!
//! Which workspaces are held offline comes from the Store while it runs
//! (its per-workspace "Working offline" switch); it is empty otherwise.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use koru_auth_server::RootAuth;
use koru_auth_server::core::WorkspaceId;
use koru_auth_server::peer::runtime::{self, Dialer, Host, Pace};
use koru_auth_server::peer::{BoxFuture, Config, Context, FrameSender, ProofSigner, Transport};
use koru_device::ReplicationEndpointId;
use koru_network_bridge::wire::Link;
use koru_network_bridge::wire::signer::Purpose;
use koru_network_edge::CollaboratorAddress;
use koru_network_edge::collaborator::{
    CollaboratorPort, CollaboratorSender, CollaboratorSession, RouterPort,
};
use tokio::sync::{mpsc, watch};

/// How long to wait before listening on the auth route again after the
/// channel refused or lost the registration.
const RELISTEN: Duration = Duration::from_secs(5);

/// One collaborator session as the membership session's transport.
struct Session {
    inner: CollaboratorSession,
    sender: Arc<Sending>,
}

struct Sending(CollaboratorSender);

impl FrameSender for Sending {
    fn send(&self, frame: Vec<u8>) -> BoxFuture<'_, bool> {
        Box::pin(async move {
            match self.0.reserve_frame(&frame).await {
                Ok(publication) => publication.publish().is_ok(),
                Err(_) => false,
            }
        })
    }
}

impl Session {
    fn new(inner: CollaboratorSession) -> Self {
        let sender = Arc::new(Sending(inner.frame_sender()));
        Self { inner, sender }
    }
}

impl Transport for Session {
    fn remote_endpoint(&self) -> [u8; 32] {
        *self.inner.remote_endpoint().as_bytes()
    }
    fn sender(&self) -> Arc<dyn FrameSender> {
        self.sender.clone()
    }
    fn recv(&mut self) -> BoxFuture<'_, Option<Vec<u8>>> {
        Box::pin(async move { self.inner.recv_frame().await.ok().flatten() })
    }
    fn admit(&self) -> BoxFuture<'_, bool> {
        Box::pin(async move { self.inner.admit().await.is_ok() })
    }
    fn cancel(&self) {
        self.inner.cancel();
    }
    fn finish(&self) {
        self.inner.finish();
    }
}

/// Dials on the auth route.
struct Dial(RouterPort);

impl Dialer for Dial {
    fn open(&self, endpoint: [u8; 32]) -> BoxFuture<'_, Option<Box<dyn Transport>>> {
        Box::pin(async move {
            let address = CollaboratorAddress::new(ReplicationEndpointId::from_bytes(endpoint));
            let session = self.0.open(address).await.ok()?;
            Some(Box::new(Session::new(session)) as Box<dyn Transport>)
        })
    }
    fn set_known(&self, endpoints: Vec<[u8; 32]>) {
        let _ = self.0.set_known_endpoints(
            endpoints
                .into_iter()
                .map(ReplicationEndpointId::from_bytes)
                .collect(),
        );
    }
}

/// The device signer over the Agent Link, for the member proof only.
struct Signer(Link);

impl ProofSigner for Signer {
    fn sign(&self, context: &Context) -> BoxFuture<'_, Option<[u8; 64]>> {
        let message = context.message().ok();
        let actor = context.actor.clone();
        Box::pin(async move {
            self.0
                .sign_record(Purpose::MemberReadProof, &actor, &message?)
                .await
                .ok()
        })
    }
}

/// Listen on the auth route for as long as this runs, handing each session
/// to the membership runtime; listen again whenever the registration is
/// refused or lost.
async fn listen(port: RouterPort, incoming: mpsc::Sender<Box<dyn Transport>>) {
    loop {
        if let Ok(mut listener) = port.listen().await {
            while let Ok(session) = listener.accept().await {
                // A full queue drops the session, which resets it.
                let _ = incoming.try_send(Box::new(Session::new(session)));
            }
        }
        tokio::time::sleep(RELISTEN).await;
    }
}

/// Auth's membership sessions on this root, for as long as the returned
/// future runs. In a published build there is nothing to run (Q46).
pub(crate) async fn serve(
    auth: Arc<RootAuth>,
    port: RouterPort,
    link: Link,
    offline: watch::Receiver<Arc<BTreeSet<WorkspaceId>>>,
) {
    let config = Config::default();
    if !config.internal {
        return;
    }
    let (incoming, receiving) = mpsc::channel(runtime::INCOMING * 2);
    let (_stop, stopped) = watch::channel(false);
    let host = Host {
        dialer: Arc::new(Dial(port.clone())),
        signer: Arc::new(Signer(link)),
        offline,
        incoming: receiving,
        config,
        pace: Pace::default(),
    };
    tokio::join!(listen(port, incoming), runtime::run(auth, host, stopped));
}
