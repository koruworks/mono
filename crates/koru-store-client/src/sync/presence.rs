// SPDX-License-Identifier: MPL-2.0

//! Independent per-window `%EPH` inbox over the existing local connection.
//! No durable acknowledgements, fragmented content or content-session state.
use super::{Connection, Discovery};
use koru_store_core::presence::envelope::{
    JoinAuth, MAX_OBSERVATION_BYTES, OwnChange, OwnRequest, ServerObservation, SourceAllocation,
};
use koru_store_core::presence::{MAX_SOURCES_PER_CONNECTION, Presence, PresenceId};
use koru_store_core::{Code, DocumentId, Error, Result, WorkspaceId};
use loro_protocol::protocol::{
    BatchId, CrdtType, JoinErrorCode, MessageType, Permission, ProtocolMessage, RoomErrorCode,
};
use loro_protocol::{bytes::BytesReader, encoding};
use std::{
    collections::HashMap,
    net::{Shutdown, TcpStream},
    time::Duration,
};
use tungstenite::Message;

#[cfg(test)]
mod tests;

// DocUpdate: magic4 + room-length ULEB2 + room128 + tag1 + count1 +
// update-length ULEB3 + typed observation + batch8. Join allocations are smaller.
// This config is installed before the first WebSocket read. Ordinary content
// connection limits and decoding remain unchanged.
pub const MAX_FRAME_BYTES: usize = MAX_OBSERVATION_BYTES + 4 + 2 + 128 + 1 + 1 + 3 + 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Joined {
        document: DocumentId,
        permission: Permission,
        allocation: SourceAllocation,
        source: PublicationSource,
    },
    Observation {
        document: DocumentId,
        observation: ServerObservation,
    },
    JoinRefused {
        document: DocumentId,
        code: JoinErrorCode,
        app_code: Option<String>,
    },
    /// Not produced by this client any more (a room's error now ends that
    /// room alone, reported as [`Event::JoinRefused`]); kept so consumers
    /// that match it still build.
    RoomProblem {
        document: DocumentId,
        code: RoomErrorCode,
    },
}

/// Sequence is assigned only at publication, after the caller's final
/// captured-privacy/accepted-installation check. No queued packet is relabeled.
enum Publication {
    Selection { privacy: u64, state: Presence },
    Clear { privacy: u64 },
    Retire { privacy: u64 },
}

/// Opaque correlation captured from a successfully validated Join, not read
/// authority. A queued candidate cannot replace this with newer raw IDs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublicationSource {
    connection: PresenceId,
    workspace: WorkspaceId,
    document: DocumentId,
    window: PresenceId,
    owner: PresenceId,
    subscription: PresenceId,
}
pub struct PublicationCandidate {
    source: PublicationSource,
    publication: Publication,
}
impl PublicationSource {
    /// A source no Join allocated, for tests of what a window queues: it
    /// names fresh ids, so no connection holds it and none publishes it.
    #[cfg(feature = "test-support")]
    pub fn fixture(workspace: WorkspaceId, document: DocumentId, window: PresenceId) -> Self {
        Self {
            connection: PresenceId::new_v4(),
            workspace,
            document,
            window,
            owner: PresenceId::new_v4(),
            subscription: PresenceId::new_v4(),
        }
    }
    pub fn selection(self, privacy: u64, state: Presence) -> PublicationCandidate {
        PublicationCandidate {
            source: self,
            publication: Publication::Selection { privacy, state },
        }
    }
    pub fn clear(self, privacy: u64) -> PublicationCandidate {
        PublicationCandidate {
            source: self,
            publication: Publication::Clear { privacy },
        }
    }
    pub fn retire(self, privacy: u64) -> PublicationCandidate {
        PublicationCandidate {
            source: self,
            publication: Publication::Retire { privacy },
        }
    }
}

struct Room {
    workspace: WorkspaceId,
    document: DocumentId,
    /// The first Join of this room on this connection: no older
    /// subscription of it exists, so a room error is this one's.
    first: bool,
    pending: bool,
    cancelled: bool,
    joined: bool,
    allocation: Option<SourceAllocation>,
    writable: bool,
    retired: bool,
    sequence: u64,
    privacy: u64,
}
struct State {
    connection: PresenceId,
    window: PresenceId,
    rooms: HashMap<String, Room>,
    /// Every room this connection has ever asked to join.
    asked: std::collections::HashSet<String>,
    exhausted: bool,
    retired: bool,
}

