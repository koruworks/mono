// SPDX-License-Identifier: MPL-2.0

//! The Store-side signer port end to end: real in-memory SQLite Store, the
//! real local authority on the production `Published` policy, real bridge
//! Links over an in-process duplex, the real gateway adapter and the real
//! Agent-side decision with a real Ed25519 key. Creation seals come from the
//! real creation family over the same Link. The Agent's facts (which Profiles
//! it anchors) are scripted; the Agent's own answer to them is tested in
//! `koru-agent`. No listener, disk, Store process or telemetry.

use super::*;
use koru_account_runtime::identity::SqliteTrustRepository;
use koru_device::collaboration::{TrustedBindings, claim_proof};
use koru_device::{
    DeviceDescriptorV1, DeviceId, DevicePublicKey, DeviceSigningKey, ReplicationEndpointSecret,
    TrustRepository,
};
use koru_network_bridge::wire::Side;
use koru_network_bridge::wire::creation::{Issuer, IssuerHandle};
use koru_network_bridge::wire::signer::{Anchors, RecordKey, SignerHandle};
use koru_store_api::AppState;
use koru_store_api::signer::{SigningError, SigningRefusal};
use koru_store_core::admission::{Digest, Invitation, Mode, Request as AdmissionRequest, Target};
use koru_store_core::collaboration::{
    Action, ActivationBasis, ActivationEvidence, Appearance, BindingEvidenceId, FactBody,
    Generation, GenesisBody, Role, SignedFact, SignedGenesis,
};
use koru_store_core::creation::{
    Allocation, Intent, PublicationAuthority, Request, Retry, Seal, WorkspaceFields,
};
use koru_store_core::ids::AdmissionInvitationId;
use koru_store_core::profile_units::binding::{BindingReference, DeviceIdentity};
use koru_store_core::{Code, DocumentId, Error, Locale, ProfileId, Result, Timestamp, WorkspaceId};
use koru_store_server::local_authority::{LocalAuthority, Published};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use koru_sync_control::{
    AuthorizationSnapshot, ControlSessionId, LocalBinding, LocalBindingsSnapshot,
};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

const BOUND: Duration = Duration::from_secs(10);

async fn within<T>(work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(BOUND, work)
        .await
        .expect("signer joint deadline")
}

fn at() -> Timestamp {
    Timestamp::from_millis(1000)
}

/// One device's identity journal: the creation issuer the Agent seals as.
struct Journal {
    repository: Mutex<SqliteTrustRepository>,
    key: DeviceSigningKey,
    device: DeviceId,
}

impl Journal {
    fn new(secret: u8) -> Arc<Self> {
        let key = DeviceSigningKey::from_secret_bytes([secret; 32]);
        let endpoint = ReplicationEndpointSecret::from_secret_bytes([secret.wrapping_add(1); 32]);
        let device = DeviceId::new();
        let mut repository = SqliteTrustRepository::in_memory().unwrap();
        repository
            .initialize(&DeviceDescriptorV1::new(
                device,
                "Signer fixture".into(),
                &key,
                endpoint.endpoint_id(),
                1,
            ))
            .unwrap();
        Arc::new(Self {
            repository: Mutex::new(repository),
            key,
            device,
        })
    }
    fn identity(&self) -> DeviceIdentity {
        self.repository.lock().unwrap().creation_issuer().unwrap()
    }
}

impl Issuer for Journal {
    fn context(&self) -> Result<DeviceIdentity> {
        Ok(self.identity())
    }
    fn issue(&self, request: &Request) -> Result<Seal> {
        self.repository
            .lock()
            .unwrap()
            .issue_workspace_creation(request, &self.key, 1234)
            .map_err(|_| Error::bare(Code::CreationUnavailable))
    }
}

/// The key the Agent signs with, counting its uses.
struct CountingKey {
    key: DeviceSigningKey,
    uses: AtomicUsize,
}

impl RecordKey for CountingKey {
    fn public_key(&self) -> [u8; 32] {
        RecordKey::public_key(&self.key)
    }
    fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.uses.fetch_add(1, Ordering::SeqCst);
        RecordKey::sign(&self.key, message)
    }
}

/// The Agent's facts: its identity is the journal's; which Profiles it
/// publishes a binding for is scripted. `held` keeps a decision waiting.
struct Facts {
    journal: Arc<Journal>,
    published: Mutex<BTreeMap<ProfileId, BindingEvidenceId>>,
    held: Mutex<bool>,
    changed: Condvar,
    entered: tokio::sync::mpsc::UnboundedSender<()>,
}

impl Anchors for Facts {
    fn identity(
        &self,
    ) -> std::result::Result<DeviceIdentity, koru_network_bridge::wire::signer::Refusal> {
        Ok(self.journal.identity())
    }
    fn published(
        &self,
        profile: ProfileId,
    ) -> std::result::Result<Option<BindingEvidenceId>, koru_network_bridge::wire::signer::Refusal>
    {
        let _ = self.entered.send(());
        let held = self.held.lock().unwrap();
        let _released = self
            .changed
            .wait_timeout_while(held, BOUND, |held| *held)
            .unwrap();
        Ok(self.published.lock().unwrap().get(&profile).copied())
    }
    /// The journal's own answer: the seal it issued for this workspace.
    fn sealed(
        &self,
        workspace: WorkspaceId,
    ) -> std::result::Result<bool, koru_network_bridge::wire::signer::Refusal> {
        Ok(self
            .journal
            .repository
            .lock()
            .unwrap()
            .issued_workspace_seal(workspace)
            .unwrap()
            .is_some())
    }
    fn while_published(
        &self,
        profile: ProfileId,
        evidence: BindingEvidenceId,
        sign: &mut dyn FnMut() -> [u8; 64],
    ) -> std::result::Result<[u8; 64], koru_network_bridge::wire::signer::Refusal> {
        let published = self.published.lock().unwrap();
        if published.get(&profile) == Some(&evidence) {
            Ok(sign())
        } else {
            Err(koru_network_bridge::wire::signer::Refusal::NotAnchored)
        }
    }
}

