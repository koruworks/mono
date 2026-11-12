// SPDX-License-Identifier: MPL-2.0

//! Sessions between devices of **different people** ("collaborators").
//!
//! Every other session at this edge is between two devices of the same person,
//! admitted from a pairing. A collaborator session is not: the transport owner
//! authenticates only the remote *endpoint* (QUIC proves the remote holds the
//! key of the endpoint id it reports), and nothing about who that endpoint
//! speaks for. Deciding that is the Store's job, from signed governance; this
//! module never interprets a byte of what the session carries.
//!
//! What it does fix is the shape every later protocol on the channel rides on:
//!
//! - one session is one bounded, ordered, framed byte stream;
//! - a frame is a 4-byte big-endian length and at most [`MAX_FRAME_BYTES`] of
//!   body, checked on both sides of the transport owner, so an oversized frame
//!   from a remote never reaches the Store;
//! - the Store only receives sessions while it has asked to (a
//!   [`CollaboratorListener`] is alive); with none, the transport owner
//!   refuses the protocol before a single byte is read.
//!
//! The port, [`CollaboratorPort`], is what a Store-side caller uses. Its
//! implementation, [`EdgeCollaboratorPort`], works over any [`NetworkEgress`]:
//! the desktop bridge `Link`, or an in-process transport owner.

use std::fmt;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use koru_device::ReplicationEndpointId;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::{
    ByteReceiver, ByteSender, EdgeError, NetworkEgress, NetworkPrincipal, NetworkTarget,
    ProtocolToken, SessionControl, TransportSession,
};

/// The collaborator protocol and its version, exactly as the Iroh ALPN. It is
/// its own number: peer protocol 6 and the Agent wire are not involved.
pub const COLLABORATOR_PROTOCOL: &str = "koru/collab/1";

/// The largest frame body either side may send. Small on purpose: a remote
/// that has authenticated nothing can make the transport owner hold one frame
/// per session, and the session caps multiply this.
pub const MAX_FRAME_BYTES: usize = 64 * 1024;

/// The length prefix of every frame.
pub const FRAME_HEADER_BYTES: usize = 4;

/// An address names at most this many direct socket addresses.
pub const MAX_DIRECT_ADDRESSES: usize = 16;

/// A relay URL longer than this is refused before anything is dialed.
pub const MAX_RELAY_URL_BYTES: usize = 512;

/// How many incoming sessions may wait for the Store-side listener to take
/// them. A session that finds the queue full is reset, never buffered.
pub const INCOMING_QUEUE: usize = 8;

/// How long [`EdgeCollaboratorPort::open`] waits for the transport owner to
/// answer. Longer than the owner's own dial deadline, so the owner normally
/// answers first; a lost answer still ends the wait.
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(30);

/// How long registering or withdrawing waits for the owner's confirmation.
pub const LISTEN_TIMEOUT: Duration = Duration::from_secs(10);

pub fn collaborator_protocol() -> ProtocolToken {
    ProtocolToken::parse(COLLABORATOR_PROTOCOL)
        .expect("the static collaborator protocol is a valid token")
}

/// What the transport owner authenticated about a collaborator: the remote
/// endpoint id QUIC proved, and nothing else. The remote's own claims about
/// itself travel inside the session and are the Store's to verify.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollaboratorPrincipal {
    pub endpoint_id: ReplicationEndpointId,
}

/// Where to reach another person's device: its endpoint id and the routes it
/// published (a relay, direct socket addresses). The routes are only routing
/// data; the session is refused unless the authenticated remote is
/// `endpoint_id`. With no route at all the transport owner looks the id up.
///
/// `Debug` shows the endpoint id prefix and how many routes there are, never
/// the routes: an address locates a person's machine.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollaboratorAddress {
    pub endpoint_id: ReplicationEndpointId,
    #[serde(default)]
    pub relay_url: Option<String>,
    #[serde(default)]
    pub direct_addresses: Vec<SocketAddr>,
}

impl CollaboratorAddress {
    /// An id-only address: the transport owner's address lookup finds it.
    pub fn new(endpoint_id: ReplicationEndpointId) -> Self {
        Self {
            endpoint_id,
            relay_url: None,
            direct_addresses: Vec::new(),
        }
    }

    pub fn has_routes(&self) -> bool {
        self.relay_url.is_some() || !self.direct_addresses.is_empty()
    }

    /// Shape bounds only. Whether the relay URL parses is the transport
    /// owner's question.
    pub fn validate(&self) -> Result<(), CollaboratorError> {
        if self.direct_addresses.len() > MAX_DIRECT_ADDRESSES {
            return Err(CollaboratorError::InvalidAddress);
        }
        if let Some(url) = &self.relay_url {
            if url.is_empty() || url.len() > MAX_RELAY_URL_BYTES || !url.is_ascii() {
                return Err(CollaboratorError::InvalidAddress);
            }
        }
        Ok(())
    }
}

