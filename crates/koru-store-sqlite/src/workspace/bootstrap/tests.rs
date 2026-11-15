// SPDX-License-Identifier: MPL-2.0

use super::*;

fn history_rows(workspace: &SqliteWorkspace) -> (DocumentVersion, HistoryEntry) {
    let document = DocumentId::new();
    workspace.connection.execute("INSERT INTO loro_documents(id,kind,latest_checkpoint_seq,version_vector,frontiers,updated_at) VALUES(?1,'document',NULL,x'',x'',1)", [document.to_storage()]).unwrap();
    let doc = loro::LoroDoc::new();
    doc.get_text("text").insert(0, "retained").unwrap();
    doc.commit();
    let snapshot = doc.export(loro::ExportMode::Snapshot).unwrap();
    let version = DocumentVersion {
        id: DocumentVersionId::new(),
        document,
        version_vector: doc.oplog_vv().encode(),
        frontiers: doc.oplog_frontiers().encode(),
        checksum: checksum(&snapshot),
        snapshot,
        captured_at: Timestamp::from_millis(-1234),
    };
    let marker = HistoryEntry {
        id: HistoryEntryId::new(),
        document,
        version: version.id,
        reason: HistoryReason::Manual,
        recorded_at: Timestamp::from_millis(4567),
        label: Some("original".into()),
        message: Some("message".into()),
        boundary: Some("boundary".into()),
        pinned: true,
    };
    (version, marker)
}

#[test]
fn bootstrap_history_replays_exact_rows_and_refuses_each_metadata_collision() {
    let workspace = SqliteWorkspace::in_memory().unwrap();
    let (version, marker) = history_rows(&workspace);
    assert_eq!(
        install_marker(&workspace.connection, &marker)
            .unwrap_err()
            .code(),
        Code::VersionUnavailable
    );
    install_version(&workspace.connection, &version).unwrap();
    install_marker(&workspace.connection, &marker).unwrap();
    let changes = workspace.connection.total_changes();
    install_version(&workspace.connection, &version).unwrap();
    install_marker(&workspace.connection, &marker).unwrap();
    assert_eq!(workspace.connection.total_changes(), changes);
    let mut versions = Vec::new();
    let mut changed = version.clone();
    changed.document = DocumentId::new();
    versions.push(changed);
    let mut changed = version.clone();
    changed.captured_at = Timestamp::from_millis(99);
    versions.push(changed);
    let mut changed = version.clone();
    changed.snapshot.push(0);
    versions.push(changed);
    let mut changed = version.clone();
    changed.version_vector.push(0);
    versions.push(changed);
    let mut changed = version.clone();
    changed.frontiers.push(0);
    versions.push(changed);
    let mut changed = version.clone();
    changed.checksum.push('0');
    versions.push(changed);
    let mut changed = version.clone();
    changed.id = DocumentVersionId::new();
    versions.push(changed);
    for changed in versions {
        assert_eq!(
            install_version(&workspace.connection, &changed)
                .unwrap_err()
                .code(),
            Code::IdempotencyConflict
        );
    }
    let mut markers = Vec::new();
    let mut changed = marker.clone();
    changed.document = DocumentId::new();
    markers.push(changed);
    let mut changed = marker.clone();
    changed.version = DocumentVersionId::new();
    markers.push(changed);
    let mut changed = marker.clone();
    changed.reason = HistoryReason::Checkpoint;
    markers.push(changed);
    let mut changed = marker.clone();
    changed.recorded_at = Timestamp::from_millis(999);
    markers.push(changed);
    let mut changed = marker.clone();
    changed.label = None;
    markers.push(changed);
    let mut changed = marker.clone();
    changed.message = None;
    markers.push(changed);
    let mut changed = marker.clone();
    changed.boundary = None;
    markers.push(changed);
    let mut changed = marker.clone();
    changed.pinned = false;
    markers.push(changed);
    for changed in markers {
        assert_eq!(
            install_marker(&workspace.connection, &changed)
                .unwrap_err()
                .code(),
            Code::IdempotencyConflict
        );
    }
    assert_eq!(
        workspace.document_version(version.id).unwrap(),
        Some(version)
    );
    assert_eq!(workspace.history_entry(marker.id).unwrap(), Some(marker));
    assert_eq!(workspace.connection.total_changes(), changes);
}

