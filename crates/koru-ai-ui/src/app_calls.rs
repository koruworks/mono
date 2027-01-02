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
//! A message sent over an app carries the app as it is when the message is
//! sent ([`AppTarget::state`]): what the agent is given to change. The
//! window keeps that current; a message that waited behind another takes
//! what is offered when its turn comes.
//!
//! The window tries and keeps an app away from its own thread, so it is
//! given a door of its own to the service ([`AppCallDoor`]): to ask whether
//! the call still waits before it writes, and to answer.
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
use koru_ai_core::app_calls::{AppState, Host, Outcome, Over, Private, codes, refusal};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::mpsc::{SyncSender, sync_channel};

/// Calls one surface keeps for its window at a time. The worker holds no more
/// than this for every chat together, so one over it is a fault, answered
/// *busy* rather than kept.
const WAITING_LIMIT: usize = 8;

/// How long the window's work waits to hear whether a call still waits.
/// Past it the answer is taken for no, and nothing is written.
const CLAIM_WAIT: Duration = Duration::from_secs(5);

/// The app a chat is open over, as the window says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppTarget {
    /// The app's id: the name of its folder.
    pub app: String,
    /// The workspace of the tab or window that shows it.
    pub workspace: WorkspaceId,
    /// The app as it is now: its revision, name, icon and files. Shared,
    /// so offering the same one again costs a comparison of two pointers.
    pub state: Arc<AppState>,
}

/// The window's way to the service for work on a call that is done away
/// from the window's thread.
#[derive(Clone)]
pub struct AppCallDoor {
    commands: Option<SyncSender<Command>>,
    #[cfg(any(test, feature = "test-support"))]
    seam: Arc<Seam>,
}

/// What a test of the window sees and says in the service's place.
#[cfg(any(test, feature = "test-support"))]
#[derive(Default)]
struct Seam {
    answered: std::sync::Mutex<Vec<koru_ai_wire::AppCallAnswerRequest>>,
    /// What a claim is told. `None` asks the service, as outside a test.
    claims: std::sync::Mutex<Option<bool>>,
    claimed: std::sync::Mutex<Vec<uuid::Uuid>>,
}

#[cfg(any(test, feature = "test-support"))]
impl Seam {
    fn answered(&self, attempt: InferenceAttemptId, call: uuid::Uuid, outcome: &Outcome) {
        if let Ok(mut answered) = self.answered.lock() {
            answered.push(koru_ai_wire::AppCallAnswerRequest {
                attempt_id: attempt,
                call,
                outcome: outcome.clone(),
            });
        }
    }
}

impl AppCallDoor {
    /// Ask whether `call` still waits, just before the app is written. When
    /// it does, the service holds it for this window's answer and the turn
    /// ending no longer ends it. When it does not, or nobody says in time,
    /// **nothing may be written**.
    ///
    /// Waits for the service: never on the window's thread.
    pub fn claim(&self, call: &AppCall) -> bool {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(says) = self.seam.claims.lock().ok().and_then(|claims| *claims) {
            if let Ok(mut claimed) = self.seam.claimed.lock() {
                claimed.push(call.call);
            }
            return says;
        }
        let Some(commands) = &self.commands else {
            return false;
        };
        let (reply, answer) = sync_channel(1);
        let asked = commands.try_send(Command::ClaimAppCall(
            koru_ai_wire::AppCallClaimRequest {
                attempt_id: call.attempt,
                call: call.call,
            },
            reply,
        ));
        asked.is_ok() && answer.recv_timeout(CLAIM_WAIT).unwrap_or(false)
    }

    /// The window's answer to a call it took.
    pub fn answer(&self, call: &AppCall, outcome: Outcome) {
        #[cfg(any(test, feature = "test-support"))]
        self.seam.answered(call.attempt, call.call, &outcome);
        let Some(commands) = &self.commands else {
            return;
        };
        if commands
            .try_send(Command::AnswerAppCall(koru_ai_wire::AppCallAnswerRequest {
                attempt_id: call.attempt,
                call: call.call,
                outcome,
            }))
            .is_err()
        {
            tracing::warn!(
                target: "koru_ai::app_calls",
                event = "app_call.answer_not_queued",
                attempt = %call.attempt,
                call = %call.call,
                "the window's answer to an app call could not be queued"
            );
        }
    }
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
    /// What was answered and claimed, for a test of the window that does.
    #[cfg(any(test, feature = "test-support"))]
    seam: Arc<Seam>,
}

impl Default for AppCalls {
    fn default() -> Self {
        Self {
            renderer: uuid::Uuid::new_v4(),
            target: None,
            waiting: VecDeque::new(),
            #[cfg(any(test, feature = "test-support"))]
            seam: Arc::default(),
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

    /// The way to the service for work on a call done away from the window.
    pub fn app_call_door(&self) -> AppCallDoor {
        AppCallDoor {
            commands: self.reader.as_ref().map(Reader::commands),
            #[cfg(any(test, feature = "test-support"))]
            seam: self.app_calls.seam.clone(),
        }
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
    /// agent is one the MCP bridge reaches. With it goes the app as it is
    /// now, taken when the message is sent and not when it was typed.
    pub(crate) fn app_call_host(&self) -> Option<Over> {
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
        let over = Over {
            host,
            state: (*target.state).clone(),
        };
        over.valid().then_some(over)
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
        self.app_calls.seam.answered(attempt, call, &outcome);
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
        self.app_calls
            .seam
            .answered
            .lock()
            .map(|mut answered| std::mem::take(&mut *answered))
            .unwrap_or_default()
    }

    /// What the service says from now on when the window asks whether a
    /// call still waits: that it does, or that it ended.
    pub fn answer_app_call_claims_for_test(&mut self, still_waits: bool) {
        if let Ok(mut claims) = self.app_calls.seam.claims.lock() {
            *claims = Some(still_waits);
        }
    }

    /// The calls the window asked about since this was last asked.
    pub fn take_app_call_claims_for_test(&mut self) -> Vec<uuid::Uuid> {
        self.app_calls
            .seam
            .claimed
            .lock()
            .map(|mut claimed| std::mem::take(&mut *claimed))
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests;
