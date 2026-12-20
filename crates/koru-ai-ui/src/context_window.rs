// SPDX-License-Identifier: MPL-2.0

//! **The chat's context use, for the model picker's *Context* row and its
//! page** (2026-12-02). A share of the window is shown only when the agent
//! reports both what is used and the window's size; nothing is estimated.

use crate::{ChatSurface, usage};
use koru_i18n::{Key, Lang, fill, t};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub used: Option<u64>,
    pub size: Option<u64>,
    pub last_input: Option<u64>,
    pub total_processed: Option<u64>,
    pub attached: usize,
    pub model: String,
    /// The agent lists a `compact` command and no reply is running:
    /// *Compact now* can send it.
    pub compactable: bool,
}

impl Snapshot {
    pub fn fraction(&self) -> Option<f32> {
        match (self.used, self.size) {
            (Some(used), Some(size)) if size > 0 => {
                Some((used as f32 / size as f32).clamp(0.0, 1.0))
            }
            _ => None,
        }
    }

    /// The reported use and window, when the agent said both.
    fn known(&self) -> Option<(u64, u64)> {
        match (self.used, self.size) {
            (Some(used), Some(size)) if size > 0 => Some((used, size)),
            _ => None,
        }
    }

    /// **The picker's *Context* row and page**: what is used and free when
    /// known, the items attached, and *Compact now* while it can be sent.
    pub(crate) fn report(&self, lang: Lang) -> koru_agent_config_ui::picker::report::Report {
        use koru_agent_config_ui::picker::report::{Report, ReportRow};
        let unknown = t(lang, Key::AiContextWindowUnknown).to_owned();
        let (summary, counts, rows) = match self.known() {
            Some((used, size)) => (
                fill(
                    t(lang, Key::AiContextShort),
                    &[
                        &(used.saturating_mul(100) / size).min(100).to_string(),
                        &usage::compact(used),
                        &usage::compact(size),
                    ],
                ),
                fill(
                    t(lang, Key::AiContextTokens),
                    &[&usage::compact(used), &usage::compact(size)],
                ),
                vec![
                    ReportRow {
                        label: t(lang, Key::AiContextUsed).to_owned(),
                        value: usage::compact(used),
                        used: true,
                    },
                    ReportRow {
                        label: t(lang, Key::AiContextFree).to_owned(),
                        value: usage::compact(size.saturating_sub(used)),
                        used: false,
                    },
                ],
            ),
            None => (unknown.clone(), unknown, Vec::new()),
        };
        Report {
            heading: t(lang, Key::AiContextHeading).to_owned(),
            summary,
            fraction: self.fraction(),
            counts,
            rows,
            attached: (self.attached > 0).then(|| {
                fill(
                    t(lang, Key::AiContextWindowAttached),
                    &[&self.attached.to_string()],
                )
            }),
            compact: self
                .compactable
                .then(|| t(lang, Key::AiContextCompactNow).to_owned()),
            open_name: t(lang, Key::AiContextDetails).to_owned(),
        }
    }
}

impl ChatSurface {
    pub(crate) fn reported_context_usage(&self) -> Option<(u64, u64)> {
        if let Some(managed) = &self.managed {
            return managed.context_usage.filter(|&(_, size)| size > 0);
        }
        let transcript = self.transcript.as_ref()?;
        if let Some(&(used, size)) = self.context_window_usage.get(&transcript.chat.id)
            && size > 0
        {
            return Some((used, size));
        }
        // A running attempt cannot inherit the previous reply's context.
        if self.attempt.is_some() {
            return None;
        }
        let last_reply = transcript
            .messages
            .iter()
            .rev()
            .find(|message| message.role == koru_ai_core::ChatRole::Assistant)?;
        if last_reply.provider.as_ref() != Some(&transcript.chat.current_model.provider)
            || last_reply.requested_model.as_deref()
                != Some(transcript.chat.current_model.requested_model.as_str())
        {
            return None;
        }
        transcript
            .usage
            .iter()
            .find(|entry| entry.message_id == last_reply.id)?
            .context
            .as_ref()
            .filter(|context| context.size > 0)
            .map(|context| (context.used, context.size))
    }

