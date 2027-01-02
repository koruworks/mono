// SPDX-License-Identifier: MPL-2.0
//! Remove live and expired capability spellings before any event leaves the
//! adapter. Runtime/provider replay memory may retain the original prompt.
//!
//! Two roads hand an agent a permission in its prompt: mini apps, and the
//! call to an open app (`koru_ai_core::app_calls`). Both spellings are taken
//! out of text as it streams, and what a private tool was given or answered
//! is withheld from the activity a chat shows and keeps.
use koru_ai_core::AiEvent;
use std::collections::{HashSet, VecDeque};

/// One spelling of a permission, and what stands in its place.
#[derive(Clone, Copy)]
struct Spelling {
    prefix: &'static str,
    bytes: usize,
    valid: fn(&str) -> bool,
    redacted: &'static str,
}

const MINI: Spelling = Spelling {
    prefix: "koru-mini-",
    bytes: 46,
    valid: |found| koru_ai_core::mini_apps::Capability(found.into()).valid(),
    redacted: "[redacted mini-app permission]",
};

const APP: Spelling = Spelling {
    prefix: koru_ai_core::app_calls::Capability::PREFIX,
    bytes: koru_ai_core::app_calls::Capability::BYTES,
    valid: |found| koru_ai_core::app_calls::Capability(found.into()).valid(),
    redacted: koru_ai_core::app_calls::Capability::REDACTED,
};

/// Codex exposes a closed generic MCP kind as the label and puts the server
/// and tool in this normalized header. Keep only a known owned mini-app name
/// before withholding its raw arguments. This is display metadata, not authority.
fn owned_mini_app_label(label: &str, input: &str) -> Option<String> {
    if label != koru_session_protocol::ToolKind::McpTool.as_str() {
        return None;
    }
    let (server, rest) = input.split_once(": ")?;
    let server = [
        koru_session_profiles::MCP_SERVER_NAME,
        koru_session_profiles::CODEX_DESKTOP_MCP_SERVER_NAME,
    ]
    .into_iter()
    .find(|known| *known == server)?;
    let (tool, _) = rest.split_once(' ')?;
    // Private tools only: a tool whose arguments may be shown keeps the
    // label and the input its agent gave it.
    let tool = Some(tool).filter(|tool| koru_ai_core::app_calls::is_private(tool))?;
    Some(format!("{server}.{tool}"))
}

/// One spelling taken out of text that arrives in pieces: the end of a piece
/// that could be the start of a permission is held back until the next.
struct Stream {
    spelling: Spelling,
    pending: String,
}
impl Stream {
    fn new(spelling: Spelling) -> Self {
        Self {
            spelling,
            pending: String::new(),
        }
    }
    fn push(&mut self, input: &str) -> String {
        let Spelling {
            prefix,
            bytes,
            valid,
            redacted,
        } = self.spelling;
        self.pending.push_str(input);
        let mut output = String::new();
        loop {
            if let Some(start) = self.pending.find(prefix) {
                output.push_str(&self.pending[..start]);
                self.pending.drain(..start);
                if self.pending.len() < bytes {
                    break;
                }
                if self.pending.get(..bytes).is_some_and(valid) {
                    self.pending.drain(..bytes);
                    output.push_str(redacted);
                } else {
                    output.push('k');
                    self.pending.drain(..1);
                }
            } else {
                let keep = (1..prefix.len())
                    .rev()
                    .find(|i| self.pending.ends_with(&prefix[..*i]))
                    .unwrap_or(0);
                let end = self.pending.len() - keep;
                output.push_str(&self.pending[..end]);
                self.pending.drain(..end);
                break;
            }
        }
        output
    }
    fn finish(&mut self) -> String {
        std::mem::take(&mut self.pending)
    }
}

