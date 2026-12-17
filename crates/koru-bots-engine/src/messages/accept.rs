// SPDX-License-Identifier: MPL-2.0
use super::*;
use crate::membership::bot_workspace;
use koru_ai_core::bots::queue::CardSource;
use rusqlite::OptionalExtension;

fn send_digest(envelope: &Envelope, source: Option<CardSource>) -> Result<[u8; 32], Error> {
    match source {
        Some(source) => receipts::digest("accept-from-card", &(envelope, source)),
        None => receipts::digest("accept", envelope),
    }
}

impl Database {
    /// Read the exact receipt before gateway revalidation of new-send effects.
    /// Current message authority still applies; changed/expired ids refuse.
    pub fn message_receipt(
        &self,
        person: &Person,
        envelope: &Envelope,
        from_card: Option<CardSource>,
    ) -> Result<Option<Receipt<Accepted>>, Error> {
        authorize_bot(&self.connection, person, envelope.to)?;
        if let Some(thread) = envelope.thread {
            authorize_thread(&self.connection, person, thread)?;
        }
        let digest = send_digest(envelope, from_card)?;
        let answer = receipts::find::<Accepted>(
            &self.connection,
            &person.receipt_subject(),
            envelope.id,
            &digest,
        )?;
        if let Some(accepted) = &answer {
            crate::database::compatibility::check_message(
                &self.connection,
                &accepted.message.to_string(),
            )?;
        }
        Ok(answer.map(|answer| Receipt {
            answer,
            replayed: true,
        }))
    }
    /// Acceptance is one transaction. The caller has a durable receipt only
    /// after its message, inbox row and obligation have all committed.
    pub fn accept_message(
        &mut self,
        person: &Person,
        envelope: &Envelope,
        now: i64,
    ) -> Result<Receipt<Accepted>, Error> {
        self.accept_from(person, envelope, None, now)
    }

