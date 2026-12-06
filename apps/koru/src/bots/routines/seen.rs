// SPDX-License-Identifier: MPL-2.0
//! **A Bot's seen lists, in its Routines pane** (2026-11-25): what its
//! Routines have already reported, by list, with how many items each holds.
//! Read whenever the Routines are; a list opens as a note to read and edit.
use super::super::link::Command;
use koru_ai_core::bots::BotId;
use koru_api_client::bot_routines::{Command as Wire, Response, SeenList};

#[derive(Default)]
pub(crate) struct Seen {
    pub lists: Vec<SeenList>,
    seq: u64,
    asking: Option<u64>,
    owed: bool,
}

impl Seen {
    pub(crate) fn owe(&mut self) {
        self.owed = true;
    }

    pub(crate) fn read(&mut self, bot: BotId) -> Option<Command> {
        if !self.owed || self.asking.is_some() {
            return None;
        }
        self.owed = false;
        self.seq = self.seq.wrapping_add(1);
        self.asking = Some(self.seq);
        Some(Command::Seen {
            seq: self.seq,
            bot,
            command: Box::new(Wire::SeenLists { bot }),
        })
    }

    /// Nothing could be sent: asked again with the next read.
    pub(crate) fn unsent(&mut self) {
        self.asking = None;
    }

    /// `true` when it was this read's answer. A failed read keeps what was
    /// shown: the lists are a convenience beside the Routines.
    pub(crate) fn answer(
        &mut self,
        seq: u64,
        result: Result<Response, super::control::Refusal>,
    ) -> bool {
        if self.asking != Some(seq) {
            return false;
        }
        self.asking = None;
        if let Ok(Response::SeenLists { lists }) = result {
            self.lists = lists;
        }
        true
    }
}
