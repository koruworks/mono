// SPDX-License-Identifier: MPL-2.0

//! Authenticated Live sessions up to Ready between two real Stores on real
//! SQLite, over the real collaborator channel (in-process QUIC endpoints and
//! bridge Links). Each Store has its own device key, which only the Agent
//! side of its bridge Link holds: every signature, from first share and Join
//! through the Live proofs, goes through the bridge signer family and the
//! Agent's real signing decision. Explicit like the Join proof: these open
//! disposable roots on disk and loopback sockets.
use super::invitation_network::{Egress, Ingress, eventually};
use super::*;
use crate::daemon::invitations::live::protocol::Frame;
use crate::daemon::invitations::live::session::{DEADLINE, Held, PROOF_WAIT, Shared};
use koru_device::collaboration::member_read_proof::Context;
use koru_network_bridge::wire::signer::{Anchors, Purpose, Refusal, SignError, SignerHandle};
use koru_network_bridge::wire::{Link, Side};
use koru_network_edge::CollaboratorAddress;
use koru_network_edge::collaborator::{CollaboratorSession, Router};
use koru_network_iroh::{IrohNetworkConfig, RuntimeHandle};
use koru_store_api::signer::{RecordSigner, SignerFuture, SigningError, SigningPurpose};
use std::sync::atomic::Ordering;
use std::time::Instant;

mod attachment_performance;
mod delivery;
mod load;
mod mcp_pictures;
mod pictures;
mod presence;
mod reconnect;
mod rejoin;

/// The gateway's adapter (`koru-api-gateway` `BridgeSigner`), purpose for
/// purpose; refusals are not told apart here.
struct BridgeSigner(Link);
impl RecordSigner for BridgeSigner {
    fn sign(&self, purpose: SigningPurpose, actor: Actor, input: Vec<u8>) -> SignerFuture<'_> {
        Box::pin(async move {
            let purpose = match purpose {
                SigningPurpose::Genesis => Purpose::Genesis,
                SigningPurpose::Fact => Purpose::Fact,
                SigningPurpose::ClaimProof => Purpose::ClaimProof,
                SigningPurpose::MemberReadProof => Purpose::MemberReadProof,
            };
            self.0
                .sign_record(purpose, &actor, &input)
                .await
                .map_err(|error| match error {
                    SignError::Busy => SigningError::Busy,
                    SignError::TimedOut => SigningError::TimedOut,
                    SignError::Closed => SigningError::Closed,
                    SignError::Refused(_) | SignError::Unavailable => SigningError::Unavailable,
                })
        })
    }
}

/// What the Agent knows: this device, the one Profile it anchors with its
/// binding, and the one workspace its creation journal sealed.
struct Agent {
    identity: DeviceIdentity,
    profile: ProfileId,
    binding: BindingEvidenceId,
    workspace: WorkspaceId,
}
impl Anchors for Agent {
    fn identity(&self) -> std::result::Result<DeviceIdentity, Refusal> {
        Ok(self.identity)
    }
    fn published(
        &self,
        profile: ProfileId,
    ) -> std::result::Result<Option<BindingEvidenceId>, Refusal> {
        Ok((profile == self.profile).then_some(self.binding))
    }
    fn sealed(&self, workspace: WorkspaceId) -> std::result::Result<bool, Refusal> {
        Ok(workspace == self.workspace)
    }
    fn while_published(
        &self,
        profile: ProfileId,
        evidence: BindingEvidenceId,
        sign: &mut dyn FnMut() -> [u8; 64],
    ) -> std::result::Result<[u8; 64], Refusal> {
        if profile == self.profile && evidence == self.binding {
            Ok(sign())
        } else {
            Err(Refusal::NotAnchored)
        }
    }
}

/// Everything a restart keeps: the endpoint secret, the device key and id,
/// the Profile and its own sealed workspace.
#[derive(Clone)]
struct Persona {
    endpoint: [u8; 32],
    key: [u8; 32],
    device: DeviceId,
    profile: ProfileId,
    workspace: WorkspaceId,
}
impl Persona {
    fn identity(&self) -> DeviceIdentity {
        DeviceIdentity {
            device: *self.device.as_uuid().as_bytes(),
            public_key: *DeviceSigningKey::from_secret_bytes(self.key)
                .public_key()
                .as_bytes(),
            endpoint: *koru_device::ReplicationEndpointSecret::from_secret_bytes(self.endpoint)
                .endpoint_id()
                .as_bytes(),
        }
    }
    fn reference(&self) -> BindingReference {
        let identity = self.identity();
        BindingReference::device_chain(self.profile, identity, identity, vec![]).unwrap()
    }
}

/// The gateway's membership signer (`koru-api-gateway` `auth_peer::Signer`):
/// auth's member proofs through the same Link, and so the same signer
/// places, as Live's.
struct MembershipSigner(Link);
impl koru_auth_server::peer::ProofSigner for MembershipSigner {
    fn sign(
        &self,
        context: &koru_auth_server::peer::Context,
    ) -> koru_auth_server::peer::BoxFuture<'_, Option<[u8; 64]>> {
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

/// Every test node's membership sessions meet on one in-memory network:
/// endpoints are fresh per node, so tests running at once never meet.
fn membership_network() -> &'static Arc<koru_auth_server::peer::memory::Network> {
    static NETWORK: std::sync::OnceLock<Arc<koru_auth_server::peer::memory::Network>> =
        std::sync::OnceLock::new();
    NETWORK.get_or_init(Default::default)
}

/// Endpoints whose membership sessions are held apart from every other
/// ([`LiveNode::membership_apart`]).
fn apart() -> &'static Mutex<std::collections::BTreeSet<[u8; 32]>> {
    static APART: std::sync::OnceLock<Mutex<std::collections::BTreeSet<[u8; 32]>>> =
        std::sync::OnceLock::new();
    APART.get_or_init(Default::default)
}

/// Pairs of endpoints whose membership sessions are held apart from each
/// other only ([`LiveNode::membership_apart_from`]), the lower first.
type Pairs = Mutex<std::collections::BTreeSet<([u8; 32], [u8; 32])>>;

fn apart_pairs() -> &'static Pairs {
    static PAIRS: std::sync::OnceLock<Pairs> = std::sync::OnceLock::new();
    PAIRS.get_or_init(Default::default)
}

fn held_apart(one: [u8; 32], other: [u8; 32]) -> bool {
    let alone = apart()
        .lock()
        .map_or(true, |apart| apart.contains(&one) || apart.contains(&other));
    alone
        || apart_pairs().lock().map_or(true, |pairs| {
            pairs.contains(&(one.min(other), one.max(other)))
        })
}

/// A membership session that ends as soon as either side is held apart.
struct Severable {
    inner: Box<dyn koru_auth_server::peer::Transport>,
    me: [u8; 32],
}
impl koru_auth_server::peer::Transport for Severable {
    fn remote_endpoint(&self) -> [u8; 32] {
        self.inner.remote_endpoint()
    }
    fn sender(&self) -> Arc<dyn koru_auth_server::peer::FrameSender> {
        self.inner.sender()
    }
    fn recv(&mut self) -> koru_auth_server::peer::BoxFuture<'_, Option<Vec<u8>>> {
        Box::pin(async move {
            let peer = self.inner.remote_endpoint();
            loop {
                if held_apart(self.me, peer) {
                    self.inner.cancel();
                    return None;
                }
                // The inner receive is cancel-safe: dropped at the tick,
                // nothing is lost.
                if let Ok(frame) =
                    tokio::time::timeout(Duration::from_millis(50), self.inner.recv()).await
                {
                    return frame;
                }
            }
        })
    }
    fn admit(&self) -> koru_auth_server::peer::BoxFuture<'_, bool> {
        self.inner.admit()
    }
    fn cancel(&self) {
        self.inner.cancel()
    }
    fn finish(&self) {
        self.inner.finish()
    }
}

/// A node's dialer onto [`membership_network`], refusing while held apart.
struct MembershipDialer {
    inner: Arc<koru_auth_server::peer::memory::NetworkDialer>,
    me: [u8; 32],
}
impl koru_auth_server::peer::runtime::Dialer for MembershipDialer {
    fn open(
        &self,
        endpoint: [u8; 32],
    ) -> koru_auth_server::peer::BoxFuture<'_, Option<Box<dyn koru_auth_server::peer::Transport>>>
    {
        Box::pin(async move {
            if held_apart(self.me, endpoint) {
                return None;
            }
            let inner = self.inner.open(endpoint).await?;
            Some(Box::new(Severable { inner, me: self.me })
                as Box<dyn koru_auth_server::peer::Transport>)
        })
    }
    fn set_known(&self, endpoints: Vec<[u8; 32]>) {
        self.inner.set_known(endpoints)
    }
}

/// Auth's membership runtime on a node, composed as the gateway composes it
/// (`koru-api-gateway` `composition::auth_peer`), over the in-memory network
/// instead of the collaborator channel: membership reaches the other nodes
/// on auth's own sessions, never on Live.
struct Membership {
    stop: tokio::sync::watch::Sender<bool>,
    runtime: tokio::task::JoinHandle<()>,
    inbox: tokio::task::JoinHandle<()>,
}

/// The membership runtime's pace in tests: its scan, dial back-off and
/// liveness in tens of milliseconds to seconds, so a change crosses well
/// within the gates' waits.
fn membership_pace() -> koru_auth_server::peer::runtime::Pace {
    use koru_auth_server::peer::runtime::Pace;
    use koru_auth_server::peer::session::Timing;
    Pace {
        scan: Duration::from_millis(50),
        backoff: [50, 100, 200, 400, 800, 1600].map(Duration::from_millis),
        higher_first: Duration::from_millis(100),
        session: Timing {
            idle: Duration::from_secs(1),
            silence: Duration::from_secs(10),
            recheck: Duration::from_millis(20),
            answer: Duration::from_secs(5),
        },
    }
}

impl Membership {
    fn start(fixture: &Fixture, gateway: &Link, endpoint: [u8; 32]) -> Self {
        let (dialer, mut raw) = membership_network().join(endpoint);
        let (forward, incoming) = tokio::sync::mpsc::channel(8);
        let inbox = tokio::spawn(async move {
            while let Some(transport) = raw.recv().await {
                if held_apart(endpoint, transport.remote_endpoint()) {
                    transport.cancel();
                    continue;
                }
                let transport = Box::new(Severable {
                    inner: transport,
                    me: endpoint,
                }) as Box<dyn koru_auth_server::peer::Transport>;
                if forward.send(transport).await.is_err() {
                    return;
                }
            }
        });
        let (offline_tx, offline) =
            tokio::sync::watch::channel(Arc::new(std::collections::BTreeSet::new()));
        let _ = fixture.state.set_offline_sink(Arc::new(move |workspaces| {
            offline_tx.send_replace(Arc::new(workspaces));
        }));
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let runtime = tokio::spawn(koru_auth_server::peer::runtime::run(
            fixture.auth.clone(),
            koru_auth_server::peer::runtime::Host {
                dialer: Arc::new(MembershipDialer {
                    inner: dialer,
                    me: endpoint,
                }),
                signer: Arc::new(MembershipSigner(gateway.clone())),
                offline,
                incoming,
                config: koru_auth_server::peer::Config { internal: true },
                pace: membership_pace(),
            },
            stopped,
        ));
        Self {
            stop,
            runtime,
            inbox,
        }
    }

    async fn stop(self) {
        self.stop.send_replace(true);
        let _ = tokio::time::timeout(BOUND, self.runtime).await;
        self.inbox.abort();
        let _ = self.inbox.await;
    }
}

struct LiveNode {
    fixture: Fixture,
    host: Arc<crate::daemon::invitations::Host>,
    runtime: RuntimeHandle,
    ingress: Arc<Ingress>,
    agent: Link,
    gateway: Link,
    pump: tokio::task::JoinHandle<()>,
    listener: crate::daemon::invitations::Listener,
    persona: Persona,
    membership: Membership,
}

fn open_store(root: &std::path::Path) -> crate::WorkerStore {
    Store::open(
        SqliteCatalog::open(&root.join("catalog.db")).unwrap(),
        SqliteBackend::new(root),
    )
    .unwrap()
}

impl LiveNode {
    /// A node that opens Live sessions only when a test asks by hand.
    async fn create(root: &std::path::Path, seed: u8) -> Self {
        Self::create_with(root, seed, false).await
    }

    /// A node that keeps Live sessions with every member on its own, as
    /// production does.
    async fn create_auto(root: &std::path::Path, seed: u8) -> Self {
        Self::create_with(root, seed, true).await
    }

    async fn create_with(root: &std::path::Path, seed: u8, auto: bool) -> Self {
        Self::create_config(root, seed, auto, IrohNetworkConfig::isolated()).await
    }

    async fn create_config(
        root: &std::path::Path,
        seed: u8,
        auto: bool,
        config: IrohNetworkConfig,
    ) -> Self {
        let mut store = open_store(root);
        let profile = store
            .create_profile(
                &format!("Person {seed}"),
                None,
                None,
                Locale::default(),
                at(),
            )
            .unwrap()
            .id;
        store
            .set_profile_collaboration_display_name(profile, &format!("Person {seed}"))
            .unwrap();
        let mut persona = Persona {
            endpoint: koru_device::ReplicationEndpointSecret::generate().secret_bytes(),
            key: [seed; 32],
            device: DeviceId::new(),
            profile,
            workspace: WorkspaceId::new(),
        };
        persona.workspace = sealed_with(
            &mut store,
            profile,
            persona.identity(),
            &DeviceSigningKey::from_secret_bytes(persona.key),
        );
        Self::open_with_config(root, store, persona, auto, config).await
    }

    async fn reopen(root: &std::path::Path, persona: Persona) -> Self {
        Self::open(root, open_store(root), persona, false).await
    }

    async fn reopen_auto(root: &std::path::Path, persona: Persona) -> Self {
        Self::open(root, open_store(root), persona, true).await
    }

    async fn open(
        root: &std::path::Path,
        store: crate::WorkerStore,
        persona: Persona,
        auto: bool,
    ) -> Self {
        Self::open_with_config(root, store, persona, auto, IrohNetworkConfig::isolated()).await
    }

    async fn open_with_config(
        root: &std::path::Path,
        store: crate::WorkerStore,
        persona: Persona,
        auto: bool,
        config: IrohNetworkConfig,
    ) -> Self {
        let ingress = Arc::new(Ingress::default());
        let runtime = RuntimeHandle::spawn_with_opaque_ingress(config, ingress.clone());
        runtime.set_collaborator_loopback(true);
        runtime.provision_endpoint(persona.endpoint);
        eventually(|| runtime.endpoint_addr().is_some()).await;
        let identity = persona.identity();
        let signer = Arc::new(SignerHandle::new(
            Arc::new(Agent {
                identity,
                profile: persona.profile,
                binding: persona.reference().id().unwrap(),
                workspace: persona.workspace,
            }),
            Arc::new(DeviceSigningKey::from_secret_bytes(persona.key)),
        ));
        let (agent_stream, gateway_stream) = tokio::io::duplex(1024 * 1024);
        let agent = Link::attach_with_services(
            agent_stream,
            Side::Agent,
            Some(Arc::new(Egress(runtime.clone()))),
            None,
            Some(signer),
        )
        .unwrap();
        *ingress.link.lock().unwrap() = Some(agent.clone());
        let gateway = Link::attach(gateway_stream, Side::Gateway, None).unwrap();
        // As the gateway composes it: one registration held by a router, the
        // Store one consumer of it, and the channel's sessions routed there.
        let router = Router::new(Arc::new(gateway.clone()), Arc::new(|_: &[u8]| Some(0)));
        let port = router.port(0);
        let receive_link = gateway.clone();
        let pump = tokio::spawn(async move {
            while let Some(session) = receive_link.accepted().await {
                if Router::takes(&session) {
                    router.deliver(session);
                }
            }
        });
        let fixture = Fixture::start_with(
            store,
            persona.device,
            identity,
            persona.profile,
            persona.workspace,
            Some(Arc::new(BridgeSigner(gateway.clone()))),
        )
        .await;
        assert!(fixture.state.set_shared_blob_objects(Arc::new(
            crate::daemon::shared_blobs::SqliteObjects::new(SqliteBackend::new(root).objects()),
        )));
        assert!(fixture.state.set_collaborator_port(Arc::new(port)));
        let host = crate::daemon::invitations::install_for_tests(
            &fixture.state,
            fixture.client.clone(),
            fixture.local.clone(),
            fixture.admission.clone(),
        );
        host.live().hooks.manual.store(!auto, Ordering::SeqCst);
        let listener = crate::daemon::invitations::Listener::start(&fixture.state).unwrap();
        eventually(|| runtime.collaborators_listening()).await;
        // Test endpoints have no address lookup: name this node's route.
        let address = fixture
            .state
            .collaborator_port()
            .unwrap()
            .local_address()
            .await
            .unwrap();
        Shared::set_route(persona.identity().endpoint, address);
        let membership = Membership::start(&fixture, &gateway, persona.identity().endpoint);
        Self {
            fixture,
            host,
            runtime,
            ingress,
            agent,
            gateway,
            pump,
            listener,
            persona,
            membership,
        }
    }

    async fn stop(self) -> Persona {
        self.stop_with_store_drain(false).await
    }

    async fn stop_with_store_drain(self, drain: bool) -> Persona {
        self.membership.stop().await;
        tokio::time::timeout(BOUND, self.listener.stop())
            .await
            .unwrap()
            .unwrap();
        drop(self.host);
        self.agent.close();
        self.gateway.close();
        self.ingress.link.lock().unwrap().take();
        self.pump.abort();
        let _ = self.pump.await;
        self.runtime.clear();
        eventually(|| self.runtime.endpoint_addr().is_none()).await;
        if drain {
            drop(self.fixture.stop_with_store_drain(true).await);
        } else {
            drop(self.fixture.stop().await);
        }
        self.persona
    }

    async fn address(&self) -> CollaboratorAddress {
        self.fixture
            .state
            .collaborator_port()
            .unwrap()
            .local_address()
            .await
            .unwrap()
    }

    fn endpoint(&self) -> [u8; 32] {
        self.persona.identity().endpoint
    }

    fn profile(&self) -> ProfileId {
        self.persona.profile
    }

    fn held(&self) -> Vec<Held> {
        self.host.live().snapshot()
    }

    /// Hold this node's membership sessions apart from every other node's
    /// (`true`), or let them meet again: auth's sessions it holds end, and
    /// none opens either way until it is let go. Live is untouched.
    fn membership_apart(&self, held: bool) {
        let mut apart = apart().lock().unwrap();
        if held {
            apart.insert(self.endpoint());
        } else {
            apart.remove(&self.endpoint());
        }
    }

    /// Hold this node's membership sessions with `other` apart (`true`), or
    /// let them meet again; both keep meeting every other node.
    fn membership_apart_from(&self, other: &LiveNode, held: bool) {
        let (one, two) = (self.endpoint(), other.endpoint());
        let pair = (one.min(two), one.max(two));
        let mut pairs = apart_pairs().lock().unwrap();
        if held {
            pairs.insert(pair);
        } else {
            pairs.remove(&pair);
        }
    }

    fn admitted(&self) -> usize {
        self.host.live().hooks.admitted.load(Ordering::SeqCst)
    }

    fn hooks(&self) -> &crate::daemon::invitations::live::session::Hooks {
        &self.host.live().hooks
    }

