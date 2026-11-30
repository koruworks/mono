// SPDX-License-Identifier: MPL-2.0

//! The repository against in-memory SQLite: what a write stores and when the
//! revision moves, the idempotent repeat, the conflict and the bound that
//! store nothing, a restart, rows damaged behind its back, and decided
//! admissions held apart until a write settles them.
//!
//! Nothing here is signed for real: the repository stores bytes and checks
//! them against their keys. Verification is `koru-auth-core`'s, tested there.

use koru_auth_core::ProfileId;
use koru_auth_core::binding::DeviceIdentity;
use koru_auth_core::governance::{
    Action, ActivationBasis, Actor, Appearance, Commitment, CutMode, FactBody, Generation,
    GenesisBody, InvitationRules, MemberProfile, Role,
};

use super::*;

fn profile(n: u128) -> ProfileId {
    ProfileId::from_uuid(uuid::Uuid::from_u128(n))
}

fn actor(n: u8) -> Actor {
    Actor {
        profile: profile(n.into()),
        device: [n; 16],
        binding: reference(n).id().unwrap(),
    }
}

/// The zero-edge origin reference of device `n` for Profile `n`.
fn reference(n: u8) -> BindingReference {
    let device = DeviceIdentity {
        device: [n; 16],
        public_key: [n; 32],
        endpoint: [n; 32],
    };
    BindingReference::device_chain(profile(n.into()), device, device, vec![]).unwrap()
}

/// A format 3 genesis for workspace `workspace`; `request` tells two
/// activations of the same workspace apart.
fn genesis(workspace: u128, request: u8) -> SignedGenesis {
    SignedGenesis {
        body: GenesisBody {
            basis: ActivationBasis {
                workspace: WorkspaceId::from_uuid(uuid::Uuid::from_u128(workspace)),
                authority_id: [7; 32],
                actor: actor(1),
            },
            request_id: [request; 16],
            manifest: DocumentId::from_uuid(uuid::Uuid::from_u128(workspace + 1)),
            governance: DocumentId::from_uuid(uuid::Uuid::from_u128(workspace + 2)),
            manifest_version: b"[]".to_vec(),
            appearance: Appearance {
                name: "Rocket".into(),
                icon: None,
                color: None,
            },
            initial_attachments: Some(Commitment {
                mode: CutMode::CurrentStateWithTrashV1,
                digest: FactId([0; 32]),
                resources: 0,
                hashes: 0,
            }),
            invitations: Some(InvitationRules::V1),
        },
        signature: vec![0; 64],
    }
}

fn fact_in(key: &ScopeKey, action: Action, signature: u8) -> SignedFact {
    SignedFact {
        body: FactBody {
            workspace: key.workspace,
            governance: key.governance,
            genesis: key.genesis,
            actor: actor(1),
            issuer_generation: Generation::Initial,
            dependencies: Default::default(),
            action,
        },
        signature: vec![signature; 64],
    }
}

fn look(key: &ScopeKey, name: &str) -> SignedFact {
    fact_in(
        key,
        Action::SetAppearance(Appearance {
            name: name.into(),
            icon: None,
            color: None,
        }),
        0,
    )
}

fn named(key: &ScopeKey, name: &str) -> SignedFact {
    fact_in(
        key,
        Action::SetMemberProfile(MemberProfile {
            name: name.into(),
            color: None,
            icon: None,
        }),
        0,
    )
}

fn owner_batch() -> Batch {
    Batch {
        references: vec![reference(1)],
        facts: vec![],
    }
}

fn facts(facts: &[SignedFact]) -> Batch {
    Batch {
        references: vec![],
        facts: facts.to_vec(),
    }
}

/// A repository holding one active governance for workspace 10.
fn shared() -> (Repository, SignedGenesis, ScopeKey) {
    let mut repository = Repository::open_in_memory().unwrap();
    let genesis = genesis(10, 1);
    let key = ScopeKey::of(&genesis).unwrap();
    repository
        .install(&genesis, &owner_batch(), ScopeState::Active)
        .unwrap();
    (repository, genesis, key)
}

fn held(repository: &Repository, key: &ScopeKey) -> StoredHistory {
    repository.history(key).unwrap().unwrap()
}