    pub(crate) fn accept_from(
        &mut self,
        person: &Person,
        envelope: &Envelope,
        from_card: Option<CardSource>,
        now: i64,
    ) -> Result<Receipt<Accepted>, Error> {
        if envelope.id.is_nil()
            || envelope.to.is_nil()
            || encode(envelope)?.len() > crate::limits::MAX_PAYLOAD_BYTES
        {
            return Err(Error::InvalidRequest);
        }
        skills::selected(&envelope.references)?;
        let digest = send_digest(envelope, from_card)?;
        let subject = person.receipt_subject();
        let tx = self.connection.transaction()?;
        authorize_bot(&tx, person, envelope.to)?;
        if let Some(thread) = envelope.thread {
            authorize_thread(&tx, person, thread)?;
        }
        if let Some(answer) = receipts::find::<Accepted>(&tx, &subject, envelope.id, &digest)? {
            crate::database::compatibility::check_message(&tx, &answer.message.to_string())?;
            return Ok(Receipt {
                answer,
                replayed: true,
            });
        }
        // Receipt first: a retry of a successful reply is already settled.
        // A fresh send must still name this run's card in the Bot's main
        // chat. enqueue rechecks the reference inside the same transaction.
        if let Some(source) = from_card {
            let card = envelope.in_reply_to.ok_or(Error::InvalidRequest)?;
            let thread = envelope.thread.ok_or(Error::InvalidRequest)?;
            let pending = tx
                .query_row(
                    concat!("SELECT o.review='pending' AND b.lifecycle='active' AND t.lifecycle='active'
                 FROM routine_occurrences o JOIN routines r ON r.id=o.routine
                 JOIN threads t ON t.id=r.thread JOIN bots b ON b.id=r.bot
                 JOIN messages m ON m.id=o.card
                 JOIN threads main ON main.id=m.thread AND main.bot=b.id AND main.kind='main'
                 WHERE o.id=?1 AND b.id=?2 AND o.card=?3 AND m.thread=?4 AND b.owner=?5
                   AND ", bot_workspace!(available "b.access", "?6"), "
                   AND m.kind='thread_reference' AND m.state='published' AND m.sender=b.id
                   AND EXISTS(SELECT 1 FROM participants p WHERE p.thread=t.id
                              AND p.participant=?7 AND p.kind='person')"),
                    rusqlite::params![
                        source.occurrence.to_string(),
                        envelope.to.to_string(),
                        card.to_string(),
                        thread.to_string(),
                        person.owner,
                        source.workspace.as_uuid().to_string(),
                        person.sender
                    ],
                    |r| r.get::<_, Option<bool>>(0),
                )
                .optional()?
                .ok_or(Error::NotAllowed)?;
            if pending != Some(true) {
                tracing::info!(target:"koru_bots::queue", occurrence=%source.occurrence, "card already settled");
                return Err(Error::AlreadySettled);
            }
        }
        let answer = enqueue(&tx, person, envelope, now)?;
        receipts::save(&tx, &subject, envelope.id, &digest, &answer, now)?;
        tx.commit()?;
        Ok(Receipt {
            answer,
            replayed: false,
        })
    }
}

/// A new assignment and a normal Send use exactly the same binding, queue and
/// obligation rules. The caller owns authorization, receipt and transaction.
pub(super) fn enqueue(
    tx: &rusqlite::Connection,
    person: &Person,
    envelope: &Envelope,
    now: i64,
) -> Result<Accepted, Error> {
    let thread = if let Some(thread) = envelope.thread {
        let allowed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM threads t JOIN participants p ON p.thread=t.id WHERE t.id=?1 AND t.lifecycle='active' AND p.participant=?2 AND p.kind='bot')",rusqlite::params![thread.to_string(),envelope.to.to_string()],|r|r.get(0))?;
        if !allowed {
            return Err(Error::NotAllowed);
        }
        thread
    } else {
        let thread = Uuid::new_v4();
        tx.execute("INSERT INTO threads(id,bot,kind,title,lifecycle,created_at_ms,updated_at_ms) VALUES (?1,?2,'conversation','','active',?3,?3)",rusqlite::params![thread.to_string(),envelope.to.to_string(),now])?;
        tx.execute("INSERT INTO participants(thread,participant,kind) VALUES (?1,?2,'person'),(?1,?3,'bot')",rusqlite::params![thread.to_string(),person.sender,envelope.to.to_string()])?;
        crate::configuration::seed(tx, envelope.to, thread)?;
        thread
    };
    if let Some(reply) = envelope.in_reply_to {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM messages WHERE id=?1 AND thread=?2)",
            rusqlite::params![reply.to_string(), thread.to_string()],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(Error::InvalidRequest);
        }
    }
    let context = envelope
        .in_reply_to
        .map(|card| routine_context::resolve(tx, envelope.to, thread, card))
        .transpose()?
        .flatten();
    let answer = Accepted {
        message: Uuid::new_v4(),
        thread,
        sequence: next_sequence(tx, thread)?,
    };
    let recipients = room::recipients(tx, thread, envelope, now)?;
    // Result authority is scoped to this Bot. Do not accept a contextual
    // instruction whose mentions redirect its work to a different Bot.
    if context.is_some() && recipients.iter().any(|recipient| *recipient != envelope.to) {
        return Err(Error::NotAllowed);
    }
    for recipient in &recipients {
        if *recipient != envelope.to {
            collaboration::permitted(tx, envelope.to, *recipient)?;
        }
        collaboration::participant(tx, thread, *recipient)?;
    }
    let content = Content {
        body: envelope.body.clone(),
        attachments: crate::attachments::prepare(
            tx,
            thread,
            answer.message,
            &envelope.attachments,
        )?,
        references: envelope.references.clone(),
        in_reply_to: envelope.in_reply_to,
        deadline_ms: envelope.deadline_ms,
        reply_to: envelope.reply_to,
    };
    let payload = encode(&content)?;
    // Replacing short attachment ids with durable metadata must not make
    // an acknowledged message impossible to read through the carrier.
    if payload.len() > crate::person::MAX_COMMAND_BYTES {
        return Err(Error::InvalidRequest);
    }
    tx.execute("INSERT INTO messages(id,thread,sequence,sender,kind,payload,state,accepted_at_ms) VALUES (?1,?2,?3,?4,'words',?5,'accepted',?6)",rusqlite::params![answer.message.to_string(),thread.to_string(),answer.sequence,person.sender,payload,now])?;
    crate::attachments::bind(tx, thread, answer.message, &envelope.attachments)?;
    if let Some(context) = &context {
        routine_context::handled(tx, envelope.to, context, answer.message, now)?;
    }
    let expired = envelope.deadline_ms.is_some_and(|deadline| now > deadline);
    // Reading a side thread never joins it. Sending is the person's
    // explicit intervention and records membership with the message.
    tx.execute(
        "INSERT OR IGNORE INTO participants(thread,participant,kind) VALUES (?1,?2,'person')",
        rusqlite::params![thread.to_string(), person.sender],
    )?;
    collaboration::person_message(tx, thread)?;
    let chain = collaboration::chain(tx, thread)?;
    for (ordinal, recipient) in recipients.into_iter().enumerate() {
        tx.execute(
            "INSERT OR IGNORE INTO chain_bots(chain,bot) VALUES (?1,?2)",
            rusqlite::params![chain.to_string(), recipient.to_string()],
        )?;
        collaboration::enqueue_recipient(
            tx,
            thread,
            answer.message,
            recipient,
            expired,
            now,
            collaboration::Order::Person(ordinal),
        )?;
        tx.execute("UPDATE questions SET state='cancelled',delivery_state='sent' WHERE state='open' AND json_extract(CAST(prompt AS TEXT),'$.delivery')='next_message' AND turn IN (SELECT id FROM turns WHERE thread=?1 AND bot=?2 AND state='answered')",rusqlite::params![thread.to_string(),recipient.to_string()])?;
    }
    Ok(answer)
}
