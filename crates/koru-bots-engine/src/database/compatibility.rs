// SPDX-License-Identifier: MPL-2.0
//! Later writers can add work this reader cannot safely resume, even on
//! the same schema. Check before recovery, persistent pragmas or migration.
use super::{Connection, DATABASE_NAME, Error};
use koru_sqlite::OpenError;

fn storage(_: rusqlite::Error) -> OpenError {
    OpenError::Storage {
        database: DATABASE_NAME,
        operation: "check Bot compatibility in",
        detail: "cannot inspect pending work".into(),
    }
}

pub(crate) fn preflight(c: &Connection) -> Result<(), OpenError> {
    let version: i64 = c
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .map_err(storage)?;
    if version < 10 {
        return Ok(());
    }
    // An independently built schema 10 can have a different set of columns.
    // Version 9 is the last version with a single unambiguous layout.
    let unsupported = OpenError::SchemaTooNew {
        database: DATABASE_NAME,
        discovered: version,
        supported: 9,
    };
    let layout: bool = c
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('bots') WHERE name='scope')
         AND EXISTS(SELECT 1 FROM pragma_table_info('questions') WHERE name='answered_at_ms')
         AND EXISTS(SELECT 1 FROM pragma_table_info('routines') WHERE name='importance')",
            [],
            |r| r.get(0),
        )
        .map_err(storage)?;
    if !layout {
        return Err(unsupported);
    }
    let count = |sql| {
        c.query_row(sql, [], |r| r.get::<_, u64>(0))
            .map_err(storage)
    };
    let bots = count("SELECT count(*) FROM bots WHERE scope <> 'workspace'")?;
    let messages = count(
        "SELECT count(DISTINCT m.id) FROM inbox i JOIN messages m ON m.id=i.message
        WHERE json_type(CAST(m.payload AS TEXT),'$.workspace') IS NOT NULL",
    )?;
    let turns = count(
        "SELECT count(*) FROM turns WHERE state NOT IN ('answered','stopped')
        AND (json_type(CAST(details AS TEXT),'$.workspace') IS NOT NULL
          OR json_type(CAST(details AS TEXT),'$.reach') IS NOT NULL)",
    )?;
    // Check the actual persisted intent with the same decoder as recovery.
    // An operation may belong to an ordinary Bot after a change of scope.
    let mut query = c
        .prepare("SELECT state,intent FROM operations WHERE state NOT IN ('applied','refused')")
        .map_err(storage)?;
    let mut operations = 0_u64;
    let mut rows = query.query([]).map_err(storage)?;
    while let Some(row) = rows.next().map_err(storage)? {
        if !matches!(
            row.get::<_, String>(0).map_err(storage)?.as_str(),
            "recorded" | "leased" | "unresolved"
        ) || !crate::operations::understands_intent(&row.get::<_, Vec<u8>>(1).map_err(storage)?)
        {
            operations += 1;
        }
    }
    if bots + messages + turns + operations > 0 {
        tracing::warn!(target: "koru_bots::scope", bots, messages, turns, operations, "unsupported Bot work");
        return Err(unsupported);
    }
    Ok(())
}

/// A stopped request can return to the inbox after a successful open.
/// Test the durable message even when a resumed delivery would reuse input.
pub(crate) fn check_message(c: &Connection, message: &str) -> Result<(), Error> {
    let foreign: bool = c.query_row(
        "SELECT json_type(CAST(payload AS TEXT),'$.workspace') IS NOT NULL FROM messages WHERE id=?1",
        [message], |r| r.get(0),
    )?;
    if foreign {
        return Err(Error::SchemaTooNew);
    }
    Ok(())
}