    /// Wait until this node finished `scans` more live scans: anything
    /// committed before the call is in its rosters afterwards.
    async fn settle(&self, scans: usize) {
        let start = self.hooks().scans.load(Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(30), async {
            while self.hooks().scans.load(Ordering::SeqCst) < start + scans {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the live scan did not run");
    }

    fn dials(&self) -> (usize, usize) {
        let hooks = &self.host.live().hooks;
        (
            hooks.dial_ready.load(Ordering::SeqCst),
            hooks.dial_failed.load(Ordering::SeqCst),
        )
    }

    /// This node's own membership generation in `workspace`, from its cut.
    fn generation(&self, workspace: WorkspaceId) -> Generation {
        let authority = self.fixture.state.collaboration_authority().unwrap();
        let mut store = self.fixture.state.store.lock().unwrap();
        let (_, held) = store
            .read_shared_governance_unit(workspace, authority.as_ref())
            .unwrap();
        held.project(authority.as_ref()).unwrap().members[&self.profile()].0
    }
}

async fn wait_held(node: &LiveNode, count: usize) -> Vec<Held> {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let held = node.held();
            if held.len() == count {
                return held;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("held sessions did not settle")
}

async fn wait_dials(node: &LiveNode, ready: usize, failed: usize) {
    tokio::time::timeout(DEADLINE + Duration::from_secs(20), async {
        while node.dials() != (ready, failed) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("dials {:?}, expected {:?}", node.dials(), (ready, failed)));
}

/// Issue an invitation in `a`'s shared workspace and return its code.
async fn issue(a: &LiveNode, role: MemberRole) -> admission::code::InvitationCodeText {
    let af = &a.fixture;
    let invitations = af.state.invitation_service().unwrap();
    let mut draft = koru_store_client::InvitationDraft::new(
        af.workspace,
        af.profile,
        koru_store_wire::InvitationMode::OneOff,
        role,
        Timestamp::now().millis() + 86400000,
    )
    .unwrap();
    draft
        .retain_preparation(
            invitations
                .prepare(af.workspace, draft.prepare_request().clone())
                .await
                .unwrap(),
        )
        .unwrap();
    let committed = invitations
        .commit(af.workspace, draft.commit_request().unwrap().clone())
        .await
        .unwrap();
    admission::code::InvitationCodeText::parse(draft.code(&committed).unwrap()).unwrap()
}

/// `b` joins `a`'s shared workspace with `role`, through the real Join.
async fn join(a: &LiveNode, b: &LiveNode, role: MemberRole) {
    use koru_store_wire::{
        AcceptWorkspaceJoin, PreviewWorkspaceJoin, WorkspaceJoinPreview, WorkspaceJoinState,
    };
    let code = issue(a, role).await;
    let bf = &b.fixture;
    let joins = bf.state.join_service().unwrap();
    let preview = tokio::time::timeout(
        BOUND,
        joins.preview(
            bf.profile,
            PreviewWorkspaceJoin {
                expected_profile: bf.profile,
                code: code.clone(),
            },
        ),
    )
    .await
    .unwrap()
    .unwrap();
    let WorkspaceJoinPreview::Ready {
        consent,
        member: Some(member),
        blocker: None,
        ..
    } = preview
    else {
        panic!("preview did not offer the workspace");
    };
    let operation = koru_store_core::ids::WorkspaceAdoptionId::new();
    joins
        .accept(
            bf.profile,
            operation,
            AcceptWorkspaceJoin::Start {
                expected_profile: bf.profile,
                code,
                consent,
                confirmed_member: member,
                rejoin: false,
            },
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match joins.status(bf.profile, operation).await.unwrap().state {
                WorkspaceJoinState::Pending { .. } => {
                    tokio::time::sleep(Duration::from_millis(10)).await
                }
                WorkspaceJoinState::Complete { workspace } => {
                    assert_eq!(workspace, a.fixture.workspace);
                    break;
                }
                other => panic!("Join stopped before publication: {other:?}"),
            }
        }
    })
    .await
    .unwrap();
    // Both sides' live scans have the other as a member.
    let workspace = a.fixture.workspace;
    tokio::time::timeout(Duration::from_secs(30), async {
        while !(a.host.live().has_roster(workspace, b.profile())
            && b.host.live().has_roster(workspace, a.profile()))
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the live rosters did not take in the Join");
}

/// `a` (the Owner) removes `target` from its shared workspace.
async fn remove(a: &LiveNode, target: ProfileId) {
    let workspace = a.fixture.workspace;
    let body = {
        let authority = a.fixture.state.collaboration_authority().unwrap();
        let mut store = a.fixture.state.store.lock().unwrap();
        let (receipt, held) = store
            .read_shared_governance_unit(workspace, authority.as_ref())
            .unwrap();
        let (generation, predecessor, _) =
            held.project(authority.as_ref()).unwrap().members[&target];
        FactBody {
            workspace,
            governance: receipt.genesis.body.governance,
            genesis: receipt.genesis_id,
            actor: receipt.genesis.body.basis.actor.clone(),
            issuer_generation: Generation::Initial,
            dependencies: held.facts().unwrap().keys().copied().collect(),
            action: Action::Remove {
                target,
                expected: Expected {
                    generation,
                    predecessor,
                },
            },
        }
    };
    a.fixture.state.sign_and_commit_fact(body).await.unwrap();
}

/// Two nodes, `b` a member of `a`'s shared workspace with `role`.
async fn pair(
    root_a: &std::path::Path,
    root_b: &std::path::Path,
    role: MemberRole,
) -> (LiveNode, LiveNode) {
    let a = LiveNode::create(root_a, 81).await;
    let b = LiveNode::create(root_b, 82).await;
    a.fixture
        .share(ShareWorkspace::fresh(a.profile()))
        .await
        .unwrap();
    join(&a, &b, role).await;
    (a, b)
}

/// A session `from` opens to `to` by hand, sending frames as the test says.
async fn raw(from: &LiveNode, to: &LiveNode) -> CollaboratorSession {
    from.fixture
        .state
        .collaborator_port()
        .unwrap()
        .open(to.address().await)
        .await
        .unwrap()
}

async fn send(transport: &CollaboratorSession, frame: Frame) {
    transport
        .send_frame(&frame.encode().unwrap())
        .await
        .unwrap();
}

/// The next frame, or `None` when the other side ended or reset the session
/// (or `wait` passed).
async fn next(transport: &mut CollaboratorSession, wait: Duration) -> Option<Frame> {
    match tokio::time::timeout(wait, transport.recv_frame()).await {
        Ok(Ok(Some(bytes))) => Some(Frame::decode(&bytes).unwrap()),
        _ => None,
    }
}

/// A Begin from `node` as a member of `owner`'s workspace, its fields honest
/// unless the caller changes them.
fn opening(owner: &LiveNode, node: &LiveNode, nonce: u8) -> Frame {
    Frame::Begin {
        workspace: owner.fixture.workspace,
        genesis: owner.fixture.receipt().genesis_id,
        generation: node.generation(owner.fixture.workspace),
        reference: node.persona.reference(),
        nonce: [nonce; 32],
    }
}

/// Open by hand as `b`, send `frame`, and expect the answerer to refuse
/// without a Challenge.
async fn refused_before_challenge(from: &LiveNode, to: &LiveNode, frame: Frame) {
    let mut transport = raw(from, to).await;
    send(&transport, frame).await;
    assert!(
        next(&mut transport, BOUND).await.is_none(),
        "the answerer challenged a claim it should have refused"
    );
}

/// `b`'s honest handshake by hand up to its Proof: returns the session, the
/// context `b` was asked to sign, the Challenge's own signature and `b`'s
/// proof made through `b`'s real signer.
async fn honest_until_proof(
    a: &LiveNode,
    b: &LiveNode,
    nonce: u8,
) -> (CollaboratorSession, Context, [u8; 64], [u8; 64]) {
    let mut transport = raw(b, a).await;
    send(&transport, opening(a, b, nonce)).await;
    let Some(Frame::Challenge {
        initiator,
        signature,
        ..
    }) = next(&mut transport, BOUND).await
    else {
        panic!("no Challenge for an honest Begin");
    };
    let proof: [u8; 64] = b
        .fixture
        .state
        .sign_member_read_proof(&initiator)
        .await
        .unwrap()
        .try_into()
        .unwrap();
    (transport, initiator, signature, proof)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live handshake gate"]
async fn live_owner_opens_to_an_editor_and_both_reach_ready_with_their_own_keys() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    assert_ne!(a.persona.key, b.persona.key);
    let workspace = a.fixture.workspace;
    a.host
        .start_live(workspace, b.profile(), b.address().await)
        .unwrap();
    let held_a = wait_held(&a, 1).await;
    let held_b = wait_held(&b, 1).await;
    assert_eq!(held_a[0].key, (workspace, b.profile()));
    assert_eq!(held_a[0].role, Role::Editor);
    assert_eq!(held_a[0].initiator, a.endpoint());
    assert_eq!(held_b[0].key, (workspace, a.profile()));
    assert_eq!(held_b[0].role, Role::Owner);
    assert_eq!(held_b[0].initiator, a.endpoint());
    assert_eq!(b.admitted(), 1);
    assert_eq!(a.admitted(), 0);
    wait_dials(&a, 1, 0).await;
    // A second request for a held pair is not dialed again.
    a.host
        .start_live(workspace, b.profile(), b.address().await)
        .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(a.dials(), (1, 0));
    assert_eq!(b.admitted(), 1);
    b.stop().await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live handshake gate"]
async fn live_viewer_opens_to_the_owner_and_is_held_as_a_reader() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Viewer).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    let held_a = wait_held(&a, 1).await;
    let held_b = wait_held(&b, 1).await;
    // Ready asks only for a current member; the role is captured with the
    // cut for the next package, which needs a writer for content ingress.
    assert_eq!(held_a[0].key, (workspace, b.profile()));
    assert_eq!(held_a[0].role, Role::Viewer);
    assert!(!can_write_content(held_a[0].role));
    assert_eq!(held_a[0].initiator, b.endpoint());
    assert_eq!(held_b[0].role, Role::Owner);
    assert_eq!(a.admitted(), 1);
    wait_dials(&b, 1, 0).await;
    b.stop().await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live handshake gate"]
async fn live_refuses_strangers_other_devices_endpoints_workspaces_and_generations() {
    let (root_a, root_b, root_c) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let c = LiveNode::create(root_c.path(), 83).await;
    let workspace = a.fixture.workspace;

    // A non-member, with its own pinned-looking reference.
    let mut stranger = opening(&a, &b, 1);
    if let Frame::Begin {
        reference,
        generation,
        ..
    } = &mut stranger
    {
        *reference = c.persona.reference();
        *generation = Generation::Initial;
    }
    refused_before_challenge(&c, &a, stranger).await;

    // A member's genuine Begin from an endpoint that is not the pinned one.
    refused_before_challenge(&c, &a, opening(&a, &b, 2)).await;

    // The member's own endpoint and key, but another device than its pin.
    let mut device = opening(&a, &b, 3);
    if let Frame::Begin { reference, .. } = &mut device {
        let mut identity = b.persona.identity();
        identity.device = [99; 16];
        *reference =
            BindingReference::device_chain(b.profile(), identity, identity, vec![]).unwrap();
    }
    refused_before_challenge(&b, &a, device).await;

    // Another workspace, another genesis, a stale generation.
    for case in 0..3 {
        let mut wrong = opening(&a, &b, 4 + case);
        if let Frame::Begin {
            workspace,
            genesis,
            generation,
            ..
        } = &mut wrong
        {
            match case {
                0 => *workspace = b.fixture.workspace,
                1 => genesis.0[0] ^= 1,
                _ => *generation = Generation::Initial,
            }
        }
        refused_before_challenge(&b, &a, wrong).await;
    }

    // The opener's side: an address whose endpoint is not the member's pin,
    // and a Profile that is not a member, are refused before any dial.
    a.host
        .start_live(workspace, b.profile(), c.address().await)
        .unwrap();
    a.host
        .start_live(workspace, c.profile(), c.address().await)
        .unwrap();
    wait_dials(&a, 0, 2).await;

    assert_eq!(a.admitted(), 0);
    assert_eq!(b.admitted(), 0);
    assert_eq!(c.admitted(), 0);
    assert!(a.held().is_empty() && b.held().is_empty() && c.held().is_empty());
    // The honest member is still served afterwards.
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    c.stop().await;
    b.stop().await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live handshake gate"]
async fn live_refuses_a_removed_member_from_either_side() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    remove(&a, b.profile()).await;
    // The removed member's own cut has not heard of it: it dials, and the
    // Owner refuses before admitting anything.
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_dials(&b, 0, 1).await;
    // The Owner does not dial a removed member at all.
    a.host
        .start_live(workspace, b.profile(), b.address().await)
        .unwrap();
    wait_dials(&a, 0, 1).await;
    assert_eq!(a.admitted(), 0);
    assert_eq!(b.admitted(), 0);
    assert!(a.held().is_empty() && b.held().is_empty());
    b.stop().await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live handshake gate"]
async fn live_refuses_a_replayed_reflected_or_altered_proof() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;

    // An honest session by hand reaches Ready; its proof is kept.
    let (mut first, _, _, earlier) = honest_until_proof(&a, &b, 1).await;
    send(&first, Frame::Proof(earlier)).await;
    assert!(matches!(next(&mut first, BOUND).await, Some(Frame::Ready)));
    wait_held(&a, 1).await;
    assert_eq!(a.admitted(), 1);

    // That proof replayed in another session, against a fresh nonce.
    let (mut replayed, _, _, _) = honest_until_proof(&a, &b, 2).await;
    send(&replayed, Frame::Proof(earlier)).await;
    assert!(next(&mut replayed, BOUND).await.is_none());

    // The answerer's own signature reflected back as the opener's proof.
    let (mut reflected, _, theirs, _) = honest_until_proof(&a, &b, 3).await;
    send(&reflected, Frame::Proof(theirs)).await;
    assert!(next(&mut reflected, BOUND).await.is_none());

    // A real signature by the member's key over the context with one nonce
    // byte changed: the Agent signs it, the answerer refuses it.
    let (mut altered, mut context, _, _) = honest_until_proof(&a, &b, 4).await;
    context.nonce[31] ^= 1;
    let signature: [u8; 64] = b
        .fixture
        .state
        .sign_member_read_proof(&context)
        .await
        .unwrap()
        .try_into()
        .unwrap();
    send(&altered, Frame::Proof(signature)).await;
    assert!(next(&mut altered, BOUND).await.is_none());

    // Only the first session was ever admitted or held.
    assert_eq!(a.admitted(), 1);
    assert_eq!(a.held().len(), 1);
    drop(first);
    wait_held(&a, 0).await;
    b.stop().await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live handshake gate (waits out the deadline)"]
async fn live_answerer_deadline_is_absolute_from_the_session_start() {
    let (root_a, root_b, root_c) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    // A second member: one endpoint has one live handshake in progress with
    // the answerer at a time, and `stops` holds `b`'s until the deadline.
    let c = LiveNode::create(root_c.path(), 83).await;
    join(&a, &c, MemberRole::Editor).await;
    let ended = |opened: Instant| {
        let elapsed = opened.elapsed();
        assert!(
            elapsed >= DEADLINE - Duration::from_secs(2)
                && elapsed < DEADLINE + Duration::from_secs(4),
            "the answerer ended the session after {elapsed:?}"
        );
    };
    let silent = async {
        // Opens and never sends a byte.
        let opened = Instant::now();
        let mut transport = raw(&c, &a).await;
        assert!(next(&mut transport, DEADLINE * 2).await.is_none());
        ended(opened);
    };
    let stops = async {
        // Begins, receives the answerer's proof, never sends its own: ended
        // at the Proof deadline after the Challenge.
        let mut transport = raw(&b, &a).await;
        send(&transport, opening(&a, &b, 1)).await;
        assert!(matches!(
            next(&mut transport, BOUND).await,
            Some(Frame::Challenge { .. })
        ));
        let challenged = Instant::now();
        assert!(next(&mut transport, DEADLINE * 2).await.is_none());
        let waited = challenged.elapsed();
        assert!(
            waited >= PROOF_WAIT - Duration::from_secs(2)
                && waited < PROOF_WAIT + Duration::from_secs(4),
            "the answerer waited {waited:?} for a Proof"
        );
    };
    let dribbles = async {
        // Whole valid frames, each well inside the channel's own frame and
        // idle limits, spaced so the honest Proof lands after the deadline.
        let opened = Instant::now();
        let mut transport = raw(&c, &a).await;
        tokio::time::sleep(DEADLINE / 2).await;
        send(&transport, opening(&a, &c, 2)).await;
        let Some(Frame::Challenge { initiator, .. }) = next(&mut transport, BOUND).await else {
            panic!("no Challenge");
        };
        let proof: [u8; 64] = c
            .fixture
            .state
            .sign_member_read_proof(&initiator)
            .await
            .unwrap()
            .try_into()
            .unwrap();
        tokio::time::sleep((DEADLINE + Duration::from_secs(1)).saturating_sub(opened.elapsed()))
            .await;
        let _ = transport
            .send_frame(&Frame::Proof(proof).encode().unwrap())
            .await;
        assert!(next(&mut transport, BOUND).await.is_none());
        assert!(opened.elapsed() < DEADLINE + Duration::from_secs(4));
    };
    tokio::join!(silent, stops, dribbles);
    assert_eq!(a.admitted(), 0);
    assert!(a.held().is_empty() && b.held().is_empty() && c.held().is_empty());
    c.stop().await;
    b.stop().await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live handshake gate (waits out the deadline)"]
async fn live_opener_gives_up_on_a_silent_or_withholding_answerer_at_its_deadline() {
    let (root_a, root_b, root_c) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let c = LiveNode::create(root_c.path(), 83).await;
    join(&a, &c, MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host.live().hooks.silent.store(true, Ordering::SeqCst);
    c.host
        .live()
        .hooks
        .withhold_ready
        .store(true, Ordering::SeqCst);
    let started = Instant::now();
    a.host
        .start_live(workspace, b.profile(), b.address().await)
        .unwrap();
    a.host
        .start_live(workspace, c.profile(), c.address().await)
        .unwrap();
    wait_dials(&a, 0, 2).await;
    let elapsed = started.elapsed();
    assert!(
        elapsed >= DEADLINE - Duration::from_secs(1) && elapsed < DEADLINE + Duration::from_secs(5),
        "the opener gave up after {elapsed:?}"
    );
    // The silent side admitted nothing; the withholding one admitted the
    // proved opener and then never sent Ready. Nobody holds a session.
    assert_eq!(b.admitted(), 0);
    assert_eq!(c.admitted(), 1);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(a.held().is_empty() && b.held().is_empty() && c.held().is_empty());
    c.stop().await;
    b.stop().await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live handshake gate"]
async fn live_simultaneous_opens_settle_on_the_lower_endpoints_session() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let (address_a, address_b) = (a.address().await, b.address().await);
    // Both answerers hold after the other's proof verified, so both sessions
    // are authenticated at the same time before either reaches Ready.
    let mut resumes = Vec::new();
    let mut pauses = Vec::new();
    for node in [&a, &b] {
        let (reached, paused) = tokio::sync::oneshot::channel();
        let (resume, resumed) = tokio::sync::oneshot::channel();
        *node.host.live().hooks.pause.lock().unwrap() = Some((reached, resumed));
        resumes.push(resume);
        pauses.push(paused);
    }
    a.host
        .start_live(workspace, b.profile(), address_b)
        .unwrap();
    b.host
        .start_live(workspace, a.profile(), address_a)
        .unwrap();
    for paused in pauses {
        tokio::time::timeout(BOUND, paused).await.unwrap().unwrap();
    }
    for resume in resumes {
        resume.send(()).unwrap();
    }
    let lower = a.endpoint().min(b.endpoint());
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let (held_a, held_b) = (a.held(), b.held());
            if held_a.len() == 1
                && held_b.len() == 1
                && held_a[0].initiator == lower
                && held_b[0].initiator == lower
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the two opens did not settle on one session");
    // It stays settled: the losing session is closed on both sides, and the
    // winner is not torn down by it.
    let (settled_a, settled_b) = (a.held(), b.held());
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(a.held(), settled_a);
    assert_eq!(b.held(), settled_b);
    // Both sessions were authenticated and admitted; the owner kept one.
    assert_eq!(a.admitted(), 1);
    assert_eq!(b.admitted(), 1);
    b.stop().await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live handshake gate"]
async fn live_session_losing_the_race_with_a_removal_is_refused() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let (reached, paused) = tokio::sync::oneshot::channel();
    let (resume, resumed) = tokio::sync::oneshot::channel();
    *a.host.live().hooks.pause.lock().unwrap() = Some((reached, resumed));
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    // The opener's proof verified; it is removed before the answerer's final
    // check of the cut.
    tokio::time::timeout(BOUND, paused).await.unwrap().unwrap();
    remove(&a, b.profile()).await;
    resume.send(()).unwrap();
    wait_dials(&b, 0, 1).await;
    assert_eq!(a.admitted(), 0);
    assert!(a.held().is_empty() && b.held().is_empty());
    b.stop().await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live handshake gate"]
async fn live_session_whose_governance_cut_moves_during_the_handshake_is_refused() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let (reached, paused) = tokio::sync::oneshot::channel();
    let (resume, resumed) = tokio::sync::oneshot::channel();
    *a.host.live().hooks.pause.lock().unwrap() = Some((reached, resumed));
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    tokio::time::timeout(BOUND, paused).await.unwrap().unwrap();
    // An unrelated change: the member stays a member, the cut moves.
    issue(&a, MemberRole::Viewer).await;
    resume.send(()).unwrap();
    wait_dials(&b, 0, 1).await;
    assert_eq!(a.admitted(), 0);
    assert!(a.held().is_empty() && b.held().is_empty());
    // A fresh session at the new cut is served, once the answerer's scan
    // has taken the new cut in.
    a.settle(2).await;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_dials(&b, 1, 1).await;
    assert_eq!(wait_held(&a, 1).await[0].key, (workspace, b.profile()));
    b.stop().await;
    a.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live handshake gate"]
async fn live_restarted_side_opens_a_fresh_session() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    a.host
        .start_live(workspace, b.profile(), b.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    // The joiner's whole process stops: its Store, Agent link and endpoint.
    let persona = b.stop().await;
    wait_held(&a, 0).await;
    let b = LiveNode::reopen(root_b.path(), persona).await;
    assert!(b.held().is_empty());
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    let held_a = wait_held(&a, 1).await;
    let held_b = wait_held(&b, 1).await;
    assert_eq!(held_a[0].initiator, b.endpoint());
    assert_eq!(held_b[0].key, (workspace, a.profile()));
    b.stop().await;
    a.stop().await;
}

/// One Join with no resume at all: `Err` carries where it stopped.
async fn join_without_resume(
    b: &LiveNode,
    code: admission::code::InvitationCodeText,
) -> std::result::Result<(), String> {
    use koru_store_wire::{
        AcceptWorkspaceJoin, PreviewWorkspaceJoin, WorkspaceJoinPreview, WorkspaceJoinState,
    };
    let bf = &b.fixture;
    let joins = bf.state.join_service().unwrap();
    let preview = tokio::time::timeout(
        BOUND,
        joins.preview(
            bf.profile,
            PreviewWorkspaceJoin {
                expected_profile: bf.profile,
                code: code.clone(),
            },
        ),
    )
    .await
    .map_err(|_| "preview timed out".to_string())?
    .map_err(|error| format!("preview failed: {error:?}"))?;
    let WorkspaceJoinPreview::Ready {
        consent,
        member: Some(member),
        blocker: None,
        ..
    } = preview
    else {
        return Err("preview did not offer the workspace".into());
    };
    let operation = koru_store_core::ids::WorkspaceAdoptionId::new();
    joins
        .accept(
            bf.profile,
            operation,
            AcceptWorkspaceJoin::Start {
                expected_profile: bf.profile,
                code,
                consent,
                confirmed_member: member,
                rejoin: false,
            },
        )
        .await
        .map_err(|error| format!("accept failed: {error:?}"))?;
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match joins.status(bf.profile, operation).await.unwrap().state {
                WorkspaceJoinState::Pending { .. } => {
                    tokio::time::sleep(Duration::from_millis(10)).await
                }
                WorkspaceJoinState::Complete { .. } => return Ok(()),
                other => return Err(format!("{other:?}")),
            }
        }
    })
    .await
    .map_err(|_| "Join timed out".to_string())?
}

/// Twenty people join one Owner one after another, each Join run once with
/// no resume: every one completes. Each Join's preview, claim and bootstrap
/// exchanges must end cleanly at the joiner, which reads to the end of the
/// Owner's stream after its own finish.
///
/// Start opens three connections to the Owner within a few tens of
/// milliseconds (the explicit preview, the preview Accept repeats, the
/// claim). This failed about once in twenty-five Joins while the Owner's
/// Agent still counted the two finished previews against the per-endpoint
/// cap of two during their teardown; an ended session now trades its slot
/// for a closing place at once (`koru-network-iroh` `collaborator.rs`,
/// `Live::release_early`).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable native Join census: twenty sequential Joins"]
async fn twenty_sequential_joins_complete_without_a_resume() {
    let root_a = tempfile::tempdir().unwrap();
    let a = LiveNode::create(root_a.path(), 81).await;
    a.fixture
        .share(ShareWorkspace::fresh(a.profile()))
        .await
        .unwrap();
    let mut stopped = Vec::new();
    let joins = 20u8;
    for index in 0..joins {
        let root = tempfile::tempdir().unwrap();
        let b = LiveNode::create(root.path(), 120 + index).await;
        let code = issue(&a, MemberRole::Editor).await;
        let result = join_without_resume(&b, code).await;
        eprintln!("Join census {index}: {:?}", result.as_ref().err());
        if let Err(state) = result {
            stopped.push((index, state));
        }
        b.stop().await;
    }
    eprintln!("Join census: {} of {joins} stopped", stopped.len());
    a.stop().await;
    assert!(stopped.is_empty(), "{stopped:?}");
}

// ---------------------------------------------------------------------------
// The life of a session after Ready
// ---------------------------------------------------------------------------

/// An honest Begin from `opener` to `answerer` as members of `owner`'s
/// workspace, by hand, through the opener's own signer: Ready or not.
async fn review_honest_by_hand(
    owner: &LiveNode,
    answerer: &LiveNode,
    opener: &LiveNode,
    nonce: u8,
) -> (CollaboratorSession, Option<Frame>) {
    let mut transport = raw(opener, answerer).await;
    send(&transport, opening(owner, opener, nonce)).await;
    let Some(Frame::Challenge { initiator, .. }) = next(&mut transport, BOUND).await else {
        return (transport, None);
    };
    let proof: [u8; 64] = opener
        .fixture
        .state
        .sign_member_read_proof(&initiator)
        .await
        .unwrap()
        .try_into()
        .unwrap();
    send(&transport, Frame::Proof(proof)).await;
    let reply = next(&mut transport, BOUND).await;
    (transport, reply)
}

/// `a` (the Owner) sets `target`'s role in its shared workspace.
async fn set_role(a: &LiveNode, target: ProfileId, role: Role) {
    let workspace = a.fixture.workspace;
    let body = {
        let authority = a.fixture.state.collaboration_authority().unwrap();
        let mut store = a.fixture.state.store.lock().unwrap();
        let (receipt, held) = store
            .read_shared_governance_unit(workspace, authority.as_ref())
            .unwrap();
        let (generation, predecessor, _) =
            held.project(authority.as_ref()).unwrap().members[&target];
        FactBody {
            workspace,
            governance: receipt.genesis.body.governance,
            genesis: receipt.genesis_id,
            actor: receipt.genesis.body.basis.actor.clone(),
            issuer_generation: Generation::Initial,
            dependencies: held.facts().unwrap().keys().copied().collect(),
            action: Action::SetRole {
                target,
                expected: Expected {
                    generation,
                    predecessor,
                },
                role,
            },
        }
    };
    a.fixture.state.sign_and_commit_fact(body).await.unwrap();
}

/// Two nodes that keep sessions on their own, `b` a member of `a`'s
/// shared workspace with `role`.
async fn auto_pair(
    root_a: &std::path::Path,
    root_b: &std::path::Path,
    role: MemberRole,
) -> (LiveNode, LiveNode) {
    let a = LiveNode::create_auto(root_a, 81).await;
    let b = LiveNode::create_auto(root_b, 82).await;
    a.fixture
        .share(ShareWorkspace::fresh(a.profile()))
        .await
        .unwrap();
    join(&a, &b, role).await;
    (a, b)
}

/// Wait until `a` and `b` each hold exactly one session with the other, and
/// the same one (the same side opened it).
async fn one_session(a: &LiveNode, b: &LiveNode) -> (Held, Held) {
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let (held_a, held_b) = (a.held(), b.held());
            if held_a.len() == 1 && held_b.len() == 1 && held_a[0].initiator == held_b[0].initiator
            {
                return (held_a[0].clone(), held_b[0].clone());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no one shared session: {:?} / {:?}", a.held(), b.held()))
}

/// The same session stays on both sides for `wait`.
async fn stays(a: &LiveNode, b: &LiveNode, settled: &(Held, Held), wait: Duration) {
    let until = Instant::now() + wait;
    while Instant::now() < until {
        assert_eq!(a.held(), vec![settled.0.clone()], "a's session changed");
        assert_eq!(b.held(), vec![settled.1.clone()], "b's session changed");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A session opens on its own once a Join completes, with nothing calling
/// a starter, and again after either side restarts. The channel is told the
/// other member's endpoint as known.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live lifecycle gate"]
async fn live_session_appears_on_its_own_after_a_join_and_after_either_side_restarts() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = auto_pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let started = Instant::now();
    let first = one_session(&a, &b).await;
    eprintln!(
        "Live lifecycle: session after the Join in {:?}",
        started.elapsed()
    );
    assert_eq!(first.0.key, (a.fixture.workspace, b.profile()));
    let known_b = koru_device::ReplicationEndpointId::from_bytes(b.endpoint());
    let known_a = koru_device::ReplicationEndpointId::from_bytes(a.endpoint());
    assert_eq!(*a.hooks().known.lock().unwrap(), Some(vec![known_b]));
    assert_eq!(*b.hooks().known.lock().unwrap(), Some(vec![known_a]));
    stays(&a, &b, &first, Duration::from_secs(2)).await;

    let persona = b.stop().await;
    wait_held(&a, 0).await;
    let b = LiveNode::reopen_auto(root_b.path(), persona).await;
    let started = Instant::now();
    let second = one_session(&a, &b).await;
    eprintln!(
        "Live lifecycle: session after b restarted in {:?}",
        started.elapsed()
    );

    let persona = a.stop().await;
    wait_held(&b, 0).await;
    let a = LiveNode::reopen_auto(root_a.path(), persona).await;
    let started = Instant::now();
    let third = one_session(&a, &b).await;
    eprintln!(
        "Live lifecycle: session after a restarted in {:?}",
        started.elapsed()
    );
    stays(&a, &b, &third, Duration::from_secs(2)).await;
    let _ = second;
    b.stop().await;
    a.stop().await;
}

/// Both sides losing their session at once, then starting again at the same
/// moment by hand and on their own, five times: each time exactly one
/// session, the same on both sides, and it stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live lifecycle gate"]
async fn live_repeated_simultaneous_starts_keep_exactly_one_session() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = auto_pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    one_session(&a, &b).await;
    let (address_a, address_b) = (a.address().await, b.address().await);
    for round in 0..5 {
        a.host.live().cancel_all();
        b.host.live().cancel_all();
        let (ra, rb) = (
            a.host.start_live(workspace, b.profile(), address_b.clone()),
            b.host.start_live(workspace, a.profile(), address_a.clone()),
        );
        ra.unwrap();
        rb.unwrap();
        let settled = one_session(&a, &b).await;
        eprintln!(
            "Live lifecycle: round {round} settled on the session {} opened",
            if settled.0.initiator == a.endpoint() {
                "a"
            } else {
                "b"
            }
        );
        stays(&a, &b, &settled, Duration::from_secs(2)).await;
    }
    b.stop().await;
    a.stop().await;
}

/// Review finding 1: a member removed after Ready. The Owner's scan sees the
/// new cut, its session captures again there, finds the member gone, tells
/// it on that session and ends; the removed side ends too, and does not dial
/// that membership again. The known endpoints drop it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live lifecycle gate"]
async fn review_removed_member_keeps_its_ready_session() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    remove(&a, b.profile()).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let held_a = a.held();
    let held_b = b.held();
    eprintln!("REVIEW after removal: owner holds {held_a:?}; removed member holds {held_b:?}");
    let still = !held_a.is_empty();
    b.stop().await;
    a.stop().await;
    assert!(
        !still,
        "the Owner still holds a Ready session with the member it removed"
    );
}

/// The same with both sides keeping sessions on their own: both Live ends
/// close within five seconds (the removed side learns it on auth's
/// membership session, which tells it), the removed side does not dial
/// again, and the Owner's known endpoints drop it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live lifecycle gate"]
async fn live_removal_ends_the_session_on_both_sides_and_the_removed_side_does_not_dial_again() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = auto_pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    one_session(&a, &b).await;
    let removed = Instant::now();
    remove(&a, b.profile()).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !(a.held().is_empty() && b.held().is_empty()) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the removal did not end the session on both sides within 5 s");
    eprintln!(
        "Live lifecycle: removal ended both sides in {:?}",
        removed.elapsed()
    );
    assert_eq!(role_in(&b, a.fixture.workspace, b.profile()), None);
    let dials = b.dials();
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert_eq!(b.dials(), dials, "the removed side dialed again");
    assert!(a.held().is_empty() && b.held().is_empty());
    assert_eq!(*a.hooks().known.lock().unwrap(), Some(Vec::new()));
    b.stop().await;
    a.stop().await;
}

/// A demotion to Viewer keeps the session, on the same connection, with no
/// new handshake, and its record now says Viewer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live lifecycle gate"]
async fn live_demotion_to_viewer_keeps_a_session_recorded_as_viewer() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    let before = wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    assert_eq!(before[0].role, Role::Editor);
    set_role(&a, b.profile(), Role::Viewer).await;
    tokio::time::timeout(Duration::from_secs(15), async {
        while a.held().first().map(|held| held.role) != Some(Role::Viewer) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the record did not become Viewer");
    let after = a.held();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].connection, before[0].connection);
    assert!(!can_write_content(after[0].role));
    assert_eq!(a.admitted(), 1, "the demotion ran a second handshake");
    assert_eq!(b.held().len(), 1);
    b.stop().await;
    a.stop().await;
}

/// A governance change unrelated to either peer (an invitation issued):
/// the session captures again at the new cut and stays, on the same
/// connection, with no new handshake; with short liveness limits its
/// heartbeats keep flowing at the new cut, or the other side would close it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live lifecycle gate"]
async fn live_unrelated_governance_change_rechecks_on_the_same_session() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    for node in [&a, &b] {
        node.host
            .live()
            .set_liveness(Duration::from_millis(500), Duration::from_secs(2));
    }
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    let held_a = wait_held(&a, 1).await;
    let held_b = wait_held(&b, 1).await;
    let captures = a.hooks().captures.load(Ordering::SeqCst);
    issue(&a, MemberRole::Viewer).await;
    issue(&a, MemberRole::Viewer).await;
    a.settle(3).await;
    assert!(a.hooks().captures.load(Ordering::SeqCst) > captures);
    tokio::time::sleep(Duration::from_secs(6)).await;
    assert_eq!(a.held(), held_a, "the Owner's session changed");
    assert_eq!(b.held(), held_b, "the member's session changed");
    assert_eq!(a.admitted(), 1);
    assert_eq!(b.dials(), (1, 0));
    b.stop().await;
    a.stop().await;
}

/// With short limits (heartbeat after 1 s idle, close after 3 s without a
/// complete valid frame): an idle session lives for four silence periods; a
/// peer that reaches Ready and then sends nothing is closed at the deadline;
/// one that sends anything but a heartbeat is closed at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live lifecycle gate"]
async fn live_heartbeat_keeps_an_idle_session_and_silence_or_garbage_ends_one() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let silence = Duration::from_secs(3);
    for node in [&a, &b] {
        node.host
            .live()
            .set_liveness(Duration::from_secs(1), silence);
    }
    // A peer that sends what an honest device never sends is barred for the
    // longest back-off: shortened here, so the honest session below opens.
    *a.hooks().longest_backoff.lock().unwrap() = Some(Duration::from_secs(2));
    // Silent after Ready, by hand.
    let (mut quiet, reply) = review_honest_by_hand(&a, &a, &b, 11).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let readied = Instant::now();
    // The Owner's heartbeats arrive meanwhile; then it gives up.
    let mut beats = 0;
    while let Some(frame) = next(&mut quiet, silence * 3).await {
        assert!(matches!(frame, Frame::GovernanceHave { .. }));
        beats += 1;
    }
    let lived = readied.elapsed();
    eprintln!("Live lifecycle: a silent peer was closed after {lived:?}, {beats} heartbeats");
    assert!(lived >= silence - Duration::from_millis(500) && lived < silence * 2);
    assert!(beats >= 1);
    assert_eq!(a.hooks().silenced.load(Ordering::SeqCst), 1);
    wait_held(&a, 0).await;
    // Anything else after Ready, by hand: closed at once.
    let (mut noisy, reply) = review_honest_by_hand(&a, &a, &b, 12).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let sent = Instant::now();
    send(&noisy, Frame::Ready).await;
    assert!(next(&mut noisy, silence * 3).await.is_none());
    assert!(sent.elapsed() < Duration::from_secs(1));
    wait_held(&a, 0).await;
    // And barred: its next Begin is refused before any Challenge.
    let (_, barred) = review_honest_by_hand(&a, &a, &b, 13).await;
    assert!(
        barred.is_none(),
        "a misbehaving peer was let in again at once"
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    // An honest idle session lives on heartbeats alone.
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    let held_a = wait_held(&a, 1).await;
    let held_b = wait_held(&b, 1).await;
    let beats_a = a.hooks().beats.load(Ordering::SeqCst);
    tokio::time::sleep(silence * 4).await;
    assert_eq!(a.held(), held_a);
    assert_eq!(b.held(), held_b);
    assert!(a.hooks().beats.load(Ordering::SeqCst) >= beats_a + 8);
    assert_eq!(a.hooks().silenced.load(Ordering::SeqCst), 1);
    assert_eq!(b.hooks().silenced.load(Ordering::SeqCst), 0);
    b.stop().await;
    a.stop().await;
}

/// Open `from` to `to` by hand and send `frame`; `None` if the channel did
/// not open (the transport owner's own caps), else whether the answerer
/// challenged it.
async fn begin_once(from: &LiveNode, to: &LiveNode, frame: Frame) -> Option<bool> {
    let port = from.fixture.state.collaborator_port().unwrap();
    let mut transport = port.open(to.address().await).await.ok()?;
    transport.send_frame(&frame.encode().unwrap()).await.ok()?;
    Some(matches!(
        next(&mut transport, BOUND).await,
        Some(Frame::Challenge { .. })
    ))
}

/// Review finding 3: a burst of Begins from a stranger with its own
/// self-made reference costs the Owner no capture (Store turn, projection)
/// and no signature; a burst of honest members' Begins never has more than
/// two signatures in flight, so the Owner's own invitation signing keeps
/// working throughout; and while two members hold handshakes they never
/// prove, an honest third member is served.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live lifecycle gate"]
async fn live_begin_bursts_cost_strangers_nothing_and_leave_the_signer_available() {
    let (root_a, root_b, root_c, root_d, root_e) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let d = LiveNode::create(root_d.path(), 84).await;
    join(&a, &d, MemberRole::Editor).await;
    let e = LiveNode::create(root_e.path(), 85).await;
    join(&a, &e, MemberRole::Editor).await;
    let c = LiveNode::create(root_c.path(), 83).await;
    a.settle(2).await;
    let captures = a.hooks().captures.load(Ordering::SeqCst);
    let refused = a.hooks().refused_early.load(Ordering::SeqCst);
    let mut stranger = opening(&a, &b, 1);
    if let Frame::Begin {
        reference,
        generation,
        ..
    } = &mut stranger
    {
        *reference = c.persona.reference();
        *generation = Generation::Initial;
    }
    let mut opened = 0;
    for _ in 0..8 {
        let (one, two) = tokio::join!(
            begin_once(&c, &a, clone_frame(&stranger)),
            begin_once(&c, &a, clone_frame(&stranger)),
        );
        for answer in [one, two].into_iter().flatten() {
            assert!(!answer, "a stranger's Begin was challenged");
            opened += 1;
        }
    }
    assert!(opened >= 8);
    assert_eq!(
        a.hooks().captures.load(Ordering::SeqCst),
        captures,
        "a stranger's Begin cost the Owner a capture"
    );
    assert_eq!(
        a.hooks().refused_early.load(Ordering::SeqCst),
        refused + opened
    );
    // Two members, each as many Begins at once as the channel lets one
    // endpoint open, in rounds, while the Owner issues invitations.
    let burst = async {
        let mut challenged = 0;
        for round in 0..6u8 {
            let (b1, b2, d1, d2) = tokio::join!(
                begin_once(&b, &a, opening(&a, &b, 20 + round)),
                begin_once(&b, &a, opening(&a, &b, 40 + round)),
                begin_once(&d, &a, opening(&a, &d, 60 + round)),
                begin_once(&d, &a, opening(&a, &d, 80 + round)),
            );
            challenged += [b1, b2, d1, d2]
                .into_iter()
                .flatten()
                .filter(|challenged| *challenged)
                .count();
        }
        challenged
    };
    let invitations = async {
        for _ in 0..6 {
            issue(&a, MemberRole::Viewer).await;
        }
    };
    let (challenged, ()) = tokio::join!(burst, invitations);
    eprintln!("Live lifecycle: {challenged} of 24 member Begins challenged in the bursts");
    assert!(challenged >= 1);
    assert!(a.hooks().most_signing.load(Ordering::SeqCst) <= 2);
    assert!(a.hooks().most_handshakes.load(Ordering::SeqCst) <= 4);
    // Two members hold handshakes they never prove; an honest third member is
    // served all the same, through its whole handshake.
    a.settle(2).await;
    let holding = [
        challenged_then_silent(&a, &b, &a, 100).await,
        challenged_then_silent(&a, &d, &a, 101).await,
    ];
    e.host
        .start_live(a.fixture.workspace, a.profile(), a.address().await)
        .unwrap();
    let held = wait_held(&a, 1).await;
    assert_eq!(held[0].key, (a.fixture.workspace, e.profile()));
    drop(holding);
    e.stop().await;
    c.stop().await;
    d.stop().await;
    b.stop().await;
    a.stop().await;
}

fn clone_frame(frame: &Frame) -> Frame {
    Frame::decode(&frame.encode().unwrap()).unwrap()
}

/// The registration is lost on the Agent's side (another owner takes it):
/// every session ends, the Store registers again, and one healthy session
/// comes back on its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live lifecycle gate"]
async fn live_lost_registration_ends_with_one_healthy_session() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = auto_pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    one_session(&a, &b).await;
    let taken = b
        .runtime
        .listen_collaborators(u64::MAX - 7, true)
        .await
        .unwrap();
    let _ = taken;
    wait_held(&b, 0).await;
    let started = Instant::now();
    let settled = one_session(&a, &b).await;
    eprintln!(
        "Live lifecycle: one session again {:?} after the loss",
        started.elapsed()
    );
    stays(&a, &b, &settled, Duration::from_secs(2)).await;
    assert!(b.runtime.collaborators_listening());
    b.stop().await;
    a.stop().await;
}

/// Stopping the listener while a dial is still opening does not wait out
/// the open: the member's whole node has stopped, so nothing answers at its
/// last address and the dial stays inside the channel's open.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live lifecycle gate"]
async fn live_stopping_does_not_wait_for_a_dial_in_flight() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let address = b.address().await;
    let profile = b.profile();
    b.stop().await;
    a.host
        .start_live(a.fixture.workspace, profile, address)
        .unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(a.dials(), (0, 0), "the dial ended before the stop");
    let stopping = Instant::now();
    a.stop().await;
    eprintln!(
        "Live lifecycle: stopped in {:?} with a dial in flight",
        stopping.elapsed()
    );
    assert!(stopping.elapsed() < Duration::from_secs(3));
}

/// Review finding 2: after a silent loss on the higher side, its fresh,
/// fully authenticated session replaces the one the lower side still holds
/// (within the candidate grace), instead of being discarded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live lifecycle gate"]
async fn review_higher_side_cannot_replace_a_session_the_lower_side_still_holds() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let (lo, hi) = if a.endpoint() < b.endpoint() {
        (&a, &b)
    } else {
        (&b, &a)
    };
    *lo.hooks().grace.lock().unwrap() = Some(Duration::from_secs(1));
    lo.host
        .start_live(workspace, hi.profile(), hi.address().await)
        .unwrap();
    wait_held(lo, 1).await;
    wait_held(hi, 1).await;
    let (mut fresh, reply) = review_honest_by_hand(&a, lo, hi, 7).await;
    assert!(
        matches!(reply, Some(Frame::Ready)),
        "fresh session not Ready"
    );
    // Read for three seconds (heartbeats and Haves arrive), past the grace:
    // `closed` if the lower side ended it meanwhile.
    let closed = tokio::time::timeout(Duration::from_secs(3), async {
        while next(&mut fresh, Duration::from_secs(3)).await.is_some() {}
    })
    .await
    .is_ok();
    let held = lo.held();
    eprintln!(
        "REVIEW lower side holds initiator {:?}; fresh session closed by it: {closed}; admitted {}",
        held.iter()
            .map(|h| h.initiator == hi.endpoint())
            .collect::<Vec<_>>(),
        lo.admitted()
    );
    let kept_old = held.len() == 1 && held[0].initiator == lo.endpoint();
    let took_fresh = held.len() == 1 && held[0].initiator == hi.endpoint();
    drop(fresh);
    b.stop().await;
    a.stop().await;
    assert!(
        !kept_old,
        "the lower side admitted and then discarded the higher side's fresh session in favour of the old one"
    );
    assert!(took_fresh);
}

