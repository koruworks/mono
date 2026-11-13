// SPDX-License-Identifier: MPL-2.0

//! The real worker, real named-memory catalog and workspace databases, the
//! real WorkspaceOwner and `resolve_admission`. Signatures, the evidence
//! fence, the clock and the signer are explicit test authority. The fakes are
//! armed detectors: a nested fence, a signing/probe wait under a guard, a
//! probe inside a worker turn, or a catalog/resource guard inversion panics.
use super::super::admission::Resolution;
use super::*;
use koru_store_api::AppState;
use koru_store_core::DocumentId;
use koru_store_core::admission::Outcome;
use koru_store_core::admission::workspace::{CurrentEvidence, Host};
use koru_store_core::admission::{self as journal, Invitation, Mode};
use koru_store_core::collaboration::*;
use koru_store_core::ids::{AdmissionInvitationId, AdmissionTransferId};
use koru_store_core::profile_units::binding::{BindingReference, DeviceIdentity};
use koru_store_core::service::Store;
use koru_store_core::{Locale, ProfileId};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};

/// Device n's key: seed [n; 32]. Governance format 3 verifies these
/// signatures from the unit itself, under each membership's pin.
fn key(device: u8) -> koru_device::DeviceSigningKey {
    koru_device::DeviceSigningKey::from_secret_bytes([device; 32])
}
/// The body's actor signs it with its device's key.
fn sign_body(body: &FactBody) -> Result<Vec<u8>> {
    Ok(key(body.actor.device[0])
        .sign_message(&SignedFact::signing_bytes(body)?)
        .as_bytes()
        .to_vec())
}
/// The zero-edge origin reference of `profile` on device n.
fn reference(profile: ProfileId, device: u8) -> BindingReference {
    let identity = DeviceIdentity {
        device: [device; 16],
        public_key: *key(device).public_key().as_bytes(),
        endpoint: [device; 32],
    };
    BindingReference::device_chain(profile, identity, identity, vec![]).unwrap()
}
/// Every reference an `actor` was made for, so a Grant that pins one, or a
/// claim made by one, can carry its bytes. Shared across the runtime's
/// threads.
static REFERENCES: std::sync::Mutex<
    std::collections::BTreeMap<BindingEvidenceId, BindingReference>,
> = std::sync::Mutex::new(std::collections::BTreeMap::new());
fn reference_of(actor: &Actor) -> BindingReference {
    REFERENCES.lock().unwrap()[&actor.binding].clone()
}

/// Lock-order detector shared by both authorities.
#[derive(Default)]
struct Guards {
    catalog: AtomicBool,
    resource: AtomicBool,
}

