// SPDX-License-Identifier: MPL-2.0
//! The Koru app a chat is open over, and the calls that wait for its window.
//!
//! The window tells the surface which app the chat is over ([`offer_app`]).
//! A message sent meanwhile carries that app, so the AI worker gives the
//! agent one turn's permission to send it (`koru_ai_core::app_calls`). When
//! the agent does, the worker holds the call and tells this surface over the
//! turn's own stream; the surface keeps it for the window ([`take_app_call`]),
//! which alone can check and show an app, and passes the window's answer back
//! ([`answer_app_call`]).
//!
//! **Live only.** A call is never kept with the chat and never replayed: a
//! transcript read again, or a reply observed after its stream was lost,
//! brings none. The worker answers a call nobody took, by itself, when the
//! turn ends or the call has waited too long.
//!
//! [`offer_app`]: ChatSurface::offer_app
//! [`take_app_call`]: ChatSurface::take_app_call
//! [`answer_app_call`]: ChatSurface::answer_app_call
use super::*;
use koru_ai_core::app_calls::{Host, Outcome, Private, codes, refusal};
use std::collections::VecDeque;

/// Calls one surface keeps for its window at a time. The worker holds no more
/// than this for every chat together, so one over it is a fault, answered
/// *busy* rather than kept.
const WAITING_LIMIT: usize = 8;

/// The app a chat is open over, as the window says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppTarget {
    /// The app's id: the name of its folder.
    pub app: String,
    /// The workspace of the tab or window that shows it.
    pub workspace: WorkspaceId,
}

/// One `save_app` call that waits for the window's answer.
///
/// `Debug` prints no part of the app: [`Private`] does not print itself.
#[derive(Clone, Debug)]
pub struct AppCall {
    pub attempt: InferenceAttemptId,
    pub call: uuid::Uuid,
    /// The app and the workspace the message was sent over. The window
    /// answers for these, not for whatever it shows by now.
    pub app: String,
    pub workspace: WorkspaceId,
    /// What the agent sent: the whole app.
    pub arguments: Private,
}

pub(crate) struct AppCalls {
    /// This surface, as the worker names it in a call. A call that names
    /// another is not this window's to answer.
    renderer: uuid::Uuid,
    target: Option<AppTarget>,
    waiting: VecDeque<AppCall>,
    /// What was answered, for a test of the window that answers.
    #[cfg(any(test, feature = "test-support"))]
    answered: Vec<koru_ai_wire::AppCallAnswerRequest>,
}

impl Default for AppCalls {
    fn default() -> Self {
        Self {
            renderer: uuid::Uuid::new_v4(),
            target: None,
            waiting: VecDeque::new(),
            #[cfg(any(test, feature = "test-support"))]
            answered: Vec::new(),
        }
    }
}

impl ChatSurface {
    /// The window says which app this chat is over, or that it is over none.
    /// Only the next message is affected: a call already waiting keeps the
    /// app it was sent over.
    pub fn offer_app(&mut self, target: Option<AppTarget>) {
        self.app_calls.target = target;
    }

    /// The app the next message would be sent over.
    pub fn offered_app(&self) -> Option<&AppTarget> {
        self.app_calls.target.as_ref()
    }

    /// The next call that waits for the window, oldest first.
    pub fn take_app_call(&mut self) -> Option<AppCall> {
        self.app_calls.waiting.pop_front()
    }

    /// The window's answer to a call it took. Posted off the window thread;
    /// if the call ended first, the agent was already told nothing was saved.
    pub fn answer_app_call(&mut self, call: &AppCall, outcome: Outcome) {
        self.post_app_call_answer(call.attempt, call.call, outcome);
    }

    /// What a message sent now says about the app it is sent over: nothing
    /// unless Koru apps are on, the window offered an app, and the chat's
    /// agent is one the MCP bridge reaches.
    pub(crate) fn app_call_host(&self) -> Option<Host> {
        if !koru_features::frond() {
            return None;
        }
        let target = self.app_calls.target.as_ref()?;
        if !self.chat_runs_a_managed_agent() {
            return None;
        }
        let host = Host {
            renderer_id: self.app_calls.renderer,
            request_id: uuid::Uuid::new_v4(),
            workspace_id: target.workspace,
            app: target.app.clone(),
        };
        host.valid().then_some(host)
    }