fn invalid() -> Error {
    Error::new(Code::CorruptState, "invalid presence protocol frame")
}
fn stale() -> Error {
    Error::new(Code::InvalidRequest, "presence source is no longer current")
}
fn room_name(document: DocumentId) -> String {
    format!("document:{}", document.to_storage())
}

impl State {
    fn new(window: PresenceId) -> Result<Self> {
        JoinAuth {
            window,
            views: true,
            canvas: true,
        }
        .encode()
        .map_err(|_| stale())?;
        Ok(Self {
            connection: PresenceId::new_v4(),
            window,
            rooms: HashMap::new(),
            asked: std::collections::HashSet::new(),
            exhausted: false,
            retired: false,
        })
    }
    fn join(&mut self, workspace: WorkspaceId, document: DocumentId) -> Result<ProtocolMessage> {
        if self.retired {
            return Err(stale());
        }
        if workspace.as_uuid().is_nil() || document.as_uuid().is_nil() {
            return Err(stale());
        }
        let room = room_name(document);
        if self.rooms.contains_key(&room) {
            return Err(stale());
        }
        if self.rooms.len() >= MAX_SOURCES_PER_CONNECTION {
            return Err(Error::new(
                Code::PayloadTooLarge,
                "presence room capacity reached",
            ));
        }
        let first = self.asked.insert(room.clone());
        self.rooms.insert(
            room.clone(),
            Room {
                workspace,
                document,
                first,
                pending: true,
                cancelled: false,
                joined: false,
                allocation: None,
                writable: false,
                retired: false,
                sequence: 0,
                privacy: 0,
            },
        );
        Ok(ProtocolMessage::JoinRequest {
            crdt: CrdtType::LoroEphemeralStore,
            room_id: room,
            // This client reads the view payload (W16) and a canvas (W17).
            auth: JoinAuth {
                window: self.window,
                views: true,
                canvas: true,
            }
            .encode()
            .map_err(|_| stale())?,
            version: vec![],
        })
    }
    fn leave(&mut self, document: DocumentId) -> ProtocolMessage {
        let room = room_name(document);
        if let Some(state) = self.rooms.get_mut(&room) {
            if state.pending {
                // Keep this disposition until its reply. Without a request ID,
                // a new same-room Join cannot replace an unanswered old Join.
                state.cancelled = true;
                state.joined = false;
                state.allocation = None;
            } else {
                self.rooms.remove(&room);
            }
        }
        ProtocolMessage::Leave {
            crdt: CrdtType::LoroEphemeralStore,
            room_id: room,
        }
    }
    fn receive(&mut self, message: ProtocolMessage) -> Result<Option<Event>> {
        if self.retired {
            return Err(stale());
        }
        match message {
            ProtocolMessage::JoinResponseOk {
                crdt: CrdtType::LoroEphemeralStore,
                room_id,
                permission,
                version,
                extra,
            } => {
                let room = self.rooms.get_mut(&room_id).ok_or_else(invalid)?;
                if !room.pending || !version.is_empty() {
                    return Err(invalid());
                }
                let allocation = SourceAllocation::decode(extra.as_deref().ok_or_else(invalid)?)
                    .map_err(|_| invalid())?;
                if allocation.metadata.workspace != room.workspace
                    || allocation.metadata.document != room.document
                    || allocation.metadata.window != self.window
                {
                    return Err(invalid());
                }
                if room.cancelled {
                    self.rooms.remove(&room_id);
                    return Ok(None);
                }
                room.pending = false;
                room.joined = true;
                room.writable = permission == Permission::Write;
                room.allocation = Some(allocation.clone());
                let source = PublicationSource {
                    connection: self.connection,
                    workspace: room.workspace,
                    document: room.document,
                    window: self.window,
                    owner: allocation.receive_owner,
                    subscription: allocation.subscription,
                };
                Ok(Some(Event::Joined {
                    document: room.document,
                    permission,
                    allocation,
                    source,
                }))
            }
            ProtocolMessage::JoinError {
                crdt: CrdtType::LoroEphemeralStore,
                room_id,
                code,
                app_code,
                ..
            } => {
                let room = self.rooms.remove(&room_id).ok_or_else(invalid)?;
                if !room.pending {
                    return Err(invalid());
                }
                if room.cancelled {
                    return Ok(None);
                }
                Ok(Some(Event::JoinRefused {
                    document: room.document,
                    code,
                    app_code,
                }))
            }
            ProtocolMessage::DocUpdate {
                crdt: CrdtType::LoroEphemeralStore,
                room_id,
                updates,
                ..
            } => {
                if updates.len() != 1 {
                    return Err(invalid());
                }
                let Some(room) = self.rooms.get(&room_id).filter(|room| room.joined) else {
                    return Ok(None); // old in-flight room data after Leave
                };
                let observation = ServerObservation::decode(&updates[0]).map_err(|_| invalid())?;
                if let ServerObservation::Admitted { metadata, .. } = &observation {
                    if metadata.workspace != room.workspace || metadata.document != room.document {
                        return Err(invalid());
                    }
                }
                Ok(Some(Event::Observation {
                    document: room.document,
                    observation,
                }))
            }
            ProtocolMessage::RoomError {
                crdt: CrdtType::LoroEphemeralStore,
                room_id,
                ..
            } => {
                // One room's end ends that room only: the Store says so when
                // the window no longer reads the document. No subscription ID
                // exists on RoomError, so while a room's Join is unanswered
                // the error may be an older subscription's (queued before
                // the Leave that preceded this Join) and is not taken as this
                // one's. Once joined, frames arrive in the order the Store
                // queued them, so the error is the current subscription's.
                // It is reported as a refused join: the window joins again
                // after its refusal back-off, and nothing else is touched.
                // A room's first Join, unanswered, has no older subscription:
                // the Store answering it with a room error (the reply itself
                // failed its read check, and nothing follows it) is that
                // Join's refusal, also when the window has left it since.
                let Some(room) = self.rooms.get(&room_id) else {
                    return Ok(None);
                };
                let first_unanswered = room.pending && room.first;
                if !(first_unanswered || room.joined) {
                    return Ok(None);
                }
                let Some(room) = self.rooms.remove(&room_id) else {
                    return Ok(None);
                };
                if room.cancelled {
                    return Ok(None);
                }
                Ok(Some(Event::JoinRefused {
                    document: room.document,
                    code: JoinErrorCode::Unknown,
                    app_code: None,
                }))
            }
            _ => Err(invalid()),
        }
    }
    fn retire_connection(&mut self) {
        self.rooms.clear();
        self.retired = true;
    }
    fn publication_with(
        &mut self,
        candidate: PublicationCandidate,
        mut still_current: impl FnMut() -> bool,
        emit: impl FnOnce(Vec<u8>) -> Result<()>,
    ) -> Result<ProtocolMessage> {
        let PublicationCandidate {
            source,
            publication,
        } = candidate;
        if source.connection != self.connection || source.window != self.window {
            return Err(stale());
        }
        let document = source.document;
        let room = self.rooms.get_mut(&room_name(document)).ok_or_else(stale)?;
        if !room.joined || room.pending || room.cancelled || !room.writable || room.retired {
            return Err(stale());
        }
        let allocation = room.allocation.as_ref().ok_or_else(stale)?;
        if source.workspace != room.workspace
            || source.document != room.document
            || source.owner != allocation.receive_owner
            || source.subscription != allocation.subscription
        {
            return Err(stale());
        }
        let subscription = source.subscription;
        let privacy = match &publication {
            Publication::Selection { privacy, .. }
            | Publication::Clear { privacy }
            | Publication::Retire { privacy } => *privacy,
        };
        let clear = matches!(publication, Publication::Clear { .. });
        if privacy == u64::MAX || room.sequence >= u64::MAX - 1 {
            self.exhausted = true;
            return Err(stale());
        }
        if (clear && privacy <= room.privacy) || (!clear && privacy != room.privacy) {
            return Err(stale());
        }
        // Executed at actual publication, not when the worker command is queued.
        // The closure must recheck BOTH captured privacy and replica lease.
        if !still_current() {
            return Err(stale());
        }
        let sequence = room.sequence + 1;
        let retire = matches!(publication, Publication::Retire { .. });
        let change = match publication {
            Publication::Selection { privacy, state } => OwnChange::Update {
                sequence,
                privacy,
                state,
            },
            Publication::Clear { privacy } => OwnChange::Clear { sequence, privacy },
            Publication::Retire { privacy } => OwnChange::Retire { sequence, privacy },
        };
        let bytes = OwnRequest {
            subscription,
            change,
        }
        .encode()
        .map_err(|_| stale())?;
        let message = ProtocolMessage::DocUpdate {
            crdt: CrdtType::LoroEphemeralStore,
            room_id: room_name(document),
            updates: vec![bytes],
            batch_id: BatchId([0; 8]),
        };
        let frame = encoding::encode(&message).map_err(|_| invalid())?;
        // No command queue intervenes between this final check and emission.
        // Failed checks consume neither sequence nor a Clear generation.
        if !still_current() {
            return Err(stale());
        }
        emit(frame)?;
        room.sequence = sequence;
        room.privacy = privacy;
        room.retired = retire;
        Ok(message)
    }