impl fmt::Debug for CollaboratorAddress {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CollaboratorAddress")
            .field("endpoint_id", &self.endpoint_id)
            .field("relay", &self.relay_url.is_some())
            .field("direct_addresses", &self.direct_addresses.len())
            .finish()
    }
}

/// Why a collaborator operation did not happen. Closed tokens only; no remote
/// text is ever carried in one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollaboratorError {
    /// The transport owner is not reachable, refused the request, or is not
    /// accepting collaborator sessions for this Store.
    Unavailable,
    /// One listener is already registered through this port.
    AlreadyListening,
    InvalidAddress,
    /// The session's authenticated remote is not the endpoint that was asked for.
    EndpointMismatch,
    /// The dial or the transport owner's answer did not arrive in time.
    TimedOut,
    FrameTooLarge,
    /// The stream ended inside a frame.
    MalformedFrame,
    Closed,
    Cancelled,
    Reset(u64),
}

impl fmt::Display for CollaboratorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => formatter.write_str("collaborator channel unavailable"),
            Self::AlreadyListening => formatter.write_str("collaborator listener already open"),
            Self::InvalidAddress => formatter.write_str("invalid collaborator address"),
            Self::EndpointMismatch => formatter.write_str("collaborator endpoint mismatch"),
            Self::TimedOut => formatter.write_str("collaborator channel timed out"),
            Self::FrameTooLarge => formatter.write_str("collaborator frame too large"),
            Self::MalformedFrame => formatter.write_str("malformed collaborator frame"),
            Self::Closed => formatter.write_str("collaborator session closed"),
            Self::Cancelled => formatter.write_str("collaborator session cancelled"),
            Self::Reset(code) => write!(formatter, "collaborator session reset ({code})"),
        }
    }
}

impl std::error::Error for CollaboratorError {}

impl From<EdgeError> for CollaboratorError {
    fn from(error: EdgeError) -> Self {
        match error {
            EdgeError::InvalidProtocol => Self::Unavailable,
            EdgeError::Closed => Self::Closed,
            EdgeError::Cancelled => Self::Cancelled,
            EdgeError::Reset(code) => Self::Reset(code),
        }
    }
}

/// One frame on the wire: the 4-byte big-endian length, then the body.
pub fn encode_frame(body: &[u8]) -> Result<Vec<u8>, CollaboratorError> {
    if body.len() > MAX_FRAME_BYTES {
        return Err(CollaboratorError::FrameTooLarge);
    }
    let mut framed = Vec::with_capacity(FRAME_HEADER_BYTES + body.len());
    framed.extend_from_slice(&(body.len() as u32).to_be_bytes());
    framed.extend_from_slice(body);
    Ok(framed)
}

/// Reassembles frames from chunks that may split or join them. It refuses a
/// declared length over [`MAX_FRAME_BYTES`] as soon as the header is
/// complete, so it never holds more than one partial frame plus the chunk it
/// was just given.
#[derive(Debug, Default)]
pub struct FrameDecoder {
    buffer: Vec<u8>,
    offset: usize,
}

impl FrameDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append one chunk. Fails if the frame now at the front declares an
    /// oversized body; the decoder is then unusable.
    pub fn push(&mut self, chunk: &[u8]) -> Result<(), CollaboratorError> {
        if self.offset > 0 && self.offset == self.buffer.len() {
            self.buffer.clear();
            self.offset = 0;
        } else if self.offset > MAX_FRAME_BYTES {
            self.buffer.drain(..self.offset);
            self.offset = 0;
        }
        self.buffer.extend_from_slice(chunk);
        self.check_front()
    }

    fn check_front(&self) -> Result<(), CollaboratorError> {
        match self.declared_len() {
            Some(len) if len > MAX_FRAME_BYTES => Err(CollaboratorError::FrameTooLarge),
            _ => Ok(()),
        }
    }

    fn declared_len(&self) -> Option<usize> {
        let header = self
            .buffer
            .get(self.offset..self.offset + FRAME_HEADER_BYTES)?;
        Some(u32::from_be_bytes(header.try_into().expect("four header bytes")) as usize)
    }

    /// The next complete frame body, if one is buffered.
    pub fn next_frame(&mut self) -> Result<Option<Vec<u8>>, CollaboratorError> {
        let Some(len) = self.declared_len() else {
            return Ok(None);
        };
        if len > MAX_FRAME_BYTES {
            return Err(CollaboratorError::FrameTooLarge);
        }
        let start = self.offset + FRAME_HEADER_BYTES;
        let Some(body) = self.buffer.get(start..start + len) else {
            return Ok(None);
        };
        let body = body.to_vec();
        self.offset = start + len;
        self.check_front()?;
        Ok(Some(body))
    }

    /// True when no partial frame is held.
    pub fn is_empty(&self) -> bool {
        self.offset == self.buffer.len()
    }
}

