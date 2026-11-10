// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_device::DeviceSigningKey;
use koru_store_core::{
    ProfileId, WorkspaceId,
    creation::{Allocation, Intent, Request, Retry, Seal, WorkspaceFields},
    manifest::Manifest,
    profile_units::binding::DeviceIdentity,
};

fn fixture() -> Preparation {
    let key = DeviceSigningKey::from_secret_bytes([7; 32]);
    let issuer = DeviceIdentity {
        device: *uuid::Uuid::new_v4().as_bytes(),
        public_key: *key.public_key().as_bytes(),
        endpoint: [8; 32],
    };
    let request = Request {
        retry: Retry {
            operation: uuid::Uuid::new_v4(),
            issuer,
        },
        intent: Intent {
            profile: ProfileId::new(),
            welcome: None,
            workspace: WorkspaceFields {
                name: "Original".into(),
                icon: None,
                color: None,
            },
        },
    };
    let allocation = Allocation {
        operation: request.retry.operation,
        issuer,
        request_digest: request.intent.digest().unwrap(),
        workspace: WorkspaceId::new(),
        manifest: DocumentId::new(),
        placement: uuid::Uuid::new_v4(),
        created_at_ms: 100,
    };
    let signature = key
        .sign_message(&allocation.canonical().unwrap())
        .as_bytes()
        .to_vec();
    let seal = Seal {
        allocation,
        signature,
    };
    let manifest = Manifest::create(
        seal.allocation.workspace,
        "Original",
        Timestamp::from_millis(100),
    )
    .unwrap();
    let batch = UpdateBatch {
        document: seal.allocation.manifest,
        updates: vec![manifest.export_all_updates().unwrap()],
        version_vector: manifest.version().encode(),
        frontiers: manifest.frontiers().encode(),
        received_at: Timestamp::from_millis(100),
        origins: vec![UpdateOrigin::Store],
    };
    Preparation {
        request,
        seal,
        manifest: batch,
    }
}

#[test]
fn initial_manifest_none_appearance_accepts_actual_null_encoding_and_refuses_wrong_types() {
    let mut preparation = fixture();
    // The older absence representation is supported too.
    preparation.validate().unwrap();
    let manifest = Manifest::from_snapshot(&preparation.manifest.updates[0]).unwrap();
    manifest.set_appearance(None, None, false, false).unwrap();
    preparation.manifest.updates = vec![manifest.export_all_updates().unwrap()];
    preparation.manifest.version_vector = manifest.version().encode();
    preparation.manifest.frontiers = manifest.frontiers().encode();
    preparation.validate().unwrap();
    for key in ["icon", "color"] {
        let actual = loro::LoroDoc::new();
        actual.import(&preparation.manifest.updates[0]).unwrap();
        assert!(matches!(
            actual.get_map("meta").get(key),
            Some(loro::ValueOrContainer::Value(loro::LoroValue::Null))
        ));
        for value in [
            loro::LoroValue::Bool(false),
            loro::LoroValue::I64(0),
            loro::LoroValue::String("unexpected".into()),
        ] {
            let doc = loro::LoroDoc::new();
            doc.import(&preparation.manifest.updates[0]).unwrap();
            doc.get_map("meta").insert(key, value).unwrap();
            doc.commit();
            let mut corrupt = preparation.clone();
            corrupt.manifest.updates = vec![doc.export(loro::ExportMode::snapshot()).unwrap()];
            corrupt.manifest.version_vector = doc.oplog_vv().encode();
            corrupt.manifest.frontiers = doc.oplog_frontiers().encode();
            assert!(corrupt.validate().is_err(), "{key}");
        }
        let doc = loro::LoroDoc::new();
        doc.import(&preparation.manifest.updates[0]).unwrap();
        doc.get_map("meta")
            .insert_container(key, loro::LoroMap::new())
            .unwrap();
        doc.commit();
        let mut corrupt = preparation.clone();
        corrupt.manifest.updates = vec![doc.export(loro::ExportMode::snapshot()).unwrap()];
        corrupt.manifest.version_vector = doc.oplog_vv().encode();
        corrupt.manifest.frontiers = doc.oplog_frontiers().encode();
        assert!(corrupt.validate().is_err(), "container at {key}");
    }
}

