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
