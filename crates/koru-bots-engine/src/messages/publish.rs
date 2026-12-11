// SPDX-License-Identifier: MPL-2.0
use super::*;
use rusqlite::params;

impl Database {
    pub fn publish_reply(
        &mut self,
        request: &Publish,
        now: i64,
    ) -> Result<Receipt<Published>, Error> {
        if request.command.is_nil() || encode(request)?.len() > crate::limits::MAX_PAYLOAD_BYTES {
            return Err(Error::InvalidRequest);
        }
        let digest = receipts::digest("publish", request)?;
        let tx = self.connection.transaction()?;
        let (thread, bot, state, _, _, _) = turns::turn_row(&tx, request.turn)?;
        let sender = format!("worker:{}", request.turn.worker);
        if !matches!(state.as_str(), "running" | "answered") {
            return Err(Error::StaleTurn);
        }
        if let Some(answer) = receipts::find(&tx, &sender, request.command, &digest)? {
            return Ok(Receipt {
                answer,
                replayed: true,
            });
        }
        if state != "running" {
            return Err(Error::StaleTurn);
        }
        let outputs = crate::operations::outputs::collect(&tx, request.turn)?;
        // Callers may repeat known references, but cannot invent or alter them.
        // Empty is normal: the engine derives all output references itself.
        if request
            .outputs
            .iter()
            .any(|output| !outputs.contains(output))
        {
            return Err(Error::InvalidRequest);
        }
        let message = id(tx.query_row(
            "SELECT reply_message FROM turns WHERE id=?1",
            [request.turn.id.to_string()],
            |r| r.get::<_, String>(0),
        )?)?;
        let thread_id = id(thread.clone())?;
        let reply_to: Option<String> = tx.query_row("SELECT m.id FROM messages m JOIN obligations o ON o.message=m.id JOIN delivery_obligations x ON x.obligation=o.id JOIN deliveries d ON d.id=x.delivery WHERE d.turn=?1 AND d.state='accepted' AND m.thread=?2 ORDER BY m.sequence LIMIT 1",
            params![request.turn.id.to_string(),thread], |r| r.get(0)).optional()?;
        let content = Content {
            body: request.body.clone(),
            attachments: vec![],
            references: vec![serde_json::json!({"kind":"reply","thread":thread_id})],
            in_reply_to: reply_to.map(id).transpose()?,
            // Each ask's return address is checked against its own deadline.
            // A batch's earliest deadline must not expire another recipient.
            deadline_ms: None,
            reply_to: ReplyTo::Thread,
        };
        tx.execute("INSERT INTO messages(id,thread,sequence,sender,kind,payload,state,accepted_at_ms) VALUES (?1,?2,?3,?4,'words',?5,'published',?6)",params![message.to_string(),thread,next_sequence(&tx,thread_id)?,bot,encode(&content)?,now])?;
        for output in &outputs {
            crate::operations::outputs::attach(&tx, message, output)?;
        }
        let answered=tx.execute("UPDATE obligations SET state='answered',answered_by=?1 WHERE state='delivered' AND id IN (SELECT x.obligation FROM delivery_obligations x JOIN deliveries d ON d.id=x.delivery WHERE d.turn=?2 AND d.state='accepted')",params![message.to_string(),request.turn.id.to_string()])? as u64;
        tx.execute("DELETE FROM inbox WHERE id IN (SELECT x.obligation FROM delivery_obligations x JOIN deliveries d ON d.id=x.delivery JOIN obligations o ON o.id=x.obligation WHERE d.turn=?1 AND o.state IN ('answered','expired'))",[request.turn.id.to_string()])?;
        tx.execute(
            "UPDATE turns SET state='answered',details=CAST(json_set(CAST(details AS TEXT),'$.published_message',?2) AS BLOB) WHERE id=?1",
            params![request.turn.id.to_string(), message.to_string()],
        )?;
        // What the turn took and spent, beside its answer (2026-11-26).
        if let Some(stats) = &request.stats {
            tx.execute(
                "UPDATE turns SET details=CAST(json_set(CAST(details AS TEXT),'$.run_stats',json(?2)) AS BLOB) WHERE id=?1",
                params![
                    request.turn.id.to_string(),
                    serde_json::to_string(stats).map_err(|_| Error::InvalidRequest)?
                ],
            )?;
        }
        collaboration::published(&tx, request.turn, message, thread_id, now)?;
        crate::routines::schedule::published(&tx, request.turn, message, now)?;
        let unfinished:Vec<(String,Vec<u8>)>=tx.prepare("SELECT id,payload FROM deliveries WHERE turn=?1 AND state IN ('offered','unknown')")?.query_map([request.turn.id.to_string()],|r|Ok((r.get(0)?,r.get(1)?)))?.collect::<Result<_,_>>()?;
        for (id, payload) in unfinished {
            let mut delivery: Delivery = decode(&payload)?;
            delivery.uncertain = true;
            tx.execute(
                "UPDATE deliveries SET state='unknown',payload=?1 WHERE id=?2",
                params![encode(&delivery)?, id],
            )?;
        }
        // One child-thread reference in its Bot's main conversation, committed
        // with the answer. A crash cannot publish the answer without the card.
        let main: Option<String> = tx
            .query_row(
                "SELECT id FROM threads WHERE bot=?1 AND kind='main'",
                [&bot],
                |r| r.get(0),
            )
            .optional()?;
        let main = main.ok_or(Error::StorageUnavailable)?;
        if main != thread {
            let existing:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM messages WHERE thread=?1 AND kind='thread_reference' AND json_extract(CAST(payload AS TEXT),'$.references[0].thread')=?2)",params![main,thread],|r|r.get(0))?;
            if !existing {
                let reference = Content {
                    body: String::new(),
                    attachments: vec![],
                    references: vec![serde_json::json!({"thread":thread})],
                    in_reply_to: None,
                    deadline_ms: None,
                    reply_to: ReplyTo::Thread,
                };
                tx.execute("INSERT INTO messages(id,thread,sequence,sender,kind,payload,state,accepted_at_ms) VALUES (?1,?2,?3,?4,'thread_reference',?5,'published',?6)",params![Uuid::new_v4().to_string(),main,next_sequence(&tx,id(main.clone())?)?,bot,encode(&reference)?,now])?;
            }
        }
        let answer = Published { message, answered };
        receipts::save(&tx, &sender, request.command, &digest, &answer, now)?;
        tx.commit()?;
        Ok(Receipt {
            answer,
            replayed: false,
        })
    }

    pub fn stop_turn(
        &mut self,
        person: &Person,
        command: Uuid,
        turn: Turn,
        now: i64,
    ) -> Result<Receipt<Stopped>, Error> {
        if command.is_nil() {
            return Err(Error::InvalidRequest);
        }
        let digest = receipts::digest("stop", &turn)?;
        let subject = person.receipt_subject();
        let tx = self.connection.transaction()?;
        let row = turns::turn_row(&tx, turn)?;
        authorize_thread(&tx, person, id(row.0.clone())?)?;
        if let Some(answer) = receipts::find(&tx, &subject, command, &digest)? {
            return Ok(Receipt {
                answer,
                replayed: true,
            });
        }
        let newer:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM turns WHERE thread=(SELECT thread FROM turns WHERE id=?1) AND bot=(SELECT bot FROM turns WHERE id=?1) AND generation>?2)",params![turn.id.to_string(),turn.generation],|r|r.get(0))?;
        if newer {
            return Err(Error::StaleTurn);
        }
        // A delayed Stop for the old generation cannot cancel a retry
        // between requeueing it and the worker's next claim.
        if tx.query_row(
            "SELECT json_extract(CAST(details AS TEXT),'$.assignment_retried') IS NOT NULL FROM turns WHERE id=?1",
            [turn.id.to_string()],
            |r| r.get::<_,bool>(0),
        )? {
            return Err(Error::StaleTurn);
        }
        if !matches!(
            row.2.as_str(),
            "running" | "interrupted" | "needs_you" | "stopped"
        ) {
            return Err(Error::StaleTurn);
        }
        // **Stopping a turn that could not start ends the waiting too**
        // (2026-11-23): what the person sent after it is not answered by a
        // new attempt behind their back. *Start new* is the way to go on.
        let failed_start: bool = tx.query_row(
            "SELECT json_extract(CAST(details AS TEXT),'$.setup_failure') IS NOT NULL FROM turns WHERE id=?1",
            [turn.id.to_string()],
            |r| r.get(0),
        )?;
        let mut cancelled=tx.execute("UPDATE obligations SET state='cancelled' WHERE state IN ('owed','delivered') AND id IN (SELECT x.obligation FROM delivery_obligations x JOIN deliveries d ON d.id=x.delivery WHERE d.turn=?1)",[turn.id.to_string()])? as u64;
        tx.execute("DELETE FROM inbox WHERE id IN (SELECT x.obligation FROM delivery_obligations x JOIN deliveries d ON d.id=x.delivery WHERE d.turn=?1)",[turn.id.to_string()])?;
        if failed_start {
            if row.2 != "stopped" {
                tx.execute(
                    "UPDATE turns SET details=CAST(json_set(CAST(details AS TEXT),'$.stopped_pending',
                        (SELECT i.id FROM inbox i JOIN messages m ON m.id=i.message
                         WHERE i.thread=?1 AND i.bot=?2 AND m.sender=?4 ORDER BY m.sequence LIMIT 1)) AS BLOB)
                     WHERE id=?3 AND reply_message IS NULL
                       AND EXISTS(SELECT 1 FROM thread_assignments WHERE thread=?1 AND draft=0)",
                    params![row.0, row.1, turn.id.to_string(), person.sender],
                )?;
            }
            tx.execute("DELETE FROM inbox WHERE thread=?1 AND bot=?2 AND id IN (SELECT id FROM obligations WHERE thread=?1 AND bot=?2 AND state='owed')",params![row.0, row.1])?;
            cancelled += tx.execute("UPDATE obligations SET state='cancelled' WHERE thread=?1 AND bot=?2 AND state='owed'",params![row.0, row.1])? as u64;
        }
        tx.execute(
            "UPDATE turns SET state='stopped',stopped=1 WHERE id=?1",
            [turn.id.to_string()],
        )?;
        if row.2 != "stopped" {
            record_stopped_reply(&tx, turn, &row.0, &row.1, now)?;
        }
        let answer = Stopped { cancelled };
        tx.execute(
            "UPDATE credentials SET revoked=1 WHERE session=?1",
            [turn.session.to_string()],
        )?;
        tx.execute("UPDATE questions SET state='cancelled',delivery_state='sent' WHERE turn=?1 AND (state='open' OR delivery_state='pending')",[turn.id.to_string()])?;
        if failed_start || row.2 == "needs_you" {
            crate::routines::review::invalidate(&tx, id(row.1.clone())?, now)?;
        }
        receipts::save(&tx, &subject, command, &digest, &answer, now)?;
        tx.commit()?;
        Ok(Receipt {
            answer,
            replayed: false,
        })
    }
}

