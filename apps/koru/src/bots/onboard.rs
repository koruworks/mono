// SPDX-License-Identifier: MPL-2.0

//! **A Bot's quick setup** (QUESTIONS O155, simplified 2026-11-23): under
//! the Bot's greeting in its empty main conversation, a text area where
//! the person says what the Bot is for, with *Save* and *Cancel*. That is
//! all of it.
//!
//! The setup is a **local presentation**. It is not a message, it is not
//! stored with the chat and nothing of it is sent to the model. What it
//! *saves* is real and goes through what already exists: *Save* replaces
//! the text on the Bot's Role page, an ordinary page in the Bot's home
//! workspace, as another writer over the Store ([`RoleWrite`], carried out
//! by the window off its thread). No Bot command exists for it and none
//! was added.
//!
//! [`Setup`] is its state, a plain value with no I/O. [`SetupBook`] is the
//! set of Bots whose setup ended, **on this install**: one line of the
//! session file (`Settings::bot_setup`), read at restore and written at
//! capture, the way the chats' seen marks are (`mainview/chat_status.rs`).
//! It is not in ai.db and not on the wire: the setup is this install's
//! furniture, not a fact about the Bot.

use std::sync::Mutex;

use koru_ai_core::bots::{BotId, BotPage};

/// Where the Role write stands.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum RoleSave {
    #[default]
    Idle,
    /// With the window's worker: nothing else is sent until it answers.
    Saving,
    /// The Store did not take it. Save reads *Retry*.
    Failed,
}

/// **What the setup knows of the Bot's Role page.** It is offered only for
/// a Role page with nothing under its title: a Role a person already wrote
/// is never the setup's to replace, so until a read has said the page is
/// empty the setup does not show and nothing can be saved.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum RoleKnown {
    /// Not read yet.
    #[default]
    Unknown,
    /// A read is with the window's worker.
    Reading,
    /// Nothing under the title: the setup may write it.
    Empty,
    /// It holds something: no setup, and no write.
    Written,
    /// The read did not answer. Not treated as empty; asked again when the
    /// tab is next shown.
    Failed,
}

/// **One read of a Bot's Role page**, for the window to carry out on a
/// worker: whether anything is under the page's title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RoleRead {
    pub(crate) serial: u64,
    pub(crate) bot: BotId,
    pub(crate) page: BotPage,
}

/// **One write of a Bot's Role page**, for the window to carry out on a
/// worker: what is under the page's title is replaced by `markdown`,
/// between two History markers so the earlier text is kept.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct RoleWrite {
    /// Which save this is: only the latest one's answer is taken.
    pub(crate) serial: u64,
    pub(crate) bot: BotId,
    /// The Role page, in the Bot's home workspace.
    pub(crate) page: BotPage,
    /// The page's title, unchanged by the write: the builder needs one.
    pub(crate) title: String,
    pub(crate) markdown: String,
    /// **The worker writes only if the page is still empty** under its
    /// title, and answers `role_not_empty` otherwise. Always `true` from
    /// the setup: it ends with its one write, so it never writes over its
    /// own text.
    pub(crate) only_if_blank: bool,
    /// The History labels either side of the write, localized.
    pub(crate) before: String,
    pub(crate) after: String,
}

impl std::fmt::Debug for RoleWrite {
    /// The title and the text are content: neither is printed.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RoleWrite")
            .field("serial", &self.serial)
            .field("bot", &self.bot)
            .field("markdown_bytes", &self.markdown.len())
            .finish_non_exhaustive()
    }
}

/// **The setup's state.** No I/O: a save leaves a [`RoleWrite`] for the
/// window to take, and the setup's end is left for the window's book.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Setup {
    /// Whether the setup ended on this install, as the window's book says.
    /// `None` until the window has said: nothing shows before then, so a
    /// setup never flashes over a Bot whose setup is over.
    told: Option<bool>,
    /// The text, as typed.
    text: String,
    save: RoleSave,
    serial: u64,
    write: Option<RoleWrite>,
    /// Ended here, not yet in the window's book.
    ended: bool,
    /// What a read said of the Role page.
    role: RoleKnown,
    read_serial: u64,
    read: Option<RoleRead>,
}

