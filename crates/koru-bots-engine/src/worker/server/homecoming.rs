// SPDX-License-Identifier: MPL-2.0
//! A Bot's move home from a seat that keeps receipts, as the engine runs it.
//!
//! The first `BringCloudBotHome` for a Bot starts the conversation with its
//! session helper on a thread of its own and answers at once; every request
//! after it says how far the move is, and the one that finds it finished
//! takes the result. So no request waits on the cloud, and the database is
//! written only by the actor, a batch at a time.
use super::{ActorCommand, Error, Reply, mpsc};
use crate::{
    bot_worker::runtime::preview::{Ticket, connect, placement},
    cloud_return::{Outcome, consume},
    person::{self, Command, Request},
};
use serde_json::json;
use std::{collections::BTreeMap, io::BufReader, path::Path, sync::Mutex, time::Duration};
use uuid::Uuid;

/// The moves under way (`None`) and the ones whose result nobody has asked
/// for yet.
static MOVES: Mutex<BTreeMap<Uuid, Option<Outcome>>> = Mutex::new(BTreeMap::new());

/// The helper waits this long for one of the engine's answers; the engine
/// waits a little longer for the helper, which may be stopping the Bot.
const HELPER_WAIT: Duration = Duration::from_secs(150);
/// One batch, or the adoption of a whole export.
const ACTOR_WAIT: Duration = Duration::from_secs(90);

fn said(outcome: &Outcome) -> Reply {
    Reply::Person(person::Reply(
        serde_json::to_value(outcome).unwrap_or_else(|_| json!({"outcome": "failed"})),
    ))
}

pub(super) fn answer(
    root: &Path,
    request: &Request,
    actor: &mpsc::SyncSender<ActorCommand>,
) -> Option<Reply> {
    let Command::BringCloudBotHome { bot } = &request.command else {
        return None;
    };
    let bot = *bot;
    let Ok(mut moves) = MOVES.lock() else {
        return Some(Reply::Refused(Error::EngineUnavailable));
    };
    // Only the Bot's owner, on a Bot that is placed.
    let ticket = match placement(root, bot) {
        Ok(placed) => placed.ticket,
        Err(()) => return Some(Reply::Refused(Error::EngineUnavailable)),
    };
    let owns = |ticket: &Ticket| {
        ticket.bot == bot
            && ticket.owner.to_string() == request.owner
            && request.sender == format!("person:{}", request.owner)
    };
    match moves.get(&bot) {
        Some(None) => {
            return Some(Reply::Person(person::Reply(json!({"outcome": "running"}))));
        }
        Some(Some(_)) => {
            if ticket.as_ref().is_some_and(|ticket| !owns(ticket)) {
                return Some(Reply::Refused(Error::Unauthenticated));
            }
            let outcome = moves.remove(&bot).flatten()?;
            return Some(said(&outcome));
        }
        None => {}
    }
    let Some(ticket) = ticket else {
        // Not in the cloud: there is nothing to bring.
        return Some(said(&Outcome::Unsupported));
    };
    if !owns(&ticket) {
        return Some(Reply::Refused(Error::Unauthenticated));
    }
    moves.insert(bot, None);
    let root = root.to_path_buf();
    let actor = actor.clone();
    let started = std::thread::Builder::new()
        .name("bot-homecoming".into())
        .spawn(move || {
            let outcome = run(&root, &ticket, &actor);
            tracing::info!(target: "koru::bots", event = "cloud.homecoming", %bot, ?outcome);
            if let Ok(mut moves) = MOVES.lock() {
                moves.insert(bot, Some(outcome));
            }
        });
    if started.is_err() {
        moves.remove(&bot);
        return Some(Reply::Refused(Error::EngineUnavailable));
    }
    Some(Reply::Person(person::Reply(json!({"outcome": "running"}))))
}

fn run(root: &Path, ticket: &Ticket, actor: &mpsc::SyncSender<ActorCommand>) -> Outcome {
    // A helper that does not know the purpose closes before its first byte,
    // and one that is between seat connections cannot be reached. Either
    // way the older way home is the one to take.
    let (socket, ready) = match connect(root, ticket, b"return-receipts") {
        Ok(connected) => connected,
        Err(_) => return Outcome::Unsupported,
    };
    match ready {
        1 => {}
        3 => return Outcome::Busy,
        _ => return Outcome::Unsupported,
    }
    if socket.set_read_timeout(Some(HELPER_WAIT)).is_err() {
        return Outcome::Failed { fenced: false };
    }
    let Ok(mut writer) = socket.try_clone() else {
        return Outcome::Failed { fenced: false };
    };
    let bot = ticket.bot;
    consume(&mut BufReader::new(socket), &mut writer, |step| {
        let (reply, answer) = mpsc::sync_channel(1);
        actor
            .send(ActorCommand::Homecoming(bot, step, reply))
            .map_err(|_| Error::EngineUnavailable)?;
        answer
            .recv_timeout(ACTOR_WAIT)
            .map_err(|_| Error::EngineUnavailable)?
    })
}