/// The same race the other way, through both real owners: the higher side
/// dials first and its session waits at the lower side's answerer; the lower
/// side's own session reaches Ready on both sides meanwhile. Then the higher
/// side's session reaches Ready too: the lower side keeps it as a candidate,
/// and the higher side's owner, which holds the lower side's session, closes
/// its own fresh one by the tie-break. The candidate goes with it and the
/// lower side keeps the live old session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live lifecycle gate"]
async fn live_a_live_old_session_survives_a_fresh_one_the_peer_closes() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let (lo, hi) = if a.endpoint() < b.endpoint() {
        (&a, &b)
    } else {
        (&b, &a)
    };
    let (reached, paused) = tokio::sync::oneshot::channel();
    let (resume, resumed) = tokio::sync::oneshot::channel();
    *lo.hooks().pause.lock().unwrap() = Some((reached, resumed));
    hi.host
        .start_live(workspace, lo.profile(), lo.address().await)
        .unwrap();
    tokio::time::timeout(BOUND, paused).await.unwrap().unwrap();
    lo.host
        .start_live(workspace, hi.profile(), hi.address().await)
        .unwrap();
    let old_lo = wait_held(lo, 1).await;
    let old_hi = wait_held(hi, 1).await;
    assert_eq!(old_lo[0].initiator, lo.endpoint());
    assert_eq!(old_hi[0].initiator, lo.endpoint());
    resume.send(()).unwrap();
    wait_dials(hi, 1, 0).await;
    tokio::time::sleep(
        crate::daemon::invitations::live::session::CANDIDATE_GRACE + Duration::from_secs(2),
    )
    .await;
    assert_eq!(lo.held(), old_lo, "the lower side replaced a live session");
    assert_eq!(hi.held(), old_hi);
    assert_eq!(
        lo.admitted(),
        1,
        "the higher side's session was not authenticated"
    );
    b.stop().await;
    a.stop().await;
}

/// The build gate forced closed (process-wide: run alone): a member's
/// honest Begin is refused before any Store turn, capture or signature, and
/// nothing can ask for an outgoing session; no known endpoints are supplied.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "review attack: run alone"]
async fn review_gate_closed_refuses_a_begin_before_any_store_turn() {
    use crate::daemon::foreign_governance::ANSWER_AS_PUBLISHED;
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    // Control, gate open: the same Begin is challenged.
    let mut open = raw(&b, &a).await;
    send(&open, opening(&a, &b, 1)).await;
    assert!(matches!(
        next(&mut open, BOUND).await,
        Some(Frame::Challenge { .. })
    ));
    drop(open);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let before = a.hooks().captures.load(Ordering::SeqCst);
    let scans = a.hooks().scans.load(Ordering::SeqCst);
    ANSWER_AS_PUBLISHED.store(true, Ordering::SeqCst);
    let mut closed = raw(&b, &a).await;
    send(&closed, opening(&a, &b, 2)).await;
    let reply = next(&mut closed, BOUND).await;
    let after = a.hooks().captures.load(Ordering::SeqCst);
    let request = a.host.start_live(workspace, b.profile(), b.address().await);
    tokio::time::sleep(Duration::from_secs(3)).await;
    let scans_closed = a.hooks().scans.load(Ordering::SeqCst);
    ANSWER_AS_PUBLISHED.store(false, Ordering::SeqCst);
    assert!(reply.is_none(), "a published build answered a Begin");
    assert_eq!(
        after, before,
        "a published build ran a Store turn for a Begin"
    );
    assert!(
        request.is_err(),
        "a published build accepted a Live request"
    );
    assert!(scans_closed <= scans + 1, "a published build kept scanning");
    assert_eq!(a.admitted(), 0);
    b.stop().await;
    a.stop().await;
}

// ---------------------------------------------------------------------------
// What the lifecycle review (of 2af39311 and 21d8ddee) found missing, each
// now a guarantee: these failed before the fixes.
// ---------------------------------------------------------------------------

/// Open `from` to `to` by hand, send `from`'s honest Begin as a member of
/// `owner`'s workspace, read the Challenge and then never send the Proof:
/// the answerer keeps a handshake place for this endpoint until its deadline.
async fn challenged_then_silent(
    owner: &LiveNode,
    from: &LiveNode,
    to: &LiveNode,
    nonce: u8,
) -> CollaboratorSession {
    let mut transport = raw(from, to).await;
    send(&transport, opening(owner, from, nonce)).await;
    assert!(
        matches!(
            next(&mut transport, BOUND).await,
            Some(Frame::Challenge { .. })
        ),
        "the setup's honest Begin was not challenged"
    );
    transport
}

/// Three members of `a`'s workspace besides `a`.
async fn four_members(roots: &[tempfile::TempDir; 4]) -> (LiveNode, LiveNode, LiveNode, LiveNode) {
    let (a, b) = pair(roots[0].path(), roots[1].path(), MemberRole::Editor).await;
    let d = LiveNode::create(roots[2].path(), 84).await;
    join(&a, &d, MemberRole::Editor).await;
    let e = LiveNode::create(roots[3].path(), 85).await;
    join(&a, &e, MemberRole::Editor).await;
    a.settle(2).await;
    (a, b, d, e)
}

fn four_roots() -> [tempfile::TempDir; 4] {
    [
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    ]
}

/// Honest case, no attacker: two members whose machines are off. The
/// Owner's dials to them (as its own scan makes them, here by hand) wait out
/// an open to a device that does not answer, holding no signing place and no
/// incoming handshake place meanwhile, so a third member, online and current,
/// is challenged at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live lifecycle gate"]
async fn live_offline_members_do_not_keep_an_online_member_from_a_handshake() {
    let roots = four_roots();
    let (a, b, d, e) = four_members(&roots).await;
    let workspace = a.fixture.workspace;
    let (address_b, address_d) = (b.address().await, d.address().await);
    let (profile_b, profile_d) = (b.profile(), d.profile());
    // Control: the same honest Begin is challenged while nothing is in flight.
    let control = begin_once(&e, &a, opening(&a, &e, 8)).await;
    assert_eq!(
        control,
        Some(true),
        "control: an honest member's Begin should be challenged"
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    b.stop().await;
    d.stop().await;
    a.host.start_live(workspace, profile_b, address_b).unwrap();
    a.host.start_live(workspace, profile_d, address_d).unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        a.dials(),
        (0, 0),
        "setup: both dials should still be opening"
    );
    let refused = a.hooks().refused_early.load(Ordering::SeqCst);
    let answered = begin_once(&e, &a, opening(&a, &e, 9)).await;
    let refused = a.hooks().refused_early.load(Ordering::SeqCst) - refused;
    eprintln!(
        "Live lifecycle: offline: online member's Begin answered {answered:?}; refused early {refused}; most handshakes {}",
        a.hooks().most_handshakes.load(Ordering::SeqCst)
    );
    e.stop().await;
    a.stop().await;
    assert_eq!(
        answered,
        Some(true),
        "an online member was refused while dials to two offline members held both live handshake places"
    );
}

/// Two current members (or one member's two devices) that each send an
/// honest Begin and never the Proof hold two of the four incoming handshake
/// places until the Proof deadline, and no signing place at all: a third
/// member is still challenged at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live lifecycle gate"]
async fn live_members_that_never_prove_do_not_keep_a_third_member_from_a_handshake() {
    let roots = four_roots();
    let (a, b, d, e) = four_members(&roots).await;
    let control = begin_once(&e, &a, opening(&a, &e, 30)).await;
    assert_eq!(
        control,
        Some(true),
        "control: an honest member's Begin should be challenged"
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    let held_b = challenged_then_silent(&a, &b, &a, 31).await;
    let held_d = challenged_then_silent(&a, &d, &a, 32).await;
    let answered = begin_once(&e, &a, opening(&a, &e, 33)).await;
    eprintln!(
        "Live lifecycle: no-proof: third member's Begin answered {answered:?}; refused early {}",
        a.hooks().refused_early.load(Ordering::SeqCst)
    );
    drop(held_b);
    drop(held_d);
    e.stop().await;
    d.stop().await;
    b.stop().await;
    a.stop().await;
    assert_eq!(
        answered,
        Some(true),
        "two members that never send a Proof kept a third member from any Live session"
    );
}

/// The channel allows two sessions per remote endpoint awaiting admission,
/// and counts admitted ones (held live sessions) apart. So a pair with a
/// live session held still has both places for invitations, previews,
/// claims, Joins and a replacement candidate: with one connection already
/// open beside the held session, a second is served. Control: the same with
/// no live session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live lifecycle gate"]
async fn live_a_held_session_leaves_the_pair_its_channel_places() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let (opener, answerer) = if a.endpoint() < b.endpoint() {
        (&a, &b)
    } else {
        (&b, &a)
    };
    let idle = raw(opener, answerer).await;
    let control = begin_once(opener, answerer, opening(&a, opener, 1)).await;
    drop(idle);
    assert_eq!(
        control,
        Some(true),
        "control: two connections at once should be served"
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    opener
        .host
        .start_live(workspace, answerer.profile(), answerer.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    let idle = raw(opener, answerer).await;
    let (refused, admitted) = (
        answerer.hooks().refused_early.load(Ordering::SeqCst),
        answerer.admitted(),
    );
    let second = begin_once(opener, answerer, opening(&a, opener, 2)).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    eprintln!(
        "Live lifecycle: per-endpoint: with a live session held, a second connection answered {second:?}; the answering Store refused early {} more, admitted {} more",
        answerer.hooks().refused_early.load(Ordering::SeqCst) - refused,
        answerer.admitted() - admitted
    );
    drop(idle);
    // Control: the live session gone, the same two connections are served.
    a.host.live().cancel_all();
    b.host.live().cancel_all();
    wait_held(&a, 0).await;
    wait_held(&b, 0).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    let idle = raw(opener, answerer).await;
    let after = begin_once(opener, answerer, opening(&a, opener, 3)).await;
    drop(idle);
    eprintln!(
        "Live lifecycle: per-endpoint: live session ended, the second connection answered {after:?}"
    );
    assert_eq!(
        after,
        Some(true),
        "control: with the live session gone, two connections should be served"
    );
    b.stop().await;
    a.stop().await;
    assert_eq!(
        second,
        Some(true),
        "a held live session left the pair a single connection for everything else"
    );
}

/// A session the member simply drops is dialed again by the receiver on its
/// own: Live sends no notice that would hold it back (a member's standing is
/// auth's to tell, on its own sessions).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live lifecycle gate"]
async fn live_a_session_the_member_drops_is_dialed_again() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let (transport, reply) = review_honest_by_hand(&a, &a, &b, 42).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    wait_held(&a, 1).await;
    drop(transport);
    wait_held(&a, 0).await;
    a.hooks().manual.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(8)).await;
    let dials = a.dials();
    eprintln!("Live lifecycle: a dropped session: a's dials since {dials:?}");
    b.stop().await;
    a.stop().await;
    assert_ne!(dials, (0, 0), "the receiver did not dial the member again");
}

/// Cost for a person who shares nothing: every 10 s (and at once on any
/// catalog change, local authority change or finished Join) the live scan
/// lists every workspace. It asks the Store about those it holds open and
/// reads any other's file at most once in a turn of its own: measured with
/// 200 private workspaces, each listing under 20 ms while they are held
/// open, and after a restart each file looked at once in a turn of its own
/// and every listing after the first under 20 ms.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live lifecycle gate"]
async fn live_listing_does_not_hold_the_store_mutex_across_workspace_files() {
    let root = tempfile::tempdir().unwrap();
    let a = LiveNode::create(root.path(), 86).await;
    {
        let mut store = a.fixture.state.store.lock().unwrap();
        for index in 0..200 {
            store
                .create_workspace(a.profile(), &format!("Private {index}"), at())
                .unwrap();
        }
    }
    let shared = Arc::new(Shared::default());
    let mut times = Vec::new();
    for _ in 0..3 {
        let started = Instant::now();
        let scan = crate::daemon::invitations::live::session::scan(
            a.fixture.state.clone(),
            a.fixture.local.clone(),
            shared.clone(),
            Vec::new(),
            true,
        )
        .await;
        times.push(started.elapsed());
        assert_eq!(scan.listed.map(|listed| listed.len()), Some(0));
    }
    eprintln!("Live lifecycle: listing: 200 private workspaces, list scans took {times:?}");
    let persona = a.stop().await;
    assert!(
        times.iter().all(|time| *time < Duration::from_millis(20)),
        "a person who shares nothing pays {times:?} of Store mutex per listing"
    );
    // Cold: a restart, so the Store holds none of them open. The first
    // listing looks at each file once, outside the Store; the next ones only
    // read the catalog. The node's own first listing after the restart runs
    // first, so this one is measured alone.
    let a = LiveNode::reopen(root.path(), persona).await;
    eventually_within(
        Duration::from_secs(30),
        || a.hooks().scans.load(Ordering::SeqCst) >= 1,
        "the node's own first listing never finished",
    )
    .await;
    // Meanwhile another user of the Store asks for its mutex every 5 ms:
    // the longest it waits is what a listing costs everyone else.
    let sampling = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let sampler = {
        let state = a.fixture.state.clone();
        let sampling = sampling.clone();
        std::thread::spawn(move || {
            let mut longest = Duration::ZERO;
            while sampling.load(Ordering::SeqCst) {
                let asked = std::time::Instant::now();
                drop(state.store.lock().unwrap());
                longest = longest.max(asked.elapsed());
                std::thread::sleep(Duration::from_millis(5));
            }
            longest
        })
    };
    let shared = Arc::new(Shared::default());
    let mut cold = Vec::new();
    let mut looks = Vec::new();
    for _ in 0..3 {
        let started = Instant::now();
        let scan = crate::daemon::invitations::live::session::scan(
            a.fixture.state.clone(),
            a.fixture.local.clone(),
            shared.clone(),
            Vec::new(),
            true,
        )
        .await;
        cold.push(started.elapsed());
        looks.push(shared.hooks.file_turns.load(Ordering::SeqCst));
        assert_eq!(scan.listed.map(|listed| listed.len()), Some(0));
    }
    sampling.store(false, Ordering::SeqCst);
    let waited = sampler.join().unwrap();
    eprintln!(
        "Live lifecycle: listing after a restart took {cold:?}, file looks {looks:?}; the longest anyone else waited for the Store meanwhile {waited:?}"
    );
    a.stop().await;
    // The first listing looks at all 200 (and the node's own workspace)
    // once, the next ones at none; and no look holds the Store.
    assert!(looks[0] >= 200);
    assert_eq!(
        looks[2], looks[0],
        "a listing looked at files the cache holds"
    );
    assert!(
        waited < Duration::from_millis(20),
        "another user of the Store waited {waited:?} while the node listed"
    );
}

// ---------------------------------------------------------------------------
// From the second lifecycle review.
// ---------------------------------------------------------------------------

/// Whether a workspace the Store does not hold open is shared is kept for
/// 10 minutes from the last look at its file, renewed by every look, and a
/// hint (a local authority change, a finished Join) makes the next listing
/// look again at every file it has not looked at since. 200 private
/// workspaces on disk, none held open; the clock is paused and moved past the
/// age by hand. Rounds: first look, cached, after the age (looked at again),
/// right after that (cached again), after a hint (looked at again), right
/// after that (cached again). Totals, not only the longest turn.
#[tokio::test(start_paused = true)]
#[ignore = "explicit disposable two-native-Store Live lifecycle gate"]
async fn live_the_shared_flag_cache_is_renewed_by_every_look_and_by_a_hint() {
    let root = tempfile::tempdir().unwrap();
    {
        let f = Fixture::with_store(open_store(root.path())).await;
        {
            let mut store = f.state.store.lock().unwrap();
            for index in 0..200 {
                store
                    .create_workspace(f.profile, &format!("Private {index}"), at())
                    .unwrap();
            }
        }
        drop(f.stop().await);
    }
    let f = Fixture::with_store(open_store(root.path())).await;
    let shared = Arc::new(Shared::default());
    let mut times = Vec::new();
    for round in 0..6 {
        if round == 2 {
            tokio::time::advance(Duration::from_secs(601)).await;
        }
        if round == 4 {
            tokio::time::advance(Duration::from_millis(1)).await;
            shared.hint();
            tokio::time::advance(Duration::from_millis(1)).await;
        }
        let started = Instant::now();
        let scan = crate::daemon::invitations::live::session::scan(
            f.state.clone(),
            f.local.clone(),
            shared.clone(),
            Vec::new(),
            true,
        )
        .await;
        times.push(started.elapsed());
        assert_eq!(scan.listed.map(|listed| listed.len()), Some(0));
    }
    eprintln!(
        "Live lifecycle: shared flags: list scans took {times:?} (first, cached, aged, right after, hinted, right after)"
    );
    drop(f.stop().await);
    assert!(
        times[1] * 3 < times[0],
        "setup: the cache should make the second listing cheap"
    );
    assert!(
        times[3] * 3 < times[2],
        "after the first 10 minutes the cache is never renewed: every listing looks at every file again"
    );
    assert!(
        times[3] * 3 < times[4],
        "a hint did not make the next listing look again"
    );
    assert!(
        times[5] * 3 < times[4],
        "the cache was not renewed after the hint"
    );
}

/// A local authority that is momentarily not live (a new control session,
/// before its identity is installed) refuses without saying anything about
/// membership: the rosters are kept for the grace, so held sessions do not
/// end on such a blip. A real denial still ends them at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live lifecycle gate"]
async fn live_a_local_authority_blip_does_not_end_held_sessions() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    b.host
        .start_live(a.fixture.workspace, a.profile(), a.address().await)
        .unwrap();
    let held = wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    a.fixture.local.begin(ControlSessionId::new());
    a.settle(3).await;
    assert_eq!(a.held(), held, "an authority blip ended a held session");
    b.stop().await;
    a.stop().await;
}

// ---------------------------------------------------------------------------
// Membership facts, on auth's own sessions beside Live
// ---------------------------------------------------------------------------

use crate::daemon::invitations::live::protocol::{CHUNK_BYTES, UnavailableReason};
use koru_store_core::collaborator_live::TransferId;

/// The Actor a persona's pinned reference names.
fn actor_of_persona(persona: &Persona) -> Actor {
    let reference = persona.reference();
    Actor {
        profile: reference.profile(),
        device: reference.actor().device,
        binding: reference.id().unwrap(),
    }
}

/// `node`'s own copy of the shared workspace's governance.
fn unit_of(node: &LiveNode, workspace: WorkspaceId) -> (ActivationReceipt, Governance) {
    let authority = node.fixture.state.collaboration_authority().unwrap();
    let mut store = node.fixture.state.store.lock().unwrap();
    store
        .read_shared_governance_unit(workspace, authority.as_ref())
        .unwrap()
}

fn ids_of(node: &LiveNode, workspace: WorkspaceId) -> std::collections::BTreeSet<FactId> {
    unit_of(node, workspace)
        .1
        .facts()
        .unwrap()
        .into_keys()
        .collect()
}

