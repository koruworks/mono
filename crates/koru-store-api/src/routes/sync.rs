// SPDX-License-Identifier: MPL-2.0

//! `GET /v1/sync` — the WebSocket carrying the Loro Protocol.
//!
//! One connection, many rooms. The protocol multiplexes, so a client editing
//! four documents holds one socket rather than four.
//!
//! ## Authentication is on the upgrade
//!
//! The bearer token travels as an ordinary `Authorization` header on the HTTP
//! request that becomes the socket. **Nothing about authentication appears in
//! the protocol**, which is what lets a client built against the published Loro
//! Protocol — knowing nothing about Koru — connect and sync.
//!
//! ## Two tasks, one channel
//!
//! ```text
//! socket ──► reader ──► store (locked briefly) ──► reply ──┐
//!                                    └─► broadcast ──► rooms
//!                                                            │
//! socket ◄── writer ◄──────────── mpsc ◄──────────────────────┘
//! ```
//!
//! The writer is separate because a frame can arrive from two directions: a
//! reply to this connection's own message, and a broadcast caused by somebody
//! else's. Funnelling both through one channel means the socket has a single
//! writer, which is what `WebSocket` requires and what keeps frames from
//! interleaving.
//!
//! Everything this connection joined is left when it closes, however it closes.
//! A room holding senders for a dead socket would grow forever.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, State};
use axum::response::Response;
use futures_util::{SinkExt, StreamExt};
use koru_store_core::model::Timestamp;
use koru_store_core::{
    Scope,
    local_pending::{AUTH_VERSION, LocalPendingAuthV1, LocalPendingHoldReason, LocalPublicationV1},
};
use loro_protocol::encoding;
use loro_protocol::protocol::{BatchId, CrdtType, ProtocolMessage, RoomErrorCode};
use tokio::sync::mpsc;

use crate::auth::Caller;
use crate::protocol;
use crate::rooms::{QueuedFrame, Room};
use crate::state::AppState;
mod publication;
pub(crate) use publication::write_frame;

const FRAGMENT_BYTES: usize = loro_protocol::protocol::MAX_MESSAGE_SIZE - 4 * 1024;
const MAX_FRAGMENTED_UPDATE_BYTES: usize = 16 * 1024 * 1024;

struct IncomingFragments {
    crdt: CrdtType,
    room: String,
    batch: BatchId,
    count: u64,
    total: usize,
    next: u64,
    bytes: Vec<u8>,
}

pub async fn upgrade(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    ws: WebSocketUpgrade,
) -> Response {
    // The auth middleware has already run — reaching here means the token was
    // good — so the socket inherits an authenticated identity and the protocol
    // never has to carry one.
    ws.on_upgrade(move |socket| serve(socket, state, caller))
}

