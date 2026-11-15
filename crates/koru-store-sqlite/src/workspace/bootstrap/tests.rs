// SPDX-License-Identifier: MPL-2.0

use super::*;

/// One version and the marker that created it, as `capture_history` writes
/// them: the version's capture time is the marker's recorded time.
fn history_rows(workspace: &SqliteWorkspace) -> (DocumentVersion, HistoryEntry) {
    let document = DocumentId::new();
    workspace.connection.execute("INSERT INTO loro_documents(id,kind,latest_checkpoint_seq,version_vector,frontiers,updated_at) VALUES(?1,'document',NULL,x'',x'',1)", [document.to_storage()]).unwrap();
    let doc = loro::LoroDoc::new();
    // A fixed small peer: a random one at or above 2^63 already fills the
    // ten-byte varint, so a test that pads it would build an invalid clock.
    doc.set_peer_id(1234).unwrap();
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
        captured_at: Timestamp::from_millis(4567),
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
    let refused = install_marker(&workspace.connection, &marker).unwrap_err();
    assert_eq!(refused.code(), Code::VersionUnavailable);
    assert_eq!(refused.message(), MARKER_VERSION);
    install_version(&workspace.connection, &version).unwrap();
    install_marker(&workspace.connection, &marker).unwrap();
    let changes = workspace.connection.total_changes();
    install_version(&workspace.connection, &version).unwrap();
    install_marker(&workspace.connection, &marker).unwrap();
    assert_eq!(workspace.connection.total_changes(), changes);
    // The same id with any one stored column different: the held row differs.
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
    for changed in versions {
        let refused = install_version(&workspace.connection, &changed).unwrap_err();
        assert_eq!(refused.code(), Code::IdempotencyConflict);
        assert_eq!(refused.message(), HELD_ROW_DIFFERS);
    }
    // The same state under a new id is a second row for one frontier, which
    // an honest Store deduplicates: refused for its frontier, not its id.
    let mut changed = version.clone();
    changed.id = DocumentVersionId::new();
    let refused = install_version(&workspace.connection, &changed).unwrap_err();
    assert_eq!(refused.code(), Code::IdempotencyConflict);
    assert_eq!(refused.message(), SAME_FRONTIER);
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
        let refused = install_marker(&workspace.connection, &changed).unwrap_err();
        assert_eq!(refused.code(), Code::IdempotencyConflict);
        assert_eq!(refused.message(), HELD_ROW_DIFFERS);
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

/// The index a sender would send: manifest, governance, the Content owner, the
/// blob authority, and each listed history identity.
fn history_index(
    document: DocumentId,
    history: &[koru_store_core::bootstrap::Identity],
) -> koru_store_core::bootstrap::VerifiedIndex {
    history_index_with(document, history, &[]).verify().unwrap()
}

fn history_index_with(
    document: DocumentId,
    history: &[koru_store_core::bootstrap::Identity],
    others: &[DocumentId],
) -> koru_store_core::bootstrap::Index {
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
            identity: Identity::BlobAuthority,
            descriptor: None,
            application_kind: None,
            position: Digest([5; 32]),
        },
    ];
    for owner in std::iter::once(&document).chain(others) {
        entries.push(Entry {
            identity: Identity::Current { document: *owner },
            descriptor: descriptor(*owner, ResourceKind::Content, 1),
            application_kind: kind.clone(),
            position: Digest([4; 32]),
        });
    }
    for identity in history {
        let owner = match identity {
            Identity::HistoryVersion { document, .. }
            | Identity::HistoryMarker { document, .. } => *document,
            _ => document,
        };
        entries.push(Entry {
            identity: identity.clone(),
            descriptor: descriptor(owner, ResourceKind::Content, 1),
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
}

#[test]
fn bootstrap_history_seal_refuses_extra_unnamed_misattributed_retimed_and_repinned_rows() {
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
    let refusal = |index: &koru_store_core::bootstrap::VerifiedIndex| {
        let error = validate_history_set(&workspace.connection, index).unwrap_err();
        // A set mismatch is this stage's own state; a content rule judges
        // what the sender sent.
        let local = [VERSIONS_DIFFER, MARKERS_DIFFER].contains(&error.message());
        assert_eq!(
            error.code(),
            if local {
                Code::CorruptState
            } else {
                Code::CrdtRejected
            },
            "{}",
            error.message()
        );
        error.message().to_owned()
    };
    let sql = |statement: &str, id: String| {
        workspace.connection.execute(statement, [id]).unwrap();
    };
    // Nothing installed yet: the indexed rows are missing.
    assert_eq!(refusal(&exact), VERSIONS_DIFFER);
    install_version(&workspace.connection, &version).unwrap();
    install_marker(&workspace.connection, &marker).unwrap();
    validate_history_set(&workspace.connection, &exact).unwrap();

    // An extra marker nobody indexed, otherwise a valid row.
    let extra = HistoryEntryId::new();
    workspace.connection.execute("INSERT INTO document_history(id,document_id,version_id,reason,recorded_at,pinned) VALUES(?1,?2,?3,'manual',4567,1)", params![extra.to_storage(), document.to_storage(), version.id.to_storage()]).unwrap();
    assert_eq!(refusal(&exact), MARKERS_DIFFER);
    sql(
        "DELETE FROM document_history WHERE id=?1",
        extra.to_storage(),
    );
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
    assert_eq!(refusal(&exact), VERSIONS_DIFFER);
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
    assert_eq!(refusal(&listed), UNNAMED_VERSION);
    sql(
        "DELETE FROM document_versions WHERE id=?1",
        unmarked.id.to_storage(),
    );
    validate_history_set(&workspace.connection, &exact).unwrap();

    // An indexed marker id installed under another document.
    let elsewhere = DocumentId::new();
    sql(
        "INSERT INTO loro_documents(id,kind,latest_checkpoint_seq,version_vector,frontiers,updated_at) VALUES(?1,'document',NULL,x'',x'',1)",
        elsewhere.to_storage(),
    );
    let moved = |to: DocumentId| {
        workspace
            .connection
            .execute(
                "UPDATE document_history SET document_id=?1 WHERE id=?2",
                params![to.to_storage(), marker.id.to_storage()],
            )
            .unwrap();
    };
    moved(elsewhere);
    assert_eq!(refusal(&exact), MARKERS_DIFFER);
    moved(document);
    validate_history_set(&workspace.connection, &exact).unwrap();

    // A version whose capture time no naming marker recorded.
    sql(
        "UPDATE document_versions SET captured_at=1 WHERE id=?1",
        version.id.to_storage(),
    );
    assert_eq!(refusal(&exact), CAPTURE_TIME);
    sql(
        "UPDATE document_versions SET captured_at=4567 WHERE id=?1",
        version.id.to_storage(),
    );
    validate_history_set(&workspace.connection, &exact).unwrap();

    // A marker whose pinned flag is not what its reason implies.
    sql(
        "UPDATE document_history SET pinned=0 WHERE id=?1",
        marker.id.to_storage(),
    );
    assert_eq!(refusal(&exact), PINNED);
    sql(
        "UPDATE document_history SET pinned=1 WHERE id=?1",
        marker.id.to_storage(),
    );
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
    let refused = install_marker(&workspace.connection, &foreign).unwrap_err();
    assert_eq!(refused.code(), Code::VersionUnavailable);
    assert_eq!(refused.message(), MARKER_VERSION);
    assert_eq!(workspace.connection.total_changes(), changes);
    assert!(workspace.history_entry(foreign.id).unwrap().is_none());
    install_marker(&workspace.connection, &marker).unwrap();
}

/// Review W9, gap one: one version id listed under two documents. The Index
/// rule refuses such an index before any resource is read, and replay refuses
/// the second resource on its own because the id's held row differs.
#[test]
fn one_version_id_under_two_documents_is_refused_by_the_index_and_by_replay() {
    use koru_store_core::bootstrap::Identity;
    let workspace = SqliteWorkspace::in_memory().unwrap();
    let (version, marker) = history_rows(&workspace);
    let first = version.document;
    let second = DocumentId::new();
    workspace.connection.execute("INSERT INTO loro_documents(id,kind,latest_checkpoint_seq,version_vector,frontiers,updated_at) VALUES(?1,'document',NULL,x'',x'',1)", [second.to_storage()]).unwrap();
    let forged = history_index_with(
        first,
        &[
            Identity::HistoryVersion {
                document: first,
                version: version.id,
            },
            Identity::HistoryMarker {
                document: first,
                entry: marker.id,
            },
            Identity::HistoryVersion {
                document: second,
                version: version.id,
            },
        ],
        &[second],
    );
    assert_eq!(forged.validate().unwrap_err().code(), Code::InvalidRequest);
    install_version(&workspace.connection, &version).unwrap();
    install_marker(&workspace.connection, &marker).unwrap();
    let mut moved = version.clone();
    moved.document = second;
    let refused = install_version(&workspace.connection, &moved).unwrap_err();
    assert_eq!(refused.code(), Code::IdempotencyConflict);
    assert_eq!(refused.message(), HELD_ROW_DIFFERS);
}

/// Review W9, item 2: a frontier respelled with a non-minimal peer varint
/// decodes to the same frontier, and both the replay's duplicate check and
/// UNIQUE(document_id, frontiers) compare bytes. The install refuses any
/// spelling other than Loro's own, so one state never holds two rows.
#[test]
fn a_respelled_frontier_never_installs_a_second_row_for_one_state() {
    let workspace = SqliteWorkspace::in_memory().unwrap();
    let (version, marker) = history_rows(&workspace);
    install_version(&workspace.connection, &version).unwrap();
    install_marker(&workspace.connection, &marker).unwrap();
    let frontiers = loro::Frontiers::decode(&version.frontiers).unwrap();
    let id = frontiers.iter().next().unwrap();
    // count 1, peer as a non-minimal varint, counter.
    let mut respelled = vec![1u8];
    let mut peer = id.peer;
    loop {
        let byte = (peer & 0x7f) as u8;
        peer >>= 7;
        if peer == 0 {
            respelled.extend_from_slice(&[byte | 0x80, 0]);
            break;
        }
        respelled.push(byte | 0x80);
    }
    respelled.push(((id.counter as u64) << 1) as u8);
    assert_eq!(loro::Frontiers::decode(&respelled).unwrap(), frontiers);
    let mut second = version.clone();
    second.id = DocumentVersionId::new();
    second.frontiers = respelled;
    let refused = install_version(&workspace.connection, &second).unwrap_err();
    assert_eq!(refused.code(), Code::CrdtRejected);
    assert_eq!(
        refused.message(),
        "a saved version's clock is not Loro's own spelling"
    );
    let rows: i64 = workspace
        .connection
        .query_row(
            "SELECT COUNT(*) FROM document_versions WHERE document_id=?1",
            [version.document.to_storage()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(rows, 1);
}

/// Review W9, item 4, the repository half: the seal's set check reads each
/// table once and compares in memory. Measurement only.
#[test]
#[ignore = "measurement: repository history set check against history size"]
fn bootstrap_history_set_check_is_near_linear_in_history_size() {
    use koru_store_core::bootstrap::Identity;
    let mut rows = Vec::new();
    for n in [8_000u32, 128_000] {
        let mut workspace = SqliteWorkspace::in_memory().unwrap();
        let document = DocumentId::new();
        workspace.connection.execute("INSERT INTO loro_documents(id,kind,latest_checkpoint_seq,version_vector,frontiers,updated_at) VALUES(?1,'document',NULL,x'',x'',1)", [document.to_storage()]).unwrap();
        let mut identities = Vec::new();
        let tx = workspace.connection.transaction().unwrap();
        for i in 0..n {
            let version = DocumentVersionId::new();
            let marker = HistoryEntryId::new();
            tx.execute("INSERT INTO document_versions(id,document_id,snapshot,version_vector,frontiers,checksum,captured_at) VALUES(?1,?2,x'00',x'00',?3,'c',?4)", params![version.to_storage(), document.to_storage(), i.to_le_bytes().to_vec(), i64::from(i)]).unwrap();
            tx.execute("INSERT INTO document_history(id,document_id,version_id,reason,recorded_at,pinned) VALUES(?1,?2,?3,'manual',?4,1)", params![marker.to_storage(), document.to_storage(), version.to_storage(), i64::from(i)]).unwrap();
            identities.push(Identity::HistoryVersion { document, version });
            identities.push(Identity::HistoryMarker {
                document,
                entry: marker,
            });
        }
        tx.commit().unwrap();
        let index = history_index(document, &identities);
        let started = std::time::Instant::now();
        validate_history_set(&workspace.connection, &index).unwrap();
        let elapsed = started.elapsed();
        eprintln!("versions={n} markers={n}: validate_history_set {elapsed:?}");
        rows.push(elapsed);
    }
    // 16x the history; a quadratic check would cost about 256x.
    assert!(rows[1] < rows[0] * 64, "{rows:?}");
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