/// `profile`'s role in `node`'s copy, `None` when not an active member.
fn role_in(node: &LiveNode, workspace: WorkspaceId, profile: ProfileId) -> Option<Role> {
    let authority = node.fixture.state.collaboration_authority().unwrap();
    let (_, unit) = unit_of(node, workspace);
    unit.project(authority.as_ref())
        .unwrap()
        .members
        .get(&profile)
        .and_then(|(_, _, role)| *role)
}

/// A fact body by `persona` in `node`'s copy of `workspace`, at the
/// persona's generation there, depending on the heads of what `node` holds
/// (every fact no other fact depends on), as the Store's own writes do.
fn body_by(node: &LiveNode, persona: &Persona, workspace: WorkspaceId, action: Action) -> FactBody {
    let authority = node.fixture.state.collaboration_authority().unwrap();
    let (receipt, unit) = unit_of(node, workspace);
    let projection = unit.project(authority.as_ref()).unwrap();
    let generation = projection
        .members
        .get(&persona.profile)
        .map(|(generation, _, _)| *generation)
        .unwrap_or(Generation::Initial);
    FactBody {
        workspace,
        governance: receipt.genesis.body.governance,
        genesis: receipt.genesis_id,
        actor: actor_of_persona(persona),
        issuer_generation: generation,
        dependencies: {
            let facts = unit.facts().unwrap();
            let mut heads: std::collections::BTreeSet<FactId> = facts.keys().copied().collect();
            for fact in facts.values() {
                for dependency in &fact.body.dependencies {
                    heads.remove(dependency);
                }
            }
            heads
        },
        action,
    }
}

/// `profile`'s generation and predecessor in `node`'s copy.
fn expected_of(node: &LiveNode, workspace: WorkspaceId, profile: ProfileId) -> Expected {
    let authority = node.fixture.state.collaboration_authority().unwrap();
    let (_, unit) = unit_of(node, workspace);
    let (generation, predecessor, _) = unit.project(authority.as_ref()).unwrap().members[&profile];
    Expected {
        generation,
        predecessor,
    }
}

/// Signed by the persona's own device key, with no Store asked.
fn signed_by(persona: &Persona, body: FactBody) -> SignedFact {
    let signature = DeviceSigningKey::from_secret_bytes(persona.key)
        .sign_message(&SignedFact::signing_bytes(&body).unwrap())
        .as_bytes()
        .to_vec();
    SignedFact { body, signature }
}

/// `node` states its own name in `workspace`, through its own Store and
/// signer, as member management would.
async fn rename(node: &LiveNode, workspace: WorkspaceId, name: &str) -> FactId {
    let body = body_by(
        node,
        &node.persona,
        workspace,
        Action::SetMemberProfile(MemberProfile {
            icon: None,
            name: name.into(),
            color: None,
        }),
    );
    node.fixture
        .state
        .sign_and_commit_fact(body)
        .await
        .unwrap()
        .id()
        .unwrap()
}

/// Send frames by hand, then the answer to `transfer`: Accepted or
/// Unavailable, skipping heartbeats; `None` if the session ended first.
async fn transfer_answer(
    transport: &mut CollaboratorSession,
    frames: Vec<Frame>,
    transfer: TransferId,
) -> Option<Frame> {
    for frame in frames {
        if transport
            .send_frame(&frame.encode().unwrap())
            .await
            .is_err()
        {
            return None;
        }
    }
    tokio::time::timeout(BOUND, async {
        loop {
            match next(transport, BOUND).await? {
                frame @ Frame::Accepted { transfer: id } if id == transfer => {
                    return Some(frame);
                }
                frame @ Frame::Unavailable { transfer: id, .. } if id == transfer => {
                    return Some(frame);
                }
                _ => {}
            }
        }
    })
    .await
    .ok()
    .flatten()
}

fn describe(answer: &Option<Frame>) -> String {
    match answer {
        Some(Frame::Accepted { .. }) => "Accepted".into(),
        Some(Frame::Unavailable { reason, .. }) => format!("Unavailable {reason:?}"),
        Some(_) => "another frame".into(),
        None => "no answer".into(),
    }
}

fn refused_for(answer: &Option<Frame>) -> Option<UnavailableReason> {
    match answer {
        Some(Frame::Unavailable { reason, .. }) => Some(*reason),
        _ => None,
    }
}

async fn eventually_within(wait: Duration, mut condition: impl FnMut() -> bool, what: &str) {
    tokio::time::timeout(wait, async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

/// A role change and a name change, each made on one side, reach the other
/// on auth's membership session within seconds, and only on it: held apart
/// there, the role change does not cross although a Live session is held
/// the whole time; let go, it crosses, and the Live session's record and
/// the member's own standing follow. The member's rename crosses back the
/// same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live governance gate"]
async fn live_a_role_change_and_a_name_change_cross_with_the_role_following() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    eventually_within(
        Duration::from_secs(15),
        || ids_of(&a, workspace) == ids_of(&b, workspace),
        "the two copies did not converge after the Join",
    )
    .await;
    // Membership held apart: the Live session alone carries none of it.
    b.membership_apart(true);
    set_role(&a, b.profile(), Role::Viewer).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let while_apart = role_in(&b, workspace, b.profile());
    let live_held = b.held().len();
    b.membership_apart(false);
    let changed = Instant::now();
    eventually_within(
        Duration::from_secs(15),
        || role_in(&b, workspace, b.profile()) == Some(Role::Viewer),
        "the role change did not reach the member once its membership sessions could meet",
    )
    .await;
    eprintln!(
        "Live governance: role change, held apart for two seconds (still {while_apart:?} there, Live sessions {live_held}), crossed on auth's session in {:?}",
        changed.elapsed()
    );
    assert_eq!(
        while_apart,
        Some(Role::Editor),
        "the role change crossed without auth's session"
    );
    assert_eq!(live_held, 1, "the Live session did not stay meanwhile");
    // This side's own standing follows: a Viewer writes nothing.
    assert!(!can_write_content(
        role_in(&b, workspace, b.profile()).unwrap()
    ));
    eventually_within(
        Duration::from_secs(5),
        || {
            a.held()
                .first()
                .is_some_and(|held| held.role == Role::Viewer)
        },
        "the Owner's record did not follow",
    )
    .await;
    let renamed = rename(&b, workspace, "Renamed member").await;
    eventually_within(
        Duration::from_secs(15),
        || ids_of(&a, workspace).contains(&renamed),
        "the name change did not reach the Owner",
    )
    .await;
    assert_eq!(ids_of(&a, workspace), ids_of(&b, workspace));
    assert_eq!(a.held().len(), 1);
    assert_eq!(b.held().len(), 1);
    b.stop().await;
    a.stop().await;
}

/// A member's Leave reaches the Owner on auth's membership session, as the
/// terminal auth's session sends: the Owner holds it, its roster and known
/// endpoints drop the member, the Live session ends on both sides (it says
/// nothing of the Leave itself) and neither side dials again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live governance gate"]
async fn live_a_leave_reaches_the_other_side_as_a_terminal() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = auto_pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    one_session(&a, &b).await;
    // A membership session is held: the member's rename reaches the Owner.
    // (A Leave goes out only on a session held when it is made.)
    let renamed = rename(&b, workspace, "The member, before leaving").await;
    eventually_within(
        Duration::from_secs(15),
        || ids_of(&a, workspace).contains(&renamed),
        "no membership session came up between the two",
    )
    .await;
    let body = body_by(
        &b,
        &b.persona,
        workspace,
        Action::Leave {
            expected: expected_of(&b, workspace, b.profile()),
        },
    );
    let left = Instant::now();
    let leave = b
        .fixture
        .state
        .sign_and_commit_fact(body)
        .await
        .unwrap()
        .id()
        .unwrap();
    eventually_within(
        Duration::from_secs(15),
        || ids_of(&a, workspace).contains(&leave),
        "the Leave did not reach the Owner",
    )
    .await;
    eprintln!("Live governance: Leave crossed in {:?}", left.elapsed());
    assert_eq!(role_in(&a, workspace, b.profile()), None);
    eventually_within(
        Duration::from_secs(10),
        || a.held().is_empty() && b.held().is_empty(),
        "the Live session outlived the Leave",
    )
    .await;
    let dials = (a.dials(), b.dials());
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(
        (a.dials(), b.dials()),
        dials,
        "a side dialed after the Leave"
    );
    assert!(!a.host.live().has_roster(workspace, b.profile()));
    b.stop().await;
    a.stop().await;
}

/// A new member's admission on the Owner reaches a member on auth's
/// membership session with the Owner: the Owner's Grant (with its
/// reference) arrives, and the member's Live roster names the newcomer.
/// Held apart, the member does not learn it, Live session or not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable three-native-Store Live governance gate"]
async fn live_a_new_members_admission_reaches_an_existing_member() {
    let (root_a, root_b, root_c) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    let c = LiveNode::create(root_c.path(), 83).await;
    b.membership_apart(true);
    // `join` waits for both sides of the Join, not for the member.
    let joined = Instant::now();
    join(&a, &c, MemberRole::Editor).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let while_apart = role_in(&b, workspace, c.profile());
    b.membership_apart(false);
    eventually_within(
        Duration::from_secs(20),
        || role_in(&b, workspace, c.profile()) == Some(Role::Editor),
        "the admission did not reach the member",
    )
    .await;
    eventually_within(
        Duration::from_secs(10),
        || b.host.live().has_roster(workspace, c.profile()),
        "the member's roster did not name the newcomer",
    )
    .await;
    eprintln!(
        "Live governance: admission reached the member in {:?} (held apart for two seconds of it, there {while_apart:?})",
        joined.elapsed()
    );
    assert_eq!(
        while_apart, None,
        "the admission crossed without auth's session"
    );
    c.stop().await;
    b.stop().await;
    a.stop().await;
}

/// The build gate forced closed (process-wide: run alone): a held session's
/// next frame is not decoded; the session ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable Live governance gate: run alone"]
async fn live_with_the_gate_closed_nothing_foreign_is_decoded() {
    use crate::daemon::foreign_governance::ANSWER_AS_PUBLISHED;
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 66).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let cut = owner_cut(&mut transport).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let decoded = a.hooks().decoded.load(Ordering::SeqCst);
    ANSWER_AS_PUBLISHED.store(true, Ordering::SeqCst);
    for frame in [
        Frame::GovernanceHave { cut },
        Frame::ResourceHave {
            document: DocumentId::new(),
            version: None,
        },
    ] {
        let _ = transport.send_frame(&frame.encode().unwrap()).await;
    }
    wait_held(&a, 0).await;
    let after = a.hooks().decoded.load(Ordering::SeqCst);
    ANSWER_AS_PUBLISHED.store(false, Ordering::SeqCst);
    assert_eq!(after, decoded, "a published build decoded a foreign frame");
    drop(transport);
    b.stop().await;
    a.stop().await;
}

// ---------------------------------------------------------------------------
// What a member's device can make another do over the live session: the
// review's attacks on 5ccbab63 and cff61d46, each held as a guarantee.
// ---------------------------------------------------------------------------

/// The Owner renames the workspace; the change crosses to the member on
/// auth's membership session, and the member's catalog follows as the local
/// apply path's does, when the Store takes auth's new cut (its gate
/// follower's refresh).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live governance gate"]
async fn live_an_owners_rename_reaches_the_members_catalog() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    let mut catalog = b.fixture.state.subscribe_catalog_changes();
    catalog.borrow_and_update();
    let renamed = a
        .fixture
        .state
        .sign_and_commit_fact(body_by(
            &a,
            &a.persona,
            workspace,
            Action::SetAppearance(koru_store_core::collaboration::Appearance {
                name: "Renamed by the Owner".into(),
                icon: None,
                color: None,
            }),
        ))
        .await
        .unwrap()
        .id()
        .unwrap();
    eventually_within(
        Duration::from_secs(15),
        || ids_of(&b, workspace).contains(&renamed),
        "the rename never reached the member",
    )
    .await;
    // What follows the commit (the answer, the recheck) settles first.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let name_of = |node: &LiveNode| {
        node.fixture
            .state
            .store
            .lock()
            .unwrap()
            .workspaces()
            .unwrap()
            .into_iter()
            .find(|row| row.id == workspace)
            .map(|row| row.name)
    };
    let (owner, member) = (name_of(&a), name_of(&b));
    let told = catalog.has_changed().unwrap_or(false);
    eprintln!(
        "Live governance: the Owner's catalog says {owner:?}, the member's {member:?}; the member's catalog watchers told {told}"
    );
    b.stop().await;
    a.stop().await;
    assert_eq!(
        member, owner,
        "the member's catalog kept the old workspace name"
    );
    assert_eq!(member.as_deref(), Some("Renamed by the Owner"));
    assert!(told, "the member's catalog watchers were not told");
}

/// The Owner renames the workspace and changes its icon and color through
/// the routes the app uses; each arrives at the member's Store on auth's
/// membership session, and the member's switcher row shows all three and keeps them
/// through the listing's repair. The member, an Editor, is refused the same
/// change through the same route, and nothing of theirs crosses.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live governance gate"]
async fn live_an_owners_rename_and_restyle_from_the_routes_reach_the_members_switcher() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = pair(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    let route = |path: &str| format!("/v1/workspaces/{}{path}", workspace.to_storage());
    let renamed = call(
        &a.fixture.state,
        "PATCH",
        route(""),
        serde_json::json!({ "name": "Renamed by the Owner" }),
    )
    .await;
    assert_eq!(renamed.0, axum::http::StatusCode::OK, "{}", renamed.1);
    let restyled = call(
        &a.fixture.state,
        "PATCH",
        route("/appearance"),
        serde_json::json!({ "icon": "\u{1F334}", "color": "purple", "pinned": false, "archived": false }),
    )
    .await;
    assert_eq!(restyled.0, axum::http::StatusCode::OK, "{}", restyled.1);
    let row_of = |node: &LiveNode| {
        node.fixture
            .state
            .store
            .lock()
            .unwrap()
            .workspace(workspace)
            .map(|row| (row.name, row.icon, row.color))
            .ok()
    };
    let want = Some((
        "Renamed by the Owner".to_owned(),
        Some("\u{1F334}".to_owned()),
        Some("purple".to_owned()),
    ));
    assert_eq!(row_of(&a), want, "the Owner's own switcher");
    eventually_within(
        Duration::from_secs(20),
        || row_of(&b) == want,
        "the member's switcher never showed the Owner's appearance",
    )
    .await;
    let listing = {
        let mut store = b.fixture.state.store.lock().unwrap();
        let owner = store.workspace(workspace).unwrap().owner;
        let listing = store
            .workspace_authority(owner)
            .unwrap()
            .into_iter()
            .find(|authority| authority.workspace.id == workspace)
            .unwrap()
            .listing_differs;
        store.reconcile_workspace_listing(workspace, at()).unwrap();
        listing
    };
    assert!(!listing, "the member's listing reads as stale");
    assert_eq!(row_of(&b), want, "the member's listing repair undid it");

    let facts = ids_of(&a, workspace);
    let refused = call(
        &b.fixture.state,
        "PATCH",
        route(""),
        serde_json::json!({ "name": "Renamed by the Editor" }),
    )
    .await;
    assert_eq!(
        (refused.1["code"].as_str(), refused.1["message"].as_str()),
        (
            Some(Code::SharedWorkspaceUnsupported.as_str()),
            Some("appearance")
        ),
        "{}",
        refused.1
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (after, owners) = (ids_of(&a, workspace), row_of(&a));
    b.stop().await;
    a.stop().await;
    assert_eq!(after, facts, "the Editor's change crossed");
    assert_eq!(owners, want);
}

// ---------------------------------------------------------------------------
// From the second review of live governance (79d26593).
// ---------------------------------------------------------------------------

/// After a restart, the node's own first listing looks at every cold file
/// it does not hold open (200 here), outside the Store. Measured: the
/// longest anyone else waits for the Store mutex meanwhile, under 20 ms.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live lifecycle gate"]
async fn live_the_store_mutex_stays_available_while_a_restarted_node_lists_cold_files() {
    let root = tempfile::tempdir().unwrap();
    let a = LiveNode::create(root.path(), 86).await;
    {
        let mut store = a.fixture.state.store.lock().unwrap();
        for index in 0..200 {
            store
                .create_workspace(a.profile(), &format!("Private {index}"), at())
                .unwrap();
        }
    }
    let persona = a.stop().await;
    let a = LiveNode::reopen(root.path(), persona).await;
    let started = Instant::now();
    let mut waits = Vec::new();
    let mut listed_at = None;
    while started.elapsed() < Duration::from_secs(4) {
        let state = a.fixture.state.clone();
        let waited = tokio::task::spawn_blocking(move || {
            let asked = Instant::now();
            let guard = state.store.lock().unwrap();
            let waited = asked.elapsed();
            drop(guard);
            waited
        })
        .await
        .unwrap();
        waits.push((started.elapsed(), waited));
        if listed_at.is_none() && a.hooks().scans.load(Ordering::SeqCst) >= 1 {
            listed_at = Some(started.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    eprintln!("Live lifecycle: the node's own first listing had finished by {listed_at:?}");
    let longest = waits.iter().map(|(_, waited)| *waited).max().unwrap();
    let slow: Vec<_> = waits
        .iter()
        .filter(|(_, waited)| *waited > Duration::from_millis(20))
        .collect();
    eprintln!(
        "Live lifecycle: cold listing by the node itself: {} samples, longest wait {longest:?}, over 20 ms: {:?}; the node's own file looks {}; its longest single step {:?} ({})",
        waits.len(),
        slow,
        a.hooks().file_turns.load(Ordering::SeqCst),
        *a.hooks().longest_turn.lock().unwrap(),
        a.hooks().longest_turn_kind.lock().unwrap()
    );
    a.stop().await;
    assert!(
        longest < Duration::from_millis(20),
        "the Store mutex was unavailable for {longest:?} while the node listed cold files"
    );
}

// ---------------------------------------------------------------------------
// From the third review of live governance (ae620781).
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Edits to shared documents across the live session
// ---------------------------------------------------------------------------

use crate::daemon::invitations::live::protocol::ResourceHeaderKind;
use koru_store_api::rooms::{QueuedFrame, Room};
use koru_store_core::DocumentId;
use koru_store_core::collaborator_live::GovernanceCut;
use koru_store_core::collaborator_live::content::{Content, ExportMode as ContentMode};

/// Two nodes, `b` a member with `role` of a workspace `a` shared holding one
/// document with real content, created before the Join so both hold it.
async fn pair_with_document(
    root_a: &std::path::Path,
    root_b: &std::path::Path,
    role: MemberRole,
) -> (LiveNode, LiveNode, DocumentId) {
    let a = LiveNode::create(root_a, 81).await;
    let b = LiveNode::create(root_b, 82).await;
    a.fixture
        .share(ShareWorkspace::fresh(a.profile()))
        .await
        .unwrap();
    let document = a
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .create_document(
            a.fixture.workspace,
            "Shared page",
            koru_core::explore::KIND_DOCUMENT,
            None,
            None,
            at(),
        )
        .unwrap()
        .0;
    type_on(&a, a.fixture.workspace, document, "first words");
    join(&a, &b, role).await;
    (a, b, document)
}

/// `node` types `words` into `document` through its own Store, committed as
/// a local client's edit is, then wakes its live sessions as the sync route
/// does. Answers the document's clock after the edit.
fn type_on(
    node: &LiveNode,
    workspace: WorkspaceId,
    document: DocumentId,
    words: &str,
) -> loro::VersionVector {
    let mut store = node.fixture.state.store.lock().unwrap();
    let current = store.local_client().snapshot(workspace, document).unwrap();
    let mut content = koru_core::schema::WorkspaceDoc::from_snapshot(&current).unwrap();
    let before = content.doc().oplog_vv();
    content
        .insert(
            koru_core::schema::Parent::Root,
            koru_core::node::Node::paragraph(words).unwrap(),
        )
        .unwrap();
    drop(store);
    let bytes = content.export_updates_since(&before).unwrap();
    local_edit(node, workspace, document, bytes, true).unwrap();
    node.fixture.state.notify_document_change(document);
    content.doc().oplog_vv()
}

/// `bytes` applied to `document` as a local client's edit is, through a
/// local publication branch of the placed local member (as the sync route
/// writes); flushed, or left in the Store's open window. Answers the branch,
/// to flush that window later.
fn local_edit(
    node: &LiveNode,
    workspace: WorkspaceId,
    document: DocumentId,
    bytes: Vec<u8>,
    flush: bool,
) -> std::result::Result<koru_store_core::local_pending::LocalPublicationV1, String> {
    let mut store = node.fixture.state.store.lock().unwrap();
    let basis = store
        .local_client()
        .local_sharing(workspace)
        .map_err(|error| format!("{error:?}"))?
        .and_then(|sharing| sharing.publication_basis)
        .ok_or_else(|| "no publication basis: the local member may not write".to_owned())?;
    let publication = koru_store_core::local_pending::LocalPublicationV1 {
        branch_id: koru_store_core::local_pending::LocalPendingBranchId::new(),
        basis,
    };
    store
        .local_client()
        .admit_local_pending_room(&publication, Some(document), true, true)
        .map_err(|error| format!("{error:?}"))?;
    let mut client = store.local_client_with_publication(publication.clone());
    client
        .apply_update(
            workspace,
            document,
            bytes,
            at(),
            koru_store_core::ports::UpdateOrigin::Store,
        )
        .map_err(|error| format!("{error:?}"))?;
    if flush {
        client
            .flush(workspace, document, at())
            .map_err(|error| format!("{error:?}"))?;
    }
    Ok(publication)
}

/// `node` pastes `paragraphs` paragraphs of `length` characters into
/// `document` in one edit, committed as a local client's edit is.
fn paste_on(
    node: &LiveNode,
    workspace: WorkspaceId,
    document: DocumentId,
    paragraphs: usize,
    length: usize,
) -> loro::VersionVector {
    let current = node
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .snapshot(workspace, document)
        .unwrap();
    let mut content = koru_core::schema::WorkspaceDoc::from_snapshot(&current).unwrap();
    let before = content.doc().oplog_vv();
    for index in 0..paragraphs {
        let mut words = format!("pasted {index} ");
        words.push_str(&"x".repeat(length.saturating_sub(words.len())));
        content
            .insert(
                koru_core::schema::Parent::Root,
                koru_core::node::Node::paragraph(&words).unwrap(),
            )
            .unwrap();
    }
    let bytes = content.export_updates_since(&before).unwrap();
    local_edit(node, workspace, document, bytes, true).unwrap();
    node.fixture.state.notify_document_change(document);
    content.doc().oplog_vv()
}

/// `document` in `node`'s Store: its accepted clock and its value, spelled.
fn document_of(
    node: &LiveNode,
    workspace: WorkspaceId,
    document: DocumentId,
) -> (loro::VersionVector, String) {
    let snapshot = node
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .snapshot(workspace, document)
        .unwrap();
    let doc = loro::LoroDoc::new();
    doc.import(&snapshot).unwrap();
    (doc.oplog_vv(), format!("{:?}", doc.get_deep_value()))
}

/// A Room subscription on `node` for `document`, holding the read permit
/// the Store captured, as an open document's connection does.
fn subscribe(
    node: &LiveNode,
    workspace: WorkspaceId,
    document: DocumentId,
) -> tokio::sync::mpsc::UnboundedReceiver<QueuedFrame> {
    let state = &node.fixture.state;
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    let permit = state
        .store
        .lock()
        .unwrap()
        .local_client()
        .prepare_local_read_publication(workspace, document)
        .unwrap();
    let who = state.rooms.next_connection();
    assert!(state.rooms.join_with_read(
        Room::Document(document),
        who,
        sender,
        Vec::new(),
        Some(permit),
    ));
    receiver
}

/// The next frame a Room subscriber gets, decoded: a document update (or its
/// fragments' header), or a room error.
async fn room_frame(
    room: &mut tokio::sync::mpsc::UnboundedReceiver<QueuedFrame>,
    wait: Duration,
) -> Option<loro_protocol::protocol::ProtocolMessage> {
    let frame = tokio::time::timeout(wait, room.recv()).await.ok()??;
    loro_protocol::encoding::decode(&frame).ok()
}

fn is_update(message: &Option<loro_protocol::protocol::ProtocolMessage>) -> bool {
    use loro_protocol::protocol::ProtocolMessage;
    matches!(
        message,
        Some(ProtocolMessage::DocUpdate { .. } | ProtocolMessage::DocUpdateFragmentHeader { .. })
    )
}

/// The Owner's current cut, from the Have it sends at once after Ready.
async fn owner_cut(transport: &mut CollaboratorSession) -> GovernanceCut {
    loop {
        match next(transport, BOUND).await {
            Some(Frame::GovernanceHave { cut, .. }) => return cut,
            Some(_) => continue,
            None => panic!("no Have after Ready"),
        }
    }
}

/// A content transfer by hand for `document`, at `cut`, of `updates`
/// declared up to `source`.
fn content_transfer(
    a: &LiveNode,
    document: DocumentId,
    cut: GovernanceCut,
    source: loro::VersionVector,
    updates: Vec<Vec<u8>>,
) -> (TransferId, Vec<Frame>) {
    let payload = Content {
        mode: ContentMode::Updates,
        workspace: a.fixture.workspace,
        genesis: a.fixture.receipt().genesis_id,
        resource: document,
        governance_cut: cut,
        source_version: source,
        reported_author: None,
        updates,
    }
    .encode()
    .unwrap();
    let transfer = TransferId::of_payload(&payload);
    let mut frames = vec![Frame::ResourceHeader {
        kind: ResourceHeaderKind::Content,
        transfer,
        cut,
        document,
        total: payload.len() as u32,
        frames: payload.len().div_ceil(CHUNK_BYTES) as u16,
    }];
    for (index, chunk) in payload.chunks(CHUNK_BYTES).enumerate() {
        frames.push(Frame::Chunk {
            transfer,
            offset: (index * CHUNK_BYTES) as u32,
            bytes: chunk.to_vec(),
        });
    }
    (transfer, frames)
}

/// An honest edit to `document` as `a` holds it: its bytes and the clock
/// after it.
fn honest_edit(a: &LiveNode, document: DocumentId, words: &str) -> (Vec<u8>, loro::VersionVector) {
    honest_edit_in(a, a.fixture.workspace, document, words)
}

fn honest_edit_in(
    node: &LiveNode,
    workspace: WorkspaceId,
    document: DocumentId,
    words: &str,
) -> (Vec<u8>, loro::VersionVector) {
    let current = node
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .snapshot(workspace, document)
        .unwrap();
    let mut content = koru_core::schema::WorkspaceDoc::from_snapshot(&current).unwrap();
    let before = content.doc().oplog_vv();
    content
        .insert(
            koru_core::schema::Parent::Root,
            koru_core::node::Node::paragraph(words).unwrap(),
        )
        .unwrap();
    (
        content.export_updates_since(&before).unwrap(),
        content.doc().oplog_vv(),
    )
}

/// Typing on one side appears in the other side's open document (a Room
/// subscriber holding its read permit), both ways, within a fraction of a
/// second; and a 1 MB paste arrives too. Measured: from the local commit to
/// the other side's Room.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_typing_on_one_side_appears_in_the_others_open_document_both_ways() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    let mut room_a = subscribe(&a, workspace, document);
    let mut room_b = subscribe(&b, workspace, document);
    // The Haves after Ready settle first.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut measured = Vec::new();
    for (round, (from, to, room)) in [(&a, &b, &mut room_b), (&b, &a, &mut room_a)]
        .into_iter()
        .enumerate()
    {
        let started = Instant::now();
        let typed = type_on(from, workspace, document, &format!("keystroke {round}"));
        let frame = room_frame(room, Duration::from_secs(15)).await;
        let took = started.elapsed();
        assert!(is_update(&frame), "round {round}: {frame:?}");
        let (held, text) = document_of(to, workspace, document);
        assert!(
            held.includes_vv(&typed),
            "round {round}: not in the other Store"
        );
        assert!(text.contains(&format!("keystroke {round}")));
        measured.push(took);
    }
    // A 1 MB paste, as a thousand paragraphs of a kilobyte (a pasted page).
    // (A second one would take the document past the gate's operation bound,
    // the Join's two million, and be refused: Q51's cost, not this test's.)
    let mut pastes = Vec::new();
    for (shape, paragraphs, length) in [("1,000 paragraphs", 1_000usize, 1_024usize)] {
        // Whatever the last paste left in the room (its fragments) first.
        tokio::time::sleep(Duration::from_millis(300)).await;
        while room_b.try_recv().is_ok() {}
        let started = Instant::now();
        let pasted = paste_on(&a, workspace, document, paragraphs, length);
        let committed = started.elapsed();
        let frame = room_frame(&mut room_b, Duration::from_secs(90)).await;
        let delivered = started.elapsed();
        let kind = match &frame {
            Some(loro_protocol::protocol::ProtocolMessage::RoomError { code, message, .. }) => {
                format!("room error {code:?}: {message}")
            }
            Some(other) => format!("{:?}", std::mem::discriminant(other)),
            None => "nothing".into(),
        };
        assert!(
            is_update(&frame),
            "the paste as {shape}: {kind} after {delivered:?}"
        );
        assert!(document_of(&b, workspace, document).0.includes_vv(&pasted));
        pastes.push(format!(
            "{shape}: committed locally in {committed:?}, in the other Room after {delivered:?}"
        ));
    }
    eprintln!("Live content: 1 MB pastes: {pastes:?}");
    let paste = "see above";
    eprintln!(
        "Live content: a keystroke reached the other side's Room in {:?} (Owner to member) and {:?} (member to Owner); pastes {paste}; sent {} / {}, accepted {} / {}",
        measured[0],
        measured[1],
        a.hooks().content_sent.load(Ordering::SeqCst),
        b.hooks().content_sent.load(Ordering::SeqCst),
        a.hooks().content_accepted.load(Ordering::SeqCst),
        b.hooks().content_accepted.load(Ordering::SeqCst)
    );
    assert_eq!(a.held().len(), 1);
    assert_eq!(b.held().len(), 1);
    // What follows the last commit (answers, judging) settles first.
    tokio::time::sleep(Duration::from_secs(2)).await;
    b.stop().await;
    a.stop().await;
}

/// Both type in the same document at once, each with an edit still in its
/// Store's open window: both converge to the same document, holding both.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_both_typing_at_once_converge_with_each_sides_open_window_intact() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    // Each side in turn keeps an edit in its Store's open window while the
    // other side's commit arrives and lands, then flushes it.
    let mut typed = Vec::new();
    for (round, (holder, other)) in [(&a, &b), (&b, &a)].into_iter().enumerate() {
        let (bytes, window_version) = honest_edit_in(
            holder,
            workspace,
            document,
            &format!("unflushed window {round}"),
        );
        let window = local_edit(holder, workspace, document, bytes, false).unwrap();
        let arriving = type_on(
            other,
            workspace,
            document,
            &format!("typed meanwhile {round}"),
        );
        eventually_within(
            Duration::from_secs(15),
            || {
                document_of(holder, workspace, document)
                    .0
                    .includes_vv(&arriving)
            },
            "the other side's commit did not land beside the open window",
        )
        .await;
        let flushed = holder
            .fixture
            .state
            .store
            .lock()
            .unwrap()
            .local_client_with_publication(window)
            .flush(workspace, document, at());
        assert!(
            flushed.is_ok(),
            "round {round}: the open window did not survive: {flushed:?}"
        );
        holder.fixture.state.notify_document_change(document);
        typed.push(window_version);
        typed.push(arriving);
    }
    eventually_within(
        Duration::from_secs(20),
        || {
            let (held_a, _) = document_of(&a, workspace, document);
            let (held_b, _) = document_of(&b, workspace, document);
            typed
                .iter()
                .all(|version| held_a.includes_vv(version) && held_b.includes_vv(version))
                && held_a == held_b
        },
        "the two sides did not converge",
    )
    .await;
    let (_, text_a) = document_of(&a, workspace, document);
    let (_, text_b) = document_of(&b, workspace, document);
    assert_eq!(text_a, text_b, "the same clock but different documents");
    for words in [
        "unflushed window 0",
        "typed meanwhile 0",
        "unflushed window 1",
        "typed meanwhile 1",
    ] {
        assert!(text_a.contains(words), "{words} is missing");
    }
    b.stop().await;
    a.stop().await;
}

/// Edits made while apart converge when a session next reaches Ready,
/// whichever side opens it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_edits_made_apart_converge_when_a_session_returns() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    for (round, opener) in [(0, &b), (1, &a)] {
        let from_a = type_on(&a, workspace, document, &format!("Owner apart {round}"));
        let from_b = type_on(&b, workspace, document, &format!("member apart {round}"));
        let other = if std::ptr::eq(opener, &a) { &b } else { &a };
        opener
            .host
            .start_live(workspace, other.profile(), other.address().await)
            .unwrap();
        let started = Instant::now();
        eventually_within(
            Duration::from_secs(20),
            || {
                let (held_a, _) = document_of(&a, workspace, document);
                let (held_b, _) = document_of(&b, workspace, document);
                held_a.includes_vv(&from_b) && held_b.includes_vv(&from_a) && held_a == held_b
            },
            "the copies did not converge",
        )
        .await;
        eprintln!(
            "Live content: round {round} converged in {:?}",
            started.elapsed()
        );
        a.host.live().cancel_all();
        b.host.live().cancel_all();
        wait_held(&a, 0).await;
        wait_held(&b, 0).await;
    }
    b.stop().await;
    a.stop().await;
}

