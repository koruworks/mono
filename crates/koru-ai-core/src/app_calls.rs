// SPDX-License-Identifier: MPL-2.0

//! A call a chat makes to the app it is over, and that waits for the app's
//! answer.
//!
//! The agent calls one tool. The AI worker holds the call, the Koru window
//! that shows the app is told, and what the window answers is what the agent
//! hears. Only the window can answer: it alone has the app's tab, its
//! workspace and its revision.
//!
//! This is not the mini-app road ([`crate::mini_apps`]). That one offers a
//! result to a host and never hears back, carries 4,096 bytes, and is closed
//! while mini apps are off.

use crate::{AiToolDefinition, AiToolSafety, WorkspaceId};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};
use std::time::Duration;
use uuid::Uuid;

/// The one tool. It sends a whole app.
pub const TOOL: &str = "save_app";

/// A whole app, in the tool's arguments.
pub const MAX_BYTES: usize = 64 * 1024;

/// How long the worker holds a call for the window's answer.
pub const CALL_LIMIT: Duration = Duration::from_secs(30);

/// Refusals in a row that end a turn's permission.
pub const FAILURE_LIMIT: u8 = 3;

/// How long the window has for both of its checks. Over it, it answers
/// *too slow* and writes nothing.
pub const CHECK_LIMIT: Duration = Duration::from_secs(10);

/// How long a call the window claimed is still held for the window's
/// answer: the time of one save to disk, with room.
pub const CLAIM_LIMIT: Duration = Duration::from_secs(3);

const PREFIX: &str = "koru-app-";

/// The permission of one turn, as the agent is given it. Minted by the AI
/// worker, it names no app and no workspace, and `Debug` never prints it.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "AppCallCapability"))]
#[serde(transparent)]
pub struct Capability(
    #[cfg_attr(feature = "schema", schemars(length(min = 45, max = 45)))] pub String,
);

impl std::fmt::Debug for Capability {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Capability([redacted])")
    }
}

impl Capability {
    /// The bytes of one permission.
    pub const BYTES: usize = 45;
    /// What every permission starts with.
    pub const PREFIX: &'static str = PREFIX;
    /// What stands in its place wherever text leaves the adapter.
    pub const REDACTED: &'static str = "[redacted app permission]";

    pub fn mint() -> Self {
        Self(format!("{PREFIX}{}", Uuid::new_v4()))
    }

    pub fn valid(&self) -> bool {
        self.0.strip_prefix(PREFIX).is_some_and(|rest| {
            rest.len() == 36
                && Uuid::parse_str(rest).is_ok_and(|id| {
                    !id.is_nil() && id.hyphenated().to_string().eq_ignore_ascii_case(rest)
                })
        })
    }

    /// Whether `text` holds a permission, live or not.
    pub fn in_text(text: &str) -> bool {
        text.match_indices(PREFIX).any(|(start, _)| {
            text.get(start..start + Self::BYTES)
                .is_some_and(|found| Self(found.into()).valid())
        })
    }
}

/// `text` with every permission taken out.
pub fn redact(text: &str) -> String {
    let mut rest = text;
    let mut clean = String::with_capacity(text.len());
    while let Some(start) = rest.find(PREFIX) {
        clean.push_str(&rest[..start]);
        rest = &rest[start..];
        if rest
            .get(..Capability::BYTES)
            .is_some_and(|found| Capability(found.into()).valid())
        {
            clean.push_str(Capability::REDACTED);
            rest = &rest[Capability::BYTES..];
        } else {
            clean.push_str(&rest[..1]);
            rest = &rest[1..];
        }
    }
    clean.push_str(rest);
    clean
}

/// Which app a message was sent over, said by the window that shows it.
/// Never a tool argument, and never kept with the chat.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "AppCallHost"))]
#[serde(deny_unknown_fields)]
pub struct Host {
    /// The chat surface that sent the message, and that will be told.
    pub renderer_id: Uuid,
    /// This message.
    pub request_id: Uuid,
    pub workspace_id: WorkspaceId,
    /// The app's id.
    #[cfg_attr(feature = "schema", schemars(length(min = 2, max = 64)))]
    pub app: String,
}

