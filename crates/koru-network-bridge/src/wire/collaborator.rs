// SPDX-License-Identifier: MPL-2.0

//! The collaborator channel across the bridge: the Store's registration, and
//! per-session flow control for collaborator sessions.
//!
//! **Registration (kinds 11, 12, 14).** The gateway asks the Agent to start
//! or stop accepting collaborator sessions (11); the Agent answers with the
//! state it applied (12), and later says when a registration it confirmed has
//! ended on its side (14) — its runtime cleared, or replaced. There is **no
//! correlation slot**: every request carries a rising sequence, the Agent
//! applies only a sequence higher than the last it applied, and the gateway
//! keeps only the highest answer it has seen. A late answer just raises that
//! number, an answer that never comes ends the caller's own wait, and none of
//! it closes the Link or holds anything. Every one of these frames is sent
//! with [`send_reliably`]: a withdrawal is never dropped for a full lane.
//!
//! On the Agent side the registration belongs to the Link: the Agent's
//! transport owner is told this Link's identity, and when the Link closes for
//! any reason the registration is withdrawn, which ends every collaborator
//! session it carried. A request that races the close is decided under the
//! same guard `close` takes, so either it registers before the close (and the
//! close withdraws it) or it never registers.
//!
//! **Known endpoints (kind 15).** The gateway sends the Store's set of
//! endpoints it already knows (members' devices) as a whole, replacing the
//! previous one, under the Store's own rising sequence; the Agent applies it
//! to this Link's registration only if the sequence is newer, and its
//! transport owner clears it when the registration ends. At most
//! `MAX_KNOWN_ENDPOINTS` ids, which fit one control frame.
//!
//! **Flow control (kind 13).** A collaborator session is carried by a
//! stranger, so it must never be able to hold the shared reader or writer. The
//! receiving side of a collaborator route keeps a queue of exactly
//! [`CREDIT_WINDOW`] chunks and never waits on it; the sending side's pump may
//! have at most that many chunks outstanding, and gets one back (13) each time
//! the receiver hands a chunk to its consumer. When the consumer stops, the
//! credits stop, the sender's pump stops reading its session, and on the
//! Agent that reaches the QUIC stream: it stops being read, and QUIC's flow
//! control holds the remote back. A sender that exceeds its credit is a
//! broken peer and loses that session only.
use super::*;
use std::sync::atomic::AtomicUsize;

/// Bridge3 is unreleased: kinds18/19 are the actual local-address query.
/// Four caller slots, bounded replies, cancellation frees its own slot, and
/// late replies never reach a later request. No route is diagnostic output.
const ADDRESS_MAX_BYTES: usize = 4096;

pub(super) async fn local_address(
    core: &Arc<Core>,
) -> Result<koru_network_edge::CollaboratorAddress, EdgeError> {
    if core.side != Side::Gateway {
        return Err(EdgeError::Closed);
    }
    let (answer, receiver) = oneshot::channel();
    let id = {
        let mut calls = core
            .collaborator
            .address_calls
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if core.closed.load(Ordering::Acquire) || calls.len() >= 4 {
            return Err(EdgeError::Closed);
        }
        // Serialized by address_calls; exhausted ids are never reused.
        let id = core.collaborator.address_next.load(Ordering::Relaxed);
        let next = id.checked_add(1).ok_or(EdgeError::Closed)?;
        core.collaborator
            .address_next
            .store(next, Ordering::Relaxed);
        calls.insert(id, answer);
        id
    };
    struct Pending<'a>(&'a Core, u64);
    impl Drop for Pending<'_> {
        fn drop(&mut self) {
            self.0
                .collaborator
                .address_calls
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&self.1);
        }
    }
    let _pending = Pending(core, id);
    core.control
        .try_send(WireFrame {
            kind: Kind::CollaboratorAddressRequest,
            session_id: id,
            body: Vec::new(),
        })
        .map_err(|_| EdgeError::Closed)?;
    tokio::time::timeout(std::time::Duration::from_secs(6), receiver)
        .await
        .map_err(|_| EdgeError::Closed)?
        .map_err(|_| EdgeError::Closed)?
        .ok_or(EdgeError::Closed)
}

