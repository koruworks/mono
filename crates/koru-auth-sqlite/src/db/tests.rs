// SPDX-License-Identifier: MPL-2.0

//! The open sequence: the schema from empty, a schema 1 database walked
//! forward, an idempotent reopen, and a newer database refused before
//! anything about it is changed.

use rusqlite::Connection;

use super::*;

const SCHEMA_ONE_OBJECTS: &[&str] = &[
    "workspace",
    "workspace_one_live",
    "reference",
    "fact",
    "command",
];

const SCHEMA_TWO_OBJECTS: &[&str] = &["operation", "operation_scope", "untold_removal"];

fn has_object(connection: &Connection, object: &str) -> bool {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = ?1)",
            [object],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn a_fresh_database_is_at_the_current_schema_with_every_object() {
    let connection = open_in_memory().unwrap();
    assert_eq!(user_version(&connection).unwrap(), AUTH_SCHEMA_VERSION);
    for object in SCHEMA_ONE_OBJECTS.iter().chain(SCHEMA_TWO_OBJECTS) {
        assert!(
            has_object(&connection, object),
            "missing schema object {object}"
        );
    }
    let synchronous: i64 = connection
        .query_row("PRAGMA synchronous", [], |row| row.get(0))
        .unwrap();
    assert_eq!(synchronous, 2, "FULL: an accepted fact is on the disk");
    let foreign_keys: i64 = connection
        .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
        .unwrap();
    assert_eq!(foreign_keys, 1);
}

#[test]
fn nothing_derived_has_a_table() {
    let connection = open_in_memory().unwrap();
    let mut statement = connection
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap();
    let tables: Vec<String> = statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    // `operation` holds decided admissions as signed bytes, not anything
    // derived from them; `untold_removal` a choice of this device's own.
    assert_eq!(
        tables,
        [
            "command",
            "fact",
            "operation",
            "reference",
            "untold_removal",
            "workspace"
        ]
    );
}

/// A database stamped 1 by the build before schema 2, made by that build's
/// own migration, opens through the production sequence: 037 alone runs (a
/// second 036 would fail on its existing tables), the stamp becomes 2, and
/// every row it held is still there.
#[test]
fn a_schema_one_database_walks_forward_to_two_by_037_alone_keeping_its_rows() {
    assert_eq!(AUTH_SCHEMA_VERSION, 2);
    assert_eq!(
        (MIGRATIONS[1].to, MIGRATIONS[1].name),
        (2, "037_auth_operation.sql")
    );
    let mut connection = Connection::open_in_memory().unwrap();
    connection.execute_batch(MIGRATIONS[0].sql).unwrap();
    connection.pragma_update(None, "user_version", 1).unwrap();
    connection
        .execute(
            "INSERT INTO workspace
               (workspace_id, governance_id, genesis_id, genesis, format, state)
             VALUES (zeroblob(16), zeroblob(16), zeroblob(32), x'00', 3, 'active')",
            [],
        )
        .unwrap();
    for object in SCHEMA_TWO_OBJECTS {
        assert!(
            !has_object(&connection, object),
            "{object} exists at schema 1"
        );
    }
    prepare(&mut connection).unwrap();
    assert_eq!(user_version(&connection).unwrap(), 2);
    for object in SCHEMA_ONE_OBJECTS.iter().chain(SCHEMA_TWO_OBJECTS) {
        assert!(
            has_object(&connection, object),
            "missing {object} after the walk forward"
        );
    }
    let rows: i64 = connection
        .query_row("SELECT count(*) FROM workspace", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 1, "the walk forward kept the rows");
    // Opening again runs nothing more.
    prepare(&mut connection).unwrap();
    assert_eq!(user_version(&connection).unwrap(), 2);
}

#[test]
fn opening_again_changes_nothing() {
    let name = MemoryName::fresh("auth-reopen");
    let first = open_memory(&name).unwrap();
    first
        .execute(
            "INSERT INTO workspace
               (workspace_id, governance_id, genesis_id, genesis, format, state)
             VALUES (zeroblob(16), zeroblob(16), zeroblob(32), x'00', 3, 'active')",
            [],
        )
        .unwrap();
    let second = open_memory(&name).unwrap();
    assert_eq!(user_version(&second).unwrap(), AUTH_SCHEMA_VERSION);
    let rows: i64 = second
        .query_row("SELECT count(*) FROM workspace", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 1);
}

#[test]
fn a_database_stamped_by_a_newer_build_is_refused_untouched() {
    let mut connection = Connection::open_in_memory().unwrap();
    connection
        .pragma_update(None, "user_version", AUTH_SCHEMA_VERSION + 1)
        .unwrap();
    assert_eq!(
        prepare(&mut connection),
        Err(OpenError::SchemaTooNew {
            database: crate::DATABASE_FILE,
            discovered: AUTH_SCHEMA_VERSION + 1,
            supported: AUTH_SCHEMA_VERSION,
        })
    );
    assert!(!has_object(&connection, "workspace"));
}

#[test]
fn the_schema_refuses_what_the_approved_design_refuses() {
    let connection = open_in_memory().unwrap();
    let insert = |format: i64, state: &str, workspace: u8, genesis: u8| {
        connection.execute(
            "INSERT INTO workspace
               (workspace_id, governance_id, genesis_id, genesis, format, state)
             VALUES (?1, zeroblob(16), ?2, x'00', ?3, ?4)",
            rusqlite::params![vec![workspace; 16], vec![genesis; 32], format, state],
        )
    };
    assert!(insert(2, "active", 1, 1).is_err(), "format 3 only");
    assert!(insert(3, "open", 1, 1).is_err(), "a closed state set");
    insert(3, "pending", 1, 1).unwrap();
    assert!(
        insert(3, "active", 1, 2).is_err(),
        "one live governance per workspace"
    );
    insert(3, "retired", 1, 3).unwrap();
    insert(3, "active", 2, 1).unwrap();
    assert!(
        connection
            .execute(
                "INSERT INTO fact (scope, fact_id, bytes, revision)
                 VALUES (999, zeroblob(32), x'00', 0)",
                [],
            )
            .is_err(),
        "a fact belongs to a stored workspace"
    );
    let operation = |scope: i64, kind: &str, incarnation: usize| {
        connection.execute(
            "INSERT INTO operation (fact_id, scope, kind, batch, incarnation)
             VALUES (randomblob(32), ?1, ?2, x'00', zeroblob(?3))",
            rusqlite::params![scope, kind, incarnation],
        )
    };
    assert!(
        operation(999, "admission", 16).is_err(),
        "an operation belongs to a stored workspace"
    );
    assert!(
        operation(1, "first_share", 16).is_err(),
        "admissions only: a first share is the pending state"
    );
    assert!(operation(1, "admission", 8).is_err(), "a whole incarnation");
    operation(1, "admission", 16).unwrap();
    let untold = |scope: i64, profile: usize, generation: usize| {
        connection.execute(
            "INSERT INTO untold_removal (scope, profile_id, generation)
             VALUES (?1, zeroblob(?2), zeroblob(?3))",
            rusqlite::params![scope, profile, generation],
        )
    };
    assert!(untold(999, 16, 33).is_err(), "a stored workspace's member");
    assert!(untold(1, 15, 33).is_err(), "a whole Profile id");
    assert!(untold(1, 16, 32).is_err(), "a tag and a fact id");
    untold(1, 16, 33).unwrap();
}