    #[cfg(test)]
    fn publication(
        &mut self,
        document: DocumentId,
        publication: Publication,
        still_current: impl FnMut() -> bool,
    ) -> Result<ProtocolMessage> {
        let source = self.source(document).ok_or_else(stale)?;
        self.publication_with(
            PublicationCandidate {
                source,
                publication,
            },
            still_current,
            |_| Ok(()),
        )
    }

    #[cfg(test)]
    fn source(&self, document: DocumentId) -> Option<PublicationSource> {
        let room = self.rooms.get(&room_name(document))?;
        let allocation = room.allocation.as_ref()?;
        Some(PublicationSource {
            connection: self.connection,
            workspace: room.workspace,
            document: room.document,
            window: self.window,
            owner: allocation.receive_owner,
            subscription: allocation.subscription,
        })
    }
}

/// Preflight the pinned decoder's speculative DocUpdate Vec::with_capacity.
/// A short hostile count cannot allocate before the exact-one-update check.
fn decode(bytes: &[u8]) -> Result<ProtocolMessage> {
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(invalid());
    }
    let mut read = BytesReader::new(bytes);
    if read.read_bytes(4).map_err(|_| invalid())? != CrdtType::LoroEphemeralStore.magic_bytes() {
        return Err(invalid());
    }
    if read.read_var_bytes().map_err(|_| invalid())?.len() > 128 {
        return Err(invalid());
    }
    match read.read_byte().map_err(|_| invalid())? {
        tag if tag == MessageType::DocUpdate as u8 => {
            if read.read_uleb128().map_err(|_| invalid())? != 1 {
                return Err(invalid());
            }
        }
        tag if [
            MessageType::JoinResponseOk as u8,
            MessageType::JoinError as u8,
            MessageType::RoomError as u8,
        ]
        .contains(&tag) => {}
        _ => return Err(invalid()),
    }
    let message = encoding::decode(bytes).map_err(|_| invalid())?;
    if encoding::encode(&message).map_err(|_| invalid())? != bytes {
        return Err(invalid());
    }
    Ok(message)
}

