// SPDX-License-Identifier: MPL-2.0

//! [`adopt`] on its own: the identity is accepted only from a statement, and
//! only when the manifest carries exactly what was stated. The end-to-end
//! cases against a real Store are in `koru-store-server`'s
//! `shared_workspace_client_tests`.

use super::*;
use koru_store_core::collaboration::FactId;
use koru_store_core::ids::{DocumentId, WorkspaceId};
use koru_store_core::model::Timestamp;

/// A manifest with one page, stamped the way activation stamps a shared one
/// — written straight into the Loro document, as a forger would.
fn stamped(governance: DocumentId, genesis: FactId) -> (Manifest, DocumentId) {
    let mut plain = Manifest::create(WorkspaceId::new(), "W", Timestamp::from_millis(1)).unwrap();
    let page = DocumentId::new();
    plain.add_document(page, "Page", "page", None).unwrap();
    let doc = loro::LoroDoc::new();
    doc.import(&plain.export_snapshot().unwrap()).unwrap();
    let meta = doc.get_map("meta");
    meta.insert(
        "schema_version",
        koru_store_core::collaboration::SHARED_MANIFEST_FORMAT,
    )
    .unwrap();
    meta.insert("shared_governance", governance.to_storage())
        .unwrap();
    meta.insert("shared_genesis", genesis.key()).unwrap();
    doc.commit();
    let manifest =
        Manifest::from_snapshot(&doc.export(loro::ExportMode::Snapshot).unwrap()).unwrap();
    (manifest, page)
}

fn standing(governance: DocumentId, genesis: FactId, may_write: bool) -> SharedStanding {
    SharedStanding {
        governance,
        genesis: genesis.key(),
        role: if may_write {
            MemberRole::Editor
        } else {
            MemberRole::Viewer
        },
        may_write,
    }
}

#[test]
fn a_stamp_with_no_statement_behind_it_stays_too_new() {
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let (mut manifest, page) = stamped(governance, genesis);
    assert_eq!(adopt(&mut manifest, None), None);
    assert!(!manifest.is_writable());
    assert_eq!(
        manifest.rename_document(page, "No").unwrap_err().code(),
        Code::SchemaTooNew
    );
}

#[test]
fn the_stated_identity_makes_a_writer_writable_and_a_viewer_read_only() {
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let (mut manifest, page) = stamped(governance, genesis);
    let shared = adopt(&mut manifest, Some(&standing(governance, genesis, true))).unwrap();
    assert_eq!(shared.state, SharedState::Writable);
    assert_eq!(shared.role, MemberRole::Editor);
    manifest.rename_document(page, "Yes").unwrap();

    let (mut manifest, _) = stamped(governance, genesis);
    let shared = adopt(&mut manifest, Some(&standing(governance, genesis, false))).unwrap();
    assert_eq!(shared.state, SharedState::ReadOnly);
    assert_eq!(shared.role, MemberRole::Viewer);
}

#[test]
fn a_statement_the_manifest_does_not_carry_leaves_it_unwritable() {
    let (governance, genesis) = (DocumentId::new(), FactId([0xab; 32]));
    for stated in [
        standing(DocumentId::new(), genesis, true),
        standing(governance, FactId([8; 32]), true),
        SharedStanding {
            genesis: "not a fact id".into(),
            ..standing(governance, genesis, true)
        },
        SharedStanding {
            genesis: genesis.key().to_uppercase(),
            ..standing(governance, genesis, true)
        },
    ] {
        let (mut manifest, page) = stamped(governance, genesis);
        let shared = adopt(&mut manifest, Some(&stated)).unwrap();
        assert_eq!(shared.state, SharedState::IdentityMismatch, "{stated:?}");
        assert!(!manifest.is_writable());
        assert_eq!(
            manifest.rename_document(page, "No").unwrap_err().code(),
            Code::SchemaTooNew
        );
    }
}

/// The identity cannot change under an open client today; if an imported
/// update ever changed the stamp, the accepted replica stops writing.
#[test]
fn a_stamp_that_changes_after_acceptance_stops_writes() {
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let (mut manifest, page) = stamped(governance, genesis);
    adopt(&mut manifest, Some(&standing(governance, genesis, true))).unwrap();
    assert!(manifest.is_writable());
    let other = loro::LoroDoc::new();
    other.import(&manifest.export_snapshot().unwrap()).unwrap();
    let before = other.oplog_vv();
    other
        .get_map("meta")
        .insert("shared_genesis", FactId([9; 32]).key())
        .unwrap();
    other.commit();
    manifest
        .import_frames(&[other.export(loro::ExportMode::updates(&before)).unwrap()])
        .unwrap();
    assert!(!manifest.is_writable());
    assert_eq!(
        manifest.rename_document(page, "No").unwrap_err().code(),
        Code::SchemaTooNew
    );
}

/// A role this build does not know reads as read-only, never writable, even
/// when the statement says it may write.
#[test]
fn an_unknown_role_reads_as_read_only() {
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let (mut manifest, page) = stamped(governance, genesis);
    let stated = SharedStanding {
        role: MemberRole::Unknown,
        ..standing(governance, genesis, true)
    };
    let shared = adopt(&mut manifest, Some(&stated)).unwrap();
    assert_eq!(shared.state, SharedState::ReadOnly);
    // The identity was accepted; only the standing withholds writes.
    manifest
        .rename_document(page, "Allowed by the manifest")
        .unwrap();
}
