// SPDX-License-Identifier: MPL-2.0

//! Real named-memory SQLite and the real Store service. Signatures, the
//! current-evidence fence and the clock are deliberate fakes; the seat/result
//! repository is the production one.
use super::*;
use koru_store_core::admission::workspace::*;
use koru_store_core::admission::{
    self as journal, Change, Coordinator, Invitation, Mode, Outcome, Request,
};
use koru_store_core::collaboration::*;
use koru_store_core::ids::{AdmissionInvitationId, AdmissionTransferId};
use koru_store_core::profile_units::binding::{BindingReference, DeviceIdentity};
use koru_store_core::service::{AdmissionPreparation, Backend, Store};
use koru_store_core::{Locale, ProfileId, WorkspaceId};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

struct FixedCustodian(Actor);
impl koru_store_core::shared_local::LocalMember for FixedCustodian {
    fn acting(&self, _: WorkspaceId, _: ProfileId) -> Result<Actor> {
        Ok(self.0.clone())
    }
}

/// A named in-memory workspace. With `memdb`, the rollback-locking memdb VFS
/// instead of the shared cache, so a second connection's writer makes this
/// one genuinely WAIT on its busy timeout (the shared cache fails at once).
struct Memory(koru_sqlite::MemoryName, bool);

/// The memdb busy handler: the first BUSY of a wait hands the held-writer
/// test its release signal, then the waiter keeps retrying until the lock is
/// free. Deterministic: the holder releases only once a wait really began.
static MEMDB_RELEASE: Mutex<Option<std::sync::mpsc::Sender<()>>> = Mutex::new(None);
static MEMDB_BUSY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
fn memdb_busy(attempt: i32) -> bool {
    MEMDB_BUSY.fetch_add(1, Ordering::SeqCst);
    if let Some(release) = MEMDB_RELEASE.lock().unwrap().take() {
        let _ = release.send(());
    }
    std::thread::sleep(std::time::Duration::from_millis(1));
    attempt < 1_000_000
}
impl Memory {
    fn connect(&self) -> Result<Connection> {
        if !self.1 {
            return koru_sqlite::open_memory(&self.0).map_err(sql_failed);
        }
        let mut connection = Connection::open_with_flags(
            format!("file:{}?vfs=memdb", self.0.as_str()),
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
                | rusqlite::OpenFlags::SQLITE_OPEN_URI,
        )
        .map_err(sql_failed)?;
        koru_sqlite::configure("store", &connection)
            .map_err(|error| Error::new(Code::StorageFailed, error.to_string()))?;
        connection
            .busy_handler(Some(memdb_busy))
            .map_err(sql_failed)?;
        Ok(connection)
    }
}
impl Backend for Memory {
    type Workspace = SqliteWorkspace;
    type Blobs = crate::blobs::SqliteBlobs;
    fn open_workspace(&self, _: WorkspaceId) -> Result<SqliteWorkspace> {
        SqliteWorkspace::from_connection(self.connect()?)
    }
    fn create_workspace(&self, id: WorkspaceId) -> Result<SqliteWorkspace> {
        self.open_workspace(id)
    }
    fn delete_workspace(&self, _: WorkspaceId) -> Result<()> {
        panic!("no disk")
    }
    fn objects(&self) -> Result<Self::Blobs> {
        panic!("no objects in SQL fixtures")
    }
    fn prepare_admission_reader(&self, _: WorkspaceId) -> Result<AdmissionReader> {
        // Deliberately the dirty-read memory opener: the reader must switch
        // its own connection to committed isolation.
        let connection = self.connect()?;
        Ok(Box::new(move |key| {
            SqliteWorkspace::probe_admission_result(connection, key)
        }))
    }
}

/// Device n's key: seed [n; 32]. Governance format 3 verifies these
/// signatures from the unit itself, under each membership's pin.
fn key(device: u8) -> koru_device::DeviceSigningKey {
    koru_device::DeviceSigningKey::from_secret_bytes([device; 32])
}
/// The body's actor signs it with its device's key.
fn sign(body: &FactBody) -> Vec<u8> {
    key(body.actor.device[0])
        .sign_message(&SignedFact::signing_bytes(body).unwrap())
        .as_bytes()
        .to_vec()
}
/// Formats 1 and 2 only: the host's retained key, the actor's device key.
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