async fn serve(socket: WebSocket, state: Arc<AppState>, caller: Caller) {
    let (mut sink, mut stream) = socket.split();
    let (outgoing, mut to_send) = mpsc::unbounded_channel::<QueuedFrame>();
    let (close, mut close_requested) = mpsc::unbounded_channel::<()>();
    let who = state.rooms.next_connection();
    state.rooms.register(who, close);
    tracing::debug!(connection = who.0, "sync connection opened");

    // The single writer.
    let writer_state = state.clone();
    let writer = tokio::spawn(async move {
        loop {
            tokio::select! {
                frame = to_send.recv() => {
                    let Some(frame) = frame else { break };
                    if write_frame(&mut sink, &writer_state, frame).await.is_err() { break; }
                },
                _ = close_requested.recv() => {
                    let _ = sink.send(Message::Close(None)).await;
                    break;
                }
            }
        }
    });

    let mut joined: Vec<Room> = Vec::new();
    let mut publications: HashMap<Room, LocalPublicationV1> = HashMap::new();
    let mut fragments: Option<IncomingFragments> = None;

    // What a connection did before it ended, so a reset can be read against
    // it: a client that sent `Leave` and then vanished is a different story
    // from one that vanished mid-edit, and a Windows reset ("forcibly closed")
    // is what a socket dropped with unread data looks like.
    let opened = std::time::Instant::now();
    let mut seen = Seen::default();
    let mut ended = "the loop ran out";

    loop {
        let message = match stream.next().await {
            Some(Ok(message)) => message,
            Some(Err(error)) => {
                ended = "read failed";
                // The whole chain, and the OS error kind when one is in it:
                // `%error` alone said only *forcibly closed*.
                let mut kind = None;
                let mut source: Option<&(dyn std::error::Error + 'static)> = Some(&error);
                while let Some(cause) = source {
                    if let Some(io) = cause.downcast_ref::<std::io::Error>() {
                        kind = Some(io.kind());
                        break;
                    }
                    source = cause.source();
                }
                tracing::warn!(
                    connection = who.0,
                    %error,
                    io_kind = ?kind,
                    age_ms = opened.elapsed().as_millis() as u64,
                    frames = seen.frames,
                    last_frame = seen.last,
                    since_last_ms = seen.at.elapsed().as_millis() as u64,
                    sent_leave = seen.leave,
                    sent_close = seen.close,
                    rooms = joined.len(),
                    "sync socket read failed"
                );
                break;
            }
            None => {
                ended = "client closed the socket";
                tracing::debug!(connection = who.0, "sync client closed the socket");
                break;
            }
        };
        let bytes = match message {
            Message::Binary(bytes) => bytes,
            // The protocol is binary. A text frame is a client that has not
            // read it; closing is clearer than guessing.
            Message::Text(_) => {
                tracing::warn!(connection = who.0, "sync client sent a text frame");
                break;
            }
            Message::Close(_) => {
                seen.close = true;
                ended = "client requested close";
                tracing::debug!(connection = who.0, "sync client requested close");
                break;
            }
            // Ping and Pong are answered by axum.
            Message::Ping(_) | Message::Pong(_) => continue,
        };

        let Some(decoded) = encoding::try_decode(&bytes) else {
            // Undecodable input is not a reason to keep a connection that is
            // clearly out of step with the wire format.
            tracing::warn!(
                connection = who.0,
                bytes = bytes.len(),
                "sync client sent an undecodable frame"
            );
            break;
        };

        // A presence room (the ephemeral store protocol) is relayed by the
        // presence hub and never reaches a document's content path: nothing
        // of its transient state is stored. Join may refresh signed public
        // appearance separately before the source metadata is allocated.
        if message_identity(&decoded).0 == crate::presence::CRDT {
            seen.note(frame_kind(&decoded));
            crate::presence::refresh_profile_for_join(&state, &caller, &decoded).await;
            if crate::presence::handle(&state, &caller, who, &outgoing, decoded).is_err() {
                ended = "presence frame refused";
                tracing::warn!(connection = who.0, "sync client sent a bad presence frame");
                break;
            }
            continue;
        }

        let decoded = match accept_fragment(decoded, &mut fragments) {
            Ok(Some(message)) => message,
            Ok(None) => {
                seen.note("fragment");
                continue;
            }
            Err(problem) => {
                if send(&outgoing, &problem).is_err() {
                    break;
                }
                continue;
            }
        };
        seen.note(frame_kind(&decoded));

        let outcome = match handle_and_register(
            &state,
            &caller,
            decoded,
            who,
            &outgoing,
            &mut publications,
        ) {
            Ok(outcome) => outcome,
            Err(()) => break,
        };

        // The Store commit is the wake boundary, not successful WebSocket
        // delivery. Text, tree and mark operations are all opaque Loro bytes
        // here and deliberately take this same path. Wake before replying so a
        // client disappearing after its durable write cannot suppress peer
        // reconciliation.
        if outcome.durable_change {
            state.notify_replication();
            // The live collaborator sessions send it on to each peer.
            if let Some(ProtocolMessage::DocUpdate { room_id, .. }) = &outcome.broadcast {
                match Room::parse(room_id) {
                    Some(Room::Document(document)) => {
                        state.notify_document_change(document);
                        if let Some(publication) = publications.get(&Room::Document(document))
                            && let Some(reader) = state.reading_service()
                        {
                            reader
                                .shared_parent_changed(publication.basis.workspace, Some(document));
                        }
                    }
                    Some(Room::Manifest(workspace)) => state.notify_manifest_change(workspace),
                    _ => {}
                }
            }
        }

        if let Some(room) = outcome.joined.clone() {
            tracing::debug!(connection = who.0, room = %room.to_id(), "sync room joined");
            joined.push(room);
        }
        if let Some(room) = outcome.left {
            state.rooms.leave(&room, who);
            joined.retain(|r| *r != room);
        }

        // The reply first, so a joiner sees its response before the catch-up
        // that follows it.
        if let Some(reply) = outcome.reply
            && send(&outgoing, &reply).is_err()
        {
            break;
        }

        if let Some(message) = outcome.broadcast {
            let ProtocolMessage::DocUpdate { room_id, .. } = &message else {
                continue;
            };
            let room_id = room_id.clone();

            if outcome.joined.is_some() {
                // The atomic Join path must have consumed and stamped every
                // catch-up frame. Never fall back to an unstamped control send.
                tracing::error!(connection = who.0, "unstamped join catch-up");
                break;
            }

            let Some(room) = Room::parse(&room_id) else {
                continue;
            };
            match encode_frames(&message) {
                // After the commit, and to everyone but the sender.
                Ok(frames) => {
                    state.rooms.broadcast_many(&room, who, &frames);
                }
                Err(_) => {
                    // **The update is durable but exceeds the bounded
                    // fragmented-update path.** The room's other members will
                    // not receive it and would silently fall behind without a
                    // notice.
                    //
                    // `RejoinSuggested` is the protocol's own answer: it tells
                    // them to rejoin, which fetches a snapshot and closes the
                    // gap. Losing the delta costs a round trip; staying quiet
                    // would cost correctness.
                    //
                    // Ordinary updates above 256 KiB have already been split by
                    // `encode_frames`; this remains the fallback above 16 MiB.
                    let notice = ProtocolMessage::RoomError {
                        crdt: crdt_of(&message),
                        room_id,
                        code: RoomErrorCode::RejoinSuggested,
                        message: "an update was too large to relay; rejoin to catch up".into(),
                    };
                    if let Ok(frame) = encoding::encode(&notice) {
                        state.rooms.broadcast(&room, who, frame);
                    }
                }
            }
        }
    }

    // However this ended.
    state.rooms.leave_all(who);
    state.presence.close(who);
    drop(outgoing);
    let _ = writer.await;
    tracing::debug!(
        connection = who.0,
        rooms = joined.len(),
        ended,
        age_ms = opened.elapsed().as_millis() as u64,
        frames = seen.frames,
        last_frame = seen.last,
        sent_leave = seen.leave,
        sent_close = seen.close,
        "sync connection closed"
    );
}

#[cfg(test)]
thread_local! {
    static JOIN_SNAPSHOT_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

/// One Store serialization turn includes a successful join's registration
/// and initial publication. Activation cannot invalidate between snapshot
/// capture and subscription, and the room queue preserves response order.
pub(crate) fn handle_and_register(
    state: &AppState,
    caller: &Caller,
    message: ProtocolMessage,
    who: crate::rooms::ConnectionId,
    outgoing: &mpsc::UnboundedSender<QueuedFrame>,
    publications: &mut HashMap<Room, LocalPublicationV1>,
) -> Result<protocol::Outcome, ()> {
    let mut store = state.store.lock().map_err(|_| {
        tracing::error!(connection = who.0, "Store lock was poisoned during sync");
    })?;
    let mut publication = None;
    if let ProtocolMessage::JoinRequest {
        crdt,
        room_id,
        auth,
        ..
    } = &message
    {
        let room = Room::parse(room_id);
        if let Some(room) = &room {
            publications.remove(room);
            // Re-admission replaces the subscription as well as its write
            // context. A failed rejoin must not retain an old read grant.
            state.rooms.leave(room, who);
        }
        if !auth.is_empty() {
            let checked = (|| {
                if auth.len() > 4096 {
                    return Err(koru_store_core::errors::Error::bare(
                        koru_store_core::errors::Code::InvalidRequest,
                    ));
                }
                let auth: LocalPendingAuthV1 = serde_json::from_slice(auth).map_err(|_| {
                    koru_store_core::errors::Error::bare(
                        koru_store_core::errors::Code::InvalidRequest,
                    )
                })?;
                if auth.version != AUTH_VERSION {
                    return Err(koru_store_core::errors::Error::bare(
                        koru_store_core::errors::Code::InvalidRequest,
                    ));
                }
                let document = match &room {
                    Some(Room::Manifest(workspace))
                        if *workspace == auth.publication.basis.workspace =>
                    {
                        None
                    }
                    Some(Room::Document(document)) => Some(*document),
                    _ => {
                        return Err(koru_store_core::errors::Error::bare(
                            koru_store_core::errors::Code::InvalidRequest,
                        ));
                    }
                };
                store.local_client().admit_local_pending_room(
                    &auth.publication,
                    document,
                    caller.allows(Scope::ReadDocuments),
                    caller.allows(Scope::EditDocuments),
                )?;
                Ok(auth.publication)
            })();
            match checked {
                Ok(value) => publication = Some(value),
                // A former member's window may still carry the branch it wrote
                // under before the membership ended. The check above has just
                // held that branch, so its work stays preserved and never
                // publishes; the join itself goes on without it and is served
                // as the person's own copy, read-only.
                Err(error)
                    if error.standing()
                        == Some(koru_store_core::shared_local::Standing::NO_LONGER_A_MEMBER) => {}
                Err(error) => {
                    return Ok(protocol::Outcome {
                        reply: Some(ProtocolMessage::JoinError {
                            crdt: *crdt,
                            room_id: room_id.clone(),
                            code: loro_protocol::protocol::JoinErrorCode::AppError,
                            message: error.message().to_owned(),
                            receiver_version: None,
                            app_code: Some(error.code().as_str().to_owned()),
                        }),
                        broadcast: None,
                        joined: None,
                        left: None,
                        durable_change: false,
                    });
                }
            }
        }
    } else if let ProtocolMessage::DocUpdate {
        crdt,
        room_id,
        batch_id,
        ..
    } = &message
    {
        publication = Room::parse(room_id).and_then(|room| publications.get(&room).cloned());
        if !caller.allows(Scope::EditDocuments)
            && let Some(publication) = &publication
        {
            // Persist refusal before the generic protocol's scope denial.
            if store
                .local_client()
                .hold_registered_publication(
                    publication.basis.workspace,
                    publication,
                    LocalPendingHoldReason::ScopeDenied,
                )
                .is_err()
            {
                return Err(());
            }
        }
        if let Some(publication) = &publication {
            let document = match Room::parse(room_id) {
                Some(Room::Document(document)) => Some(document),
                _ => None,
            };
            if let Err(error) = store
                .local_client_with_publication(publication.clone())
                .check_local_pending_room(publication.basis.workspace, document)
            {
                return Ok(protocol::Outcome {
                    reply: Some(protocol::ack(
                        *crdt,
                        room_id.clone(),
                        batch_id.clone(),
                        protocol::status_for(&error),
                    )),
                    broadcast: None,
                    joined: None,
                    left: None,
                    durable_change: false,
                });
            }
        }
    } else if let ProtocolMessage::Leave { room_id, .. } = &message
        && let Some(room) = Room::parse(room_id)
    {
        publications.remove(&room);
    }
    let read_permit = if let ProtocolMessage::JoinRequest { crdt, room_id, .. } = &message {
        if caller.allows(Scope::ReadDocuments) {
            if let Some(room) = Room::parse(room_id) {
                let prepared = (|| {
                    let target =
                        protocol::resolve(&mut store.local_client(), &room)?.ok_or_else(|| {
                            koru_store_core::Error::bare(koru_store_core::Code::DocumentNotFound)
                        })?;
                    let ordinary = store
                        .local_client()
                        .prepare_local_read_publication(target.workspace, target.document);
                    match ordinary {
                        // A former member's own copy: only after the ordinary
                        // permit refused with exactly that standing, and only
                        // here. The room is served its catch-up and nothing
                        // else (`Rooms::broadcast_many` skips it).
                        Err(error)
                            if error.standing()
                                == Some(
                                    koru_store_core::shared_local::Standing::NO_LONGER_A_MEMBER,
                                ) =>
                        {
                            store
                                .local_client()
                                .prepare_own_copy_read(target.workspace, target.document)
                        }
                        other => other,
                    }
                })();
                match prepared {
                    Ok(permit) => Some(permit),
                    Err(error) => {
                        return Ok(protocol::Outcome {
                            reply: Some(ProtocolMessage::JoinError {
                                crdt: *crdt,
                                room_id: room_id.clone(),
                                code: loro_protocol::protocol::JoinErrorCode::AppError,
                                message: error.message().to_owned(),
                                receiver_version: None,
                                app_code: Some(error.code().as_str().to_owned()),
                            }),
                            broadcast: None,
                            joined: None,
                            left: None,
                            durable_change: false,
                        });
                    }
                }
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };
    let mut outcome = match publication.clone() {
        Some(publication) => protocol::handle(
            &mut store.local_client_with_publication(publication),
            caller,
            message,
            Timestamp::now(),
        ),
        None => protocol::handle(&mut store.local_client(), caller, message, Timestamp::now()),
    };
    if let Some(room) = outcome.joined.clone() {
        if let Some(publication) = publication {
            publications.insert(room.clone(), publication);
        }
        #[cfg(test)]
        JOIN_SNAPSHOT_HOOK.with(|hook| {
            if let Some(hook) = hook.borrow_mut().take() {
                hook();
            }
        });
        let mut frames = Vec::new();
        if let Some(reply) = outcome.reply.take() {
            frames.extend(encode_frames(&reply)?);
        }
        if let Some(catchup) = outcome.broadcast.take() {
            frames.extend(encode_frames(&catchup)?);
        }
        if !state
            .rooms
            .join_with_read(room, who, outgoing.clone(), frames, read_permit)
        {
            tracing::error!(connection = who.0, "sync room registration failed");
            return Err(());
        }
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests;

/// What a connection has sent: how many frames, the kind of the last, when,
/// and whether it said goodbye.
struct Seen {
    frames: u64,
    last: &'static str,
    at: std::time::Instant,
    leave: bool,
    close: bool,
}

impl Default for Seen {
    fn default() -> Self {
        Self {
            frames: 0,
            last: "none",
            at: std::time::Instant::now(),
            leave: false,
            close: false,
        }
    }
}

impl Seen {
    fn note(&mut self, kind: &'static str) {
        self.frames += 1;
        self.last = kind;
        self.at = std::time::Instant::now();
        self.leave |= kind == "leave";
    }
}

/// The kind of a decoded frame, by name and without formatting its payload.
fn frame_kind(message: &ProtocolMessage) -> &'static str {
    match message {
        ProtocolMessage::JoinRequest { .. } => "join",
        ProtocolMessage::Leave { .. } => "leave",
        ProtocolMessage::DocUpdate { .. } => "update",
        _ => "other",
    }
}

fn crdt_of(message: &ProtocolMessage) -> loro_protocol::protocol::CrdtType {
    match message {
        ProtocolMessage::DocUpdate { crdt, .. } => *crdt,
        _ => loro_protocol::protocol::CrdtType::Loro,
    }
}

fn accept_fragment(
    message: ProtocolMessage,
    pending: &mut Option<IncomingFragments>,
) -> Result<Option<ProtocolMessage>, ProtocolMessage> {
    match message {
        ProtocolMessage::DocUpdateFragmentHeader {
            crdt,
            room_id,
            batch_id,
            fragment_count,
            total_size_bytes,
        } => {
            let total = usize::try_from(total_size_bytes).unwrap_or(usize::MAX);
            if fragment_count == 0 || total > MAX_FRAGMENTED_UPDATE_BYTES {
                *pending = None;
                return Err(fragment_error(
                    crdt,
                    room_id,
                    "fragmented update exceeds the store limit",
                ));
            }
            *pending = Some(IncomingFragments {
                crdt,
                room: room_id,
                batch: batch_id,
                count: fragment_count,
                total,
                next: 0,
                bytes: Vec::new(),
            });
            Ok(None)
        }
        ProtocolMessage::DocUpdateFragment {
            crdt,
            room_id,
            batch_id,
            index,
            fragment,
        } => {
            let Some(mut assembling) = pending.take() else {
                return Err(fragment_error(
                    crdt,
                    room_id,
                    "update fragment arrived without its header",
                ));
            };
            if assembling.crdt != crdt
                || assembling.room != room_id
                || assembling.batch != batch_id
                || assembling.next != index
                || index >= assembling.count
                || assembling.bytes.len().saturating_add(fragment.len()) > assembling.total
            {
                return Err(fragment_error(
                    crdt,
                    room_id,
                    "fragmented update was inconsistent or out of order",
                ));
            }
            assembling.bytes.extend_from_slice(&fragment);
            assembling.next += 1;
            if assembling.next == assembling.count {
                if assembling.bytes.len() != assembling.total {
                    return Err(fragment_error(
                        crdt,
                        room_id,
                        "fragmented update did not match its declared size",
                    ));
                }
                Ok(Some(ProtocolMessage::DocUpdate {
                    crdt,
                    room_id,
                    updates: vec![assembling.bytes],
                    batch_id,
                }))
            } else {
                *pending = Some(assembling);
                Ok(None)
            }
        }
        other if pending.is_some() => {
            let (crdt, room_id) = message_identity(&other);
            *pending = None;
            Err(fragment_error(
                crdt,
                room_id,
                "fragmented update was interrupted by another message",
            ))
        }
        other => Ok(Some(other)),
    }
}

fn message_identity(message: &ProtocolMessage) -> (CrdtType, String) {
    match message {
        ProtocolMessage::JoinRequest { crdt, room_id, .. }
        | ProtocolMessage::JoinResponseOk { crdt, room_id, .. }
        | ProtocolMessage::JoinError { crdt, room_id, .. }
        | ProtocolMessage::DocUpdate { crdt, room_id, .. }
        | ProtocolMessage::DocUpdateFragmentHeader { crdt, room_id, .. }
        | ProtocolMessage::DocUpdateFragment { crdt, room_id, .. }
        | ProtocolMessage::RoomError { crdt, room_id, .. }
        | ProtocolMessage::Ack { crdt, room_id, .. }
        | ProtocolMessage::Leave { crdt, room_id } => (*crdt, room_id.clone()),
    }
}

fn fragment_error(crdt: CrdtType, room_id: String, message: &str) -> ProtocolMessage {
    ProtocolMessage::RoomError {
        crdt,
        room_id,
        code: RoomErrorCode::Unknown,
        message: message.to_owned(),
    }
}

pub(crate) fn encode_frames(message: &ProtocolMessage) -> Result<Vec<Vec<u8>>, ()> {
    if let Ok(frame) = encoding::encode(message) {
        return Ok(vec![frame]);
    }
    let ProtocolMessage::DocUpdate {
        crdt,
        room_id,
        updates,
        batch_id,
    } = message
    else {
        return Err(());
    };
    let [update] = updates.as_slice() else {
        return Err(());
    };
    if update.len() > MAX_FRAGMENTED_UPDATE_BYTES {
        return Err(());
    }
    let count = update.len().div_ceil(FRAGMENT_BYTES) as u64;
    let mut frames = Vec::with_capacity(count as usize + 1);
    frames.push(
        encoding::encode(&ProtocolMessage::DocUpdateFragmentHeader {
            crdt: *crdt,
            room_id: room_id.clone(),
            batch_id: *batch_id,
            fragment_count: count,
            total_size_bytes: update.len() as u64,
        })
        .map_err(|_| ())?,
    );
    for (index, fragment) in update.chunks(FRAGMENT_BYTES).enumerate() {
        frames.push(
            encoding::encode(&ProtocolMessage::DocUpdateFragment {
                crdt: *crdt,
                room_id: room_id.clone(),
                batch_id: *batch_id,
                index: index as u64,
                fragment: fragment.to_vec(),
            })
            .map_err(|_| ())?,
        );
    }
    Ok(frames)
}

/// Queue a message for the socket's single writer.
///
/// A message that will not encode is dropped rather than closing the
/// connection: the caller is mid-flow, and the alternative — tearing down a
/// working socket because one reply was oversized — is worse than the reply
/// going missing. Anything load-bearing enough to matter is a `DocUpdate`,
/// which is handled above.
fn send(to: &mpsc::UnboundedSender<QueuedFrame>, message: &ProtocolMessage) -> Result<(), ()> {
    if !matches!(
        message,
        ProtocolMessage::Ack { .. }
            | ProtocolMessage::JoinError { .. }
            | ProtocolMessage::RoomError { .. }
    ) {
        return Err(());
    }
    let Ok(frames) = encode_frames(message) else {
        return Ok(());
    };
    for frame in frames {
        to.send(QueuedFrame::control(frame)).map_err(|_| ())?;
    }
    Ok(())
}
