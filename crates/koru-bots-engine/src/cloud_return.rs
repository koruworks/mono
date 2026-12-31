// SPDX-License-Identifier: MPL-2.0
//! Moving a Bot home from a seat that keeps receipts.
//!
//! A seat with `receipt-export-v1` holds every turn it accepted until this
//! device says it has the result. Before the Bot comes home the engine takes
//! that list over the helper's `return-receipts` purpose
//! (`koru-bot-session`, `bot_session/seat.rs`): each batch is kept under its
//! transfer until the helper says the whole export is `verified`, the rows
//! are then adopted and fenced, and only after that does the engine answer
//! `fenced`, which is what lets the seat be released. Nothing changes in the
//! cloud before that answer, so a transfer that stops anywhere earlier
//! leaves the Bot where it was and the next one starts again from the first
//! row.
//!
//! A row is one turn, found by its Bot and turn id. Adopting it is safe to
//! repeat: a reply this device already stored is left alone, a reply it
//! never got is published once, and a turn the seat never finished is marked
//! so that nothing sends it again on a guess. What was done with a row is
//! remembered in `receipts` under a sender of the engine's own
//! (`cloud-seat:<bot>`), so a later transfer that brings the same row passes
//! over it, and a row that was still running may come back finished.
//!
//! No table or column is added for this: the engine database stays at its
//! schema version.
use crate::{
    Database, Error,
    messages::{Publish, Turn},
};
use koru_session_protocol::cloud_seat::{
    SeatReceiptBatch, SeatReceiptManifest, SeatReceiptRow, SeatReceiptState,
    receipt_digest_preimage, receipt_rows_ascend,
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{BufRead, Write};
use uuid::Uuid;

#[cfg(test)]
mod tests;

/// The helper's own bound on one batch line.
const BATCH_LINE_BYTES: usize = 540_000;

fn finished(bot: Uuid) -> String {
    format!("cloud-seat:{bot}")
}
fn running(bot: Uuid) -> String {
    format!("cloud-seat-open:{bot}")
}
fn staged(bot: Uuid, transfer: Uuid) -> String {
    format!("cloud-seat-stage:{bot}:{transfer}")
}

/// What adopting one export did, by row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Adopted {
    /// Rows in the export.
    pub rows: u32,
    /// Replies this device did not have, now in their conversation.
    pub published: u32,
    /// Rows an earlier transfer, or the turn itself, had already settled.
    pub kept: u32,
    /// Turns the seat never finished: marked so nothing re-sends them.
    pub uncertain: u32,
    /// Rows that needed nothing here: a stopped or failed turn, a turn a
    /// later one answered, a turn this device does not know.
    pub passed: u32,
    /// Replies that could not be put in their conversation. Each is kept
    /// with its row's record; none stops the Bot from coming home.
    pub unpublished: u32,
    /// Rows whose request differs from the one first recorded for that
    /// turn. The first record stands.
    pub conflicts: u32,
}

/// How a move home ended.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    /// The seat is released and the Bot is on its way to this device.
    Released { adopted: Adopted },
    /// A turn is in flight. Nothing changed.
    Busy,
    /// The helper gave the move up; the Bot stays in the cloud. `fenced`
    /// says whether the rows had already been adopted, which the next
    /// transfer then passes over.
    Aborted { reason: String, fenced: bool },
    /// The helper does not know this purpose, or could not be reached: use
    /// the older way home.
    Unsupported,
    /// The conversation broke off, or a line was not what the carrier
    /// allows. Nothing changed in the cloud unless `fenced`.
    Failed { fenced: bool },
}

/// One thing the conversation needs kept before it can go on.
pub enum Step {
    Stage(SeatReceiptBatch),
    Adopt(SeatReceiptManifest),
}

fn line(reader: &mut impl BufRead, limit: usize) -> Option<Value> {
    let mut bytes = Vec::new();
    loop {
        let available = reader.fill_buf().ok()?;
        if available.is_empty() {
            return None;
        }
        let end = available.iter().position(|byte| *byte == b'\n');
        let taken = end.unwrap_or(available.len());
        bytes.extend_from_slice(&available[..taken]);
        reader.consume(taken + usize::from(end.is_some()));
        if bytes.len() > limit {
            return None;
        }
        if end.is_some() {
            return serde_json::from_slice(&bytes).ok();
        }
    }
}

fn aborted(value: &Value, fenced: bool) -> Option<Outcome> {
    let reason = value
        .as_object()
        .filter(|map| map.len() == 1)?
        .get("aborted")?;
    Some(Outcome::Aborted {
        reason: reason.as_str()?.to_owned(),
        fenced,
    })
}

