// SPDX-License-Identifier: MPL-2.0

//! Agent-owned device network and the private opaque gateway bridge.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use koru_network_edge::{
    ConnectionMetadata, EdgeError, NetworkEgress, NetworkIngress, NetworkTarget, ProtocolToken,
    TransportSession,
};

use crate::Paths;
pub(crate) mod creation;
pub(crate) mod signer;

static NETWORK: std::sync::OnceLock<AgentNetwork> = std::sync::OnceLock::new();

#[derive(Clone)]
pub struct AgentNetwork {
    runtime: koru_network_iroh::RuntimeHandle,
    /// The device network's own Tokio runtime, for the one caller that
    /// must block on a network future from a plain thread: the Cloud host
    /// dialing a worker from the coordinator's worker thread.
    tokio: tokio::runtime::Handle,
    authority: Arc<Mutex<Option<koru_network_bridge::BridgeAuthority>>>,
    active: Arc<RwLock<Option<koru_network_bridge::wire::Link>>>,
    /// The machine's relay preference as this process last applied it —
    /// a cached answer, so asking never reads a disk.
    relay_enabled: Arc<AtomicBool>,
    /// Where the shared preference persists; `None` only when the machine
    /// has no local data directory at all.
    preference_path: Option<std::path::PathBuf>,
}

impl AgentNetwork {
    pub fn start(
        paths: &Paths,
        endpoint_secret: [u8; 32],
        creation: Option<Arc<koru_network_bridge::wire::creation::IssuerHandle>>,
        signer: Option<Arc<koru_network_bridge::wire::signer::SignerHandle>>,
        published: Option<signer::Published>,
    ) -> Result<Self, String> {
        // The startup read (decision №7): the shared machine-local value —
        // redirected under an explicit `--root` — or the default when it was
        // never written. This is where another channel's saved switch takes
        // effect for this one: on its next start.
        let preference_path = koru_relay_preference::preference_path(paths.explicit_root());
        let relay_enabled = preference_path
            .as_ref()
            .map(|path| {
                koru_relay_preference::load(&koru_relay_preference::FileStorage::new(path.clone()))
                    .relay_enabled
            })
            .unwrap_or_else(|| koru_relay_preference::RelayPreference::default().relay_enabled);
        let endpoint = koru_ipc::Endpoint::for_service_root(
            koru_ipc::AGENT_GATEWAY_BRIDGE,
            crate::segment(),
            &paths.store_dir(),
        )
        .map_err(|error| error.to_string())?;
        let authority = Arc::new(Mutex::new(None));
        let active = Arc::new(RwLock::new(None));
        let ingress = Arc::new(CurrentBridge {
            active: Arc::clone(&active),
        });
        let (ready, waiting) = std::sync::mpsc::sync_channel(1);
        let listener_authority = Arc::clone(&authority);
        let listener_active = Arc::clone(&active);
        std::thread::Builder::new()
            .name("koru-agent device network".into())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(error) => {
                        let _ = ready.send(Err(error.to_string()));
                        return;
                    }
                };
                let _entered = runtime.enter();
                let listener = match koru_ipc::AsyncListener::bind(endpoint) {
                    Ok(listener) => listener,
                    Err(error) => {
                        let _ = ready.send(Err(error.to_string()));
                        return;
                    }
                };
                let edge = koru_network_iroh::RuntimeHandle::spawn_with_opaque_ingress(
                    network_config(relay_enabled),
                    ingress,
                );
                // A collaborator address naming this machine is for two
                // roots on one machine, a development setup: internal builds
                // allow it, published ones refuse it. "Internal" is decided
                // at compile time by `KORU_RELEASE_CHANNEL` (koru-channel's
                // `build_info`): "internal" or "dev" — or the variable unset,
                // as in every local cargo build — allow loopback; "nightly",
                // "beta" and anything else refuse it. A release build that
                // forgot to set it would therefore allow loopback.
                edge.set_collaborator_loopback(
                    koru_channel::ReleaseChannel::this_build_is_internal(),
                );
                edge.provision_endpoint(endpoint_secret);
                let _ = ready.send(Ok((edge.clone(), runtime.handle().clone())));
                let egress: Arc<dyn NetworkEgress> = Arc::new(IrohEgress(edge));
                runtime.block_on(async move {
                    serve_bridge(
                        listener,
                        listener_authority,
                        listener_active,
                        egress,
                        creation,
                        signer,
                        published,
                    )
                    .await;
                });
            })
            .map_err(|error| error.to_string())?;
        let (runtime, tokio) = waiting
            .recv_timeout(std::time::Duration::from_secs(30))
            .map_err(|_| "device network did not start within 30 seconds".to_owned())??;
        Ok(Self {
            runtime,
            tokio,
            authority,
            active,
            relay_enabled: Arc::new(AtomicBool::new(relay_enabled)),
            preference_path,
        })
    }

    pub fn install(self) -> Result<&'static Self, String> {
        NETWORK
            .set(self)
            .map_err(|_| "device network was already installed".to_owned())?;
        Ok(NETWORK.get().expect("network installed"))
    }

    pub fn runtime(&self) -> &koru_network_iroh::RuntimeHandle {
        &self.runtime
    }

    /// The network runtime's Tokio handle. Block on it only from a thread
    /// that is not itself one of its workers.
    pub fn tokio(&self) -> &tokio::runtime::Handle {
        &self.tokio
    }

    /// The relay preference as this process last applied it. A cached field,
    /// never a disk read — this is what a menu shows.
    pub fn relay_enabled(&self) -> bool {
        self.relay_enabled.load(Ordering::Relaxed)
    }

    /// Switch relays on or off, live (decisions №6/№7).
    ///
    /// This channel applies the change to its own runtime immediately — a
    /// command send, nothing the caller waits on; the endpoint rebinds with
    /// the same identity and desired peers reconnect. The shared preference
    /// file is written on its own thread, because the caller may be a thread
    /// that answers a person and such a thread never waits on a disk. Other
    /// installed channels read the saved value on their next start; there is
    /// no live cross-channel propagation in v1.
    pub fn set_relay_enabled(&self, enabled: bool) {
        self.relay_enabled.store(enabled, Ordering::Relaxed);
        self.runtime.replace_relay_provider(relay_provider(enabled));
        let Some(path) = self.preference_path.clone() else {
            tracing::warn!(
                "no local data directory: the relay switch applies to this run only and cannot persist"
            );
            return;
        };
        let spawned = std::thread::Builder::new()
            .name("koru-agent relay preference".into())
            .spawn(move || {
                let storage = koru_relay_preference::FileStorage::new(path);
                let preference = koru_relay_preference::RelayPreference {
                    relay_enabled: enabled,
                };
                if let Err(error) = koru_relay_preference::save(&storage, preference) {
                    // Unconditional: a preference that did not persist is
                    // news — this run behaves as asked, the next start will
                    // not.
                    tracing::warn!(%error, "the relay preference could not be persisted");
                }
            });
        if let Err(error) = spawned {
            tracing::warn!(%error, "the relay preference writer thread could not start");
        }
    }

    pub fn expect_gateway(&self, bootstrap: &koru_network_bridge::LaunchBootstrap) {
        // Registration and replacement share this order: authority then active.
        // Retire the old attempt before a new launch can register.
        let mut authority = self
            .authority
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut active = self
            .active
            .write()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(old) = active.take() {
            old.close();
        }
        *authority = Some(koru_network_bridge::BridgeAuthority::new(bootstrap));
    }

    /// True only after a gateway bridge was installed and subsequently died.
    /// `None` is the normal pre-registration state and must not trigger a
    /// supervisor restart loop while the gateway is still starting.
    pub fn bridge_lost(&self) -> bool {
        self.active
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .is_some_and(koru_network_bridge::wire::Link::is_closed)
    }
}

