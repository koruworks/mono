// SPDX-License-Identifier: MPL-2.0

//! **Adaptive frame-paced reveal buffer for streaming chat replies.**
//!
//! Model deltas arrive in irregular bursts — 16ms/256-byte coalesced server
//! chunks, multi-sentence ACP/Codex blocks, or 500ms Bot observation polls.
//! Painting every arriving chunk immediately makes fast streaming look
//! stroboscopic and jumpy.
//!
//! [`StreamPacer`] decouples the received text (`draft` / `live.text`) from
//! what is currently visible on screen:
//! - Small single-token arrivals while caught up (`<= IMMEDIATE_CHARS`) appear
//!   immediately with zero added latency.
//! - Larger bursts reveal the first word-snapped step immediately (0ms first-
//!   token latency) and glide out the remainder at 60fps along word boundaries
//!   using a velocity proportional to the unrevealed backlog, draining any
//!   burst within ~220ms so fast models never fall behind.
//! - Tabs left in the background snap straight to caught-up on return instead
//!   of replaying old text, and once caught up the pacer requests zero redraws.

use std::time::{Duration, Instant};

use koru_ai_core::MessageId;

/// Pacing tick (~60 fps) requested while unrevealed text remains.
pub(crate) const FRAME: Duration = Duration::from_millis(16);

/// Small arrivals while already caught up reveal immediately with 0ms latency;
/// larger bursts reveal this much (word-snapped) on frame 0 and glide the rest.
const IMMEDIATE_CHARS: usize = 16;

/// Minimum brisk reveal speed in Unicode scalars per second once gliding.
const MIN_CHARS_PER_SEC: f32 = 75.0;

/// Target catch-up horizon: `backlog / CATCHUP_SECS` scales smoothly so even a
/// 400-character burst drains in ~220ms instead of lagging behind the model.
const CATCHUP_SECS: f32 = 0.22;

/// Maximum extra scalars to look ahead to finish the current word so wrapped
/// lines do not jitter mid-word, while capping long URLs or identifiers.
const MAX_WORD_SNAP: usize = 12;

/// Cap per-frame elapsed time used for velocity integration.
const MAX_DT_SECS: f32 = 0.1;

/// If no frame ticked for this long (e.g. tab was hidden), snap to caught-up
/// rather than replaying stale text.
const SNAP_AFTER: Duration = Duration::from_millis(500);

/// Duration over which the soft leading-edge fade settles to full ink after
/// the latest revealed word.
pub(crate) const FADE_DURATION: Duration = Duration::from_millis(140);

/// Maximum width (logical px) of the horizontal leading-edge fade ramp on the
/// final line of a live streaming block.
const FADE_MAX_WIDTH: f32 = 84.0;

/// Starting ink alpha right at the advancing tip before easing up to `1.0`.
const FADE_MIN_ALPHA: f32 = 0.18;

/// Frame-paced reveal cursor for one live streaming reply.
#[derive(Default)]
pub(crate) struct StreamPacer {
    key: Option<(MessageId, usize)>,
    shown_bytes: usize,
    target_bytes: usize,
    carry: f32,
    last_tick: Option<Instant>,
    last_reveal_at: Option<Instant>,
}

impl StreamPacer {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Reveal all of `text` immediately (e.g. interrupted turn or tab hidden).
    pub fn flush(&mut self, id: MessageId, start: usize, text: &str) {
        self.key = Some((id, start));
        self.shown_bytes = text.len();
        self.target_bytes = text.len();
        self.carry = 0.0;
        self.last_tick = None;
        self.last_reveal_at = None;
    }

    /// Reconcile with the latest received `text` at `now`. Returns `true` when
    /// the revealed byte offset changed and the caller should re-layout the
    /// live tail block.
    pub fn sync(&mut self, id: MessageId, start: usize, text: &str, now: Instant) -> bool {
        let key = (id, start);
        let reset = self.key != Some(key)
            || text.len() < self.shown_bytes
            || !text.is_char_boundary(self.shown_bytes);
        let prev_shown = if reset {
            self.key = Some(key);
            self.shown_bytes = 0;
            self.target_bytes = 0;
            self.carry = 0.0;
            self.last_tick = Some(now);
            self.last_reveal_at = None;
            0
        } else {
            self.shown_bytes
        };

        let was_caught_up = self.shown_bytes == self.target_bytes;
        self.target_bytes = text.len();

        if self.shown_bytes >= text.len() {
            self.shown_bytes = text.len();
            self.carry = 0.0;
            self.last_tick = Some(now);
            return self.shown_bytes != prev_shown;
        }

        if was_caught_up {
            // Fresh text arrived while we were caught up: reveal tiny single-
            // token deltas at once, or reveal the first word-snapped step of a
            // larger burst immediately (0ms first-token latency) and glide the
            // rest on subsequent frames.
            let remaining_chars = text[self.shown_bytes..].chars().count();
            if remaining_chars <= IMMEDIATE_CHARS {
                self.shown_bytes = text.len();
            } else {
                let (next, _) = advance_word_snapped(text, self.shown_bytes, IMMEDIATE_CHARS);
                self.shown_bytes = next;
            }
            self.carry = 0.0;
            self.last_tick = Some(now);
            if self.shown_bytes > prev_shown {
                self.last_reveal_at = Some(now);
            }
            return self.shown_bytes != prev_shown;
        }

        let Some(last) = self.last_tick else {
            self.last_tick = Some(now);
            return false;
        };
        let dt = now.saturating_duration_since(last);
        if dt >= SNAP_AFTER {
            self.shown_bytes = text.len();
            self.carry = 0.0;
            self.last_tick = Some(now);
            self.last_reveal_at = None;
            return self.shown_bytes != prev_shown;
        }
        if dt.is_zero() {
            return false;
        }

        let backlog_chars = text[self.shown_bytes..].chars().count();
        let rate = MIN_CHARS_PER_SEC.max(backlog_chars as f32 / CATCHUP_SECS);
        let dt_secs = dt.as_secs_f32().min(MAX_DT_SECS);
        let budget = rate * dt_secs + self.carry;
        if budget >= 1.0 {
            let min_chars = (budget.floor() as usize).max(1);
            let (next, advanced) = advance_word_snapped(text, self.shown_bytes, min_chars);
            self.shown_bytes = next;
            self.carry = (budget - advanced as f32).max(0.0);
            self.last_tick = Some(now);
            if self.shown_bytes > prev_shown {
                self.last_reveal_at = Some(now);
            }
        }
        self.shown_bytes != prev_shown
    }