pub struct PresenceConnection {
    inner: Connection,
    state: State,
}

impl PresenceConnection {
    pub fn open(discovery: &Discovery, window: PresenceId) -> Result<Self> {
        Self::open_cancellable(
            discovery,
            window,
            Duration::from_secs(5),
            || false,
            |_| true,
        )
    }
    /// Presence-only finite establishment. Discovery names the existing plain
    /// loopback endpoint; this does not alter the ordinary content connection.
    /// The abort clone is handed off before the WebSocket upgrade begins.
    pub fn open_cancellable(
        discovery: &Discovery,
        window: PresenceId,
        timeout: Duration,
        cancelled: impl Fn() -> bool,
        mut register_abort: impl FnMut(TcpStream) -> bool,
    ) -> Result<Self> {
        use std::net::{Ipv4Addr, SocketAddr};
        use std::time::Instant;
        use tungstenite::{HandshakeError, client::IntoClientRequest};

        let state = State::new(window)?;
        let deadline = Instant::now().checked_add(timeout).ok_or_else(stale)?;
        if cancelled() || timeout.is_zero() {
            return Err(stale());
        }
        let stream = TcpStream::connect_timeout(
            &SocketAddr::from((Ipv4Addr::LOCALHOST, discovery.port)),
            timeout,
        )
        .map_err(|_| Error::new(Code::StorageFailed, "presence connect failed"))?;
        if cancelled() || !register_abort(stream.try_clone().map_err(|_| invalid())?) {
            return Err(stale());
        }
        if cancelled() || Instant::now() >= deadline {
            return Err(stale());
        }
        stream.set_nonblocking(true).map_err(|_| invalid())?;
        let mut request = discovery
            .sync_url()
            .into_client_request()
            .map_err(|_| invalid())?;
        request.headers_mut().insert(
            "authorization",
            format!("Bearer {}", discovery.token).parse().map_err(|_| {
                Error::new(Code::Unauthenticated, "the token is not a header value")
            })?,
        );
        let config = tungstenite::protocol::WebSocketConfig::default()
            .max_message_size(Some(MAX_FRAME_BYTES))
            .max_frame_size(Some(MAX_FRAME_BYTES));
        if cancelled() || Instant::now() >= deadline {
            return Err(stale());
        }
        let mut result = tungstenite::client::client_with_config(
            request,
            tungstenite::stream::MaybeTlsStream::Plain(stream),
            Some(config),
        );
        let socket = loop {
            if cancelled() || Instant::now() >= deadline {
                return Err(Error::new(
                    Code::StorageFailed,
                    "presence upgrade cancelled or timed out",
                ));
            }
            match result {
                Ok((socket, _)) => break socket,
                Err(HandshakeError::Failure(_)) => {
                    return Err(Error::new(Code::StorageFailed, "presence upgrade failed"));
                }
                Err(HandshakeError::Interrupted(handshake)) => {
                    std::thread::sleep(
                        Duration::from_millis(10)
                            .min(deadline.saturating_duration_since(Instant::now())),
                    );
                    result = handshake.handshake();
                }
            }
        };
        if let tungstenite::stream::MaybeTlsStream::Plain(stream) = socket.get_ref() {
            stream.set_nonblocking(false).map_err(|_| invalid())?;
            // A nonreading peer must not indefinitely block heartbeat/expiry
            // or a privacy Clear. Any ambiguous write retires the whole owner
            // in the worker; candidates are never retried on this socket.
            stream
                .set_write_timeout(Some(Duration::from_secs(5)))
                .map_err(|_| invalid())?;
        }
        let inner = Connection {
            socket,
            next_batch: 1,
            fragments: None,
        };
        if cancelled() || Instant::now() >= deadline {
            return Err(stale());
        }
        Ok(Self { inner, state })
    }
    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) -> Result<()> {
        self.inner.set_read_timeout(timeout)
    }
    pub fn abort_handle(&self) -> Option<TcpStream> {
        self.inner.abort_handle()
    }
    pub fn join(&mut self, workspace: WorkspaceId, document: DocumentId) -> Result<()> {
        let message = self.state.join(workspace, document)?;
        self.send(message)
    }
    pub fn leave(&mut self, document: DocumentId) -> Result<()> {
        if self.state.retired {
            return Err(stale());
        }
        let message = self.state.leave(document);
        self.send(message)
    }
    pub fn publish_if_current(
        &mut self,
        candidate: PublicationCandidate,
        still_current: impl FnMut() -> bool,
    ) -> Result<()> {
        let mut attempted_send = false;
        let inner = &mut self.inner;
        let result = self
            .state
            .publication_with(candidate, still_current, |frame| {
                attempted_send = true;
                inner.send_frame(frame)
            });
        if result.is_err() && (attempted_send || self.state.exhausted) {
            self.invalidate();
        }
        result.map(|_| ())
    }
    pub fn next_event(&mut self) -> Result<Option<Event>> {
        if self.state.retired {
            return Err(stale());
        }
        let result = self.read_event();
        if result.is_err() || matches!(&result, Ok(Some(Event::RoomProblem { .. }))) {
            self.invalidate();
        }
        result
    }
    fn read_event(&mut self) -> Result<Option<Event>> {
        loop {
            let message = match self.inner.socket.read() {
                Ok(message) => message,
                Err(tungstenite::Error::Io(error))
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(None);
                }
                Err(_) => return Err(Error::new(Code::StorageFailed, "presence connection ended")),
            };
            match message {
                Message::Binary(bytes) => {
                    if let Some(event) = self.state.receive(decode(&bytes)?)? {
                        return Ok(Some(event));
                    }
                }
                Message::Close(_) => {
                    return Err(Error::new(
                        Code::StorageFailed,
                        "presence connection closed",
                    ));
                }
                _ => {}
            }
        }
    }
    fn send(&mut self, message: ProtocolMessage) -> Result<()> {
        let result = self.inner.send(message);
        if result.is_err() {
            self.invalidate();
        }
        result
    }
    fn invalidate(&mut self) {
        self.state.retire_connection();
        if let Some(handle) = self.inner.abort_handle() {
            let _ = handle.shutdown(Shutdown::Both);
        }
    }
    pub fn close(&mut self, budget: Duration) -> bool {
        self.state.retire_connection();
        self.inner.close(budget)
    }
}