/// Both spellings, one after the other.
struct Text {
    mini: Stream,
    app: Stream,
}
impl Default for Text {
    fn default() -> Self {
        Self {
            mini: Stream::new(MINI),
            app: Stream::new(APP),
        }
    }
}
impl Text {
    fn push(&mut self, input: &str) -> String {
        let passed = self.mini.push(input);
        self.app.push(&passed)
    }
    fn finish(&mut self) -> String {
        let held = self.mini.finish();
        let mut rest = self.app.push(&held);
        rest.push_str(&self.app.finish());
        rest
    }
}
pub(crate) struct Redacted<S> {
    inner: S,
    text: Text,
    reasoning: Text,
    ready: VecDeque<AiEvent>,
    native: HashSet<koru_ai_core::ToolInvocationId>,
    last: Option<koru_ai_core::InferenceAttemptId>,
}
impl<S> Redacted<S> {
    pub(crate) fn new(inner: S) -> Self {
        Self {
            inner,
            text: Text::default(),
            reasoning: Text::default(),
            ready: VecDeque::new(),
            native: HashSet::new(),
            last: None,
        }
    }
}
impl<S: Iterator<Item = AiEvent>> Iterator for Redacted<S> {
    type Item = AiEvent;
    fn next(&mut self) -> Option<AiEvent> {
        loop {
            if let Some(event) = self.ready.pop_front() {
                return Some(event);
            }
            let Some(mut event) = self.inner.next() else {
                let attempt_id = self.last.take()?;
                let at = koru_ai_core::Timestamp::now();
                let text = self.text.finish();
                if !text.is_empty() {
                    self.ready.push_back(AiEvent::TextDelta {
                        attempt_id,
                        text,
                        at,
                    });
                }
                let text = self.reasoning.finish();
                if !text.is_empty() {
                    self.ready.push_back(AiEvent::ReasoningDelta {
                        attempt_id,
                        text,
                        at,
                    });
                }
                return self.ready.pop_front();
            };
            self.last = Some(event.attempt_id());
            if let AiEvent::AgentActivity { activity, .. } = &mut event {
                use koru_ai_core::AgentActivityEvent;
                match activity {
                    AgentActivityEvent::ToolStarted {
                        invocation,
                        label,
                        input,
                    } => {
                        if let Some(known) = input
                            .as_deref()
                            .and_then(|input| owned_mini_app_label(label, input))
                        {
                            *label = known;
                        }
                        // **Hiding is the tool's own property.** Which tools
                        // are private is said in one place, and a call that
                        // carries a permission is private whatever it names.
                        if koru_ai_core::app_calls::private_tool_in(label).is_some()
                            || input.as_deref().is_some_and(|input| {
                                koru_ai_core::mini_apps::Capability::in_text(input)
                                    || koru_ai_core::app_calls::Capability::in_text(input)
                            })
                        {
                            self.native.insert(*invocation);
                            *input = None;
                        }
                    }
                    AgentActivityEvent::ToolCompleted {
                        invocation,
                        detail,
                        output,
                        ..
                    } if self.native.remove(invocation) => {
                        *detail = None;
                        *output = None;
                    }
                    _ => {}
                }
            }
            match &mut event {
                AiEvent::TextDelta { text, .. } => {
                    *text = self.text.push(text);
                    if text.is_empty() {
                        continue;
                    }
                }
                AiEvent::ReasoningDelta { text, .. } => {
                    *text = self.reasoning.push(text);
                    if text.is_empty() {
                        continue;
                    }
                }
                _ => {
                    event = koru_ai_core::mini_apps::sanitize_agent_event(event);
                    if event.is_terminal() {
                        let attempt_id = event.attempt_id();
                        let at = koru_ai_core::Timestamp::now();
                        let text = self.text.finish();
                        if !text.is_empty() {
                            self.ready.push_back(AiEvent::TextDelta {
                                attempt_id,
                                text,
                                at,
                            });
                        }
                        let text = self.reasoning.finish();
                        if !text.is_empty() {
                            self.ready.push_back(AiEvent::ReasoningDelta {
                                attempt_id,
                                text,
                                at,
                            });
                        }
                        self.ready.push_back(event);
                        continue;
                    }
                }
            }
            return Some(event);
        }
    }
}
#[cfg(test)]
mod tests;
