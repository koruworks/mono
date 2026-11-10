// SPDX-License-Identifier: MPL-2.0

//! Real named-memory SQLite and the real Store service. Signatures, the
//! current-evidence fence and the clock are deliberate fakes; the seat/result
//! repository is the production one.
use super::*;
use koru_store_core::admission::workspace::*;
use koru_store_core::admission::{self as journal, Change, Invitation, Mode, Outcome, Request};
use koru_store_core::collaboration::*;
use koru_store_core::ids::{AdmissionInvitationId, AdmissionTransferId};
use koru_store_core::service::{AdmissionPreparation, Backend, Store};
use koru_store_core::{Locale, ProfileId, WorkspaceId};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};

struct Memory(koru_sqlite::MemoryName);
impl Backend for Memory {
    type Workspace = SqliteWorkspace;
    type Blobs = crate::blobs::SqliteBlobs;
    fn open_workspace(&self, _: WorkspaceId) -> Result<SqliteWorkspace> {
        SqliteWorkspace::in_named_memory(&self.0)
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
    fn prepare_admission_probe(&self, id: WorkspaceId) -> Result<OutcomeProbe> {
        // Deliberately the dirty-read memory opener: the probe must switch
        // its own connection to committed isolation.
        let connection = koru_sqlite::open_memory(&self.0).map_err(sql_failed)?;
        Ok(OutcomeProbe::new(
            id,
            Box::new(move |key| SqliteWorkspace::probe_admission_result(connection, key)),
        ))
    }
}

fn signature(bytes: &[u8]) -> Vec<u8> {
    blake3::hash(bytes).as_bytes().repeat(2)
}
struct Signatures;
impl Authority for Signatures {
    fn verify_history(&self, _: WorkspaceId, _: &Actor, bytes: &[u8], sig: &[u8]) -> Result<()> {
        if signature(bytes) == sig {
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
fn actor(profile: ProfileId, device: u8) -> Actor {
    Actor {
        profile,
        device: [device; 16],
        binding: BindingEvidenceId([device; 32]),
    }
}
const EXPIRES: i64 = 10_000;

struct Fixture {
    name: koru_sqlite::MemoryName,
    repo: SqliteWorkspace,
    store: Store<crate::SqliteCatalog, Memory>,
    workspace: WorkspaceId,
    genesis: SignedGenesis,
    owner: Actor,
    custodian: Actor,
    journal: Journal,
    evidence: Evidence,
    transfer: AdmissionTransferId,
}

fn fixture_with(invitations: bool) -> Fixture {
    let name = koru_sqlite::MemoryName::fresh("workspace-admission");
    let repo = SqliteWorkspace::in_named_memory(&name).unwrap();
    let mut store = Store::open(
        crate::SqliteCatalog::in_memory().unwrap(),
        Memory(name.clone()),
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
        prep.enable_invitations();
    }
    let body = prep.signing_body().unwrap();
    let genesis = SignedGenesis {
        signature: signature(&SignedGenesis::signing_bytes(&body).unwrap()),
        body,
    };
    let sealed = prep.stage(genesis.clone(), &Signatures, at()).unwrap();
    store
        .commit_sealed_activation(&sealed, &Signatures)
        .unwrap();
    Fixture {
        name,
        repo,
        store,
        workspace,
        genesis,
        owner,
        custodian: actor(ProfileId::new(), 7),
        journal: Journal {
            administrator: actor(ProfileId::new(), 9),
        },
        evidence: Evidence {
            now: AtomicI64::new(EXPIRES - 5_000),
            revoked: Mutex::new(vec![]),
            held: AtomicBool::new(false),
            batches: AtomicI64::new(0),
        },
        transfer: AdmissionTransferId::new(),
    }
}

fn fixture() -> Fixture {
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
        signature: signature(&SignedFact::signing_bytes(&body).unwrap()),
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
        self.store
            .apply_governance_fact(fact, &Signatures, at())
            .unwrap();
    }
    fn issue(&mut self, mode: Mode, issuer: &Actor) -> (InvitationPolicy, FactId) {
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
            redeemer: Designation {
                generation: 1,
                transfer: self.transfer,
            },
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
        self.store.workspace_admission_prepare(
            request,
            claimant,
            &owner,
            &Signatures,
            &self.journal,
            &self.evidence,
        )
    }
    fn commit(
        &mut self,
        request: &Request,
        claimant: &Actor,
        signed: Option<&SignedFact>,
    ) -> Result<Outcome> {
        let custodian = self.custodian.clone();
        self.store.workspace_admission_commit(
            request,
            claimant,
            &custodian,
            signed,
            at(),
            &Signatures,
            &self.journal,
            &self.evidence,
        )
    }
    /// The adapter's prepare/sign/commit loop with a fake signer.
    fn admit(&mut self, request: &Request, claimant: &Actor) -> Result<Outcome> {
        for _ in 0..3 {
            let signed = match self.prepare(request, claimant)? {
                AdmissionPreparation::Replay(outcome) => return Ok(outcome),
                AdmissionPreparation::Close => None,
                AdmissionPreparation::Sign(body) => Some(SignedFact {
                    signature: signature(&SignedFact::signing_bytes(&body).unwrap()),
                    body,
                }),
            };
            match self.commit(request, claimant, signed.as_ref()) {
                Err(error) if error.code() == Code::IdempotencyConflict => continue,
                other => return other,
            }
        }
        Err(Error::bare(Code::IdempotencyConflict))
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
        signature: signature(&SignedFact::signing_bytes(&body).unwrap()),
        body,
    };
    // Signing delay crosses the deadline: the signed candidate cannot commit.
    f.evidence.now.store(EXPIRES, Ordering::SeqCst);
    assert_eq!(
        f.commit(&request, &claimant, Some(&signed))
            .unwrap_err()
            .code(),
        Code::IdempotencyConflict
    );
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
    let late = std::sync::Arc::new(AtomicI64::new(0));
    let clock = late.clone();
    AFTER_ADMISSION_WRITES.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_| {
            clock.store(1, Ordering::SeqCst);
            Ok(())
        }))
    });
    let outcome = f.admit(&request, &claimant).unwrap();
    assert_eq!(late.load(Ordering::SeqCst), 1);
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
            },
        );
        f.apply(&direct);
        let signed = SignedFact {
            signature: signature(&SignedFact::signing_bytes(&body).unwrap()),
            body,
        };
        assert_eq!(
            f.commit(&request, &claimant, Some(&signed))
                .unwrap_err()
                .code(),
            Code::IdempotencyConflict,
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
fn issuer_standing_and_device_revocation_refuse_without_any_closure() {
    let mut f = fixture();
    let owner = f.owner.clone();
    // A second Owner issues; the first demotes and later re-promotes it.
    let issuer_profile = ProfileId::new();
    let issuer = actor(issuer_profile, 31);
    let grant = sign_fact(
        &f,
        &owner,
        &[],
        Action::Grant {
            target: issuer_profile,
            expected: None,
            role: Role::Owner,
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
            role: Role::Owner,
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
                    &signer,
                    &Signatures,
                    &f.journal,
                    &f.evidence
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
        signature: signature(&SignedFact::signing_bytes(&body).unwrap()),
        body,
    };
    assert!(f.commit(&request, &claimant, Some(&forged)).is_err());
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
fn schema_seventeen_upgrade_creates_empty_admission_tables_only() {
    let mut connection = crate::db::open_in_memory().unwrap();
    let sixteen = MIGRATIONS
        .iter()
        .position(|migration| migration.to == 17)
        .unwrap();
    crate::db::migrate(&mut connection, "workspace.db", &MIGRATIONS[..sixteen], 16).unwrap();
    let repo = SqliteWorkspace::from_connection(connection).unwrap();
    assert_eq!(repo.schema_version().unwrap(), 17);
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
    let target = request.invitation.target;
    let administrator = f.journal.administrator.clone();
    let coordinator = f
        .store
        .initialize_admission(target, &administrator, &f.journal)
        .unwrap();
    let coordinator = f
        .store
        .change_admission(
            &Change::Activate {
                expected: coordinator,
                generation: 1,
                transfer: AdmissionTransferId::new(),
            },
            &administrator,
            &f.journal,
        )
        .unwrap();
    f.store
        .reserve_admission(&request, &claimant, &coordinator, &f.journal)
        .unwrap();
    let workspace = f.workspace;
    let name = f.name.clone();
    let candidate = request.clone();
    let observed = std::sync::Arc::new(Mutex::new(None));
    let probe_result = observed.clone();
    AFTER_ADMISSION_WRITES.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move |_| {
            // The result/outbox candidate exists only in this uncommitted tx.
            let probe = Memory(name).prepare_admission_probe(workspace).unwrap();
            let fake = Outcome {
                request: candidate,
                terminal: journal::Terminal::Completed,
                authority_generation: 1,
                decided_at_ms: 1,
                result_id: journal::Digest([0; 32]),
                result_digest: journal::Digest([0; 32]),
            };
            *probe_result.lock().unwrap() = Some(probe.observe(&fake).is_err());
            Err(Error::bare(Code::StorageFailed))
        }))
    });
    assert!(f.admit(&request, &claimant).is_err());
    assert_eq!(*observed.lock().unwrap(), Some(true), "probe fails busy");
    assert_eq!(f.count("admission_results"), 0);
    // No observation exists, so finalization cannot record anything.
    let claim = f
        .store
        .read_admission(&request, &claimant, &f.journal)
        .unwrap()
        .unwrap();
    assert!(claim.outcome.is_none(), "coordinator remains Pending");
    // Commit and retry: the probe observes the committed row and finishes.
    let outcome = f.admit(&request, &claimant).unwrap();
    let observation = Memory(f.name.clone())
        .prepare_admission_probe(f.workspace)
        .unwrap()
        .observe(&outcome)
        .unwrap();
    assert!(
        f.store
            .finish_admission(&outcome, &claimant, &coordinator, None, &f.journal)
            .is_err(),
        "an unobserved outcome refuses"
    );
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
