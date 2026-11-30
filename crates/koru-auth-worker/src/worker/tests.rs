// SPDX-License-Identifier: MPL-2.0

//! The worker over the real repository in memory: what opens at start, what
//! a commit shows and when, and what a failure closes.
//!
//! Member `n` signs with key seed `n` (`koru_auth_core`'s fixtures). Member
//! 1 is the Owner of every workspace here.

use std::cell::Cell;

use koru_auth_core::governance::fixtures::{fact, genesis, grant, member, profile, reference};
use koru_auth_core::governance::pins::PinError;
use koru_auth_core::governance::{Action, Expected, FactId, Generation, Role, SignedFact};
use koru_auth_core::repository::{Accepted, CommandOutcome, ScopeEntry};
use koru_auth_sqlite::{MemoryName, Repository};

use super::*;

fn incarnation(n: u8) -> Incarnation {
    Incarnation::from_bytes([n; 16])
}

fn owner() -> Batch {
    Batch {
        references: vec![reference(1)],
        facts: vec![],
    }
}

fn facts(facts: &[&SignedFact]) -> Batch {
    Batch {
        references: vec![],
        facts: facts.iter().map(|fact| (*fact).clone()).collect(),
    }
}

/// The Owner admits member `n` as `role`: the Grant and the reference it
/// pins, which must arrive together.
fn admission(g: &SignedGenesis, n: u128, role: Role) -> (SignedFact, Batch) {
    let admit = fact(g, 1, Generation::Initial, &[], grant(n, role));
    let batch = Batch {
        references: vec![reference(n)],
        facts: vec![admit.clone()],
    };
    (admit, batch)
}

fn removal(g: &SignedGenesis, n: u128, admitted: FactId) -> SignedFact {
    fact(
        g,
        1,
        Generation::Initial,
        &[admitted],
        Action::Remove {
            target: profile(n),
            expected: Expected {
                generation: Generation::Granted(admitted),
                predecessor: Some(admitted),
            },
        },
    )
}

/// A worker holding workspace 10, shared and active, with only its Owner.
fn shared() -> (AuthWorker<Repository>, SignedGenesis, ScopeKey) {
    let mut worker =
        AuthWorker::start(Repository::open_in_memory().unwrap(), incarnation(1)).unwrap();
    let g = genesis(10);
    let key = ScopeKey::of(&g).unwrap();
    worker.install(&g, &owner(), ScopeState::Active).unwrap();
    (worker, g, key)
}

fn view<R: FactRepository>(worker: &AuthWorker<R>, key: &ScopeKey) -> Arc<View> {
    worker.slot(key).unwrap().view().unwrap().clone()
}

fn member_of(role: Role, n: u128, revision: u64) -> Standing {
    Standing::Member {
        role,
        binding: reference(n).id().unwrap(),
        revision,
    }
}

#[test]
fn a_new_worker_holds_nothing() {
    let worker = AuthWorker::start(Repository::open_in_memory().unwrap(), incarnation(1)).unwrap();
    let key = ScopeKey::of(&genesis(10)).unwrap();
    assert!(worker.slot(&key).is_none());
    assert_eq!(worker.standing(&key, profile(1)), Standing::Unknown);
    assert!(worker.live(key.workspace).is_none());
}

#[test]
fn an_installed_governance_opens_with_its_owner() {
    let (worker, _, key) = shared();
    let view = view(&worker, &key);
    assert_eq!(view.incarnation, incarnation(1));
    assert_eq!((view.revision, view.state), (0, ScopeState::Active));
    assert_eq!(view.projection.owner(), profile(1));
    assert_eq!(
        worker.standing(&key, profile(1)),
        member_of(Role::Owner, 1, 0)
    );
    assert_eq!(
        worker.standing(&key, profile(2)),
        Standing::NotMember { revision: 0 }
    );
    assert_eq!(worker.live(key.workspace).map(|(key, _)| *key), Some(key));
}

#[test]
fn a_genesis_that_does_not_verify_is_never_stored() {
    let mut worker =
        AuthWorker::start(Repository::open_in_memory().unwrap(), incarnation(1)).unwrap();
    let mut forged = genesis(10);
    forged.signature[0] ^= 1;
    let key = ScopeKey::of(&forged).unwrap();
    assert_eq!(
        worker
            .install(&forged, &owner(), ScopeState::Active)
            .unwrap_err(),
        Refusal::Invalid(SetError::Governance(GovernanceError::Pin(
            PinError::Signature
        )))
    );
    // Nor is one whose Owner reference did not come with it.
    assert!(matches!(
        worker.install(&genesis(10), &Batch::default(), ScopeState::Active),
        Err(Refusal::Invalid(_))
    ));
    assert!(worker.slot(&key).is_none());
    assert!(worker.repository.scopes().unwrap().is_empty());
}