/// Chunks of at most [`DATA_CHUNK`] one collaborator session may have in
/// flight across the bridge in each direction.
pub(super) const CREDIT_WINDOW: usize = 4;

/// The consumer-side queue of a collaborator session opened on this side of
/// the bridge, behind the credit window.
pub(super) const LOCAL_QUEUE: usize = 2;

/// Reset code for a collaborator session whose sender exceeded its credit.
const CREDIT_VIOLATION: u64 = 0x4352_4454;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListenBody {
    sequence: u64,
    listening: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EndedBody {
    sequence: u64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KnownBody {
    sequence: u64,
    endpoints: Vec<koru_device::ReplicationEndpointId>,
}

/// Gateway side: send the Store's known set. Too many ids, or a body over
/// the control bound, sends nothing.
pub(super) fn send_known(
    core: &Arc<Core>,
    sequence: u64,
    endpoints: Vec<koru_device::ReplicationEndpointId>,
) {
    if core.side != Side::Gateway
        || core.closed.load(Ordering::Acquire)
        || endpoints.len() > koru_network_edge::collaborator::MAX_KNOWN_ENDPOINTS
    {
        return;
    }
    let Ok(body) = serde_json::to_vec(&KnownBody {
        sequence,
        endpoints,
    }) else {
        return;
    };
    if body.len() > MAX_CONTROL {
        tracing::warn!("the collaborator known set does not fit a control frame");
        return;
    }
    send_reliably(
        core,
        WireFrame {
            kind: Kind::CollaboratorKnown,
            session_id: sequence,
            body,
        },
    );
}

pub(super) struct State {
    address_next: AtomicU64,
    address_calls:
        Mutex<HashMap<u64, oneshot::Sender<Option<koru_network_edge::CollaboratorAddress>>>>,
    address_places: Places,
    /// Gateway side: the next sequence to send, the highest answer, and the
    /// highest registration the Agent reported ended.
    next: Mutex<u64>,
    answered: tokio::sync::watch::Sender<(u64, bool)>,
    ended: tokio::sync::watch::Sender<u64>,
    /// Agent side: whether this Link asked its owner to listen, so its close
    /// withdraws only a registration that exists; and the last sequence it
    /// applied.
    registered: AtomicBool,
    applied: Mutex<u64>,
    /// Agent side: the task watching for the end of the registration this
    /// Link holds, and the registration token it watches. A later listen
    /// request for the same registration replaces it, so repeated requests
    /// cannot pile up watchers.
    watch: Mutex<Option<(u64, u64, tokio::task::AbortHandle)>>,
    /// Agent side: listen requests being answered ([`LISTEN_PLACES`]).
    pub(super) listening_places: Places,
    /// Resets waiting for room in the control lane ([`RESET_PLACES`]).
    pub(super) reset_places: Places,
}

impl State {
    pub(super) fn new() -> Self {
        Self {
            address_next: AtomicU64::new(1),
            address_calls: Mutex::new(HashMap::new()),
            address_places: Places::new(4),
            next: Mutex::new(1),
            answered: tokio::sync::watch::channel((0, false)).0,
            ended: tokio::sync::watch::channel(0).0,
            registered: AtomicBool::new(false),
            applied: Mutex::new(0),
            watch: Mutex::new(None),
            listening_places: Places::new(LISTEN_PLACES),
            reset_places: Places::new(RESET_PLACES),
        }
    }
}

/// Every Link in this process gets its own owner identity.
pub(super) fn next_owner() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Whether a session on `protocol` is carried under credit.
pub(super) fn credited(protocol: &ProtocolToken) -> bool {
    *protocol == koru_network_edge::collaborator::collaborator_protocol()
}

/// Enqueue a control frame that must not be lost: at once if the lane has
/// room, otherwise from a task of this Link that waits for room. The Link's
/// close aborts such a task with everything else.
///
/// Unbounded by itself: a family whose frames a peer can provoke at will
/// bounds them with [`Places`] and [`send_holding`] instead (the signer's
/// replies, listen answers).
pub(super) fn send_reliably(core: &Arc<Core>, frame: WireFrame) {
    match core.control.try_send(frame) {
        Ok(()) => {}
        Err(mpsc::error::TrySendError::Full(frame)) => {
            let sender = core.control.clone();
            let task = core.runtime.spawn(async move {
                let _ = sender.send(frame).await;
            });
            register_task(core, task.abort_handle());
        }
        Err(mpsc::error::TrySendError::Closed(_)) => {}
    }
}

/// A fixed number of places for one family's requests that are being
/// answered: taken when a request arrives, given back when its answer is in
/// the control lane. An honest peer never holds more than its own bound;
/// a peer that sends requests and never reads the answers runs out, and its
/// Link closes, rather than the Agent growing one task per request.
#[derive(Clone)]
pub(super) struct Places {
    taken: Arc<AtomicUsize>,
    limit: usize,
}

impl Places {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            taken: Arc::new(AtomicUsize::new(0)),
            limit,
        }
    }

    /// A place, or `None` when all are taken.
    pub(super) fn take(&self) -> Option<Place> {
        if self.taken.fetch_add(1, Ordering::AcqRel) >= self.limit {
            self.taken.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        Some(Place(Arc::clone(&self.taken)))
    }

    #[cfg(test)]
    pub(super) fn taken(&self) -> usize {
        self.taken.load(Ordering::SeqCst)
    }
}

/// One taken place, given back when dropped.
pub(super) struct Place(Arc<AtomicUsize>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// [`send_reliably`] for an answer that holds a [`Place`]: the place is
/// given back once the frame is in the lane, so a frame waiting for room
/// still counts.
pub(super) fn send_holding(core: &Arc<Core>, frame: WireFrame, place: Place) {
    match core.control.try_send(frame) {
        Ok(()) => drop(place),
        Err(mpsc::error::TrySendError::Full(frame)) => {
            let sender = core.control.clone();
            let task = core.runtime.spawn(async move {
                let _place = place;
                let _ = sender.send(frame).await;
            });
            register_task(core, task.abort_handle());
        }
        Err(mpsc::error::TrySendError::Closed(_)) => {}
    }
}

/// Requests one Link may have being answered for its collaborator
/// registration. The Store sends one when a listener is made or dropped, but
/// a caller that stops waiting leaves its request to be answered later, so
/// abandoned requests can pile up while the owner is slow (the channel's own
/// test leaves 64 of them); 128 bounds a peer that never reads at a fixed
/// cost without refusing that.
///
/// The places can also run out with an honest gateway while the Agent is
/// slow to confirm registrations (each request holds its place until its
/// answer is in the lane); 128 is far above what a Store sends, which is one
/// request per listener made or dropped.
pub(super) const LISTEN_PLACES: usize = 128;

/// Resets one Link may have waiting for room in the control lane. Past it the
/// peer is provoking resets without reading them, and the Link closes.
pub(super) const RESET_PLACES: usize = 256;

/// Gateway side: send the request now, return the wait for its answer.
pub(super) fn request(
    core: &Arc<Core>,
    listening: bool,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u64, EdgeError>> + Send + 'static>> {
    let sent = (|| {
        if core.side != Side::Gateway || core.closed.load(Ordering::Acquire) {
            return Err(EdgeError::Closed);
        }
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
        // Subscribed before sending, so the answer cannot slip past.
        let answered = core.collaborator.answered.subscribe();
        send_reliably(
            core,
            WireFrame {
                kind: Kind::CollaboratorListen,
                session_id: sequence,
                body,
            },
        );
        Ok((sequence, answered))
    })();
    Box::pin(async move {
        let (sequence, mut answered) = sent?;
        let (_, applied) = *answered
            .wait_for(|(seen, _)| *seen >= sequence)
            .await
            .map_err(|_| EdgeError::Closed)?;
        if applied == listening {
            Ok(sequence)
        } else {
            Err(EdgeError::Closed)
        }
    })
}

/// Gateway side: resolves once the Agent reported the registration made by
/// request `token` ended, or the Link closed.
pub(super) fn ended(
    core: &Arc<Core>,
    token: u64,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>> {
    let mut ended = core.collaborator.ended.subscribe();
    Box::pin(async move {
        let _ = ended.wait_for(|seen| *seen >= token).await;
    })
}

pub(super) fn dispatch(
    core: &Arc<Core>,
    egress: Option<&Arc<dyn NetworkEgress>>,
    frame: WireFrame,
) -> std::result::Result<(), &'static str> {
    match (core.side, frame.kind) {
        (Side::Agent, Kind::CollaboratorAddressRequest) => {
            if !frame.body.is_empty() {
                return Err("invalid collaborator address request");
            }
            let Some(place) = core.collaborator.address_places.take() else {
                // A canceled caller releases its gateway slot before a slow
                // owner finishes. Exhaustion is ordinary unavailability, not
                // corrupt traffic. Never grow a task or block the shared lane
                // to send the refusal; a full lane leaves this query to time out.
                let _ = core.control.try_send(WireFrame {
                    kind: Kind::CollaboratorAddressReply,
                    session_id: frame.session_id,
                    body: b"null".to_vec(),
                });
                return Ok(());
            };
            let egress = egress.cloned();
            let task_core = Arc::clone(core);
            let task = core.runtime.spawn(async move {
                let address = match egress {
                    Some(egress) => tokio::time::timeout(
                        std::time::Duration::from_secs(5),
                        egress.collaborator_local_address(),
                    )
                    .await
                    .ok()
                    .and_then(Result::ok),
                    None => None,
                }
                .filter(|address| address.validate().is_ok());
                let Ok(body) = serde_json::to_vec(&address) else {
                    return;
                };
                if body.len() > ADDRESS_MAX_BYTES || task_core.closed.load(Ordering::Acquire) {
                    return;
                }
                send_holding(
                    &task_core,
                    WireFrame {
                        kind: Kind::CollaboratorAddressReply,
                        session_id: frame.session_id,
                        body,
                    },
                    place,
                );
            });
            register_task(core, task.abort_handle());
        }
        (Side::Gateway, Kind::CollaboratorAddressReply) => {
            if frame.body.len() > ADDRESS_MAX_BYTES {
                return Err("collaborator address reply too large");
            }
            let address: Option<koru_network_edge::CollaboratorAddress> =
                serde_json::from_slice(&frame.body)
                    .map_err(|_| "invalid collaborator address reply")?;
            if address
                .as_ref()
                .is_some_and(|address| address.validate().is_err())
                || serde_json::to_vec(&address).map_err(|_| "invalid collaborator address reply")?
                    != frame.body
            {
                return Err("noncanonical collaborator address reply");
            }
            if let Some(caller) = core
                .collaborator
                .address_calls
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&frame.session_id)
            {
                let _ = caller.send(address);
            }
        }
        (Side::Agent, Kind::CollaboratorListen) => {
            let body: ListenBody = serde_json::from_slice(&frame.body)
                .map_err(|_| "invalid collaborator listen body")?;
            listen(core, egress, body);
        }
        (Side::Gateway, Kind::CollaboratorListenReply) => {
            let body: ListenBody = serde_json::from_slice(&frame.body)
                .map_err(|_| "invalid collaborator listen body")?;
            core.collaborator.answered.send_if_modified(|seen| {
                if body.sequence > seen.0 {
                    *seen = (body.sequence, body.listening);
                    true
                } else {
                    false
                }
            });
        }
        (Side::Gateway, Kind::CollaboratorEnded) => {
            let body: EndedBody = serde_json::from_slice(&frame.body)
                .map_err(|_| "invalid collaborator ended body")?;
            core.collaborator.ended.send_if_modified(|seen| {
                if body.sequence > *seen {
                    *seen = body.sequence;
                    true
                } else {
                    false
                }
            });
        }
        (Side::Agent, Kind::CollaboratorKnown) => {
            let body: KnownBody = serde_json::from_slice(&frame.body)
                .map_err(|_| "invalid collaborator known body")?;
            if body.endpoints.len() > koru_network_edge::collaborator::MAX_KNOWN_ENDPOINTS {
                return Err("collaborator known set too large");
            }
            // Under the guard `close` takes, like a registration: a closed
            // Link's registration is gone and takes no set.
            let _current = core
                .current
                .read()
                .unwrap_or_else(|error| error.into_inner());
            if !core.closed.load(Ordering::Acquire)
                && let Some(egress) = egress
            {
                egress.set_known_collaborators(core.link_id, body.sequence, body.endpoints);
            }
        }
        (_, Kind::CollaboratorCredit) => credit(core, frame)?,
        _ => return Err("wrong collaborator frame direction"),
    }
    Ok(())
}

/// The Agent applies one registration request. The decision and the owner's
/// taking of it happen under the guard `close` takes for writing, so a close
/// either sees this registration (and withdraws it) or this request sees the
/// close (and does nothing).
///
/// Each request holds one of [`LISTEN_PLACES`] until its answer is in the
/// control lane; a peer with all of them taken is sending requests faster
/// than it reads the answers, and loses the Link.
fn listen(core: &Arc<Core>, egress: Option<&Arc<dyn NetworkEgress>>, body: ListenBody) {
    let Some(place) = core.collaborator.listening_places.take() else {
        tracing::warn!("bridge: collaborator listen requests are not being read; closing");
        super::close(core);
        return;
    };
    let confirmation = {
        let _current = core
            .current
            .read()
            .unwrap_or_else(|error| error.into_inner());
        if core.closed.load(Ordering::Acquire) {
            return;
        }
        let mut applied = core
            .collaborator
            .applied
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if body.sequence <= *applied {
            // Overtaken by a later request (a reliable send can reorder);
            // the later one already decided.
            return;
        }
        *applied = body.sequence;
        if body.listening {
            core.collaborator.registered.store(true, Ordering::Release);
        }
        egress.map(|egress| egress.listen_collaborators(core.link_id, body.listening))
    };
    let watch_end = match (&confirmation, egress) {
        (Some(_), Some(egress)) if body.listening => Some(Arc::clone(egress)),
        _ => None,
    };
    let reply_core = Arc::clone(core);
    let link_id = core.link_id;
    let task = core.runtime.spawn(async move {
        let token = match confirmation {
            Some(confirmation) => confirmation.await.ok(),
            None => None,
        };
        let applied = token.is_some() && body.listening;
        if let Ok(reply) = serde_json::to_vec(&ListenBody {
            sequence: body.sequence,
            listening: applied,
        }) {
            send_holding(
                &reply_core,
                WireFrame {
                    kind: Kind::CollaboratorListenReply,
                    session_id: body.sequence,
                    body: reply,
                },
                place,
            );
        }
        // Watch the registration this request made, and tell the gateway
        // when the owner lets it go for a reason of its own.
        let (Some(egress), Some(token), true) = (watch_end, token, applied) else {
            return;
        };
        watch_registration(&reply_core, egress, link_id, token, body.sequence);
    });
    register_task(core, task.abort_handle());
}

/// One watcher per registration: a listen request repeated for the same
/// registration (the same token) replaces the watcher of a lower sequence
/// and is ignored beside one of a higher sequence, so the end is reported
/// once, under the highest sequence, which answers every earlier wait too.
/// Without this every repeated request left a task waiting for the same end.
fn watch_registration(
    core: &Arc<Core>,
    egress: Arc<dyn NetworkEgress>,
    link_id: u64,
    token: u64,
    sequence: u64,
) {
    let mut slot = core
        .collaborator
        .watch
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some((watched, watched_sequence, _)) = slot.as_ref()
        && *watched == token
        && *watched_sequence > sequence
    {
        return;
    }
    let ended_core = Arc::clone(core);
    let watcher = core.runtime.spawn(async move {
        egress.collaborator_registration_ended(link_id, token).await;
        if let Ok(ended) = serde_json::to_vec(&EndedBody { sequence }) {
            send_reliably(
                &ended_core,
                WireFrame {
                    kind: Kind::CollaboratorEnded,
                    session_id: sequence,
                    body: ended,
                },
            );
        }
    });
    if let Some((watched, _, previous)) = slot.replace((token, sequence, watcher.abort_handle()))
        && watched == token
    {
        previous.abort();
    }
    drop(slot);
    register_task(core, watcher.abort_handle());
}

/// Credit for one route's pump, returned by the other side's consumer.
fn credit(core: &Arc<Core>, frame: WireFrame) -> std::result::Result<(), &'static str> {
    let count = frame
        .body
        .get(..4)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or("invalid collaborator credit")? as usize;
    let credit = core
        .routes
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&frame.session_id)
        .and_then(|route| route.credit.clone());
    // A route already gone, or one that is not credited: nothing to give.
    let Some(credit) = credit else {
        return Ok(());
    };
    if credit.available_permits().saturating_add(count) > CREDIT_WINDOW {
        reset_route(core, frame.session_id, CREDIT_VIOLATION);
        send_reset(core, frame.session_id, CREDIT_VIOLATION);
        return Ok(());
    }
    credit.add_permits(count);
    Ok(())
}

