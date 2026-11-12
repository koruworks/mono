// SPDX-License-Identifier: MPL-2.0

//! The Store's registration for collaborator sessions, across the bridge.
//!
//! Kinds 11 and 12 carry one small JSON body each way: the gateway asks the
//! Agent to start or stop accepting collaborator sessions, and the Agent
//! answers with the state it applied. There is **no correlation slot**: every
//! request carries a rising sequence number and the gateway keeps only the
//! highest answer it has seen. A late answer just raises that number, an
//! answer that never comes ends the caller's own wait, and neither closes the
//! Link or holds anything (the 32-slot trap of the creation calls does not
//! apply here).
//!
//! On the Agent side the registration belongs to the Link: the Agent's
//! transport owner is told this Link's identity, and when the Link closes for
//! any reason the registration is withdrawn, which ends every collaborator
//! session it carried.
use super::*;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListenBody {
    sequence: u64,
    listening: bool,
}

pub(super) struct State {
    /// Gateway side: the next sequence to send, and the highest answer.
    next: Mutex<u64>,
    answered: tokio::sync::watch::Sender<(u64, bool)>,
    /// Agent side: whether this Link ever asked its owner to listen, so its
    /// close withdraws only a registration that exists.
    registered: AtomicBool,
}

impl State {
    pub(super) fn new() -> Self {
        Self {
            next: Mutex::new(1),
            answered: tokio::sync::watch::channel((0, false)).0,
            registered: AtomicBool::new(false),
        }
    }
}

/// Every Link in this process gets its own owner identity.
pub(super) fn next_owner() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Gateway side: send the request now, return the wait for its answer.
pub(super) fn request(
    core: &Arc<Core>,
    listening: bool,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), EdgeError>> + Send + 'static>> {
    let sent = (|| {
        if core.side != Side::Gateway || core.closed.load(Ordering::Acquire) {
            return Err(EdgeError::Closed);
        }
        // Allocation and enqueue share one short lock so sequences reach the
        // Agent in order.
        let mut next = core
            .collaborator
            .next
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let sequence = *next;
        *next = sequence.checked_add(1).ok_or(EdgeError::Closed)?;
        let body = serde_json::to_vec(&ListenBody {
            sequence,
            listening,
        })
        .map_err(|_| EdgeError::Closed)?;
        core.control
            .try_send(WireFrame {
                kind: Kind::CollaboratorListen,
                session_id: sequence,
                body,
            })
            .map_err(|_| EdgeError::Closed)?;
        Ok((sequence, core.collaborator.answered.subscribe()))
    })();
    Box::pin(async move {
        let (sequence, mut answered) = sent?;
        let (_, applied) = *answered
            .wait_for(|(seen, _)| *seen >= sequence)
            .await
            .map_err(|_| EdgeError::Closed)?;
        if applied == listening {
            Ok(())
        } else {
            Err(EdgeError::Closed)
        }
    })
}

pub(super) fn dispatch(
    core: &Arc<Core>,
    egress: Option<&Arc<dyn NetworkEgress>>,
    frame: WireFrame,
) -> std::result::Result<(), &'static str> {
    let body: ListenBody =
        serde_json::from_slice(&frame.body).map_err(|_| "invalid collaborator listen body")?;
    match (core.side, frame.kind) {
        (Side::Agent, Kind::CollaboratorListen) => {
            if body.listening {
                core.collaborator.registered.store(true, Ordering::Release);
            }
            // The owner takes the request here, synchronously and in frame
            // order; only its confirmation is awaited off the reader.
            let confirmation =
                egress.map(|egress| egress.listen_collaborators(core.link_id, body.listening));
            let reply_core = Arc::clone(core);
            let task = core.runtime.spawn(async move {
                let applied = match confirmation {
                    Some(confirmation) => confirmation.await.is_ok() && body.listening,
                    None => false,
                };
                let Ok(reply) = serde_json::to_vec(&ListenBody {
                    sequence: body.sequence,
                    listening: applied,
                }) else {
                    return;
                };
                // A full control lane drops the answer; the gateway's wait ends
                // on its own deadline and nothing is retained.
                let _ = reply_core.control.try_send(WireFrame {
                    kind: Kind::CollaboratorListenReply,
                    session_id: body.sequence,
                    body: reply,
                });
            });
            register_task(core, task.abort_handle());
        }
        (Side::Gateway, Kind::CollaboratorListenReply) => {
            core.collaborator.answered.send_if_modified(|seen| {
                if body.sequence > seen.0 {
                    *seen = (body.sequence, body.listening);
                    true
                } else {
                    false
                }
            });
        }
        _ => return Err("wrong collaborator frame direction"),
    }
    Ok(())
}

/// Part of every close: the Agent withdraws this Link's registration; the
/// gateway wakes anyone still waiting for an answer.
pub(super) fn close(core: &Arc<Core>) {
    match core.side {
        Side::Agent => {
            if core.collaborator.registered.swap(false, Ordering::AcqRel)
                && let Some(egress) = core.egress.as_ref()
            {
                drop(egress.listen_collaborators(core.link_id, false));
            }
        }
        Side::Gateway => {
            core.collaborator.answered.send_replace((u64::MAX, false));
        }
    }
}

#[cfg(test)]
mod tests;