/// The helper's last line: the seat is released, or the move was given up.
fn last(reader: &mut impl BufRead, adopted: Adopted, fenced: bool) -> Outcome {
    match line(reader, 256) {
        Some(value) if value == json!({"released": true}) => Outcome::Released { adopted },
        Some(value) => aborted(&value, fenced).unwrap_or(Outcome::Failed { fenced }),
        None => Outcome::Failed { fenced },
    }
}

/// The consumer's side of `return-receipts`, from the line after the ready
/// byte. `keep` stores a batch, or adopts and fences the verified export;
/// an answer goes back only once it has returned.
pub fn consume(
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    mut keep: impl FnMut(Step) -> Result<Adopted, Error>,
) -> Outcome {
    let failed = |fenced| Outcome::Failed { fenced };
    // Which carrier the seat speaks: nothing here depends on it.
    if line(reader, 256).is_none() {
        return failed(false);
    }
    let Some(first) = line(reader, 1_024) else {
        return failed(false);
    };
    if let Some(outcome) = aborted(&first, false) {
        return outcome;
    }
    let Some(manifest) = first
        .as_object()
        .filter(|map| map.len() == 1)
        .and_then(|map| map.get("manifest"))
    else {
        return failed(false);
    };
    if manifest.is_null() {
        // A seat that keeps no receipts moves the Bot home as it always did.
        return last(reader, Adopted::default(), false);
    }
    let Some(manifest) = serde_json::from_value::<SeatReceiptManifest>(manifest.clone())
        .ok()
        .filter(|manifest| manifest.validate().is_ok())
    else {
        return failed(false);
    };
    let mut offset = 0u32;
    let mut previous: Option<SeatReceiptRow> = None;
    loop {
        let Some(value) = line(reader, BATCH_LINE_BYTES) else {
            return failed(false);
        };
        if let Some(outcome) = aborted(&value, false) {
            return outcome;
        }
        let Some((key, body)) = value
            .as_object()
            .filter(|map| map.len() == 1)
            .and_then(|map| map.iter().next())
        else {
            return failed(false);
        };
        match key.as_str() {
            "batch" => {
                let Some(batch) = serde_json::from_value::<SeatReceiptBatch>(body.clone())
                    .ok()
                    .filter(|batch| {
                        batch.validate(&manifest, offset).is_ok()
                            && receipt_rows_ascend(previous.as_ref(), &batch.rows)
                    })
                else {
                    return failed(false);
                };
                offset += batch.rows.len() as u32;
                previous = batch.rows.last().cloned();
                if keep(Step::Stage(batch)).is_err()
                    || writeln!(writer, "{}", json!({"committed": offset})).is_err()
                {
                    return failed(false);
                }
            }
            "verified" => {
                if body.as_str() != Some(manifest.total_sha256.as_str())
                    || offset != manifest.total_count
                {
                    return failed(false);
                }
                let Ok(adopted) = keep(Step::Adopt(manifest.clone())) else {
                    return failed(false);
                };
                if writeln!(writer, "{}", json!({"fenced": manifest.total_sha256})).is_err() {
                    return failed(true);
                }
                return last(reader, adopted, true);
            }
            _ => return failed(false),
        }
    }
}

fn digest(row: &SeatReceiptRow) -> Result<[u8; 32], Error> {
    let mut out = [0u8; 32];
    let hex = row.request_digest.as_bytes();
    if hex.len() != 64 {
        return Err(Error::InvalidRequest);
    }
    for (index, byte) in out.iter_mut().enumerate() {
        let pair = std::str::from_utf8(&hex[index * 2..index * 2 + 2])
            .map_err(|_| Error::InvalidRequest)?;
        *byte = u8::from_str_radix(pair, 16).map_err(|_| Error::InvalidRequest)?;
    }
    Ok(out)
}

/// What was done with one row's reply.
enum Reply {
    Published,
    Kept,
    Passed,
    Unpublished,
}

