// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::store::revisions::{RevisionName, shared};
use koru_store_core::local_pending::{
    LocalPendingBranchId, LocalPendingRegistration, LocalPendingResourceKind,
};

fn source() -> Preserved {
    let workspace = koru_store_core::WorkspaceId::new();
    let page = PageKey::Bucket(koru_core::tasks::Bucket::Today);
    let document = explore::store_document(page_document_id(
        WorkspaceId::from_uuid(workspace.as_uuid()),
        page,
        3,
    ));
    let registration = LocalPendingRegistration {
        branch_id: LocalPendingBranchId::new(),
        document,
        kind: LocalPendingResourceKind::Content,
        basis: None,
        observed_held: true,
    };
    let directory = shared::document_dir(
        Some(std::path::Path::new("virtual-root")),
        workspace,
        document,
    )
    .unwrap()
    .join(registration.branch_id.to_storage());
    Preserved {
        name: RevisionName {
            replica: 41,
            rev: 7,
        },
        directory,
        record: shared::Record {
            format: shared::FORMAT,
            workspace,
            registration,
            version: loro::VersionVector::new().encode(),
            blobs: vec!["abc123".into()],
            page: Some(shared::Page {
                key: page.to_storage(),
                generation: 3,
                state: "failed".into(),
                seen_listed: false,
            }),
        },
    }
}

#[test]
fn classification_retains_original_held_identity_and_owned_copy_paths() {
    let retained = source();
    let original = retained.record.registration.clone();
    let directory = retained.directory.clone();
    let result = classify_shared_revision(retained).unwrap();
    assert_eq!(result.preserved.record.registration, original);
    assert!(result.preserved.record.registration.observed_held);
    assert_eq!(
        result.owned_blobs(),
        vec![(
            "abc123".into(),
            directory.join("0000000000000029.7").join("abc123.blob")
        )]
    );
    let other = classify_shared_revision(source()).unwrap();
    assert_ne!(
        result.preserved.record.registration.branch_id,
        other.preserved.record.registration.branch_id
    );
}

#[test]
fn metadata_and_directory_mismatch_never_enter_the_delivery_queue() {
    let mut wrong_generation = source();
    wrong_generation.record.page.as_mut().unwrap().generation += 1;
    assert!(classify_shared_revision(wrong_generation).is_err());
    let mut wrong_path = source();
    wrong_path.directory = wrong_path.directory.with_file_name("another-branch");
    assert!(classify_shared_revision(wrong_path).is_err());
    let mut traversal = source();
    traversal.record.blobs.push("../private".into());
    assert!(classify_shared_revision(traversal).is_err());
}
