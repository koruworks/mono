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
use crate::daemon::invitations::live::session::{DEADLINE, Held};
use koru_device::collaboration::member_read_proof::Context;
use koru_network_bridge::wire::signer::{Anchors, Purpose, Refusal, SignError, SignerHandle};
use koru_network_bridge::wire::{Link, Side};
use koru_network_edge::CollaboratorAddress;
use koru_network_edge::collaborator::{CollaboratorSession, EdgeCollaboratorPort};
use koru_network_iroh::{IrohNetworkConfig, RelayProviderConfig, RuntimeHandle};
use koru_store_api::signer::{RecordSigner, SignerFuture, SigningError, SigningPurpose};
use std::sync::atomic::Ordering;
use std::time::Instant;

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
}

fn open_store(root: &std::path::Path) -> crate::WorkerStore {
    Store::open(
        SqliteCatalog::open(&root.join("catalog.db")).unwrap(),
        SqliteBackend::new(root),
    )
    .unwrap()
}

impl LiveNode {
    async fn create(root: &std::path::Path, seed: u8) -> Self {
        let mut store = open_store(root);
        let profile = store
            .create_profile("Work", None, None, Locale::default(), at())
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
        Self::open(store, persona).await
    }

    async fn reopen(root: &std::path::Path, persona: Persona) -> Self {
        Self::open(open_store(root), persona).await
    }

    async fn open(store: crate::WorkerStore, persona: Persona) -> Self {
        let ingress = Arc::new(Ingress::default());
        let runtime = RuntimeHandle::spawn_with_opaque_ingress(
            IrohNetworkConfig {
                relay_provider: RelayProviderConfig::Disabled,
                ..IrohNetworkConfig::isolated()
            },
            ingress.clone(),
        );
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
        let port = EdgeCollaboratorPort::new(Arc::new(gateway.clone()));
        let receive_link = gateway.clone();
        let delivery = port.clone();
        let pump = tokio::spawn(async move {
            while let Some(session) = receive_link.accepted().await {
                delivery.deliver(session);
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
        assert!(fixture.state.set_collaborator_port(Arc::new(port)));
        let host = crate::daemon::invitations::install_for_tests(
            &fixture.state,
            fixture.client.clone(),
            fixture.local.clone(),
            fixture.admission.clone(),
        );
        let listener = crate::daemon::invitations::Listener::start(&fixture.state).unwrap();
        eventually(|| runtime.collaborators_listening()).await;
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
        }
    }

    async fn stop(self) -> Persona {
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
        drop(self.fixture.stop().await);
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

    fn admitted(&self) -> usize {
        self.host.live().hooks.admitted.load(Ordering::SeqCst)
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
                code: code.clone(),
                consent,
                confirmed_member: member,
            },
        )
        .await
        .unwrap();
    // The Join is the precondition here, not the subject. A Join still stops
    // at admission now and then (about one in twenty-five): Start opens three
    // connections to the Owner within a few tens of milliseconds (the
    // explicit preview, the preview Accept repeats, the claim), and the
    // Owner's Agent refuses the third with "collaborator endpoint limit"
    // while the two finished previews still hold the endpoint's two slots
    // during their teardown. That is reported, not fixed here; such a Join
    // is resumed with its exact retained Request, as a person would, and
    // said so on stderr.
    let mut resumes = 0;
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
                retry @ WorkspaceJoinState::RetryLocal { .. } if resumes < 3 => {
                    resumes += 1;
                    eprintln!("Join resumed after {retry:?}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    joins
                        .accept(
                            bf.profile,
                            operation,
                            AcceptWorkspaceJoin::Resume {
                                expected_profile: bf.profile,
                                code: code.clone(),
                            },
                        )
                        .await
                        .unwrap();
                }
                other => panic!("Join stopped before publication: {other:?}"),
            }
        }
    })
    .await
    .unwrap();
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
    let c = LiveNode::create(root_c.path(), 83).await;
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
        // Begins, receives the answerer's proof, never sends its own.
        let opened = Instant::now();
        let mut transport = raw(&b, &a).await;
        send(&transport, opening(&a, &b, 1)).await;
        assert!(matches!(
            next(&mut transport, BOUND).await,
            Some(Frame::Challenge { .. })
        ));
        assert!(next(&mut transport, DEADLINE * 2).await.is_none());
        ended(opened);
    };
    let dribbles = async {
        // Whole valid frames, each well inside the channel's own frame and
        // idle limits, spaced so the honest Proof lands after the deadline.
        let opened = Instant::now();
        let mut transport = raw(&b, &a).await;
        tokio::time::sleep(DEADLINE / 2).await;
        send(&transport, opening(&a, &b, 2)).await;
        let Some(Frame::Challenge { initiator, .. }) = next(&mut transport, BOUND).await else {
            panic!("no Challenge");
        };
        let proof: [u8; 64] = b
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
    // A fresh session at the new cut is served.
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
/// Known to fail intermittently until the Owner's Agent stops counting
/// finished sessions against the per-endpoint cap of two: see the note in
/// [`join`].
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