fn count(repo: &SqliteWorkspace, table: &str) -> i64 {
    repo.connection
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

#[test]
fn actual_manifest_and_seal_commit_together_and_restart_retry_preserves_later_edits() {
    let preparation = fixture();
    let mut repo = SqliteWorkspace::in_memory().unwrap();
    assert_eq!(
        repo.prepare_creation(&preparation).unwrap(),
        PreparationStatus::Prepared
    );
    assert_eq!(count(&repo, "workspace_creation_custody"), 1);
    assert_eq!(count(&repo, "loro_documents"), 1);
    assert_eq!(
        repo.updates_after(preparation.manifest.document, None)
            .unwrap()[0]
            .bytes,
        preparation.manifest.updates[0]
    );
    let manifest = Manifest::from_snapshot(&preparation.manifest.updates[0]).unwrap();
    let before = manifest.version();
    manifest.set_name("Renamed after publication").unwrap();
    repo.commit_updates(&UpdateBatch {
        document: preparation.manifest.document,
        updates: vec![manifest.export_updates_since(&before).unwrap()],
        version_vector: manifest.version().encode(),
        frontiers: manifest.frontiers().encode(),
        received_at: Timestamp::from_millis(200),
        origins: vec![UpdateOrigin::Store],
    })
    .unwrap();
    let bytes = repo
        .updates_after(preparation.manifest.document, None)
        .unwrap()
        .into_iter()
        .map(|u| u.bytes)
        .collect::<Vec<_>>();
    let mut restarted = SqliteWorkspace::from_connection(repo.connection).unwrap();
    assert_eq!(
        restarted.prepare_creation(&preparation).unwrap(),
        PreparationStatus::Replayed
    );
    assert_eq!(
        restarted
            .updates_after(preparation.manifest.document, None)
            .unwrap()
            .into_iter()
            .map(|u| u.bytes)
            .collect::<Vec<_>>(),
        bytes
    );
    let mut changed = preparation.clone();
    changed.request.intent.workspace.name = "Different request".into();
    assert_eq!(
        restarted.prepare_creation(&changed).unwrap_err().code,
        Code::IdempotencyConflict
    );
}

#[test]
fn commit_failure_rolls_back_manifest_position_journal_and_seal_then_retry_works() {
    let preparation = fixture();
    let mut repo = SqliteWorkspace::in_memory().unwrap();
    repo.connection.execute_batch("CREATE TABLE commit_parent(id INTEGER PRIMARY KEY);
        CREATE TABLE commit_child(id INTEGER REFERENCES commit_parent(id) DEFERRABLE INITIALLY DEFERRED);
        CREATE TRIGGER fail_creation_commit AFTER INSERT ON workspace_creation_custody
        BEGIN INSERT INTO commit_child VALUES(1); END;").unwrap();
    let error = repo.prepare_creation(&preparation).unwrap_err();
    assert!(error.message().contains("FOREIGN KEY"), "{error:?}");
    for table in [
        "workspace_creation_custody",
        "loro_documents",
        "loro_updates",
        "commit_child",
    ] {
        assert_eq!(count(&repo, table), 0, "{table}");
    }
    repo.connection
        .execute_batch("DROP TRIGGER fail_creation_commit")
        .unwrap();
    assert_eq!(
        repo.prepare_creation(&preparation).unwrap(),
        PreparationStatus::Prepared
    );
}

#[test]
fn unknown_retained_rows_are_not_discarded_or_made_into_a_new_workspace() {
    let preparation = fixture();
    let mut repo = SqliteWorkspace::in_memory().unwrap();
    repo.connection.execute("INSERT INTO blob_origins(hash,origin_device,recorded_at) VALUES('retained','private-origin',42)", []).unwrap();
    assert_eq!(
        repo.prepare_creation(&preparation).unwrap_err().code,
        Code::WorkspaceExists
    );
    assert_eq!(count(&repo, "blob_origins"), 1);
    assert_eq!(count(&repo, "workspace_creation_custody"), 0);
    assert_eq!(count(&repo, "loro_documents"), 0);
}

#[test]
fn immutable_receipt_cannot_be_replaced_and_corrupt_index_cannot_bless_replay() {
    let preparation = fixture();
    let mut repo = SqliteWorkspace::in_memory().unwrap();
    repo.prepare_creation(&preparation).unwrap();
    for sql in [
        "DELETE FROM workspace_creation_custody",
        "UPDATE workspace_creation_custody SET workspace_id = 'other'",
        "INSERT OR REPLACE INTO workspace_creation_custody SELECT * FROM workspace_creation_custody",
    ] {
        assert!(repo.connection.execute(sql, []).is_err());
    }
    repo.connection
        .execute_batch(
            "DROP TRIGGER workspace_creation_custody_no_update;
        UPDATE workspace_creation_custody SET manifest_id = 'corrupt';",
        )
        .unwrap();
    assert_eq!(
        repo.prepare_creation(&preparation).unwrap_err().code,
        Code::IdempotencyConflict
    );
    assert_eq!(count(&repo, "loro_documents"), 1);
}

#[test]
fn invalid_or_partial_manifest_never_receives_a_custody_row() {
    for attack in 0..3 {
        let mut preparation = fixture();
        match attack {
            0 => preparation.manifest.document = DocumentId::new(),
            1 => preparation.manifest.version_vector.clear(),
            _ => preparation.manifest.updates[0] = b"not Loro".to_vec(),
        }
        let mut repo = SqliteWorkspace::in_memory().unwrap();
        assert!(repo.prepare_creation(&preparation).is_err());
        assert_eq!(count(&repo, "workspace_creation_custody"), 0);
        assert_eq!(count(&repo, "loro_documents"), 0);
    }
}

#[test]
fn version_fifteen_migrates_without_backfilling_custody_and_old_reader_refuses() {
    let mut connection = db::open_in_memory().unwrap();
    let old = &MIGRATIONS[..MIGRATIONS.iter().position(|m| m.to == 16).unwrap()];
    db::migrate(&mut connection, "workspace.db", old, 15).unwrap();
    connection.execute("INSERT INTO blob_origins(hash,origin_device,recorded_at) VALUES('retained','origin',1)", []).unwrap();
    let mut repo = SqliteWorkspace::from_connection(connection).unwrap();
    assert_eq!(
        repo.schema_version().unwrap(),
        koru_store_core::version::WORKSPACE_SCHEMA_VERSION
    );
    assert_eq!(count(&repo, "blob_origins"), 1);
    assert_eq!(count(&repo, "workspace_creation_custody"), 0);
    assert_eq!(
        db::migrate(&mut repo.connection, "workspace.db", old, 15)
            .unwrap_err()
            .code,
        Code::SchemaTooNew
    );
    repo.connection
        .pragma_update(
            None,
            "user_version",
            koru_store_core::version::WORKSPACE_SCHEMA_VERSION + 1,
        )
        .unwrap();
    assert!(SqliteWorkspace::from_connection(repo.connection).is_err());
}

#[test]
fn unknown_future_and_erased_shared_manifest_history_never_prepare() {
    for attack in 0..4 {
        let mut preparation = fixture();
        let doc = loro::LoroDoc::new();
        doc.import(&preparation.manifest.updates[0]).unwrap();
        match attack {
            0 => {
                doc.get_map("unknown")
                    .insert("bytes", "private canary")
                    .unwrap();
            }
            1 => {
                doc.get_map("meta").insert("schema_version", 99).unwrap();
            }
            2 => {
                doc.get_map("meta")
                    .insert("shared_genesis", "canary")
                    .unwrap();
                doc.commit();
                doc.get_map("meta").delete("shared_genesis").unwrap();
            }
            _ => {
                doc.get_map("meta").insert("icon", 42).unwrap();
            }
        }
        doc.commit();
        preparation.manifest.updates = vec![doc.export(loro::ExportMode::all_updates()).unwrap()];
        preparation.manifest.version_vector = doc.oplog_vv().encode();
        preparation.manifest.frontiers = doc.oplog_frontiers().encode();
        let mut repo = SqliteWorkspace::in_memory().unwrap();
        assert!(repo.prepare_creation(&preparation).is_err());
        assert_eq!(count(&repo, "workspace_creation_custody"), 0);
        assert_eq!(count(&repo, "loro_documents"), 0);
    }
}

#[test]
fn equivalent_position_encodings_are_compared_semantically() {
    // Loro's pinned postcard map/ID-vector codecs accept either pair order.
    // Encode independently, then assert decode equality before exercising SQL.
    fn varint(out: &mut Vec<u8>, mut n: u64) {
        while n >= 128 {
            out.push((n as u8 & 127) | 128);
            n >>= 7;
        }
        out.push(n as u8);
    }
    fn pairs(values: &[(u64, i32)]) -> Vec<u8> {
        let mut bytes = Vec::new();
        varint(&mut bytes, values.len() as u64);
        for &(peer, counter) in values {
            varint(&mut bytes, peer);
            varint(&mut bytes, ((counter << 1) ^ (counter >> 31)) as u32 as u64);
        }
        bytes
    }
    let mut preparation = fixture();
    let source = loro::LoroDoc::new();
    source.import(&preparation.manifest.updates[0]).unwrap();
    let snapshot = source.export(loro::ExportMode::snapshot()).unwrap();
    for peer in [7, 8] {
        let fork = loro::LoroDoc::new();
        fork.import(&snapshot).unwrap();
        fork.set_peer_id(peer).unwrap();
        fork.get_map("meta").insert("name", "temporary").unwrap();
        fork.commit();
        fork.get_map("meta").insert("name", "Original").unwrap();
        fork.commit();
        source
            .import(&fork.export(loro::ExportMode::all_updates()).unwrap())
            .unwrap();
    }
    let vv = source.oplog_vv();
    let mut entries = vv
        .iter()
        .map(|(&peer, &counter)| (peer, counter))
        .collect::<Vec<_>>();
    entries.sort();
    let first = pairs(&entries);
    entries.reverse();
    let second = pairs(&entries);
    assert_ne!(first, second);
    assert_eq!(loro::VersionVector::decode(&first).unwrap(), vv);
    assert_eq!(loro::VersionVector::decode(&second).unwrap(), vv);
    preparation.manifest.version_vector = if first == vv.encode() { second } else { first };
    assert_ne!(preparation.manifest.version_vector, vv.encode());
    let frontiers = source.oplog_frontiers();
    let mut ids = frontiers
        .iter()
        .map(|id| (id.peer, id.counter))
        .collect::<Vec<_>>();
    assert_eq!(ids.len(), 2);
    ids.sort();
    ids.reverse();
    preparation.manifest.frontiers = pairs(&ids);
    assert_eq!(
        loro::Frontiers::decode(&preparation.manifest.frontiers).unwrap(),
        frontiers
    );
    assert_ne!(preparation.manifest.frontiers, frontiers.encode());
    preparation.manifest.updates = vec![source.export(loro::ExportMode::all_updates()).unwrap()];
    let mut repo = SqliteWorkspace::in_memory().unwrap();
    assert_eq!(
        repo.prepare_creation(&preparation).unwrap(),
        PreparationStatus::Prepared
    );
}
