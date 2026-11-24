// SPDX-License-Identifier: MPL-2.0

//! **A Routine result's card** (Steven, 2026-11-24): what a Bot asks the
//! person, drawn as a card — a title, a few words, the documents it is
//! about, a draft the person can take, and the buttons to answer with.
//!
//! A Bot declares it with its `show_card` tool during the Routine run; the
//! review card draws it above the Bot's own words, which stay as they are.
//! A press goes back to the Bot as the person's reply to that result: the
//! Bot does the work in its next turn, never Koru on its own.
//!
//! Every field is bounded here, once, so the engine refuses an oversized
//! card and every reader can trust what it gets.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The longest title, in characters.
pub const RESULT_CARD_TITLE_MAX: usize = 200;
/// The longest body, in characters.
pub const RESULT_CARD_BODY_MAX: usize = 2_000;
/// The longest draft, in characters.
pub const RESULT_CARD_DRAFT_MAX: usize = 4_000;
/// The longest button, document or detail label, in characters.
pub const RESULT_CARD_LABEL_MAX: usize = 60;
/// At most this many buttons.
pub const RESULT_CARD_ACTIONS_MAX: usize = 3;
/// At most this many documents.
pub const RESULT_CARD_DOCUMENTS_MAX: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResultCard {
    /// The question or the news, in one line.
    pub title: String,
    /// A few words of context, Markdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Koru documents the card is about, each with *Open*.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub documents: Vec<ResultCardDocument>,
    /// Text the Bot prepared for the person to send or use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<ResultCardDraft>,
    /// The answers, in order; at most one is primary.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<ResultCardAction>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResultCardDocument {
    pub document: Uuid,
    pub label: String,
    /// One quiet line under the label, such as "Doc · 1 page".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResultCardDraft {
    pub text: String,
    /// The person may edit it before answering. On unless the Bot says not.
    #[serde(default = "editable")]
    pub editable: bool,
}

fn editable() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ResultCardAction {
    /// The Bot's own name for the answer, returned with the press.
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub primary: bool,
}

/// Why a card was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultCardError {
    Empty,
    TooLong,
    TooMany,
    TwoPrimaries,
    RepeatedAction,
}

fn bounded(text: &str, max: usize) -> Result<(), ResultCardError> {
    if text.trim().is_empty() {
        return Err(ResultCardError::Empty);
    }
    if text.chars().count() > max {
        return Err(ResultCardError::TooLong);
    }
    Ok(())
}

impl ResultCard {
    /// **The card's bounds**, the same for the engine that stores it and
    /// every surface that draws it.
    pub fn validate(&self) -> Result<(), ResultCardError> {
        bounded(&self.title, RESULT_CARD_TITLE_MAX)?;
        if let Some(body) = &self.body {
            bounded(body, RESULT_CARD_BODY_MAX)?;
        }
        if let Some(draft) = &self.draft {
            bounded(&draft.text, RESULT_CARD_DRAFT_MAX)?;
        }
        if self.documents.len() > RESULT_CARD_DOCUMENTS_MAX
            || self.actions.len() > RESULT_CARD_ACTIONS_MAX
        {
            return Err(ResultCardError::TooMany);
        }
        for document in &self.documents {
            bounded(&document.label, RESULT_CARD_LABEL_MAX)?;
            if let Some(detail) = &document.detail {
                bounded(detail, RESULT_CARD_LABEL_MAX)?;
            }
        }
        for (index, action) in self.actions.iter().enumerate() {
            bounded(&action.id, RESULT_CARD_LABEL_MAX)?;
            bounded(&action.label, RESULT_CARD_LABEL_MAX)?;
            if self.actions[..index].iter().any(|a| a.id == action.id) {
                return Err(ResultCardError::RepeatedAction);
            }
        }
        if self.actions.iter().filter(|a| a.primary).count() > 1 {
            return Err(ResultCardError::TwoPrimaries);
        }
        Ok(())
    }

    /// **What a press says to the Bot**: the button's own words and its
    /// id, then the draft as the person left it.
    pub fn reply(&self, action: &ResultCardAction, draft: Option<&str>) -> String {
        let mut reply = format!("{} [{}]", action.label, action.id);
        if let Some(draft) = draft.or(self.draft.as_ref().map(|d| d.text.as_str())) {
            reply.push_str("\n\n");
            reply.push_str(draft);
        }
        reply
    }
}

#[cfg(test)]
mod tests;
