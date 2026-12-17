// SPDX-License-Identifier: MPL-2.0

//! Where a Bot may act. Callers still check owner, lifecycle, participants
//! and the request's authority. Home projections also serve retained data.

use crate::Error;
use rusqlite::Connection;
use uuid::Uuid;

/// SQL fragments are constants. Only column names and bind slots appear in
/// the call sites, never values supplied by a person or a worker.
macro_rules! bot_workspace {
    (home $access:literal) => {
        concat!("json_extract(CAST(", $access, " AS TEXT),'$.workspace')")
    };
    // A retained Room can outlive every Bot that took part in it.
    (home_or_room) => {
        concat!("COALESCE(", bot_workspace!(home "b.access"), ",rf.workspace_id)")
    };
    (available $access:literal, $workspace:literal) => {
        bot_workspace!(@matches bot_workspace!(home $access), $workspace)
    };
    (available_or_room $workspace:literal) => {
        bot_workspace!(@matches bot_workspace!(home_or_room), $workspace)
    };
    (peers) => {
        bot_workspace!(@matches bot_workspace!(home "a.access"), bot_workspace!(home "b.access"))
    };
    (@matches $home:expr, $workspace:expr) => {
        concat!($home, "=", $workspace)
    };
}
pub(crate) use bot_workspace;

/// The optional list_bots selector confirms the calling Bot's home. Compare
/// parsed UUIDs here to keep accepting equivalent spellings of that UUID.
pub(crate) fn authorize_selector(c: &Connection, bot: Uuid, requested: Uuid) -> Result<(), Error> {
    let home: Option<String> = c
        .query_row(
            concat!(
                "SELECT ",
                bot_workspace!(home "access"),
                " FROM bots WHERE id=?1 AND lifecycle='active'"
            ),
            [bot.to_string()],
            |r| r.get(0),
        )
        .ok()
        .flatten();
    if home.as_deref().and_then(|s| Uuid::parse_str(s).ok()) != Some(requested) {
        return Err(Error::NotAllowed);
    }
    Ok(())
}