#[test]
fn a_committed_batch_replaces_the_view_at_the_next_revision() {
    let (mut worker, g, key) = shared();
    let before = view(&worker, &key);
    let (_, batch) = admission(&g, 2, Role::Editor);
    let committed = worker.accept(&key, &batch, None).unwrap();
    assert!(committed.advanced);
    assert_eq!(committed.view.revision, 1);
    assert!(Arc::ptr_eq(&committed.view, &view(&worker, &key)));
    assert_eq!(
        worker.standing(&key, profile(2)),
        member_of(Role::Editor, 2, 1)
    );
    // The view from before is what it was: a holder of it sees no change.
    assert_eq!(before.revision, 0);
    assert_eq!(
        before.standing(profile(2)),
        Standing::NotMember { revision: 0 }
    );
}

#[test]
fn a_removal_ends_standing_once_it_is_committed() {
    let (mut worker, g, key) = shared();
    let (admit, batch) = admission(&g, 2, Role::Editor);
    worker.accept(&key, &batch, None).unwrap();
    let remove = removal(&g, 2, admit.id().unwrap());
    worker.accept(&key, &facts(&[&remove]), None).unwrap();
    assert_eq!(
        worker.standing(&key, profile(2)),
        Standing::NotMember { revision: 2 }
    );
    assert_eq!(
        worker.standing(&key, profile(1)),
        member_of(Role::Owner, 1, 2)
    );
}

#[test]
fn a_repeat_changes_nothing_and_returns_the_same_view() {
    let (mut worker, g, key) = shared();
    let (_, batch) = admission(&g, 2, Role::Editor);
    let first = worker.accept(&key, &batch, None).unwrap();
    let again = worker.accept(&key, &batch, None).unwrap();
    assert!(!again.advanced);
    assert!(Arc::ptr_eq(&first.view, &again.view));
    // Installing what is already open is the same repeat.
    let installed = worker.install(&g, &owner(), ScopeState::Active).unwrap();
    assert!(!installed.advanced);
    assert!(Arc::ptr_eq(&first.view, &installed.view));
}

#[test]
fn a_candidate_that_does_not_verify_is_not_written_and_the_view_stands() {
    let (mut worker, g, key) = shared();
    let before = view(&worker, &key);
    // A forged signature.
    let (mut forged, mut batch) = admission(&g, 2, Role::Editor);
    forged.signature[0] ^= 1;
    batch.facts = vec![forged];
    assert_eq!(
        worker.accept(&key, &batch, None).unwrap_err(),
        Refusal::Invalid(SetError::Governance(GovernanceError::Pin(
            PinError::Signature
        )))
    );
    // A Grant without the reference it pins.
    let (admit, _) = admission(&g, 2, Role::Editor);
    assert!(matches!(
        worker.accept(&key, &facts(&[&admit]), None),
        Err(Refusal::Invalid(_))
    ));
    // A fact whose dependency is neither held nor in the batch.
    let name = fact(
        &g,
        2,
        Generation::Granted(admit.id().unwrap()),
        &[admit.id().unwrap()],
        member("Ana"),
    );
    assert!(matches!(
        worker.accept(&key, &facts(&[&name]), None),
        Err(Refusal::Invalid(_))
    ));
    assert!(Arc::ptr_eq(&before, &view(&worker, &key)));
    let stored = worker.repository.history(&key).unwrap().unwrap();
    assert_eq!((stored.revision, stored.facts.len()), (0, 0));
}

#[test]
fn a_held_id_with_other_bytes_is_a_conflict() {
    let (mut worker, g, key) = shared();
    let (admit, batch) = admission(&g, 2, Role::Editor);
    worker.accept(&key, &batch, None).unwrap();
    let mut resigned = admit;
    resigned.signature = vec![7; 64];
    assert_eq!(
        worker.accept(&key, &facts(&[&resigned]), None).unwrap_err(),
        Refusal::Conflict
    );
    assert_eq!(view(&worker, &key).revision, 1);
}