#[test]
fn bootstrap_history_transaction_rollback_never_leaves_a_marker_without_its_version() {
    let mut workspace = SqliteWorkspace::in_memory().unwrap();
    let (version, marker) = history_rows(&workspace);
    {
        let tx = workspace.connection.transaction().unwrap();
        install_version(&tx, &version).unwrap();
        install_marker(&tx, &marker).unwrap();
        // Models a failed final effect/fence before the existing wrapper commit.
    }
    assert!(workspace.document_version(version.id).unwrap().is_none());
    assert!(workspace.history_entry(marker.id).unwrap().is_none());
}

/// The index a sender would send for `rows`: manifest, governance, the
/// Content owner, the blob authority, and each listed history identity.
fn history_index(
    document: DocumentId,
    history: &[koru_store_core::bootstrap::Identity],
) -> koru_store_core::bootstrap::VerifiedIndex {
    use koru_store_core::admission::Digest;
    use koru_store_core::bootstrap::{Entry, Identity, Index};
    use koru_store_core::collaboration::FactId;
    let workspace = koru_store_core::WorkspaceId::new();
    let genesis = FactId([1; 32]);
    let manifest = DocumentId::new();
    let governance = DocumentId::new();
    let descriptor = |resource, kind, format| {
        Some(ResourceDescriptor {
            workspace,
            resource,
            kind,
            format,
            genesis,
        })
    };
    let content = descriptor(document, ResourceKind::Content, 1);
    let kind = Some("document".to_owned());
    let mut entries = vec![
        Entry {
            identity: Identity::Current { document: manifest },
            descriptor: descriptor(
                manifest,
                ResourceKind::Manifest,
                koru_store_core::collaboration::SHARED_MANIFEST_FORMAT,
            ),
            application_kind: None,
            position: Digest([2; 32]),
        },
        Entry {
            identity: Identity::Current {
                document: governance,
            },
            descriptor: descriptor(
                governance,
                ResourceKind::Governance,
                koru_store_core::collaboration::INVITATION_GOVERNANCE_FORMAT,
            ),
            application_kind: None,
            position: Digest([3; 32]),
        },
        Entry {
            identity: Identity::Current { document },
            descriptor: content.clone(),
            application_kind: kind.clone(),
            position: Digest([4; 32]),
        },
        Entry {
            identity: Identity::BlobAuthority,
            descriptor: None,
            application_kind: None,
            position: Digest([5; 32]),
        },
    ];
    for identity in history {
        entries.push(Entry {
            identity: identity.clone(),
            descriptor: content.clone(),
            application_kind: kind.clone(),
            position: Digest([6; 32]),
        });
    }
    entries.sort_by(|a, b| a.identity.cmp(&b.identity));
    Index {
        workspace,
        genesis,
        manifest,
        governance,
        entries,
    }
    .verify()
    .unwrap()
}

