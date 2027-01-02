// SPDX-License-Identifier: MPL-2.0

//! The call that waits for the app's answer.
//!
//! A chat over an open app names it when it sends a message. The worker gives
//! that one turn a permission, and the managed agent is told it. When the
//! agent calls the app tool through the MCP bridge, the worker holds the call,
//! tells the window over the turn's live stream, and answers the agent with
//! what the window answers. It answers by itself when the turn ends first or
//! the window takes too long, and then always that nothing was saved.
//!
//! The worker checks nothing about the app. Only the window can: it has the
//! tab, the workspace and the revision.
//!
//! **Nothing is written once a call has ended.** The window asks before it
//! writes ([`WorkerState::claim_app_call`]). A call that had ended is not
//! claimed, and the window writes nothing. A call that is claimed is held
//! for the window's answer even if the turn ends meanwhile, so the agent is
//! never told that nothing was saved while the window saves.

use super::*;
use koru_ai_core::app_calls::{self, AppState, Authority, Capability, Outcome, Over, codes};

/// Calls held at once, over every chat. An agent makes one at a time.
const WAITING_LIMIT: usize = 8;

/// How long the HTTP side waits for the worker: the call's own limit, and
/// room for the answer to travel.
pub(super) const REPLY_LIMIT: Duration = Duration::from_secs(app_calls::CALL_LIMIT.as_secs() + 5);

type Reply = SyncSender<ApiResult<koru_ai_wire::AppToolResponse>>;

struct Waiting {
    attempt: InferenceAttemptId,
    deadline: Instant,
    reply: Reply,
    /// The window said it is about to write. Only its answer ends the call
    /// now, or the short time a save takes running out.
    claimed: bool,
}

#[derive(Default)]
pub(super) struct AppCalls {
    authorities: HashMap<InferenceAttemptId, Authority>,
    capabilities: HashMap<Capability, InferenceAttemptId>,
    /// The app as it was when each turn's message was sent: what the agent
    /// is given to change. Gone with the turn.
    sent: HashMap<InferenceAttemptId, AppState>,
    waiting: HashMap<Uuid, Waiting>,
}

fn said(outcome: &Outcome) -> koru_ai_wire::AppToolResponse {
    koru_ai_wire::AppToolResponse {
        content: app_calls::Private(outcome.content()),
        is_error: outcome.is_error(),
    }
}

/// Answer the agent. A refusal counts towards the turn's limit.
fn answer(reply: &Reply, authority: Option<&Authority>, outcome: &Outcome) {
    if let Some(authority) = authority {
        authority.answered(outcome);
    }
    let _ = reply.send(Ok(said(outcome)));
}

impl AppCalls {
    /// Give `attempt` a permission for the app its message was sent over.
    fn admit(&mut self, attempt: InferenceAttemptId, over: Over) {
        self.authorities.insert(attempt, Authority::new(over.host));
        self.sent.insert(attempt, over.state);
        self.capabilities.insert(Capability::mint(), attempt);
    }

    pub(super) fn runtime(&self, attempt: InferenceAttemptId) -> Option<app_calls::RuntimeContext> {
        let authority = self.authorities.get(&attempt).filter(|a| a.live())?;
        let (capability, _) = self
            .capabilities
            .iter()
            .find(|(_, owner)| **owner == attempt)?;
        Some(app_calls::RuntimeContext {
            capability: capability.clone(),
            workspace_id: authority.host.workspace_id,
            app: authority.host.app.clone(),
            state: self.sent.get(&attempt)?.clone(),
        })
    }

    /// The turn is over: its permission ends, and a call still held is told
    /// that nothing was saved. **Not a call the window claimed**: the window
    /// may be writing, so that call waits for what the window says.
    pub(super) fn retire(&mut self, attempt: InferenceAttemptId) {
        self.retire_at(attempt, Instant::now());
    }

    fn retire_at(&mut self, attempt: InferenceAttemptId, now: Instant) {
        self.capabilities.retain(|_, owner| *owner != attempt);
        self.sent.remove(&attempt);
        if let Some(authority) = self.authorities.remove(&attempt) {
            authority.revoke();
        }
        self.waiting.retain(|_, waiting| {
            if waiting.attempt != attempt {
                return true;
            }
            if waiting.claimed {
                // The window is writing. It is given the time of one save,
                // and no longer the rest of the call's own limit.
                waiting.deadline = waiting.deadline.min(now + app_calls::CLAIM_LIMIT);
                return true;
            }
            answer(&waiting.reply, None, &app_calls::refusal(codes::ENDED));
            false
        });
    }