fn command(retry: u8, request: u8, outcome: CommandOutcome) -> NewCommand {
    NewCommand {
        retry: [retry; 16],
        request: [request; 32],
        outcome,
        detail: (outcome == CommandOutcome::Refused).then(|| "last_owner".into()),
    }
}

#[test]
fn an_installed_governance_reads_back_exactly_at_revision_zero() {
    let (repository, genesis, key) = shared();
    let history = held(&repository, &key);
    assert_eq!(history.key, key);
    assert_eq!(history.state, ScopeState::Active);
    assert_eq!(history.revision, 0);
    assert_eq!(history.genesis, genesis);
    assert_eq!(
        history.references,
        BTreeMap::from([(reference(1).id().unwrap(), reference(1))])
    );
    assert!(history.facts.is_empty());
    assert_eq!(
        repository.scopes().unwrap(),
        [ScopeEntry {
            key,
            state: ScopeState::Active,
            revision: 0
        }]
    );
}

#[test]
fn installing_the_same_governance_again_changes_nothing() {
    let (mut repository, genesis, key) = shared();
    let again = repository
        .install(&genesis, &owner_batch(), ScopeState::Pending)
        .unwrap();
    assert_eq!(
        again,
        Accepted {
            revision: 0,
            advanced: false
        }
    );
    assert_eq!(held(&repository, &key).state, ScopeState::Active);
    assert_eq!(repository.scopes().unwrap().len(), 1);
}

#[test]
fn a_workspace_has_one_live_governance() {
    let (mut repository, _, key) = shared();
    let other = genesis(10, 2);
    assert_eq!(
        repository.install(&other, &owner_batch(), ScopeState::Pending),
        Err(RepositoryError::LiveGovernance)
    );
    assert_eq!(repository.scopes().unwrap().len(), 1);
    // Once the first is retired the workspace can be shared again, and the
    // retired rows stay.
    repository.set_state(&key, ScopeState::Retired).unwrap();
    repository
        .install(&other, &owner_batch(), ScopeState::Pending)
        .unwrap();
    assert_eq!(repository.scopes().unwrap().len(), 2);
    assert_eq!(held(&repository, &key).state, ScopeState::Retired);
    // Another workspace is unaffected throughout.
    repository
        .install(&genesis(20, 1), &owner_batch(), ScopeState::Active)
        .unwrap();
}

#[test]
fn only_format_three_is_stored_and_only_as_live() {
    let mut repository = Repository::open_in_memory().unwrap();
    let mut sealed = genesis(10, 1);
    sealed.body.invitations = None;
    assert_eq!(
        repository.install(&sealed, &Batch::default(), ScopeState::Active),
        Err(RepositoryError::UnsupportedFormat)
    );
    let mut legacy = sealed.clone();
    legacy.body.initial_attachments = None;
    assert_eq!(
        repository.install(&legacy, &Batch::default(), ScopeState::Active),
        Err(RepositoryError::UnsupportedFormat)
    );
    assert_eq!(
        repository.install(&genesis(10, 1), &Batch::default(), ScopeState::Retired),
        Err(RepositoryError::Transition)
    );
    assert!(repository.scopes().unwrap().is_empty());
}

#[test]
fn a_batch_is_stored_whole_and_moves_the_revision_once() {
    let (mut repository, _, key) = shared();
    let (first, second) = (look(&key, "One"), named(&key, "Ana"));
    let batch = Batch {
        references: vec![reference(2)],
        facts: vec![first.clone(), second.clone()],
    };
    assert_eq!(
        repository.accept(&key, &batch, None),
        Ok(Accepted {
            revision: 1,
            advanced: true
        })
    );
    let history = held(&repository, &key);
    assert_eq!(history.revision, 1);
    assert_eq!(history.references.len(), 2);
    assert_eq!(
        history.facts,
        BTreeMap::from([(first.id().unwrap(), first), (second.id().unwrap(), second)])
    );
}

