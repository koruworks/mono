// SPDX-License-Identifier: MPL-2.0

//! **What a Bot has made** (Steven, 2026-11-24: "Artifacts shows all the
//! artifacts created by the bot"): the pages, tables and tasks it saved, in
//! any of its conversations, newest first — the Bot panel's *Artifacts*.
//!
//! Read from the Bot owner through the tab's own link, one bounded page at a
//! time, while the section is shown; a read owed while one is on its way
//! goes after it. A failed read keeps the rows it had.
use super::link::{Command, Failure};
use koru_ai_core::bots::{BOT_ARTIFACT_PAGE_LIMIT, BotArtifact, BotArtifactPage, BotId};

/// Rows a first read asks for.
const PAGE: u16 = 50;

#[derive(Default)]
pub(crate) struct Artifacts {
    bot: Option<BotId>,
    seq: u64,
    asking: Option<u64>,
    /// Read at least once for this Bot.
    read: bool,
    owed: bool,
    items: Vec<BotArtifact>,
    more: bool,
    failed: bool,
    /// Counts the answers taken: rows read again may be different rows.
    generation: u64,
}

impl Artifacts {
    /// For `bot`: a different Bot starts from nothing.
    pub(crate) fn set_bot(&mut self, bot: BotId) {
        if self.bot != Some(bot) {
            *self = Self {
                bot: Some(bot),
                seq: self.seq,
                generation: self.generation + 1,
                ..Self::default()
            };
        }
    }

    pub(crate) fn owe_read(&mut self) {
        self.owed = true;
    }

    /// The read owed now: the first one, or one asked for since.
    pub(crate) fn read(&mut self) -> Option<Command> {
        let bot = self.bot?;
        if self.asking.is_some() || (self.read && !self.owed) {
            return None;
        }
        self.seq += 1;
        self.asking = Some(self.seq);
        self.owed = false;
        Some(Command::Artifacts {
            seq: self.seq,
            bot,
            limit: PAGE.min(BOT_ARTIFACT_PAGE_LIMIT),
        })
    }

    /// The link would not take the read: it is owed again.
    pub(crate) fn unsent(&mut self) {
        self.asking = None;
        self.owed = true;
    }

    /// What a read answered. `true` when the rows or their state changed.
    pub(crate) fn answer(
        &mut self,
        seq: u64,
        bot: BotId,
        result: Result<BotArtifactPage, Failure>,
    ) -> bool {
        if self.asking != Some(seq) || self.bot != Some(bot) {
            return false;
        }
        self.asking = None;
        self.read = true;
        self.generation += 1;
        match result {
            Ok(page) => {
                self.failed = false;
                self.more = page.next_cursor.is_some();
                self.items = page.artifacts;
            }
            Err(_) => self.failed = true,
        }
        true
    }

    /// How many answers were taken: a change retires the panel's presses.
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }
    pub(crate) fn items(&self) -> &[BotArtifact] {
        &self.items
    }
    /// Still on its way for the first time.
    pub(crate) fn loading(&self) -> bool {
        !self.read
    }
    pub(crate) fn failed(&self) -> bool {
        self.failed
    }
    /// The owner had more than one page held.
    pub(crate) fn more(&self) -> bool {
        self.more
    }
}

#[cfg(test)]
mod tests;