impl Setup {
    /// **The window's word on whether this Bot's setup ended.** `true`
    /// when what shows may have changed.
    pub(crate) fn tell(&mut self, dismissed: bool) -> bool {
        if self.told == Some(dismissed) {
            return false;
        }
        self.told = Some(dismissed);
        true
    }

    /// Whether the setup shows: not ended on this install, and the Role
    /// page read as empty.
    pub(crate) fn active(&self) -> bool {
        self.told == Some(false) && self.role == RoleKnown::Empty
    }

    /// What a read said of the Role page. Test only.
    #[cfg(test)]
    pub(crate) fn role_known(&self) -> RoleKnown {
        self.role
    }

    /// **Ask whether the Role page is empty**, once: when the setup has not
    /// ended on this install and nothing is known of the page yet. `true`
    /// when a read was left for the window.
    pub(crate) fn read_role(&mut self, bot: BotId, page: BotPage) -> bool {
        if self.told != Some(false) || self.role != RoleKnown::Unknown {
            return false;
        }
        self.read_serial = self.read_serial.wrapping_add(1);
        self.read = Some(RoleRead {
            serial: self.read_serial,
            bot,
            page,
        });
        self.role = RoleKnown::Reading;
        true
    }

    /// The read the setup left, for the window. Taken once.
    pub(crate) fn take_read(&mut self) -> Option<RoleRead> {
        self.read.take()
    }

    /// **The window's worker answered read `serial`**: `Some(true)` for a
    /// page with nothing under its title, `Some(false)` for one that holds
    /// something, `None` when the read failed. Only the read on its way is
    /// answered.
    pub(crate) fn role_read(&mut self, serial: u64, blank: Option<bool>) -> bool {
        if self.role != RoleKnown::Reading || serial != self.read_serial {
            return false;
        }
        self.role = match blank {
            Some(true) => RoleKnown::Empty,
            Some(false) => RoleKnown::Written,
            None => RoleKnown::Failed,
        };
        true
    }

    /// A read that failed is asked again: the tab was shown again.
    pub(crate) fn retry_role_read(&mut self) -> bool {
        if self.role != RoleKnown::Failed {
            return false;
        }
        self.role = RoleKnown::Unknown;
        true
    }

    /// Whether a Role read is with the window's worker.
    pub(crate) fn reading_role(&self) -> bool {
        self.role == RoleKnown::Reading
    }

    /// **The worker found the page no longer empty** when it went to write
    /// `serial`: someone wrote a Role meanwhile. Nothing was written, and
    /// the setup no longer shows.
    pub(crate) fn found_written(&mut self, serial: u64) -> bool {
        if self.save != RoleSave::Saving || serial != self.serial {
            return false;
        }
        self.save = RoleSave::Idle;
        self.role = RoleKnown::Written;
        true
    }

    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn role_save(&self) -> RoleSave {
        self.save
    }

    /// The person typed.
    pub(crate) fn edit(&mut self, text: &str) -> bool {
        if self.text == text {
            return false;
        }
        self.text = text.to_owned();
        true
    }

    /// Whether Save would do anything: the Role page read as empty, there
    /// are words, and no write is on its way.
    pub(crate) fn can_save(&self) -> bool {
        self.role == RoleKnown::Empty
            && !self.text.trim().is_empty()
            && self.save != RoleSave::Saving
    }

    /// **Save.** The typed text becomes one [`RoleWrite`] for the window.
    /// `false` when there is nothing to save or a write is already on its
    /// way.
    pub(crate) fn save(
        &mut self,
        bot: BotId,
        page: BotPage,
        title: String,
        before: String,
        after: String,
    ) -> bool {
        if !self.can_save() {
            return false;
        }
        self.serial = self.serial.wrapping_add(1);
        self.write = Some(RoleWrite {
            serial: self.serial,
            bot,
            page,
            title,
            markdown: self.text.clone(),
            only_if_blank: true,
            before,
            after,
        });
        self.save = RoleSave::Saving;
        true
    }

    /// The write the last Save left, for the window. Taken once.
    pub(crate) fn take_write(&mut self) -> Option<RoleWrite> {
        self.write.take()
    }

    /// **The window's worker answered write `serial`.** Only the write on
    /// its way is answered: saved, the setup is over; failed, it says so
    /// and Save reads *Retry*.
    pub(crate) fn written(&mut self, serial: u64, ok: bool) -> bool {
        if self.save != RoleSave::Saving || serial != self.serial {
            return false;
        }
        if ok {
            self.save = RoleSave::Idle;
            self.end();
            self.role = RoleKnown::Written;
        } else {
            self.save = RoleSave::Failed;
        }
        true
    }