#[test]
fn the_same_bytes_again_are_a_repeat_and_the_revision_stays() {
    let (mut repository, _, key) = shared();
    let batch = facts(&[look(&key, "One")]);
    repository.accept(&key, &batch, None).unwrap();
    assert_eq!(
        repository.accept(&key, &batch, None),
        Ok(Accepted {
            revision: 1,
            advanced: false
        })
    );
    // A batch that is partly known adds only what is new, as one revision.
    let more = facts(&[look(&key, "One"), look(&key, "Two")]);
    assert_eq!(
        repository.accept(&key, &more, None),
        Ok(Accepted {
            revision: 2,
            advanced: true
        })
    );
    assert_eq!(held(&repository, &key).facts.len(), 2);
}

#[test]
fn a_known_id_with_other_bytes_stores_nothing_of_the_batch() {
    let (mut repository, _, key) = shared();
    repository
        .accept(&key, &facts(&[look(&key, "One")]), None)
        .unwrap();
    // The same signed body under another signature: the same fact id.
    let mut resigned = look(&key, "One");
    resigned.signature = vec![9; 64];
    assert_eq!(resigned.id().unwrap(), look(&key, "One").id().unwrap());
    let batch = Batch {
        references: vec![reference(2)],
        facts: vec![look(&key, "Two"), resigned],
    };
    assert_eq!(
        repository.accept(&key, &batch, None),
        Err(RepositoryError::Conflict)
    );
    let history = held(&repository, &key);
    assert_eq!(history.revision, 1);
    assert_eq!(history.references.len(), 1);
    assert_eq!(history.facts.len(), 1);
}

#[test]
fn a_fact_of_another_governance_is_refused() {
    let (mut repository, _, key) = shared();
    let other = ScopeKey::of(&genesis(20, 1)).unwrap();
    assert_eq!(
        repository.accept(
            &key,
            &facts(&[look(&key, "Mine"), look(&other, "Theirs")]),
            None
        ),
        Err(RepositoryError::Invalid)
    );
    assert!(held(&repository, &key).facts.is_empty());
    assert_eq!(
        repository.accept(&other, &facts(&[look(&other, "Theirs")]), None),
        Err(RepositoryError::UnknownScope)
    );
}

#[test]
fn the_rows_survive_a_restart() {
    let name = MemoryName::fresh("auth-restart");
    // Holds the name, as the file would hold the rows.
    let _keeper = Repository::open_memory(&name).unwrap();
    let genesis = genesis(10, 1);
    let key = ScopeKey::of(&genesis).unwrap();
    let before = {
        let mut repository = Repository::open_memory(&name).unwrap();
        repository
            .install(&genesis, &owner_batch(), ScopeState::Pending)
            .unwrap();
        repository
            .accept(
                &key,
                &facts(&[look(&key, "One"), named(&key, "Ana")]),
                Some(&command(1, 1, CommandOutcome::Accepted)),
            )
            .unwrap();
        repository.set_state(&key, ScopeState::Active).unwrap();
        held(&repository, &key)
    };
    let mut repository = Repository::open_memory(&name).unwrap();
    assert_eq!(held(&repository, &key), before);
    assert_eq!(before.revision, 2);
    assert_eq!(
        repository.command(&key, [1; 16]).unwrap().unwrap().revision,
        1
    );
    // And it keeps counting from where it was.
    assert_eq!(
        repository
            .accept(&key, &facts(&[look(&key, "Two")]), None)
            .unwrap()
            .revision,
        3
    );
}

#[test]
fn a_command_keeps_its_first_result() {
    let (mut repository, _, key) = shared();
    let batch = facts(&[look(&key, "One")]);
    let first = command(1, 1, CommandOutcome::Accepted);
    repository.accept(&key, &batch, Some(&first)).unwrap();
    assert_eq!(
        repository.command(&key, [1; 16]),
        Ok(Some(CommandRecord {
            retry: [1; 16],
            request: [1; 32],
            outcome: CommandOutcome::Accepted,
            revision: 1,
            detail: None,
        }))
    );
    // The retry: the same id, the same request, the same rows.
    assert_eq!(
        repository.accept(&key, &batch, Some(&first)),
        Ok(Accepted {
            revision: 1,
            advanced: false
        })
    );
    // Later writes do not move the revision it was decided at.
    repository
        .accept(&key, &facts(&[look(&key, "Two")]), None)
        .unwrap();
    assert_eq!(
        repository.command(&key, [1; 16]).unwrap().unwrap().revision,
        1
    );
    assert_eq!(repository.command(&key, [2; 16]), Ok(None));
}