/// Coordinator-side test authority: administrator recovery and exact
/// observation comparison. A bare outcome without an observation refuses.
struct Journal {
    administrator: Actor,
}
impl journal::Authority for Journal {
    fn verify_request(&self, request: &Request) -> Result<()> {
        if matches!(request.invitation.target, journal::Target::Workspace(_)) {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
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
    fn verify_recovery(&self, _: journal::Target, actor: &Actor) -> Result<()> {
        if actor == &self.administrator {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn with_current(
        &self,
        _: journal::Target,
        _: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        effect()
    }
}

/// Batch fence and clock. `revoked` devices fail the snapshot; the guard flag
/// detects any nested acquisition.
struct Evidence {
    now: AtomicI64,
    revoked: Mutex<Vec<[u8; 16]>>,
    held: AtomicBool,
    batches: AtomicI64,
}
impl CurrentEvidence for Evidence {
    fn with_batch(
        &self,
        _: journal::Target,
        actors: &[(Standing, &Actor)],
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        assert!(
            !self.held.swap(true, Ordering::SeqCst),
            "nested batch-fence acquisition"
        );
        let result = (|| {
            let revoked = self.revoked.lock().unwrap();
            if actors
                .iter()
                .any(|(_, actor)| revoked.contains(&actor.device))
            {
                return Err(Error::bare(Code::Forbidden));
            }
            self.batches.fetch_add(1, Ordering::SeqCst);
            effect()
        })();
        self.held.store(false, Ordering::SeqCst);
        result
    }
    fn now_ms(&self) -> Result<i64> {
        Ok(self.now.load(Ordering::SeqCst))
    }
}

fn at() -> Timestamp {
    Timestamp::from_millis(1000)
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
thread_local! {
    /// Every reference an `actor` was made for, so a Grant that pins one can
    /// carry its bytes.
    static REFERENCES: std::cell::RefCell<std::collections::BTreeMap<BindingEvidenceId, BindingReference>> =
        Default::default();
}
fn actor(profile: ProfileId, device: u8) -> Actor {
    let reference = reference(profile, device);
    let binding = reference.id().unwrap();
    REFERENCES.with(|known| known.borrow_mut().insert(binding, reference));
    Actor {
        profile,
        device: [device; 16],
        binding,
    }
}
/// The reference behind an actor this test made.
fn reference_of(actor: &Actor) -> BindingReference {
    REFERENCES.with(|known| known.borrow()[&actor.binding].clone())
}
const EXPIRES: i64 = 10_000;

struct Fixture {
    name: koru_sqlite::MemoryName,
    memdb: bool,
    catalog_name: koru_sqlite::MemoryName,
    _catalog_keeper: Connection,
    repo: SqliteWorkspace,
    store: Store<crate::SqliteCatalog, Memory>,
    workspace: WorkspaceId,
    genesis: SignedGenesis,
    owner: Actor,
    journal: Journal,
    evidence: Arc<Evidence>,
    host: Host,
    coordinator: Coordinator,
    transfer: AdmissionTransferId,
}

fn fixture_with(invitations: bool) -> Fixture {
    fixture_on(invitations, false)
}

fn fixture_on(invitations: bool, memdb: bool) -> Fixture {
    let name = koru_sqlite::MemoryName::fresh("workspace-admission");
    let repo =
        SqliteWorkspace::from_connection(Memory(name.clone(), memdb).connect().unwrap()).unwrap();
    let catalog_name = koru_sqlite::MemoryName::fresh("workspace-admission-catalog");
    let catalog_keeper = koru_sqlite::open_memory(&catalog_name).unwrap();
    let mut store = Store::open(
        crate::SqliteCatalog::in_named_memory(&catalog_name).unwrap(),
        Memory(name.clone(), memdb),
    )
    .unwrap();
    let profile = store
        .create_profile("Owner", None, None, Locale::default(), at())
        .unwrap();
    let workspace = store
        .create_workspace(profile.id, "Shared", at())
        .unwrap()
        .id;
    let owner = actor(profile.id, 2);
    let basis = ActivationBasis {
        workspace,
        authority_id: [1; 32],
        actor: owner.clone(),
    };
    let mut prep = store
        .begin_sealed_activation(basis, [4; 16], DocumentId::new(), &Signatures, at())
        .unwrap()
        .decode()
        .unwrap();
    assert!(prep.next_resource().is_none());
    if invitations {
        prep.enable_invitations(reference(profile.id, 2)).unwrap();
    }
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
    let journal = Journal {
        administrator: actor(ProfileId::new(), 9),
    };
    let target = journal::Target::Workspace(workspace);
    let inactive = store
        .initialize_admission(target, &journal.administrator, &journal)
        .unwrap();
    let coordinator = store
        .change_admission(
            &Change::Activate {
                expected: inactive,
                generation: 1,
                transfer: AdmissionTransferId::new(),
            },
            &journal.administrator,
            &journal,
        )
        .unwrap();
    let evidence = Arc::new(Evidence {
        now: AtomicI64::new(EXPIRES - 5_000),
        revoked: Mutex::new(vec![]),
        held: AtomicBool::new(false),
        batches: AtomicI64::new(0),
    });
    Fixture {
        name,
        memdb,
        catalog_name,
        _catalog_keeper: catalog_keeper,
        repo,
        store,
        workspace,
        genesis,
        owner,
        journal,
        host: Host {
            evidence: evidence.clone(),
            custodian: Arc::new(FixedCustodian(actor(ProfileId::new(), 7))),
        },
        evidence,
        coordinator,
        transfer: AdmissionTransferId::new(),
    }
}

fn fixture() -> Fixture {
    activate(fixture_with(true))
}

fn activate(mut f: Fixture) -> Fixture {
    let inactive = f
        .store
        .initialize_workspace_admission(
            f.workspace,
            &f.journal.administrator,
            &Signatures,
            &f.journal,
        )
        .unwrap();
    assert_eq!(inactive.status, journal::Status::Inactive);
    f.store
        .change_workspace_admission(
            &Change::Activate {
                expected: inactive,
                generation: 1,
                transfer: f.transfer,
            },
            &f.journal.administrator,
            &f.journal,
        )
        .unwrap();
    f
}

fn sign_fact(f: &Fixture, actor: &Actor, deps: &[FactId], action: Action) -> SignedFact {
    let generation = f
        .store_projection()
        .members
        .get(&actor.profile)
        .map(|member| member.0)
        .unwrap_or(Generation::Initial);
    let body = FactBody {
        workspace: f.workspace,
        governance: f.genesis.body.governance,
        genesis: f.genesis.id().unwrap(),
        actor: actor.clone(),
        issuer_generation: generation,
        dependencies: deps.iter().copied().collect(),
        action,
    };
    SignedFact {
        signature: sign(&body),
        body,
    }
}

impl Fixture {
    fn store_projection(&self) -> GovernanceProjection {
        // Replayed from the committed rows, never the Store's cached view.
        let receipt = super::super::collaboration::activation(&self.repo.connection)
            .unwrap()
            .unwrap();
        let state =
            koru_store_core::recovery::open_document(&self.repo, receipt.genesis.body.governance)
                .unwrap();
        let koru_store_core::ports::Opened::Normal(live) = state else {
            panic!("governance recovered")
        };
        Governance::from_snapshot(&live.export_snapshot().unwrap(), &receipt, &Signatures)
            .unwrap()
            .project(&Signatures)
            .unwrap()
    }
    fn apply(&mut self, fact: &SignedFact) {
        match &fact.body.action {
            Action::Grant { pin: Some(pin), .. } => {
                let reference = REFERENCES.with(|known| known.borrow()[pin].clone());
                self.store
                    .apply_governance_grant(fact, &reference, &Signatures, at())
                    .unwrap()
            }
            _ => self
                .store
                .apply_governance_fact(fact, &Signatures, at())
                .unwrap(),
        };
    }
    fn issue(&mut self, mode: Mode, issuer: &Actor) -> (InvitationPolicy, FactId) {
        let designation = Designation {
            generation: 1,
            transfer: self.transfer,
        };
        self.issue_for(mode, issuer, designation)
    }
    fn issue_for(
        &mut self,
        mode: Mode,
        issuer: &Actor,
        redeemer: Designation,
    ) -> (InvitationPolicy, FactId) {
        let policy = InvitationPolicy {
            instance: AdmissionInvitationId::new(),
            mode,
            role: Role::Editor,
            disclosure: Disclosure {
                history: true,
                trash: false,
            },
            expires_at_ms: EXPIRES,
            secret_digest: [3; 32],
            redeemer,
        };
        // The Issue observes the whole held cut, so its causal basis knows
        // every issuer granted so far.
        let known: Vec<_> = self.store_projection().order;
        let fact = sign_fact(self, issuer, &known, Action::Issue(policy.clone()));
        self.apply(&fact);
        (policy, fact.id().unwrap())
    }
    fn request(&self, policy: &InvitationPolicy, fact: FactId, claimant: ProfileId) -> Request {
        Request {
            invitation: Invitation {
                target: journal::Target::Workspace(self.workspace),
                instance: policy.instance,
                mode: policy.mode,
                policy: journal::Digest(fact.0),
                digest: policy.digest().unwrap(),
                expires_at_ms: policy.expires_at_ms,
            },
            claimant,
            effect: policy.effect().unwrap(),
        }
    }
    fn prepare(&mut self, request: &Request, claimant: &Actor) -> Result<AdmissionPreparation> {
        let owner = self.owner.clone();
        self.prepare_as(request, claimant, &owner)
    }
    fn prepare_as(
        &mut self,
        request: &Request,
        claimant: &Actor,
        signer: &Actor,
    ) -> Result<AdmissionPreparation> {
        self.store.workspace_admission_prepare(
            request,
            claimant,
            &reference_of(claimant),
            signer,
            &Signatures,
            &self.journal,
            &*self.evidence,
        )
    }
    fn commit(
        &mut self,
        request: &Request,
        claimant: &Actor,
        signed: Option<&SignedFact>,
    ) -> Result<CommitReply> {
        let coordinator = self.coordinator.clone();
        self.store.workspace_admission_commit(
            request,
            claimant,
            &reference_of(claimant),
            &coordinator,
            signed,
            at(),
            &Signatures,
            &self.journal,
            &self.host,
        )
    }
    /// The adapter's prepare/sign/commit loop with a fake signer. Only a
    /// stale cut retries; a genuine conflict is returned at once.
    fn attempt(&mut self, request: &Request, claimant: &Actor) -> Result<CommitReply> {
        for _ in 0..3 {
            let signed = match self.prepare(request, claimant)? {
                AdmissionPreparation::Replay(outcome) => return Ok(CommitReply::Outcome(outcome)),
                AdmissionPreparation::Deferred(reason) => {
                    return Ok(CommitReply::Deferred(reason));
                }
                AdmissionPreparation::Close => None,
                AdmissionPreparation::Sign(body) => Some(SignedFact {
                    signature: sign(&body),
                    body,
                }),
            };
            match self.commit(request, claimant, signed.as_ref())? {
                CommitReply::Deferred(Deferral::StaleCut) => continue,
                other => return Ok(other),
            }
        }
        Ok(CommitReply::Deferred(Deferral::StaleCut))
    }
    fn admit(&mut self, request: &Request, claimant: &Actor) -> Result<Outcome> {
        match self.attempt(request, claimant)? {
            CommitReply::Outcome(outcome) => Ok(outcome),
            CommitReply::Deferred(_) => Err(Error::new(Code::Forbidden, "deferred")),
        }
    }
    fn count(&self, table: &str) -> i64 {
        self.repo
            .connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap()
    }
    fn governance_rows(&self) -> i64 {
        self.repo
            .connection
            .query_row(
                "SELECT count(*) FROM loro_updates WHERE document_id = ?1",
                [self.genesis.body.governance.to_storage()],
                |row| row.get(0),
            )
            .unwrap()
    }
    fn result(&self, request: &Request) -> Option<WorkspaceResult> {
        self.repo.admission_result_read(&request.key()).unwrap()
    }
}

fn reason(result: &WorkspaceResult) -> Option<Closure> {
    match result.decision {
        Decision::Closed { reason, .. } => Some(reason),
        Decision::Admitted { .. } => None,
    }
}

#[test]
fn signed_fact_result_and_outbox_commit_together_and_each_write_rolls_back() {
    for fault in 0..5 {
        let mut f = fixture();
        let (policy, fact) = f.issue(Mode::OneOff, &f.owner.clone());
        let claimant = actor(ProfileId::new(), 11);
        let request = f.request(&policy, fact, claimant.profile);
        let governance = f.governance_rows();
        let sql = match fault {
            0 => {
                "CREATE TRIGGER fail BEFORE INSERT ON loro_updates BEGIN SELECT RAISE(ABORT,'fault'); END;"
            }
            1 => {
                "CREATE TRIGGER fail BEFORE UPDATE ON loro_documents BEGIN SELECT RAISE(ABORT,'fault'); END;"
            }
            2 => {
                "CREATE TRIGGER fail BEFORE INSERT ON admission_results BEGIN SELECT RAISE(ABORT,'fault'); END;"
            }
            3 => {
                "CREATE TRIGGER fail BEFORE INSERT ON admission_outbox BEGIN SELECT RAISE(ABORT,'fault'); END;"
            }
            _ => {
                "CREATE TRIGGER fail AFTER INSERT ON admission_outbox BEGIN SELECT RAISE(ABORT,'fault'); END;"
            }
        };
        f.repo.connection.execute_batch(sql).unwrap();
        assert!(f.admit(&request, &claimant).is_err(), "fault {fault}");
        assert_eq!(f.count("admission_results"), 0, "fault {fault}");
        assert_eq!(f.count("admission_outbox"), 0, "fault {fault}");
        assert_eq!(f.governance_rows(), governance, "fault {fault}");
        assert!(f.store_projection().active_role(claimant.profile).is_none());
        f.repo
            .connection
            .execute_batch("DROP TRIGGER fail")
            .unwrap();
        let outcome = f.admit(&request, &claimant).unwrap();
        assert_eq!(outcome.terminal, journal::Terminal::Completed);
        assert_eq!(f.count("admission_results"), 1);
        assert_eq!(f.count("admission_outbox"), 1);
        assert_eq!(f.governance_rows(), governance + 1);
        let projection = f.store_projection();
        assert_eq!(projection.active_role(claimant.profile), Some(Role::Editor));
        let result = f.result(&request).unwrap();
        let Decision::Admitted { fact, generation } = &result.decision else {
            panic!("admitted")
        };
        assert_eq!(projection.members[&claimant.profile].0, *generation);
        assert_eq!(
            fact.body.actor, f.owner,
            "an Owner device signs, never the claimant"
        );
        assert_eq!(result.outcome().unwrap(), outcome);
    }
}

#[test]
fn deadline_equality_closes_and_a_pre_deadline_decision_survives_a_late_commit() {
    // Equality at the final decision refuses admission and closes the slot.
    let mut f = fixture();
    let (policy, fact) = f.issue(Mode::OneOff, &f.owner.clone());
    let claimant = actor(ProfileId::new(), 11);
    let request = f.request(&policy, fact, claimant.profile);
    f.evidence.now.store(EXPIRES - 1, Ordering::SeqCst);
    let AdmissionPreparation::Sign(body) = f.prepare(&request, &claimant).unwrap() else {
        panic!("sign")
    };
    let signed = SignedFact {
        signature: sign(&body),
        body,
    };
    // Signing delay crosses the deadline: the signed candidate cannot commit.
    f.evidence.now.store(EXPIRES, Ordering::SeqCst);
    assert!(matches!(
        f.commit(&request, &claimant, Some(&signed)).unwrap(),
        CommitReply::Deferred(Deferral::StaleCut)
    ));
    let governance = f.governance_rows();
    let closed = f.admit(&request, &claimant).unwrap();
    assert_eq!(closed.terminal, journal::Terminal::Closed);
    assert_eq!(closed.decided_at_ms, EXPIRES);
    assert_eq!(reason(&f.result(&request).unwrap()), Some(Closure::Expired));
    assert_eq!(
        f.governance_rows(),
        governance,
        "no membership after expiry"
    );

    // A decision at expires-1 whose commit completes after the deadline.
    let mut f = fixture();
    let (policy, fact) = f.issue(Mode::OneOff, &f.owner.clone());
    let request = f.request(&policy, fact, claimant.profile);
    f.evidence.now.store(EXPIRES - 1, Ordering::SeqCst);
    // The decision is taken; the commit itself completes after the deadline.
    let clock = f.evidence.clone();
    AFTER_ADMISSION_WRITES.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_| {
            clock.now.store(EXPIRES + 30_000, Ordering::SeqCst);
            Ok(())
        }))
    });
    let outcome = f.admit(&request, &claimant).unwrap();
    assert_eq!(f.evidence.now.load(Ordering::SeqCst), EXPIRES + 30_000);
    assert_eq!(outcome.terminal, journal::Terminal::Completed);
    assert_eq!(outcome.decided_at_ms, EXPIRES - 1);
    // A lost reply after expiry returns exactly the original result.
    f.evidence.now.store(EXPIRES + 60_000, Ordering::SeqCst);
    let AdmissionPreparation::Replay(replayed) = f.prepare(&request, &claimant).unwrap() else {
        panic!("replay")
    };
    assert_eq!(replayed, outcome);

    // A failed commit before the deadline, retried after it, admits nobody.
    let mut f = fixture();
    let (policy, fact) = f.issue(Mode::OneOff, &f.owner.clone());
    let request = f.request(&policy, fact, claimant.profile);
    f.evidence.now.store(EXPIRES - 1, Ordering::SeqCst);
    f.repo
        .connection
        .execute_batch(
            "CREATE TRIGGER fail BEFORE INSERT ON admission_outbox BEGIN SELECT RAISE(ABORT,'fault'); END;",
        )
        .unwrap();
    let governance = f.governance_rows();
    assert!(f.admit(&request, &claimant).is_err());
    f.repo
        .connection
        .execute_batch("DROP TRIGGER fail")
        .unwrap();
    f.evidence.now.store(EXPIRES + 1, Ordering::SeqCst);
    let retried = f.admit(&request, &claimant).unwrap();
    assert_eq!(retried.terminal, journal::Terminal::Closed);
    assert_eq!(f.governance_rows(), governance);
    assert!(f.store_projection().active_role(claimant.profile).is_none());
}

#[test]
fn membership_active_after_reserve_closes_oneoff_and_only_that_open_profile() {
    for mode in [Mode::OneOff, Mode::Open] {
        let mut f = fixture();
        let owner = f.owner.clone();
        let (policy, fact) = f.issue(mode, &owner);
        let claimant = actor(ProfileId::new(), 11);
        let request = f.request(&policy, fact, claimant.profile);
        let AdmissionPreparation::Sign(body) = f.prepare(&request, &claimant).unwrap() else {
            panic!("sign")
        };
        // The claimant becomes active through another governance path.
        let direct = sign_fact(
            &f,
            &owner,
            &[fact],
            Action::Grant {
                target: claimant.profile,
                expected: None,
                role: Role::Viewer,
                pin: Some(claimant.binding),
            },
        );
        f.apply(&direct);
        let signed = SignedFact {
            signature: sign(&body),
            body,
        };
        assert!(
            matches!(
                f.commit(&request, &claimant, Some(&signed)).unwrap(),
                CommitReply::Deferred(Deferral::StaleCut)
            ),
            "a stale cut retries, never burns the slot"
        );
        let governance = f.governance_rows();
        let closed = f.admit(&request, &claimant).unwrap();
        assert_eq!(closed.terminal, journal::Terminal::Closed);
        let result = f.result(&request).unwrap();
        assert_eq!(
            result.decision,
            Decision::Closed {
                reason: Closure::AlreadyMember,
                membership: Some(Generation::Granted(direct.id().unwrap())),
            }
        );
        assert_eq!(result.request, request, "exact request is pinned");
        assert_eq!(
            f.governance_rows(),
            governance,
            "no Grant, regrant or SetRole"
        );
        assert_eq!(
            f.store_projection().active_role(claimant.profile),
            Some(Role::Viewer)
        );
        // Removal does not reopen the slot: replay keeps the closure.
        let remove = sign_fact(
            &f,
            &owner,
            &[direct.id().unwrap()],
            Action::Remove {
                target: claimant.profile,
                expected: Expected {
                    generation: Generation::Granted(direct.id().unwrap()),
                    predecessor: Some(direct.id().unwrap()),
                },
            },
        );
        f.apply(&remove);
        assert_eq!(f.admit(&request, &claimant).unwrap(), closed);
        // Nor does a regrant into a new generation.
        let regrant = sign_fact(
            &f,
            &owner,
            &[remove.id().unwrap()],
            Action::Grant {
                target: claimant.profile,
                expected: Some(Expected {
                    generation: Generation::Granted(direct.id().unwrap()),
                    predecessor: Some(remove.id().unwrap()),
                }),
                role: Role::Editor,
                pin: Some(claimant.binding),
            },
        );
        f.apply(&regrant);
        assert_eq!(
            f.store_projection().members[&claimant.profile].0,
            Generation::Granted(regrant.id().unwrap())
        );
        assert_eq!(f.admit(&request, &claimant).unwrap(), closed);
        // OneOff is consumed for everyone; Open only for that Profile.
        let other = actor(ProfileId::new(), 12);
        let second = f.request(&policy, fact, other.profile);
        match mode {
            Mode::OneOff => assert!(f.admit(&second, &other).is_err()),
            Mode::Open => assert_eq!(
                f.admit(&second, &other).unwrap().terminal,
                journal::Terminal::Completed
            ),
        }
    }
}

#[test]
fn competing_oneoff_claimants_and_open_retries_across_devices() {
    let mut f = fixture();
    let owner = f.owner.clone();
    let (policy, fact) = f.issue(Mode::OneOff, &owner);
    let first = actor(ProfileId::new(), 11);
    let second = actor(ProfileId::new(), 12);
    let winner = f
        .admit(&f.request(&policy, fact, first.profile), &first)
        .unwrap();
    let loser = f.request(&policy, fact, second.profile);
    assert_eq!(
        f.admit(&loser, &second).unwrap_err().code(),
        Code::IdempotencyConflict
    );
    assert!(f.store_projection().active_role(second.profile).is_none());
    assert_eq!(f.count("admission_results"), 1);
    assert_eq!(winner.terminal, journal::Terminal::Completed);

    let (open, open_fact) = f.issue(Mode::Open, &owner);
    let profile = ProfileId::new();
    let laptop = actor(profile, 21);
    let phone = actor(profile, 22);
    let request = f.request(&open, open_fact, profile);
    let governance = f.governance_rows();
    let admitted = f.admit(&request, &laptop).unwrap();
    assert_eq!(f.admit(&request, &phone).unwrap(), admitted);
    assert_eq!(f.governance_rows(), governance + 1, "one membership");
    // A revoked device cannot read or recover the slot.
    f.evidence.revoked.lock().unwrap().push(phone.device);
    assert!(f.admit(&request, &phone).is_err());
}

#[test]
fn cancel_first_closes_and_admission_first_is_retained_after_cancel() {
    let mut f = fixture();
    let owner = f.owner.clone();
    let (policy, fact) = f.issue(Mode::Open, &owner);
    let early = actor(ProfileId::new(), 11);
    let admitted = f
        .admit(&f.request(&policy, fact, early.profile), &early)
        .unwrap();
    let cancel = sign_fact(
        &f,
        &owner,
        &[fact],
        Action::Cancel {
            invitation: policy.instance,
        },
    );
    f.apply(&cancel);
    let late = actor(ProfileId::new(), 12);
    let request = f.request(&policy, fact, late.profile);
    let closed = f.admit(&request, &late).unwrap();
    assert_eq!(
        reason(&f.result(&request).unwrap()),
        Some(Closure::Cancelled)
    );
    assert_eq!(closed.terminal, journal::Terminal::Closed);
    assert_eq!(
        f.admit(&f.request(&policy, fact, early.profile), &early)
            .unwrap(),
        admitted
    );
    assert_eq!(
        f.store_projection().active_role(early.profile),
        Some(Role::Editor),
        "cancellation does not remove an established member"
    );
}

#[test]
fn an_admin_may_sign_an_editor_admission_but_never_an_admin_one() {
    let mut f = fixture();
    let owner = f.owner.clone();
    let admin_profile = ProfileId::new();
    let admin = actor(admin_profile, 33);
    let grant = sign_fact(
        &f,
        &owner,
        &f.store_projection().order,
        Action::Grant {
            target: admin_profile,
            expected: None,
            role: Role::Admin,
            pin: Some(admin.binding),
        },
    );
    f.apply(&grant);
    // The Admin issues an Editor invitation and signs the redeeming Grant.
    let (policy, fact) = f.issue(Mode::OneOff, &admin);
    let claimant = actor(ProfileId::new(), 12);
    let request = f.request(&policy, fact, claimant.profile);
    let AdmissionPreparation::Sign(body) = f.prepare_as(&request, &claimant, &admin).unwrap()
    else {
        panic!("sign")
    };
    assert_eq!(body.actor, admin);
    let signed = SignedFact {
        signature: sign(&body),
        body,
    };
    assert!(matches!(
        f.commit(&request, &claimant, Some(&signed)).unwrap(),
        CommitReply::Outcome(_)
    ));
    assert_eq!(
        f.store_projection().active_role(claimant.profile),
        Some(Role::Editor)
    );
    // An Admin invitation from the Owner: the Admin may not sign its Grant,
    // the Owner may; and the Admin may not issue one at all.
    let mut admin_policy = policy.clone();
    admin_policy.instance = AdmissionInvitationId::new();
    admin_policy.role = Role::Admin;
    let issue = sign_fact(
        &f,
        &owner,
        &f.store_projection().order,
        Action::Issue(admin_policy.clone()),
    );
    f.apply(&issue);
    let other = actor(ProfileId::new(), 13);
    let request = f.request(&admin_policy, issue.id().unwrap(), other.profile);
    assert!(f.prepare_as(&request, &other, &admin).is_err());
    assert!(matches!(
        f.prepare_as(&request, &other, &owner).unwrap(),
        AdmissionPreparation::Sign(_)
    ));
    let mut by_admin = admin_policy.clone();
    by_admin.instance = AdmissionInvitationId::new();
    let by_admin = sign_fact(
        &f,
        &admin,
        &f.store_projection().order,
        Action::Issue(by_admin),
    );
    assert!(
        f.store
            .apply_governance_fact(&by_admin, &Signatures, at())
            .is_err()
    );
}

#[test]
fn issuer_standing_and_device_revocation_refuse_without_any_closure() {
    let mut f = fixture();
    let owner = f.owner.clone();
    // An Admin issues; the Owner demotes and later re-promotes it.
    let issuer_profile = ProfileId::new();
    let issuer = actor(issuer_profile, 31);
    let grant = sign_fact(
        &f,
        &owner,
        &[],
        Action::Grant {
            target: issuer_profile,
            expected: None,
            role: Role::Admin,
            pin: Some(issuer.binding),
        },
    );
    f.apply(&grant);
    let (policy, fact) = f.issue(Mode::OneOff, &issuer);
    let claimant = actor(ProfileId::new(), 11);
    let request = f.request(&policy, fact, claimant.profile);
    let gid = grant.id().unwrap();
    let demote = sign_fact(
        &f,
        &owner,
        &[fact],
        Action::SetRole {
            target: issuer_profile,
            expected: Expected {
                generation: Generation::Granted(gid),
                predecessor: Some(gid),
            },
            role: Role::Editor,
        },
    );
    f.apply(&demote);
    assert_eq!(
        f.admit(&request, &claimant).unwrap_err().code(),
        Code::Forbidden
    );
    assert_eq!(f.count("admission_results"), 0, "demotion is not terminal");
    let promote = sign_fact(
        &f,
        &owner,
        &[demote.id().unwrap()],
        Action::SetRole {
            target: issuer_profile,
            expected: Expected {
                generation: Generation::Granted(gid),
                predecessor: Some(demote.id().unwrap()),
            },
            role: Role::Admin,
        },
    );
    f.apply(&promote);
    // Revoking the issuer's device blocks the new effect at the batch fence.
    f.evidence.revoked.lock().unwrap().push(issuer.device);
    assert_eq!(
        f.admit(&request, &claimant).unwrap_err().code(),
        Code::Forbidden
    );
    assert_eq!(f.count("admission_results"), 0);
    f.evidence.revoked.lock().unwrap().clear();
    let admitted = f.admit(&request, &claimant).unwrap();
    // Exact replay survives the issuer's later removal and revocation.
    let remove = sign_fact(
        &f,
        &owner,
        &[promote.id().unwrap()],
        Action::Remove {
            target: issuer_profile,
            expected: Expected {
                generation: Generation::Granted(gid),
                predecessor: Some(promote.id().unwrap()),
            },
        },
    );
    f.apply(&remove);
    f.evidence.revoked.lock().unwrap().push(issuer.device);
    assert_eq!(f.admit(&request, &claimant).unwrap(), admitted);
}

#[test]
fn wrong_signer_claimant_effect_digest_and_target_create_nothing() {
    let mut f = fixture();
    let owner = f.owner.clone();
    let (policy, fact) = f.issue(Mode::OneOff, &owner);
    let claimant = actor(ProfileId::new(), 11);
    let request = f.request(&policy, fact, claimant.profile);
    // The claimant cannot sign its own admission, nor a non-member device.
    for signer in [claimant.clone(), actor(ProfileId::new(), 40)] {
        assert!(
            f.store
                .workspace_admission_prepare(
                    &request,
                    &claimant,
                    &reference_of(&claimant),
                    &signer,
                    &Signatures,
                    &f.journal,
                    &*f.evidence
                )
                .is_err()
        );
    }
    // A different Actor profile cannot claim another Profile's request.
    assert!(f.admit(&request, &actor(ProfileId::new(), 11)).is_err());
    for altered in 0..4 {
        let mut changed = request.clone();
        match altered {
            0 => changed.effect.0[0] ^= 1,
            1 => changed.invitation.digest.0[0] ^= 1,
            2 => changed.invitation.expires_at_ms += 1,
            _ => {
                changed.invitation.target = journal::Target::Conversation(
                    koru_store_core::ids::ConversationId::from_uuid(self::uuid(f.workspace)),
                )
            }
        }
        assert!(f.admit(&changed, &claimant).is_err(), "altered {altered}");
    }
    // A signature over a different body never commits.
    let AdmissionPreparation::Sign(mut body) = f.prepare(&request, &claimant).unwrap() else {
        panic!("sign")
    };
    if let Action::Grant { role, .. } = &mut body.action {
        *role = Role::Owner;
    }
    let forged = SignedFact {
        signature: sign(&body),
        body,
    };
    // Same cut, different body: refused outright, never retried as stale.
    assert_eq!(
        f.commit(&request, &claimant, Some(&forged))
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
    assert_eq!(f.count("admission_results"), 0);
    assert_eq!(f.count("admission_outbox"), 0);
    assert!(f.store_projection().active_role(claimant.profile).is_none());
}

fn uuid(workspace: WorkspaceId) -> ::uuid::Uuid {
    workspace.as_uuid()
}

#[test]
fn inactive_fenced_and_legacy_resource_authority_refuse_new_writes() {
    // Format 2 (and 1) governance can never initialize admission.
    let mut legacy = fixture_with(false);
    assert!(
        legacy
            .store
            .initialize_workspace_admission(
                legacy.workspace,
                &legacy.journal.administrator,
                &Signatures,
                &legacy.journal
            )
            .is_err()
    );
    assert_eq!(legacy.count("admission_resource_fence"), 0);

    let mut f = fixture_with(true);
    let inactive = f
        .store
        .initialize_workspace_admission(
            f.workspace,
            &f.journal.administrator,
            &Signatures,
            &f.journal,
        )
        .unwrap();
    let owner = f.owner.clone();
    let (policy, fact) = f.issue(Mode::OneOff, &owner);
    let claimant = actor(ProfileId::new(), 11);
    let request = f.request(&policy, fact, claimant.profile);
    assert_eq!(
        f.admit(&request, &claimant).unwrap_err().code(),
        Code::Forbidden,
        "initialization grants nothing"
    );
    // A claimant is not the administrator of the resource fence.
    assert!(
        f.store
            .change_workspace_admission(
                &Change::Activate {
                    expected: inactive.clone(),
                    generation: 1,
                    transfer: f.transfer
                },
                &claimant,
                &f.journal
            )
            .is_err()
    );
    let active = f
        .store
        .change_workspace_admission(
            &Change::Activate {
                expected: inactive,
                generation: 1,
                transfer: f.transfer,
            },
            &f.journal.administrator,
            &f.journal,
        )
        .unwrap();
    f.store
        .change_workspace_admission(
            &Change::Fence {
                expected: active,
                transfer: AdmissionTransferId::new(),
            },
            &f.journal.administrator,
            &f.journal,
        )
        .unwrap();
    assert_eq!(
        f.admit(&request, &claimant).unwrap_err().code(),
        Code::Forbidden,
        "a fenced generation admits no new claim"
    );
    assert_eq!(f.count("admission_results"), 0);
}

#[test]
fn admission_rows_refuse_update_delete_replace_and_second_delivery() {
    let mut f = fixture();
    let owner = f.owner.clone();
    let (policy, fact) = f.issue(Mode::OneOff, &owner);
    let claimant = actor(ProfileId::new(), 11);
    f.admit(&f.request(&policy, fact, claimant.profile), &claimant)
        .unwrap();
    let connection = &f.repo.connection;
    connection
        .execute_batch("PRAGMA recursive_triggers=OFF")
        .unwrap();
    for sql in [
        "UPDATE admission_results SET decided_at_ms = 1",
        "DELETE FROM admission_results",
        "INSERT OR REPLACE INTO admission_results SELECT * FROM admission_results",
        "DELETE FROM admission_outbox",
        "INSERT OR REPLACE INTO admission_outbox SELECT * FROM admission_outbox",
        "UPDATE admission_outbox SET result_id = x'00'",
        "DELETE FROM admission_resource_fence",
        "INSERT OR REPLACE INTO admission_resource_fence SELECT * FROM admission_resource_fence",
        "UPDATE admission_resource_fence SET generation = 0",
        "UPDATE admission_resource_fence SET status = 'active', revision = revision + 1",
    ] {
        assert!(connection.execute_batch(sql).is_err(), "{sql}");
    }
    connection
        .execute_batch("UPDATE admission_outbox SET delivered_at_ms = 5")
        .unwrap();
    assert!(
        connection
            .execute_batch("UPDATE admission_outbox SET delivered_at_ms = 6")
            .is_err()
    );
    assert_eq!(f.count("admission_results"), 1);
    assert_eq!(f.count("admission_outbox"), 1);
}

#[test]
fn schema_eighteen_upgrade_creates_empty_admission_tables_only() {
    let mut connection = crate::db::open_in_memory().unwrap();
    let seventeen = MIGRATIONS
        .iter()
        .position(|migration| migration.to == 18)
        .unwrap();
    crate::db::migrate(
        &mut connection,
        "workspace.db",
        &MIGRATIONS[..seventeen],
        17,
    )
    .unwrap();
    crate::db::migrate(
        &mut connection,
        "workspace.db",
        &MIGRATIONS[..=seventeen],
        18,
    )
    .unwrap();
    let repo = SqliteWorkspace { connection };
    assert_eq!(repo.schema_version().unwrap(), 18);
    for table in [
        "admission_resource_fence",
        "admission_results",
        "admission_outbox",
    ] {
        let rows: i64 = repo
            .connection
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(rows, 0, "{table}");
    }
    assert!(repo.admission_fence_read().unwrap().is_none());
    // A private repository cannot plant an active fence directly.
    assert!(
        repo.connection
            .execute_batch(
                "INSERT INTO admission_resource_fence (singleton, workspace_id, genesis, generation, revision, status, transfer) VALUES (1, zeroblob(16), zeroblob(32), 1, 0, 'active', zeroblob(16))"
            )
            .is_err()
    );
}

#[test]
fn committed_probe_fails_busy_on_a_held_transaction_and_coordinator_stays_pending() {
    let mut f = fixture();
    let owner = f.owner.clone();
    let (policy, fact) = f.issue(Mode::OneOff, &owner);
    let claimant = actor(ProfileId::new(), 11);
    let request = f.request(&policy, fact, claimant.profile);
    let coordinator = f.coordinator.clone();
    f.store
        .reserve_admission(&request, &claimant, &coordinator, &f.journal)
        .unwrap();
    let workspace = f.workspace;
    let name = f.name.clone();
    let key = request.key();
    let seen = Arc::new(Mutex::new(None));
    let record = seen.clone();
    AFTER_ADMISSION_WRITES.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |tx| {
            // The real candidate result and outbox exist only in this
            // uncommitted transaction.
            let payload = result_bytes(tx, &key)?.expect("candidate row");
            let pending = WorkspaceResult::decode(&payload)?.outcome()?;
            let read = Memory(name, false).prepare_admission_reader(workspace)?;
            let error = read(&key).expect_err("must not read an uncommitted row");
            *record.lock().unwrap() = Some((pending, error));
            Err(Error::bare(Code::StorageFailed))
        }))
    });
    assert!(f.admit(&request, &claimant).is_err());
    let (pending, error) = seen.lock().unwrap().take().unwrap();
    // Busy specifically: SQLite's shared-cache table lock, not a refusal.
    assert_eq!(error.code(), Code::StorageFailed);
    assert!(
        error.message().contains("locked"),
        "expected a lock failure, got {error:?}"
    );
    assert_eq!(f.count("admission_results"), 0);
    // After the rollback nothing can be observed, so finish cannot record.
    assert!(
        f.store
            .prepare_admission_probe(f.workspace)
            .unwrap()
            .observe(&pending)
            .is_err()
    );
    assert!(
        f.store
            .finish_admission(&pending, &claimant, &coordinator, None, &f.journal)
            .is_err()
    );
    let claim = f
        .store
        .read_admission(&request, &claimant, &f.journal)
        .unwrap()
        .unwrap();
    assert!(claim.outcome.is_none(), "coordinator remains Pending");
    // Commit and retry: the probe observes the committed row and finishes.
    let outcome = f.admit(&request, &claimant).unwrap();
    assert_eq!(outcome, pending, "same clock, same decision");
    let observation = f
        .store
        .prepare_admission_probe(f.workspace)
        .unwrap()
        .observe(&outcome)
        .unwrap();
    let claim = f
        .store
        .finish_admission(
            &outcome,
            &claimant,
            &coordinator,
            Some(&observation),
            &f.journal,
        )
        .unwrap();
    assert_eq!(claim.outcome, Some(outcome.clone()));
    // Delivery is acknowledged only once the catalog holds the outcome.
    f.store
        .acknowledge_workspace_admission(&outcome, at())
        .unwrap();
    let delivered: Option<i64> = f
        .repo
        .connection
        .query_row("SELECT delivered_at_ms FROM admission_outbox", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(delivered.is_some());
    assert_eq!(f.count("admission_results"), 1, "the result is retained");
}