struct Signatures;
impl Authority for Signatures {
    fn verify_history(
        &self,
        _: WorkspaceId,
        actor: &Actor,
        bytes: &[u8],
        sig: &[u8],
    ) -> Result<()> {
        let sig: [u8; 64] = sig.try_into().map_err(|_| Error::bare(Code::Forbidden))?;
        if key(actor.device[0])
            .public_key()
            .verify_message(bytes, koru_device::SignatureBytes::from_bytes(sig))
        {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn check_current(&self, _: WorkspaceId, _: &Actor) -> Result<()> {
        Ok(())
    }
    fn check_activation(&self, _: &ActivationBasis) -> Result<()> {
        Ok(())
    }
    fn with_current(
        &self,
        _: WorkspaceId,
        _: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        effect()
    }
}

/// Coordinator authority: current devices, administrator recovery, exact
/// observation comparison. A bare outcome without an observation refuses.
struct Journal {
    administrator: Actor,
    revoked: RwLock<Vec<[u8; 16]>>,
    guards: Arc<Guards>,
}
impl journal::Authority for Journal {
    fn verify_request(&self, request: &Request) -> Result<()> {
        match request.invitation.target {
            Target::Workspace(_) => Ok(()),
            Target::Conversation(_) => Err(Error::bare(Code::Forbidden)),
        }
    }
    fn verify_outcome(&self, _: &Outcome) -> Result<()> {
        Err(Error::bare(Code::Forbidden))
    }
    fn verify_observation(&self, outcome: &Outcome, observation: &Observation) -> Result<()> {
        if observation.matches(outcome) {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn verify_change(&self, _: &Change) -> Result<()> {
        Ok(())
    }
    fn verify_resource_change(&self, _: &Change) -> Result<()> {
        Ok(())
    }
    fn verify_recovery(&self, _: Target, actor: &Actor) -> Result<()> {
        if actor == &self.administrator {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn with_current(
        &self,
        _: Target,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        if self.revoked.read().unwrap().contains(&actor.device) {
            return Err(Error::bare(Code::Forbidden));
        }
        assert!(
            !self.guards.resource.load(Ordering::SeqCst),
            "catalog effect entered while the resource guard is held"
        );
        self.guards.catalog.store(true, Ordering::SeqCst);
        let result = effect();
        self.guards.catalog.store(false, Ordering::SeqCst);
        result
    }
}

/// Batch current-evidence fence. A std RwLock is not reentrant; the `held`
/// flag turns any nested acquisition into a panic instead of a deadlock.
struct Evidence {
    guard: RwLock<Vec<[u8; 16]>>,
    held: AtomicBool,
    now: AtomicI64,
    guards: Arc<Guards>,
    batches: AtomicUsize,
}
impl Evidence {
    /// Revocation takes the exclusive guard: it cannot finish under an effect.
    fn revoke(&self, actor: &Actor) {
        self.guard.write().unwrap().push(actor.device);
    }
    fn restore(&self) {
        self.guard.write().unwrap().clear();
    }
}
impl CurrentEvidence for Evidence {
    fn with_batch(
        &self,
        _: Target,
        actors: &[(koru_store_core::admission::workspace::Standing, &Actor)],
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        assert!(
            !self.held.swap(true, Ordering::SeqCst),
            "nested batch-fence acquisition"
        );
        let result = (|| {
            let snapshot = self.guard.read().unwrap();
            if actors
                .iter()
                .any(|(_, actor)| snapshot.contains(&actor.device))
            {
                return Err(Error::bare(Code::Forbidden));
            }
            assert!(
                !self.guards.catalog.load(Ordering::SeqCst),
                "resource effect entered while the catalog guard is held"
            );
            self.guards.resource.store(true, Ordering::SeqCst);
            self.batches.fetch_add(1, Ordering::SeqCst);
            let result = effect();
            self.guards.resource.store(false, Ordering::SeqCst);
            result
        })();
        self.held.store(false, Ordering::SeqCst);
        result
    }
    fn now_ms(&self) -> Result<i64> {
        Ok(self.now.load(Ordering::SeqCst))
    }
}

struct Signer {
    actor: Actor,
    evidence: Arc<Evidence>,
    calls: AtomicUsize,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    pause: AtomicBool,
}
impl AdmissionSigner for Signer {
    fn actor(&self) -> Actor {
        self.actor.clone()
    }
    fn sign<'a>(
        &'a self,
        body: FactBody,
    ) -> Pin<Box<dyn Future<Output = Result<SignedFact>> + Send + 'a>> {
        Box::pin(async move {
            assert!(
                !self.evidence.held.load(Ordering::SeqCst),
                "signing under the evidence fence"
            );
            assert!(!IN_WORKER_TURN.get(), "signing inside a Store worker turn");
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.pause.load(Ordering::SeqCst) {
                self.entered.notify_one();
                self.release.notified().await;
            }
            Ok(SignedFact {
                signature: sign_body(&body)?,
                body,
            })
        })
    }
}

const EXPIRES: i64 = 10_000;

struct Fixture {
    name: koru_sqlite::MemoryName,
    _keeper: rusqlite::Connection,
    catalog: SqliteCatalog,
    state: Arc<AppState>,
    client: StoreWorkerClient,
    worker: tokio::task::JoinHandle<()>,
    owner: Arc<WorkspaceOwner>,
    signer: Arc<Signer>,
    evidence: Arc<Evidence>,
    journal: Arc<Journal>,
    workspace: WorkspaceId,
    genesis: SignedGenesis,
    owner_actor: Actor,
    /// An Admin who issues: the issuer and the signer are distinct.
    issuer: Actor,
    custodian: Actor,
    host: Arc<Host>,
    transfer: AdmissionTransferId,
    coordinator: Coordinator,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

fn actor(profile: ProfileId, device: u8) -> Actor {
    let reference = reference(profile, device);
    let binding = reference.id().unwrap();
    REFERENCES.lock().unwrap().insert(binding, reference);
    Actor {
        profile,
        device: [device; 16],
        binding,
    }
}
fn at() -> Timestamp {
    Timestamp::from_millis(1000)
}

fn serve(
    store: crate::WorkerStore,
    journal: &Arc<Journal>,
    host: &Arc<Host>,
) -> (
    Arc<AppState>,
    StoreWorkerClient,
    tokio::task::JoinHandle<()>,
) {
    let state = Arc::new(AppState::new(store, "memory".into(), "test".into(), 1));
    assert!(state.set_collaboration_authority(Arc::new(Signatures)));
    assert!(state.set_admission_authority(journal.clone()));
    // The evidence fence, clock and custodian come from host state only.
    assert!(state.set_workspace_admission(host.clone()));
    let (requests, receiver) = tokio::sync::mpsc::channel(crate::daemon::WORKER_COMMAND_CAPACITY);
    let worker = tokio::spawn(crate::daemon::dispatch::serve(receiver, state.clone()));
    (state, StoreWorkerClient { requests }, worker)
}

async fn fixture() -> Fixture {
    let name = koru_sqlite::MemoryName::fresh("workspace-admission-worker");
    let keeper = koru_sqlite::open_memory(&name).unwrap();
    let catalog = SqliteCatalog::in_named_memory(&name).unwrap();
    let mut store = Store::open(
        SqliteCatalog::in_named_memory(&name).unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let profile = store
        .create_profile("Owner", None, None, Locale::default(), at())
        .unwrap();
    let workspace = store
        .create_workspace(profile.id, "Shared", at())
        .unwrap()
        .id;
    let owner_actor = actor(profile.id, 2);
    let mut prep = store
        .begin_sealed_activation(
            ActivationBasis {
                workspace,
                authority_id: [1; 32],
                actor: owner_actor.clone(),
            },
            [4; 16],
            DocumentId::new(),
            &Signatures,
            at(),
        )
        .unwrap()
        .decode()
        .unwrap();
    prep.enable_invitations(reference_of(&owner_actor)).unwrap();
    let body = prep.signing_body().unwrap();
    let genesis = SignedGenesis {
        signature: key(2)
            .sign_message(&SignedGenesis::signing_bytes(&body).unwrap())
            .as_bytes()
            .to_vec(),
        body,
    };
    let sealed = prep.stage(genesis.clone(), &Signatures, at()).unwrap();
    store
        .commit_sealed_activation(&sealed, &Signatures)
        .unwrap();
    let guards = Arc::new(Guards::default());
    let journal = Arc::new(Journal {
        administrator: actor(ProfileId::new(), 9),
        revoked: RwLock::new(vec![]),
        guards: guards.clone(),
    });
    let evidence = Arc::new(Evidence {
        guard: RwLock::new(vec![]),
        held: AtomicBool::new(false),
        now: AtomicI64::new(EXPIRES - 5_000),
        guards,
        batches: AtomicUsize::new(0),
    });
    let custodian = actor(ProfileId::new(), 7);
    struct FixedCustodian(Actor);
    impl koru_store_core::shared_local::LocalMember for FixedCustodian {
        fn acting(&self, _: WorkspaceId, _: ProfileId) -> Result<Actor> {
            Ok(self.0.clone())
        }
    }
    let host = Arc::new(Host {
        evidence: evidence.clone(),
        custodian: Arc::new(FixedCustodian(custodian.clone())),
    });
    let (state, client, worker) = serve(store, &journal, &host);
    let signer = Arc::new(Signer {
        actor: owner_actor.clone(),
        evidence: evidence.clone(),
        calls: AtomicUsize::new(0),
        entered: tokio::sync::Notify::new(),
        release: tokio::sync::Notify::new(),
        pause: AtomicBool::new(false),
    });
    let owner = Arc::new(WorkspaceOwner::new(client.clone(), signer.clone()));
    let administrator = journal.administrator.clone();
    let transfer = AdmissionTransferId::new();
    let inactive = owner.initialize(workspace, &administrator).await.unwrap();
    owner
        .change(
            Change::Activate {
                expected: inactive,
                generation: 1,
                transfer,
            },
            &administrator,
        )
        .await
        .unwrap();
    let target = Target::Workspace(workspace);
    let JournalReply::Coordinator(inactive) = client
        .admission(JournalCommand::Initialize(target), administrator.clone())
        .await
        .unwrap()
        .unwrap()
    else {
        panic!()
    };
    let JournalReply::Coordinator(coordinator) = client
        .admission(
            JournalCommand::Change(Change::Activate {
                expected: inactive,
                generation: 1,
                transfer: AdmissionTransferId::new(),
            }),
            administrator,
        )
        .await
        .unwrap()
        .unwrap()
    else {
        panic!()
    };
    let f = Fixture {
        name,
        _keeper: keeper,
        catalog,
        state,
        client,
        worker,
        owner,
        signer,
        evidence,
        journal,
        workspace,
        genesis,
        owner_actor,
        issuer: actor(ProfileId::new(), 3),
        custodian,
        host,
        transfer,
        coordinator,
    };
    let grant = f.sign(
        &f.owner_actor,
        &[],
        Action::Grant {
            target: f.issuer.profile,
            expected: None,
            role: Role::Admin,
            pin: Some(f.issuer.binding),
        },
    );
    f.apply(&grant);
    f
}

impl Fixture {
    fn apply(&self, fact: &SignedFact) {
        let mut store = self.state.store.lock().unwrap();
        match &fact.body.action {
            Action::Grant { pin: Some(pin), .. } => {
                let reference = REFERENCES.lock().unwrap()[pin].clone();
                store.apply_governance_grant(fact, &reference, &Signatures, at())
            }
            _ => store.apply_governance_fact(fact, &Signatures, at()),
        }
        .unwrap();
    }
    fn projection(&self) -> GovernanceProjection {
        self.state
            .store
            .lock()
            .unwrap()
            .shared_governance_projection(self.workspace, &Signatures)
            .unwrap()
    }
    fn sign(&self, actor: &Actor, deps: &[FactId], action: Action) -> SignedFact {
        let generation = self
            .projection()
            .members
            .get(&actor.profile)
            .map(|member| member.0)
            .unwrap_or(Generation::Initial);
        let body = FactBody {
            workspace: self.workspace,
            governance: self.genesis.body.governance,
            genesis: self.genesis.id().unwrap(),
            actor: actor.clone(),
            issuer_generation: generation,
            dependencies: deps.iter().copied().collect(),
            action,
        };
        SignedFact {
            signature: sign_body(&body).unwrap(),
            body,
        }
    }
    fn issue(&self, mode: Mode) -> (InvitationPolicy, FactId) {
        let policy = InvitationPolicy {
            instance: AdmissionInvitationId::new(),
            mode,
            role: Role::Editor,
            disclosure: Disclosure {
                history: true,
                trash: true,
            },
            expires_at_ms: EXPIRES,
            secret_digest: [3; 32],
            redeemer: Designation {
                generation: 1,
                transfer: self.transfer,
            },
        };
        let known = self.projection().order;
        let fact = self.sign(&self.issuer, &known, Action::Issue(policy.clone()));
        self.apply(&fact);
        (policy, fact.id().unwrap())
    }
    fn request(&self, policy: &InvitationPolicy, fact: FactId, claimant: ProfileId) -> Request {
        Request {
            invitation: Invitation {
                target: Target::Workspace(self.workspace),
                instance: policy.instance,
                mode: policy.mode,
                policy: Digest(fact.0),
                digest: policy.digest().unwrap(),
                expires_at_ms: policy.expires_at_ms,
            },
            claimant,
            effect: policy.effect().unwrap(),
        }
    }
    async fn resolve(&self, request: &Request, actor: &Actor) -> Result<Resolution> {
        self.client
            .resolve_admission(
                request.clone(),
                actor.clone(),
                reference_of(&actor),
                self.coordinator.clone(),
                self.owner.as_ref(),
            )
            .await
            .unwrap()
    }
    fn claim(&self, request: &Request) -> Option<journal::Claim> {
        self.catalog.admission_read(&request.key()).unwrap()
    }
    async fn pending_outbox(&self) -> usize {
        match self
            .owner
            .turn(
                Command::Outbox {
                    workspace: self.workspace,
                    after: None,
                    limit: 128,
                },
                &self.journal.administrator,
            )
            .await
            .unwrap()
        {
            Reply::Outbox(page) => page.len(),
            _ => panic!(),
        }
    }
    fn grants(&self) -> usize {
        self.state
            .store
            .lock()
            .unwrap()
            .shared_governance_projection(self.workspace, &Signatures)
            .unwrap()
            .members
            .len()
    }
}

use koru_store_core::ports::Catalog as _;

#[tokio::test]
async fn real_workspace_owner_commits_and_coordinator_records_the_exact_result() {
    let f = fixture().await;
    let (policy, fact) = f.issue(Mode::OneOff);
    let claimant = actor(ProfileId::new(), 11);
    let request = f.request(&policy, fact, claimant.profile);
    let Resolution::Recorded(claim) = f.resolve(&request, &claimant).await.unwrap() else {
        panic!("recorded")
    };
    let outcome = claim.outcome.clone().unwrap();
    assert_eq!(outcome.terminal, journal::Terminal::Completed);
    assert_eq!(outcome.authority_generation, 1);
    assert!(outcome.decided_at_ms < EXPIRES);
    assert_eq!(f.claim(&request).unwrap().outcome, Some(outcome.clone()));
    // Both durable owners agree, and the outbox was acknowledged after both.
    assert_eq!(f.pending_outbox().await, 0);
    assert_eq!(
        f.projection().active_role(claimant.profile),
        Some(Role::Editor)
    );
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), 1);
    // A lost acknowledgement retries into the exact original reference.
    let Resolution::Recorded(again) = f.resolve(&request, &claimant).await.unwrap() else {
        panic!("recorded")
    };
    assert_eq!(again.outcome, Some(outcome));
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn competing_oneoff_claimants_open_devices_and_cross_kind_targets() {
    let f = fixture().await;
    let (policy, fact) = f.issue(Mode::OneOff);
    let first = actor(ProfileId::new(), 11);
    let second = actor(ProfileId::new(), 12);
    f.resolve(&f.request(&policy, fact, first.profile), &first)
        .await
        .unwrap();
    let loser = f.request(&policy, fact, second.profile);
    assert!(f.resolve(&loser, &second).await.is_err());
    assert!(f.projection().active_role(second.profile).is_none());
    // Bypassing the coordinator cannot overwrite the OneOff result either.
    assert!(
        f.owner
            .admit_or_replay(&loser, &second, &reference_of(&second), &f.coordinator)
            .await
            .is_err()
    );

    let (open, open_fact) = f.issue(Mode::Open);
    let profile = ProfileId::new();
    let (laptop, phone) = (actor(profile, 21), actor(profile, 22));
    let request = f.request(&open, open_fact, profile);
    let members = f.grants();
    let Resolution::Recorded(a) = f.resolve(&request, &laptop).await.unwrap() else {
        panic!()
    };
    let Resolution::Recorded(b) = f.resolve(&request, &phone).await.unwrap() else {
        panic!()
    };
    assert_eq!(a.outcome, b.outcome);
    assert_eq!(f.grants(), members + 1, "one membership for the Profile");

    let mut conversation = request.clone();
    conversation.invitation.target = Target::Conversation(
        koru_store_core::ids::ConversationId::from_uuid(f.workspace.as_uuid()),
    );
    let mut coordinator = f.coordinator.clone();
    coordinator.target = conversation.invitation.target;
    assert!(matches!(
        f.owner
            .admit_or_replay(&conversation, &laptop, &reference_of(&laptop), &coordinator)
            .await,
        Err(error) if error.code() == Code::Forbidden
    ));
}

#[tokio::test]
async fn preflight_active_member_reserves_nothing() {
    let f = fixture().await;
    let (policy, fact) = f.issue(Mode::OneOff);
    let claimant = actor(ProfileId::new(), 11);
    let grant = f.sign(
        &f.owner_actor,
        &[fact],
        Action::Grant {
            target: claimant.profile,
            expected: None,
            role: Role::Viewer,
            pin: Some(claimant.binding),
        },
    );
    f.apply(&grant);
    let request = f.request(&policy, fact, claimant.profile);
    assert_eq!(
        f.owner.preflight(&request, &claimant).await.unwrap().member,
        Some(Generation::Granted(grant.id().unwrap()))
    );
    assert!(f.claim(&request).is_none(), "no reservation was made");
}

#[tokio::test]
async fn claimant_revocation_during_signing_and_after_commit_in_both_orders() {
    // Revocation lands while signing waits: no new effect, claim Pending.
    let f = fixture().await;
    let (policy, fact) = f.issue(Mode::Open);
    let profile = ProfileId::new();
    let device = actor(profile, 11);
    let request = f.request(&policy, fact, profile);
    f.signer.pause.store(true, Ordering::SeqCst);
    let task = {
        let (client, owner, request, device, coordinator) = (
            f.client.clone(),
            f.owner.clone(),
            request.clone(),
            device.clone(),
            f.coordinator.clone(),
        );
        tokio::spawn(async move {
            client
                .resolve_admission(
                    request,
                    device.clone(),
                    reference_of(&device),
                    coordinator,
                    owner.as_ref(),
                )
                .await
        })
    };
    f.signer.entered.notified().await;
    // The worker is free during the signing wait.
    assert!(f.claim(&request).unwrap().outcome.is_none());
    f.evidence.revoke(&device);
    f.signer.release.notify_one();
    assert_eq!(
        task.await.unwrap().unwrap().unwrap_err().code(),
        Code::Forbidden
    );
    assert!(f.claim(&request).unwrap().outcome.is_none());
    assert_eq!(f.pending_outbox().await, 0);
    assert!(f.projection().active_role(profile).is_none());

    // Commit first, revoke afterwards: history stays exact, the revoked
    // device cannot read it, another current device of the Profile can.
    f.evidence.restore();
    f.signer.pause.store(false, Ordering::SeqCst);
    let Resolution::Recorded(claim) = f.resolve(&request, &device).await.unwrap() else {
        panic!()
    };
    f.evidence.revoke(&device);
    f.journal.revoked.write().unwrap().push(device.device);
    assert!(f.resolve(&request, &device).await.is_err());
    let other = actor(profile, 12);
    let Resolution::Recorded(replayed) = f.resolve(&request, &other).await.unwrap() else {
        panic!()
    };
    assert_eq!(replayed.outcome, claim.outcome);
}

#[tokio::test]
async fn exact_replay_survives_expiry_and_issuer_revocation() {
    let f = fixture().await;
    let (policy, fact) = f.issue(Mode::OneOff);
    let claimant = actor(ProfileId::new(), 11);
    let request = f.request(&policy, fact, claimant.profile);
    let Resolution::Recorded(claim) = f.resolve(&request, &claimant).await.unwrap() else {
        panic!()
    };
    f.evidence.now.store(EXPIRES + 1_000, Ordering::SeqCst);
    f.evidence.revoke(&f.issuer);
    f.evidence.revoke(&f.owner_actor);
    let replay = f
        .owner
        .admit_or_replay(
            &request,
            &claimant,
            &reference_of(&claimant),
            &f.coordinator,
        )
        .await
        .unwrap();
    let ResourceReply::Outcome(outcome) = replay else {
        panic!("replay")
    };
    assert_eq!(Some(outcome), claim.outcome);
}

/// Wraps the real owner but loses every observation: the resource commit
/// lands and the coordinator never hears, as after a crash between the two.
struct LostReply(Arc<WorkspaceOwner>);
impl ResourceOwner for LostReply {
    fn admit_or_replay<'a>(
        &'a self,
        request: &'a Request,
        actor: &'a Actor,
        claimant_reference: &'a BindingReference,
        coordinator: &'a Coordinator,
    ) -> Pin<Box<dyn Future<Output = Result<ResourceReply>> + Send + 'a>> {
        self.0
            .admit_or_replay(request, actor, claimant_reference, coordinator)
    }
    fn observe<'a>(
        &'a self,
        _: &'a Outcome,
    ) -> Pin<Box<dyn Future<Output = Result<Option<Observation>>> + Send + 'a>> {
        Box::pin(async { Err(Error::bare(Code::StorageFailed)) })
    }
}

#[tokio::test]
async fn resource_first_then_reopen_and_drain_finishes_once() {
    let mut f = fixture().await;
    let (policy, fact) = f.issue(Mode::OneOff);
    let claimant = actor(ProfileId::new(), 11);
    let request = f.request(&policy, fact, claimant.profile);
    let lost = LostReply(f.owner.clone());
    assert!(
        f.client
            .resolve_admission(
                request.clone(),
                claimant.clone(),
                reference_of(&claimant),
                f.coordinator.clone(),
                &lost
            )
            .await
            .unwrap()
            .is_err()
    );
    assert!(f.claim(&request).unwrap().outcome.is_none(), "Pending");
    assert_eq!(f.pending_outbox().await, 1);
    let members = f.grants();

    // Restart: stop the worker, close every connection, reopen both
    // databases over the same in-memory bytes and serve a new worker.
    f.worker.abort();
    let _ = (&mut f.worker).await;
    let placeholder = tokio::spawn(async {});
    let old = std::mem::replace(&mut f.worker, placeholder);
    drop(old);
    let mut client = f.client.clone();
    std::mem::swap(&mut client, &mut f.client);
    drop(client);
    let state = std::mem::replace(
        &mut f.state,
        Arc::new(AppState::new(
            Store::open(
                SqliteCatalog::in_named_memory(&koru_sqlite::MemoryName::fresh("unused")).unwrap(),
                SqliteBackend::in_memory(),
            )
            .unwrap(),
            "memory".into(),
            "test".into(),
            1,
        )),
    );
    let Ok(state) = Arc::try_unwrap(state) else {
        panic!("the old worker still holds the Store")
    };
    let backend = state.store.into_inner().unwrap().into_backend();
    let store = Store::open(SqliteCatalog::in_named_memory(&f.name).unwrap(), backend).unwrap();
    let (state, client, worker) = serve(store, &f.journal, &f.host);
    f.state = state;
    f.client = client.clone();
    f.worker = worker;
    let owner = Arc::new(WorkspaceOwner::new(client, f.signer.clone()));
    f.owner = owner.clone();

    // A revoked claimant cannot block administrator recovery.
    f.evidence.revoke(&claimant);
    f.journal.revoked.write().unwrap().push(claimant.device);
    let drained = owner
        .drain_outbox(f.workspace, &f.journal.administrator, &f.coordinator, 1)
        .await
        .unwrap();
    assert_eq!(
        drained,
        Drained {
            delivered: 1,
            retained: 0
        }
    );
    let recorded = f.claim(&request).unwrap().outcome.unwrap();
    assert_eq!(recorded.terminal, journal::Terminal::Completed);
    assert_eq!(f.pending_outbox().await, 0);
    let again = owner
        .drain_outbox(f.workspace, &f.journal.administrator, &f.coordinator, 1)
        .await
        .unwrap();
    assert_eq!(again, Drained::default());
    assert_eq!(f.grants(), members, "no duplicate membership");
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn coordinator_handoff_during_signing_writes_nothing_and_the_new_generation_finishes() {
    let f = fixture().await;
    let (policy, fact) = f.issue(Mode::OneOff);
    let claimant = actor(ProfileId::new(), 11);
    let request = f.request(&policy, fact, claimant.profile);
    f.signer.pause.store(true, Ordering::SeqCst);
    let task = {
        let (client, owner, request, claimant, coordinator) = (
            f.client.clone(),
            f.owner.clone(),
            request.clone(),
            claimant.clone(),
            f.coordinator.clone(),
        );
        tokio::spawn(async move {
            client
                .resolve_admission(
                    request,
                    claimant.clone(),
                    reference_of(&claimant),
                    coordinator,
                    owner.as_ref(),
                )
                .await
        })
    };
    f.signer.entered.notified().await;
    let administrator = f.journal.administrator.clone();
    let transfer = AdmissionTransferId::new();
    let JournalReply::Coordinator(fenced) = f
        .client
        .admission(
            JournalCommand::Change(Change::Fence {
                expected: f.coordinator.clone(),
                transfer,
            }),
            administrator.clone(),
        )
        .await
        .unwrap()
        .unwrap()
    else {
        panic!()
    };
    let JournalReply::Coordinator(next) = f
        .client
        .admission(
            JournalCommand::Change(Change::Activate {
                expected: fenced,
                generation: 2,
                transfer,
            }),
            administrator.clone(),
        )
        .await
        .unwrap()
        .unwrap()
    else {
        panic!()
    };
    f.signer.pause.store(false, Ordering::SeqCst);
    f.signer.release.notify_one();
    // The resource commit is bound to the exact coordinator record it was
    // reserved against: after the handoff it writes nothing at all.
    assert!(task.await.unwrap().unwrap().is_err());
    assert!(f.claim(&request).unwrap().outcome.is_none());
    assert_eq!(f.pending_outbox().await, 0);
    assert!(f.projection().active_role(claimant.profile).is_none());
    // The new coordinator generation finishes the same logical slot once.
    let Resolution::Recorded(claim) = f
        .client
        .resolve_admission(
            request.clone(),
            claimant.clone(),
            reference_of(&claimant),
            next,
            f.owner.as_ref(),
        )
        .await
        .unwrap()
        .unwrap()
    else {
        panic!("recorded")
    };
    let recorded = claim.outcome.unwrap();
    assert_eq!(
        recorded.authority_generation, 1,
        "the resource authority generation is retained, never synthesized"
    );
    assert_eq!(f.pending_outbox().await, 0);
}

#[tokio::test]
async fn failed_resource_commit_keeps_pending_and_the_retry_admits_once() {
    let f = fixture().await;
    let (policy, fact) = f.issue(Mode::OneOff);
    let claimant = actor(ProfileId::new(), 11);
    let request = f.request(&policy, fact, claimant.profile);
    // The custodian's binding is not current: the resource refuses before
    // any write; only the catalog Pending exists.
    f.evidence.revoke(&f.custodian);
    assert!(f.resolve(&request, &claimant).await.is_err());
    assert!(f.claim(&request).unwrap().outcome.is_none());
    assert_eq!(f.pending_outbox().await, 0);
    f.evidence.restore();
    let Resolution::Recorded(claim) = f.resolve(&request, &claimant).await.unwrap() else {
        panic!()
    };
    assert_eq!(
        claim.outcome.unwrap().terminal,
        journal::Terminal::Completed
    );
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), 2);
    assert_eq!(f.pending_outbox().await, 0);
    assert!(f.evidence.batches.load(Ordering::SeqCst) > 0);
}

