// SPDX-License-Identifier: MPL-2.0
//! **Delete forever** (Steven, 2026-11-24): a Bot in Trash, or one of its
//! conversations in Trash, is removed with everything the engine kept for
//! it, in one transaction.
//!
//! What stays, by his decisions:
//! - the pages it made — they are the workspace's pages, not the engine's;
//! - its messages in a conversation another Bot still takes part in, which
//!   that Bot then holds; their sender names a Bot that no longer exists,
//!   and readers say so. Once no Bot is left in it, it goes too;
//! - the receipts of commands about it, so a replay answers as before.
//!
//! The answer names the conversations removed, so their attached files can
//! go, and the Bot's Role and Memory pages, which leave with it. Files and
//! pages are removed by the caller: the engine holds no file or page effect.
use super::*;
use rusqlite::{Connection, OptionalExtension, params};

/// What a delete forever removed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Purged {
    pub bot: Uuid,
    /// The whole Bot, not one of its conversations.
    pub whole: bool,
    /// Every conversation removed.
    pub threads: Vec<Uuid>,
    /// The Bot's home workspace, where its pages are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<Uuid>,
    /// Its Role and Memory pages, which leave with it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pages: Vec<Uuid>,
}

/// The rows a delete removes, chosen before anything is removed.
const SETUP: &str = "
CREATE TEMP TABLE IF NOT EXISTS purge_threads(id TEXT PRIMARY KEY);
CREATE TEMP TABLE IF NOT EXISTS purge_turns(id TEXT PRIMARY KEY);
CREATE TEMP TABLE IF NOT EXISTS purge_messages(id TEXT PRIMARY KEY);
DELETE FROM purge_threads; DELETE FROM purge_turns; DELETE FROM purge_messages;";

/// Remove every row of the conversations in `purge_threads`, and — for a
/// whole Bot, `?1` — every row of the Bot's anywhere else. The references
/// are checked once, at the commit.
const REMOVE: &str = "
INSERT INTO purge_turns SELECT id FROM turns WHERE bot=?1 OR thread IN (SELECT id FROM purge_threads);
INSERT INTO purge_messages SELECT id FROM messages WHERE thread IN (SELECT id FROM purge_threads);
UPDATE threads SET origin_thread=NULL,origin_message=NULL
 WHERE origin_thread IN (SELECT id FROM purge_threads) AND id NOT IN (SELECT id FROM purge_threads);
UPDATE routine_occurrences SET handled_by_message=NULL WHERE handled_by_message IN (SELECT id FROM purge_messages);
DELETE FROM thread_artifacts WHERE thread IN (SELECT id FROM purge_threads);
DELETE FROM thread_assignments WHERE thread IN (SELECT id FROM purge_threads);
UPDATE thread_artifacts SET bot=NULL WHERE bot=?1 AND thread NOT IN (SELECT id FROM purge_threads);
DELETE FROM outputs WHERE bot=?1 OR thread IN (SELECT id FROM purge_threads) OR message IN (SELECT id FROM purge_messages);
DELETE FROM operations WHERE bot=?1 OR thread IN (SELECT id FROM purge_threads)
 OR recorded_call IN (SELECT binding FROM tool_calls WHERE turn IN (SELECT id FROM purge_turns));
DELETE FROM tool_calls WHERE turn IN (SELECT id FROM purge_turns);
DELETE FROM questions WHERE turn IN (SELECT id FROM purge_turns);
DELETE FROM delivery_obligations
 WHERE delivery IN (SELECT id FROM deliveries WHERE turn IN (SELECT id FROM purge_turns))
 OR obligation IN (SELECT id FROM obligations WHERE bot=?1 OR thread IN (SELECT id FROM purge_threads) OR message IN (SELECT id FROM purge_messages));
