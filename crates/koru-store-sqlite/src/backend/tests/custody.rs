// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn issued_opener_retains_partial_empty_old_and_unrelated_repositories_without_migration() {
    let backend = SqliteBackend::in_memory();
    for version in [
        0,
        15,
        WORKSPACE_SCHEMA_VERSION,
        WORKSPACE_SCHEMA_VERSION + 1,
    ] {
        let id = WorkspaceId::new();
        let name = koru_sqlite::MemoryName::fresh("incomplete-issued-workspace");
        let keeper = koru_sqlite::open_memory(&name).unwrap();
        keeper.execute_batch(&format!("CREATE TABLE retained(value TEXT); INSERT INTO retained VALUES('do not replace'); PRAGMA user_version={version};")).unwrap();
        backend
            .memory
            .as_ref()
            .unwrap()
            .held
            .lock()
            .unwrap()
            .insert(id, (name.clone(), keeper));
        assert!(backend.open_issued_workspace(id).is_err());
        let check = koru_sqlite::open_memory(&name).unwrap();
        assert_eq!(crate::db::user_version(&check).unwrap(), version);
        assert_eq!(
            check
                .query_row::<String, _, _>("SELECT value FROM retained", [], |row| row.get(0))
                .unwrap(),
            "do not replace"
        );
        assert_eq!(
            check
                .query_row::<i64, _, _>(
                    "SELECT COUNT(*) FROM sqlite_schema WHERE type='table'",
                    [],
                    |row| row.get(0)
                )
                .unwrap(),
            1
        );
    }
    let empty = WorkspaceId::new();
    let owned = backend.open_issued_workspace(empty).unwrap();
    assert_eq!(
        crate::db::user_version(owned.connection()).unwrap(),
        WORKSPACE_SCHEMA_VERSION
    );
    assert!(
        backend.open_issued_workspace(empty).is_err(),
        "an existing current empty schema is not a fresh claim"
    );
    assert!(
        backend
            .memory
            .as_ref()
            .unwrap()
            .held
            .lock()
            .unwrap()
            .contains_key(&empty)
    );
}

#[test]
fn concurrent_issued_openers_cannot_both_claim_initialization() {
    let backend = std::sync::Arc::new(SqliteBackend::in_memory());
    let id = WorkspaceId::new();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let workers = (0..2)
        .map(|_| {
            let backend = backend.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                barrier.wait();
                backend.open_issued_workspace(id).is_ok()
            })
        })
        .collect::<Vec<_>>();
    assert_eq!(
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .filter(|claimed| *claimed)
            .count(),
        1
    );
    assert!(
        backend.open_issued_workspace(id).is_err(),
        "dropping a fresh handle does not renew ownership"
    );
}

/// Explicit disposable native filesystem lane, never part of ordinary unit
/// tests. It checks directory claim/noncreating open semantics, not power loss.
#[cfg(feature = "disk-tests")]
#[test]
fn issued_native_opener_preserves_partial_directory_and_old_database() {
    let root = tempfile::tempdir().unwrap();
    let backend = SqliteBackend::new(root.path());
    let partial = WorkspaceId::new();
    let directory = backend.workspace_dir(partial);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join("retained.part"), b"incomplete preparation").unwrap();
    assert!(backend.open_issued_workspace(partial).is_err());
    assert!(!backend.workspace_db(partial).exists());
    assert_eq!(
        std::fs::read(directory.join("retained.part")).unwrap(),
        b"incomplete preparation"
    );
    let old = WorkspaceId::new();
    std::fs::create_dir(backend.workspace_dir(old)).unwrap();
    let connection = rusqlite::Connection::open(backend.workspace_db(old)).unwrap();
    connection.execute_batch("CREATE TABLE retained(value TEXT); INSERT INTO retained VALUES('old'); PRAGMA user_version=15;").unwrap();
    assert!(backend.open_issued_workspace(old).is_err());
    assert_eq!(crate::db::user_version(&connection).unwrap(), 15);
    assert_eq!(
        connection
            .query_row::<String, _, _>("SELECT value FROM retained", [], |row| row.get(0))
            .unwrap(),
        "old"
    );
    let fresh = WorkspaceId::new();
    let owned = backend.open_issued_workspace(fresh).unwrap();
    assert_eq!(
        crate::db::user_version(owned.connection()).unwrap(),
        WORKSPACE_SCHEMA_VERSION
    );
    drop(owned);
    assert!(backend.open_issued_workspace(fresh).is_err());
    assert!(backend.workspace_db(fresh).exists());
}
