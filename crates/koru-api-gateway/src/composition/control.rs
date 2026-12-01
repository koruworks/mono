// SPDX-License-Identifier: MPL-2.0

//! The Agent's control endpoint, served by the gateway.
//!
//! The Agent publishes over one control session per root
//! (`koru_sync_control`): which device this is, its authorization snapshot,
//! and the Profiles it speaks for, beside the Store's own requests (peers,
//! pairing, Cloud). Auth's identity state is written from those
//! publications, and auth runs whether or not the Store worker does, so the
//! endpoint, the greeting and the session state belong to the gateway:
//!
//! - The session begins and ends here, in the shared `ControlHost` and in the
//!   identity feed (the one writer of auth's identity state).
//! - While the Store worker runs, every request is answered by its handler
//!   (`koru_store_server::sync_control::ControlHandler`), exactly as the
//!   Store's own socket loop answers it: that answer applies an authorization
//!   to the Store's peers and to the identity feed before it is written, so
//!   the Agent's acknowledgement still means both have drained.
//! - While it does not, the gateway answers alone: endpoint provisioning
//!   (a no-op beyond the session state here), the authorization snapshot and
//!   the binding list (validated by the `ControlHost`, then applied to the
//!   feed, which drains before the answer is written), and everything else
//!   refused as `store_not_running`.
//!
//! - The Store starting during a session ends that session (the Agent
//!   republishes everything into it on the next one); the Store stopping
//!   during one leaves it to the gateway.
//!
//! The endpoint is served on a thread of its own, as the Store served it: a
//! request waits on that thread, never on the gateway's runtime.

use std::path::Path;
use std::sync::{Arc, Mutex};

use koru_store_server::identity_feed::IdentityFeed;
use koru_store_server::{ControlHandler, HandlerSlot};
use koru_sync_control::{
    CONTROL_FRAME_VERSION, CONTROL_PROTOCOL_VERSION, CONTROL_SERVICE, ControlGreeting,
    ControlHello, ControlHost, ControlRequest, ControlResponse, ControlSessionId, RequestFrame,
    ResponseFrame,
};

/// What a request the Store worker must answer gets while it is not running.
pub(crate) const STORE_NOT_RUNNING: &str = "store_not_running";

/// Bind the control endpoint for `root` and serve it on its own thread.
pub(crate) fn start(
    root: &Path,
    channel: &str,
    host: Arc<Mutex<ControlHost>>,
    feed: Arc<IdentityFeed>,
    slot: HandlerSlot,
) -> Result<(), String> {
    let endpoint = koru_ipc::Endpoint::for_service_root(CONTROL_SERVICE, channel, root)
        .map_err(|error| error.to_string())?;
    let listener = koru_ipc::Listener::bind(endpoint).map_err(|error| error.to_string())?;
    std::thread::Builder::new()
        .name("koru-gateway control".into())
        .spawn(move || serve(listener, host, feed, slot))
        .map_err(|error| error.to_string())?;
    Ok(())
}

/// Ends a session in the `ControlHost` and the feed on every exit from it,
/// an unwind included: a session that is gone must never keep authorizing.
struct SessionEnd<'a> {
    host: &'a Mutex<ControlHost>,
    feed: &'a IdentityFeed,
    session: ControlSessionId,
}

impl Drop for SessionEnd<'_> {
    fn drop(&mut self) {
        if let Ok(mut host) = self.host.lock() {
            host.end_session(self.session);
        }
        self.feed.end(self.session);
    }
}

fn same(a: &Option<Arc<dyn ControlHandler>>, b: &Option<Arc<dyn ControlHandler>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => std::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b)),
        (None, None) => true,
        _ => false,
    }
}

fn serve(
    listener: koru_ipc::Listener,
    host: Arc<Mutex<ControlHost>>,
    feed: Arc<IdentityFeed>,
    slot: HandlerSlot,
) {
    loop {
        let Ok(mut stream) = listener.accept() else {
            std::thread::sleep(std::time::Duration::from_millis(100));
            continue;
        };
        if !koru_ipc::same_user(&stream) {
            continue;
        }
        let Ok((frame_version, body)) = koru_ipc::frame::read_raw(&mut stream) else {
            continue;
        };
        if frame_version != CONTROL_FRAME_VERSION {
            continue;
        }
        let Ok(hello) = koru_ipc::frame::decode::<ControlHello>(&body) else {
            continue;
        };
        let greeting = if hello.protocol_version == CONTROL_PROTOCOL_VERSION {
            ControlGreeting::Welcome {
                protocol_version: CONTROL_PROTOCOL_VERSION,
            }
        } else {
            ControlGreeting::Refused {
                ours: CONTROL_PROTOCOL_VERSION,
                theirs: hello.protocol_version,
                code: "protocol".into(),
            }
        };
        if koru_ipc::frame::write_frame(&mut stream, CONTROL_FRAME_VERSION, &greeting).is_err()
            || !matches!(greeting, ControlGreeting::Welcome { .. })
        {
            continue;
        }
        let opened = host
            .lock()
            .is_ok_and(|mut state| state.begin_session(&hello).is_ok());
        if !opened {
            continue;
        }
        let session = hello.session_id;
        feed.begin(session);
        let end = SessionEnd {
            host: &host,
            feed: &feed,
            session,
        };
        session_loop(&mut stream, &host, &feed, &slot, session);
        drop(end);
    }
}