impl Database {
    /// Keep one batch of a transfer until the whole export is verified. A
    /// batch at offset 0 starts a transfer, and drops what an earlier one
    /// that never finished left behind.
    pub fn stage_seat_receipts(
        &mut self,
        bot: Uuid,
        batch: &SeatReceiptBatch,
        now: i64,
    ) -> Result<(), Error> {
        let rows = serde_json::to_vec(&batch.rows).map_err(|_| Error::InvalidRequest)?;
        let tx = self.connection.transaction()?;
        if batch.offset == 0 {
            tx.execute(
                "DELETE FROM receipts WHERE sender LIKE ?1",
                [format!("cloud-seat-stage:{bot}:%")],
            )?;
        }
        tx.execute(
            "INSERT OR REPLACE INTO receipts(sender,id,digest,answer,accepted_at_ms) VALUES (?1,?2,?3,?4,?5)",
            params![
                staged(bot, batch.transfer_id.as_uuid()),
                batch.offset.to_string(),
                Sha256::digest(&rows).as_slice(),
                rows,
                now
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Adopt the export a transfer staged, once the helper has verified it:
    /// check it against the manifest, settle every row, and remember each.
    /// When this returns, the engine may answer `fenced`.
    pub fn adopt_seat_receipts(
        &mut self,
        bot: Uuid,
        manifest: &SeatReceiptManifest,
        now: i64,
    ) -> Result<Adopted, Error> {
        manifest.validate().map_err(|_| Error::InvalidRequest)?;
        let transfer = manifest.transfer_id.as_uuid();
        let mut rows: Vec<SeatReceiptRow> = Vec::new();
        {
            let mut query = self.connection.prepare(
                "SELECT id,answer FROM receipts WHERE sender=?1 ORDER BY CAST(id AS INTEGER)",
            )?;
            let batches = query.query_map([staged(bot, transfer)], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<Vec<u8>>>(1)?))
            })?;
            for batch in batches {
                let (offset, bytes) = batch?;
                // A batch whose rows are gone, or that does not follow the
                // one before it, is not the export the helper verified.
                if offset.parse::<usize>().ok() != Some(rows.len()) {
                    return Err(Error::Conflict);
                }
                let batch: Vec<SeatReceiptRow> =
                    serde_json::from_slice(&bytes.ok_or(Error::Expired)?)
                        .map_err(|_| Error::StorageUnavailable)?;
                rows.extend(batch);
            }
        }
        let preimage =
            receipt_digest_preimage(manifest.transfer_id, &rows).map_err(|_| Error::Conflict)?;
        let total: String = Sha256::digest(&preimage)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if rows.len() != manifest.total_count as usize || total != manifest.total_sha256 {
            return Err(Error::Conflict);
        }
        let mut adopted = Adopted {
            rows: manifest.total_count,
            ..Adopted::default()
        };
        for row in &rows {
            self.adopt_seat_row(bot, row, now, &mut adopted)?;
        }
        self.connection.execute(
            "DELETE FROM receipts WHERE sender LIKE ?1",
            [format!("cloud-seat-stage:{bot}:%")],
        )?;
        Ok(adopted)
    }

    fn seat_record(&self, sender: &str, turn: Uuid) -> Result<Option<Vec<u8>>, Error> {
        Ok(self
            .connection
            .query_row(
                "SELECT digest FROM receipts WHERE sender=?1 AND id=?2",
                params![sender, turn.to_string()],
                |row| row.get(0),
            )
            .optional()?)
    }