/// The receiving half of a credited route: a queue the reader fills without
/// waiting, and a task of this Link that moves each chunk to the consumer and
/// gives its credit back.
pub(super) fn credited_inbound(
    core: &Arc<Core>,
    session_id: u64,
    delivery: koru_network_edge::ByteSender,
) -> mpsc::Sender<Vec<u8>> {
    let (queue, mut chunks) = mpsc::channel::<Vec<u8>>(CREDIT_WINDOW);
    let task_core = Arc::clone(core);
    let task = core.runtime.spawn(async move {
        while let Some(chunk) = chunks.recv().await {
            if delivery.send(chunk).await.is_err() {
                // The consumer left: the session ends here, not the Link.
                reset_route(&task_core, session_id, 0x5243_5643);
                send_reset(&task_core, session_id, 0x5243_5643);
                return;
            }
            if task_core
                .control
                .send(WireFrame {
                    kind: Kind::CollaboratorCredit,
                    session_id,
                    body: 1u32.to_le_bytes().to_vec(),
                })
                .await
                .is_err()
            {
                return;
            }
        }
        // The sender half-closed and everything it sent was delivered;
        // dropping `delivery` hands the consumer the end of the stream.
    });
    register_task(core, task.abort_handle());
    queue
}

/// A Data frame for a credited route. The reader never waits here: a chunk
/// beyond the credit it granted is a violation and costs that session.
pub(super) fn deliver_credited(
    core: &Arc<Core>,
    session_id: u64,
    queue: mpsc::Sender<Vec<u8>>,
    chunk: Vec<u8>,
) {
    match queue.try_send(chunk) {
        Ok(()) => {}
        Err(mpsc::error::TrySendError::Full(_)) => {
            reset_route(core, session_id, CREDIT_VIOLATION);
            send_reset(core, session_id, CREDIT_VIOLATION);
        }
        Err(mpsc::error::TrySendError::Closed(_)) => {
            reset_route(core, session_id, 0x5243_5643);
            send_reset(core, session_id, 0x5243_5643);
        }
    }
}

/// Part of every close: the Agent withdraws this Link's registration; the
/// gateway wakes anyone still waiting for an answer or watching for the end.
/// Called after `closed` is set under the write guard, so no registration can
/// follow it.
pub(super) fn close(core: &Arc<Core>) {
    core.collaborator
        .address_calls
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clear();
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
            core.collaborator.ended.send_replace(u64::MAX);
        }
    }
}

#[cfg(test)]
mod tests;