pub fn current() -> Option<&'static AgentNetwork> {
    NETWORK.get()
}

struct CurrentBridge {
    active: Arc<RwLock<Option<koru_network_bridge::wire::Link>>>,
}

impl CurrentBridge {
    fn link(&self) -> Result<koru_network_bridge::wire::Link, EdgeError> {
        self.active
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .filter(|link| !link.is_closed())
            .ok_or(EdgeError::Closed)
    }
}

impl NetworkIngress for CurrentBridge {
    fn admit(&self, session: TransportSession) -> Result<(), EdgeError> {
        self.link()?.admit(session).map_err(|_| EdgeError::Closed)
    }

    fn connected(&self, connection: ConnectionMetadata) -> Result<(), EdgeError> {
        NetworkIngress::connected(&self.link()?, connection)
    }

    fn disconnected(&self, connection_id: u64) {
        if let Ok(link) = self.link() {
            NetworkIngress::disconnected(&link, connection_id);
        }
    }
}

#[derive(Clone)]
struct IrohEgress(koru_network_iroh::RuntimeHandle);

impl NetworkEgress for IrohEgress {
    fn collaborator_local_address(
        &self,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<koru_network_edge::CollaboratorAddress, EdgeError>,
                > + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            let address = self.0.endpoint_addr().ok_or(EdgeError::Closed)?;
            let result = koru_network_edge::CollaboratorAddress {
                endpoint_id: koru_device::ReplicationEndpointId::from_bytes(*address.id.as_bytes()),
                relay_url: address.relay_urls().next().map(ToString::to_string),
                direct_addresses: address
                    .ip_addrs()
                    .take(koru_network_edge::collaborator::MAX_DIRECT_ADDRESSES)
                    .copied()
                    .collect(),
            };
            result.validate().map_err(|_| EdgeError::Closed)?;
            Ok(result)
        })
    }
    fn open(
        &self,
        target: NetworkTarget,
        protocol: ProtocolToken,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<TransportSession, EdgeError>> + Send + '_>,
    > {
        Box::pin(self.0.open_product_session(target, protocol))
    }

    /// The Store's collaborator registration, as the bridge Link forwards it
    /// with its own identity as `owner`: the runtime puts the collaborator
    /// ALPN on the endpoint while it holds one and ends every collaborator
    /// session when the Link withdraws or closes. Nothing in the Agent asks on
    /// its own.
    fn listen_collaborators(
        &self,
        owner: u64,
        listening: bool,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u64, EdgeError>> + Send + 'static>>
    {
        Box::pin(self.0.listen_collaborators(owner, listening))
    }

    /// So the Link can tell the Store when the runtime let a registration go
    /// on its own (cleared, a released grace expiring).
    fn collaborator_registration_ended(
        &self,
        owner: u64,
        token: u64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>> {
        Box::pin(self.0.collaborator_registration_ended(owner, token))
    }

    /// The Store's known collaborators, as the bridge Link forwards them for
    /// its own registration.
    fn set_known_collaborators(
        &self,
        owner: u64,
        sequence: u64,
        endpoints: Vec<koru_device::ReplicationEndpointId>,
    ) {
        self.0.set_known_collaborators(owner, sequence, endpoints);
    }
}

async fn serve_bridge(
    listener: koru_ipc::AsyncListener,
    authority: Arc<Mutex<Option<koru_network_bridge::BridgeAuthority>>>,
    active: Arc<RwLock<Option<koru_network_bridge::wire::Link>>>,
    egress: Arc<dyn NetworkEgress>,
    creation: Option<Arc<koru_network_bridge::wire::creation::IssuerHandle>>,
    signer: Option<Arc<koru_network_bridge::wire::signer::SignerHandle>>,
    published: Option<signer::Published>,
) {
    loop {
        let Ok(mut stream) = listener.accept().await else {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            continue;
        };
        if !koru_ipc::same_user(&stream) {
            continue;
        }
        let Ok(Ok((version, registration))) = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            koru_network_bridge::wire::read_registration::<koru_network_bridge::wire::Registration>(
                &mut stream,
            ),
        )
        .await
        else {
            continue;
        };
        let mut stream = Some(stream);
        {
            // Registration, replacement and installation share this order.
            // Attaching is synchronous; its writer owns the Accepted preamble.
            // No frame write or other await holds either of these guards.
            let mut expected = authority.lock().unwrap_or_else(|error| error.into_inner());
            let accepted = version == koru_network_bridge::wire::WIRE_VERSION
                && expected.as_mut().is_some_and(|authority| {
                    authority
                        .register(&registration.identity, &registration.capability)
                        .is_ok()
                });
            if accepted {
                let mut installed = active.write().unwrap_or_else(|error| error.into_inner());
                match attach_registered(
                    stream.take().expect("owned handshake"),
                    Arc::clone(&egress),
                    creation.clone(),
                    signer.clone(),
                    published.as_ref(),
                ) {
                    Ok(link) => {
                        if let Some(old) = installed.replace(link) {
                            old.close();
                        }
                    }
                    Err(error) => koru_ipc::ipc_debug!("gateway bridge: {error}"),
                }
            }
        }
        if let Some(mut stream) = stream {
            let refusal = koru_network_bridge::wire::RegistrationReply::Refused(
                "launch capability or identity mismatch".into(),
            );
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(10),
                koru_network_bridge::wire::write_registration(
                    &mut stream,
                    koru_network_bridge::wire::WIRE_VERSION,
                    &refusal,
                ),
            )
            .await;
        }
    }
}