#[test]
fn outbox_pages_are_rebuilt_from_rows_and_acknowledgement_needs_the_catalog() {
    let mut f = fixture();
    let owner = f.owner.clone();
    let (policy, fact) = f.issue(Mode::Open, &owner);
    let mut outcomes = Vec::new();
    for device in 11..14 {
        let claimant = actor(ProfileId::new(), device);
        outcomes.push(
            f.admit(&f.request(&policy, fact, claimant.profile), &claimant)
                .unwrap(),
        );
    }
    let administrator = f.journal.administrator.clone();
    // A claimant is not an outbox administrator.
    assert!(
        f.store
            .workspace_admission_outbox(f.workspace, &owner, None, 2, &f.journal)
            .is_err()
    );
    let first = f
        .store
        .workspace_admission_outbox(f.workspace, &administrator, None, 2, &f.journal)
        .unwrap();
    let rest = f
        .store
        .workspace_admission_outbox(
            f.workspace,
            &administrator,
            Some(first[1].result_id),
            2,
            &f.journal,
        )
        .unwrap();
    assert_eq!(first.len() + rest.len(), 3);
    for outcome in first.iter().chain(&rest) {
        assert!(outcomes.contains(outcome));
    }
    assert!(
        f.store
            .workspace_admission_outbox(f.workspace, &administrator, None, 129, &f.journal)
            .is_err(),
        "bounded pages"
    );
    // No catalog record of the outcome: acknowledgement refuses.
    assert!(
        f.store
            .acknowledge_workspace_admission(&outcomes[0], at())
            .is_err()
    );
    assert_eq!(
        f.store
            .workspace_admission_outbox(f.workspace, &administrator, None, 10, &f.journal)
            .unwrap()
            .len(),
        3
    );
}