struct Held(Arc<Facts>);
impl Drop for Held {
    fn drop(&mut self) {
        *self.0.held.lock().unwrap() = false;
        self.0.changed.notify_all();
    }
}

/// A supervised Store composed as the daemon composes it, joined to an
/// Agent over real Links: creation and signing both cross the bridge.
struct Joint {
    journal: Arc<Journal>,
    facts: Arc<Facts>,
    key: Arc<CountingKey>,
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    session: ControlSessionId,
    sequence: AtomicU64,
    entered: tokio::sync::mpsc::UnboundedReceiver<()>,
    _agent: Link,
}

impl Joint {
    async fn new() -> Self {
        let journal = Journal::new(61);
        let (entered_tx, entered) = tokio::sync::mpsc::unbounded_channel();
        let facts = Arc::new(Facts {
            journal: journal.clone(),
            published: Mutex::new(BTreeMap::new()),
            held: Mutex::new(false),
            changed: Condvar::new(),
            entered: entered_tx,
        });
        let key = Arc::new(CountingKey {
            key: DeviceSigningKey::from_secret_bytes([61; 32]),
            uses: AtomicUsize::new(0),
        });
        let signer = Arc::new(SignerHandle::new(facts.clone(), key.clone()));
        let (a, b) = tokio::io::duplex(256 * 1024);
        let agent = Link::attach_with_services(
            a,
            Side::Agent,
            None,
            Some(Arc::new(IssuerHandle::new(journal.clone()))),
            Some(signer),
        )
        .unwrap();
        let gateway = Link::attach(b, Side::Gateway, None).unwrap();
        let store = koru_store_core::service::Store::open(
            SqliteCatalog::in_memory().unwrap(),
            SqliteBackend::in_memory(),
        )
        .unwrap();
        let state = Arc::new(
            AppState::new(store, "<memory>".into(), "signer".into(), at().millis()).with_creation(
                super::super::creation::composition(true, Some(gateway.clone())),
            ),
        );
        // As the daemon composes it: the fence on the production policy,
        // and the bridge signer beside it.
        let local = Arc::new(LocalAuthority::new(Arc::new(Published)));
        assert!(
            state.set_collaboration_authority(Arc::new(koru_device::collaboration::Verified(
                local.clone()
            )))
        );
        assert!(state.set_record_signer(Arc::new(BridgeSigner(gateway))));
        let session = ControlSessionId::new();
        local.begin(session);
        let joint = Self {
            journal,
            facts,
            key,
            state,
            local,
            session,
            sequence: AtomicU64::new(0),
            entered,
            _agent: agent,
        };
        joint.publish_snapshot([1; 32]);
        joint.local.refresh_identity(&joint.state.creation).await;
        assert_eq!(joint.local.identity(), Some(joint.journal.identity()));
        joint
    }