impl Host {
    /// A host a worker may give a permission to.
    pub fn valid(&self) -> bool {
        !self.renderer_id.is_nil() && !self.request_id.is_nil() && is_app_id(&self.app)
    }
}

/// The app as it was when a message was sent: what the agent is given to
/// change. Taken when the message is sent, not when it was typed, so a
/// message that waited behind another is about the app as it is by then.
///
/// **An app's own text**, which can quote a person's titles. It travels with
/// the one message, is never kept with the chat, and `Debug` prints none of
/// it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "AppCallState"))]
#[serde(deny_unknown_fields)]
pub struct AppState {
    /// What a save made from these files names as the one it started from.
    pub revision: u64,
    #[cfg_attr(feature = "schema", schemars(length(max = 320)))]
    pub name: String,
    #[cfg_attr(feature = "schema", schemars(length(max = 48)))]
    pub icon: String,
    /// Every file by its path in the app, as text.
    pub files: std::collections::BTreeMap<String, String>,
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "AppState(revision {}, {} files not printed)",
            self.revision,
            self.files.len()
        )
    }
}

impl AppState {
    /// The most files an app has (`koru-apps`).
    pub const MAX_FILES: usize = 64;

    /// The app as an agent is shown it. As JSON, so a name or a file cannot
    /// be taken for part of the text around it.
    pub fn told(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }

    /// An app a worker may hand to an agent: within what an app may be.
    pub fn valid(&self) -> bool {
        let bytes: usize = self
            .files
            .iter()
            .map(|(path, text)| path.len() + text.len())
            .sum();
        self.revision > 0
            && self.name.len() <= 320
            && self.icon.len() <= 48
            && self.files.len() <= Self::MAX_FILES
            && bytes <= MAX_BYTES + Self::MAX_FILES * 128
    }
}

/// What a message says about the app it was sent over: which window to
/// tell, and the app as it was then.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "AppCallOver"))]
#[serde(deny_unknown_fields)]
pub struct Over {
    pub host: Host,
    pub state: AppState,
}

impl Over {
    pub fn valid(&self) -> bool {
        self.host.valid() && self.state.valid()
    }
}

/// The rule `koru-apps` holds the name of an app's folder to: a small letter,
/// then small letters, digits, dots and dashes, 2 to 64 in all. Nothing else
/// is let into a prompt or a log.
pub fn is_app_id(text: &str) -> bool {
    (2..=64).contains(&text.len())
        && text.starts_with(|c: char| c.is_ascii_lowercase())
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '.' || c == '-')
}

/// What a managed agent is told for one turn. Runtime only.
#[derive(Clone, PartialEq, Eq)]
pub struct RuntimeContext {
    pub capability: Capability,
    pub workspace_id: WorkspaceId,
    pub app: String,
    /// The app as it was when the message was sent.
    pub state: AppState,
}

impl std::fmt::Debug for RuntimeContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RuntimeContext([transient app permission])")
    }
}

/// One turn's permission, as the worker holds it. It allows several calls,
/// and ends with the turn or after [`FAILURE_LIMIT`] refusals in a row.
#[derive(Clone)]
pub struct Authority {
    pub host: Host,
    /// Refusals in a row; `u8::MAX` once it is over.
    state: Arc<AtomicU8>,
}

const OVER: u8 = u8::MAX;

impl std::fmt::Debug for Authority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Authority([transient app permission])")
    }
}

impl Authority {
    pub fn new(host: Host) -> Self {
        Self {
            host,
            state: Arc::new(AtomicU8::new(0)),
        }
    }

    pub fn live(&self) -> bool {
        self.state.load(Ordering::Acquire) != OVER
    }

    /// The turn ended, or was cancelled.
    pub fn revoke(&self) {
        self.state.store(OVER, Ordering::Release);
    }

    /// The window answered. A refusal counts towards the limit, and anything
    /// shown starts the count again.
    pub fn answered(&self, outcome: &Outcome) {
        let _ = self
            .state
            .try_update(Ordering::AcqRel, Ordering::Acquire, |now| match outcome {
                _ if now == OVER => None,
                Outcome::Shown { .. } => Some(0),
                Outcome::Refused { .. } if now + 1 >= FAILURE_LIMIT => Some(OVER),
                Outcome::Refused { .. } => Some(now + 1),
            });
    }
}