#[test]
fn removed_claimant_is_regranted_against_its_exact_closed_generation() {
    let mut f = fixture();
    let owner = f.owner.clone();
    let claimant = actor(ProfileId::new(), 11);
    let first = sign_fact(
        &f,
        &owner,
        &[],
        Action::Grant {
            target: claimant.profile,
            expected: None,
            role: Role::Viewer,
            pin: Some(claimant.binding),
        },
    );
    f.apply(&first);
    let old = Generation::Granted(first.id().unwrap());
    let remove = sign_fact(
        &f,
        &owner,
        &[first.id().unwrap()],
        Action::Remove {
            target: claimant.profile,
            expected: Expected {
                generation: old,
                predecessor: Some(first.id().unwrap()),
            },
        },
    );
    f.apply(&remove);
    let (policy, fact) = f.issue(Mode::OneOff, &owner);
    let request = f.request(&policy, fact, claimant.profile);
    let AdmissionPreparation::Sign(body) = f.prepare(&request, &claimant).unwrap() else {
        panic!("a removed member is not AlreadyMember")
    };
    let Action::Grant { expected, .. } = &body.action else {
        panic!("grant")
    };
    assert_eq!(
        *expected,
        Some(Expected {
            generation: old,
            predecessor: Some(remove.id().unwrap()),
        })
    );
    let outcome = f.admit(&request, &claimant).unwrap();
    assert_eq!(outcome.terminal, journal::Terminal::Completed);
    let Decision::Admitted { fact, generation } = f.result(&request).unwrap().decision else {
        panic!("admitted")
    };
    assert_eq!(generation, Generation::Granted(fact.id().unwrap()));
    assert_ne!(generation, old, "regrant opens a new generation");
    assert_eq!(
        f.store_projection().members[&claimant.profile].0,
        generation
    );
}