    fn next(&self) -> u64 {
        self.sequence.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// The Agent's authorization snapshot; a new fingerprint revokes.
    fn publish_snapshot(&self, fingerprint: [u8; 32]) {
        self.local.authorized(&AuthorizationSnapshot {
            evidence_fingerprint: fingerprint,
            session_id: self.session,
            sequence: self.next(),
            local_device: self.journal.device,
            peers: vec![],
            local_build: None,
        });
    }

    fn reference(&self, profile: ProfileId) -> BindingReference {
        let identity = self.journal.identity();
        BindingReference::device_chain(profile, identity, identity, vec![]).unwrap()
    }

    /// What the Agent publishes for Profiles it created: to the Store's
    /// fence and to its own signer alike.
    fn bind(&self, profiles: &[ProfileId]) {
        let bindings: Vec<LocalBinding> = profiles
            .iter()
            .map(|profile| LocalBinding {
                profile: *profile,
                reference: self.reference(*profile).encode().unwrap(),
            })
            .collect();
        *self.facts.published.lock().unwrap() = profiles
            .iter()
            .map(|profile| (*profile, self.reference(*profile).id().unwrap()))
            .collect();
        self.local.bindings_replaced(&LocalBindingsSnapshot {
            session_id: self.session,
            sequence: self.next(),
            local_device: self.journal.device,
            bindings,
        });
    }

    fn actor(&self, profile: ProfileId) -> koru_store_core::collaboration::Actor {
        koru_store_core::collaboration::Actor {
            profile,
            device: self.journal.identity().device,
            binding: self.reference(profile).id().unwrap(),
        }
    }

    fn authority(&self) -> Arc<dyn koru_store_core::collaboration::Authority + Send + Sync> {
        self.state.collaboration_authority().unwrap()
    }

    fn uses(&self) -> usize {
        self.key.uses.load(Ordering::SeqCst)
    }

    fn hold(&self) -> Held {
        *self.facts.held.lock().unwrap() = true;
        Held(self.facts.clone())
    }

    fn profile(&self, name: &str) -> ProfileId {
        self.state
            .store
            .lock()
            .unwrap()
            .create_profile(name, None, None, Locale::default(), at())
            .unwrap()
            .id
    }

    /// A workspace created through the real path: the Store's begin, the
    /// Agent's seal over the bridge, the Store's completion.
    async fn sealed_workspace(&self, profile: ProfileId) -> WorkspaceId {
        let request = Request {
            retry: Retry::fresh(self.journal.identity()),
            intent: intent(profile),
        };
        let basis = self
            .state
            .store
            .lock()
            .unwrap()
            .begin_workspace_creation(&request.intent)
            .unwrap();
        let issued = within(self.state.creation.issue(request.clone()))
            .await
            .unwrap();
        self.state
            .store
            .lock()
            .unwrap()
            .complete_workspace_creation(basis, &request, &issued.seal, issued.publication.as_ref())
            .unwrap()
            .workspace
            .id
    }

    /// A workspace sealed by another device's journal (a synced one).
    fn foreign_workspace(&self, profile: ProfileId) -> WorkspaceId {
        struct Permit;
        impl PublicationAuthority for Permit {
            fn with_current(
                &self,
                _: &Allocation,
                effect: &mut dyn FnMut() -> Result<()>,
            ) -> Result<()> {
                effect()
            }
        }
        let stranger = Journal::new(71);
        let request = Request {
            retry: Retry::fresh(stranger.identity()),
            intent: intent(profile),
        };
        let mut store = self.state.store.lock().unwrap();
        let basis = store.begin_workspace_creation(&request.intent).unwrap();
        let seal = stranger.issue(&request).unwrap();
        store
            .complete_workspace_creation(basis, &request, &seal, &Permit)
            .unwrap()
            .workspace
            .id
    }

    /// The fresh invitation-capable genesis the Store prepares for `actor`
    /// sharing `workspace` (governance format 3), and its preparation.
    fn prepare(
        &self,
        workspace: WorkspaceId,
        actor: &koru_store_core::collaboration::Actor,
    ) -> (
        koru_store_core::shared_blobs::ActivationPreparation,
        GenesisBody,
    ) {
        let authority = self.authority();
        let basis = ActivationBasis {
            workspace,
            authority_id: [4; 32],
            actor: actor.clone(),
        };
        let mut store = self.state.store.lock().unwrap();
        let start = store
            .begin_sealed_activation(basis, [5; 16], DocumentId::new(), authority.as_ref(), at())
            .unwrap();
        let mut preparation = start.decode().unwrap();
        while let Some(resource) = preparation.next_resource() {
            let source = store
                .capture_sealed_content(preparation.basis(), resource, authority.as_ref())
                .unwrap();
            preparation
                .extract(source, &koru_store_server::shared_blobs::KoruReferences)
                .unwrap();
        }
        // Format 3 pins the activating actor's own origin reference.
        preparation
            .enable_invitations(self.reference(actor.profile))
            .unwrap();
        let body = preparation.signing_body().unwrap();
        (preparation, body)
    }

    fn commit(
        &self,
        preparation: koru_store_core::shared_blobs::ActivationPreparation,
        genesis: SignedGenesis,
    ) -> Result<koru_store_core::collaboration::ActivationReceipt> {
        let authority = self.authority();
        let sealed = preparation.stage(genesis, authority.as_ref(), at())?;
        self.state
            .store
            .lock()
            .unwrap()
            .commit_sealed_activation(&sealed, authority.as_ref())
    }
}

fn intent(profile: ProfileId) -> Intent {
    Intent {
        profile,
        welcome: None,
        workspace: WorkspaceFields {
            name: "Shared".into(),
            icon: None,
            color: None,
        },
    }
}

fn verifies(message: &[u8], signature: &[u8]) -> bool {
    let key = DeviceSigningKey::from_secret_bytes([61; 32]).public_key();
    signature.try_into().is_ok_and(|bytes: [u8; 64]| {
        key.verify_message(message, koru_device::SignatureBytes::from_bytes(bytes))
    })
}

fn refused(result: std::result::Result<impl std::fmt::Debug, SigningError>) -> Code {
    match result {
        Err(SigningError::Store(error)) => error.code(),
        other => panic!("expected the Store's own refusal, got {other:?}"),
    }
}

/// Decisive tests 1, 3 and 5 through the Store: under the production policy
/// the Store's fresh format-3 genesis for a workspace this device sealed, in
/// the Profile it speaks for, is signed by the Agent, verifies with the
/// installed authority and commits. The in-process `sign_genesis` — the
/// trap — refuses the same body; the sealed form does not. A governance fact
/// signed through the port then verifies and applies.
#[tokio::test(flavor = "multi_thread")]
async fn a_sealed_genesis_is_signed_by_the_agent_and_commits_under_the_production_policy() {
    let joint = Joint::new().await;
    let owner = joint.profile("Owner");
    joint.bind(&[owner]);
    let actor = joint.actor(owner);
    let workspace = joint.sealed_workspace(owner).await;
    let (preparation, body) = joint.prepare(workspace, &actor);
    assert!(body.issues_invitations());
    let authority = joint.authority();

    // The trap, and its fix, in-process.
    let key = DeviceSigningKey::from_secret_bytes([61; 32]);
    assert_eq!(
        koru_device::collaboration::sign_genesis(body.clone(), &key, authority.as_ref())
            .unwrap_err()
            .code(),
        Code::Forbidden,
        "the unsealed question was answered yes under the production policy"
    );
    let evidence: ActivationEvidence = joint
        .state
        .store
        .lock()
        .unwrap()
        .workspace_activation_evidence(workspace)
        .unwrap();
    koru_device::collaboration::sign_sealed_genesis(
        body.clone(),
        &evidence,
        &key,
        authority.as_ref(),
    )
    .unwrap();

    // Through the port: the Agent signs, the Store verifies, the commit lands.
    let genesis = within(joint.state.sign_genesis(body.clone()))
        .await
        .unwrap();
    assert_eq!(joint.uses(), 1);
    assert_eq!(genesis.body, body);
    authority
        .verify_history(
            workspace,
            &actor,
            &SignedGenesis::signing_bytes(&body).unwrap(),
            &genesis.signature,
        )
        .unwrap();
    let receipt = joint.commit(preparation, genesis).unwrap();
    joint
        .state
        .store
        .lock()
        .unwrap()
        .shared_governance_projection(workspace, authority.as_ref())
        .unwrap();

    // A fact through the port verifies and applies.
    let fact = FactBody {
        workspace,
        governance: receipt.genesis.body.governance,
        genesis: receipt.genesis_id,
        actor: actor.clone(),
        issuer_generation: Generation::Initial,
        dependencies: Default::default(),
        action: Action::SetAppearance(Appearance {
            name: "Renamed".into(),
            icon: None,
            color: None,
        }),
    };
    let signed = within(joint.state.sign_and_commit_fact(fact.clone()))
        .await
        .unwrap();
    assert_eq!(joint.uses(), 2);
    assert_eq!(
        joint
            .state
            .store
            .lock()
            .unwrap()
            .shared_governance_projection(workspace, authority.as_ref())
            .unwrap()
            .appearance
            .name,
        "Renamed",
        "return preceded durable apply"
    );
    authority
        .verify_history(
            workspace,
            &actor,
            &SignedFact::signing_bytes(&fact).unwrap(),
            &signed.signature,
        )
        .unwrap();
    joint
        .state
        .store
        .lock()
        .unwrap()
        .apply_governance_fact(&signed, authority.as_ref(), at())
        .unwrap();
    // Neither signature is the other purpose's.
    assert!(!verifies(
        &SignedFact::signing_bytes(&fact).unwrap(),
        &receipt.genesis.signature
    ));
    assert!(!verifies(
        &SignedGenesis::signing_bytes(&body).unwrap(),
        &signed.signature
    ));
}

/// Decisive test 3, the refusals: no seal, another device's seal, a workspace
/// this device sealed placed in another Profile, and an actor for a Profile
/// this device does not speak for all refuse in the Store's own check,
/// before anything reaches the Agent.
#[tokio::test(flavor = "multi_thread")]
async fn genesis_refuses_every_workspace_this_device_may_not_activate() {
    let joint = Joint::new().await;
    let owner = joint.profile("Owner");
    let other = joint.profile("Other");
    joint.bind(&[owner]);
    let actor = joint.actor(owner);
    let unsealed = joint
        .state
        .store
        .lock()
        .unwrap()
        .create_workspace(owner, "Plain", at())
        .unwrap()
        .id;
    let foreign = joint.foreign_workspace(owner);
    let elsewhere = joint.sealed_workspace(other).await;
    let mine = joint.sealed_workspace(owner).await;
    let body = |workspace, actor: &koru_store_core::collaboration::Actor| GenesisBody {
        basis: ActivationBasis {
            workspace,
            authority_id: [4; 32],
            actor: actor.clone(),
        },
        request_id: [5; 16],
        manifest: DocumentId::new(),
        governance: DocumentId::new(),
        manifest_version: vec![],
        appearance: Appearance {
            name: "Shared".into(),
            icon: None,
            color: None,
        },
        initial_attachments: None,
        invitations: None,
    };
    let unbound = joint.actor(other);
    for (what, workspace, acting) in [
        ("without a seal", unsealed, &actor),
        ("sealed by another device", foreign, &actor),
        ("placed in another Profile", elsewhere, &actor),
        (
            "for a Profile this device does not speak for",
            elsewhere,
            &unbound,
        ),
    ] {
        assert_eq!(
            refused(within(joint.state.sign_genesis(body(workspace, acting))).await),
            Code::Forbidden,
            "{what}"
        );
    }
    assert_eq!(joint.uses(), 0, "a refused genesis reached the key");
    // The same check says yes for the workspace this device may activate.
    within(joint.state.sign_genesis(body(mine, &actor)))
        .await
        .unwrap();
    assert_eq!(joint.uses(), 1);
}

/// Decisive test 3: a move between signing and commit refuses the commit,
/// because the commit reads the placement again inside the fence; moved
/// back, the same signed genesis commits. And decisive test 5: a binding
/// withdrawn after signing refuses the commit too.
#[tokio::test(flavor = "multi_thread")]
async fn a_move_or_a_withdrawal_after_signing_refuses_the_commit() {
    let joint = Joint::new().await;
    let owner = joint.profile("Owner");
    let other = joint.profile("Other");
    joint.bind(&[owner]);
    let actor = joint.actor(owner);

    let moved = joint.sealed_workspace(owner).await;
    let (preparation, body) = joint.prepare(moved, &actor);
    let genesis = within(joint.state.sign_genesis(body)).await.unwrap();
    joint
        .state
        .store
        .lock()
        .unwrap()
        .move_workspace(moved, other)
        .unwrap();
    let authority = joint.authority();
    let sealed = preparation
        .stage(genesis, authority.as_ref(), at())
        .unwrap();
    let commit = |sealed: &koru_store_core::shared_blobs::SealedActivation| {
        joint
            .state
            .store
            .lock()
            .unwrap()
            .commit_sealed_activation(sealed, authority.as_ref())
    };
    assert_eq!(commit(&sealed).unwrap_err().code(), Code::Forbidden);
    joint
        .state
        .store
        .lock()
        .unwrap()
        .move_workspace(moved, owner)
        .unwrap();
    commit(&sealed).unwrap();

    let withdrawn = joint.sealed_workspace(owner).await;
    let (preparation, body) = joint.prepare(withdrawn, &actor);
    let genesis = within(joint.state.sign_genesis(body)).await.unwrap();
    let sealed = preparation
        .stage(genesis, authority.as_ref(), at())
        .unwrap();
    joint.bind(&[]);
    assert_eq!(commit(&sealed).unwrap_err().code(), Code::Forbidden);
    joint.bind(&[owner]);
    commit(&sealed).unwrap();
}

/// Decisive test 5: while the Agent holds a signing request, the Store mutex
/// is free and a revocation completes (it takes the fence's write side,
/// which an effect holding the read side would block); the signature the
/// Agent then returns is refused by the Store's verification, so it can
/// never reach a commit. The same for a binding withdrawn while waiting.
#[tokio::test(flavor = "multi_thread")]
async fn the_wait_holds_neither_the_store_nor_the_fence() {
    let mut joint = Joint::new().await;
    let owner = joint.profile("Owner");
    joint.bind(&[owner]);
    let actor = joint.actor(owner);
    let workspace = joint.sealed_workspace(owner).await;
    let body = GenesisBody {
        basis: ActivationBasis {
            workspace,
            authority_id: [4; 32],
            actor: actor.clone(),
        },
        request_id: [5; 16],
        manifest: DocumentId::new(),
        governance: DocumentId::new(),
        manifest_version: vec![],
        appearance: Appearance {
            name: "Shared".into(),
            icon: None,
            color: None,
        },
        initial_attachments: None,
        invitations: None,
    };
    let state = Arc::clone(&joint.state);
    for revoke in [true, false] {
        let held = joint.hold();
        let pending = {
            let state = Arc::clone(&state);
            let body = body.clone();
            tokio::spawn(async move { state.sign_genesis(body).await })
        };
        within(joint.entered.recv()).await.unwrap();
        assert!(
            joint.state.store.try_lock().is_ok(),
            "the signing wait holds the Store mutex"
        );
        let local = joint.local.clone();
        let session = joint.session;
        let device = joint.journal.device;
        let sequence = joint.next();
        let revocation = tokio::task::spawn_blocking(move || {
            if revoke {
                local.authorized(&AuthorizationSnapshot {
                    evidence_fingerprint: [2; 32],
                    session_id: session,
                    sequence,
                    local_device: device,
                    peers: vec![],
                    local_build: None,
                });
            } else {
                local.bindings_replaced(&LocalBindingsSnapshot {
                    session_id: session,
                    sequence,
                    local_device: device,
                    bindings: vec![],
                });
            }
        });
        within(revocation).await.unwrap();
        drop(held);
        assert_eq!(
            refused(within(pending).await.unwrap()),
            Code::Forbidden,
            "a signature made under withdrawn authority was handed out"
        );
        // Re-arm for the next round.
        joint.publish_snapshot([3 + u8::from(revoke); 32]);
        joint.local.refresh_identity(&joint.state.creation).await;
        joint.bind(&[owner]);
        assert!(TrustedBindings::check_current(joint.local.as_ref(), workspace, &actor).is_ok());
    }
}

/// Decisive tests 1 and 5 for the claim proof: signed for a current actor
/// whose Profile is the claimant, over the claim-proof message the Agent
/// builds (the request's digest, the device, the binding, the inviter and
/// the session); it verifies with the claim-proof check and the installed
/// authority, for that inviter and session only, and as neither a genesis
/// nor a fact. A claimant that is not the actor, an actor this device does
/// not speak for, a Conversation target and an all-zero session refuse in
/// the Store, before the Agent. A binding withdrawn while the Agent works
/// refuses the proof after the wait.
#[tokio::test(flavor = "multi_thread")]
async fn a_claim_proof_is_signed_and_verifies_only_as_a_claim_proof() {
    let mut joint = Joint::new().await;
    let owner = joint.profile("Owner");
    joint.bind(&[owner]);
    let actor = joint.actor(owner);
    let workspace = WorkspaceId::new();
    let (inviter, session) = ([81; 32], [82; 32]);
    let request = |claimant, target| AdmissionRequest {
        invitation: Invitation {
            target,
            instance: AdmissionInvitationId::new(),
            mode: Mode::Open,
            policy: Digest([1; 32]),
            digest: Digest([2; 32]),
            expires_at_ms: 1_800_000_000_000,
        },
        claimant,
        effect: Digest([3; 32]),
    };
    let claim = request(owner, Target::Workspace(workspace));
    let proof = within(
        joint
            .state
            .sign_claim_proof(&claim, &actor, inviter, session),
    )
    .await
    .unwrap();
    assert_eq!(joint.uses(), 1);
    let public = DevicePublicKey::from_bytes(joint.journal.identity().public_key);
    claim_proof::verify(&public, &claim, &actor, &inviter, &session, &proof).unwrap();
    assert!(claim_proof::verify(&public, &claim, &actor, &[83; 32], &session, &proof).is_err());
    assert!(claim_proof::verify(&public, &claim, &actor, &inviter, &[83; 32], &proof).is_err());
    joint
        .authority()
        .verify_history(
            workspace,
            &actor,
            &claim_proof::message(&claim, &actor, &inviter, &session).unwrap(),
            &proof,
        )
        .unwrap();
    for other in [claim.canonical(), claim.digest().0.to_vec()] {
        assert!(
            !verifies(&other, &proof),
            "the proof verified as an older form"
        );
    }

    let unbound = joint.actor(ProfileId::new());
    for (what, claim, acting, session) in [
        (
            "another claimant",
            request(ProfileId::new(), Target::Workspace(workspace)),
            &actor,
            session,
        ),
        (
            "an actor not spoken for",
            request(unbound.profile, Target::Workspace(workspace)),
            &unbound,
            session,
        ),
        (
            "a Conversation target",
            request(
                owner,
                Target::Conversation(koru_store_core::ids::ConversationId::new()),
            ),
            &actor,
            session,
        ),
        (
            "an all-zero session binding",
            request(owner, Target::Workspace(workspace)),
            &actor,
            [0; 32],
        ),
    ] {
        assert!(
            matches!(
                within(
                    joint
                        .state
                        .sign_claim_proof(&claim, acting, inviter, session)
                )
                .await,
                Err(SigningError::Store(_))
            ),
            "{what}"
        );
    }
    assert_eq!(joint.uses(), 1);

    // Withdrawn here while the Agent works: the proof does not leave.
    let held = joint.hold();
    let pending = {
        let state = Arc::clone(&joint.state);
        let claim = claim.clone();
        let actor = actor.clone();
        tokio::spawn(async move {
            state
                .sign_claim_proof(&claim, &actor, inviter, session)
                .await
        })
    };
    within(joint.entered.recv()).await.unwrap();
    let local = joint.local.clone();
    let (session_id, device, sequence) = (joint.session, joint.journal.device, joint.next());
    within(tokio::task::spawn_blocking(move || {
        local.bindings_replaced(&LocalBindingsSnapshot {
            session_id,
            sequence,
            local_device: device,
            bindings: vec![],
        });
    }))
    .await
    .unwrap();
    drop(held);
    assert_eq!(
        refused(within(pending).await.unwrap()),
        Code::Forbidden,
        "a claim proof left after its binding was withdrawn"
    );
}

/// Review round F3, on governance format 3: a fact the Store's own rules
/// would not apply is never signed. Refused in the Store, before the Agent:
/// a Viewer's Grant of Editor or Owner, where the Owner's same Grant of
/// Editor would apply (the membership model), a Grant naming the
/// Owner (a structural rule), a Grant whose pin is not its reference's, a
/// fact naming a genesis the workspace does not have, one naming a
/// dependency the unit lacks, and a fact for a workspace that is not shared.
/// Nothing is written. A pinned Grant the model allows is signed by the
/// Agent (its decode and re-encode hold with the pin) and commits through
/// `apply_governance_grant`; so does an ordinary fact.
#[tokio::test(flavor = "multi_thread")]
async fn a_fact_the_store_would_not_apply_is_never_signed() {
    let joint = Joint::new().await;
    let owner = joint.profile("Owner");
    let viewer = joint.profile("Viewer");
    let third = ProfileId::new();
    joint.bind(&[owner, viewer]);
    let owner_actor = joint.actor(owner);
    let viewer_actor = joint.actor(viewer);
    let workspace = joint.sealed_workspace(owner).await;
    let (preparation, body) = joint.prepare(workspace, &owner_actor);
    let genesis = within(joint.state.sign_genesis(body)).await.unwrap();
    let receipt = joint.commit(preparation, genesis).unwrap();
    let authority = joint.authority();
    let fact =
        |actor: &koru_store_core::collaboration::Actor,
         issuer_generation,
         dependencies: std::collections::BTreeSet<koru_store_core::collaboration::FactId>,
         action| FactBody {
            workspace,
            governance: receipt.genesis.body.governance,
            genesis: receipt.genesis_id,
            actor: actor.clone(),
            issuer_generation,
            dependencies,
            action,
        };
    let grant = |target: ProfileId, role, pin: BindingEvidenceId| Action::Grant {
        target,
        expected: None,
        role,
        pin: Some(pin),
    };
    // The Owner grants the second Profile Viewer, pinned to its origin
    // reference: signed through the Agent and applied with the reference.
    let viewer_reference = joint.reference(viewer);
    let admit = fact(
        &owner_actor,
        Generation::Initial,
        Default::default(),
        grant(viewer, Role::Viewer, viewer_reference.id().unwrap()),
    );
    let signed = within(joint.state.sign_and_commit_grant(admit, &viewer_reference))
        .await
        .unwrap();
    let grant_id = signed.id().unwrap();
    assert_eq!(
        joint
            .state
            .store
            .lock()
            .unwrap()
            .shared_governance_projection(workspace, authority.as_ref())
            .unwrap()
            .members
            .get(&viewer)
            .and_then(|member| member.2),
        Some(Role::Viewer),
        "Grant return preceded durable apply"
    );
    joint
        .state
        .store
        .lock()
        .unwrap()
        .apply_governance_grant(&signed, &viewer_reference, authority.as_ref(), at())
        .unwrap();
    let uses = joint.uses();
    let members = |joint: &Joint| {
        joint
            .state
            .store
            .lock()
            .unwrap()
            .shared_governance_projection(workspace, authority.as_ref())
            .unwrap()
            .members
    };
    let before = members(&joint);
    assert_eq!(
        before.get(&viewer).and_then(|member| member.2),
        Some(Role::Viewer)
    );

    let third_reference = joint.reference(third);
    let owner_reference = joint.reference(owner);
    let unshared = joint.sealed_workspace(owner).await;
    let rename = |dependencies| {
        fact(
            &owner_actor,
            Generation::Initial,
            dependencies,
            Action::SetAppearance(Appearance {
                name: "Renamed".into(),
                icon: None,
                color: None,
            }),
        )
    };
    let mut wrong_genesis = rename(Default::default());
    wrong_genesis.genesis = koru_store_core::collaboration::FactId([7; 32]);
    let mut not_shared = rename(Default::default());
    not_shared.workspace = unshared;
    // The control: the Owner may grant the third Profile Editor; the
    // Viewer may not, the same Grant under its own generation.
    let by_owner = fact(
        &owner_actor,
        Generation::Initial,
        [grant_id].into(),
        grant(third, Role::Editor, third_reference.id().unwrap()),
    );
    joint
        .state
        .store
        .lock()
        .unwrap()
        .check_governance_candidate(&by_owner, Some(&third_reference), authority.as_ref())
        .expect("the control: the Owner's Grant would apply");
    for (what, body, reference) in [
        (
            "a Viewer granting Editor",
            fact(
                &viewer_actor,
                Generation::Granted(grant_id),
                [grant_id].into(),
                grant(third, Role::Editor, third_reference.id().unwrap()),
            ),
            Some(&third_reference),
        ),
        (
            "a Viewer granting Owner",
            fact(
                &viewer_actor,
                Generation::Granted(grant_id),
                [grant_id].into(),
                grant(third, Role::Owner, third_reference.id().unwrap()),
            ),
            Some(&third_reference),
        ),
        (
            "a Grant naming the Owner",
            fact(
                &owner_actor,
                Generation::Initial,
                [grant_id].into(),
                grant(owner, Role::Owner, owner_reference.id().unwrap()),
            ),
            Some(&owner_reference),
        ),
        (
            "a Grant whose pin is not its reference's",
            fact(
                &owner_actor,
                Generation::Initial,
                [grant_id].into(),
                grant(third, Role::Editor, viewer_reference.id().unwrap()),
            ),
            Some(&third_reference),
        ),
        ("another genesis", wrong_genesis, None),
        (
            "a missing dependency",
            rename([koru_store_core::collaboration::FactId([9; 32])].into()),
            None,
        ),
        ("a workspace that is not shared", not_shared, None),
    ] {
        let result = match reference {
            Some(reference) => within(joint.state.sign_and_commit_grant(body, reference)).await,
            None => within(joint.state.sign_and_commit_fact(body)).await,
        };
        assert!(
            matches!(result, Err(SigningError::Store(_))),
            "{what} was signed: {result:?}"
        );
    }
    assert_eq!(
        joint.uses(),
        uses,
        "a fact the Store would refuse reached the key"
    );
    assert_eq!(
        members(&joint),
        before,
        "the candidate check wrote something"
    );

    // The Owner's own rename applies, so it is signed and commits.
    let signed = within(joint.state.sign_and_commit_fact(rename([grant_id].into())))
        .await
        .unwrap();
    joint
        .state
        .store
        .lock()
        .unwrap()
        .apply_governance_fact(&signed, authority.as_ref(), at())
        .unwrap();
}

/// The Agent may finish signing after the Store removed the issuer. Neither
/// an ordinary fact nor a Grant may escape as signed bytes in that window.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signature_is_released_only_after_its_commit() {
    use koru_store_core::collaboration::{Expected, MemberProfile};
    for grant in [false, true] {
        let mut joint = Joint::new().await;
        let owner = joint.profile("Owner");
        let admin = joint.profile("Admin");
        let third = ProfileId::new();
        joint.bind(&[owner, admin]);
        let owner_actor = joint.actor(owner);
        let admin_actor = joint.actor(admin);
        let workspace = joint.sealed_workspace(owner).await;
        let (preparation, body) = joint.prepare(workspace, &owner_actor);
        let genesis = within(joint.state.sign_genesis(body)).await.unwrap();
        let receipt = joint.commit(preparation, genesis).unwrap();
        let authority = joint.authority();
        let admin_reference = joint.reference(admin);
        let admit = FactBody {
            workspace,
            governance: receipt.genesis.body.governance,
            genesis: receipt.genesis_id,
            actor: owner_actor.clone(),
            issuer_generation: Generation::Initial,
            dependencies: Default::default(),
            action: Action::Grant {
                target: admin,
                expected: None,
                role: Role::Admin,
                pin: Some(admin_reference.id().unwrap()),
            },
        };
        let admitted = within(joint.state.sign_and_commit_grant(admit, &admin_reference))
            .await
            .unwrap();
        let admitted_id = admitted.id().unwrap();
        let third_reference = joint.reference(third);
        let pending_body = FactBody {
            workspace,
            governance: receipt.genesis.body.governance,
            genesis: receipt.genesis_id,
            actor: admin_actor,
            issuer_generation: Generation::Granted(admitted_id),
            dependencies: [admitted_id].into(),
            action: if grant {
                Action::Grant {
                    target: third,
                    expected: None,
                    role: Role::Editor,
                    pin: Some(third_reference.id().unwrap()),
                }
            } else {
                Action::SetMemberProfile(MemberProfile {
                    icon: None,
                    name: "Admin".into(),
                    color: None,
                })
            },
        };
        // Earlier decisions signal too; consume those before holding this one.
        while joint.entered.try_recv().is_ok() {}
        let held = joint.hold();
        let state = joint.state.clone();
        let pending = tokio::spawn(async move {
            if grant {
                state
                    .sign_and_commit_grant(pending_body, &third_reference)
                    .await
            } else {
                state.sign_and_commit_fact(pending_body).await
            }
        });
        within(joint.entered.recv()).await.unwrap();
        assert!(
            joint.state.store.try_lock().is_ok(),
            "Agent wait held Store mutex"
        );
        let removal = FactBody {
            workspace,
            governance: receipt.genesis.body.governance,
            genesis: receipt.genesis_id,
            actor: owner_actor,
            issuer_generation: Generation::Initial,
            dependencies: [admitted_id].into(),
            action: Action::Remove {
                target: admin,
                expected: Expected {
                    generation: Generation::Granted(admitted_id),
                    predecessor: Some(admitted_id),
                },
            },
        };
        let removal =
            koru_device::collaboration::sign_fact(removal, &joint.journal.key, authority.as_ref())
                .unwrap();
        joint
            .state
            .store
            .lock()
            .unwrap()
            .apply_governance_fact(&removal, authority.as_ref(), at())
            .unwrap();
        let uses = joint.uses();
        drop(held);
        assert!(
            matches!(within(pending).await.unwrap(), Err(SigningError::Store(_))),
            "a signature escaped despite its refused commit"
        );
        assert_eq!(joint.uses(), uses + 1, "the race must reach the real key");
        let projection = joint
            .state
            .store
            .lock()
            .unwrap()
            .shared_governance_projection(workspace, authority.as_ref())
            .unwrap();
        assert!(!projection.members.contains_key(&third));
        assert!(!projection.profiles.contains_key(&admin));
    }
}

