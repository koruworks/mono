// SPDX-License-Identifier: MPL-2.0

//! The open sequence: the schema from empty, an idempotent reopen, and a
//! newer database refused before anything about it is changed.

use rusqlite::Connection;

use super::*;

const SCHEMA_ONE_OBJECTS: &[&str] = &[
    "workspace",
    "workspace_one_live",
    "reference",
    "fact",
    "command",
];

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
fn a_fresh_database_is_at_schema_one_with_every_object() {
    let connection = open_in_memory().unwrap();
    assert_eq!(user_version(&connection).unwrap(), AUTH_SCHEMA_VERSION);
    for object in SCHEMA_ONE_OBJECTS {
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
    assert_eq!(tables, ["command", "fact", "reference", "workspace"]);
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
}
