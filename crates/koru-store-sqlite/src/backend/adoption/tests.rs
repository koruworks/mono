// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::admission::workspace::{Decision, WorkspaceResult};
use koru_store_core::admission::{Digest, Invitation, Mode, Request, Target};
use koru_store_core::adoption::{AllocationNonce, AllocationReceipt, Consent, Intent, Phase};
use koru_store_core::collaboration::{
    Action, Actor, BindingEvidenceId, Disclosure, FactBody, FactId, Generation, Role, SignedFact,
    effect_digest,
};
use koru_store_core::ids::{AdmissionInvitationId, AdmissionTransferId, WorkspaceAdoptionId};
use koru_store_core::{DocumentId, ProfileId, UserScopeId};

fn reserved() -> Job {
    let profile = ProfileId::new();
    let workspace = WorkspaceId::new();
    let actor = Actor {
        profile,
        device: [4; 16],
        binding: BindingEvidenceId([5; 32]),
    };
    let consent = Consent {
        workspace,
        genesis: FactId([1; 32]),
        instance: AdmissionInvitationId::new(),
        policy: FactId([2; 32]),
        policy_digest: Digest([3; 32]),
        inviter: ProfileId::new(),
        role: Role::Viewer,
        mode: Mode::OneOff,
        disclosure: Disclosure {
            history: true,
            trash: true,
        },
        expires_at_ms: 100,
    };
    let request = Request {
        invitation: Invitation {
            target: Target::Workspace(workspace),
            instance: consent.instance,
            mode: consent.mode,
            policy: Digest(consent.policy.0),
            digest: consent.policy_digest,
            expires_at_ms: 100,
        },
        claimant: profile,
        effect: effect_digest(consent.role, consent.disclosure).unwrap(),
    };
    let fact = SignedFact {
        body: FactBody {
            workspace,
            governance: DocumentId::new(),
            genesis: consent.genesis,
            actor: actor.clone(),
            issuer_generation: Generation::Initial,
            dependencies: Default::default(),
            action: Action::Grant {
                target: profile,
                expected: None,
                role: consent.role,
                pin: Some(actor.binding),
            },
        },
        signature: vec![0; 64],
    };
    let result = WorkspaceResult {
        request: request.clone(),
        decision: Decision::Admitted {
            generation: Generation::Granted(fact.id().unwrap()),
            fact,
        },
        policy: consent.policy,
        basis: vec![],
        resource_generation: 1,
        resource_transfer: AdmissionTransferId::new(),
        decided_at_ms: 1,
    };
    let job = Job {
        format: 1,
        revision: 3,
        member_name: None,
        intent: Intent {
            id: WorkspaceAdoptionId::new(),
            scope: UserScopeId::new(),
            expected_profile: profile,
            actor,
            member_profile: koru_store_core::collaboration::MemberProfile {
                icon: None,
                name: "Joiner".into(),
                color: None,
            },
            endpoint: [6; 32],
            provider_endpoint: [19; 32],
            secret_digest: [17; 32],
            consent,
            request_bytes: request.canonical(),
            request_digest: request.digest(),
            request,
        },
        result_bytes: Some(result.canonical().unwrap()),
        result_digest: Some(result.digest().unwrap()),
        phase: Phase::Reserved {
            allocation: AllocationNonce([7; 32]),
        },
    };
    job.validate().unwrap();
    job
}

#[test]
fn ownership_receipt_binds_intent_and_nonce_without_claiming_memory_storage() {
    let job = reserved();
    let receipt = AllocationReceipt::for_job(&job).unwrap();
    receipt.check_job(&job).unwrap();
    let mut other = job.clone();
    other.phase = Phase::Reserved {
        allocation: AllocationNonce([8; 32]),
    };
    assert!(receipt.check_job(&other).is_err());
    let mut other = job.clone();
    other.intent.id = WorkspaceAdoptionId::new();
    assert!(receipt.check_job(&other).is_err());
    let backend = SqliteBackend::in_memory();
    assert!(backend.prepare_adoption_display(&job).unwrap().is_none());
    assert!(backend.allocate_adoption(&job).is_err());
    assert!(
        backend
            .memory
            .as_ref()
            .unwrap()
            .held
            .lock()
            .unwrap()
            .is_empty()
    );
}

