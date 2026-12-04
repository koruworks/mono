// SPDX-License-Identifier: MPL-2.0
//! **A Bot turn that could not start** (Steven, 2026-11-23): the line above
//! the composer says so, and after it the three ways on — *Retry* the same
//! attempt, *Start new* in a fresh agent session, or *Stop*, which ends the
//! attempt and cancels what was waiting behind it. What the person sent
//! after the failure waits until they choose; nothing retries for ever.
use super::*;
use koru_ai_wire::bot_threads::{self as wire, Command as C};

/// One of the line's three actions.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum FailureAction {
    Retry,
    StartNew,
    Stop,
}

impl FailureAction {
    pub(crate) const ALL: [Self; 3] = [Self::Retry, Self::StartNew, Self::Stop];

    pub(crate) fn words(self) -> koru_i18n::Key {
        match self {
            Self::Retry => koru_i18n::Key::BotsRetry,
            Self::StartNew => koru_i18n::Key::BotsEngineStartNew,
            Self::Stop => koru_i18n::Key::BotsEngineStopWaiting,
        }
    }
}

impl ChatSurface {
    /// The conversation's Bot's newest turn, when it could not start and
    /// waits for the person.
    pub(crate) fn failed_start(&self) -> Option<wire::Turn> {
        let state = self.managed.as_ref()?;
        let bot = state.snapshot.conversation.label.bot_id.as_uuid();
        let turn = state
            .snapshot
            .turns
            .iter()
            .filter(|turn| turn.bot == bot)
            .max_by_key(|turn| turn.generation)?;
        if turn.state != "needs_you" || turn.details.get("setup_failure").is_none() {
            return None;
        }
        if turn.details["setup_failure"] == "unsupported" {
            return None;
        }
        Some(wire::Turn {
            id: turn.id,
            generation: turn.generation,
            worker: turn.worker?,
            // A start that failed before it was granted a session has
            // none, and is named by the nil one (2026-11-25: "CFO is
            // blocked" — its line never showed, so its Retry never could).
            session: turn.session.unwrap_or_default(),
        })
    }

    /// **The conversation's Bot's agent cannot run as a Bot** (2026-11-24):
    /// its newest turn was refused for that. The line says so, with Stop
    /// alone, since no retry can start it.
    pub(crate) fn unsupported_start(&self) -> Option<wire::Turn> {
        let state = self.managed.as_ref()?;
        let bot = state.snapshot.conversation.label.bot_id.as_uuid();
        let turn = state
            .snapshot
            .turns
            .iter()
            .filter(|turn| turn.bot == bot)
            .max_by_key(|turn| turn.generation)?;
        if turn.state != "needs_you" || turn.details["setup_failure"] != "unsupported" {
            return None;
        }
        Some(wire::Turn {
            id: turn.id,
            generation: turn.generation,
            worker: turn.worker?,
            // A start that failed before it was granted a session has
            // none, and is named by the nil one (2026-11-25: "CFO is
            // blocked" — its line never showed, so its Retry never could).
            session: turn.session.unwrap_or_default(),
        })
    }

    /// **Do `action` for the turn that could not start.** `false` when no
    /// turn waits.
    pub(crate) fn run_failure_action(&mut self, action: FailureAction) -> bool {
        let Some(turn) = self.failed_start().or_else(|| {
            self.unsupported_start()
                .filter(|_| action == FailureAction::Stop)
        }) else {
            return false;
        };
        let thread = self.managed.as_ref().expect("a failed turn").thread();
        let id = uuid::Uuid::new_v4();
        let command = match action {
            FailureAction::Retry | FailureAction::StartNew => C::Retry {
                id,
                thread,
                turn: turn.id,
                fresh: action == FailureAction::StartNew,
            },
            FailureAction::Stop => C::Stop { id, turn },
        };
        self.queue_command(Command::Engine { thread, command })
    }
}

#[cfg(test)]
mod tests;