    /// The window asks whether `call` still waits, before it writes. Whether
    /// the call is the window's from now on.
    fn claim(&mut self, attempt: InferenceAttemptId, call: Uuid, now: Instant) -> bool {
        self.waiting
            .get_mut(&call)
            .filter(|waiting| {
                waiting.attempt == attempt && !waiting.claimed && now < waiting.deadline
            })
            .map(|waiting| {
                waiting.claimed = true;
                waiting.deadline = waiting.deadline.max(now + app_calls::CLAIM_LIMIT);
            })
            .is_some()
    }

    /// Answer the calls nobody will: the window took too long, or the turn's
    /// stream is gone. Also ends the permission of a turn that is over.
    pub(super) fn sweep(&mut self, now: Instant, streaming: impl Fn(InferenceAttemptId) -> bool) {
        let over: Vec<_> = self
            .authorities
            .keys()
            .copied()
            .filter(|attempt| !streaming(*attempt))
            .collect();
        for attempt in over {
            self.retire_at(attempt, now);
        }
        let authorities = &self.authorities;
        self.waiting.retain(|_, waiting| {
            if now < waiting.deadline {
                return true;
            }
            tracing::warn!(
                target: "koru_ai::app_calls",
                event = "app_call.too_slow",
                attempt = %waiting.attempt,
                claimed = waiting.claimed,
                "the window did not answer an app call in time"
            );
            // After a claim nobody knows whether the window wrote: the
            // agent is not told that nothing was saved.
            let code = if waiting.claimed {
                codes::UNSURE
            } else {
                codes::TOO_SLOW
            };
            answer(
                &waiting.reply,
                authorities.get(&waiting.attempt),
                &app_calls::refusal(code),
            );
            false
        });
    }
}

impl WorkerState {
    /// A message was sent over an open app. Only a managed agent can be told
    /// the permission in Part 1; with any other provider the tool is withheld
    /// and the chat over the app says so itself.
    pub(super) fn admit_app_call(
        &mut self,
        attempt: InferenceAttemptId,
        provider: &AiProviderId,
        over: Option<Over>,
    ) {
        let Some(over) = over else {
            return;
        };
        let reason = if !koru_features::frond() {
            "switched_off"
        } else if !over.valid() {
            "invalid_host"
        } else if !self.managed_app_calls {
            "bridge_unavailable"
        } else if !koru_ai_provider_agent::is_agent_provider(provider) {
            "provider_not_managed"
        } else {
            "admitted"
        };
        tracing::info!(
            target: "koru_ai::app_calls",
            event = "app_call.permission",
            attempt = %attempt,
            provider = %provider,
            reason,
            "a message was sent over an app"
        );
        if reason == "admitted" {
            self.app_calls.admit(attempt, over);
        }
    }

    pub(super) fn app_call_runtime(
        &self,
        attempt: InferenceAttemptId,
    ) -> Option<app_calls::RuntimeContext> {
        self.app_calls.runtime(attempt)
    }

    pub(super) fn retire_app_call(&mut self, attempt: InferenceAttemptId) {
        self.app_calls.retire(attempt);
    }

    /// Once round the worker's loop.
    pub(super) fn sweep_app_calls(&mut self) {
        if self.app_calls.authorities.is_empty()
            && self.app_calls.sent.is_empty()
            && self.app_calls.waiting.is_empty()
        {
            return;
        }
        let streams = &self.streams;
        self.app_calls
            .sweep(Instant::now(), |attempt| streams.contains_key(&attempt));
    }