/// Attach a gateway whose registration was accepted. A new Link is a new
/// Store, which has acknowledged no binding list: the signer serves it none
/// from the last one, and no list a control session begun before this point
/// acknowledged, until a session begun after it has its own list applied
/// (`signer::Published::link_registered`). The generation moves before the
/// Link writes its Accepted preamble, so a gateway is never serving — and
/// `gateway_host::ensure` never returns for it — before this ran.
pub(crate) fn attach_registered<S>(
    stream: S,
    egress: Arc<dyn NetworkEgress>,
    creation: Option<Arc<koru_network_bridge::wire::creation::IssuerHandle>>,
    signer: Option<Arc<koru_network_bridge::wire::signer::SignerHandle>>,
    published: Option<&signer::Published>,
) -> Result<koru_network_bridge::wire::Link, String>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    if let Some(published) = published {
        published.link_registered();
    }
    koru_network_bridge::wire::Link::attach_registered_agent(stream, egress, creation, signer)
}

/// This host's startup configuration through the one shared helper
/// (Plan 5.2): isolated mode, the `KORU_IROH_RELAYS` override, the compiled
/// Koru relay list for this build's channel, and the Relay-Off precedence
/// all live in `koru-network-iroh`. The agent contributes only what is its
/// own: the relay preference it read, and which build it is.
fn network_config(relay_enabled: bool) -> koru_network_iroh::IrohNetworkConfig {
    koru_network_iroh::host_network_config(relay_enabled, channel_kind())
}