/// A Store-side collaborator session: framed, bounded, cancellable.
///
/// Dropping it without having both finished sending and read the end of the
/// remote's stream **cancels** the session, which resets the remote side; a
/// graceful end is [`Self::finish`] followed by reading until `Ok(None)`.
pub struct CollaboratorSession {
    remote: ReplicationEndpointId,
    outbound: bool,
    connection_id: u64,
    send: Option<ByteSender>,
    receive: ByteReceiver,
    control: SessionControl,
    decoder: FrameDecoder,
    received_end: bool,
}

impl fmt::Debug for CollaboratorSession {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CollaboratorSession")
            .field("remote", &self.remote)
            .field("outbound", &self.outbound)
            .finish_non_exhaustive()
    }
}

impl CollaboratorSession {
    /// Adopt a transport session that the owner authenticated as a
    /// collaborator on the collaborator protocol. Anything else is reset and
    /// refused: a device or Cloud principal can never become one of these.
    pub fn from_transport(session: TransportSession) -> Result<Self, CollaboratorError> {
        let remote = match &session.principal {
            NetworkPrincipal::Collaborator { collaborator }
                if session.protocol == collaborator_protocol() =>
            {
                collaborator.endpoint_id
            }
            _ => {
                session.reset(1);
                return Err(CollaboratorError::Unavailable);
            }
        };
        let control = session.control();
        let outbound = session.path.outbound;
        let connection_id = session.connection_id;
        let TransportSession { send, receive, .. } = session;
        Ok(Self {
            remote,
            outbound,
            connection_id,
            send: Some(send),
            receive,
            control,
            decoder: FrameDecoder::new(),
            received_end: false,
        })
    }

    /// The remote endpoint the transport owner authenticated. The only fact
    /// about the remote this layer vouches for.
    pub fn remote_endpoint(&self) -> ReplicationEndpointId {
        self.remote
    }

    /// Whether this side opened the session.
    pub fn is_outbound(&self) -> bool {
        self.outbound
    }

    pub fn connection_id(&self) -> u64 {
        self.connection_id
    }

    /// Send one frame. Waits while the transport is full, which is how a slow
    /// remote slows the sender down; nothing is buffered beyond the bound.
    pub async fn send_frame(&self, body: &[u8]) -> Result<(), CollaboratorError> {
        let framed = encode_frame(body)?;
        let Some(send) = &self.send else {
            return Err(CollaboratorError::Closed);
        };
        send.send(framed).await.map_err(Into::into)
    }

    /// The next frame from the remote; `Ok(None)` once it finished sending.
    pub async fn recv_frame(&mut self) -> Result<Option<Vec<u8>>, CollaboratorError> {
        loop {
            if let Some(frame) = self.decoder.next_frame()? {
                return Ok(Some(frame));
            }
            if self.received_end {
                return Ok(None);
            }
            match self.receive.recv().await? {
                Some(chunk) => self.decoder.push(&chunk)?,
                None if self.decoder.is_empty() => {
                    self.received_end = true;
                    return Ok(None);
                }
                None => return Err(CollaboratorError::MalformedFrame),
            }
        }
    }

    /// Finish this side's stream: the remote reads `Ok(None)` after the last
    /// frame already sent.
    pub fn finish(&mut self) {
        self.send = None;
    }

    /// End the session at once; the remote sees it reset.
    pub fn cancel(&self) {
        self.control.cancel();
    }
}

impl Drop for CollaboratorSession {
    fn drop(&mut self) {
        if self.send.is_some() || !self.received_end {
            self.control.cancel();
        }
    }
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The Store's way onto the collaborator channel.
pub trait CollaboratorPort: Send + Sync + 'static {
    /// Ask the transport owner to accept collaborator sessions and deliver
    /// them here. Sessions arrive only while the returned listener is alive;
    /// dropping it withdraws the registration and the owner ends every
    /// collaborator session it carries for this Store.
    fn listen(&self) -> BoxFuture<'_, Result<CollaboratorListener, CollaboratorError>>;

    /// Open a session to another person's device. Requires a live listener:
    /// a Store that is not on the channel cannot dial on it either.
    fn open(
        &self,
        address: CollaboratorAddress,
    ) -> BoxFuture<'_, Result<CollaboratorSession, CollaboratorError>>;
}

/// Incoming sessions while registered. Drop it to withdraw.
pub struct CollaboratorListener {
    incoming: mpsc::Receiver<CollaboratorSession>,
    _registration: Registration,
}

impl fmt::Debug for CollaboratorListener {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("CollaboratorListener").finish()
    }
}