#[test]
fn a_retry_id_carrying_another_request_stores_nothing() {
    let (mut repository, _, key) = shared();
    repository
        .accept(
            &key,
            &facts(&[look(&key, "One")]),
            Some(&command(1, 1, CommandOutcome::Accepted)),
        )
        .unwrap();
    assert_eq!(
        repository.accept(
            &key,
            &facts(&[look(&key, "Two")]),
            Some(&command(1, 2, CommandOutcome::Accepted)),
        ),
        Err(RepositoryError::Conflict)
    );
    let history = held(&repository, &key);
    assert_eq!((history.revision, history.facts.len()), (1, 1));
    // Nor may the first result be restated as its opposite.
    assert_eq!(
        repository.accept(
            &key,
            &Batch::default(),
            Some(&command(1, 1, CommandOutcome::Refused)),
        ),
        Err(RepositoryError::Conflict)
    );
}

#[test]
fn a_refused_command_is_remembered_without_moving_the_revision() {
    let (mut repository, _, key) = shared();
    let refused = command(3, 3, CommandOutcome::Refused);
    assert_eq!(
        repository.accept(&key, &Batch::default(), Some(&refused)),
        Ok(Accepted {
            revision: 0,
            advanced: false
        })
    );
    assert_eq!(
        repository.command(&key, [3; 16]),
        Ok(Some(CommandRecord {
            retry: [3; 16],
            request: [3; 32],
            outcome: CommandOutcome::Refused,
            revision: 0,
            detail: Some("last_owner".into()),
        }))
    );
    assert_eq!(held(&repository, &key).revision, 0);
}

#[test]
fn the_state_moves_forward_only() {
    let mut repository = Repository::open_in_memory().unwrap();
    let genesis = genesis(10, 1);
    let key = ScopeKey::of(&genesis).unwrap();
    assert_eq!(
        repository.set_state(&key, ScopeState::Active),
        Err(RepositoryError::UnknownScope)
    );
    repository
        .install(&genesis, &owner_batch(), ScopeState::Pending)
        .unwrap();
    assert_eq!(
        repository.set_state(&key, ScopeState::Pending),
        Ok(Accepted {
            revision: 0,
            advanced: false
        })
    );
    assert_eq!(
        repository.set_state(&key, ScopeState::Active),
        Ok(Accepted {
            revision: 1,
            advanced: true
        })
    );
    assert_eq!(
        repository.set_state(&key, ScopeState::Pending),
        Err(RepositoryError::Transition)
    );
    assert_eq!(
        repository.set_state(&key, ScopeState::Retired),
        Ok(Accepted {
            revision: 2,
            advanced: true
        })
    );
    for state in [ScopeState::Pending, ScopeState::Active] {
        assert_eq!(
            repository.set_state(&key, state),
            Err(RepositoryError::Transition)
        );
    }
}

#[test]
fn a_retired_governance_takes_nothing_and_keeps_its_rows() {
    let (mut repository, genesis, key) = shared();
    repository
        .accept(&key, &facts(&[look(&key, "One")]), None)
        .unwrap();
    repository.set_state(&key, ScopeState::Retired).unwrap();
    assert_eq!(
        repository.accept(&key, &facts(&[look(&key, "Two")]), None),
        Err(RepositoryError::Retired)
    );
    assert_eq!(
        repository.accept(
            &key,
            &Batch::default(),
            Some(&command(1, 1, CommandOutcome::Refused))
        ),
        Err(RepositoryError::Retired)
    );
    assert_eq!(
        repository.install(&genesis, &owner_batch(), ScopeState::Active),
        Err(RepositoryError::Retired)
    );
    let history = held(&repository, &key);
    assert_eq!(history.facts.len(), 1);
    assert_eq!(history.references.len(), 1);
}

