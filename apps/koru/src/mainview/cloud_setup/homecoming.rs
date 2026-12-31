// SPDX-License-Identifier: MPL-2.0
//! Moving a Bot home through the engine.
//!
//! A cloud seat that keeps receipts gives them to the engine before the Bot
//! leaves it, so no reply is left behind. The engine runs that move by
//! itself; this asks it to start and then asks how far it is, on the check
//! thread, never on the window's.
#[cfg(not(test))]
use super::Routes;
#[cfg(not(test))]
use std::time::{Duration, Instant};

#[cfg(test)]
mod tests;

/// How a move home ended, as the launcher acts on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum End {
    /// The Bot is on this device again.
    Home,
    /// A turn is in flight. Nothing changed.
    Working,
    /// The move was given up and the Bot stays in the cloud.
    Stays,
    /// This Bot's cloud session, or this engine, cannot move it this way:
    /// take the way home that was there before.
    Older,
}

/// What one answer about the move means. `None` while it goes on.
pub(super) fn read(state: &str, reason: Option<&str>) -> Option<End> {
    Some(match state {
        "running" => return None,
        "released" => End::Home,
        "busy" => End::Working,
        "aborted" if reason == Some("busy") => End::Working,
        "aborted" => End::Stays,
        // `unsupported`, `failed`, and any word a newer engine has.
        _ => End::Older,
    })
}

#[cfg(not(test))]
pub(super) fn bring(bot: uuid::Uuid, deadline: Instant) -> End {
    use koru_api_client::bot_routines as wire;
    let root = crate::search::gateway_root();
    let Some(client) = crate::bots::link::connect(root.as_deref()) else {
        return End::Older;
    };
    let command = wire::Command::BringHome {
        bot: koru_ai_core::bots::BotId::from_uuid(bot),
    };
    let mut started = false;
    loop {
        let answer = match client.ai().bot_routine(&command) {
            Ok(wire::Response::Homecoming { state, reason }) => {
                started = true;
                read(&state, reason.as_deref())
            }
            // An engine that does not know the request, or cannot be asked.
            _ if !started => return End::Older,
            _ => None,
        };
        match answer {
            Some(End::Home) => {
                // Released: the helper takes the placement away once the
                // Bot's Routines are back.
                while Instant::now() < deadline {
                    if Routes::read().is_ok_and(|routes| !routes.contains(bot)) {
                        return End::Home;
                    }
                    std::thread::sleep(Duration::from_millis(150));
                }
                return End::Older;
            }
            Some(end) => return end,
            None if Instant::now() >= deadline => return End::Stays,
            None => std::thread::sleep(Duration::from_millis(400)),
        }
    }
}