    pub(crate) fn context_window_snapshot(&self) -> Option<Snapshot> {
        let transcript = self.transcript.as_ref()?;
        let chat = transcript.chat.id;
        let (used, size) = self
            .reported_context_usage()
            .map_or((None, None), |(used, size)| (Some(used), Some(size)));
        let last_input = transcript
            .usage
            .iter()
            .rev()
            .find_map(|entry| entry.usage.prompt_tokens);
        let total_processed = transcript
            .usage
            .iter()
            .filter_map(|entry| entry.usage.total_tokens)
            .fold(None, |sum: Option<u64>, tokens| {
                Some(sum.unwrap_or(0).saturating_add(tokens))
            });
        let attached = self.strips.get(chat).len() + usize::from(self.context_document.is_some());
        Some(Snapshot {
            used,
            size,
            last_input,
            total_processed,
            attached,
            model: self.chip_label(),
            compactable: self.can_compact(),
        })
    }
}

/// The command an agent compacts its conversation with, as it lists it.
const COMPACT: &str = "compact";

impl ChatSurface {
    /// **Whether *Compact now* can be sent**: the chat's agent lists a
    /// `compact` command (Claude's `/compact`) and no reply is running. An
    /// agent that lists none is not offered it.
    pub(crate) fn can_compact(&self) -> bool {
        !self.reply_busy()
            && !self.observing_bot_thread()
            && self
                .transcript
                .as_ref()
                .and_then(|transcript| transcript.agent_commands.as_ref())
                .is_some_and(|commands| {
                    commands.iter().any(|command| {
                        command.name == COMPACT
                            && command.kind == koru_ai_wire::AgentCommandKindView::Command
                    })
                })
    }

    /// ***Compact now*** (Steven, 2026-12-02): `/compact`, sent as the
    /// chat's next message the way a queued message is — what is being
    /// typed and attached is set aside and put back, never sent with it.
    pub(crate) fn compact_now(&mut self) -> bool {
        if !self.can_compact() {
            return false;
        }
        let Some(chat) = self
            .transcript
            .as_ref()
            .map(|transcript| transcript.chat.id)
        else {
            return false;
        };
        let typing = self.composer.stash();
        let text = format!("/{COMPACT}");
        self.composer.set_message(&text, |_| String::new());
        let composer = self.composer.stash();
        self.composer.unstash(typing);
        let item = crate::queue::Queued {
            routine_context: None,
            mini_app_target: self.queued_mini_app_target(),
            composer,
            attachments: Vec::new(),
            markdown: text,
            documents: false,
        };
        self.send_queued_item(chat, item)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> Snapshot {
        Snapshot {
            used: Some(76_000),
            size: Some(200_000),
            last_input: Some(48_000),
            total_processed: Some(365_000),
            attached: 3,
            model: "Sonnet 5.5".into(),
            compactable: true,
        }
    }

    /// **The row and the page say only what the agent reported** (Steven,
    /// 2026-12-02): the share, used and free, the items attached, and
    /// *Compact now* while it can be sent.
    #[test]
    fn the_context_row_and_page_show_the_reported_window() {
        let report = snapshot().report(Lang::En);
        assert_eq!(report.heading, "Context");
        assert_eq!(report.summary, "38% · 76k of 200k");
        assert_eq!(report.counts, "76k of 200k tokens");
        assert!((report.fraction.unwrap() - 0.38).abs() < 0.001);
        assert_eq!(
            report
                .rows
                .iter()
                .map(|row| (row.label.as_str(), row.value.as_str(), row.used))
                .collect::<Vec<_>>(),
            [("Used", "76k", true), ("Free", "124k", false)]
        );
        assert_eq!(report.attached.as_deref(), Some("3 items attached"));
        assert_eq!(report.compact.as_deref(), Some("Compact now"));
        assert!(report.page_height(320.0) > report.height(320.0));
    }

    /// Unreported, the row says so; no rows, no bar's share, no guess.
    #[test]
    fn an_unreported_window_is_not_guessed() {
        let report = Snapshot {
            used: None,
            attached: 0,
            compactable: false,
            ..snapshot()
        }
        .report(Lang::En);
        assert_eq!(report.summary, "Current context usage not reported");
        assert_eq!(report.fraction, None);
        assert!(report.rows.is_empty());
        assert_eq!(report.attached, None);
        assert_eq!(report.compact, None);
    }
}