    /// The currently revealed prefix of `text`.
    pub fn shown<'a>(&self, id: MessageId, start: usize, text: &'a str) -> &'a str {
        if self.key != Some((id, start)) {
            return text;
        }
        let mut end = self.shown_bytes.min(text.len());
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        &text[..end]
    }

    /// True while unrevealed text remains and another frame tick is needed.
    pub fn is_pending(&self) -> bool {
        self.shown_bytes < self.target_bytes
    }

    /// Leading-edge fade parameters `(fade_width_px, edge_alpha)` at `now`, or
    /// `None` once the fade has settled to full ink.
    pub fn edge_fade(&self, now: Instant) -> Option<(f32, f32)> {
        if self.shown_bytes == 0 {
            return None;
        }
        let at = self.last_reveal_at?;
        let elapsed = now.saturating_duration_since(at);
        if elapsed >= FADE_DURATION {
            return None;
        }
        let t = (elapsed.as_secs_f32() / FADE_DURATION.as_secs_f32()).clamp(0.0, 1.0);
        // Ease-out quadratic: rapid initial reveal, gentle final settle.
        let eased = 1.0 - (1.0 - t) * (1.0 - t);
        let fade_width = FADE_MAX_WIDTH * (1.0 - eased);
        let edge_alpha = FADE_MIN_ALPHA + (1.0 - FADE_MIN_ALPHA) * eased;
        if fade_width <= 0.5 || edge_alpha >= 0.999 {
            None
        } else {
            Some((fade_width, edge_alpha))
        }
    }

    /// True while the leading-edge fade is still settling toward full ink.
    pub fn is_fading(&self, now: Instant) -> bool {
        self.edge_fade(now).is_some()
    }

    /// Advance the paint-only fade clock without touching layout. Returns
    /// `true` while fading, plus once more on the settling frame that clears
    /// `last_reveal_at` so the final frame paints at 100% solid ink.
    pub fn step_fade(&mut self, now: Instant) -> bool {
        let Some(at) = self.last_reveal_at else {
            return false;
        };
        if now.saturating_duration_since(at) >= FADE_DURATION {
            self.last_reveal_at = None;
            return true;
        }
        true
    }

    /// Clear any active fade immediately (e.g. under reduced motion).
    pub fn clear_fade(&mut self) {
        self.last_reveal_at = None;
    }
}

/// Advance at least `min_chars` Unicode scalars from `from_bytes` in `text`,
/// snapping forward up to [`MAX_WORD_SNAP`] scalars to finish an in-progress
/// word so wrapped lines do not flicker mid-word.
fn advance_word_snapped(text: &str, from_bytes: usize, min_chars: usize) -> (usize, usize) {
    let slice = &text[from_bytes..];
    let mut iter = slice.char_indices().peekable();
    let mut advanced = 0usize;
    let mut byte_len = 0usize;
    let mut last_char = None;

    while advanced < min_chars {
        let Some((idx, ch)) = iter.next() else {
            return (text.len(), advanced);
        };
        byte_len = idx + ch.len_utf8();
        last_char = Some(ch);
        advanced += 1;
    }

    // If we landed inside a word (last char wasn't whitespace and next char
    // isn't whitespace), look ahead briefly to complete the word cleanly.
    if last_char.is_some_and(|ch| !ch.is_whitespace()) {
        let mut snapped = 0usize;
        while snapped < MAX_WORD_SNAP {
            let Some(&(idx, next_ch)) = iter.peek() else {
                break;
            };
            if next_ch.is_whitespace() {
                break;
            }
            iter.next();
            byte_len = idx + next_ch.len_utf8();
            advanced += 1;
            snapped += 1;
        }
    }

    (from_bytes + byte_len, advanced)
}

#[cfg(test)]
mod tests;