/// The same resolution for the live switch, so a mid-session change lands on
/// exactly the configuration a restart would.
fn relay_provider(relay_enabled: bool) -> koru_network_iroh::RelayProviderConfig {
    koru_network_iroh::host_relay_provider(relay_enabled, channel_kind())
}

/// Which compiled relay list this build ships (decision №5): internal builds
/// dial `dev1.relay.koru.do`, published ones `use1-1.relay.koru.do`. The
/// channel answer is this host's domain knowledge; the mapping to a hostname
/// is the helper's.
fn channel_kind() -> koru_network_iroh::RelayChannelKind {
    koru_network_iroh::RelayChannelKind::for_internal_build(
        koru_channel::ReleaseChannel::this_build_is_internal(),
    )
}

/// **The Agent's half of the private bridge, for this package's own process
/// suites.** Off in every product build.
///
/// A suite that spawns `koru-agent --worker gateway` has to stand in for the
/// Agent that would have launched it, and a supervised gateway asks that Agent
/// for every workspace's creation seal. These are the two pieces a real Agent
/// serves that with — the identity journal's issuer and the accept loop that
/// attaches each registered gateway to it — named here so the stand-in runs
/// them rather than a second copy of the protocol. Nothing else of the device
/// network (iroh, relays, the install) comes with them.
#[cfg(feature = "test-support")]
pub mod test_support {
    use std::sync::{Arc, Mutex, RwLock};

    use koru_network_edge::NetworkEgress;

    use crate::Paths;

    /// The creation issuer a real Agent opens at startup, over the identity
    /// journal under `paths` and the device signing key that journal names.
    pub fn creation_issuer(
        paths: &Paths,
        key: koru_device::DeviceSigningKey,
    ) -> koru_store_core::Result<Arc<koru_network_bridge::wire::creation::IssuerHandle>> {
        super::creation::open(paths, key)
    }

    /// The Agent's bridge accept loop: admit each registration through
    /// `authority`, attach it to `creation`, and retire the link it replaces.
    /// It never returns; stop it by dropping the runtime it runs on.
    pub async fn serve_bridge(
        listener: koru_ipc::AsyncListener,
        authority: Arc<Mutex<Option<koru_network_bridge::BridgeAuthority>>>,
        active: Arc<RwLock<Option<koru_network_bridge::wire::Link>>>,
        egress: Arc<dyn NetworkEgress>,
        creation: Option<Arc<koru_network_bridge::wire::creation::IssuerHandle>>,
    ) {
        // The membership-record signer is not part of this stand-in: the
        // process suites sign nothing.
        super::serve_bridge(listener, authority, active, egress, creation, None, None).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Row 1 of decision №8 through this host's own wiring: Off disables
    /// every relay whatever the environment says, which is also what makes
    /// this assertion immune to `KORU_IROH_RELAYS`/`KORU_IROH_ISOLATED`
    /// being set on the machine running it. The remaining rows are the
    /// resolver's table-driven suite in `koru-network-iroh`.
    #[test]
    fn relay_off_disables_the_provider_whatever_the_environment_says() {
        assert_eq!(
            network_config(false).relay_provider,
            koru_network_iroh::RelayProviderConfig::Disabled
        );
        assert_eq!(
            relay_provider(false),
            koru_network_iroh::RelayProviderConfig::Disabled
        );
    }

    /// Pure path resolution: an explicit `--root` redirects the preference
    /// with the agent's other rooted files, and nothing is created.
    #[test]
    fn an_explicit_root_redirects_the_relay_preference() {
        let paths = Paths::for_root(std::path::PathBuf::from("X:/never-created"));
        assert_eq!(
            koru_relay_preference::preference_path(paths.explicit_root()),
            Some(
                std::path::Path::new("X:/never-created")
                    .join("agent")
                    .join(koru_relay_preference::PREFERENCE_FILE)
            )
        );
    }
}