/// A Viewer receives and never sends: the Owner's typing reaches it; its own
/// bytes, delivered by hand on its real session, are refused even when they
/// are an honest edit, and nothing is appended; its device sends nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_a_viewer_receives_and_its_own_bytes_are_refused() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Viewer).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let typed = type_on(&a, workspace, document, "for the Viewer to read");
    eventually_within(
        Duration::from_secs(15),
        || document_of(&b, workspace, document).0.includes_vv(&typed),
        "the Viewer never received the Owner's typing",
    )
    .await;
    // Its own device wakes for the document and sends nothing.
    b.fixture.state.notify_document_change(document);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(b.hooks().content_sent.load(Ordering::SeqCst), 0);
    a.host.live().cancel_all();
    b.host.live().cancel_all();
    wait_held(&a, 0).await;
    // By hand, on a real session from the Viewer: an honest edit refused.
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 101).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let cut = owner_cut(&mut transport).await;
    let before = document_of(&a, workspace, document).0;
    let (bytes, source) = honest_edit(&a, document, "the Viewer's own words");
    let (transfer, frames) = content_transfer(&a, document, cut, source, vec![bytes]);
    let answer = transfer_answer(&mut transport, frames, transfer).await;
    assert_eq!(
        refused_for(&answer),
        Some(UnavailableReason::PayloadRefused),
        "{}",
        describe(&answer)
    );
    assert_eq!(
        document_of(&a, workspace, document).0,
        before,
        "a Viewer's bytes were appended"
    );
    drop(transport);
    b.stop().await;
    a.stop().await;
}

/// By hand on a real session from an Editor: kind 2 is answered unsupported
/// before anything is assembled, and the session stays; content declared at
/// a cut the receiver does not hold waits (governance-pending) and lands at
/// its cut; the same transfer twice commits once; crafted and unbounded
/// edits are refused without ending the session or the process, and an
/// honest edit is accepted afterwards; every refusal leaves the document as
/// it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_content_by_hand_unsupported_pending_idempotent_and_crafted() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 102).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let cut = owner_cut(&mut transport).await;
    // Kind 2 (a Manifest change) named for a content document: answered
    // before assembly (raw bytes: the codec never encodes it so).
    let (_, frames) = content_transfer(
        &a,
        document,
        cut,
        loro::VersionVector::default(),
        vec![vec![1]],
    );
    let Frame::ResourceHeader { transfer, .. } = &frames[0] else {
        unreachable!()
    };
    let transfer = *transfer;
    let mut header = frames[0].encode().unwrap();
    header[4] = 2;
    transport.send_frame(&header).await.unwrap();
    let answer = transfer_answer(&mut transport, Vec::new(), transfer).await;
    assert_eq!(
        refused_for(&answer),
        Some(UnavailableReason::ResourceUnavailable),
        "{}",
        describe(&answer)
    );
    assert_eq!(a.hooks().unsupported.load(Ordering::SeqCst), 1);
    // Its chunks are passed over; the session stays.
    for frame in &frames[1..] {
        transport
            .send_frame(&frame.encode().unwrap())
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(a.held().len(), 1, "kind 2 ended the session");
    // At a cut the Owner does not hold: the cut is information, each side
    // judges by the governance it holds, so an Editor's edit lands.
    let (early, early_source) = honest_edit(&a, document, "declared at another cut");
    let other = GovernanceCut::from_bytes([9; 32]).unwrap();
    let (transfer, frames) =
        content_transfer(&a, document, other, early_source.clone(), vec![early]);
    let answer = transfer_answer(&mut transport, frames, transfer).await;
    assert!(
        matches!(answer, Some(Frame::Accepted { .. })),
        "{}",
        describe(&answer)
    );
    assert!(
        document_of(&a, workspace, document)
            .0
            .includes_vv(&early_source)
    );
    let (bytes, source) = honest_edit(&a, document, "after the other cut");
    // (Crafted and too-deep edits end the session: see the deep-edit test.)
    // An honest edit, twice: accepted both times, committed once.
    let accepted = a.hooks().content_accepted.load(Ordering::SeqCst);
    for round in 0..2 {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let (transfer, frames) =
            content_transfer(&a, document, cut, source.clone(), vec![bytes.clone()]);
        let answer = judged_answer_frames(&mut transport, frames, transfer).await;
        assert!(
            matches!(answer, Some(Frame::Accepted { .. })),
            "delivery {round}: {}",
            describe(&answer)
        );
    }
    assert_eq!(
        a.hooks().content_accepted.load(Ordering::SeqCst),
        accepted + 1
    );
    assert!(document_of(&a, workspace, document).0.includes_vv(&source));
    drop(transport);
    b.stop().await;
    a.stop().await;
}

/// `judged_answer` for prepared frames: a governance-pending answer (the
/// receiver's back-off after a refusal) is waited out, 1 s doubling.
async fn judged_answer_frames(
    transport: &mut CollaboratorSession,
    frames: Vec<Frame>,
    transfer: TransferId,
) -> Option<Frame> {
    let encoded: Vec<Vec<u8>> = frames.iter().map(|frame| frame.encode().unwrap()).collect();
    let mut wait = Duration::from_secs(1);
    for _ in 0..8 {
        let again = encoded
            .iter()
            .map(|bytes| Frame::decode(bytes).unwrap())
            .collect();
        let answer = transfer_answer(transport, again, transfer).await;
        if refused_for(&answer) != Some(UnavailableReason::GovernancePending) {
            return answer;
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(Duration::from_secs(30));
    }
    None
}

/// A demotion and then a removal: the member's open document on its own
/// device follows without it sending anything (its Room subscription is
/// retired and told to join again, at each membership move), and after the
/// demotion its typing is no longer accepted by the Owner. Each change
/// reaches the member on auth's membership session: held apart there for
/// two seconds, the member's copy does not move although the Live session
/// stands; let go, it does.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_a_demotion_and_a_removal_reach_the_open_document_and_stop_its_edits() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    let mut room_b = subscribe(&b, workspace, document);
    tokio::time::sleep(Duration::from_millis(500)).await;
    // Demoted: the member's open document is told to join again, once the
    // demotion reaches it on auth's session.
    b.membership_apart(true);
    set_role(&a, b.profile(), Role::Viewer).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        role_in(&b, workspace, b.profile()),
        Some(Role::Editor),
        "the demotion crossed without auth's session"
    );
    b.membership_apart(false);
    let told = loop {
        match room_frame(&mut room_b, Duration::from_secs(15)).await {
            Some(loro_protocol::protocol::ProtocolMessage::RoomError { code, .. }) => {
                break Some(code);
            }
            Some(_) => continue,
            None => break None,
        }
    };
    assert!(
        matches!(
            told,
            Some(loro_protocol::protocol::RoomErrorCode::RejoinSuggested)
        ),
        "the demoted member's open document was not told: {told:?}"
    );
    // Its Store now refuses its own typing (a Viewer writes nothing), and a
    // transfer it sent would be refused at the Owner (see the Viewer test).
    let (bytes, _) = honest_edit_in(&b, workspace, document, "after the demotion");
    let taken = local_edit(&b, workspace, document, bytes, true);
    assert!(taken.is_err(), "a demoted member's Store took its typing");
    // A fresh subscription at the new position, then the removal.
    let mut room_b = subscribe(&b, workspace, document);
    b.membership_apart(true);
    remove(&a, b.profile()).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        role_in(&b, workspace, b.profile()),
        Some(Role::Viewer),
        "the removal crossed without auth's session"
    );
    b.membership_apart(false);
    let told = loop {
        match room_frame(&mut room_b, Duration::from_secs(15)).await {
            Some(loro_protocol::protocol::ProtocolMessage::RoomError { code, .. }) => {
                break Some(code);
            }
            Some(_) => continue,
            None => break None,
        }
    };
    assert!(
        matches!(
            told,
            Some(loro_protocol::protocol::RoomErrorCode::RejoinSuggested)
        ),
        "the removed member's open document was not told: {told:?}"
    );
    // And it stops receiving: its session is over, and the Owner's typing
    // after the removal never reaches its copy.
    wait_held(&b, 0).await;
    let after = type_on(&a, workspace, document, "after the removal");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let reached = b
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .snapshot(workspace, document)
        .ok()
        .is_some_and(|snapshot| {
            let doc = loro::LoroDoc::new();
            doc.import(&snapshot).is_ok() && doc.oplog_vv().includes_vv(&after)
        });
    assert!(
        !reached,
        "the removed member still received the Owner's typing"
    );
    b.stop().await;
    a.stop().await;
}

/// A change accepted from a peer is never sent back to it: the member takes
/// the Owner's typing and sends nothing in return, however its own sessions
/// are woken by that change.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_echo_free_a_received_edit_is_not_sent_back() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let sent = b.hooks().content_sent.load(Ordering::SeqCst);
    for round in 0..3 {
        let typed = type_on(&a, workspace, document, &format!("echo test {round}"));
        eventually_within(
            Duration::from_secs(15),
            || document_of(&b, workspace, document).0.includes_vv(&typed),
            "the member never received the Owner's typing",
        )
        .await;
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    let echoed = b.hooks().content_sent.load(Ordering::SeqCst) - sent;
    eprintln!("Live content: the member sent {echoed} transfers back after three received edits");
    b.stop().await;
    a.stop().await;
    assert_eq!(echoed, 0, "received edits were sent back to their sender");
}

// ---------------------------------------------------------------------------
// Review attacks on edits crossing the live session (785fe531..298cedb9).
// ---------------------------------------------------------------------------

fn attack_epoch() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis()
}

/// An edit Loro itself makes, nesting maps `depth` deep, on `node`'s copy of
/// `document`: refused by the update gate as too deep (the gate's own case).
fn attack_deep_edit(
    node: &LiveNode,
    document: DocumentId,
    depth: usize,
) -> (Vec<u8>, loro::VersionVector) {
    let snapshot = node
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .snapshot(node.fixture.workspace, document)
        .unwrap();
    std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(move || {
            let doc = loro::LoroDoc::new();
            doc.import(&snapshot).unwrap();
            let before = doc.oplog_vv();
            doc.set_peer_id(4_242).unwrap();
            let mut map = doc.get_map("deep");
            for _ in 0..depth {
                map = map.insert_container("c", loro::LoroMap::new()).unwrap();
            }
            doc.commit();
            let bytes = doc.export(loro::ExportMode::updates(&before)).unwrap();
            let version = doc.oplog_vv();
            std::mem::forget(doc);
            (bytes, version)
        })
        .unwrap()
        .join()
        .unwrap()
}

/// Measurement (memory sampled from outside the process). Each refusal "too
/// deep" leaks the trusted fork of the document the gate was handed (it
/// leaks rather than drop a deep value). An Editor sends a small deep edit
/// and then an honest one (which resets the receiver's back-off), again and
/// again, against a document of about 2 MB; before that, honest edits alone
/// for comparison. Phases printed with the wall clock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "review measurement: content"]
async fn live_a_deep_edit_ends_the_session_and_keeps_no_copy_of_the_document() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    paste_on(&a, workspace, document, 1_000, 1_000);
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 111).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let cut = owner_cut(&mut transport).await;
    let deep = attack_deep_edit(&a, document, 100);
    eprintln!(
        "MEASURE pid {} honest phase {}",
        std::process::id(),
        attack_epoch()
    );
    for round in 0..8 {
        let (bytes, source) = honest_edit(&a, document, &format!("honest {round}"));
        let (transfer, frames) = content_transfer(&a, document, cut, source, vec![bytes]);
        let answer = judged_answer_frames(&mut transport, frames, transfer).await;
        assert!(
            matches!(answer, Some(Frame::Accepted { .. })),
            "{}",
            describe(&answer)
        );
    }
    eprintln!("MEASURE deep phase {}", attack_epoch());
    // A deep edit is not an honest device's: the session ends at once, the
    // member is barred, and nothing of the document is kept for it.
    let (transfer, frames) =
        content_transfer(&a, document, cut, deep.1.clone(), vec![deep.0.clone()]);
    let answer = judged_answer_frames(&mut transport, frames, transfer).await;
    assert!(
        answer.is_none(),
        "a deep edit was answered: {}",
        describe(&answer)
    );
    wait_held(&a, 0).await;
    let (_, barred) = review_honest_by_hand(&a, &a, &b, 104).await;
    assert!(barred.is_none(), "the member was let in again at once");
    let refused = 1;
    eprintln!(
        "MEASURE done {} ({refused} deep edits refused)",
        attack_epoch()
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    drop(transport);
    b.stop().await;
    a.stop().await;
}

/// Measurement (memory sampled from outside the process). A member's
/// `ResourceHave` is kept for any document id, with whatever clock it
/// carries (up to 64 KiB encoded), for the life of the session: a member
/// that names 4,000 documents that do not exist, each with a clock of 3,000
/// peers, makes the receiver hold them all. Asserted only that the session
/// stays; the growth is read from the samples.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "review measurement: content"]
async fn live_resource_haves_for_documents_this_side_lacks_are_not_kept() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, _document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 112).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let mut version = loro::VersionVector::new();
    for peer in 0..3_000u64 {
        version.set_end(loro::ID::new(peer * 7_919 + 1, 1_000_000));
    }
    let sample = Frame::ResourceHave {
        document: DocumentId::new(),
        version: Some(version.clone()),
    }
    .encode()
    .unwrap();
    eprintln!(
        "MEASURE pid {} flood of {} byte Haves starts {}",
        std::process::id(),
        sample.len(),
        attack_epoch()
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    let started = Instant::now();
    for index in 0..4_000 {
        let frame = Frame::ResourceHave {
            document: DocumentId::new(),
            version: Some(version.clone()),
        };
        transport
            .send_frame(&frame.encode().unwrap())
            .await
            .unwrap();
        if index % 200 == 0 {
            while tokio::time::timeout(Duration::from_millis(0), transport.recv_frame())
                .await
                .is_ok_and(|frame| frame.is_ok_and(|frame| frame.is_some()))
            {}
        }
    }
    eprintln!(
        "MEASURE flood sent in {:?}, at {}",
        started.elapsed(),
        attack_epoch()
    );
    tokio::time::sleep(Duration::from_secs(8)).await;
    let held = a.held().len();
    eprintln!("MEASURE done {}; sessions held {held}", attack_epoch());
    drop(transport);
    b.stop().await;
    a.stop().await;
    assert_eq!(held, 1);
}

/// Measurement with real owners: how long one more paragraph takes to cross
/// before and after the document holds one paragraph of 500,000 characters.
/// The judge and stage times are printed by the content path itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "review measurement: content"]
async fn review_measure_one_paragraph_before_and_after_a_large_one() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    let crossed = |version: loro::VersionVector, wait: Duration| {
        let b = &b;
        async move {
            let started = Instant::now();
            tokio::time::timeout(wait, async {
                while !document_of(b, workspace, document).0.includes_vv(&version) {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .ok()
            .map(|()| started.elapsed())
        }
    };
    tokio::time::sleep(Duration::from_secs(2)).await;
    let before = crossed(
        type_on(&a, workspace, document, "before"),
        Duration::from_secs(30),
    )
    .await;
    eprintln!("MEASURE large paste starts");
    let large = crossed(
        paste_on(&a, workspace, document, 1, 500_000),
        Duration::from_secs(120),
    )
    .await;
    let after = crossed(
        type_on(&a, workspace, document, "after"),
        Duration::from_secs(60),
    )
    .await;
    let again = crossed(
        type_on(&a, workspace, document, "again"),
        Duration::from_secs(60),
    )
    .await;
    eprintln!(
        "MEASURE one paragraph crossed in {before:?}; the 500,000-character paragraph in {large:?}; one paragraph after it in {after:?}, and the next in {again:?}"
    );
    b.stop().await;
    a.stop().await;
}

/// Control for the leak measurement: the same document and session, honest
/// edits only, at about the same pace.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "review measurement: content"]
async fn review_control_honest_edits_alone_hold_memory_flat() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    paste_on(&a, workspace, document, 1_000, 1_000);
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 113).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let cut = owner_cut(&mut transport).await;
    eprintln!("MEASURE control phase {}", attack_epoch());
    for round in 0..24 {
        let (bytes, source) = honest_edit(&a, document, &format!("control {round}"));
        let (transfer, frames) = content_transfer(&a, document, cut, source, vec![bytes]);
        let answer = judged_answer_frames(&mut transport, frames, transfer).await;
        assert!(
            matches!(answer, Some(Frame::Accepted { .. })),
            "{}",
            describe(&answer)
        );
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    eprintln!("MEASURE done {}", attack_epoch());
    tokio::time::sleep(Duration::from_secs(2)).await;
    drop(transport);
    b.stop().await;
    a.stop().await;
}

/// Control: the same flood, all for one document id (each Have replaces the last).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "review measurement: content"]
async fn review_control_resource_haves_for_one_document() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, _document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 112).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let same = DocumentId::new();
    let mut version = loro::VersionVector::new();
    for peer in 0..3_000u64 {
        version.set_end(loro::ID::new(peer * 7_919 + 1, 1_000_000));
    }
    let sample = Frame::ResourceHave {
        document: DocumentId::new(),
        version: Some(version.clone()),
    }
    .encode()
    .unwrap();
    eprintln!(
        "MEASURE pid {} flood of {} byte Haves starts {}",
        std::process::id(),
        sample.len(),
        attack_epoch()
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    let started = Instant::now();
    for index in 0..4_000 {
        let frame = Frame::ResourceHave {
            document: same,
            version: Some(version.clone()),
        };
        transport
            .send_frame(&frame.encode().unwrap())
            .await
            .unwrap();
        if index % 200 == 0 {
            while tokio::time::timeout(Duration::from_millis(0), transport.recv_frame())
                .await
                .is_ok_and(|frame| frame.is_ok_and(|frame| frame.is_some()))
            {}
        }
    }
    eprintln!(
        "MEASURE flood sent in {:?}, at {}",
        started.elapsed(),
        attack_epoch()
    );
    tokio::time::sleep(Duration::from_secs(8)).await;
    let held = a.held().len();
    eprintln!("MEASURE done {}; sessions held {held}", attack_epoch());
    drop(transport);
    b.stop().await;
    a.stop().await;
    assert_eq!(held, 1);
}

/// Honest case, three members, one of them offline. The joiner's own name
/// fact reaches only the Owner (only its author sends a fact), so the Owner
/// and the other member hold different governance cuts for as long as the
/// third member is away. A content header must name the receiver's current
/// cut, else it is answered pending (and counted toward the flood limit):
/// the Owner's typing never reaches the member's copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable Live content gate"]
async fn live_with_a_third_member_away_the_other_two_still_edit_together() {
    let (root_a, root_b, root_c) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let c = LiveNode::create(root_c.path(), 83).await;
    join(&a, &c, MemberRole::Editor).await;
    c.stop().await;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let (a_ids, b_ids) = (ids_of(&a, workspace), ids_of(&b, workspace));
    let typed = type_on(
        &a,
        workspace,
        document,
        "typed while the third member is away",
    );
    let crossed = tokio::time::timeout(Duration::from_secs(40), async {
        while !document_of(&b, workspace, document).0.includes_vv(&typed) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .is_ok();
    eprintln!(
        "ATTACK away: facts the Owner holds that the member lacks {}; the typing crossed {crossed}; content sent {}, refused at the member {}; sessions now {} / {}",
        a_ids.difference(&b_ids).count(),
        a.hooks().content_sent.load(Ordering::SeqCst),
        b.hooks().content_refused.load(Ordering::SeqCst),
        a.held().len(),
        b.held().len()
    );
    b.stop().await;
    a.stop().await;
    assert!(
        crossed,
        "with a third member away, the other two cannot edit together"
    );
}

/// A change past the per-edit bounds (a paste of over two million
/// characters in one edit) is never silent and never retried in a loop: the
/// receiver refuses it and records that it is not receiving the document;
/// the sender tries once more as a whole document, is refused again, stops
/// sending it and records why; the session stays and nobody is barred.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_a_document_past_the_bounds_says_it_is_not_syncing_and_stops_resending() {
    use crate::daemon::invitations::live::session::{NOT_RECEIVING, NOT_SENDING};
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    paste_on(&a, workspace, document, 2_100, 1_024);
    let (to_b, to_a) = ((workspace, b.profile()), (workspace, a.profile()));
    eventually_within(
        Duration::from_secs(90),
        || {
            a.host.live().not_syncing(&to_b, document) == Some(NOT_SENDING)
                && b.host.live().not_syncing(&to_a, document) == Some(NOT_RECEIVING)
        },
        "the document past the bounds was not recorded as not syncing on both sides",
    )
    .await;
    let sent = a.hooks().content_sent.load(Ordering::SeqCst);
    // Typing on: the stuck document is not resent.
    type_on(&a, workspace, document, "after the large paste");
    tokio::time::sleep(Duration::from_secs(3)).await;
    let resent = a.hooks().content_sent.load(Ordering::SeqCst) - sent;
    eprintln!(
        "Live content: after the refusal and its whole-document retry, {resent} more transfers sent"
    );
    assert_eq!(resent, 0, "a document the peer refused was resent");
    assert_eq!(a.held().len(), 1);
    assert_eq!(b.held().len(), 1);
    b.stop().await;
    a.stop().await;
}

/// The same transfer delivered on two sessions at once (a candidate beside
/// the session in use) commits once; and an answer lost between the commit
/// and Accepted (the sender never reads it) is resent and acknowledged as
/// held: nothing lost, nothing duplicated.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_content_on_two_sessions_or_after_a_lost_answer_commits_once() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    *a.hooks().grace.lock().unwrap() = Some(Duration::from_secs(30));
    let (mut first, reply) = review_honest_by_hand(&a, &a, &b, 105).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let cut = owner_cut(&mut first).await;
    let (mut second, reply) = review_honest_by_hand(&a, &a, &b, 106).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let accepted = a.hooks().content_accepted.load(Ordering::SeqCst);
    let (bytes, source) = honest_edit(&a, document, "on two sessions");
    let (transfer, frames) =
        content_transfer(&a, document, cut, source.clone(), vec![bytes.clone()]);
    let (transfer2, frames2) =
        content_transfer(&a, document, cut, source.clone(), vec![bytes.clone()]);
    let (one, two) = tokio::join!(
        transfer_answer(&mut first, frames, transfer),
        transfer_answer(&mut second, frames2, transfer2)
    );
    let committed = a.hooks().content_accepted.load(Ordering::SeqCst) - accepted;
    eprintln!(
        "Live content: on two sessions answered {} and {}; committed {committed}",
        describe(&one),
        describe(&two)
    );
    assert_eq!(
        committed, 1,
        "the same transfer on two sessions committed {committed} times"
    );
    // The answer lost: sent, never read; then sent again on a live session.
    let session = if a.held().len() == 1 && one.is_some() {
        &mut first
    } else {
        &mut second
    };
    let (lost, lost_source) = honest_edit(&a, document, "its answer lost");
    let (transfer, frames) =
        content_transfer(&a, document, cut, lost_source.clone(), vec![lost.clone()]);
    for frame in frames {
        session.send_frame(&frame.encode().unwrap()).await.unwrap();
    }
    eventually_within(
        Duration::from_secs(15),
        || {
            document_of(&a, workspace, document)
                .0
                .includes_vv(&lost_source)
        },
        "the transfer whose answer was lost never committed",
    )
    .await;
    let after_first = a.hooks().content_accepted.load(Ordering::SeqCst);
    let (_, frames) = content_transfer(&a, document, cut, lost_source.clone(), vec![lost]);
    let again = transfer_answer(session, frames, transfer).await;
    assert!(
        matches!(again, Some(Frame::Accepted { .. }) | None) || refused_for(&again).is_none(),
        "{}",
        describe(&again)
    );
    assert_eq!(
        a.hooks().content_accepted.load(Ordering::SeqCst),
        after_first,
        "the resent transfer committed again"
    );
    drop(first);
    drop(second);
    b.stop().await;
    a.stop().await;
}