    /// Whether this chat's provider is one of the service's managed agents:
    /// the only ones that carry the MCP bridge, and so the only ones that can
    /// send an app in Part 1. The service's catalog says so, not a prefix.
    fn chat_runs_a_managed_agent(&self) -> bool {
        let Some(model) = self
            .transcript
            .as_ref()
            .map(|transcript| transcript.chat.current_model.clone())
            .or_else(|| self.current_selection())
        else {
            return false;
        };
        self.settings.as_ref().is_some_and(|settings| {
            settings
                .agents
                .iter()
                .any(|agent| agent.id == model.provider)
        })
    }

    /// A call arrived on a turn's stream.
    pub(crate) fn receive_app_call(
        &mut self,
        attempt: InferenceAttemptId,
        call: uuid::Uuid,
        host: &Host,
        arguments: &Private,
    ) {
        if host.renderer_id != self.app_calls.renderer {
            // Sent over another surface's app: not this window's to show.
            tracing::warn!(
                target: "koru_ai::app_calls",
                event = "app_call.not_ours",
                %attempt,
                %call,
                "an app call named another chat surface"
            );
            self.post_app_call_answer(attempt, call, refusal(codes::NOT_OPEN));
            return;
        }
        if self.app_calls.waiting.len() >= WAITING_LIMIT {
            self.post_app_call_answer(attempt, call, refusal(codes::BUSY));
            return;
        }
        if self
            .app_calls
            .waiting
            .iter()
            .any(|waiting| waiting.call == call)
        {
            return;
        }
        self.app_calls.waiting.push_back(AppCall {
            attempt,
            call,
            app: host.app.clone(),
            workspace: host.workspace_id,
            arguments: arguments.clone(),
        });
        // The window is asked to look: it polls while something is new.
        self.messages_dirty = true;
    }

    /// The turn ended: the worker answered what still waited, so the window
    /// is not asked any more.
    pub(crate) fn end_app_calls(&mut self, attempt: InferenceAttemptId) {
        self.app_calls
            .waiting
            .retain(|waiting| waiting.attempt != attempt);
    }

    fn post_app_call_answer(
        &mut self,
        attempt: InferenceAttemptId,
        call: uuid::Uuid,
        outcome: Outcome,
    ) {
        #[cfg(any(test, feature = "test-support"))]
        self.app_calls
            .answered
            .push(koru_ai_wire::AppCallAnswerRequest {
                attempt_id: attempt,
                call,
                outcome: outcome.clone(),
            });
        let Some(reader) = &self.reader else {
            // No service to tell: the worker's own limit answers the agent.
            return;
        };
        // Past the gates of `queue_command`: they are about what a person may
        // do in this chat, and this is the window answering the service.
        if let Err(error) =
            reader.send(Command::AnswerAppCall(koru_ai_wire::AppCallAnswerRequest {
                attempt_id: attempt,
                call,
                outcome,
            }))
        {
            tracing::warn!(
                target: "koru_ai::app_calls",
                event = "app_call.answer_not_queued",
                %attempt,
                %call,
                ?error,
                "the window's answer to an app call could not be queued"
            );
        }
    }
}

/// The seam a test of the window uses: it has no service to send a call.
#[cfg(any(test, feature = "test-support"))]
impl ChatSurface {
    /// A call for `app` on `workspace` arrives, as a turn's stream brings it.
    pub fn receive_app_call_for_test(
        &mut self,
        attempt: InferenceAttemptId,
        call: uuid::Uuid,
        app: &str,
        workspace: WorkspaceId,
        arguments: serde_json::Value,
    ) {
        let host = Host {
            renderer_id: self.app_calls.renderer,
            request_id: uuid::Uuid::new_v4(),
            workspace_id: workspace,
            app: app.into(),
        };
        self.receive_app_call(attempt, call, &host, &Private(arguments));
    }

    /// Every answer given since this was last asked, oldest first.
    pub fn take_app_call_answers_for_test(&mut self) -> Vec<koru_ai_wire::AppCallAnswerRequest> {
        std::mem::take(&mut self.app_calls.answered)
    }
}

#[cfg(test)]
mod tests;