#[test]
fn a_restart_reopens_what_was_committed_as_a_new_incarnation() {
    let name = MemoryName::fresh("auth-worker-restart");
    let _keeper = Repository::open_memory(&name).unwrap();
    let g = genesis(10);
    let key = ScopeKey::of(&g).unwrap();
    {
        let mut worker =
            AuthWorker::start(Repository::open_memory(&name).unwrap(), incarnation(1)).unwrap();
        worker.install(&g, &owner(), ScopeState::Active).unwrap();
        let (_, batch) = admission(&g, 2, Role::Viewer);
        worker.accept(&key, &batch, None).unwrap();
    }
    let worker =
        AuthWorker::start(Repository::open_memory(&name).unwrap(), incarnation(2)).unwrap();
    let view = view(&worker, &key);
    assert_eq!(view.incarnation, incarnation(2));
    assert_eq!(view.revision, 1);
    assert_eq!(
        worker.standing(&key, profile(2)),
        member_of(Role::Viewer, 2, 1)
    );
}

#[test]
fn a_pending_governance_answers_no_standing_until_it_is_finalized() {
    let mut worker =
        AuthWorker::start(Repository::open_in_memory().unwrap(), incarnation(1)).unwrap();
    let g = genesis(10);
    let key = ScopeKey::of(&g).unwrap();
    worker.install(&g, &owner(), ScopeState::Pending).unwrap();
    assert_eq!(worker.standing(&key, profile(1)), Standing::Unavailable);
    worker.set_state(&key, ScopeState::Active).unwrap();
    assert_eq!(
        worker.standing(&key, profile(1)),
        member_of(Role::Owner, 1, 1)
    );
}

#[test]
fn a_retired_governance_keeps_its_rows_and_answers_nothing() {
    let name = MemoryName::fresh("auth-worker-retired");
    let _keeper = Repository::open_memory(&name).unwrap();
    let g = genesis(10);
    let key = ScopeKey::of(&g).unwrap();
    let mut worker =
        AuthWorker::start(Repository::open_memory(&name).unwrap(), incarnation(1)).unwrap();
    worker.install(&g, &owner(), ScopeState::Active).unwrap();
    worker.set_state(&key, ScopeState::Retired).unwrap();
    let (_, batch) = admission(&g, 2, Role::Editor);
    for worker in [
        &mut worker,
        &mut AuthWorker::start(Repository::open_memory(&name).unwrap(), incarnation(2)).unwrap(),
    ] {
        assert!(matches!(worker.slot(&key), Some(Slot::Retired)));
        assert_eq!(worker.standing(&key, profile(1)), Standing::Unknown);
        assert!(worker.live(key.workspace).is_none());
        assert_eq!(
            worker.accept(&key, &batch, None).unwrap_err(),
            Refusal::Retired
        );
        assert_eq!(
            worker
                .install(&g, &owner(), ScopeState::Active)
                .unwrap_err(),
            Refusal::Retired
        );
        assert!(worker.repository.history(&key).unwrap().is_some());
    }
}

#[test]
fn a_command_is_stored_with_its_batch_and_a_refusal_alone() {
    let (mut worker, g, key) = shared();
    let (_, batch) = admission(&g, 2, Role::Editor);
    let accepted = NewCommand {
        retry: [1; 16],
        request: [1; 32],
        outcome: CommandOutcome::Accepted,
        detail: None,
    };
    worker.accept(&key, &batch, Some(&accepted)).unwrap();
    let record = worker.command(&key, [1; 16]).unwrap().unwrap();
    assert_eq!(
        (record.outcome, record.revision),
        (CommandOutcome::Accepted, 1)
    );
    let refused = NewCommand {
        retry: [2; 16],
        request: [2; 32],
        outcome: CommandOutcome::Refused,
        detail: Some("last_owner".into()),
    };
    worker.refuse(&key, &refused).unwrap();
    let record = worker.command(&key, [2; 16]).unwrap().unwrap();
    assert_eq!(record.detail.as_deref(), Some("last_owner"));
    assert_eq!(view(&worker, &key).revision, 1);
    // The same retry id carrying another request is refused, and the view
    // stands.
    let other = NewCommand {
        request: [9; 32],
        ..accepted
    };
    assert_eq!(
        worker.accept(&key, &batch, Some(&other)).unwrap_err(),
        Refusal::Conflict
    );
    assert_eq!(worker.command(&key, [3; 16]), Ok(None));
    assert_eq!(
        worker.command(&ScopeKey::of(&genesis(20)).unwrap(), [1; 16]),
        Err(Refusal::Unknown)
    );
}