/// What reaches the Store when the Agent itself refuses: the typed refusal,
/// unchanged by the adapter. Here the Agent no longer publishes the Profile
/// while the Store still binds it (the Agent narrows first).
#[tokio::test(flavor = "multi_thread")]
async fn the_agents_refusal_reaches_the_store_typed() {
    let joint = Joint::new().await;
    let owner = joint.profile("Owner");
    joint.bind(&[owner]);
    let actor = joint.actor(owner);
    joint.facts.published.lock().unwrap().clear();
    let claim = AdmissionRequest {
        invitation: Invitation {
            target: Target::Workspace(WorkspaceId::new()),
            instance: AdmissionInvitationId::new(),
            mode: Mode::Open,
            policy: Digest([1; 32]),
            digest: Digest([2; 32]),
            expires_at_ms: 1_800_000_000_000,
        },
        claimant: owner,
        effect: Digest([3; 32]),
    };
    assert_eq!(
        within(
            joint
                .state
                .sign_claim_proof(&claim, &actor, [1; 32], [2; 32])
        )
        .await
        .unwrap_err(),
        SigningError::Refused(SigningRefusal::NotAnchored)
    );
    assert_eq!(joint.uses(), 0);
}

/// A Store with no signer installed says so rather than signing in-process.
#[tokio::test(flavor = "multi_thread")]
async fn a_store_without_a_signer_says_so() {
    let store = koru_store_core::service::Store::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let state = AppState::new(store, "<memory>".into(), "signer".into(), at().millis());
    let actor = koru_store_core::collaboration::Actor {
        profile: ProfileId::new(),
        device: [1; 16],
        binding: BindingEvidenceId([2; 32]),
    };
    let fact = FactBody {
        workspace: WorkspaceId::new(),
        governance: DocumentId::new(),
        genesis: koru_store_core::collaboration::FactId([1; 32]),
        actor,
        issuer_generation: Generation::Initial,
        dependencies: Default::default(),
        action: Action::SetAppearance(Appearance {
            name: "Renamed".into(),
            icon: None,
            color: None,
        }),
    };
    assert_eq!(
        state.sign_and_commit_fact(fact).await.unwrap_err(),
        SigningError::NotInstalled
    );
}