impl CollaboratorListener {
    /// The next incoming session; `None` once the transport is gone.
    pub async fn accept(&mut self) -> Option<CollaboratorSession> {
        self.incoming.recv().await
    }
}

struct Registration {
    shared: Arc<Shared>,
    generation: u64,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut slot = self
            .shared
            .incoming
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if slot.as_ref().is_some_and(|held| held.0 == self.generation) {
            *slot = None;
            drop(slot);
            // The owner takes the withdrawal when it is asked; the future only
            // confirms it, so dropping it here does not undo anything.
            drop(
                self.shared
                    .egress
                    .listen_collaborators(self.shared.owner, false),
            );
        }
    }
}

struct Shared {
    egress: Arc<dyn NetworkEgress>,
    owner: u64,
    incoming: Mutex<Option<(u64, mpsc::Sender<CollaboratorSession>)>>,
    next_generation: AtomicU64,
}

static NEXT_OWNER: AtomicU64 = AtomicU64::new(1);

/// [`CollaboratorPort`] over a [`NetworkEgress`]. Cheap to clone; every clone
/// is the same registration.
#[derive(Clone)]
pub struct EdgeCollaboratorPort {
    shared: Arc<Shared>,
}

impl EdgeCollaboratorPort {
    pub fn new(egress: Arc<dyn NetworkEgress>) -> Self {
        Self {
            shared: Arc::new(Shared {
                egress,
                owner: NEXT_OWNER.fetch_add(1, Ordering::Relaxed),
                incoming: Mutex::new(None),
                next_generation: AtomicU64::new(1),
            }),
        }
    }

    /// Hand one session the transport owner delivered. With no listener, a
    /// full queue, or a session that is not a collaborator session, it is
    /// reset at once: nothing waits on behalf of an unregistered Store.
    pub fn deliver(&self, session: TransportSession) {
        let sender = self
            .shared
            .incoming
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_ref()
            .map(|(_, sender)| sender.clone());
        let Some(sender) = sender else {
            session.reset(1);
            return;
        };
        let Ok(session) = CollaboratorSession::from_transport(session) else {
            return;
        };
        // A refused session is dropped here, which cancels it.
        let _ = sender.try_send(session);
    }

    /// The acceptor a session runtime installs to route collaborator
    /// sessions here.
    pub fn acceptor(&self) -> Arc<dyn Fn(TransportSession) + Send + Sync> {
        let port = self.clone();
        Arc::new(move |session| port.deliver(session))
    }

    fn listening(&self) -> bool {
        self.shared
            .incoming
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some()
    }
}

impl CollaboratorPort for EdgeCollaboratorPort {
    fn listen(&self) -> BoxFuture<'_, Result<CollaboratorListener, CollaboratorError>> {
        Box::pin(async move {
            let (sender, incoming) = mpsc::channel(INCOMING_QUEUE);
            let generation = self.shared.next_generation.fetch_add(1, Ordering::Relaxed);
            {
                let mut slot = self
                    .shared
                    .incoming
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                if slot.is_some() {
                    return Err(CollaboratorError::AlreadyListening);
                }
                // Installed before the owner is asked, so a session that
                // arrives the instant it starts accepting has somewhere to go.
                *slot = Some((generation, sender));
            }
            let registration = Registration {
                shared: Arc::clone(&self.shared),
                generation,
            };
            match tokio::time::timeout(
                LISTEN_TIMEOUT,
                self.shared
                    .egress
                    .listen_collaborators(self.shared.owner, true),
            )
            .await
            {
                Ok(Ok(())) => Ok(CollaboratorListener {
                    incoming,
                    _registration: registration,
                }),
                // The registration's drop clears the slot and withdraws.
                Ok(Err(_)) => Err(CollaboratorError::Unavailable),
                Err(_) => Err(CollaboratorError::TimedOut),
            }
        })
    }

    fn open(
        &self,
        address: CollaboratorAddress,
    ) -> BoxFuture<'_, Result<CollaboratorSession, CollaboratorError>> {
        Box::pin(async move {
            address.validate()?;
            if !self.listening() {
                return Err(CollaboratorError::Unavailable);
            }
            let expected = address.endpoint_id;
            let session = tokio::time::timeout(
                OPEN_TIMEOUT,
                self.shared.egress.open(
                    NetworkTarget::Collaborator { address },
                    collaborator_protocol(),
                ),
            )
            .await
            .map_err(|_| CollaboratorError::TimedOut)?
            .map_err(|error| match error {
                EdgeError::Reset(_) | EdgeError::Closed => CollaboratorError::Unavailable,
                other => other.into(),
            })?;
            let session = CollaboratorSession::from_transport(session)?;
            if session.remote_endpoint() != expected {
                session.cancel();
                return Err(CollaboratorError::EndpointMismatch);
            }
            Ok(session)
        })
    }
}

#[cfg(test)]
mod tests;