#[test]
fn stored_rows_that_do_not_verify_close_that_workspace_only() {
    let name = MemoryName::fresh("auth-worker-unverified");
    let mut repository = Repository::open_memory(&name).unwrap();
    let (good, bad) = (genesis(10), genesis(20));
    repository
        .install(&good, &owner(), ScopeState::Active)
        .unwrap();
    // The repository stores what it is given: a fact with a forged
    // signature, as a damaged or tampered file would hold.
    let mut forged = fact(&bad, 1, Generation::Initial, &[], member("Ada"));
    forged.signature[0] ^= 1;
    repository
        .install(
            &bad,
            &Batch {
                references: vec![reference(1)],
                facts: vec![forged],
            },
            ScopeState::Active,
        )
        .unwrap();
    let mut worker = AuthWorker::start(repository, incarnation(1)).unwrap();
    let (good, bad) = (ScopeKey::of(&good).unwrap(), ScopeKey::of(&bad).unwrap());
    assert!(matches!(worker.slot(&good), Some(Slot::Open(_))));
    let closed = Closed::Unverified(SetError::Governance(GovernanceError::Pin(
        PinError::Signature,
    )));
    assert!(matches!(worker.slot(&bad), Some(Slot::Closed(c)) if *c == closed));
    assert_eq!(
        worker.standing(&bad, profile(1)),
        Standing::RecoveryRequired
    );
    assert_eq!(
        worker.accept(&bad, &Batch::default(), None).unwrap_err(),
        Refusal::Closed(closed)
    );
    // It is still the workspace's live governance: closed, not absent.
    assert_eq!(worker.live(bad.workspace).map(|(key, _)| *key), Some(bad));
}

/// The real repository, with a write or a read that can be made to fail.
struct Faulty {
    inner: Repository,
    /// Fail the next write: `Some(true)` after it was stored, `Some(false)`
    /// before.
    fail_write: Cell<Option<bool>>,
    damaged: Cell<bool>,
}

impl Faulty {
    fn new(inner: Repository) -> Self {
        Self {
            inner,
            fail_write: Cell::new(None),
            damaged: Cell::new(false),
        }
    }
}

fn storage() -> RepositoryError {
    RepositoryError::Storage {
        operation: "commit a write to",
        detail: "disk I/O error".into(),
    }
}

impl FactRepository for Faulty {
    fn install(
        &mut self,
        genesis: &SignedGenesis,
        initial: &Batch,
        state: ScopeState,
    ) -> Result<Accepted, RepositoryError> {
        match self.fail_write.take() {
            Some(false) => Err(storage()),
            Some(true) => self
                .inner
                .install(genesis, initial, state)
                .and(Err(storage())),
            None => self.inner.install(genesis, initial, state),
        }
    }
    fn accept(
        &mut self,
        key: &ScopeKey,
        batch: &Batch,
        command: Option<&NewCommand>,
    ) -> Result<Accepted, RepositoryError> {
        match self.fail_write.take() {
            Some(false) => Err(storage()),
            Some(true) => self.inner.accept(key, batch, command).and(Err(storage())),
            None => self.inner.accept(key, batch, command),
        }
    }
    fn replace(&mut self, key: &ScopeKey, batch: &Batch) -> Result<Accepted, RepositoryError> {
        match self.fail_write.take() {
            Some(false) => Err(storage()),
            Some(true) => self.inner.replace(key, batch).and(Err(storage())),
            None => self.inner.replace(key, batch),
        }
    }
    fn remove(&mut self, key: &ScopeKey) -> Result<(), RepositoryError> {
        self.inner.remove(key)
    }
    fn set_state(
        &mut self,
        key: &ScopeKey,
        state: ScopeState,
    ) -> Result<Accepted, RepositoryError> {
        self.inner.set_state(key, state)
    }
    fn scopes(&self) -> Result<Vec<ScopeEntry>, RepositoryError> {
        self.inner.scopes()
    }
    fn history(&self, key: &ScopeKey) -> Result<Option<StoredHistory>, RepositoryError> {
        if self.damaged.get() {
            return Err(RepositoryError::Corrupt);
        }
        self.inner.history(key)
    }
    fn command(
        &self,
        key: &ScopeKey,
        retry: [u8; 16],
    ) -> Result<Option<CommandRecord>, RepositoryError> {
        self.inner.command(key, retry)
    }
    fn decide(&mut self, key: &ScopeKey, operation: &Operation) -> Result<bool, RepositoryError> {
        match self.fail_write.take() {
            Some(false) => Err(storage()),
            Some(true) => self.inner.decide(key, operation).and(Err(storage())),
            None => self.inner.decide(key, operation),
        }
    }
    fn settle(
        &mut self,
        key: &ScopeKey,
        batch: &Batch,
        settled: &[FactId],
    ) -> Result<Accepted, RepositoryError> {
        match self.fail_write.take() {
            Some(false) => Err(storage()),
            Some(true) => self.inner.settle(key, batch, settled).and(Err(storage())),
            None => self.inner.settle(key, batch, settled),
        }
    }
    fn operations(&self, key: &ScopeKey) -> Result<Vec<Operation>, RepositoryError> {
        self.inner.operations(key)
    }
    fn set_untold(
        &mut self,
        key: &ScopeKey,
        profile: ProfileId,
        generation: Option<Generation>,
    ) -> Result<(), RepositoryError> {
        self.inner.set_untold(key, profile, generation)
    }
    fn untold(
        &self,
        key: &ScopeKey,
        profile: ProfileId,
    ) -> Result<Option<Generation>, RepositoryError> {
        self.inner.untold(key, profile)
    }
}

