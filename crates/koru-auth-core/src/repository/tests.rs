// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::ProfileId;
use crate::governance::{Action, Actor, Appearance, FactBody, Generation};

fn fact(workspace: u128, governance: u128, genesis: u8) -> SignedFact {
    SignedFact {
        body: FactBody {
            workspace: WorkspaceId::from_uuid(uuid::Uuid::from_u128(workspace)),
            governance: DocumentId::from_uuid(uuid::Uuid::from_u128(governance)),
            genesis: FactId([genesis; 32]),
            actor: Actor {
                profile: ProfileId::from_uuid(uuid::Uuid::from_u128(1)),
                device: [1; 16],
                binding: BindingEvidenceId([1; 32]),
            },
            issuer_generation: Generation::Initial,
            dependencies: Default::default(),
            action: Action::SetAppearance(Appearance {
                name: "Name".into(),
                icon: None,
                color: None,
            }),
        },
        signature: vec![0; 64],
    }
}

#[test]
fn a_scope_holds_only_facts_that_name_its_whole_tuple() {
    let key = ScopeKey {
        workspace: WorkspaceId::from_uuid(uuid::Uuid::from_u128(10)),
        governance: DocumentId::from_uuid(uuid::Uuid::from_u128(12)),
        genesis: FactId([1; 32]),
    };
    assert!(key.holds(&fact(10, 12, 1)));
    assert!(!key.holds(&fact(11, 12, 1)));
    assert!(!key.holds(&fact(10, 13, 1)));
    assert!(!key.holds(&fact(10, 12, 2)));
}

#[test]
fn pending_and_active_are_live_and_retired_is_not() {
    assert!(ScopeState::Pending.is_live());
    assert!(ScopeState::Active.is_live());
    assert!(!ScopeState::Retired.is_live());
}

#[test]
fn a_refusal_names_no_storage_detail_of_its_own() {
    for error in [
        RepositoryError::UnknownScope,
        RepositoryError::LiveGovernance,
        RepositoryError::Retired,
        RepositoryError::UnsupportedFormat,
        RepositoryError::Invalid,
        RepositoryError::Conflict,
        RepositoryError::Full,
        RepositoryError::Transition,
        RepositoryError::Corrupt,
    ] {
        assert!(!error.to_string().is_empty());
    }
    let storage = RepositoryError::Storage {
        operation: "read",
        detail: "locked".into(),
    };
    assert_eq!(
        storage.to_string(),
        "could not read the auth database: locked"
    );
}