/// The reserved reply survives Stop as history, even when no final prose was
/// published. It is not an answer to the cancelled obligations. Output facts
/// stay attached, including facts reconciled after the provider has ended.
fn record_stopped_reply(
    tx: &rusqlite::Connection,
    turn: Turn,
    thread: &str,
    bot: &str,
    now: i64,
) -> Result<(), Error> {
    // A turn that never started — a setup failure the engine recorded —
    // reserved no reply: there is nothing to keep as history.
    let Some(message) = tx.query_row(
        "SELECT reply_message FROM turns WHERE id=?1",
        [turn.id.to_string()],
        |r| r.get::<_, Option<String>>(0),
    )?
    else {
        return Ok(());
    };
    let message = id(message)?;
    let content = Content {
        body: String::new(),
        attachments: vec![],
        references: vec![serde_json::json!({"notice":"turn_stopped","turn":turn.id})],
        in_reply_to: None,
        deadline_ms: None,
        reply_to: ReplyTo::Thread,
    };
    tx.execute("INSERT INTO messages(id,thread,sequence,sender,kind,payload,state,accepted_at_ms) VALUES (?1,?2,?3,?4,'words',?5,'stopped',?6)",
        params![message.to_string(),thread,next_sequence(tx,id(thread.to_owned())?)?,bot,encode(&content)?,now])?;
    tx.execute("UPDATE turns SET details=CAST(json_set(CAST(details AS TEXT),'$.stopped_message',?2) AS BLOB) WHERE id=?1",
        params![turn.id.to_string(),message.to_string()])?;
    for output in crate::operations::outputs::collect(tx, turn)? {
        crate::operations::outputs::attach(tx, message, &output)?;
    }
    Ok(())
}

use rusqlite::OptionalExtension;