#[test]
fn the_history_stops_at_its_bound_and_the_batch_that_passes_it_stores_nothing() {
    let (mut repository, _, key) = shared();
    let full: Vec<_> = (0..MAX_STORED_FACTS)
        .map(|n| look(&key, &format!("Name {n}")))
        .collect();
    repository.accept(&key, &facts(&full), None).unwrap();
    assert_eq!(
        repository.accept(&key, &facts(&[look(&key, "One more")]), None),
        Err(RepositoryError::Full)
    );
    let history = held(&repository, &key);
    assert_eq!(
        (history.revision, history.facts.len()),
        (1, MAX_STORED_FACTS)
    );
    // A repeat of what is held is still a repeat, not a refusal.
    assert_eq!(
        repository.accept(&key, &facts(&full[..3]), None),
        Ok(Accepted {
            revision: 1,
            advanced: false
        })
    );
}

#[test]
fn a_damaged_row_closes_that_workspace_only() {
    let (mut repository, _, key) = shared();
    let other = genesis(20, 1);
    let other_key = ScopeKey::of(&other).unwrap();
    repository
        .install(&other, &owner_batch(), ScopeState::Active)
        .unwrap();
    repository
        .accept(&key, &facts(&[look(&key, "One")]), None)
        .unwrap();
    // The bytes of another fact under this fact's id.
    repository
        .connection()
        .execute(
            "UPDATE fact SET bytes = ?1",
            [serde_json::to_vec(&look(&key, "Two")).unwrap()],
        )
        .unwrap();
    assert_eq!(repository.history(&key), Err(RepositoryError::Corrupt));
    assert!(repository.history(&other_key).unwrap().is_some());
    assert_eq!(repository.scopes().unwrap().len(), 2);
}

#[test]
fn bytes_that_are_not_the_canonical_encoding_are_damage() {
    let (repository, genesis, key) = shared();
    // The same genesis, spelled with a space: it decodes to the same value
    // and names the same scope, but these are not the signed bytes.
    let mut spaced = serde_json::to_vec(&genesis).unwrap();
    spaced.push(b' ');
    repository
        .connection()
        .execute("UPDATE workspace SET genesis = ?1", [spaced])
        .unwrap();
    assert_eq!(repository.history(&key), Err(RepositoryError::Corrupt));
}

#[test]
fn a_reference_stored_under_another_id_is_damage() {
    let (repository, _, key) = shared();
    repository
        .connection()
        .execute(
            "UPDATE reference SET bytes = ?1",
            [reference(2).encode().unwrap()],
        )
        .unwrap();
    assert_eq!(repository.history(&key), Err(RepositoryError::Corrupt));
}

#[test]
fn nothing_is_stored_for_an_unknown_governance() {
    let repository = Repository::open_in_memory().unwrap();
    let key = ScopeKey::of(&genesis(10, 1)).unwrap();
    assert_eq!(repository.history(&key), Ok(None));
    assert_eq!(
        repository.command(&key, [1; 16]),
        Err(RepositoryError::UnknownScope)
    );
    assert!(repository.scopes().unwrap().is_empty());
}

/// Member `n`'s admission into `key`'s governance: the Grant and the
/// reference it pins.
fn admission(key: &ScopeKey, n: u8) -> (FactId, Batch) {
    let grant = fact_in(
        key,
        Action::Grant {
            target: profile(n.into()),
            expected: None,
            role: Role::Editor,
            pin: Some(reference(n).id().unwrap()),
        },
        0,
    );
    (
        grant.id().unwrap(),
        Batch {
            references: vec![reference(n)],
            facts: vec![grant],
        },
    )
}

fn decided(grant: FactId, batch: &Batch, run: u8) -> Operation {
    Operation {
        grant,
        batch: batch.clone(),
        incarnation: [run; 16],
    }
}

fn operation_rows(repository: &Repository) -> i64 {
    repository
        .connection()
        .query_row("SELECT count(*) FROM operation", [], |row| row.get(0))
        .unwrap()
}