/// What a private tool was given, or what it answered: an app's own text,
/// which can quote a person's titles. It travels as it is and is never
/// printed, so a `{:?}` in a log line cannot leak it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "AppCallPrivate"))]
#[serde(transparent)]
pub struct Private(pub serde_json::Value);

impl std::fmt::Debug for Private {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Private([not printed])")
    }
}

impl Private {
    /// Whether it fits in one call: at most [`MAX_BYTES`] as JSON.
    pub fn fits(&self) -> bool {
        crate::mini_apps::bounded_json_within(&self.0, MAX_BYTES)
    }
}

/// What the window answers.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "AppCallOutcome"))]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum Outcome {
    /// The app is kept and on screen as the agent sent it. `revision` is
    /// what it is at now: the base of the agent's next change. `notes` say
    /// what is worth telling the person, and never quote a title.
    Shown {
        revision: u64,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        notes: Vec<String>,
    },
    /// Nothing changed. `code` is one of [`codes`]; `message` is for the
    /// agent and may hold the app's own text.
    Refused { code: String, message: String },
}

/// The code is printed and the message is not: it can hold the app's text.
impl std::fmt::Debug for Outcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Shown { revision, notes } => {
                write!(f, "Shown(revision {revision}, {} notes)", notes.len())
            }
            Self::Refused { code, .. } => write!(f, "Refused({code})"),
        }
    }
}

/// The longest message a window may answer with. An error of the first
/// check goes back in full, and an app is at most [`MAX_BYTES`].
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024;

impl Outcome {
    /// An answer a worker passes on: a short code of letters, digits and
    /// underscores, and a message within [`MAX_MESSAGE_BYTES`].
    pub fn valid(&self) -> bool {
        match self {
            Self::Shown { notes, .. } => {
                notes.len() <= 8 && notes.iter().all(|note| note.len() <= 1024)
            }
            Self::Refused { code, message } => {
                (1..=64).contains(&code.len())
                    && code.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
                    })
                    && message.len() <= MAX_MESSAGE_BYTES
            }
        }
    }

    /// Kept and shown at `revision`, with nothing more to say.
    pub fn shown(revision: u64) -> Self {
        Self::Shown {
            revision,
            notes: Vec::new(),
        }
    }

    pub fn refused(code: &str, message: impl Into<String>) -> Self {
        Self::Refused {
            code: code.into(),
            message: message.into(),
        }
    }

    /// What the agent reads.
    pub fn content(&self) -> serde_json::Value {
        match self {
            Self::Shown { revision, notes } => {
                let mut content = json!({
                    "status": "shown",
                    "revision": revision,
                    "notice": "The app is saved and on screen as you sent it. Use this revision as base_revision if you change it again.",
                });
                if !notes.is_empty() {
                    content["notes"] = json!(notes);
                }
                content
            }
            Self::Refused { code, message } => json!({
                "status": "refused",
                "code": code,
                "message": message,
                "notice": "Nothing was saved. The app is as it was.",
            }),
        }
    }

    pub fn is_error(&self) -> bool {
        matches!(self, Self::Refused { .. })
    }
}

/// Why a call changed nothing. The agent reads the code and the sentence.
pub mod codes {
    /// No live permission: the turn ended, three calls were refused, or the
    /// call did not come from a chat over an app.
    pub const UNAVAILABLE: &str = "app_unavailable";
    /// The app's tab is closed, or is on another workspace now.
    pub const NOT_OPEN: &str = "app_not_open";
    /// Koru did not answer in time.
    pub const TOO_SLOW: &str = "app_too_slow";
    /// The turn was cancelled or ended while the call waited.
    pub const ENDED: &str = "app_turn_ended";
    /// The arguments are over [`super::MAX_BYTES`].
    pub const TOO_LARGE: &str = "app_too_large";
    /// Koru is busy with other calls.
    pub const BUSY: &str = "app_busy";
    /// What was sent is not an app, or it did not pass Koru's checks. The
    /// window says what is wrong.
    pub const INVALID: &str = "app_invalid";
    /// The app changed since the revision the call names.
    pub const STALE: &str = "app_stale";
    /// The app passed and could not be written.
    pub const NOT_SAVED: &str = "app_not_saved";
    /// The window took the call and then did not say what came of it.
    pub const UNSURE: &str = "app_unsure";

