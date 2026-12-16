// SPDX-License-Identifier: MPL-2.0

//! **What is brought to a chat from outside it** — typed or pasted in the
//! Launcher — put in its message box, and sent at once when that was what was
//! asked for.

use std::path::PathBuf;

use super::*;

/// Whatever the host wants kept for as long as handed words could be lost.
///
/// The chat only holds it: it is dropped when the service accepts a message
/// here, and with the chat when that is closed without sending.
pub type WordsKeeper = Box<dyn std::any::Any>;

/// How long a chat that is still starting keeps the promise to send. After
/// that the words stay in the box: a message that leaves by itself minutes
/// later is not what the person asked for.
const SEND_WITHIN: Duration = Duration::from_secs(30);

pub(crate) struct Asked {
    text: String,
    since: Instant,
}

/// What goes with the words.
pub enum Brought {
    Picture(koru_clipboard::PngBitmap),
    /// A picture from the clipboard that somebody wrote to a file. It has no
    /// name of its own.
    PictureFile(PathBuf),
    Files(Vec<PathBuf>),
}

impl ChatSurface {
    /// Attach `brought` as soon as there is a chat to attach it to, just as if
    /// it was pasted there.
    pub fn bring(&mut self, brought: Brought) {
        self.brought = Some(brought);
        self.brought_said = false;
    }

    /// Whether something was brought that is not attached yet.
    pub fn waits_for_brought(&self) -> bool {
        self.brought.is_some()
    }

    /// Attach what was brought, once there is a chat. One that is not made yet
    /// is made for it, and takes it when the service has it.
    pub(crate) fn maintain_brought(&mut self) -> bool {
        if self.brought.is_none() || self.paste_after_create.is_some() {
            return false;
        }
        if self.transcript.is_none() {
            // Nobody is chosen to answer here. Said once: it can be dismissed.
            let says = self.settings.is_some() && !self.brought_said;
            if says {
                self.say_brought_waits();
            }
            return says;
        }
        if self.brought_said && self.status.as_deref() == Some(self.brought_waits()) {
            self.status = None;
        }
        self.begin_attachment_paste()
    }

    fn brought_waits(&self) -> &'static str {
        koru_i18n::t(self.lang, koru_i18n::Key::LchBroughtWaits)
    }

    /// It is not in the message box yet, so the chat says where it is.
    fn say_brought_waits(&mut self) {
        self.brought_said = true;
        self.status = Some(self.brought_waits().to_owned());
    }

    /// Nobody here can look at it, which the chat says: the words wait for the
    /// person to decide.
    pub(crate) fn refuse_brought(&mut self) {
        if self.brought.take().is_some() {
            self.asked = None;
        }
    }

    /// Put `text` in the message box, with the caret after it. With `send` it
    /// goes as soon as the chat can send — and when it cannot, the words are
    /// where they were put and the chat says what is missing, as it does for
    /// a message sent by hand.
    pub fn hand_words(&mut self, text: &str, send: bool) {
        self.composer.set_text(text);
        self.focus = Focus::Composer;
        self.asked = send.then(|| Asked {
            text: text.trim().to_owned(),
            since: Instant::now(),
        });
    }

    /// Keep `keeper` until the words are somewhere safe. See [`WordsKeeper`].
    pub fn keep_until_sent(&mut self, keeper: WordsKeeper) {
        self.words_keeper = Some(keeper);
    }

    /// Still waiting: give the sending up once it has been too long.
    fn asked_too_long_ago(&mut self, now: Instant) -> bool {
        self.asked
            .take_if(|asked| now.saturating_duration_since(asked.since) >= SEND_WITHIN);
        false
    }

    /// Send what was handed over, once there is something to send it to.
    pub(crate) fn maintain_asked(&mut self, now: Instant) -> bool {
        let Some(asked) = &self.asked else {
            return false;
        };
        // Edited since: it is the person's to send now.
        if self.composer.message().markdown.trim() != asked.text {
            self.asked = None;
            return false;
        }
        // The service has not said yet who answers here.
        if self.settings.is_none() && self.transcript.is_none() {
            return self.asked_too_long_ago(now);
        }
        if let Some(chat) = self.shown_chat_id()
            && (self.brought.is_some() || self.strips.storing(chat) > 0)
        {
            return self.asked_too_long_ago(now);
        }
        self.asked = None;
        let sent = self.send_composer();
        if self.brought.is_some() && self.transcript.is_none() {
            // Opening the list of agents may have said something else.
            self.say_brought_waits();
        }
        sent
    }
}

#[cfg(test)]
mod tests;
