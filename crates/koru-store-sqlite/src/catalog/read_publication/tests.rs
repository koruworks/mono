// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn changed_private_removal_attempt_is_not_an_unchanged_original_basis() {
    let mut catalog = SqliteCatalog::in_memory().unwrap();
    let at = Timestamp::from_millis(1);
    let owner = Profile::new("Owner", Locale::default(), at).unwrap();
    catalog.put_profile(&owner).unwrap();
    let workspace = Workspace::new(owner.id, "Workspace", at).unwrap();
    catalog.put_workspace(&workspace).unwrap();
    let document = DocumentId::new();
    let (_, original) = catalog.original_read_basis(workspace.id, document).unwrap();
    catalog
        .connection
        .execute(
            "INSERT INTO store_state(key,value) VALUES(?1,?2)",
            params![
                koru_store_core::profile_removal::removal_key(owner.id),
                "original-attempt"
            ],
        )
        .unwrap();
    let (_, begun) = catalog.original_read_basis(workspace.id, document).unwrap();
    assert_ne!(original, begun);
    catalog
        .connection
        .execute(
            "UPDATE store_state SET value='changed-attempt' WHERE key=?1",
            [koru_store_core::profile_removal::removal_key(owner.id)],
        )
        .unwrap();
    let (_, changed) = catalog.original_read_basis(workspace.id, document).unwrap();
    assert_ne!(begun, changed);
    assert!(
        catalog.profile(owner.id).unwrap().is_some(),
        "marker capture adds no suppression policy"
    );
}

#[test]
fn unrelated_dml_preserves_original_basis_but_same_base_overlay_replacement_does_not() {
    let mut catalog = SqliteCatalog::in_memory().unwrap();
    let workspace = WorkspaceId::new();
    let document = DocumentId::new();
    let (original, basis) = catalog.original_read_basis(workspace, document).unwrap();
    catalog
        .connection
        .execute(
            "INSERT INTO store_state(key,value) VALUES('read-probe','1')",
            [],
        )
        .unwrap();
    let (after, unchanged) = catalog.original_read_basis(workspace, document).unwrap();
    assert_ne!(original, after);
    assert_eq!(
        basis, unchanged,
        "unrelated activity must not force readmission"
    );
    let scope = root_catalog::local_user_scope(&catalog.connection).unwrap();
    let unit = CatalogUnitRef::Workspace { workspace };
    let overlay = RootCatalogOverlay {
        base_vv: vec![1],
        private_snapshot: vec![2],
        writer_peer_id: 7,
    };
    root_catalog::commit_root_catalog_overlay(&mut catalog.connection, scope, unit, &overlay)
        .unwrap();
    let (_, first) = catalog.original_read_basis(workspace, document).unwrap();
    let changed = RootCatalogOverlay {
        private_snapshot: vec![3],
        ..overlay
    };
    root_catalog::commit_root_catalog_overlay(&mut catalog.connection, scope, unit, &changed)
        .unwrap();
    let (_, second) = catalog.original_read_basis(workspace, document).unwrap();
    assert_ne!(
        first, second,
        "same base/writer does not identify an overlay"
    );
}

#[test]
fn own_dml_and_replace_invalidate_but_empty_publication_does_not() {
    let mut catalog = SqliteCatalog::in_memory().unwrap();
    catalog
        .connection
        .execute_batch("CREATE TABLE read_probe(id INTEGER PRIMARY KEY, bytes BLOB)")
        .unwrap();
    let original = catalog.read_observation().unwrap();
    catalog
        .connection
        .execute("INSERT INTO read_probe VALUES(1, x'01')", [])
        .unwrap();
    let inserted = catalog.read_observation().unwrap();
    assert_ne!(original, inserted);
    catalog
        .connection
        .execute("INSERT OR REPLACE INTO read_probe VALUES(1, x'02')", [])
        .unwrap();
    let replaced = catalog.read_observation().unwrap();
    assert_ne!(inserted, replaced);
    let mut sent = false;
    assert!(
        catalog
            .publish_at_observation(original, &mut || {
                sent = true;
                Ok(())
            })
            .is_err()
    );
    assert!(!sent);
    catalog
        .publish_at_observation(replaced, &mut || {
            sent = true;
            Ok(())
        })
        .unwrap();
    assert!(sent);
    assert_eq!(catalog.read_observation().unwrap(), replaced);
}

#[test]
fn another_catalog_connection_invalidates_the_original_observation() {
    let name = koru_sqlite::MemoryName::fresh("room-read-observation");
    let mut first = SqliteCatalog::in_named_memory(&name).unwrap();
    let second = SqliteCatalog::in_named_memory(&name).unwrap();
    first
        .connection
        .execute_batch("CREATE TABLE read_probe(id INTEGER PRIMARY KEY, bytes BLOB)")
        .unwrap();
    let before = first.read_observation().unwrap();
    second
        .connection
        .execute("INSERT INTO read_probe VALUES(1, x'01')", [])
        .unwrap();
    let after = first.read_observation().unwrap();
    assert_ne!(before.data_version, after.data_version);
    assert_eq!(before.total_changes, after.total_changes);
    assert!(
        first
            .publish_at_observation(before, &mut || panic!("stale publication"))
            .is_err()
    );
    first.publish_at_observation(after, &mut || Ok(())).unwrap();
    assert_eq!(first.read_observation().unwrap(), after);
    assert_ne!(first.read_incarnation, second.read_incarnation);
}