#[tokio::test]
async fn cancellation_during_signing_retries_into_a_durable_cancel_closure() {
    let f = fixture().await;
    let (policy, fact) = f.issue(Mode::OneOff);
    let claimant = actor(ProfileId::new(), 11);
    let request = f.request(&policy, fact, claimant.profile);
    f.signer.pause.store(true, Ordering::SeqCst);
    let task = {
        let (client, owner, request, claimant, coordinator) = (
            f.client.clone(),
            f.owner.clone(),
            request.clone(),
            claimant.clone(),
            f.coordinator.clone(),
        );
        tokio::spawn(async move {
            client
                .resolve_admission(
                    request,
                    claimant.clone(),
                    reference_of(&claimant),
                    coordinator,
                    owner.as_ref(),
                )
                .await
        })
    };
    f.signer.entered.notified().await;
    let cancel = f.sign(
        &f.owner_actor,
        &[fact],
        Action::Cancel {
            invitation: policy.instance,
        },
    );
    f.apply(&cancel);
    f.signer.pause.store(false, Ordering::SeqCst);
    f.signer.release.notify_one();
    let Resolution::Recorded(claim) = task.await.unwrap().unwrap().unwrap() else {
        panic!("recorded")
    };
    assert_eq!(
        claim.outcome.unwrap().terminal,
        journal::Terminal::Closed,
        "cancellation first prevents admission"
    );
    assert!(f.projection().active_role(claimant.profile).is_none());
    assert_eq!(f.pending_outbox().await, 0);
}