DELETE FROM deliveries WHERE turn IN (SELECT id FROM purge_turns);
DELETE FROM obligations WHERE bot=?1 OR thread IN (SELECT id FROM purge_threads) OR message IN (SELECT id FROM purge_messages);
DELETE FROM inbox WHERE bot=?1 OR thread IN (SELECT id FROM purge_threads) OR message IN (SELECT id FROM purge_messages);
DELETE FROM turn_recipients WHERE bot=?1 OR turn IN (SELECT id FROM purge_turns);
DELETE FROM bot_dispatches WHERE sender=?1 OR recipient=?1
 OR message IN (SELECT id FROM purge_messages) OR origin_message IN (SELECT id FROM purge_messages)
 OR origin_thread IN (SELECT id FROM purge_threads) OR origin_turn IN (SELECT id FROM purge_turns);
DELETE FROM turns WHERE id IN (SELECT id FROM purge_turns);
DELETE FROM credentials WHERE bot=?1 OR thread IN (SELECT id FROM purge_threads);
DELETE FROM attachments WHERE thread IN (SELECT id FROM purge_threads) OR message IN (SELECT id FROM purge_messages);
DELETE FROM message_copies WHERE message IN (SELECT id FROM purge_messages) OR source IN (SELECT id FROM purge_messages);
DELETE FROM routine_occurrences WHERE routine IN (SELECT id FROM routines WHERE bot=?1 OR thread IN (SELECT id FROM purge_threads))
 OR message IN (SELECT id FROM purge_messages) OR reply IN (SELECT id FROM purge_messages) OR card IN (SELECT id FROM purge_messages);
DELETE FROM routines WHERE bot=?1 OR thread IN (SELECT id FROM purge_threads);
DELETE FROM conversation_settings WHERE bot=?1 OR thread IN (SELECT id FROM purge_threads);
DELETE FROM participants WHERE (kind='bot' AND participant=?1) OR thread IN (SELECT id FROM purge_threads);
DELETE FROM lifecycle_changes WHERE bot=?1 OR thread IN (SELECT id FROM purge_threads);
DELETE FROM chain_bots WHERE bot=?1 OR chain IN (SELECT id FROM purge_threads);
DELETE FROM thread_chains WHERE thread IN (SELECT id FROM purge_threads) OR chain IN (SELECT id FROM purge_threads);
DELETE FROM bot_chains WHERE id IN (SELECT id FROM purge_threads);
DELETE FROM messages WHERE id IN (SELECT id FROM purge_messages);
DELETE FROM seen_items WHERE bot=?1;
DELETE FROM workers WHERE bot=?1;
DELETE FROM threads WHERE id IN (SELECT id FROM purge_threads);
DELETE FROM bots WHERE id=?1;";

fn threads(c: &Connection) -> Result<Vec<Uuid>, Error> {
    c.prepare("SELECT id FROM purge_threads ORDER BY id")?
        .query_map([], |r| r.get::<_, String>(0))?
        .map(|row| id(row?))
        .collect()
}