fn faulty() -> (AuthWorker<Faulty>, SignedGenesis, ScopeKey) {
    let mut worker = AuthWorker::start(
        Faulty::new(Repository::open_in_memory().unwrap()),
        incarnation(1),
    )
    .unwrap();
    let g = genesis(10);
    let key = ScopeKey::of(&g).unwrap();
    worker.install(&g, &owner(), ScopeState::Active).unwrap();
    (worker, g, key)
}

#[test]
fn a_write_that_may_or_may_not_have_landed_closes_the_workspace_until_it_is_read_back() {
    for landed in [false, true] {
        let (mut worker, g, key) = faulty();
        let (_, batch) = admission(&g, 2, Role::Editor);
        worker.repository.fail_write.set(Some(landed));
        assert_eq!(
            worker.accept(&key, &batch, None).unwrap_err(),
            Refusal::Repository(storage())
        );
        // Neither the old view nor the new one is shown.
        assert!(matches!(
            worker.slot(&key),
            Some(Slot::Closed(Closed::Uncertain))
        ));
        assert_eq!(worker.standing(&key, profile(1)), Standing::Unavailable);
        assert_eq!(
            worker.accept(&key, &batch, None).unwrap_err(),
            Refusal::Closed(Closed::Uncertain)
        );
        // Reading it back shows what the disk holds, whichever that is.
        worker.reload(&key);
        let expected = if landed {
            member_of(Role::Editor, 2, 1)
        } else {
            Standing::NotMember { revision: 0 }
        };
        assert_eq!(worker.standing(&key, profile(2)), expected, "{landed}");
        // And the command can then be made again, to the same end.
        worker.accept(&key, &batch, None).unwrap();
        assert_eq!(
            worker.standing(&key, profile(2)),
            member_of(Role::Editor, 2, 1)
        );
    }
}

#[test]
fn an_install_that_may_or_may_not_have_landed_is_settled_by_reading_back() {
    for landed in [false, true] {
        let mut worker = AuthWorker::start(
            Faulty::new(Repository::open_in_memory().unwrap()),
            incarnation(1),
        )
        .unwrap();
        let g = genesis(10);
        let key = ScopeKey::of(&g).unwrap();
        worker.repository.fail_write.set(Some(landed));
        assert!(worker.install(&g, &owner(), ScopeState::Active).is_err());
        assert!(matches!(
            worker.slot(&key),
            Some(Slot::Closed(Closed::Uncertain))
        ));
        worker.reload(&key);
        assert_eq!(worker.slot(&key).is_some(), landed);
        // Either way the install can be made again.
        worker.install(&g, &owner(), ScopeState::Active).unwrap();
        assert_eq!(
            worker.standing(&key, profile(1)),
            member_of(Role::Owner, 1, 0)
        );
    }
}

#[test]
fn damaged_rows_close_the_workspace_as_needing_recovery() {
    let (worker, _, key) = faulty();
    worker.repository.damaged.set(true);
    let mut worker = AuthWorker::start(worker.repository, incarnation(2)).unwrap();
    assert!(matches!(
        worker.slot(&key),
        Some(Slot::Closed(Closed::Corrupt))
    ));
    assert_eq!(
        worker.standing(&key, profile(1)),
        Standing::RecoveryRequired
    );
    assert_eq!(
        worker.accept(&key, &Batch::default(), None).unwrap_err(),
        Refusal::Closed(Closed::Corrupt)
    );
}