/// Read the current resource fence through the worker's Store.
async fn fence_read(f: &Fixture) -> Change {
    let active = f
        .state
        .store
        .lock()
        .unwrap()
        .admission_fence(f.workspace)
        .unwrap()
        .unwrap();
    Change::Fence {
        expected: active,
        transfer: AdmissionTransferId::new(),
    }
}

async fn handoff_to_generation_two(f: &Fixture) {
    let administrator = f.journal.administrator.clone();
    let fence = fence_read(f).await;
    let Change::Fence { transfer, .. } = &fence else {
        unreachable!()
    };
    let transfer = *transfer;
    let fenced = f.owner.change(fence, &administrator).await.unwrap();
    f.owner
        .change(
            Change::Activate {
                expected: fenced,
                generation: 2,
                transfer,
            },
            &administrator,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn resource_handoff_during_signing_defers_then_expiry_or_cancel_closes_the_slot() {
    // (c) An admission under the old designation refuses before expiry,
    // typed, without a closure and without consuming the slot, including
    // when the handoff lands while the Grant is being signed.
    let f = fixture().await;
    let (policy, fact) = f.issue(Mode::OneOff);
    let claimant = actor(ProfileId::new(), 11);
    let request = f.request(&policy, fact, claimant.profile);
    f.signer.pause.store(true, Ordering::SeqCst);
    let task = {
        let (client, owner, request, claimant, coordinator) = (
            f.client.clone(),
            f.owner.clone(),
            request.clone(),
            claimant.clone(),
            f.coordinator.clone(),
        );
        tokio::spawn(async move {
            client
                .resolve_admission(
                    request,
                    claimant.clone(),
                    reference_of(&claimant),
                    coordinator,
                    owner.as_ref(),
                )
                .await
        })
    };
    f.signer.entered.notified().await;
    handoff_to_generation_two(&f).await;
    f.signer.pause.store(false, Ordering::SeqCst);
    f.signer.release.notify_one();
    let Resolution::Deferred { claim, reason } = task.await.unwrap().unwrap().unwrap() else {
        panic!("deferred")
    };
    assert_eq!(
        reason,
        koru_store_core::admission::workspace::Deferral::SupersededDesignation
    );
    assert!(claim.outcome.is_none(), "Pending, slot not consumed");
    assert_eq!(f.pending_outbox().await, 0);
    assert!(f.projection().active_role(claimant.profile).is_none());
    // A retry before expiry still refuses without asking for a signature.
    let calls = f.signer.calls.load(Ordering::SeqCst);
    assert!(matches!(
        f.resolve(&request, &claimant).await.unwrap(),
        Resolution::Deferred { .. }
    ));
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), calls);
    // (a) At its finite expiry the current generation closes the slot.
    f.evidence.now.store(EXPIRES, Ordering::SeqCst);
    let Resolution::Recorded(closed) = f.resolve(&request, &claimant).await.unwrap() else {
        panic!("recorded")
    };
    let outcome = closed.outcome.unwrap();
    assert_eq!(outcome.terminal, journal::Terminal::Closed);
    assert_eq!(outcome.authority_generation, 2);

    // (b) Cancellation closes a slot named by the superseded designation.
    let f = fixture().await;
    let (policy, fact) = f.issue(Mode::OneOff);
    let request = f.request(&policy, fact, claimant.profile);
    assert!(matches!(
        f.resolve(&request, &claimant).await.unwrap(),
        Resolution::Recorded(_)
    ));
    let (policy, fact) = f.issue(Mode::OneOff);
    let other = actor(ProfileId::new(), 12);
    let request = f.request(&policy, fact, other.profile);
    handoff_to_generation_two(&f).await;
    let cancel = f.sign(
        &f.issuer,
        &f.projection().order,
        Action::Cancel {
            invitation: policy.instance,
        },
    );
    f.apply(&cancel);
    let Resolution::Recorded(closed) = f.resolve(&request, &other).await.unwrap() else {
        panic!("recorded")
    };
    assert_eq!(closed.outcome.unwrap().terminal, journal::Terminal::Closed);
    assert!(f.projection().active_role(other.profile).is_none());
}