/// One session's requests, each answered by the Store's handler while the
/// Store runs and by the gateway alone otherwise.
fn session_loop(
    stream: &mut koru_ipc::Stream,
    host: &Mutex<ControlHost>,
    feed: &IdentityFeed,
    slot: &HandlerSlot,
    session: ControlSessionId,
) {
    // The handler that was told this session began: the Store may start or
    // stop during it.
    let mut told: Option<Arc<dyn ControlHandler>> = None;
    // Whether the gateway answered anything of this session alone.
    let mut alone_so_far = false;
    loop {
        let Ok((version, body)) = koru_ipc::frame::read_raw(stream) else {
            break;
        };
        if version != CONTROL_FRAME_VERSION {
            break;
        }
        let Ok(request) = koru_ipc::frame::decode::<RequestFrame>(&body) else {
            break;
        };
        let handler = slot.lock().ok().and_then(|held| held.clone());
        if !same(&told, &handler) {
            // **A Store that starts during a session ends it.** It holds none
            // of what the session already published (the endpoint secret,
            // the snapshot, the binding list), and the Agent republishes all
            // of it on its next session, two seconds later. A Store that
            // stops leaves the session to the gateway, so auth keeps the
            // identity it was given.
            let started = handler.is_some() && (told.is_some() || alone_so_far);
            if let Some(previous) = told.take() {
                previous.closed(session);
            }
            if started {
                tracing::info!(
                    "gateway control: the Store started during a session; it ends so the Agent republishes"
                );
                break;
            }
            if let Some(current) = &handler {
                current.opened(session);
            }
            told = handler.clone();
        }
        let answered = match &handler {
            Some(handler) => handler.answer(session, request.request, body.len()),
            None => {
                alone_so_far = true;
                alone(host, feed, session, request.request)
            }
        };
        let Some(response) = answered else {
            break;
        };
        let mut frame = ResponseFrame {
            id: request.id,
            response,
        };
        if matches!(frame.response, ControlResponse::CloudInspection(_))
            && serde_json::to_vec(&frame).map_or(true, |bytes| {
                bytes.len() > koru_sync_control::inspection::MAX_INSPECTION_RESPONSE_FRAME_BYTES
            })
        {
            frame.response = ControlResponse::Rejected {
                code: "inspection_frame_too_large".into(),
            };
        }
        if let Err(error) = koru_ipc::frame::write_frame(stream, CONTROL_FRAME_VERSION, &frame) {
            tracing::warn!(%error, "gateway control: could not answer; the control session ends");
            // A reply that never left took its payload with it.
            if let Some(handler) = &handler {
                handler.undelivered(frame.response);
            }
            break;
        }
    }
    if let Some(handler) = told {
        handler.closed(session);
    }
}

/// A request answered with no Store worker running.
fn alone(
    host: &Mutex<ControlHost>,
    feed: &IdentityFeed,
    session: ControlSessionId,
    request: ControlRequest,
) -> Option<ControlResponse> {
    match request {
        ControlRequest::ProvisionEndpoint { .. } => {
            Some(host.lock().ok()?.handle(session, request))
        }
        ControlRequest::ReplaceAuthorization { ref snapshot } => {
            let snapshot = snapshot.clone();
            // The host's mutex is released before the feed drains.
            let response = host.lock().ok()?.handle(session, request);
            if !matches!(response, ControlResponse::Rejected { .. }) {
                feed.authorized(&snapshot);
            }
            Some(response)
        }
        ControlRequest::ReplaceLocalBindings { ref snapshot } => {
            let snapshot = snapshot.clone();
            let response = host.lock().ok()?.handle(session, request);
            if matches!(response, ControlResponse::Rejected { .. }) {
                // Nothing the Agent published stays bound while it is told
                // the list was refused.
                feed.withdraw_bindings(session);
            } else {
                feed.bindings_replaced(&snapshot);
            }
            Some(response)
        }
        _ => Some(ControlResponse::Rejected {
            code: STORE_NOT_RUNNING.into(),
        }),
    }
}

#[cfg(test)]
mod tests;
