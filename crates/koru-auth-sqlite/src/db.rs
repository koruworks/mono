// SPDX-License-Identifier: MPL-2.0

//! `auth.db`, opened through [`koru_sqlite`] — the one policy every Koru
//! database shares (stamp first, refuse a newer one, WAL and `FULL`,
//! forward-only steps).

use std::path::Path;

use koru_sqlite::{MemoryName, Migration, Schema};
use rusqlite::Connection;

pub use koru_sqlite::OpenError;

/// `auth.db`, held in `PRAGMA user_version`. Schema 1 is the DDL of
/// `crates/koru-auth-sqlite/migrations/036_auth_initial.sql`: Part A of the
/// approved auth schema (the fact repository). Schema 2 adds
/// `037_auth_operation.sql`: Part B, the decided admissions, and the
/// removals this device's member chose not to tell.
pub const AUTH_SCHEMA_VERSION: i64 = 2;

const MIGRATIONS: &[Migration] = &[
    Migration {
        to: 1,
        name: "036_auth_initial.sql",
        sql: include_str!("../migrations/036_auth_initial.sql"),
        columns: &[],
    },
    Migration {
        to: 2,
        name: "037_auth_operation.sql",
        sql: include_str!("../migrations/037_auth_operation.sql"),
        columns: &[],
    },
];

const SCHEMA: Schema = Schema {
    database: crate::DATABASE_FILE,
    understood: AUTH_SCHEMA_VERSION,
    migrations: MIGRATIONS,
};

pub(crate) fn open(path: &Path) -> Result<Connection, OpenError> {
    koru_sqlite::open(&SCHEMA, path)
}

pub(crate) fn open_in_memory() -> Result<Connection, OpenError> {
    koru_sqlite::open_in_memory(&SCHEMA)
}

/// Open or join the named in-memory database: the same schema path, and the
/// database outlives this connection while another holds the name.
pub(crate) fn open_memory(name: &MemoryName) -> Result<Connection, OpenError> {
    let mut connection = koru_sqlite::open_memory(name).map_err(|error| OpenError::Storage {
        database: crate::DATABASE_FILE,
        operation: "open in memory",
        detail: error.to_string(),
    })?;
    koru_sqlite::prepare(&SCHEMA, &mut connection)?;
    Ok(connection)
}

/// The whole open sequence on a connection already opened.
#[cfg(test)]
pub(crate) fn prepare(connection: &mut Connection) -> Result<(), OpenError> {
    koru_sqlite::prepare(&SCHEMA, connection)
}

#[cfg(test)]
pub(crate) fn user_version(connection: &Connection) -> Result<i64, OpenError> {
    koru_sqlite::user_version(crate::DATABASE_FILE, connection)
}

#[cfg(test)]
mod tests;