#[tokio::test]
async fn the_test_evidence_provider_passes_the_batch_fence_conformance_check() {
    let f = fixture().await;
    let device = actor(ProfileId::new(), 61);
    let evidence = f.evidence.clone();
    let revoke_target = device.clone();
    let revoking = evidence.clone();
    let result = tokio::task::spawn_blocking(move || {
        koru_store_core::admission::workspace::conformance(
            evidence,
            Target::Workspace(WorkspaceId::new()),
            device,
            Arc::new(move || revoking.revoke(&revoke_target)),
        )
    })
    .await
    .unwrap();
    assert_eq!(result, Ok(()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn issuer_revocation_racing_the_effect_is_either_before_it_or_after_it() {
    let f = fixture().await;
    let (policy, fact) = f.issue(Mode::Open);
    let first = actor(ProfileId::new(), 11);
    let request = f.request(&policy, fact, first.profile);
    let evidence = f.evidence.clone();
    let issuer = f.issuer.clone();
    let revoker = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(2));
        evidence.revoke(&issuer);
    });
    let resolved = f.resolve(&request, &first).await;
    revoker.join().unwrap();
    match resolved {
        // Revocation lost the race: the effect committed under the snapshot
        // taken before it, as a whole.
        Ok(Resolution::Recorded(claim)) => {
            assert_eq!(
                claim.outcome.unwrap().terminal,
                journal::Terminal::Completed
            );
            assert!(f.projection().active_role(first.profile).is_some());
        }
        // Revocation won: nothing was written at all.
        _ => {
            assert!(f.projection().active_role(first.profile).is_none());
            assert_eq!(f.pending_outbox().await, 0);
        }
    }
    // Either way, no NEW admission redeems the revoked issuer's invitation.
    let second = actor(ProfileId::new(), 12);
    let next = f.request(&policy, fact, second.profile);
    assert!(f.resolve(&next, &second).await.is_err());
    assert!(f.projection().active_role(second.profile).is_none());
}