/// **Delete a Bot in Trash forever.** Its work was settled when it went to
/// Trash; any worker still alive has been stopped by the caller.
pub(crate) fn bot(
    db: &mut Database,
    who: &Person,
    command: Uuid,
    bot: Uuid,
    now: i64,
) -> Result<Receipt<Purged>, Error> {
    if command.is_nil() {
        return Err(Error::InvalidRequest);
    }
    let digest = messages::receipts::digest("purge-bot", &bot)?;
    let subject = who.receipt_subject();
    let tx = db.connection.transaction()?;
    // Before the owner check: once deleted there is no Bot to own.
    if let Some(answer) = messages::receipts::find(&tx, &subject, command, &digest)? {
        return Ok(Receipt {
            answer,
            replayed: true,
        });
    }
    let row: Option<(String, String, Option<String>, Option<String>, Vec<u8>)> = tx
        .query_row(
            "SELECT owner,lifecycle,role_page,memory_page,access FROM bots WHERE id=?1",
            [bot.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((owner, lifecycle, role, memory, access)) = row else {
        return Err(Error::NotAllowed);
    };
    if owner != who.owner {
        return Err(Error::NotAllowed);
    }
    // Only from Trash: Trash is where its work was settled.
    if lifecycle != "trashed" {
        return Err(Error::NotAllowed);
    }
    let access: serde_json::Value = decode(&access)?;
    let workspace = access["workspace"]
        .as_str()
        .and_then(|w| Uuid::parse_str(w).ok());
    tx.execute_batch("PRAGMA defer_foreign_keys=ON;")?;
    tx.execute_batch(SETUP)?;
    // Its conversations — except one another Bot still takes part in, which
    // that Bot now holds.
    tx.execute(
        "INSERT INTO purge_threads SELECT t.id FROM threads t WHERE t.bot=?1
         AND NOT (t.kind='between_bots' AND EXISTS(SELECT 1 FROM participants p JOIN bots b ON b.id=p.participant
             WHERE p.thread=t.id AND p.kind='bot' AND p.participant<>?1))",
        [bot.to_string()],
    )?;
    tx.execute(
        "UPDATE threads SET bot=(SELECT p.participant FROM participants p JOIN bots b ON b.id=p.participant
             WHERE p.thread=threads.id AND p.kind='bot' AND p.participant<>?1 ORDER BY p.participant LIMIT 1),
         revision=revision+1
         WHERE bot=?1 AND id NOT IN (SELECT id FROM purge_threads)",
        [bot.to_string()],
    )?;
    // A conversation it took part in that another Bot started stays that
    // Bot's; one left with no Bot at all goes.
    tx.execute(
        "INSERT OR IGNORE INTO purge_threads SELECT t.id FROM threads t JOIN participants me ON me.thread=t.id
         WHERE me.kind='bot' AND me.participant=?1 AND t.kind='between_bots'
         AND NOT EXISTS(SELECT 1 FROM participants p JOIN bots b ON b.id=p.participant
             WHERE p.thread=t.id AND p.kind='bot' AND p.participant<>?1)",
        [bot.to_string()],
    )?;
    let answer = Purged {
        bot,
        whole: true,
        threads: threads(&tx)?,
        workspace,
        pages: [role, memory]
            .into_iter()
            .flatten()
            .filter_map(|page| Uuid::parse_str(&page).ok())
            .collect(),
    };
    tx.execute_batch(&REMOVE.replace("?1", &format!("'{bot}'")))?;
    messages::receipts::save(&tx, &subject, command, &digest, &answer, now)?;
    tx.commit()?;
    Ok(Receipt {
        answer,
        replayed: false,
    })
}

/// **Delete one conversation in Trash forever.** The Bot and its other
/// conversations are untouched; the main conversation is never one.
pub(crate) fn thread(
    db: &mut Database,
    who: &Person,
    command: Uuid,
    bot: Uuid,
    thread: Uuid,
    now: i64,
) -> Result<Receipt<Purged>, Error> {
    if command.is_nil() {
        return Err(Error::InvalidRequest);
    }
    let digest = messages::receipts::digest("purge-thread", &(bot, thread))?;
    let subject = who.receipt_subject();
    let tx = db.connection.transaction()?;
    if let Some(answer) = messages::receipts::find(&tx, &subject, command, &digest)? {
        return Ok(Receipt {
            answer,
            replayed: true,
        });
    }
    let row: Option<(String, String, String)> = tx
        .query_row(
            "SELECT b.owner,t.kind,t.lifecycle FROM threads t JOIN bots b ON b.id=t.bot WHERE t.id=?1 AND t.bot=?2",
            params![thread.to_string(), bot.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((owner, kind, lifecycle)) = row else {
        return Err(Error::NotAllowed);
    };
    if owner != who.owner {
        return Err(Error::NotAllowed);
    }
    if kind == "main" || lifecycle != "trashed" {
        return Err(Error::NotAllowed);
    }
    tx.execute_batch("PRAGMA defer_foreign_keys=ON;")?;
    tx.execute_batch(SETUP)?;
    tx.execute(
        "INSERT INTO purge_threads VALUES (?1)",
        [thread.to_string()],
    )?;
    let answer = Purged {
        bot,
        whole: false,
        threads: vec![thread],
        workspace: None,
        pages: vec![],
    };
    // No Bot is removed: `?1` names none.
    tx.execute_batch(&REMOVE.replace("?1", "''"))?;
    messages::receipts::save(&tx, &subject, command, &digest, &answer, now)?;
    tx.commit()?;
    Ok(Receipt {
        answer,
        replayed: false,
    })
}