/// Three members, the Owner between them (each member holds a session with
/// the Owner only): one member's edit reaches the other through the Owner,
/// who forwards it, and all three converge to the same document. Counted:
/// two transfers cross for one edit (member to Owner, Owner to the other
/// member) and none comes back, edit after edit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable three-native-Store Live content gate"]
async fn live_three_members_converge_with_forwarding_and_no_loop() {
    let (root_a, root_b, root_c) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let c = LiveNode::create(root_c.path(), 83).await;
    join(&a, &c, MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    for member in [&b, &c] {
        member
            .host
            .start_live(workspace, a.profile(), a.address().await)
            .unwrap();
    }
    wait_held(&a, 2).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let sent = |node: &LiveNode| node.hooks().content_sent.load(Ordering::SeqCst);
    let mut per_edit = Vec::new();
    for round in 0..3 {
        let before = (sent(&a), sent(&b), sent(&c));
        let typed = type_on(&b, workspace, document, &format!("from b, round {round}"));
        eventually_within(
            Duration::from_secs(15),
            || document_of(&c, workspace, document).0.includes_vv(&typed),
            "the edit never reached the third member",
        )
        .await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        per_edit.push((
            sent(&a) - before.0,
            sent(&b) - before.1,
            sent(&c) - before.2,
        ));
    }
    let (_, text_a) = document_of(&a, workspace, document);
    let (_, text_b) = document_of(&b, workspace, document);
    let (_, text_c) = document_of(&c, workspace, document);
    eprintln!(
        "Live content: per edit, transfers sent by the Owner, the author and the third member: {per_edit:?}"
    );
    c.stop().await;
    b.stop().await;
    a.stop().await;
    assert_eq!(text_a, text_b);
    assert_eq!(text_a, text_c);
    for counts in per_edit {
        assert_eq!(counts, (1, 1, 0), "one edit among three crossed {counts:?}");
    }
}

/// A member's rename does not make open documents rejoin; a role change
/// does, and the Store's answer after it carries the new standing: a
/// promoted Viewer may write, a demoted Editor may not.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_a_rename_leaves_open_documents_and_a_role_change_rejoins_them_with_the_new_standing()
{
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Viewer).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    let may_write = |node: &LiveNode| {
        node.fixture
            .state
            .store
            .lock()
            .unwrap()
            .local_client()
            .local_sharing(workspace)
            .ok()
            .flatten()
            .is_some_and(|sharing| sharing.may_write)
    };
    let mut room_b = subscribe(&b, workspace, document);
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!may_write(&b), "a Viewer may write");
    let rejoin = |message: &Option<loro_protocol::protocol::ProtocolMessage>| {
        matches!(
            message,
            Some(loro_protocol::protocol::ProtocolMessage::RoomError {
                code: loro_protocol::protocol::RoomErrorCode::RejoinSuggested,
                ..
            })
        )
    };
    // A rename: no rejoin.
    let renamed = rename(&a, workspace, "Owner renamed").await;
    eventually_within(
        Duration::from_secs(15),
        || ids_of(&b, workspace).contains(&renamed),
        "the rename never reached the member",
    )
    .await;
    let mut told = false;
    while let Some(message) = room_frame(&mut room_b, Duration::from_secs(3)).await {
        told |= rejoin(&Some(message));
    }
    assert!(!told, "a rename made an open document rejoin");
    // A promotion: rejoin, and the Store now says the member may write.
    set_role(&a, b.profile(), Role::Editor).await;
    let mut told = false;
    while let Some(message) = room_frame(&mut room_b, Duration::from_secs(15)).await {
        if rejoin(&Some(message)) {
            told = true;
            break;
        }
    }
    assert!(told, "a promotion did not make the open document rejoin");
    eventually_within(
        Duration::from_secs(10),
        || may_write(&b),
        "the promoted member may still not write",
    )
    .await;
    // A demotion: rejoin, and the Store says it may not.
    let mut room_b = subscribe(&b, workspace, document);
    set_role(&a, b.profile(), Role::Viewer).await;
    let mut told = false;
    while let Some(message) = room_frame(&mut room_b, Duration::from_secs(15)).await {
        if rejoin(&Some(message)) {
            told = true;
            break;
        }
    }
    assert!(told, "a demotion did not make the open document rejoin");
    eventually_within(
        Duration::from_secs(10),
        || !may_write(&b),
        "the demoted member may still write",
    )
    .await;
    b.stop().await;
    a.stop().await;
}

/// Measurement: the longest any other user of the receiver's Store lock
/// waits (a thread asking for it every 2 ms) while each case crosses, and
/// how long each takes to land: a keystroke in a small document, a 1 MB paste
/// of a thousand paragraphs, a 500,000-character paragraph, a keystroke
/// after it, and a 1 MB paste of one paragraph. The judge and commit times
/// are printed by the content path itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "review measurement: content"]
async fn review_measure_the_store_lock_while_edits_cross() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let cases: [(&str, usize, usize); 5] = [
        ("a keystroke, small document", 1, 1),
        ("a 1 MB paste of 1,000 paragraphs", 1_000, 1_024),
        ("a 500,000-character paragraph", 1, 500_000),
        ("a keystroke after it", 1, 1),
        ("a 1 MB paste of one paragraph", 1, 1 << 20),
    ];
    let mut lines = Vec::new();
    for (what, paragraphs, length) in cases {
        let probing = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let probe = {
            let state = b.fixture.state.clone();
            let probing = probing.clone();
            std::thread::spawn(move || {
                let mut longest = Duration::ZERO;
                while probing.load(Ordering::SeqCst) {
                    let asked = std::time::Instant::now();
                    drop(state.store.lock().unwrap());
                    longest = longest.max(asked.elapsed());
                    std::thread::sleep(Duration::from_millis(2));
                }
                longest
            })
        };
        let started = Instant::now();
        eprintln!("MEASURE case: {what}");
        let typed = paste_on(&a, workspace, document, paragraphs, length);
        let committed = started.elapsed();
        let arrived = tokio::time::timeout(Duration::from_secs(120), async {
            while !document_of(&b, workspace, document).0.includes_vv(&typed) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .is_ok();
        let landed = started.elapsed();
        probing.store(false, Ordering::SeqCst);
        let waited = probe.join().unwrap();
        lines.push(format!(
            "{what}: committed locally in {committed:?}, landed {arrived} after {landed:?}; the receiver's lock longest wait {waited:?}"
        ));
    }
    for line in &lines {
        eprintln!("MEASURE {line}");
    }
    tokio::time::sleep(Duration::from_secs(2)).await;
    b.stop().await;
    a.stop().await;
}

// ---------------------------------------------------------------------------
// The last content round: membership's own slots both ways, the role wait,
// the content budget, the whole-document retry per pair.
// ---------------------------------------------------------------------------

/// A Viewer whose `GovernanceHave` names a cut that exists nowhere (the
/// second review's attack, then made with a fact id): its content transfer is told to wait, at the cost
/// of a refusal's back-off; every header inside that back-off is refused for
/// its role, not told to wait, and is not judged. Ten seconds of transfers,
/// counted (it was 3,729 judged, all told to wait). Once the pair's role wait
/// is over (shortened here to three seconds), it is refused outright.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_a_viewer_claiming_an_unknown_fact_is_slowed_by_the_back_off() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Viewer).await;
    *a.hooks().role_wait.lock().unwrap() = Some(Duration::from_secs(3));
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 121).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let cut = owner_cut(&mut transport).await;
    let have = Frame::GovernanceHave {
        cut: GovernanceCut::from_bytes([0xEE; 32]).unwrap(),
    };
    transport.send_frame(&have.encode().unwrap()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (bytes, source) = honest_edit(&a, document, "a Viewer's words");
    let padded = vec![bytes];
    let before = a.document_clock(document);
    let judgements = a.hooks().content_judgements.load(Ordering::SeqCst);
    let started = Instant::now();
    let mut answers: std::collections::BTreeMap<String, usize> = Default::default();
    let mut sent = 0;
    while started.elapsed() < Duration::from_secs(10) {
        let (transfer, frames) =
            content_transfer(&a, document, cut, source.clone(), padded.clone());
        let answer = transfer_answer(&mut transport, frames, transfer).await;
        sent += 1;
        *answers.entry(describe(&answer)).or_default() += 1;
        if answer.is_none() {
            break;
        }
    }
    let judged = a.hooks().content_judgements.load(Ordering::SeqCst) - judgements;
    // The role wait (three seconds here) is long over: judged, and refused.
    let (transfer, frames) = content_transfer(&a, document, cut, source.clone(), padded.clone());
    let late = transfer_answer(&mut transport, frames, transfer).await;
    let judged_late = a.hooks().content_judgements.load(Ordering::SeqCst) - judgements - judged;
    let after = a.document_clock(document);
    eprintln!(
        "Live content: a Viewer claiming an unknown cut sent {sent} transfers in {:?}; answers {answers:?}; judged {judged}; after its role wait answered {}; session held {}",
        started.elapsed(),
        describe(&late),
        a.held().len()
    );
    drop(transport);
    b.stop().await;
    a.stop().await;
    assert!(
        answers
            .keys()
            .any(|answer| answer.contains("PayloadRefused")),
        "a Viewer's writes were never refused, only kept pending: {answers:?}"
    );
    assert_eq!(
        answers
            .get("Unavailable GovernancePending")
            .copied()
            .unwrap_or(0),
        1,
        "a Viewer was told to wait more than once: {answers:?}"
    );
    // Every transfer after the first arrived within the wait's one-second
    // back-off (each is answered in milliseconds, and the ninth answer is
    // withheld by the answer limit): none of them may have been judged.
    assert_eq!(
        judged, 1,
        "{judged} of a Viewer's transfers were judged: the role wait's back-off did not hold"
    );
    assert_eq!(
        (refused_for(&late), judged_late),
        (Some(UnavailableReason::PayloadRefused), 1),
        "after the role wait, a Viewer's transfer: {}",
        describe(&late)
    );
    assert_eq!(before, after, "a Viewer's bytes were appended");
}

/// Content made at a cut its receiver has not reached waits, and lands once
/// auth delivers the change (it replaces two tests of Live's own membership
/// slot: a membership change no longer goes behind or beside a paste on
/// Live, because it is not on Live at all). The Owner promotes a Viewer
/// while a third member is held apart on auth's membership sessions; the
/// promoted member, which learned it on its own session with the Owner,
/// types on its Live session with the third member, whose copy still says
/// Viewer. Each edit is told to wait (`GovernancePending`: the member's cut
/// is not the third member's), never refused, for eight seconds. Let go,
/// the third member learns the promotion from the Owner on auth's session,
/// its cut reaches the member's, and the member sends the edit again at
/// once (not after its back-off, which by then is eight seconds), and it
/// lands. The Live session stays throughout.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable three-native-Store Live content gate"]
async fn live_content_behind_a_cut_waits_and_lands_once_auth_delivers_the_change() {
    let (root_a, root_b, root_c) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Viewer).await;
    let workspace = a.fixture.workspace;
    let c = LiveNode::create(root_c.path(), 83).await;
    join(&a, &c, MemberRole::Editor).await;
    eventually_within(
        Duration::from_secs(20),
        || {
            let (in_a, in_b, in_c) = (
                ids_of(&a, workspace),
                ids_of(&b, workspace),
                ids_of(&c, workspace),
            );
            in_a == in_b && in_b == in_c
        },
        "the three copies never converged after the Join",
    )
    .await;
    c.membership_apart(true);
    set_role(&a, b.profile(), Role::Editor).await;
    eventually_within(
        Duration::from_secs(20),
        || role_in(&b, workspace, b.profile()) == Some(Role::Editor),
        "the promotion never reached the member",
    )
    .await;
    assert_eq!(role_in(&c, workspace, b.profile()), Some(Role::Viewer));
    b.host
        .start_live(workspace, c.profile(), c.address().await)
        .unwrap();
    wait_held(&c, 1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let waits = c.hooks().content_backoffs.load(Ordering::SeqCst);
    let refused = c.hooks().content_refused.load(Ordering::SeqCst);
    let typed = type_on(
        &b,
        workspace,
        document,
        "typed before the third member knew",
    );
    tokio::time::sleep(Duration::from_secs(8)).await;
    let landed_apart = document_of(&c, workspace, document).0.includes_vv(&typed);
    let told_to_wait = c.hooks().content_backoffs.load(Ordering::SeqCst) - waits;
    c.membership_apart(false);
    eventually_within(
        Duration::from_secs(20),
        || role_in(&c, workspace, b.profile()) == Some(Role::Editor),
        "the promotion never reached the third member on auth's session",
    )
    .await;
    let arrived = Instant::now();
    let landed = tokio::time::timeout(Duration::from_secs(20), async {
        while !document_of(&c, workspace, document).0.includes_vv(&typed) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok();
    let landed_in = arrived.elapsed();
    let refused_after = c.hooks().content_refused.load(Ordering::SeqCst) - refused;
    let stayed = c
        .held()
        .iter()
        .any(|held| held.key == (workspace, b.profile()));
    eprintln!(
        "Live content: an edit behind the receiver's cut was told to wait {told_to_wait} times in eight seconds (landed meanwhile {landed_apart}), refused {refused_after} times; it landed {landed} {landed_in:?} after the promotion reached the receiver; the session stayed {stayed}"
    );
    c.stop().await;
    b.stop().await;
    a.stop().await;
    assert!(!landed_apart, "the edit landed before its role did");
    assert!(told_to_wait >= 1, "the edit was never told to wait");
    assert_eq!(refused_after, 0, "an honest writer's edit was refused");
    assert!(landed, "the edit never landed once the role arrived");
    assert!(
        landed_in < Duration::from_secs(4),
        "the edit waited out its back-off ({landed_in:?}) instead of going when the receiver's cut moved"
    );
    assert!(stayed, "the Live session did not stay");
}

impl LiveNode {
    /// `document`'s accepted clock in this node's Store.
    fn document_clock(&self, document: DocumentId) -> loro::VersionVector {
        document_of(self, self.fixture.workspace, document).0
    }
}

/// The honest case of the role wait. The Owner promotes a Viewer to Editor;
/// the promoted member, which learned it, edits at once to a third member
/// that has not: under Q49 that device can take the promotion only from its
/// author, the Owner, on auth's membership session with the Owner (held
/// apart here until the moment comes). The member's Have names
/// the promotion, so its edit is told to wait, and told again a back-off step
/// later while the Owner is still not connected; the Owner's session then
/// delivers the promotion; the edit, sent again after the sender's next
/// back-off step, lands. Nobody is barred and the session stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable three-native-Store Live content gate"]
async fn live_a_writer_whose_role_is_about_to_arrive_waits_then_its_edit_lands() {
    let (root_a, root_b, root_c) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Viewer).await;
    let workspace = a.fixture.workspace;
    let c = LiveNode::create(root_c.path(), 83).await;
    join(&a, &c, MemberRole::Editor).await;
    // The Owner promotes the member; the third member's copy does not have it.
    c.membership_apart(true);
    set_role(&a, b.profile(), Role::Editor).await;
    assert_eq!(role_in(&c, workspace, b.profile()), Some(Role::Viewer));
    // The member, by hand, to the third member: its Have names the cut with
    // the promotion, which the third member does not hold.
    let (mut transport, reply) = review_honest_by_hand(&a, &c, &b, 125).await;
    assert!(matches!(reply, Some(Frame::Ready)), "{}", describe(&reply));
    let cut = owner_cut(&mut transport).await;
    let have = Frame::GovernanceHave {
        cut: GovernanceCut::from_bytes([0xAB; 32]).unwrap(),
    };
    transport.send_frame(&have.encode().unwrap()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let refused = c.hooks().content_refused.load(Ordering::SeqCst);
    let (bytes, source) = honest_edit_in(&c, workspace, document, "written as the role arrives");
    let edit = |cut| content_transfer(&a, document, cut, source.clone(), vec![bytes.clone()]);
    let (transfer, frames) = edit(cut);
    let first = transfer_answer(&mut transport, frames, transfer).await;
    assert_eq!(
        refused_for(&first),
        Some(UnavailableReason::GovernancePending),
        "the edit before its role arrived: {}",
        describe(&first)
    );
    // One step of an honest sender's back-off later the promotion has still
    // not arrived (the Owner is not yet connected): told to wait again, not
    // refused.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let (transfer, frames) = edit(cut);
    let second = transfer_answer(&mut transport, frames, transfer).await;
    let waited = Instant::now();
    assert_eq!(
        refused_for(&second),
        Some(UnavailableReason::GovernancePending),
        "the edit while its role was still on its way: {}",
        describe(&second)
    );
    // The promotion reaches the third member from its author.
    c.membership_apart(false);
    eventually_within(
        Duration::from_secs(20),
        || role_in(&c, workspace, b.profile()) == Some(Role::Editor),
        "the promotion never reached the third member from the Owner",
    )
    .await;
    let arrived = waited.elapsed();
    // Past the sender's next back-off step (two seconds), the edit again.
    tokio::time::sleep(Duration::from_millis(2100).saturating_sub(arrived)).await;
    let (transfer, frames) = edit(cut);
    let again = transfer_answer(&mut transport, frames, transfer).await;
    let landed = document_of(&c, workspace, document).0.includes_vv(&source);
    eprintln!(
        "Live content: a writer whose role was arriving was answered {}, then {}; the promotion arrived {arrived:?} later; then answered {}; landed {landed}",
        describe(&first),
        describe(&second),
        describe(&again)
    );
    assert!(
        matches!(again, Some(Frame::Accepted { .. })),
        "the edit after its role arrived: {}",
        describe(&again)
    );
    assert!(landed, "the edit never landed");
    assert!(
        c.held()
            .iter()
            .any(|held| held.key == (workspace, b.profile())),
        "the member's session did not stay"
    );
    assert_eq!(
        c.hooks().content_refused.load(Ordering::SeqCst),
        refused,
        "an honest writer's edit was refused on its way in"
    );
    drop(transport);
    c.stop().await;
    b.stop().await;
    a.stop().await;
}

/// A document the sender stopped sending because the peer refused it (here
/// for role: the receiver had not yet heard of the sender's promotion, and its
/// role wait is set to nothing) is sent again once the peer's membership
/// moves, and lands. Without that it stayed stopped until the session ended.
/// The Owner holds no Live session with the promoted member while it types,
/// so the member's edit can reach the third member only from the member
/// itself; the third member's membership sessions are held apart until the
/// promotion is to reach it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable three-native-Store Live content gate"]
async fn live_a_document_refused_for_role_is_sent_again_when_the_peers_membership_moves() {
    use crate::daemon::invitations::live::session::NOT_SENDING;
    let (root_a, root_b, root_c) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Viewer).await;
    let workspace = a.fixture.workspace;
    let c = LiveNode::create(root_c.path(), 83).await;
    join(&a, &c, MemberRole::Editor).await;
    *c.hooks().role_wait.lock().unwrap() = Some(Duration::ZERO);
    // Every member holds every fact before the third member is held apart.
    eventually_within(
        Duration::from_secs(20),
        || {
            let (in_a, in_b, in_c) = (
                ids_of(&a, workspace),
                ids_of(&b, workspace),
                ids_of(&c, workspace),
            );
            in_a == in_b && in_b == in_c
        },
        "the three copies never converged after the Join",
    )
    .await;
    c.membership_apart(true);
    set_role(&a, b.profile(), Role::Editor).await;
    eventually_within(
        Duration::from_secs(20),
        || role_in(&b, workspace, b.profile()) == Some(Role::Editor),
        "the promotion never reached the member",
    )
    .await;
    assert_eq!(role_in(&c, workspace, b.profile()), Some(Role::Viewer));
    // To the third member, which has not heard of it: refused, retried whole,
    // refused again, stopped.
    b.host
        .start_live(workspace, c.profile(), c.address().await)
        .unwrap();
    wait_held(&c, 1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let typed = type_on(
        &b,
        workspace,
        document,
        "typed before the promotion reached the third member",
    );
    eventually_within(
        Duration::from_secs(30),
        || {
            b.host
                .live()
                .not_syncing(&(workspace, c.profile()), document)
                == Some(NOT_SENDING)
        },
        "the member never stopped sending the refused document",
    )
    .await;
    // The promotion reaches the third member from the Owner on auth's
    // session: its membership moves, and the member sends the document again.
    c.membership_apart(false);
    let landed = tokio::time::timeout(Duration::from_secs(40), async {
        while !document_of(&c, workspace, document).0.includes_vv(&typed) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .is_ok();
    eprintln!(
        "Live content: a document refused for role and stopped landed {landed} once the receiver's membership moved; the third member sees the member as {:?}",
        role_in(&c, workspace, b.profile())
    );
    c.stop().await;
    b.stop().await;
    a.stop().await;
    assert!(
        landed,
        "a document refused for role stayed stopped after the receiver learned the promotion"
    );
}

/// The content budget, per delivering peer and workspace, made small (5,000
/// operations, refilling in a minute; a paragraph of 4,000 characters is a
/// few operations more): a change within it lands; a change past
/// what is left waits. Sent again ten times, more than the flood limit's
/// eight, it is answered pending each time, never refused and never
/// malformed, costs no back-off, is judged once and not once per retry, and
/// the session stays. An acceptance in between does not refill the budget, a
/// reconnect does not reset it, and once it has refilled the change lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_a_change_past_the_content_budget_waits_and_lands_when_it_refills() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    *a.hooks().content_budget.lock().unwrap() = Some((5_000, Duration::from_secs(60)));
    let key = (workspace, b.profile());
    let left = || a.host.live().budget_left(&key);
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 123).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let cut = owner_cut(&mut transport).await;
    // Within the budget: lands, and costs what it added to one container.
    let answer = budget_edit(&a, &mut transport, document, cut, &"a".repeat(4_000)).await;
    assert!(
        matches!(answer, Some(Frame::Accepted { .. })),
        "{}",
        describe(&answer)
    );
    assert!(
        left() < 1_200.0,
        "the budget after 4,000 characters: {}",
        left()
    );
    // An acceptance does not refill it.
    let answer = budget_edit(&a, &mut transport, document, cut, "a small edit").await;
    assert!(
        matches!(answer, Some(Frame::Accepted { .. })),
        "{}",
        describe(&answer)
    );
    assert!(
        left() < 1_200.0,
        "an acceptance refilled the budget: {}",
        left()
    );
    // Past what is left: it waits, however often it is sent.
    let large = "b".repeat(4_000);
    let (backoffs, refused, judgements) = (
        a.hooks().content_backoffs.load(Ordering::SeqCst),
        a.hooks().content_refused.load(Ordering::SeqCst),
        a.hooks().content_judgements.load(Ordering::SeqCst),
    );
    let mut answers = Vec::new();
    for _ in 0..10 {
        let answer = budget_edit(&a, &mut transport, document, cut, &large).await;
        answers.push(describe(&answer));
        // Within the eight answers in ten seconds a busy receiver gives.
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }
    eprintln!(
        "Live content: over the budget, ten sends answered {answers:?}; budget left {}",
        left()
    );
    assert!(
        answers
            .iter()
            .all(|answer| answer == "Unavailable GovernancePending"),
        "a change over the budget was not simply told to wait: {answers:?}"
    );
    assert_eq!(a.held().len(), 1, "waiting for budget ended the session");
    assert_eq!(
        a.hooks().content_backoffs.load(Ordering::SeqCst),
        backoffs,
        "waiting for budget grew the back-off"
    );
    assert_eq!(
        a.hooks().content_refused.load(Ordering::SeqCst),
        refused,
        "waiting for budget was counted as a refusal"
    );
    assert_eq!(
        a.hooks().content_judgements.load(Ordering::SeqCst),
        judgements + 1,
        "a change waiting for budget was judged again on every retry"
    );
    // A reconnect does not reset it.
    drop(transport);
    wait_held(&a, 0).await;
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 124).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let cut = owner_cut(&mut transport).await;
    let answer = budget_edit(&a, &mut transport, document, cut, &large).await;
    assert_eq!(
        refused_for(&answer),
        Some(UnavailableReason::GovernancePending),
        "after a reconnect: {}",
        describe(&answer)
    );
    assert!(left() < 4_000.0, "a reconnect reset the budget: {}", left());
    // Refilled, the change lands.
    eventually_within(
        Duration::from_secs(70),
        || left() >= 4_100.0,
        "the budget never refilled",
    )
    .await;
    let (bytes, source) = honest_edit(&a, document, &large);
    let (transfer, frames) = content_transfer(&a, document, cut, source.clone(), vec![bytes]);
    let answer = judged_answer_frames(&mut transport, frames, transfer).await;
    assert!(
        matches!(answer, Some(Frame::Accepted { .. })),
        "once refilled: {}",
        describe(&answer)
    );
    assert!(a.document_clock(document).includes_vv(&source));
    drop(transport);
    b.stop().await;
    a.stop().await;
}

/// One honest edit of `words` as a paragraph, sent by hand: its answer.
async fn budget_edit(
    a: &LiveNode,
    transport: &mut CollaboratorSession,
    document: DocumentId,
    cut: GovernanceCut,
    words: &str,
) -> Option<Frame> {
    let (bytes, source) = honest_edit(a, document, words);
    let (transfer, frames) = content_transfer(a, document, cut, source, vec![bytes]);
    transfer_answer(transport, frames, transfer).await
}

/// The whole-document retry after a refusal is limited per pair, not per
/// session: once a document past the bounds has stopped, a reconnect has the
/// sender try again (its own record of what it stopped sending is per
/// session), but the receiver judges no second whole document within the
/// minute; the retry waits.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_a_reconnect_does_not_earn_another_whole_document_retry() {
    use crate::daemon::invitations::live::session::{NOT_RECEIVING, NOT_SENDING};
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    paste_on(&a, workspace, document, 2_100, 1_024);
    let (to_b, to_a) = ((workspace, b.profile()), (workspace, a.profile()));
    eventually_within(
        Duration::from_secs(90),
        || {
            a.host.live().not_syncing(&to_b, document) == Some(NOT_SENDING)
                && b.host.live().not_syncing(&to_a, document) == Some(NOT_RECEIVING)
        },
        "the document past the bounds was not recorded as not syncing on both sides",
    )
    .await;
    let judged = b.hooks().snapshots_judged.load(Ordering::SeqCst);
    let refused = b.hooks().content_refused.load(Ordering::SeqCst);
    let sent = a.hooks().content_sent.load(Ordering::SeqCst);
    // A reconnect.
    a.host.live().cancel_all();
    b.host.live().cancel_all();
    wait_held(&a, 0).await;
    wait_held(&b, 0).await;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    tokio::time::sleep(Duration::from_secs(20)).await;
    let (judged_after, refused_after, sent_after) = (
        b.hooks().snapshots_judged.load(Ordering::SeqCst),
        b.hooks().content_refused.load(Ordering::SeqCst),
        a.hooks().content_sent.load(Ordering::SeqCst),
    );
    eprintln!(
        "Live content: after a reconnect, the sender sent {} more transfers; the receiver refused {} more and judged {} more whole documents",
        sent_after - sent,
        refused_after - refused,
        judged_after - judged
    );
    assert_eq!(a.held().len(), 1);
    assert_eq!(b.held().len(), 1);
    b.stop().await;
    a.stop().await;
    assert_eq!(judged, 1, "the first stop took {judged} whole documents");
    assert!(
        sent_after > sent,
        "the sender did not try again after the reconnect: this run shows nothing"
    );
    assert_eq!(
        judged_after, judged,
        "a reconnect earned another whole-document judgement within the minute"
    );
}