#[tokio::test]
async fn a_never_activated_designation_reserves_nothing_and_consumes_nothing() {
    let f = fixture().await;
    for generation in [1, 7] {
        let policy = InvitationPolicy {
            instance: AdmissionInvitationId::new(),
            mode: Mode::OneOff,
            role: Role::Editor,
            disclosure: Disclosure {
                history: true,
                trash: true,
            },
            expires_at_ms: EXPIRES,
            secret_digest: [3; 32],
            // Generation 1 with a transfer this fence never activated, and a
            // future generation 7: neither is this resource's authority.
            redeemer: Designation {
                generation,
                transfer: AdmissionTransferId::new(),
            },
        };
        let issue = f.sign(
            &f.issuer,
            &f.projection().order,
            Action::Issue(policy.clone()),
        );
        f.apply(&issue);
        let claimant = actor(ProfileId::new(), 11);
        let request = f.request(&policy, issue.id().unwrap(), claimant.profile);
        let calls = f.signer.calls.load(Ordering::SeqCst);
        assert_eq!(
            f.resolve(&request, &claimant).await.unwrap_err().code(),
            Code::Forbidden
        );
        assert!(f.claim(&request).is_none(), "nothing reserved");
        assert_eq!(f.signer.calls.load(Ordering::SeqCst), calls);
        assert_eq!(f.pending_outbox().await, 0);
        // Not even at expiry does a reservation appear.
        f.evidence.now.store(EXPIRES, Ordering::SeqCst);
        assert!(f.resolve(&request, &claimant).await.is_err());
        assert!(f.claim(&request).is_none());
        f.evidence.now.store(EXPIRES - 5_000, Ordering::SeqCst);
    }
}
