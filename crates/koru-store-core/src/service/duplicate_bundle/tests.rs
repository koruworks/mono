// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn duplicate_backup_remaps_manifest_titles_mime_parent_and_trash() {
    let source_id = WorkspaceId::new();
    let target_id = WorkspaceId::new();
    let time = Timestamp::from_millis(101);
    let old_parent = DocumentId::new();
    let old_child = DocumentId::new();
    let manifest_id = DocumentId::new();
    let mut source = Manifest::create(source_id, "Backup", time).unwrap();
    source
        .add_document_at_with_mime(old_parent, "Notes", "page", None, None, None)
        .unwrap();
    source
        .add_document_at_with_mime(
            old_child,
            "Report",
            "file",
            Some("application/pdf"),
            Some(old_parent),
            None,
        )
        .unwrap();
    source.trash_document(old_child, time, None).unwrap();
    let snapshot = source.export_snapshot().unwrap();
    let checksum = crate::lifecycle::checksum(&snapshot);
    let rebuilt = checked_snapshot(&snapshot, &checksum).unwrap();
    assert!(checked_snapshot(&snapshot, "wrong").is_err());
    let index = BundleManifest {
        format_version: crate::version::BUNDLE_FORMAT_VERSION,
        workspace: source_id,
        name: "Backup".into(),
        created_at: time,
        exported_at: time,
        lineage: vec![],
        documents: [
            (manifest_id, DocumentKind::Manifest),
            (old_parent, DocumentKind::Document),
            (old_child, DocumentKind::Document),
        ]
        .into_iter()
        .map(|(id, kind)| BundleDocument {
            id,
            kind,
            checksum: checksum.clone(),
        })
        .collect(),
        history_versions: vec![],
        history_entries: vec![],
        blobs: vec![],
    };
    assert!(DuplicateBundleIndex::checked(index.clone()).is_ok());
    let (new_parent, new_child) = (DocumentId::new(), DocumentId::new());
    let remap = HashMap::from([(old_parent, new_parent), (old_child, new_child)]);
    let target = duplicate_manifest(&rebuilt.snapshot, &index, target_id, &remap).unwrap();
    assert_eq!(target.workspace_id(), Some(target_id));
    assert_eq!(source.workspace_id(), Some(source_id));
    let entries = target.entries();
    assert!(
        entries
            .iter()
            .any(|entry| entry.id == new_parent && entry.title == "Notes")
    );
    let child = entries.iter().find(|entry| entry.id == new_child).unwrap();
    assert_eq!(child.parent, Some(new_parent));
    assert_eq!(child.mime.as_deref(), Some("application/pdf"));
    assert_eq!(child.trashed_at, Some(time));

    let mut malformed = index;
    malformed.documents.push(malformed.documents[0].clone());
    assert!(DuplicateBundleIndex::checked(malformed).is_err());
}
