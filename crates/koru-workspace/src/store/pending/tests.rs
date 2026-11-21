// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::collaboration::{Actor, BindingEvidenceId, Expected, FactId, Generation};

fn basis() -> LocalPublicationBasisV1 {
    LocalPublicationBasisV1 {
        workspace: WorkspaceId::new(),
        genesis: FactId([7; 32]),
        actor: Actor {
            profile: koru_store_core::ProfileId::new(),
            device: [3; 16],
            binding: BindingEvidenceId([4; 32]),
        },
        membership: Expected {
            generation: Generation::Initial,
            predecessor: None,
        },
    }
}

#[test]
fn restored_access_authorizes_old_bytes_without_rewriting_capture_identity() {
    let original_basis = basis();
    for captured_basis in [None, Some(original_basis.clone())] {
        let mut pending = Pending::new(
            DocumentId::new(),
            LocalPendingResourceKind::Content,
            captured_basis,
        );
        pending.observe_held();
        let registration = pending.registration.clone();
        assert!(pending.auth().is_none());
        let mut current = original_basis.clone();
        current.membership.predecessor = Some(FactId([9; 32]));
        pending.authorize(Some(&current));
        assert!(
            pending.auth().is_none(),
            "standing alone is not a completed handshake"
        );
        pending.observe_status(LocalPendingStatus::Pending);
        let auth: LocalPendingAuthV1 = serde_json::from_slice(&pending.auth().unwrap()).unwrap();
        assert_eq!(auth.publication.basis, current);
        assert_eq!(auth.publication.branch_id, registration.branch_id);
        assert_eq!(pending.registration, registration);
        assert!(!pending.is_held());
        pending.authorize(None);
        assert!(
            pending.auth().is_none(),
            "a reader cannot publish retained bytes"
        );
    }
}

#[test]
fn denial_cancels_an_older_permissive_handshake() {
    let mut pending = Pending::new(
        DocumentId::new(),
        LocalPendingResourceKind::Content,
        Some(basis()),
    );
    pending.inject_handshake_reply(LocalPendingProbeReply {
        sharing: None,
        branches: vec![koru_store_core::local_pending::LocalPendingBranchState {
            branch_id: pending.registration.branch_id,
            status: LocalPendingStatus::Pending,
        }],
        refusal: None,
    });
    pending.observe_held();
    pending.poll();
    assert!(pending.auth().is_none());
    assert!(pending.is_held());
}