    /// The sentence the agent reads beside a code Koru itself gives.
    pub fn sentence(code: &str) -> &'static str {
        match code {
            NOT_OPEN => {
                "The app is no longer open in Koru, or its tab is on another workspace. Nothing was saved."
            }
            TOO_SLOW => "Koru did not answer in time. Nothing was saved, and nothing will be.",
            ENDED => "The message ended before Koru answered. Nothing was saved.",
            TOO_LARGE => "The app is over 64 KB. Nothing was saved. Send a smaller app.",
            BUSY => "Koru is busy with other calls. Nothing was saved. Try once more.",
            STALE => {
                "The app changed since the revision you sent, so your change was not made on the app as it is now. Nothing was saved. If you saved it yourself in this message, send again with the revision that answer gave you. Otherwise tell the person the app changed meanwhile and ask them to send their message again."
            }
            NOT_SAVED => {
                "The app passed Koru's checks and could not be written to the disk. Nothing was saved. Tell the person; trying again may work."
            }
            UNSURE => {
                "Koru did not say whether the app was saved. Tell the person to look at the app, and do not send it again in this message."
            }
            _ => {
                "This permission is missing or has ended. Nothing was saved. Ask the person to send a new message from the app's chat."
            }
        }
    }
}

/// An outcome Koru gives by itself, with its fixed sentence.
pub fn refusal(code: &'static str) -> Outcome {
    Outcome::refused(code, codes::sentence(code))
}

/// The tool as every provider path is given it.
///
/// **Its arguments and answers are private.** They are an app's text, which
/// can quote a person's titles. [`is_private`] says so for the tool by name,
/// and every path that logs, labels or keeps a tool's arguments asks it.
pub fn definition() -> AiToolDefinition {
    AiToolDefinition {
        name: TOOL.into(),
        title: "Save the app".into(),
        description: "Send the whole app that is open in Koru, every file, in one call. Koru tries it, keeps it, shows it, and answers `shown` with its new revision, or answers `refused` with what is wrong and leaves the app as it was. At most 64 KB.".into(),
        input_schema: json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["files", "base_revision"],
            "properties": {
                "name": {"type": "string", "maxLength": 80},
                "icon": {"type": "string", "maxLength": 32},
                "files": {
                    "type": "object",
                    "maxProperties": 64,
                    "additionalProperties": {"type": "string"},
                },
                "base_revision": {"type": "integer", "minimum": 1},
            },
        }),
        output_schema: json!({"type": "object"}),
        safety: AiToolSafety {
            read_only: false,
            destructive: false,
            idempotent: false,
            open_world: false,
        },
    }
}

/// Whether a tool's arguments, answers and errors stay out of logs, activity
/// labels and kept activity.
///
/// This is the one place that says so. A path that shows or keeps what a tool
/// was given asks here, so a new private tool is added here and nowhere else.
pub fn is_private(tool: &str) -> bool {
    tool == TOOL
        || [
            crate::mini_apps::CREATE_TOOL,
            crate::mini_apps::LIST_TOOL,
            crate::mini_apps::UPDATE_TOOL,
        ]
        .contains(&tool)
}

/// The private tool a label names, if it names one. Agents label a call in
/// their own way (`server.tool`, `server: tool {…}`, `mcp__server__tool`),
/// so the name is looked for as a whole word.
pub fn private_tool_in(label: &str) -> Option<&'static str> {
    [
        TOOL,
        crate::mini_apps::CREATE_TOOL,
        crate::mini_apps::LIST_TOOL,
        crate::mini_apps::UPDATE_TOOL,
    ]
    .into_iter()
    .find(|tool| {
        label.match_indices(tool).any(|(start, found)| {
            let word = |byte: u8| byte.is_ascii_alphanumeric();
            let before = label.as_bytes()[..start].last().copied();
            let after = label.as_bytes().get(start + found.len()).copied();
            // `_` joins a server to its tool in some labels, so it ends a
            // word here; a letter or digit does not.
            !before.is_some_and(word) && !after.is_some_and(|byte| word(byte) || byte == b'_')
        })
    })
}

#[cfg(test)]
mod tests;