#[test]
fn a_decided_admission_is_stored_apart_from_the_facts_and_survives_a_restart() {
    let name = MemoryName::fresh("auth-operation");
    let _keeper = Repository::open_memory(&name).unwrap();
    let genesis = genesis(10, 1);
    let key = ScopeKey::of(&genesis).unwrap();
    let (grant, batch) = admission(&key, 2);
    let before = {
        let mut repository = Repository::open_memory(&name).unwrap();
        repository
            .install(&genesis, &owner_batch(), ScopeState::Active)
            .unwrap();
        assert_eq!(
            repository.decide(&key, &decided(grant, &batch, 1)),
            Ok(true)
        );
        held(&repository, &key)
    };
    // What the governance holds did not move: no fact, no reference, no
    // revision.
    assert!(before.facts.is_empty());
    assert_eq!(before.references.len(), 1);
    assert_eq!(before.revision, 0);
    let repository = Repository::open_memory(&name).unwrap();
    assert_eq!(
        repository.operations(&key).unwrap(),
        vec![decided(grant, &batch, 1)]
    );
    assert_eq!(held(&repository, &key), before);
}

#[test]
fn deciding_again_is_a_repeat_and_other_bytes_store_nothing() {
    let (mut repository, _, key) = shared();
    let (grant, batch) = admission(&key, 2);
    assert_eq!(
        repository.decide(&key, &decided(grant, &batch, 1)),
        Ok(true)
    );
    assert_eq!(
        repository.decide(&key, &decided(grant, &batch, 1)),
        Ok(false)
    );
    // A later run deciding the same admission again takes it over.
    assert_eq!(
        repository.decide(&key, &decided(grant, &batch, 2)),
        Ok(true)
    );
    assert_eq!(
        repository.operations(&key).unwrap(),
        vec![decided(grant, &batch, 2)]
    );
    // The same Grant carrying another batch is refused, and stores nothing.
    let mut other = batch.clone();
    other.facts.push(look(&key, "More"));
    assert_eq!(
        repository.decide(&key, &decided(grant, &other, 2)),
        Err(RepositoryError::Conflict)
    );
    assert_eq!(
        repository.operations(&key).unwrap(),
        vec![decided(grant, &batch, 2)]
    );
    // A batch without its Grant, or with another governance's fact, is
    // not an admission into this one.
    assert_eq!(
        repository.decide(&key, &decided(FactId([9; 32]), &batch, 1)),
        Err(RepositoryError::Invalid)
    );
    let foreign = ScopeKey::of(&genesis(20, 1)).unwrap();
    let (foreign_grant, foreign_batch) = admission(&foreign, 2);
    assert_eq!(
        repository.decide(&key, &decided(foreign_grant, &foreign_batch, 1)),
        Err(RepositoryError::Invalid)
    );
    // Nothing is decided for a governance that is not stored.
    assert_eq!(
        repository.decide(&foreign, &decided(foreign_grant, &foreign_batch, 1)),
        Err(RepositoryError::UnknownScope)
    );
    assert_eq!(operation_rows(&repository), 1);
    assert!(held(&repository, &key).facts.is_empty());
}

#[test]
fn the_accept_that_finalizes_an_operation_deletes_it_in_the_same_transaction() {
    let (mut repository, _, key) = shared();
    let (two, two_batch) = admission(&key, 2);
    let (three, three_batch) = admission(&key, 3);
    repository
        .decide(&key, &decided(two, &two_batch, 1))
        .unwrap();
    repository
        .decide(&key, &decided(three, &three_batch, 1))
        .unwrap();
    repository
        .accept(&key, &facts(&[look(&key, "One")]), None)
        .unwrap();
    // A batch that does not store does not settle either: the conflict
    // rolls back the operation's deletion with it.
    let mut resigned = look(&key, "One");
    resigned.signature = vec![9; 64];
    let mut conflicting = two_batch.clone();
    conflicting.facts.push(resigned);
    assert_eq!(
        repository.settle(&key, &conflicting, &[two]),
        Err(RepositoryError::Conflict)
    );
    assert_eq!(operation_rows(&repository), 2);
    assert_eq!(held(&repository, &key).facts.len(), 1);
    // Finalized: the Grant is a fact and its operation is gone, together.
    assert_eq!(
        repository.settle(&key, &two_batch, &[two]),
        Ok(Accepted {
            revision: 2,
            advanced: true
        })
    );
    let history = held(&repository, &key);
    assert!(history.facts.contains_key(&two));
    assert!(history.references.contains_key(&reference(2).id().unwrap()));
    assert_eq!(
        repository.operations(&key).unwrap(),
        vec![decided(three, &three_batch, 1)]
    );
    // Failed: an empty batch deletes the operation and moves nothing.
    assert_eq!(
        repository.settle(&key, &Batch::default(), &[three]),
        Ok(Accepted {
            revision: 2,
            advanced: false
        })
    );
    assert!(repository.operations(&key).unwrap().is_empty());
    assert!(!held(&repository, &key).facts.contains_key(&three));
    // Settling what is not there is a repeat.
    repository
        .settle(&key, &Batch::default(), &[three, two])
        .unwrap();
}