#[test]
fn cross_key_replace_cannot_displace_a_retained_result_under_either_trigger_setting() {
    for recursive in ["OFF", "ON"] {
        let mut f = fixture();
        let owner = f.owner.clone();
        let (policy, fact) = f.issue(Mode::Open, &owner);
        let claimant = actor(ProfileId::new(), 11);
        let victim = f.request(&policy, fact, claimant.profile);
        f.admit(&victim, &claimant).unwrap();
        let before = f.result(&victim).unwrap();
        let connection = &f.repo.connection;
        connection
            .execute_batch(&format!("PRAGMA recursive_triggers={recursive}"))
            .unwrap();
        // Same result_id as the victim under a DIFFERENT primary key: another
        // invitation, and another Open profile of the same invitation.
        for sql in [
            "INSERT OR REPLACE INTO admission_results SELECT target_kind, target_id, randomblob(16), slot_kind, slot_profile, claimant, policy_digest, invitation_digest, expires_at_ms, request_bytes, request_digest, terminal, resource_generation, decided_at_ms, result_id, x'00', result_digest FROM admission_results",
            "INSERT OR REPLACE INTO admission_results SELECT target_kind, target_id, invitation_id, slot_kind, randomblob(16), claimant, policy_digest, invitation_digest, expires_at_ms, request_bytes, request_digest, terminal, resource_generation, decided_at_ms, result_id, x'00', result_digest FROM admission_results",
            "INSERT OR IGNORE INTO admission_results SELECT target_kind, target_id, randomblob(16), slot_kind, slot_profile, claimant, policy_digest, invitation_digest, expires_at_ms, request_bytes, request_digest, terminal, resource_generation, decided_at_ms, result_id, x'00', result_digest FROM admission_results",
            "INSERT OR REPLACE INTO admission_outbox SELECT result_id, NULL FROM admission_outbox",
            "INSERT OR REPLACE INTO admission_fence_history SELECT generation, randomblob(16) FROM admission_fence_history",
            "UPDATE OR REPLACE admission_fence_history SET generation = generation + 1",
            "DELETE FROM admission_fence_history",
            "UPDATE OR REPLACE admission_outbox SET result_id = randomblob(32)",
        ] {
            assert!(connection.execute_batch(sql).is_err(), "{recursive}: {sql}");
        }
        assert_eq!(f.result(&victim).unwrap(), before, "{recursive}");
        assert_eq!(f.count("admission_results"), 1);
        assert_eq!(f.count("admission_outbox"), 1);
        assert_eq!(f.count("admission_fence_history"), 1);
    }
}

