// SPDX-License-Identifier: MPL-2.0

//! What a Bot on a cloud computer says it is doing.
//!
//! A cloud seat names the work in flight with one of a closed list of
//! words. It never sends a command, a path, a query or any other detail,
//! so there is nothing here to hide and nothing to show but the word. The
//! engine turns each into a call whose label is
//! [`koru_ai_core::CLOUD_STEP_LABEL`] and the word; this is where the word
//! becomes what a person reads, in their language, with the strings local
//! Bots already use for the same work.
use koru_ai_core::ToolActivity;
use koru_i18n::{Key, Lang, t};

use crate::tool_groups::StepKind;

#[cfg(test)]
mod tests;

/// One named cloud step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Step {
    /// What it says while it goes on. `None` for a name this build does
    /// not know, which shows nothing.
    pub says: Option<Key>,
    /// The kind of step it is counted as once it is over. `None` for what
    /// is not work on anything: waiting, and waiting to be allowed.
    pub kind: Option<StepKind>,
}

impl Step {
    pub(crate) fn line(self, lang: Lang) -> String {
        self.says.map(|key| t(lang, key).into()).unwrap_or_default()
    }
}

/// The cloud step a call stands for, if it is one.
pub(crate) fn of(call: &ToolActivity) -> Option<Step> {
    let name = koru_ai_core::cloud_step(call.agent_label.as_deref()?)?;
    Some(named(name).unwrap_or(Step {
        says: None,
        kind: None,
    }))
}

/// The words of `activity-v1`, each with the string a local Bot shows for
/// the same thing.
fn named(name: &str) -> Option<Step> {
    let (says, kind) = match name {
        "waiting" => (Key::AiActivityWaiting, None),
        "thinking" => (Key::AiThinking, None),
        "typing" => (Key::AiActivityTyping, None),
        "reading" => (Key::AiStepReading, Some(StepKind::Read)),
        "searching_files" => (Key::AiStepSearchingFiles, Some(StepKind::SearchFiles)),
        "searching_web" => (Key::AiStepSearchingWeb, Some(StepKind::Web)),
        "reading_web" => (Key::AiActivityReadWeb, Some(StepKind::Web)),
        "running_command" => (Key::AiStepRunning, Some(StepKind::Command)),
        "editing" => (Key::AiStepEditing, Some(StepKind::Edit)),
        "using_koru" => (Key::AiStepUsingKoru, Some(StepKind::Koru)),
        "using_tool" => (Key::AiStepUsingTool, Some(StepKind::Tool)),
        "waiting_permission" => (Key::AiStepWaitingPermission, None),
        _ => return None,
    };
    Some(Step {
        says: Some(says),
        kind,
    })
}
