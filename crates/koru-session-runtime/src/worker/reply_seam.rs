// SPDX-License-Identifier: MPL-2.0

//! **A reply said in pieces reads as paragraphs** (2026-11-27).
//!
//! An agent that writes, calls a tool and writes again sends its words as
//! one stream of `MessageDelta`s with nothing between the pieces: *"Looking
//! at how the footer is built:"*, a tool call, *"Now the footer change:"*.
//! Every reader of the stream — the chat, a Bot's run, the session view —
//! joined them as written, so the two sentences ran into one line.
//!
//! The seam is put back **here, once, where every provider's events pass**,
//! rather than in each adapter or in each reader: words that resume after a
//! tool call, an approval or a question start a new paragraph. A piece that
//! already ends or starts with a line break is given only what is missing,
//! and the first words of a turn are never touched.

use koru_session_protocol::{AgentEvent, AgentTurnId};

/// What the running turn has said so far, as far as its seams need.
#[derive(Default)]
pub(super) struct ReplySeam {
    /// The turn the words below belong to.
    turn: Option<AgentTurnId>,
    /// Words have been said in this turn.
    said: bool,
    /// The line breaks the words so far end in, at most two.
    trailing_breaks: usize,
    /// Something other than words came since the last of them.
    interrupted: bool,
}

impl ReplySeam {
    /// `event`, with a paragraph break in front of words that resume after
    /// something else.
    pub(super) fn join(&mut self, event: AgentEvent) -> AgentEvent {
        match event {
            AgentEvent::MessageDelta { turn_id, text } => {
                if self.turn != Some(turn_id) {
                    *self = Self {
                        turn: Some(turn_id),
                        ..Self::default()
                    };
                }
                if text.is_empty() {
                    return AgentEvent::MessageDelta { turn_id, text };
                }
                let text = if self.said && self.interrupted {
                    let leading = text.chars().take_while(|c| *c == '\n').count();
                    let missing = 2usize.saturating_sub(self.trailing_breaks + leading);
                    let mut joined = "\n".repeat(missing);
                    joined.push_str(&text);
                    joined
                } else {
                    text
                };
                let trailing = text.chars().rev().take_while(|c| *c == '\n').count();
                self.trailing_breaks = if trailing == text.chars().count() {
                    (self.trailing_breaks + trailing).min(2)
                } else {
                    trailing.min(2)
                };
                self.said = true;
                self.interrupted = false;
                AgentEvent::MessageDelta { turn_id, text }
            }
            AgentEvent::ToolStarted { turn_id, .. }
            | AgentEvent::ToolCompleted { turn_id, .. }
            | AgentEvent::ApprovalRequired { turn_id, .. }
            | AgentEvent::QuestionsRequired { turn_id, .. }
                if self.turn == Some(turn_id) =>
            {
                self.interrupted = true;
                event
            }
            AgentEvent::TurnCompleted { turn_id }
            | AgentEvent::TurnCancelled { turn_id, .. }
            | AgentEvent::TurnFailed { turn_id, .. }
                if self.turn == Some(turn_id) =>
            {
                *self = Self::default();
                event
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delta(turn_id: AgentTurnId, text: &str) -> AgentEvent {
        AgentEvent::MessageDelta {
            turn_id,
            text: text.to_owned(),
        }
    }

    fn said(event: AgentEvent) -> String {
        match event {
            AgentEvent::MessageDelta { text, .. } => text,
            other => panic!("not words: {other:?}"),
        }
    }

    fn tool(turn_id: AgentTurnId) -> AgentEvent {
        AgentEvent::ToolStarted {
            turn_id,
            tool_call_id: koru_session_protocol::ToolCallId::mint(),
            label: "Read".into(),
            input: None,
            parent: None,
        }
    }

    /// **Words after a tool call start a new paragraph**; words streamed
    /// in pieces with nothing between them are left as sent.
    #[test]
    fn words_after_a_tool_start_a_new_paragraph() {
        let turn = AgentTurnId::mint();
        let mut seam = ReplySeam::default();
        assert_eq!(
            said(seam.join(delta(turn, "Looking at how "))),
            "Looking at how "
        );
        assert_eq!(
            said(seam.join(delta(turn, "the footer is built:"))),
            "the footer is built:"
        );
        seam.join(tool(turn));
        assert_eq!(
            said(seam.join(delta(turn, "Now the footer change:"))),
            "\n\nNow the footer change:"
        );
        assert_eq!(said(seam.join(delta(turn, " done"))), " done");
    }

    /// **Only the breaks that are missing**, and none before a turn's first
    /// words or in a new turn.
    #[test]
    fn a_seam_adds_only_the_breaks_that_are_missing() {
        let turn = AgentTurnId::mint();
        let mut seam = ReplySeam::default();
        seam.join(tool(turn));
        assert_eq!(
            said(seam.join(delta(turn, "First"))),
            "First",
            "a turn's first words"
        );
        assert_eq!(said(seam.join(delta(turn, "\n"))), "\n");
        seam.join(tool(turn));
        assert_eq!(
            said(seam.join(delta(turn, "Second"))),
            "\nSecond",
            "one break was there"
        );
        seam.join(tool(turn));
        assert_eq!(
            said(seam.join(delta(turn, "\n\nThird"))),
            "\n\nThird",
            "both were"
        );
        assert_eq!(
            said(seam.join(delta(turn, ""))),
            "",
            "nothing stays nothing"
        );

        let next = AgentTurnId::mint();
        seam.join(AgentEvent::TurnCompleted { turn_id: turn });
        assert_eq!(said(seam.join(delta(next, "Fresh"))), "Fresh", "a new turn");
    }
}