fn hand_off(f: &mut Fixture) -> AdmissionTransferId {
    let administrator = f.journal.administrator.clone();
    let active = f.store.admission_fence(f.workspace).unwrap().unwrap();
    let transfer = AdmissionTransferId::new();
    let fenced = f
        .store
        .change_workspace_admission(
            &Change::Fence {
                expected: active,
                transfer,
            },
            &administrator,
            &f.journal,
        )
        .unwrap();
    f.store
        .change_workspace_admission(
            &Change::Activate {
                expected: fenced,
                generation: 2,
                transfer,
            },
            &administrator,
            &f.journal,
        )
        .unwrap();
    transfer
}

#[test]
fn after_handoff_the_current_generation_closes_but_never_admits_an_old_designation() {
    for case in ["expiry", "cancel", "admission"] {
        let mut f = fixture();
        let owner = f.owner.clone();
        let (policy, fact) = f.issue(Mode::OneOff, &owner);
        let claimant = actor(ProfileId::new(), 11);
        let request = f.request(&policy, fact, claimant.profile);
        hand_off(&mut f);
        let governance = f.governance_rows();
        match case {
            "expiry" => {
                f.evidence.now.store(EXPIRES, Ordering::SeqCst);
                let closed = f.admit(&request, &claimant).unwrap();
                assert_eq!(closed.terminal, journal::Terminal::Closed);
                assert_eq!(
                    closed.authority_generation, 2,
                    "the current authority closes"
                );
                assert_eq!(reason(&f.result(&request).unwrap()), Some(Closure::Expired));
            }
            "cancel" => {
                let cancel = sign_fact(
                    &f,
                    &owner,
                    &[fact],
                    Action::Cancel {
                        invitation: policy.instance,
                    },
                );
                f.apply(&cancel);
                f.admit(&request, &claimant).unwrap();
                assert_eq!(
                    reason(&f.result(&request).unwrap()),
                    Some(Closure::Cancelled)
                );
            }
            _ => {
                // Before expiry a new admission refuses, typed and without a
                // closure: the slot is not consumed and nothing is signed.
                assert!(matches!(
                    f.prepare(&request, &claimant).unwrap(),
                    AdmissionPreparation::Deferred(Deferral::SupersededDesignation)
                ));
                assert!(matches!(
                    f.attempt(&request, &claimant).unwrap(),
                    CommitReply::Deferred(Deferral::SupersededDesignation)
                ));
                assert!(f.result(&request).is_none());
                assert_eq!(f.count("admission_outbox"), 0);
                assert!(f.store_projection().active_role(claimant.profile).is_none());
                // The slot still closes at its finite expiry.
                f.evidence.now.store(EXPIRES + 1, Ordering::SeqCst);
                f.admit(&request, &claimant).unwrap();
                assert_eq!(reason(&f.result(&request).unwrap()), Some(Closure::Expired));
            }
        }
        assert_eq!(
            f.governance_rows(),
            governance + u64::from(case == "cancel") as i64,
            "no membership under a superseded designation"
        );
    }
    // A designation this fence never activated is foreign: nothing at all.
    let mut f = fixture();
    let owner = f.owner.clone();
    let foreign = Designation {
        generation: 7,
        transfer: AdmissionTransferId::new(),
    };
    let (policy, fact) = f.issue_for(Mode::OneOff, &owner, foreign);
    let claimant = actor(ProfileId::new(), 11);
    let request = f.request(&policy, fact, claimant.profile);
    f.evidence.now.store(EXPIRES, Ordering::SeqCst);
    assert_eq!(
        f.admit(&request, &claimant).unwrap_err().code(),
        Code::Forbidden
    );
    assert!(f.result(&request).is_none());
}

