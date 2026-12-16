// SPDX-License-Identifier: MPL-2.0

//! **Words brought to a chat from outside it** — typed in the Launcher — put
//! in its message box, and sent at once when that was what was asked for.

use super::*;

/// How long a chat that is still starting keeps the promise to send. After
/// that the words stay in the box: a message that leaves by itself minutes
/// later is not what the person asked for.
const SEND_WITHIN: Duration = Duration::from_secs(30);

pub(crate) struct Asked {
    text: String,
    since: Instant,
}

impl ChatSurface {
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
            if now.saturating_duration_since(asked.since) >= SEND_WITHIN {
                self.asked = None;
            }
            return false;
        }
        self.asked = None;
        self.send_composer()
    }
}

#[cfg(test)]
mod tests;