    /// The agent called the app tool. Hold the call and tell the window.
    pub(super) fn begin_app_call(
        &mut self,
        context: RequestContext,
        request: koru_ai_wire::AppToolRequest,
        reply: Reply,
    ) {
        if let Err(error) = authorize(&context, AiScope::Chat) {
            let _ = reply.send(Err(error));
            return;
        }
        let admitted = (|| {
            if !koru_features::frond()
                || !request.capability.valid()
                || request.call_id.is_empty()
                || request.call_id.len() > 128
            {
                return Err((None, codes::UNAVAILABLE));
            }
            let attempt_id = *self
                .app_calls
                .capabilities
                .get(&request.capability)
                .ok_or((None, codes::UNAVAILABLE))?;
            let authority = self
                .app_calls
                .authorities
                .get(&attempt_id)
                .filter(|authority| authority.live())
                .cloned()
                .ok_or((None, codes::UNAVAILABLE))?;
            let refuse = |code| (Some(authority.clone()), code);
            if !request.arguments.fits() {
                return Err(refuse(codes::TOO_LARGE));
            }
            if self.app_calls.waiting.len() >= WAITING_LIMIT {
                return Err(refuse(codes::BUSY));
            }
            // The profile may have been hidden or removed since the message
            // was sent. Then nothing of it is told to anyone.
            let visible = self.refresh_removed().is_ok()
                && self
                    .repository
                    .attempt(attempt_id)
                    .ok()
                    .flatten()
                    .filter(|attempt| !attempt.status.is_terminal())
                    .and_then(|attempt| attempt.chat_id)
                    .and_then(|chat| self.repository.chat(chat).ok().flatten())
                    .is_some_and(|chat| !self.is_hidden(chat.profile_id));
            if !visible {
                authority.revoke();
                return Err((None, codes::UNAVAILABLE));
            }
            let running = self
                .cancellations
                .get(&attempt_id)
                .is_some_and(|cancellation| !cancellation.is_cancelled())
                && self.streams.contains_key(&attempt_id);
            if !running {
                return Err(refuse(codes::ENDED));
            }
            Ok((attempt_id, authority))
        })();
        let (attempt_id, authority) = match admitted {
            Ok(admitted) => admitted,
            Err((authority, code)) => {
                tracing::info!(
                    target: "koru_ai::app_calls",
                    event = "app_call.refused",
                    code,
                    "an app call was refused before the window was told"
                );
                answer(&reply, authority.as_ref(), &app_calls::refusal(code));
                return;
            }
        };
        let call = Uuid::new_v4();
        self.publish_public(PublicAiEvent::AppCall {
            attempt_id,
            call,
            host: authority.host.clone(),
            app: request.arguments,
            at: Timestamp::now(),
        });
        if !self.streams.contains_key(&attempt_id) {
            // Nobody is listening: the window closed, or reads too slowly.
            self.retire_app_call(attempt_id);
            answer(&reply, None, &app_calls::refusal(codes::ENDED));
            return;
        }
        tracing::info!(
            target: "koru_ai::app_calls",
            event = "app_call.held",
            attempt = %attempt_id,
            call = %call,
            "an app call waits for the window"
        );
        self.app_calls.waiting.insert(
            call,
            Waiting {
                attempt: attempt_id,
                deadline: Instant::now() + app_calls::CALL_LIMIT,
                reply,
                claimed: false,
            },
        );
    }

    /// The window is about to write the app and asks whether the call still
    /// waits. If it does, the call is the window's from here: it is held
    /// for [`app_calls::CLAIM_LIMIT`] more at the least, and the turn ending
    /// no longer ends it.
    pub(super) fn claim_app_call(
        &mut self,
        context: &RequestContext,
        request: koru_ai_wire::AppCallClaimRequest,
    ) -> ApiResult<koru_ai_wire::AppCallClaimResponse> {
        authorize(context, AiScope::Chat)?;
        // A turn that was cancelled is over for the person, even while its
        // call is still in the map for one more round of the loop.
        let running = self
            .cancellations
            .get(&request.attempt_id)
            .is_some_and(|cancellation| !cancellation.is_cancelled())
            && self.streams.contains_key(&request.attempt_id);
        let claimed = running
            && self
                .app_calls
                .claim(request.attempt_id, request.call, Instant::now());
        tracing::info!(
            target: "koru_ai::app_calls",
            event = "app_call.claim",
            attempt = %request.attempt_id,
            call = %request.call,
            claimed,
            "the window asked whether an app call still waits"
        );
        Ok(koru_ai_wire::AppCallClaimResponse { claimed })
    }

    /// The window answered. `accepted` is false when the call had ended
    /// first, and the agent was already told that nothing was saved.
    pub(super) fn answer_app_call(
        &mut self,
        context: &RequestContext,
        request: koru_ai_wire::AppCallAnswerRequest,
    ) -> ApiResult<koru_ai_wire::AppCallAnswerResponse> {
        authorize(context, AiScope::Chat)?;
        if !request.outcome.valid() {
            return Err(failure(
                "invalid_request",
                "The answer to the app call is not one Koru can pass on.",
                false,
            ));
        }
        let held = self
            .app_calls
            .waiting
            .get(&request.call)
            .is_some_and(|waiting| waiting.attempt == request.attempt_id);
        let Some(waiting) = held
            .then(|| self.app_calls.waiting.remove(&request.call))
            .flatten()
        else {
            return Ok(koru_ai_wire::AppCallAnswerResponse { accepted: false });
        };
        tracing::info!(
            target: "koru_ai::app_calls",
            event = "app_call.answered",
            attempt = %waiting.attempt,
            call = %request.call,
            outcome = ?request.outcome,
            "the window answered an app call"
        );
        answer(
            &waiting.reply,
            self.app_calls.authorities.get(&waiting.attempt),
            &request.outcome,
        );
        Ok(koru_ai_wire::AppCallAnswerResponse { accepted: true })
    }
}

#[cfg(test)]
mod tests;