/// Approves exactly the canonical bytes it was given, per record.
struct Approved {
    journal: Journal,
    coordinator: Mutex<Vec<Vec<u8>>>,
    resource: Mutex<Vec<Vec<u8>>>,
}
impl journal::Authority for Approved {
    fn verify_request(&self, request: &Request) -> Result<()> {
        self.journal.verify_request(request)
    }
    fn verify_outcome(&self, outcome: &Outcome) -> Result<()> {
        self.journal.verify_outcome(outcome)
    }
    fn verify_change(&self, change: &Change) -> Result<()> {
        if self
            .coordinator
            .lock()
            .unwrap()
            .contains(&change.canonical())
        {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn verify_resource_change(&self, change: &Change) -> Result<()> {
        if self
            .resource
            .lock()
            .unwrap()
            .contains(&change.canonical_for(journal::FenceRecord::Resource))
        {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn verify_recovery(&self, target: journal::Target, actor: &Actor) -> Result<()> {
        self.journal.verify_recovery(target, actor)
    }
    fn with_current(
        &self,
        target: journal::Target,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.journal.with_current(target, actor, effect)
    }
}

#[test]
fn a_change_verified_for_one_fence_record_refuses_on_the_other() {
    let mut f = fixture_with(true);
    let administrator = f.journal.administrator.clone();
    let inactive = f
        .store
        .initialize_workspace_admission(f.workspace, &administrator, &Signatures, &f.journal)
        .unwrap();
    // The catalog coordinator and this resource fence hold equal values, so
    // one Change value is byte-identical apart from its record domain.
    let mut coordinator = f.coordinator.clone();
    coordinator.status = journal::Status::Inactive;
    coordinator.generation = 0;
    coordinator.revision = 0;
    coordinator.transfer = None;
    assert_eq!(coordinator, inactive);
    let change = Change::Activate {
        expected: inactive,
        generation: 1,
        transfer: f.transfer,
    };
    assert_ne!(
        change.canonical(),
        change.canonical_for(journal::FenceRecord::Resource)
    );
    let approved = Approved {
        journal: Journal {
            administrator: administrator.clone(),
        },
        coordinator: Mutex::new(vec![change.canonical()]),
        resource: Mutex::new(vec![]),
    };
    assert_eq!(
        f.store
            .change_workspace_admission(&change, &administrator, &approved)
            .unwrap_err()
            .code(),
        Code::Forbidden,
        "a coordinator approval does not move the resource fence"
    );
    assert_eq!(
        f.store
            .admission_fence(f.workspace)
            .unwrap()
            .unwrap()
            .status,
        journal::Status::Inactive
    );
    approved
        .resource
        .lock()
        .unwrap()
        .push(change.canonical_for(journal::FenceRecord::Resource));
    approved.coordinator.lock().unwrap().clear();
    f.store
        .change_workspace_admission(&change, &administrator, &approved)
        .unwrap();
    // And the resource approval moves nothing on the catalog coordinator.
    let fence = Change::Fence {
        expected: f.coordinator.clone(),
        transfer: AdmissionTransferId::new(),
    };
    approved
        .resource
        .lock()
        .unwrap()
        .push(fence.canonical_for(journal::FenceRecord::Resource));
    assert!(
        f.store
            .change_admission(&fence, &administrator, &approved)
            .is_err()
    );
}

#[test]
fn authority_time_is_sampled_after_the_writer_lock_including_a_waited_one() {
    // A deadline that passes right before BEGIN IMMEDIATE closes the slot:
    // the decision time cannot be taken before the writer is held.
    let mut f = fixture();
    let owner = f.owner.clone();
    let (policy, fact) = f.issue(Mode::OneOff, &owner);
    let claimant = actor(ProfileId::new(), 11);
    let request = f.request(&policy, fact, claimant.profile);
    f.evidence.now.store(EXPIRES - 1, Ordering::SeqCst);
    let AdmissionPreparation::Sign(body) = f.prepare(&request, &claimant).unwrap() else {
        panic!("sign")
    };
    let signed = SignedFact {
        signature: sign(&body),
        body,
    };
    let clock = f.evidence.clone();
    BEFORE_ADMISSION_LOCK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            clock.now.store(EXPIRES, Ordering::SeqCst);
        }))
    });
    let governance = f.governance_rows();
    let CommitReply::Outcome(closed) = f.commit(&request, &claimant, Some(&signed)).unwrap() else {
        panic!("decided")
    };
    assert_eq!(closed.terminal, journal::Terminal::Closed);
    assert_eq!(closed.decided_at_ms, EXPIRES);
    assert_eq!(f.governance_rows(), governance);

    // Q5's linearization point across a real wait: another connection holds
    // the writer; while this commit waits on its busy timeout, the deadline
    // passes; the decision samples time only once the lock is acquired.
    let mut f = activate(fixture_on(true, true));
    assert!(f.memdb);
    let owner = f.owner.clone();
    let (policy, fact) = f.issue(Mode::OneOff, &owner);
    let request = f.request(&policy, fact, claimant.profile);
    f.evidence.now.store(EXPIRES - 1, Ordering::SeqCst);
    let AdmissionPreparation::Sign(body) = f.prepare(&request, &claimant).unwrap() else {
        panic!("sign")
    };
    let signed = SignedFact {
        signature: sign(&body),
        body,
    };
    // Another connection takes the writer right before this commit's BEGIN
    // IMMEDIATE, after every pre-transaction check. It releases only when the
    // waiting connection's busy handler has run, which proves the wait, and
    // the deadline passes during that wait. No wall-clock margin is involved.
    let name = f.name.clone();
    let clock = f.evidence.clone();
    let (release, released) = std::sync::mpsc::channel();
    *MEMDB_RELEASE.lock().unwrap() = Some(release);
    let busy_before = MEMDB_BUSY.load(Ordering::SeqCst);
    let holder: Arc<Mutex<Option<std::thread::JoinHandle<()>>>> = Arc::new(Mutex::new(None));
    let handle = holder.clone();
    BEFORE_ADMISSION_LOCK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            let writer = Memory(name, true).connect().unwrap();
            writer.execute_batch("BEGIN IMMEDIATE").unwrap();
            *handle.lock().unwrap() = Some(std::thread::spawn(move || {
                released
                    .recv_timeout(std::time::Duration::from_secs(120))
                    .expect("the commit never waited for the writer");
                clock.now.store(EXPIRES + 1, Ordering::SeqCst);
                writer.execute_batch("COMMIT").unwrap();
            }));
        }))
    });
    let governance = f.governance_rows();
    let reply = f.commit(&request, &claimant, Some(&signed)).unwrap();
    holder.lock().unwrap().take().unwrap().join().unwrap();
    assert!(
        MEMDB_BUSY.load(Ordering::SeqCst) > busy_before,
        "the commit really waited for the other writer"
    );
    let CommitReply::Outcome(closed) = reply else {
        panic!("decided: {reply:?}")
    };
    assert_eq!(closed.terminal, journal::Terminal::Closed);
    assert_eq!(closed.decided_at_ms, EXPIRES + 1);
    assert_eq!(reason(&f.result(&request).unwrap()), Some(Closure::Expired));
    assert_eq!(
        f.governance_rows(),
        governance,
        "no admission after the wait"
    );
}

#[test]
fn workspace_trashed_inside_the_writer_discards_the_signed_grant_and_writes_nothing() {
    let mut f = fixture();
    let owner = f.owner.clone();
    let (policy, fact) = f.issue(Mode::OneOff, &owner);
    let claimant = actor(ProfileId::new(), 11);
    let request = f.request(&policy, fact, claimant.profile);
    let coordinator = f.coordinator.clone();
    f.store
        .reserve_admission(&request, &claimant, &coordinator, &f.journal)
        .unwrap();
    let AdmissionPreparation::Sign(body) = f.prepare(&request, &claimant).unwrap() else {
        panic!("sign")
    };
    let signed = SignedFact {
        signature: sign(&body),
        body,
    };
    // Lands after every pre-transaction check, just before the writer.
    let catalog = f.catalog_name.clone();
    let workspace = f.workspace;
    BEFORE_ADMISSION_LOCK.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            use koru_store_core::ports::Catalog as _;
            crate::SqliteCatalog::in_named_memory(&catalog)
                .unwrap()
                .set_workspace_deleted(workspace, Some(at()), &[])
                .unwrap();
        }))
    });
    let governance = f.governance_rows();
    assert!(f.commit(&request, &claimant, Some(&signed)).is_err());
    assert_eq!(
        f.governance_rows(),
        governance,
        "the signed Grant is discarded"
    );
    assert_eq!(f.count("admission_results"), 0);
    assert_eq!(f.count("admission_outbox"), 0);
    let claim = f
        .store
        .read_admission(&request, &claimant, &f.journal)
        .unwrap()
        .unwrap();
    assert!(claim.outcome.is_none(), "the catalog claim stays Pending");
}

#[test]
fn restore_recovery_fences_a_copied_active_fence_and_keeps_its_results() {
    let mut f = fixture();
    let owner = f.owner.clone();
    let (policy, fact) = f.issue(Mode::OneOff, &owner);
    let claimant = actor(ProfileId::new(), 11);
    let request = f.request(&policy, fact, claimant.profile);
    let admitted = f.admit(&request, &claimant).unwrap();
    let before = f.store.admission_fence(f.workspace).unwrap().unwrap();
    assert_eq!(before.status, journal::Status::Active);
    let mut copy =
        SqliteWorkspace::from_connection(Memory(f.name.clone(), false).connect().unwrap()).unwrap();
    copy.admission_fence_recovery().unwrap();
    let after = copy.admission_fence_read().unwrap().unwrap();
    assert_eq!(after.status, journal::Status::Inactive);
    assert_eq!(after.generation, before.generation);
    assert_eq!(after.revision, before.revision + 1);
    // Idempotent, and results/closures/outbox are untouched.
    copy.admission_fence_recovery().unwrap();
    assert_eq!(copy.admission_fence_read().unwrap().unwrap(), after);
    assert_eq!(f.count("admission_results"), 1);
    assert_eq!(f.count("admission_outbox"), 1);
    // The copied generation can never resume: reactivation needs a higher
    // one, and a new admission refuses until that explicit transition.
    let (second, second_fact) = f.issue(Mode::OneOff, &owner);
    let other = actor(ProfileId::new(), 12);
    let next = f.request(&second, second_fact, other.profile);
    assert_eq!(f.admit(&next, &other).unwrap_err().code(), Code::Forbidden);
    let administrator = f.journal.administrator.clone();
    assert!(
        f.store
            .change_workspace_admission(
                &Change::Activate {
                    expected: after.clone(),
                    generation: after.generation,
                    transfer: f.transfer,
                },
                &administrator,
                &f.journal
            )
            .is_err()
    );
    // Exact replay of the retained result is still available.
    let AdmissionPreparation::Replay(replayed) = f.prepare(&request, &claimant).unwrap() else {
        panic!("replay")
    };
    assert_eq!(replayed, admitted);
}