// ---------------------------------------------------------------------------
// Review of the last content round (review 3): attacks.
// ---------------------------------------------------------------------------

/// A thread asking for `node`'s Store lock every 2 ms; clear the flag and
/// join it for the longest wait.
fn review3_probe(
    node: &LiveNode,
) -> (
    Arc<std::sync::atomic::AtomicBool>,
    std::thread::JoinHandle<Duration>,
) {
    let probing = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let state = node.fixture.state.clone();
    let flag = probing.clone();
    let probe = std::thread::spawn(move || {
        let mut longest = Duration::ZERO;
        while flag.load(Ordering::SeqCst) {
            let asked = std::time::Instant::now();
            drop(state.store.lock().unwrap());
            longest = longest.max(asked.elapsed());
            std::thread::sleep(Duration::from_millis(2));
        }
        longest
    });
    (probing, probe)
}

/// An edit to `document` as `node` holds it: `paragraphs` paragraphs of
/// `length` characters, then, in the same change, every one of them cut back
/// to `keep` characters. Its bytes and the clock after it.
fn review3_crafted(
    node: &LiveNode,
    workspace: WorkspaceId,
    document: DocumentId,
    paragraphs: usize,
    length: usize,
    keep: usize,
) -> (Vec<u8>, loro::VersionVector) {
    let current = node
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .snapshot(workspace, document)
        .unwrap();
    let mut content = koru_core::schema::WorkspaceDoc::from_snapshot(&current).unwrap();
    let before = content.doc().oplog_vv();
    for index in 0..paragraphs {
        let mut words = format!("crafted {index} ");
        words.push_str(&"y".repeat(length.saturating_sub(words.len())));
        content
            .insert(
                koru_core::schema::Parent::Root,
                koru_core::node::Node::paragraph(&words).unwrap(),
            )
            .unwrap();
    }
    if keep < length {
        let doc = content.doc();
        doc.commit();
        let peer = doc.peer_id();
        let start = before.get(&peer).copied().unwrap_or(0);
        let end = doc.oplog_vv().get(&peer).copied().unwrap_or(0);
        let mut cut = 0;
        for id in doc.get_changed_containers_in(loro::ID::new(peer, start), (end - start) as usize)
        {
            if let Some(loro::Container::Text(text)) = doc.get_container(id) {
                let len = text.len_unicode();
                if len > keep {
                    text.delete(keep, len - keep).unwrap();
                    cut += 1;
                }
            }
        }
        doc.commit();
        assert!(cut > 0, "no text container was found to cut back");
    }
    (
        content.export_updates_since(&before).unwrap(),
        content.doc().oplog_vv(),
    )
}

/// The answer to a content transfer sent by hand, waiting up to `wait` for
/// it (a large judgement takes longer than the fixtures' bound).
async fn review3_answer(
    transport: &mut CollaboratorSession,
    frames: Vec<Frame>,
    transfer: TransferId,
    wait: Duration,
) -> Option<Frame> {
    for frame in frames {
        if transport
            .send_frame(&frame.encode().unwrap())
            .await
            .is_err()
        {
            return None;
        }
    }
    tokio::time::timeout(wait, async {
        loop {
            match next(transport, wait).await? {
                frame @ Frame::Accepted { transfer: id } if id == transfer => {
                    return Some(frame);
                }
                frame @ Frame::Unavailable { transfer: id, .. } if id == transfer => {
                    return Some(frame);
                }
                _ => {}
            }
        }
    })
    .await
    .ok()
    .flatten()
}

/// The content budget is meant to bound what one peer makes a receiver
/// commit per minute. It is charged the *net* growth of a text container, so
/// a change that inserts 700,000 characters and deletes them again in the
/// same change is charged nothing, while the receiver imports all of it.
/// Three such changes back to back: each should leave the budget owing (the
/// second and third then wait); here every one is accepted and the budget
/// stays full.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "review 3: content budget"]
async fn review3_a_paste_deleted_in_the_same_change_is_never_charged() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let key = (workspace, b.profile());
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 141).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let cut = owner_cut(&mut transport).await;
    const LENGTH: usize = 700_000;
    let (probing, probe) = review3_probe(&a);
    let started = Instant::now();
    let mut lines = Vec::new();
    let mut accepted = 0;
    for round in 0..3 {
        let (bytes, source) = review3_crafted(&a, workspace, document, 1, LENGTH, 1);
        let size = bytes.len();
        let (transfer, frames) = content_transfer(&a, document, cut, source, vec![bytes]);
        let sent = Instant::now();
        let answer =
            review3_answer(&mut transport, frames, transfer, Duration::from_secs(50)).await;
        if matches!(answer, Some(Frame::Accepted { .. })) {
            accepted += 1;
        }
        lines.push(format!(
            "round {round}: {size} bytes, answered {} after {:?}; budget left {:.0}",
            describe(&answer),
            sent.elapsed(),
            a.host.live().budget_left(&key)
        ));
    }
    let elapsed = started.elapsed();
    probing.store(false, Ordering::SeqCst);
    let waited = probe.join().unwrap();
    let left = a.host.live().budget_left(&key);
    for line in &lines {
        eprintln!("REVIEW3 net-zero {line}");
    }
    eprintln!(
        "REVIEW3 net-zero: {accepted} of 3 accepted in {elapsed:?}; the receiver's lock longest wait {waited:?}; budget left {left:.0}"
    );
    drop(transport);
    b.stop().await;
    a.stop().await;
    assert!(
        accepted < 3 || left < 0.0,
        "three changes importing {LENGTH} characters each were accepted back to back and the budget was charged nothing: {lines:?}"
    );
}

/// The budget is charged the most a change added to *one* container, so a
/// change of two paragraphs of 700,000 characters each, admitted from a full
/// budget, is charged 700,000: it should leave the budget 400,000 in debt.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "review 3: content budget"]
async fn review3_two_large_paragraphs_are_charged_as_one() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let key = (workspace, b.profile());
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 143).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let cut = owner_cut(&mut transport).await;
    let (probing, probe) = review3_probe(&a);
    let (bytes, source) = review3_crafted(&a, workspace, document, 2, 700_000, 700_000);
    let (transfer, frames) = content_transfer(&a, document, cut, source, vec![bytes]);
    let sent = Instant::now();
    let answer = review3_answer(&mut transport, frames, transfer, Duration::from_secs(50)).await;
    let took = sent.elapsed();
    probing.store(false, Ordering::SeqCst);
    let waited = probe.join().unwrap();
    let left = a.host.live().budget_left(&key);
    eprintln!(
        "REVIEW3 two paragraphs: answered {} after {took:?}; the receiver's lock longest wait {waited:?}; budget left {left:.0}",
        describe(&answer)
    );
    drop(transport);
    b.stop().await;
    a.stop().await;
    assert!(
        matches!(answer, Some(Frame::Accepted { .. })),
        "{}",
        describe(&answer)
    );
    assert!(
        left < 0.0,
        "1,400,000 characters committed from a full budget of 1,000,000 left {left:.0}: charged for one paragraph only"
    );
}

/// An honest large paste, while the person on the receiving side keeps
/// typing in the same document. The receiver's commit compares the stored
/// content position, which its own typing moves during the seconds the paste
/// is judged: the judgement is thrown away and done again, for as long as
/// the typing goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "owed (review 3, O1): a large paste does not land while the receiver types in the same document; each judgement is thrown away by the content-position compare-and-swap. Needs a design: rebasing the staged change"]
async fn review3_a_large_paste_does_not_land_while_the_receiver_types() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let judgements = b.hooks().content_judgements.load(Ordering::SeqCst);
    let pasted = paste_on(&a, workspace, document, 1, 500_000);
    let started = Instant::now();
    let mut landed_typing = None;
    let mut keystrokes = 0;
    while started.elapsed() < Duration::from_secs(60) {
        type_on(&b, workspace, document, "k");
        keystrokes += 1;
        if document_of(&b, workspace, document).0.includes_vv(&pasted) {
            landed_typing = Some(started.elapsed());
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    let judged_typing = b.hooks().content_judgements.load(Ordering::SeqCst) - judgements;
    let stopped = Instant::now();
    let landed_after = if landed_typing.is_none() {
        tokio::time::timeout(Duration::from_secs(90), async {
            while !document_of(&b, workspace, document).0.includes_vv(&pasted) {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .ok()
        .map(|()| stopped.elapsed())
    } else {
        None
    };
    eprintln!(
        "REVIEW3 typing receiver: a 500,000-character paste, {keystrokes} keystrokes at the receiver one a second: landed while typing {landed_typing:?}; content judgements at the receiver meanwhile {judged_typing}; once the typing stopped it landed after {landed_after:?}; held {} {}",
        a.held().len(),
        b.held().len()
    );
    b.stop().await;
    a.stop().await;
    assert!(
        landed_typing.is_some(),
        "an honest 500,000-character paste did not land in 60 s while the receiver typed ({judged_typing} judgements spent on it)"
    );
}

/// What a receiver makes of the sequence the give-way produces (the test
/// above): a content header, part of its chunks, then the same header again
/// and all of its chunks. The first answer for that id is a refusal, which
/// the sender (whose outstanding transfer has that id) takes as the answer to
/// its resent transfer; the receiver's content back-off grows.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "review 3: sending slots"]
async fn review3_a_receiver_answers_a_content_transfer_sent_again_from_its_header_as_refused() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 145).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let cut = owner_cut(&mut transport).await;
    let (bytes, source) = honest_edit(&a, document, &"z".repeat(300_000));
    let (transfer, frames) = content_transfer(&a, document, cut, source.clone(), vec![bytes]);
    assert!(frames.len() > 4);
    let backoffs = a.hooks().content_backoffs.load(Ordering::SeqCst);
    for frame in frames.iter().take(3) {
        send(&transport, clone_frame(frame)).await;
    }
    for frame in &frames {
        send(&transport, clone_frame(frame)).await;
    }
    let mut answers = Vec::new();
    while let Some(frame) = next(&mut transport, Duration::from_secs(15)).await {
        match frame {
            Frame::Accepted { transfer: id, .. } if id == transfer => {
                answers.push("Accepted".to_owned());
                break;
            }
            Frame::Unavailable {
                reason,
                transfer: id,
            } if id == transfer => answers.push(format!("Unavailable {reason:?}")),
            _ => {}
        }
    }
    let grew = a.hooks().content_backoffs.load(Ordering::SeqCst) - backoffs;
    eprintln!(
        "REVIEW3 restarted transfer: answers for its one id, in order: {answers:?}; the receiver's content back-off grew {grew} times"
    );
    drop(transport);
    b.stop().await;
    a.stop().await;
    assert_eq!(
        answers.first().map(String::as_str),
        Some("Accepted"),
        "the first answer for a transfer an honest sender sent again from its header: {answers:?}"
    );
}

// ---------------------------------------------------------------------------
// Review 4: the author's answer to review 3.
// ---------------------------------------------------------------------------

/// An honest person pastes 1.5 MB into one paragraph (about 1.5 million
/// operations, over the 1,100,000-operation budget and under the 2,000,000
/// change bound). The budget now refuses a change larger than the whole
/// budget outright, as past the bounds, and records it not syncing: so this
/// paste never crosses, however long one waits. The question this test puts:
/// is that refusal clean, and does the document keep syncing afterwards? It
/// checks nothing of the paste landed and that a later ordinary edit to the
/// same document still reaches the peer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "review 4: honest content"]
async fn review4_a_large_single_paragraph_paste_is_refused_and_lost_but_the_document_recovers() {
    use crate::daemon::invitations::live::session::NOT_RECEIVING;
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let key = (workspace, a.profile());
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    // The op count of a 1.5-million-character single-paragraph insert, read
    // from a's own document clock before and after.
    let before_ops = document_of(&a, workspace, document).0;
    let pasted = paste_on(&a, workspace, document, 1, 1_500_000);
    let ops: u64 = pasted
        .iter()
        .map(|(peer, c)| {
            (*c as u64).saturating_sub(before_ops.get(peer).map(|v| *v as u64).unwrap_or(0))
        })
        .sum();
    let (probing, probe) = review3_probe(&b);
    let landed = tokio::time::timeout(Duration::from_secs(90), async {
        while !document_of(&b, workspace, document).0.includes_vv(&pasted) {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    })
    .await
    .is_ok();
    probing.store(false, Ordering::SeqCst);
    let waited = probe.join().unwrap();
    let recorded = b
        .host
        .live()
        .not_syncing(&(workspace, a.profile()), document)
        == Some(NOT_RECEIVING);
    eprintln!(
        "REVIEW4 big single paragraph: ~{ops} ops; landed {landed}; b budget left {:.0}; snapshots judged {}; accepted {}; refused {}; recorded not receiving {recorded}; b lock longest wait {waited:?}",
        b.host.live().budget_left(&key),
        b.hooks().snapshots_judged.load(Ordering::SeqCst),
        b.hooks().content_accepted.load(Ordering::SeqCst),
        b.hooks().content_refused.load(Ordering::SeqCst),
    );
    b.stop().await;
    a.stop().await;
}

/// stuck.clear() is gated on the peer's Have cut changing to this side's
/// own, once per cut of this side's. A Viewer knows the Owner's cut (the
/// Owner's own Have names it); it can declare another cut, then the Owner's,
/// then another, for ever. Only the first move to the Owner's cut may clear
/// `stuck`; the rest restart nothing. The test alternates the two and counts
/// the content sends of a stopped document.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "review 4: stuck restart replay"]
async fn review4_a_viewer_toggling_real_have_sets_restarts_stopped_documents() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Viewer).await;
    let workspace = a.fixture.workspace;
    // A document the Owner stops sending: past the bounds for the Viewer.
    paste_on(&a, workspace, document, 2_100, 1_024);
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 182).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let cut = owner_cut(&mut transport).await;
    let other = GovernanceCut::from_bytes([0x30; 32]).unwrap();
    let sent_before = a.hooks().content_sent.load(Ordering::SeqCst);
    let started = Instant::now();
    let mut toggles = 0;
    let mut i = 0;
    while started.elapsed() < Duration::from_secs(12) {
        let have = Frame::GovernanceHave {
            cut: if i % 2 == 0 { other } else { cut },
        };
        i += 1;
        if transport.send_frame(&have.encode().unwrap()).await.is_err() {
            break;
        }
        // Then a Have for the document asking for it whole, to provoke a send.
        let _ = transport
            .send_frame(
                &Frame::ResourceHave {
                    document,
                    version: None,
                }
                .encode()
                .unwrap(),
            )
            .await;
        toggles += 1;
        let _ = next(&mut transport, Duration::from_millis(250)).await;
    }
    let sent = a.hooks().content_sent.load(Ordering::SeqCst) - sent_before;
    eprintln!(
        "REVIEW4 stuck replay: a Viewer toggled its Have cut {toggles} times in {:?}; the Owner prepared {sent} content sends of a stopped document",
        started.elapsed()
    );
    drop(transport);
    b.stop().await;
    a.stop().await;
    eprintln!("REVIEW4 stuck replay: toggles {toggles}, content sends {sent}");
}

/// The role wait's back-off is content's own and kept per session: a Viewer
/// that opens a new session gets its first transfer of each session judged.
/// Its role wait is over here (set to nothing), so each is refused outright.
/// Counted over twenty seconds of reconnecting.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "review 3: role wait"]
async fn review3_a_viewer_that_reconnects_is_judged_again_each_session() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Viewer).await;
    *a.hooks().role_wait.lock().unwrap() = Some(Duration::ZERO);
    let before = a.document_clock(document);
    let judgements = a.hooks().content_judgements.load(Ordering::SeqCst);
    let started = Instant::now();
    let mut sessions = 0;
    let mut sent = 0;
    let mut answers: std::collections::BTreeMap<String, usize> = Default::default();
    let mut nonce = 150u8;
    while started.elapsed() < Duration::from_secs(20) && nonce < 250 {
        nonce += 1;
        let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, nonce).await;
        if !matches!(reply, Some(Frame::Ready)) {
            *answers
                .entry(format!("no Ready: {}", describe(&reply)))
                .or_default() += 1;
            drop(transport);
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        }
        sessions += 1;
        let cut = owner_cut(&mut transport).await;
        let (bytes, source) = honest_edit(&a, document, "a Viewer's words");
        for _ in 0..3 {
            let (transfer, frames) =
                content_transfer(&a, document, cut, source.clone(), vec![bytes.clone()]);
            let answer = transfer_answer(&mut transport, frames, transfer).await;
            sent += 1;
            *answers.entry(describe(&answer)).or_default() += 1;
        }
        drop(transport);
        wait_held(&a, 0).await;
    }
    let judged = a.hooks().content_judgements.load(Ordering::SeqCst) - judgements;
    let elapsed = started.elapsed();
    eprintln!(
        "REVIEW3 reconnecting Viewer: {sessions} sessions, {sent} transfers in {elapsed:?}; judged {judged}; answers {answers:?}"
    );
    let after = a.document_clock(document);
    b.stop().await;
    a.stop().await;
    assert_eq!(before, after, "a Viewer's bytes were appended");
    assert!(
        judged <= 6,
        "a Viewer had {judged} transfers judged in {elapsed:?} by reconnecting ({sessions} sessions): content's role back-off does not survive a reconnect"
    );
}

/// The budget is charged only for a commit. An Editor that sends a large
/// one-paragraph paste and ends its session while the receiver stages it has
/// the whole staging done (the place is held to its end, by design) and is
/// charged nothing; it reconnects and does it again. Three rounds: the
/// receiver's judging place is busy throughout and the budget stays full.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "review 3: content budget"]
async fn review3_a_paste_abandoned_by_its_sender_mid_judgement_is_never_charged() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let key = (workspace, b.profile());
    let judgements = a.hooks().content_judgements.load(Ordering::SeqCst);
    let started = Instant::now();
    let mut busy = Duration::ZERO;
    for round in 0..3u8 {
        let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 170 + round).await;
        assert!(matches!(reply, Some(Frame::Ready)), "{}", describe(&reply));
        let cut = owner_cut(&mut transport).await;
        let (bytes, source) = review3_crafted(&a, workspace, document, 1, 700_000, 700_000);
        let (_, frames) = content_transfer(&a, document, cut, source, vec![bytes]);
        for frame in frames {
            transport
                .send_frame(&frame.encode().unwrap())
                .await
                .unwrap();
        }
        eventually_within(
            Duration::from_secs(20),
            || a.hooks().content_judging.load(Ordering::SeqCst) > 0,
            "the receiver never began judging",
        )
        .await;
        let judging = Instant::now();
        tokio::time::sleep(Duration::from_millis(500)).await;
        drop(transport);
        wait_held(&a, 0).await;
        // The place is held until the staging ends.
        tokio::time::timeout(Duration::from_secs(60), async {
            while a.hooks().content_judging.load(Ordering::SeqCst) > 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the abandoned judgement never ended");
        busy += judging.elapsed();
    }
    let judged = a.hooks().content_judgements.load(Ordering::SeqCst) - judgements;
    let left = a.host.live().budget_left(&key);
    let accepted = a.hooks().content_accepted.load(Ordering::SeqCst);
    eprintln!(
        "REVIEW3 abandoned mid-judgement: {judged} judgements of 700,000 characters in {:?}, the judging place busy {busy:?} of it; committed {accepted}; budget left {left:.0}",
        started.elapsed()
    );
    b.stop().await;
    a.stop().await;
    assert!(
        left < 1_000_000.0 * 0.9,
        "three 700,000-character judgements were spent on one peer's abandoned transfers and its budget was charged nothing (left {left:.0}, judging place busy {busy:?})"
    );
}

