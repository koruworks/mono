// SPDX-License-Identifier: MPL-2.0

//! **Live thinking status for Bots and direct chats.**
//!
//! Avoids sitting statically on *"Thinking…"* during long turns without ever
//! inventing a fake tool action:
//! 1. If the model is streaming reasoning text with structured Markdown
//!    headings (`**Comparing options**` or `## Checking timeline`), show the
//!    latest headline (the ChatGPT / Grok / Gemini pattern).
//! 2. Otherwise start on *"Thinking…"* for the first four seconds so quick
//!    replies stay crisp, then step calmly every 4.5 seconds through a small
//!    localized set of honest thinking phrases.

use std::borrow::Cow;

use koru_i18n::{Key, Lang, t};

/// Hold the initial *"Thinking…"* beat for this long before rotating.
pub(crate) const INITIAL_HOLD_MS: i64 = 6_000;
/// Cadence between subsequent calm phrases once past [`INITIAL_HOLD_MS`].
pub(crate) const STEP_MS: i64 = 8_000;

const MAX_HEADLINE_CHARS: usize = 64;

const CALM_FOLLOWUPS: [Key; 12] = [
    Key::AiThinkingConsidering,
    Key::AiThinkingWorkingThrough,
    Key::AiThinkingPiecingTogether,
    Key::AiThinkingWeighingDetails,
    Key::AiThinkingPuttingTogether,
    Key::AiThinkingThinkingThrough,
    Key::AiThinkingSortingDetails,
    Key::AiThinkingLookingCloser,
    Key::AiThinkingConnectingDots,
    Key::AiThinkingOrganizingThoughts,
    Key::AiThinkingFramingAnswer,
    Key::AiThinkingCheckingAngles,
];

/// Strides coprime to `CALM_FOLLOWUPS.len()` (12) so consecutive turns walk
/// through all 12 phrases without repeating the same neighbor order.
const STRIDES: [usize; 4] = [1, 5, 7, 11];

/// Choose the status line to display while a Bot or chat is thinking.
pub(crate) fn label(lang: Lang, reasoning: &str, elapsed_ms: i64, seed: u128) -> Cow<'static, str> {
    if let Some(headline) = extract_headline(reasoning) {
        return Cow::Owned(headline);
    }
    Cow::Borrowed(calm_phrase(lang, elapsed_ms, seed))
}

/// Calm localized fallback phrase based on how long the turn has been thinking.
/// Always starts with *"Thinking…"* for the first [`INITIAL_HOLD_MS`].
pub(crate) fn calm_phrase(lang: Lang, elapsed_ms: i64, seed: u128) -> &'static str {
    if elapsed_ms < INITIAL_HOLD_MS {
        return t(lang, Key::AiThinking);
    }
    let step = ((elapsed_ms - INITIAL_HOLD_MS) / STEP_MS) as usize;
    let start = (seed as usize) % CALM_FOLLOWUPS.len();
    let stride = STRIDES[((seed >> 8) as usize) % STRIDES.len()];
    t(
        lang,
        CALM_FOLLOWUPS[(start + step.wrapping_mul(stride)) % CALM_FOLLOWUPS.len()],
    )
}

/// Extract the latest structured heading (`**Bold title**` or `# Title`) from
/// streaming reasoning text. Raw chain-of-thought prose is ignored so messy
/// inner monologue never leaks onto the status line.
pub(crate) fn extract_headline(reasoning: &str) -> Option<String> {
    if reasoning.trim().is_empty() {
        return None;
    }
    let mut latest: Option<&str> = None;
    for raw_line in reasoning.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        // Markdown heading: `# Title`, `## Title`, `### Title`.
        if let Some(rest) = strip_atx_heading(line)
            && is_clean_headline(rest)
        {
            latest = Some(rest);
            continue;
        }
        // Bold heading at line start: `**Comparing pricing options**` (optionally
        // followed by a short colon or end-of-line).
        if let Some(rest) = line.strip_prefix("**")
            && let Some(end) = rest.find("**")
        {
            let title = rest[..end].trim();
            let trailing = rest[end + 2..].trim();
            if (trailing.is_empty() || trailing == ":" || trailing == "—")
                && is_clean_headline(title)
            {
                latest = Some(title);
            }
        }
    }
    latest.map(format_headline)
}

fn strip_atx_heading(line: &str) -> Option<&str> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = line[hashes..].strip_prefix(' ')?;
    let title = rest.trim().trim_end_matches('#').trim();
    // Strip surrounding `**...**` inside a heading if the model doubled up.
    let title = title
        .strip_prefix("**")
        .and_then(|s| s.strip_suffix("**"))
        .map(str::trim)
        .unwrap_or(title);
    Some(title)
}

fn is_clean_headline(text: &str) -> bool {
    let trimmed = text.trim_end_matches(['.', ':', ';', ' ']);
    let count = trimmed.chars().count();
    (3..=96).contains(&count)
        && !trimmed.contains('`')
        && !trimmed.contains("http://")
        && !trimmed.contains("https://")
}

fn format_headline(text: &str) -> String {
    let cleaned = text.trim().trim_end_matches(['.', ':', ';', ' ']);
    if cleaned.chars().count() <= MAX_HEADLINE_CHARS {
        return format!("{cleaned}…");
    }
    let mut end = 0usize;
    let mut last_space = None;
    for (count, (idx, ch)) in cleaned.char_indices().enumerate() {
        if count >= MAX_HEADLINE_CHARS {
            break;
        }
        if ch.is_whitespace() {
            last_space = Some(idx);
        }
        end = idx + ch.len_utf8();
    }
    let cut = last_space.filter(|&pos| pos > end / 2).unwrap_or(end);
    format!("{}…", cleaned[..cut].trim_end())
}

#[cfg(test)]
mod tests;