    fn adopt_seat_row(
        &mut self,
        bot: Uuid,
        row: &SeatReceiptRow,
        now: i64,
        adopted: &mut Adopted,
    ) -> Result<(), Error> {
        let turn = row.turn_id.as_uuid();
        let digest = digest(row)?;
        if row.bot_id.as_uuid() != bot {
            adopted.passed += 1;
            return Ok(());
        }
        if let Some(first) = self.seat_record(&finished(bot), turn)? {
            if first == digest {
                adopted.kept += 1;
            } else {
                adopted.conflicts += 1;
            }
            return Ok(());
        }
        let open = self.seat_record(&running(bot), turn)?;
        if open.as_ref().is_some_and(|first| *first != digest) {
            adopted.conflicts += 1;
            return Ok(());
        }
        if row.state == SeatReceiptState::Accepted {
            if open.is_some() {
                adopted.kept += 1;
                return Ok(());
            }
            // The seat took the turn and never said how it ended. Once the
            // seat is released nobody can, so the work must not go out again
            // by itself.
            let tx = self.connection.transaction()?;
            tx.execute(
                "UPDATE deliveries SET state='unknown' WHERE turn=?1 AND state='offered'
                   AND EXISTS(SELECT 1 FROM turns WHERE id=?1 AND bot=?2)",
                params![turn.to_string(), bot.to_string()],
            )?;
            tx.execute(
                "INSERT INTO receipts(sender,id,digest,answer,accepted_at_ms) VALUES (?1,?2,?3,?4,?5)",
                params![
                    running(bot),
                    turn.to_string(),
                    digest.as_slice(),
                    serde_json::to_vec(&json!({"state": "accepted"}))
                        .map_err(|_| Error::InvalidRequest)?,
                    now
                ],
            )?;
            tx.commit()?;
            adopted.uncertain += 1;
            return Ok(());
        }
        let reply = match (&row.state, row.reply_text.as_deref()) {
            (SeatReceiptState::Completed, Some(body)) => {
                self.adopt_seat_reply(bot, turn, body, now)?
            }
            _ => Reply::Passed,
        };
        let mut record = json!({"state": row.state});
        match reply {
            Reply::Published => adopted.published += 1,
            Reply::Kept => adopted.kept += 1,
            Reply::Passed => adopted.passed += 1,
            Reply::Unpublished => {
                // Not lost: the text stays with the row's record.
                record["reply_text"] = json!(row.reply_text);
                adopted.unpublished += 1;
            }
        }
        let tx = self.connection.transaction()?;
        tx.execute(
            "DELETE FROM receipts WHERE sender=?1 AND id=?2",
            params![running(bot), turn.to_string()],
        )?;
        tx.execute(
            "INSERT INTO receipts(sender,id,digest,answer,accepted_at_ms) VALUES (?1,?2,?3,?4,?5)",
            params![
                finished(bot),
                turn.to_string(),
                digest.as_slice(),
                serde_json::to_vec(&record).map_err(|_| Error::InvalidRequest)?,
                now
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Put a reply the seat finished into its conversation, unless it is
    /// there already or no longer wanted. Repeating this for the same turn
    /// never adds a second reply: the first one leaves the turn answered.
    fn adopt_seat_reply(
        &mut self,
        bot: Uuid,
        turn: Uuid,
        body: &str,
        now: i64,
    ) -> Result<Reply, Error> {
        type Row = (String, u64, Option<String>, Option<String>, bool);
        let found: Option<Row> = self
            .connection
            .query_row(
                "SELECT state,generation,worker_incarnation,session,stopped FROM turns WHERE id=?1 AND bot=?2",
                params![turn.to_string(), bot.to_string()],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((state, generation, worker, session, stopped)) = found else {
            return Ok(Reply::Passed);
        };
        let late = match state.as_str() {
            "answered" => return Ok(Reply::Kept),
            "running" => false,
            "interrupted" | "needs_you" if !stopped => true,
            // Stopped by the person, or never sent at all.
            _ => return Ok(Reply::Passed),
        };
        let Some(worker) = worker.and_then(|id| Uuid::parse_str(&id).ok()) else {
            return Ok(Reply::Passed);
        };
        let session = session
            .and_then(|id| Uuid::parse_str(&id).ok())
            .unwrap_or_default();
        if late {
            // The turn ended here without its reply. It is still owed only
            // while no later turn took the same work and nobody answered it.
            let owed: bool = self.connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM deliveries d
                    JOIN delivery_obligations x ON x.delivery=d.id
                    JOIN obligations o ON o.id=x.obligation
                   WHERE d.turn=?1 AND o.state IN ('owed','delivered'))
                 AND NOT EXISTS(SELECT 1 FROM deliveries d
                    JOIN delivery_obligations x ON x.delivery=d.id
                    JOIN delivery_obligations y ON y.obligation=x.obligation
                    JOIN deliveries later ON later.id=y.delivery
                    JOIN turns t ON t.id=later.turn
                   WHERE d.turn=?1 AND t.generation>?2)",
                params![turn.to_string(), generation],
                |row| row.get(0),
            )?;
            if !owed {
                return Ok(Reply::Passed);
            }
            let tx = self.connection.transaction()?;
            tx.execute(
                "UPDATE deliveries SET state='accepted' WHERE turn=?1 AND state IN ('offered','unknown')",
                [turn.to_string()],
            )?;
            // Another turn of this Bot running in the conversation holds
            // the place: this reply is not the one being waited for.
            if tx
                .execute(
                    "UPDATE turns SET state='running' WHERE id=?1",
                    [turn.to_string()],
                )
                .is_err()
            {
                return Ok(Reply::Passed);
            }
            tx.commit()?;
        }
        // The same command for the same turn, so a repeat is a replay.
        let mut command = [0u8; 16];
        command.copy_from_slice(
            &Sha256::digest([b"koru-cloud-seat-reply\0".as_slice(), turn.as_bytes()].concat())
                [..16],
        );
        let request = Publish {
            command: uuid::Builder::from_random_bytes(command).into_uuid(),
            turn: Turn {
                id: turn,
                generation,
                worker,
                session,
            },
            body: body.to_owned(),
            outputs: vec![],
            stats: None,
        };
        match self.publish_reply(&request, now) {
            Ok(_) => Ok(Reply::Published),
            Err(reason) => {
                tracing::warn!(target: "koru::bots", event = "cloud.reply_not_adopted", %bot, %turn, ?reason);
                if late {
                    let tx = self.connection.transaction()?;
                    tx.execute(
                        "UPDATE turns SET state=?2 WHERE id=?1 AND state='running'",
                        params![turn.to_string(), state],
                    )?;
                    tx.execute(
                        "UPDATE deliveries SET state='unknown' WHERE turn=?1 AND state='accepted'",
                        [turn.to_string()],
                    )?;
                    tx.commit()?;
                }
                Ok(Reply::Unpublished)
            }
        }
    }
}