#[test]
fn bundle_import_cannot_carry_governance_a_fence_or_a_genesis() {
    use koru_store_core::bundle::*;
    let mut f = fixture();
    let receipt = super::super::collaboration::activation(&f.repo.connection)
        .unwrap()
        .unwrap();
    let state =
        koru_store_core::recovery::open_document(&f.repo, receipt.genesis.body.governance).unwrap();
    let koru_store_core::ports::Opened::Normal(live) = state else {
        panic!("governance")
    };
    let governance = live.export_snapshot().unwrap();
    let manifest = koru_store_core::Manifest::create(f.workspace, "W", at())
        .unwrap()
        .export_snapshot()
        .unwrap();
    let manifest_id = DocumentId::new();
    let bundle = Bundle {
        manifest: BundleManifest {
            format_version: koru_store_core::version::BUNDLE_FORMAT_VERSION,
            workspace: f.workspace,
            name: "W".into(),
            created_at: at(),
            exported_at: at(),
            lineage: Vec::new(),
            documents: vec![
                BundleDocument {
                    id: manifest_id,
                    kind: DocumentKind::Manifest,
                    checksum: koru_store_core::lifecycle::checksum(&manifest),
                },
                BundleDocument {
                    id: receipt.genesis.body.governance,
                    kind: DocumentKind::Governance,
                    checksum: koru_store_core::lifecycle::checksum(&governance),
                },
            ],
            history_versions: Vec::new(),
            history_entries: Vec::new(),
            blobs: Vec::new(),
        },
        snapshots: vec![
            (manifest_id, manifest),
            (receipt.genesis.body.governance, governance),
        ],
        history_snapshots: Vec::new(),
        blobs: Vec::new(),
    };
    assert_eq!(bundle.validate().unwrap_err().code(), Code::Forbidden);
    let owner = f.store.workspaces().unwrap()[0].owner;
    for mode in [ImportMode::Restore, ImportMode::Duplicate] {
        let fence_rows = f.count("admission_resource_fence");
        assert_eq!(
            f.store
                .import_workspace(&bundle, mode, owner, at())
                .unwrap_err()
                .code(),
            Code::Forbidden,
            "{mode:?}"
        );
        assert_eq!(f.count("admission_resource_fence"), fence_rows);
    }
    // The bundle format has no field for admission rows at all: export never
    // writes the fence, genesis receipt, results or outbox.
    let encoded = serde_json::to_string(&bundle.manifest).unwrap();
    assert!(!encoded.contains("admission"));
}

/// Would accept any outcome; a Workspace result must still be observed.
struct Permissive(Journal);
impl journal::Authority for Permissive {
    fn verify_request(&self, request: &Request) -> Result<()> {
        self.0.verify_request(request)
    }
    fn verify_outcome(&self, _: &Outcome) -> Result<()> {
        Ok(())
    }
    fn verify_change(&self, change: &Change) -> Result<()> {
        self.0.verify_change(change)
    }
    fn with_current(
        &self,
        target: journal::Target,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.0.with_current(target, actor, effect)
    }
    fn verify_recovery(&self, target: journal::Target, actor: &Actor) -> Result<()> {
        self.0.verify_recovery(target, actor)
    }
}

#[test]
fn a_workspace_outcome_without_an_observation_refuses_even_for_a_permissive_host() {
    let mut f = fixture();
    let owner = f.owner.clone();
    let (policy, fact) = f.issue(Mode::OneOff, &owner);
    let claimant = actor(ProfileId::new(), 11);
    let request = f.request(&policy, fact, claimant.profile);
    let coordinator = f.coordinator.clone();
    f.store
        .reserve_admission(&request, &claimant, &coordinator, &f.journal)
        .unwrap();
    let outcome = f.admit(&request, &claimant).unwrap();
    let permissive = Permissive(Journal {
        administrator: f.journal.administrator.clone(),
    });
    assert!(
        f.store
            .finish_admission(&outcome, &claimant, &coordinator, None, &permissive)
            .is_err()
    );
    let administrator = f.journal.administrator.clone();
    assert!(
        f.store
            .recover_admission(&outcome, &administrator, &coordinator, None, &permissive)
            .is_err()
    );
    assert!(
        f.store
            .read_admission(&request, &claimant, &f.journal)
            .unwrap()
            .unwrap()
            .outcome
            .is_none()
    );
}

/// W3: the redeeming Grant pins the claimant's own binding and carries its
/// reference into governance; any other reference refuses before anything is
/// signed or written, and the place the network slice's endpoint check goes
/// answers for the reference's own endpoint only.
#[test]
fn the_redeeming_grant_pins_the_claimants_reference_and_refuses_any_other() {
    use koru_store_core::profile_units::binding::{EdgeReference, GrantKind};
    let mut f = fixture();
    let owner = f.owner.clone();
    let (policy, fact) = f.issue(Mode::OneOff, &owner);
    let claimant = actor(ProfileId::new(), 11);
    let request = f.request(&policy, fact, claimant.profile);
    let prepare = |f: &mut Fixture, claimant: &Actor, reference: &BindingReference| {
        f.store.workspace_admission_prepare(
            &request,
            claimant,
            reference,
            &owner,
            &Signatures,
            &f.journal,
            &*f.evidence,
        )
    };
    // The claimant's other device's reference is not this claim's.
    assert!(prepare(&mut f, &claimant, &reference(claimant.profile, 12)).is_err());
    // A linked device's chain cannot be pinned.
    let linked = BindingReference::device_chain(
        claimant.profile,
        reference(claimant.profile, 13).actor(),
        reference(claimant.profile, 11).actor(),
        vec![EdgeReference {
            forward_kind: GrantKind::Profile,
            reverse_kind: GrantKind::Profile,
            relationship: [1; 16],
            forward_grant: [2; 16],
            reverse_grant: [3; 16],
        }],
    )
    .unwrap();
    let chained = Actor {
        binding: linked.id().unwrap(),
        device: [13; 16],
        ..claimant.clone()
    };
    let refusal = prepare(&mut f, &chained, &linked).unwrap_err();
    assert!(
        refusal
            .to_string()
            .contains(&PinError::LinkedDevice.to_string())
    );
    // A commit with a mismatched reference refuses too, writing nothing.
    let AdmissionPreparation::Sign(body) = f.prepare(&request, &claimant).unwrap() else {
        panic!("sign")
    };
    let signed = SignedFact {
        signature: sign(&body),
        body,
    };
    let coordinator = f.coordinator.clone();
    let governance = f.governance_rows();
    assert!(
        f.store
            .workspace_admission_commit(
                &request,
                &claimant,
                &reference(claimant.profile, 12),
                &coordinator,
                Some(&signed),
                at(),
                &Signatures,
                &f.journal,
                &f.host,
            )
            .is_err()
    );
    assert_eq!(f.governance_rows(), governance);
    assert_eq!(f.count("admission_results"), 0);
    // The real claim: pinned, and the unit carries the reference.
    f.admit(&request, &claimant).unwrap();
    let projection = f.store_projection();
    assert_eq!(projection.pin(claimant.profile), Some(claimant.binding));
    let Decision::Admitted { fact, .. } = f.result(&request).unwrap().decision else {
        panic!("admitted")
    };
    assert_eq!(fact.body.action.pin(), Some(claimant.binding));
    let mine = reference_of(&claimant);
    assert!(koru_store_core::service::check_claimant_endpoint(&mine, &[11; 32]).is_ok());
    assert!(koru_store_core::service::check_claimant_endpoint(&mine, &[12; 32]).is_err());
}

/// A regrant by invitation names what its own basis check reads — the closed
/// generation and the removal that closed it — even when more than
/// `MAX_DEPENDENCIES` applied heads with smaller ids sort before them. An
/// Admin's sixty-five applied concurrent Grants, each ground to an id below
/// the removal's, must not make the claimant's readmission refuse at its basis.
#[test]
fn a_regrant_by_invitation_names_its_expected_facts_past_the_dependency_bound() {
    let mut f = fixture();
    let owner = f.owner.clone();
    let admin = actor(ProfileId::new(), 33);
    let claimant = actor(ProfileId::new(), 11);
    let grant = |target: &Actor, role: Role, expected: Option<Expected>| Action::Grant {
        target: target.profile,
        expected,
        role,
        pin: Some(target.binding),
    };
    let order = f.store_projection().order;
    let promote = sign_fact(&f, &owner, &order, grant(&admin, Role::Admin, None));
    f.apply(&promote);
    let a = promote.id().unwrap();
    let order = f.store_projection().order;
    let first = sign_fact(&f, &owner, &order, grant(&claimant, Role::Viewer, None));
    f.apply(&first);
    let g1 = first.id().unwrap();
    let (policy, fact) = f.issue(Mode::OneOff, &owner);
    // The removal, with the greatest id among the dependency sets it could
    // name, so the Admin's Grants below can be ground beneath it.
    let removal = |deps: &[FactId]| {
        sign_fact(
            &f,
            &owner,
            deps,
            Action::Remove {
                target: claimant.profile,
                expected: Expected {
                    generation: Generation::Granted(g1),
                    predecessor: Some(g1),
                },
            },
        )
    };
    let remove = [vec![g1], vec![g1, a], vec![g1, fact], vec![g1, a, fact]]
        .iter()
        .map(|deps| removal(deps))
        .max_by_key(|candidate| candidate.id().unwrap())
        .unwrap();
    let r = remove.id().unwrap();
    f.apply(&remove);
    // Sixty-five applied, concurrent Admin Grants, each with an id below r.
    let mut admitted = 0;
    while admitted <= MAX_DEPENDENCIES {
        let viewer = actor(ProfileId::new(), 3);
        let candidate = sign_fact(&f, &admin, &[a], grant(&viewer, Role::Viewer, None));
        if candidate.id().unwrap() < r {
            f.apply(&candidate);
            admitted += 1;
        }
    }
    let request = f.request(&policy, fact, claimant.profile);
    let AdmissionPreparation::Sign(body) = f.prepare(&request, &claimant).unwrap() else {
        panic!("a removed member is not AlreadyMember")
    };
    assert!(body.dependencies.len() <= MAX_DEPENDENCIES);
    assert!(body.dependencies.contains(&r) && body.dependencies.contains(&g1));
    let outcome = f.admit(&request, &claimant).unwrap();
    assert_eq!(outcome.terminal, journal::Terminal::Completed);
    let projection = f.store_projection();
    assert_eq!(projection.active_role(claimant.profile), Some(Role::Editor));
}