    /// **Cancel**: the setup is over, nothing written. Not while a write
    /// is on its way: its answer decides.
    pub(crate) fn cancel(&mut self) -> bool {
        if !self.active() || self.save == RoleSave::Saving {
            return false;
        }
        self.end();
        true
    }

    /// **A first message was sent**: the setup gives way to the
    /// conversation, for good.
    pub(crate) fn sent(&mut self) -> bool {
        if !self.active() {
            return false;
        }
        self.end();
        true
    }

    fn end(&mut self) {
        if self.told != Some(true) {
            self.ended = true;
        }
        self.told = Some(true);
    }

    /// Whether the setup ended here and the window's book does not know
    /// yet. Taken once.
    pub(crate) fn take_ended(&mut self) -> bool {
        std::mem::take(&mut self.ended)
    }
}

// ------------------------------------------------------------ the book

/// How many Bots the book remembers. Past it the oldest entry goes: a Bot
/// that old with a conversation still empty offers its setup once more.
pub(crate) const BOOK_LIMIT: usize = 512;

/// **The Bots whose setup ended on this install**, oldest first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct SetupBook {
    done: Vec<uuid::Uuid>,
}

impl SetupBook {
    /// Read the session file's line: Bot ids separated by commas. An entry
    /// that is not an id is passed over; a damaged line costs only itself.
    pub(crate) fn parse(line: &str) -> Self {
        let mut book = Self::default();
        for entry in line.split(',') {
            if let Ok(id) = uuid::Uuid::parse_str(entry.trim()) {
                book.insert(id);
            }
        }
        book
    }

    /// The line for the session file; empty when the book is.
    pub(crate) fn to_storage(&self) -> String {
        self.done
            .iter()
            .map(|id| id.simple().to_string())
            .collect::<Vec<_>>()
            .join(",")
    }

    pub(crate) fn contains(&self, bot: BotId) -> bool {
        self.done.contains(&bot.as_uuid())
    }

    fn insert(&mut self, id: uuid::Uuid) -> bool {
        if self.done.contains(&id) {
            return false;
        }
        self.done.push(id);
        if self.done.len() > BOOK_LIMIT {
            let over = self.done.len() - BOOK_LIMIT;
            self.done.drain(..over);
        }
        true
    }

    /// Record that `bot`'s card was ended, or opened again. `true` when the
    /// book changed.
    pub(crate) fn note(&mut self, bot: BotId, dismissed: bool) -> bool {
        let id = bot.as_uuid();
        if dismissed {
            return self.insert(id);
        }
        let before = self.done.len();
        self.done.retain(|held| *held != id);
        self.done.len() != before
    }

    /// Fold in another book: what either holds as ended stays ended.
    pub(crate) fn merge(&mut self, other: Self) -> bool {
        let mut changed = false;
        for id in other.done {
            changed |= self.insert(id);
        }
        changed
    }
}

/// **The process's book.** One, because every window of the process shows
/// the same Bots to the same person.
static BOOK: Mutex<Option<SetupBook>> = Mutex::new(None);

fn with_book<R>(f: impl FnOnce(&mut SetupBook) -> R) -> R {
    let mut guard = BOOK.lock().unwrap_or_else(|error| error.into_inner());
    f(guard.get_or_insert_with(SetupBook::default))
}

/// Fold in the session file's line. **A merge, never a replace**: a second
/// window restoring the line the first wrote changes nothing.
pub(crate) fn restore(line: &str) {
    if line.is_empty() {
        return;
    }
    let read = SetupBook::parse(line);
    with_book(|book| book.merge(read));
}

/// The line for the session file.
pub(crate) fn capture() -> String {
    with_book(|book| book.to_storage())
}

/// Whether `bot`'s card was ended on this install.
pub(crate) fn dismissed(bot: BotId) -> bool {
    with_book(|book| book.contains(bot))
}

/// Record that `bot`'s card was ended, or opened again.
pub(crate) fn note(bot: BotId, dismissed: bool) -> bool {
    with_book(|book| book.note(bot, dismissed))
}

#[cfg(test)]
mod tests;