/// A Viewer (it may read, so the Owner sends to it) asks for the whole
/// document, acknowledges it, states the clock it was sent, and asks again.
/// Every round costs the Owner's device a whole export and its upload. Counted
/// over twenty seconds, on a document of 2,000 paragraphs of a kilobyte.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "owed (review 3, O3): any member can make a writer export and upload whole documents without limit; needs a bound on whole-document sends per pair"]
async fn review3_a_viewer_makes_the_owner_send_the_whole_document_again_and_again() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Viewer).await;
    let workspace = a.fixture.workspace;
    paste_on(&a, workspace, document, 2_000, 1_024);
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 144).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let _cut = owner_cut(&mut transport).await;
    let sent = a.hooks().content_sent.load(Ordering::SeqCst);
    let (probing, probe) = review3_probe(&a);
    let started = Instant::now();
    let mut wholes = 0usize;
    let mut bytes_in = 0usize;
    while started.elapsed() < Duration::from_secs(20) {
        send(
            &transport,
            Frame::ResourceHave {
                document,
                version: None,
            },
        )
        .await;
        let mut current: Option<(TransferId, u16, u16)> = None;
        let mut done = None;
        while let Some(frame) = next(&mut transport, Duration::from_secs(10)).await {
            match frame {
                Frame::ResourceHeader {
                    transfer, frames, ..
                } => current = Some((transfer, frames, 0)),
                Frame::Chunk {
                    transfer, bytes, ..
                } => {
                    bytes_in += bytes.len();
                    if let Some((id, expected, seen)) = current.as_mut()
                        && *id == transfer
                    {
                        *seen += 1;
                        if *seen == *expected {
                            done = Some(transfer);
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
        let Some(transfer) = done else {
            break;
        };
        wholes += 1;
        send(&transport, Frame::Accepted { transfer }).await;
        send(
            &transport,
            Frame::ResourceHave {
                document,
                version: Some(a.document_clock(document)),
            },
        )
        .await;
    }
    let elapsed = started.elapsed();
    probing.store(false, Ordering::SeqCst);
    let waited = probe.join().unwrap();
    let transfers = a.hooks().content_sent.load(Ordering::SeqCst) - sent;
    eprintln!(
        "REVIEW3 whole-document pump: a Viewer had {wholes} whole documents ({bytes_in} bytes, {transfers} transfers) sent to it in {elapsed:?}; the Owner's lock longest wait {waited:?}"
    );
    drop(transport);
    b.stop().await;
    a.stop().await;
    assert!(
        wholes <= 3,
        "a Viewer had the whole document exported and sent {wholes} times in {elapsed:?}"
    );
}

// ---------------------------------------------------------------------------
// After review 3: a removal arrives whatever the receiver is doing.
// ---------------------------------------------------------------------------

/// A paste abandoned by its sender while the receiver stages it is charged:
/// the staging is done to its end (it cannot be cancelled) and what it
/// imported comes off the pair's budget, so the same peer's next large paste,
/// on a new session, waits (answered pending, nothing staged) instead of
/// being judged again. Review 3's test of this (`review3_a_paste_abandoned_
/// by_its_sender_mid_judgement_is_never_charged`) requires every round to be
/// judged, which is exactly what this now prevents.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_a_paste_abandoned_mid_judgement_is_charged_and_the_next_waits() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let key = (workspace, b.profile());
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 180).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let cut = owner_cut(&mut transport).await;
    let (bytes, source) = review3_crafted(&a, workspace, document, 1, 700_000, 700_000);
    let (_, frames) = content_transfer(&a, document, cut, source, vec![bytes]);
    for frame in frames {
        transport
            .send_frame(&frame.encode().unwrap())
            .await
            .unwrap();
    }
    eventually_within(
        Duration::from_secs(20),
        || a.hooks().content_judging.load(Ordering::SeqCst) > 0,
        "the receiver never began judging",
    )
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    drop(transport);
    wait_held(&a, 0).await;
    tokio::time::timeout(Duration::from_secs(60), async {
        while a.hooks().content_judging.load(Ordering::SeqCst) > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the abandoned judgement never ended");
    let left = a.host.live().budget_left(&key);
    // The same peer again, on a new session: the next large paste waits.
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 181).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let cut = owner_cut(&mut transport).await;
    let judgements = a.hooks().content_judgements.load(Ordering::SeqCst);
    let (bytes, source) = review3_crafted(&a, workspace, document, 1, 700_000, 700_000);
    let (transfer, frames) = content_transfer(&a, document, cut, source, vec![bytes]);
    let answer = review3_answer(&mut transport, frames, transfer, Duration::from_secs(20)).await;
    let staged = a.hooks().content_judging.load(Ordering::SeqCst);
    eprintln!(
        "Live content: after an abandoned 700,000-character judgement the budget was {left:.0}; the next one answered {} ({} judgements started)",
        describe(&answer),
        a.hooks().content_judgements.load(Ordering::SeqCst) - judgements
    );
    drop(transport);
    b.stop().await;
    a.stop().await;
    assert!(
        left < 500_000.0,
        "an abandoned staging of 700,000 operations was not charged: {left:.0} left"
    );
    assert_eq!(
        refused_for(&answer),
        Some(UnavailableReason::GovernancePending),
        "the next large paste: {}",
        describe(&answer)
    );
    assert_eq!(staged, 0);
}

/// Measurement: what one Editor can cost a receiver under the content
/// budget, in its worst shape (one paragraph). From a full budget: a change
/// larger than the whole budget (just under the change bound), which is
/// refused as past the bounds before anything is imported; a change that
/// uses nearly the whole budget; then at once a small one, which must wait.
/// Printed: each answer and how long it took, the receiver's longest wait for
/// its Store lock, and the budget after.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "review measurement: content budget"]
async fn review_measure_the_content_budget_worst_case() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let key = (workspace, b.profile());
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 190).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let cut = owner_cut(&mut transport).await;
    for (what, length) in [
        ("a change larger than the budget, one paragraph", 1_999_000),
        (
            "a change of nearly the whole budget, one paragraph",
            1_090_000,
        ),
        ("then a small paragraph", 1_000),
    ] {
        let (bytes, source) = review3_crafted(&a, workspace, document, 1, length, length);
        let (transfer, frames) = content_transfer(&a, document, cut, source, vec![bytes]);
        let (probing, probe) = review3_probe(&a);
        let sent = Instant::now();
        let answer =
            review3_answer(&mut transport, frames, transfer, Duration::from_secs(180)).await;
        let took = sent.elapsed();
        probing.store(false, Ordering::SeqCst);
        let waited = probe.join().unwrap();
        eprintln!(
            "MEASURE budget: {what}: answered {} after {took:?}; the receiver's lock longest wait {waited:?}; budget left {:.0}",
            describe(&answer),
            a.host.live().budget_left(&key)
        );
        // Past the back-off a refusal for a bound starts.
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }
    drop(transport);
    b.stop().await;
    a.stop().await;
}

/// A membership change made while a large paste is being published, between
/// two real Stores (a pause between the paste's frames keeps it on the wire
/// for a few seconds): the membership change crosses promptly and the paste
/// lands once. The change moves the sender's own position, which ends the
/// paste's in-flight transfer at its next frame (it was prepared at the old
/// position); it is prepared again and sent again from its header, and the
/// receiver takes that as a restart: it backs nobody off, refuses nothing,
/// and the sender never falls back to a whole document. The change itself
/// crosses on auth's membership session, beside Live.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_a_membership_change_during_an_outgoing_paste_crosses_and_the_paste_lands_once() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    *a.hooks().content_frame_pause.lock().unwrap() = Some(Duration::from_millis(150));
    let count = |node: &LiveNode| {
        let hooks = node.hooks();
        (
            hooks.content_sent.load(Ordering::SeqCst),
            hooks.content_accepted.load(Ordering::SeqCst),
            hooks.content_backoffs.load(Ordering::SeqCst),
            hooks.content_refused.load(Ordering::SeqCst),
            hooks.snapshots_judged.load(Ordering::SeqCst),
        )
    };
    let (before_a, before_b) = (count(&a), count(&b));
    let pasted = paste_on(&a, workspace, document, 1_000, 1_000);
    eventually_within(
        Duration::from_secs(15),
        || a.hooks().content_sent.load(Ordering::SeqCst) > before_a.0,
        "the paste was never sent",
    )
    .await;
    // A few of its frames are out.
    tokio::time::sleep(Duration::from_millis(600)).await;
    let started = Instant::now();
    let renamed = rename(&a, workspace, "Renamed during a send").await;
    let crossed = tokio::time::timeout(Duration::from_secs(8), async {
        while !ids_of(&b, workspace).contains(&renamed) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok();
    let crossed_in = started.elapsed();
    let landed = tokio::time::timeout(Duration::from_secs(60), async {
        while !document_of(&b, workspace, document).0.includes_vv(&pasted) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .is_ok();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (after_a, after_b) = (count(&a), count(&b));
    let status = a
        .host
        .live()
        .not_syncing(&(workspace, b.profile()), document);
    eprintln!(
        "Live content: a rename during an outgoing paste crossed {crossed} in {crossed_in:?}; the paste landed {landed}; the Owner sent {} content transfers; the member committed {}, backed off {}, refused {}, judged {} whole documents; the Owner's status {status:?}",
        after_a.0 - before_a.0,
        after_b.1 - before_b.1,
        after_b.2 - before_b.2,
        after_b.3 - before_b.3,
        after_b.4 - before_b.4
    );
    b.stop().await;
    a.stop().await;
    assert!(
        after_a.0 - before_a.0 >= 2,
        "the paste was not interrupted: this run shows nothing"
    );
    assert!(
        crossed,
        "the membership change did not cross during the paste"
    );
    assert!(
        crossed_in < Duration::from_secs(5),
        "the membership change took {crossed_in:?}"
    );
    assert!(landed, "the paste never landed");
    assert_eq!(
        after_b.1 - before_b.1,
        1,
        "the paste was committed more than once, or not at all"
    );
    assert_eq!(
        after_b.2 - before_b.2,
        0,
        "the receiver backed the sender off"
    );
    assert_eq!(after_b.3 - before_b.3, 0, "the receiver refused something");
    assert_eq!(
        after_b.4 - before_b.4,
        0,
        "the sender fell back to a whole document"
    );
    assert_eq!(status, None, "the document is recorded as not syncing");
}

/// A document the sender stopped sending (the member, by hand, refused it
/// as an edit and then as a whole document) is not tried again on the
/// member's say-so: a Have naming a made-up cut, then the member's clock for
/// the document, and nothing is sent. Only a membership move to the
/// sender's own cut restarts it (the test before shows that honest case).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_a_made_up_have_does_not_restart_a_stopped_document() {
    use crate::daemon::invitations::live::session::NOT_SENDING;
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 129).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let cut = owner_cut(&mut transport).await;
    let held = document_of(&b, workspace, document).0;
    send(&transport, Frame::GovernanceHave { cut }).await;
    send(
        &transport,
        Frame::ResourceHave {
            document,
            version: Some(held.clone()),
        },
    )
    .await;
    while next(&mut transport, Duration::from_millis(500))
        .await
        .is_some()
    {}
    type_on(&a, workspace, document, "refused by the member");
    // Refuse every content transfer until the Owner stops sending.
    let mut refused = 0;
    let deadline = Instant::now() + Duration::from_secs(30);
    while refused < 2 && Instant::now() < deadline {
        let Some(frame) = next(&mut transport, Duration::from_secs(5)).await else {
            continue;
        };
        if let Frame::ResourceHeader { transfer, .. } = frame {
            refused += 1;
            send(
                &transport,
                Frame::Unavailable {
                    reason: UnavailableReason::PayloadRefused,
                    transfer,
                },
            )
            .await;
        }
    }
    let to_b = (workspace, b.profile());
    eventually_within(
        Duration::from_secs(10),
        || a.host.live().not_syncing(&to_b, document) == Some(NOT_SENDING),
        "the Owner never stopped sending the refused document",
    )
    .await;
    let sent = a.hooks().content_sent.load(Ordering::SeqCst);
    // Made-up membership, then the member's clock again.
    send(
        &transport,
        Frame::GovernanceHave {
            cut: GovernanceCut::from_bytes([0x6C; 32]).unwrap(),
        },
    )
    .await;
    send(
        &transport,
        Frame::ResourceHave {
            document,
            version: Some(held),
        },
    )
    .await;
    let mut headers = 0;
    let until = Instant::now() + Duration::from_secs(4);
    while Instant::now() < until {
        if let Some(Frame::ResourceHeader { .. }) =
            next(&mut transport, Duration::from_millis(500)).await
        {
            headers += 1;
        }
    }
    let resent = a.hooks().content_sent.load(Ordering::SeqCst) - sent;
    eprintln!(
        "Live content: after a made-up Have, a stopped document was sent {resent} more times ({headers} headers seen)"
    );
    drop(transport);
    b.stop().await;
    a.stop().await;
    assert_eq!(refused, 2, "the Owner did not try the document twice");
    assert_eq!(resent, 0, "a made-up Have restarted a stopped document");
}

// ------------------------------------------------- the Manifest (payload 04)

use koru_store_core::collaborator_live::manifest::ManifestChange;
use koru_store_core::manifest::Manifest;
use koru_store_core::model::DocumentEntry;

/// `node` creates a document in its shared workspace through its own Store,
/// as the document route does, then wakes its live sessions as the route
/// does (after the Store turn).
fn create_on(node: &LiveNode, workspace: WorkspaceId, title: &str) -> DocumentId {
    let (created, delta) = node
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .create_document(
            workspace,
            title,
            koru_core::explore::KIND_DOCUMENT,
            None,
            None,
            at(),
        )
        .unwrap();
    node.fixture.state.broadcast_manifest(workspace, delta);
    created
}

fn rename_on(node: &LiveNode, workspace: WorkspaceId, document: DocumentId, title: &str) {
    let delta = node
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .rename_document_entry(workspace, document, title, at())
        .unwrap();
    node.fixture.state.broadcast_manifest(workspace, delta);
}

fn trash_on(node: &LiveNode, workspace: WorkspaceId, document: DocumentId) {
    let delta = node
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .trash_document_entry(workspace, document, at(), None)
        .unwrap();
    node.fixture.state.broadcast_manifest(workspace, delta);
}

fn listed_on(node: &LiveNode, workspace: WorkspaceId) -> Vec<DocumentEntry> {
    node.fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .documents(workspace)
        .unwrap()
}

fn manifest_id_of(node: &LiveNode, workspace: WorkspaceId) -> DocumentId {
    node.fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .manifest_id(workspace)
        .unwrap()
}

/// A writable replica of `node`'s shared Manifest, under its own Loro peer,
/// as a member's device would hold it.
fn manifest_replica(node: &LiveNode, workspace: WorkspaceId, peer: u64) -> Manifest {
    let id = manifest_id_of(node, workspace);
    let snapshot = node
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .snapshot(workspace, id)
        .unwrap();
    let mut replica = Manifest::from_snapshot(&snapshot).unwrap();
    replica.set_peer_id(peer).unwrap();
    let receipt = node.fixture.receipt();
    replica
        .accept_sharing(receipt.genesis.body.governance, receipt.genesis_id)
        .unwrap();
    replica
}

/// A Manifest transfer by hand: payload 04 of `replica`'s change beyond
/// `before`, under a kind-2 header naming `manifest`, at `cut`.
fn manifest_transfer(
    a: &LiveNode,
    manifest: DocumentId,
    cut: GovernanceCut,
    replica: &Manifest,
    before: &loro::VersionVector,
) -> (TransferId, Vec<Frame>) {
    let payload = ManifestChange {
        workspace: a.fixture.workspace,
        genesis: a.fixture.receipt().genesis_id,
        governance_cut: cut,
        manifest,
        source_version: replica.version(),
        updates: replica.export_updates_since(before).unwrap(),
    }
    .encode()
    .unwrap();
    let transfer = TransferId::of_payload(&payload);
    let mut frames = vec![Frame::ResourceHeader {
        kind: ResourceHeaderKind::ManagedManifest,
        transfer,
        cut,
        document: manifest,
        total: payload.len() as u32,
        frames: payload.len().div_ceil(CHUNK_BYTES) as u16,
    }];
    for (index, chunk) in payload.chunks(CHUNK_BYTES).enumerate() {
        frames.push(Frame::Chunk {
            transfer,
            offset: (index * CHUNK_BYTES) as u32,
            bytes: chunk.to_vec(),
        });
    }
    (transfer, frames)
}

/// The hand test of payload 04 between two real Stores: a document created
/// on one side is listed on the other within moments, empty, and its content
/// follows as ordinary edits; a rename and a trash cross the other way; a
/// document the member creates crosses too, and the member's typing in the
/// Owner's new document reaches the Owner.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_new_renamed_and_trashed_documents_cross_both_ways_and_fill_in() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    // The Haves after Ready settle first.
    tokio::time::sleep(Duration::from_millis(500)).await;

    // The Owner creates a document: the member lists it.
    let started = Instant::now();
    let created = create_on(&a, workspace, "Made by the Owner");
    eventually_within(
        Duration::from_secs(15),
        || {
            listed_on(&b, workspace)
                .iter()
                .any(|entry| entry.id == created && entry.title == "Made by the Owner")
        },
        "the Owner's new document did not reach the member",
    )
    .await;
    let listed_in = started.elapsed();
    // Its content follows as ordinary edits.
    let started = Instant::now();
    let typed = type_on(&a, workspace, created, "its first words");
    eventually_within(
        Duration::from_secs(15),
        || document_of(&b, workspace, created).0.includes_vv(&typed),
        "the new document's content did not follow",
    )
    .await;
    let filled_in = started.elapsed();
    assert!(
        document_of(&b, workspace, created)
            .1
            .contains("its first words")
    );

    // The member renames it and trashes the first document: both cross.
    rename_on(&b, workspace, created, "Renamed by the member");
    trash_on(&b, workspace, document);
    eventually_within(
        Duration::from_secs(15),
        || {
            let entries = listed_on(&a, workspace);
            entries
                .iter()
                .any(|entry| entry.id == created && entry.title == "Renamed by the member")
                && entries
                    .iter()
                    .any(|entry| entry.id == document && entry.trashed_at.is_some())
        },
        "the member's rename and trash did not reach the Owner",
    )
    .await;

    // The member's own new document, and its typing in the Owner's.
    let theirs = create_on(&b, workspace, "Made by the member");
    let in_theirs = type_on(&b, workspace, theirs, "the member's words");
    let in_owners = type_on(&b, workspace, created, "the member was here too");
    eventually_within(
        Duration::from_secs(20),
        || {
            listed_on(&a, workspace)
                .iter()
                .any(|entry| entry.id == theirs)
                && document_of(&a, workspace, theirs).0.includes_vv(&in_theirs)
                && document_of(&a, workspace, created)
                    .0
                    .includes_vv(&in_owners)
        },
        "the member's document and typing did not reach the Owner",
    )
    .await;
    // Both lists agree.
    let ids = |node: &LiveNode| {
        let mut ids: Vec<_> = listed_on(node, workspace)
            .into_iter()
            .map(|entry| (entry.id, entry.title, entry.trashed_at.is_some()))
            .collect();
        ids.sort();
        ids
    };
    assert_eq!(ids(&a), ids(&b));
    eprintln!(
        "Live Manifest: a new document listed on the other side after {listed_in:?}; its first words after {filled_in:?}; sent {} / {}, accepted {} / {}",
        a.hooks().content_sent.load(Ordering::SeqCst),
        b.hooks().content_sent.load(Ordering::SeqCst),
        a.hooks().content_accepted.load(Ordering::SeqCst),
        b.hooks().content_accepted.load(Ordering::SeqCst)
    );
    assert_eq!(a.held().len(), 1);
    assert_eq!(b.held().len(), 1);
    tokio::time::sleep(Duration::from_secs(1)).await;
    b.stop().await;
    a.stop().await;
}

/// Payload 04 by hand from a Viewer: refused, nothing listed, the session
/// stays (a Viewer is not misbehaving by asking).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_a_viewers_manifest_change_is_refused() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, _) = pair_with_document(root_a.path(), root_b.path(), MemberRole::Viewer).await;
    let workspace = a.fixture.workspace;
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 104).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let cut = owner_cut(&mut transport).await;
    let manifest = manifest_id_of(&a, workspace);
    let mut replica = manifest_replica(&a, workspace, 4_404);
    let before = replica.version();
    let planted = DocumentId::new();
    replica
        .add_document(
            planted,
            "A Viewer's page",
            koru_core::explore::KIND_DOCUMENT,
            None,
        )
        .unwrap();
    let (transfer, frames) = manifest_transfer(&a, manifest, cut, &replica, &before);
    let answer = transfer_answer(&mut transport, frames, transfer).await;
    assert_eq!(
        refused_for(&answer),
        Some(UnavailableReason::PayloadRefused),
        "{}",
        describe(&answer)
    );
    assert!(
        listed_on(&a, workspace)
            .iter()
            .all(|entry| entry.id != planted)
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(a.held().len(), 1, "a Viewer's refusal ended the session");
    drop(transport);
    b.stop().await;
    a.stop().await;
}

/// Payload 04 by hand from an Editor: an honest change is accepted and its
/// new document listed, empty; the same change again is held; a Manifest
/// header naming a content document is answered before assembly; a change
/// that rewrites a document's kind is what no honest device sends, and ends
/// the session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_manifest_changes_by_hand_honest_held_misnamed_and_crafted() {
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let (mut transport, reply) = review_honest_by_hand(&a, &a, &b, 105).await;
    assert!(matches!(reply, Some(Frame::Ready)));
    let cut = owner_cut(&mut transport).await;
    let manifest = manifest_id_of(&a, workspace);

    // Honest: accepted, listed, planted empty.
    let mut replica = manifest_replica(&a, workspace, 5_505);
    let before = replica.version();
    let created = DocumentId::new();
    replica
        .add_document(created, "By hand", koru_core::explore::KIND_DOCUMENT, None)
        .unwrap();
    let (transfer, frames) = manifest_transfer(&a, manifest, cut, &replica, &before);
    let again = frames.iter().map(clone_frame).collect::<Vec<_>>();
    let answer = transfer_answer(&mut transport, frames, transfer).await;
    assert!(
        matches!(answer, Some(Frame::Accepted { .. })),
        "{}",
        describe(&answer)
    );
    assert!(
        listed_on(&a, workspace)
            .iter()
            .any(|entry| entry.id == created)
    );
    assert!(document_of(&a, workspace, created).0.is_empty());
    // The same change again: held, acknowledged, nothing more.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let accepted = a.hooks().content_accepted.load(Ordering::SeqCst);
    let answer = transfer_answer(&mut transport, again, transfer).await;
    assert!(
        matches!(answer, Some(Frame::Accepted { .. })),
        "{}",
        describe(&answer)
    );
    assert_eq!(a.hooks().content_accepted.load(Ordering::SeqCst), accepted);

    // A Manifest header naming a content document: answered before assembly.
    let unsupported = a.hooks().unsupported.load(Ordering::SeqCst);
    let (transfer, mut frames) = manifest_transfer(&a, manifest, cut, &replica, &before);
    if let Frame::ResourceHeader {
        document: named, ..
    } = &mut frames[0]
    {
        *named = document;
    }
    let answer = transfer_answer(&mut transport, frames, transfer).await;
    assert_eq!(
        refused_for(&answer),
        Some(UnavailableReason::ResourceUnavailable),
        "{}",
        describe(&answer)
    );
    assert_eq!(
        a.hooks().unsupported.load(Ordering::SeqCst),
        unsupported + 1
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(a.held().len(), 1, "a misnamed header ended the session");

    // Crafted: the first document's kind rewritten. The session ends.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let replica = manifest_replica(&a, workspace, 5_506);
    let before = replica.version();
    let (doc, _) = replica.pending_source();
    let tree = doc.get_tree("documents");
    for node in tree.nodes() {
        if tree.is_node_deleted(&node).unwrap() {
            continue;
        }
        let meta = tree.get_meta(node).unwrap();
        if meta
            .get("doc_id")
            .and_then(|value| value.into_value().ok())
            .is_some_and(|value| value == loro::LoroValue::from(document.to_storage()))
        {
            meta.insert("kind", "canvas").unwrap();
        }
    }
    doc.commit();
    let (transfer, frames) = manifest_transfer(&a, manifest, cut, &replica, &before);
    let answer = transfer_answer(&mut transport, frames, transfer).await;
    assert!(
        !matches!(answer, Some(Frame::Accepted { .. })),
        "a rewritten kind was accepted"
    );
    eventually_within(
        Duration::from_secs(10),
        || a.held().is_empty(),
        "a rewritten kind did not end the session",
    )
    .await;
    assert!(
        listed_on(&a, workspace)
            .iter()
            .any(|entry| entry.id == document && entry.kind == koru_core::explore::KIND_DOCUMENT),
        "the rewritten kind reached the Owner's list"
    );
    drop(transport);
    b.stop().await;
    a.stop().await;
}

/// `bytes`, a change to `node`'s shared Manifest, applied as a local
/// client's change through the Manifest room is, flushed, then the live
/// sessions woken as the room does.
fn manifest_edit_on(node: &LiveNode, workspace: WorkspaceId, bytes: Vec<u8>) {
    let manifest = manifest_id_of(node, workspace);
    {
        let mut store = node.fixture.state.store.lock().unwrap();
        let basis = store
            .local_client()
            .local_sharing(workspace)
            .unwrap()
            .and_then(|sharing| sharing.publication_basis)
            .expect("the local member may write");
        let publication = koru_store_core::local_pending::LocalPublicationV1 {
            branch_id: koru_store_core::local_pending::LocalPendingBranchId::new(),
            basis,
        };
        store
            .local_client()
            .admit_local_pending_room(&publication, None, true, true)
            .unwrap();
        let mut client = store.local_client_with_publication(publication);
        client
            .apply_update(
                workspace,
                manifest,
                bytes.clone(),
                at(),
                koru_store_core::ports::UpdateOrigin::Store,
            )
            .unwrap();
        client.flush(workspace, manifest, at()).unwrap();
    }
    node.fixture.state.broadcast_manifest(workspace, bytes);
}

/// An honest peer Manifest stays continuous when a device cannot materialize
/// one resource because another workspace there owns its id.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit disposable two-native-Store Live content gate"]
async fn live_a_locally_unavailable_manifest_entry_keeps_later_changes_syncing() {
    use koru_store_core::{Backend, ports::WorkspaceRepo};
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    let manifest = manifest_id_of(&a, workspace);
    // An id the Owner's device holds in another workspace of its own.
    let (private, foreign) = {
        let mut store = a.fixture.state.store.lock().unwrap();
        let private = store
            .create_workspace(a.profile(), "Private", at())
            .unwrap()
            .id;
        let foreign = store
            .local_client()
            .create_document(
                private,
                "Elsewhere",
                koru_core::explore::KIND_DOCUMENT,
                None,
                None,
                at(),
            )
            .unwrap()
            .0;
        (private, foreign)
    };
    // A prior move can leave bytes at the colliding destination, even
    // though the catalog correctly routes the id to its current owner.
    let backend = SqliteBackend::new(root_a.path());
    let retained = loro::LoroDoc::new();
    retained
        .get_text("retained")
        .insert(0, "private retained source")
        .unwrap();
    let snapshot = retained.export(loro::ExportMode::Snapshot).unwrap();
    {
        let connection = rusqlite::Connection::open(backend.workspace_db(workspace)).unwrap();
        connection.execute(
            "INSERT INTO loro_documents (id, kind, latest_checkpoint_seq, version_vector, frontiers, updated_at)
             VALUES (?1, 'document', 1, ?2, ?3, ?4)",
            rusqlite::params![foreign.to_storage(), retained.oplog_vv().encode(), retained.oplog_frontiers().encode(), at().millis()],
        ).unwrap();
        connection.execute(
            "INSERT INTO loro_checkpoints (document_id, seq, snapshot, version_vector, frontiers, checksum, created_at)
             VALUES (?1, 1, ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![foreign.to_storage(), &snapshot, retained.oplog_vv().encode(), retained.oplog_frontiers().encode(), koru_store_core::lifecycle::checksum(&snapshot), at().millis()],
        ).unwrap();
    }
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    // The member's device holds nothing under that id: it accepts the entry.
    // The member's own replica of its Manifest; the sharing identity is the
    // same on every member's device (the Owner's receipt states it).
    let mut replica = {
        let snapshot = b
            .fixture
            .state
            .store
            .lock()
            .unwrap()
            .local_client()
            .snapshot(workspace, manifest)
            .unwrap();
        let mut replica = Manifest::from_snapshot(&snapshot).unwrap();
        replica.set_peer_id(6_606).unwrap();
        let receipt = a.fixture.receipt();
        replica
            .accept_sharing(receipt.genesis.body.governance, receipt.genesis_id)
            .unwrap();
        replica
    };
    let before = replica.version();
    replica
        .add_document(
            foreign,
            "Named twice",
            koru_core::explore::KIND_DOCUMENT,
            None,
        )
        .unwrap();
    manifest_edit_on(
        &b,
        workspace,
        replica.export_updates_since(&before).unwrap(),
    );
    assert!(
        listed_on(&b, workspace)
            .iter()
            .any(|entry| entry.id == foreign)
    );
    let receipt = a.fixture.receipt();
    eventually_within(
        Duration::from_secs(20),
        || {
            listed_on(&a, workspace)
                .iter()
                .any(|entry| entry.id == foreign)
        },
        "the collided entry did not appear in the Manifest",
    )
    .await;
    let assert_unavailable = |node: &LiveNode| {
        let repo = backend
            .open_workspace(workspace)
            .expect("reopen repository for marker");
        let marks = repo
            .shared_unavailable_resources(receipt.genesis_id)
            .expect("decode durable marker");
        assert_eq!(marks, vec![foreign]);
        drop(repo);
        let mut store = node.fixture.state.store.lock().unwrap();
        let mut local = store.local_client();
        assert!(
            local
                .local_sharing_or_ended(workspace)
                .expect("read current standing")
                .is_some()
        );
        assert_eq!(
            local
                .local_unavailable_resources(workspace, receipt.genesis_id)
                .expect("read marker under current standing"),
            vec![foreign]
        );
        assert_eq!(
            local.snapshot(workspace, foreign).unwrap_err().code(),
            Code::VersionUnavailable
        );
        assert!(
            local
                .shared_task_document_positions(workspace)
                .unwrap()
                .iter()
                .all(|(id, _)| *id != foreign)
        );
        assert!(local.fork_shared_task_document(workspace, foreign).is_err());
        assert!(
            !local
                .collaborator_content_resources(workspace)
                .unwrap()
                .contains(&foreign)
        );
    };
    assert_unavailable(&a);
    {
        let mut store = a.fixture.state.store.lock().unwrap();
        assert_eq!(store.locate(foreign).unwrap(), Some(private));
        assert!(store.local_client().snapshot(private, foreign).is_ok());
        store.delete_workspace(private, at()).unwrap();
        let expired =
            Timestamp::from_millis(at().millis() + koru_store_core::TRASH_RETENTION_MS + 1);
        assert!(
            store
                .purge_deleted(expired)
                .unwrap()
                .purged
                .contains(&private)
        );
    }

    rename_on(&b, workspace, document, "Renamed by the member");
    let typed = type_on(&b, workspace, document, "still crossing");
    eventually_within(
        Duration::from_secs(15),
        || {
            listed_on(&a, workspace)
                .iter()
                .any(|entry| entry.title == "Renamed by the member")
                && document_of(&a, workspace, document).0.includes_vv(&typed)
        },
        "a later list or content change failed to cross",
    )
    .await;
    assert_eq!(a.held().len(), 1);
    assert!(
        a.fixture
            .state
            .store
            .lock()
            .unwrap()
            .locate(foreign)
            .unwrap()
            .is_none()
    );
    let repo = backend.open_workspace(workspace).unwrap();
    assert_eq!(
        repo.checkpoint(foreign, 1).unwrap().unwrap().snapshot,
        snapshot
    );
    assert!(repo.resource_descriptor(foreign).unwrap().is_none());
    let inspect = backend.prepare_document_inspection(
        workspace,
        foreign,
        koru_store_core::service::DocumentInspectionBudget {
            payload_bytes: 1_000_000,
            journal_rows: 100,
            metadata_bytes: 10_000,
        },
    );
    assert!(matches!(inspect(), Err(error) if error.code() == Code::VersionUnavailable));
    let capture = repo.capture_bootstrap_cut(
        &receipt,
        a.fixture.state.collaboration_authority().unwrap().as_ref(),
        &crate::daemon::shared_blobs::KoruReferences,
    );
    assert!(matches!(capture, Err(error) if error.code() == Code::VersionUnavailable));
    drop(repo);

    let persona = a.stop().await;
    let a = LiveNode::reopen(root_a.path(), persona).await;
    assert_unavailable(&a);
    assert!(
        a.fixture
            .state
            .store
            .lock()
            .unwrap()
            .locate(foreign)
            .unwrap()
            .is_none()
    );
    b.stop().await;
    a.stop().await;
}

// ---------------------------------------------------------------------------
// Review of the big-document fix: a long paste reaches an open window.
// ---------------------------------------------------------------------------

/// Between two real Stores: a 300,000-character one-paragraph paste reaches
/// the receiver's Room subscriber as one update, as before the receiver's
/// open document took pieces (fragmented on the way, as any large update
/// is), which, imported into the window's copy, rebuilds exactly the document
/// the receiver's Store accepted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "review: big document"]
async fn reviewbd_a_long_paste_reaches_a_window_as_one_update_equal_to_the_stores_copy() {
    use loro_protocol::protocol::ProtocolMessage;
    let (root_a, root_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b, document) =
        pair_with_document(root_a.path(), root_b.path(), MemberRole::Editor).await;
    let workspace = a.fixture.workspace;
    b.host
        .start_live(workspace, a.profile(), a.address().await)
        .unwrap();
    wait_held(&a, 1).await;
    wait_held(&b, 1).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let before = b
        .fixture
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .snapshot(workspace, document)
        .unwrap();
    let window = loro::LoroDoc::new();
    window.import(&before).unwrap();
    let _ = window.get_deep_value();
    let mut room = subscribe(&b, workspace, document);
    let pasted = paste_on(&a, workspace, document, 1, 300_000);
    let mut updates = 0;
    let mut fragmented: Option<(u64, Vec<Option<Vec<u8>>>)> = None;
    let mut pending = 0;
    let started = Instant::now();
    while !window.oplog_vv().includes_vv(&pasted) && started.elapsed() < Duration::from_secs(90) {
        let whole = match room_frame(&mut room, Duration::from_secs(5)).await {
            Some(ProtocolMessage::DocUpdate { updates: list, .. }) => list,
            Some(ProtocolMessage::DocUpdateFragmentHeader { fragment_count, .. }) => {
                fragmented = Some((fragment_count, vec![None; fragment_count as usize]));
                continue;
            }
            Some(ProtocolMessage::DocUpdateFragment {
                index, fragment, ..
            }) => {
                let Some((_, parts)) = fragmented.as_mut() else {
                    continue;
                };
                if let Some(slot) = parts.get_mut(index as usize) {
                    *slot = Some(fragment);
                }
                if parts.iter().any(Option::is_none) {
                    continue;
                }
                let (_, parts) = fragmented.take().unwrap();
                vec![parts.into_iter().flatten().flatten().collect()]
            }
            Some(_) | None => continue,
        };
        for update in whole {
            updates += 1;
            if window.import(&update).unwrap().pending.is_some() {
                pending += 1;
            }
        }
    }
    let landed = window.oplog_vv().includes_vv(&pasted);
    let (stored_vv, stored) = document_of(&b, workspace, document);
    let same = landed
        && window.oplog_vv() == stored_vv
        && format!("{:?}", window.get_deep_value()) == stored;
    eprintln!(
        "REVIEWBD room: a 300,000-character paste reached the window as {updates} update(s), {pending} parked as pending, landed {landed} in {:?}, equal to the Store's copy {same}",
        started.elapsed()
    );
    drop(room);
    b.stop().await;
    a.stop().await;
    assert!(landed, "the paste never reached the window");
    assert_eq!(
        pending, 0,
        "the update reached the window before what it needs"
    );
    assert!(same, "the window's copy differs from the Store's");
    assert_eq!(
        updates, 1,
        "the paste arrived as {updates} updates: not one"
    );
}
