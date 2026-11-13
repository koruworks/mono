// SPDX-License-Identifier: MPL-2.0

use super::*;

fn branch() -> LocalPendingBranch {
    let workspace = WorkspaceId::new();
    let actor = Actor {
        profile: ProfileId::new(),
        device: [1; 16],
        binding: BindingEvidenceId([2; 32]),
    };
    LocalPendingBranch {
        branch_id: LocalPendingBranchId::new(),
        workspace,
        document: DocumentId::new(),
        kind: LocalPendingResourceKind::Content,
        actor: actor.clone(),
        basis: Some(LocalPublicationBasisV1 {
            workspace,
            genesis: FactId([3; 32]),
            actor,
            membership: Expected {
                generation: Generation::Granted(FactId([4; 32])),
                predecessor: Some(FactId([5; 32])),
            },
        }),
        status: LocalPendingStatus::Pending,
    }
}

#[test]
fn local_pending_hold_is_durable_terminal_and_scoped() {
    let name = koru_sqlite::MemoryName::fresh("pending-status");
    let mut repo = SqliteWorkspace::in_named_memory(&name).unwrap();
    let branch = branch();
    let unrelated = LocalPendingBranch {
        branch_id: LocalPendingBranchId::new(),
        ..branch.clone()
    };
    assert_eq!(repo.register_pending(&branch).unwrap(), branch);
    assert_eq!(repo.register_pending(&branch).unwrap(), branch);
    repo.register_pending(&unrelated).unwrap();
    let held = repo
        .hold_pending(branch.branch_id, LocalPendingHoldReason::ObservedDenied)
        .unwrap();
    assert_eq!(
        held.status,
        LocalPendingStatus::Held(LocalPendingHoldReason::ObservedDenied)
    );
    assert_eq!(
        repo.hold_pending(branch.branch_id, LocalPendingHoldReason::ScopeDenied)
            .unwrap(),
        held
    );
    let reopened = SqliteWorkspace::in_named_memory(&name).unwrap();
    assert_eq!(
        read(&reopened.connection, branch.branch_id).unwrap(),
        Some(held.clone())
    );
    assert_eq!(
        repo.register_pending(&branch).unwrap(),
        held,
        "registration cannot clear Held"
    );
    assert_eq!(
        read(&repo.connection, unrelated.branch_id).unwrap(),
        Some(unrelated)
    );
    assert!(repo.connection.execute("UPDATE local_pending_branches SET status='pending',hold_reason=NULL WHERE branch_id=?1", [branch.branch_id.as_uuid().as_bytes().as_slice()]).is_err());
    assert!(
        repo.connection
            .execute("DELETE FROM local_pending_branches", [])
            .is_err()
    );
}

#[test]
fn local_pending_identity_cannot_be_rebound_or_unprovenanced_pending() {
    let mut repo = SqliteWorkspace::in_memory().unwrap();
    let branch = branch();
    repo.register_pending(&branch).unwrap();
    for changed in [
        LocalPendingBranch {
            document: DocumentId::new(),
            ..branch.clone()
        },
        LocalPendingBranch {
            basis: None,
            status: LocalPendingStatus::Held(LocalPendingHoldReason::Unprovenanced),
            ..branch.clone()
        },
        LocalPendingBranch {
            actor: Actor {
                profile: ProfileId::new(),
                ..branch.actor.clone()
            },
            ..branch.clone()
        },
    ] {
        assert_eq!(
            repo.register_pending(&changed).unwrap_err().code(),
            Code::IdempotencyConflict
        );
    }
    let unknown = LocalPendingBranch {
        branch_id: LocalPendingBranchId::new(),
        basis: None,
        ..branch.clone()
    };
    assert_eq!(
        repo.register_pending(&unknown).unwrap_err().code(),
        Code::InvalidRequest
    );
    let unknown = LocalPendingBranch {
        status: LocalPendingStatus::Held(LocalPendingHoldReason::Unprovenanced),
        ..unknown
    };
    assert_eq!(repo.register_pending(&unknown).unwrap(), unknown);
    assert!(
        repo.connection
            .execute(
                "UPDATE local_pending_branches SET document_id=?2 WHERE branch_id=?1",
                params![
                    branch.branch_id.as_uuid().as_bytes().as_slice(),
                    DocumentId::new().as_uuid().as_bytes().as_slice()
                ]
            )
            .is_err()
    );
    assert_eq!(
        read(&repo.connection, branch.branch_id).unwrap(),
        Some(branch)
    );
}