#[test]
fn bootstrap_history_seal_refuses_extra_unreferenced_and_misattributed_rows() {
    use koru_store_core::bootstrap::Identity;
    let workspace = SqliteWorkspace::in_memory().unwrap();
    let (version, marker) = history_rows(&workspace);
    let document = version.document;
    let indexed_version = Identity::HistoryVersion {
        document,
        version: version.id,
    };
    let indexed_marker = Identity::HistoryMarker {
        document,
        entry: marker.id,
    };
    let exact = history_index(document, &[indexed_version.clone(), indexed_marker.clone()]);
    let corrupt = |index: &koru_store_core::bootstrap::VerifiedIndex| {
        validate_history_set(&workspace.connection, index)
            .unwrap_err()
            .code()
    };
    // Nothing installed yet: the indexed rows are missing.
    assert_eq!(corrupt(&exact), Code::CorruptState);
    install_version(&workspace.connection, &version).unwrap();
    install_marker(&workspace.connection, &marker).unwrap();
    validate_history_set(&workspace.connection, &exact).unwrap();

    // An extra marker nobody indexed.
    let extra = HistoryEntryId::new();
    workspace.connection.execute("INSERT INTO document_history(id,document_id,version_id,reason,recorded_at,pinned) VALUES(?1,?2,?3,'manual',1,0)", params![extra.to_storage(), document.to_storage(), version.id.to_storage()]).unwrap();
    assert_eq!(corrupt(&exact), Code::CorruptState);
    workspace
        .connection
        .execute(
            "DELETE FROM document_history WHERE id=?1",
            [extra.to_storage()],
        )
        .unwrap();
    validate_history_set(&workspace.connection, &exact).unwrap();

    // A second version: refused unindexed, and still refused once the index
    // lists it, because no marker names it.
    let doc = loro::LoroDoc::new();
    doc.get_text("text").insert(0, "never marked").unwrap();
    doc.commit();
    let snapshot = doc.export(loro::ExportMode::Snapshot).unwrap();
    let unmarked = DocumentVersion {
        id: DocumentVersionId::new(),
        document,
        version_vector: doc.oplog_vv().encode(),
        frontiers: doc.oplog_frontiers().encode(),
        checksum: checksum(&snapshot),
        snapshot,
        captured_at: Timestamp::from_millis(1),
    };
    install_version(&workspace.connection, &unmarked).unwrap();
    assert_eq!(corrupt(&exact), Code::CorruptState);
    let listed = history_index(
        document,
        &[
            indexed_version.clone(),
            indexed_marker.clone(),
            Identity::HistoryVersion {
                document,
                version: unmarked.id,
            },
        ],
    );
    assert_eq!(corrupt(&listed), Code::CorruptState);
    workspace
        .connection
        .execute(
            "DELETE FROM document_versions WHERE id=?1",
            [unmarked.id.to_storage()],
        )
        .unwrap();
    validate_history_set(&workspace.connection, &exact).unwrap();

    // An indexed marker id installed under another document. (An index that
    // names a document it does not carry is refused by Index itself.)
    let elsewhere = DocumentId::new();
    workspace.connection.execute("INSERT INTO loro_documents(id,kind,latest_checkpoint_seq,version_vector,frontiers,updated_at) VALUES(?1,'document',NULL,x'',x'',1)", [elsewhere.to_storage()]).unwrap();
    workspace
        .connection
        .execute(
            "UPDATE document_history SET document_id=?1 WHERE id=?2",
            params![elsewhere.to_storage(), marker.id.to_storage()],
        )
        .unwrap();
    assert_eq!(corrupt(&exact), Code::CorruptState);
    workspace
        .connection
        .execute(
            "UPDATE document_history SET document_id=?1 WHERE id=?2",
            params![document.to_storage(), marker.id.to_storage()],
        )
        .unwrap();
    validate_history_set(&workspace.connection, &exact).unwrap();
}

#[test]
fn bootstrap_marker_naming_another_documents_version_writes_nothing() {
    let workspace = SqliteWorkspace::in_memory().unwrap();
    let (version, marker) = history_rows(&workspace);
    install_version(&workspace.connection, &version).unwrap();
    let (_, mut foreign) = history_rows(&workspace);
    foreign.version = version.id;
    let changes = workspace.connection.total_changes();
    assert_eq!(
        install_marker(&workspace.connection, &foreign)
            .unwrap_err()
            .code(),
        Code::VersionUnavailable
    );
    assert_eq!(workspace.connection.total_changes(), changes);
    assert!(workspace.history_entry(foreign.id).unwrap().is_none());
    install_marker(&workspace.connection, &marker).unwrap();
}

#[test]
fn display_read_keeps_compatible_older_schema_without_migrating() {
    let workspace = SqliteWorkspace::in_memory().unwrap();
    workspace
        .connection
        .pragma_update(None, "user_version", 17)
        .unwrap();
    let changes = workspace.connection.total_changes();
    let read = SqliteWorkspace::read_adoption(workspace.connection).unwrap();
    assert_eq!(read.schema_version().unwrap(), 17);
    assert_eq!(read.connection.total_changes(), changes);
}

#[test]
fn display_read_refuses_unknown_newer_schema() {
    let workspace = SqliteWorkspace::in_memory().unwrap();
    workspace
        .connection
        .pragma_update(None, "user_version", WORKSPACE_SCHEMA_VERSION + 1)
        .unwrap();
    assert_eq!(
        SqliteWorkspace::read_adoption(workspace.connection)
            .err()
            .unwrap()
            .code(),
        Code::SharedWorkspaceUnsupported
    );
}