#[test]
fn a_replace_a_removal_and_a_retirement_take_the_operations_with_them() {
    let (mut repository, genesis, key) = shared();
    let (two, two_batch) = admission(&key, 2);
    let (three, three_batch) = admission(&key, 3);
    repository
        .decide(&key, &decided(two, &two_batch, 1))
        .unwrap();
    repository
        .decide(&key, &decided(three, &three_batch, 1))
        .unwrap();
    // A rebuilt record holding member 2's Grant: finalized by being stored;
    // member 3's is not part of the record.
    let rebuilt = Batch {
        references: vec![reference(1), reference(2)],
        facts: two_batch.facts.clone(),
    };
    repository.replace(&key, &rebuilt).unwrap();
    assert!(repository.operations(&key).unwrap().is_empty());
    assert!(held(&repository, &key).facts.contains_key(&two));
    // Removed: nothing of the governance stays.
    repository
        .decide(&key, &decided(three, &three_batch, 1))
        .unwrap();
    repository.remove(&key).unwrap();
    assert_eq!(operation_rows(&repository), 0);
    assert!(repository.history(&key).unwrap().is_none());
    // Retired: it takes nothing more, so nothing it decided can finalize.
    repository
        .install(&genesis, &owner_batch(), ScopeState::Active)
        .unwrap();
    repository
        .decide(&key, &decided(three, &three_batch, 1))
        .unwrap();
    repository.set_state(&key, ScopeState::Retired).unwrap();
    assert_eq!(operation_rows(&repository), 0);
    assert_eq!(
        repository.decide(&key, &decided(three, &three_batch, 1)),
        Err(RepositoryError::Retired)
    );
}

#[test]
fn a_damaged_operation_is_damage() {
    let (mut repository, _, key) = shared();
    let (two, two_batch) = admission(&key, 2);
    repository
        .decide(&key, &decided(two, &two_batch, 1))
        .unwrap();
    repository
        .connection()
        // Two empty counts and a byte past them.
        .execute("UPDATE operation SET batch = zeroblob(9)", [])
        .unwrap();
    assert_eq!(repository.operations(&key), Err(RepositoryError::Corrupt));
    // The governance itself still reads.
    assert!(repository.history(&key).unwrap().is_some());
}

#[test]
fn an_untold_removal_is_one_choice_per_member_and_goes_with_the_governance() {
    let (mut repository, _, key) = shared();
    let removed = Generation::Granted(FactId([4; 32]));
    assert_eq!(repository.untold(&key, profile(2)), Ok(None));
    repository
        .set_untold(&key, profile(2), Some(removed))
        .unwrap();
    assert_eq!(repository.untold(&key, profile(2)), Ok(Some(removed)));
    // A later choice replaces it; the genesis Owner's generation stores too.
    repository
        .set_untold(&key, profile(2), Some(Generation::Initial))
        .unwrap();
    assert_eq!(
        repository.untold(&key, profile(2)),
        Ok(Some(Generation::Initial))
    );
    repository.set_untold(&key, profile(2), None).unwrap();
    repository.set_untold(&key, profile(2), None).unwrap();
    assert_eq!(repository.untold(&key, profile(2)), Ok(None));
    // Nothing is recorded for a governance that is not stored.
    let other = ScopeKey::of(&genesis(20, 1)).unwrap();
    assert_eq!(
        repository.set_untold(&other, profile(2), Some(removed)),
        Err(RepositoryError::UnknownScope)
    );
    // Removed with the governance.
    repository
        .set_untold(&key, profile(2), Some(removed))
        .unwrap();
    repository.remove(&key).unwrap();
    let rows: i64 = repository
        .connection()
        .query_row("SELECT count(*) FROM untold_removal", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 0);
}