#[cfg(all(windows, feature = "disk-tests"))]
#[test]
#[ignore = "explicit disposable Windows ownership/promotion probe"]
fn native_owned_stage_lease_restart_and_no_replace_promotion() {
    let root = tempfile::tempdir().unwrap();
    let backend = SqliteBackend::new(root.path());
    let job = reserved();
    let stage = backend.allocate_adoption(&job).unwrap();
    let receipt = stage.receipt().clone();
    assert!(!backend.workspace_dir(receipt.workspace).exists());
    assert!(
        backend.allocate_adoption(&job).is_err(),
        "nonblocking exclusive lease"
    );
    drop(stage);
    let stage = backend.allocate_adoption(&job).unwrap();
    let mut ready = job.clone();
    ready.revision += 3;
    ready.phase = Phase::Ready {
        allocation: receipt.allocation,
        receipt: receipt.digest().unwrap(),
        cut: Digest([9; 32]),
    };
    ready.validate().unwrap();
    let mut promotion = stage.close().unwrap();
    assert!(
        backend.allocate_adoption(&ready).is_err(),
        "pending-name Ready recovery cannot overlap its held promotion lease"
    );
    let destination = backend.workspace_dir(receipt.workspace);
    std::fs::create_dir(&destination).unwrap();
    assert!(
        promotion.promote(&ready).is_err(),
        "even an empty destination is not replaceable"
    );
    std::fs::write(destination.join("retained"), b"foreign bytes").unwrap();
    assert!(promotion.promote(&ready).is_err());
    assert_eq!(
        std::fs::read(destination.join("retained")).unwrap(),
        b"foreign bytes"
    );
    std::fs::remove_file(destination.join("retained")).unwrap();
    std::fs::remove_dir(&destination).unwrap();
    promotion.promote(&ready).unwrap();
    promotion.promote(&ready).unwrap();
    drop(promotion);
    // Model process interruption after rename, before catalog CAS commit.
    let reopened = SqliteBackend::new(root.path());
    let mut promotion = reopened.recover_adoption_promotion(&ready).unwrap();
    promotion.promote(&ready).unwrap();
    drop(promotion);
    let connection = rusqlite::Connection::open(backend.workspace_db(receipt.workspace)).unwrap();
    let seals: i64 = connection
        .query_row(
            "SELECT COUNT(*) FROM workspace_creation_custody",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(seals, 0, "foreign stage receives no local creation custody");
}

#[cfg(all(windows, feature = "disk-tests"))]
#[test]
#[ignore = "explicit disposable Windows interrupted allocation probe"]
fn native_unreceipted_stage_is_retained_and_new_nonce_can_retry() {
    let root = tempfile::tempdir().unwrap();
    let backend = SqliteBackend::new(root.path());
    let mut job = reserved();
    let receipt = AllocationReceipt::for_job(&job).unwrap();
    let nonce = receipt
        .allocation
        .0
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let orphan = root
        .path()
        .join(WORKSPACES_DIR)
        .join(".adoption")
        .join(format!("{}-{nonce}", receipt.operation.to_storage()));
    std::fs::create_dir_all(&orphan).unwrap();
    std::fs::write(orphan.join("retained"), b"unowned").unwrap();
    assert!(backend.allocate_adoption(&job).is_err());
    assert!(!orphan.join("adoption-owner.v1").exists());
    job.phase = Phase::Reserved {
        allocation: AllocationNonce([10; 32]),
    };
    let stage = backend.allocate_adoption(&job).unwrap();
    drop(stage);
    assert_eq!(std::fs::read(orphan.join("retained")).unwrap(), b"unowned");
}

#[cfg(windows)]
#[test]
fn completed_rejoin_cleanup_accepts_only_known_ordinary_stage_entries() {
    use std::ffi::OsStr;

    assert_eq!(
        completed_rejoin_stage_entry(OsStr::new(ADOPTION_RECEIPT), true),
        Some(CompletedStageEntry::Receipt)
    );
    for known in [
        WORKSPACE_FILE,
        ADOPTION_INDEX,
        "workspace.db-wal",
        "workspace.db-shm",
        "workspace.db-journal",
    ] {
        assert_eq!(
            completed_rejoin_stage_entry(OsStr::new(known), true),
            Some(CompletedStageEntry::Data)
        );
        assert_eq!(completed_rejoin_stage_entry(OsStr::new(known), false), None);
    }
    for unexpected in [
        "workspace.db.bak",
        "child",
        "workspace.db:stream",
        "../workspace.db",
    ] {
        assert_eq!(
            completed_rejoin_stage_entry(OsStr::new(unexpected), true),
            None
        );
    }
    assert_eq!(
        completed_rejoin_stage_entry(OsStr::new(ADOPTION_RECEIPT), false),
        None
    );
}
