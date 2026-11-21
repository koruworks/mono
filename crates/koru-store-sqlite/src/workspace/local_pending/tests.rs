// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn schema_17_upgrades_without_changing_existing_documents_and_older_reader_refuses() {
    let mut connection = crate::db::open_in_memory().unwrap();
    let eighteen = super::super::MIGRATIONS
        .iter()
        .position(|step| step.to == 18)
        .unwrap();
    let steps = &super::super::MIGRATIONS[..eighteen];
    crate::db::migrate(&mut connection, "workspace.db", steps, 17).unwrap();
    let mut old = SqliteWorkspace { connection };
    let document = DocumentId::new();
    let at = koru_store_core::model::Timestamp::from_millis(123);
    old.create_document(document, koru_store_core::model::DocumentKind::Document, at)
        .unwrap();
    old.repair_missing_position(document, &[1, 2, 3], &[4, 5])
        .unwrap();
    let retained = vec![42, 17, 99];
    old.commit_updates(&koru_store_core::ports::UpdateBatch {
        document,
        updates: vec![retained.clone()],
        version_vector: vec![1, 2, 3],
        frontiers: vec![4, 5],
        received_at: at,
        origins: vec![koru_store_core::ports::UpdateOrigin::Store],
    })
    .unwrap();
    let before = old.document(document).unwrap().unwrap();
    let mut upgraded = old;
    crate::db::migrate(
        &mut upgraded.connection,
        "workspace.db",
        &super::super::MIGRATIONS[..=eighteen],
        18,
    )
    .unwrap();
    assert_eq!(upgraded.schema_version().unwrap(), 18);
    let after = upgraded.document(document).unwrap().unwrap();
    assert_eq!(after.version_vector, before.version_vector);
    assert_eq!(after.frontiers, before.frontiers);
    assert_eq!(after.updated_at, before.updated_at);
    assert_eq!(
        upgraded.updates_after(document, None).unwrap()[0].bytes,
        retained
    );
    assert_eq!(
        crate::db::migrate(&mut upgraded.connection, "workspace.db", steps, 17)
            .unwrap_err()
            .code(),
        Code::SchemaTooNew
    );
    assert_eq!(upgraded.schema_version().unwrap(), 18);
    assert!(upgraded.document(document).unwrap().is_some());
}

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
