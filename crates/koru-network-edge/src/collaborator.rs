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
//! - a frame is a 4-byte big-endian length and 1 to [`MAX_FRAME_BYTES`] bytes
//!   of body, checked on both sides of the transport owner, so an oversized or
//!   empty frame from a remote never reaches the Store;
//! - the Store only receives sessions while it has asked to (a
//!   [`CollaboratorListener`] is alive); with none, the transport owner
//!   refuses the protocol before a single byte is read;
//! - an incoming session the Store has not **admitted**
//!   ([`CollaboratorSession::admit`]) within the transport owner's deadline is
//!   reset. Admitting is the Store's decision, taken once it has authenticated
//!   the other side by governance; the transport owner only keeps the clock.
//!
//! The port, [`CollaboratorPort`], is what a Store-side caller uses. Its
//! implementation, [`EdgeCollaboratorPort`], works over any [`NetworkEgress`]:
//! the desktop bridge `Link`, or an in-process transport owner.
//!
//! The channel has one registration. Where more than one consumer on a
//! device needs it (the Store's sessions and auth's membership session), a
//! [`Router`] holds it and gives each consumer a port, choosing each incoming
//! session's consumer by its first frame.

use std::fmt;
use std::future::Future;
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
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

/// The header value that, from the Store towards its transport owner only,
/// means "admitted" instead of a frame length. It never reaches the network:
/// the owner takes it out of the outgoing stream, and the same value arriving
/// from a remote is an oversized frame like any other.
pub const ADMIT_MARKER: u32 = u32::MAX;

/// Like [`ADMIT_MARKER`], towards the transport owner only: the Store has
/// taken the session from its listener. The owner's admission clock starts
/// here, so time the session spent waiting for the Store is not counted
/// against the remote.
pub const TAKEN_MARKER: u32 = u32::MAX - 1;

/// An address names at most this many direct socket addresses.
pub const MAX_DIRECT_ADDRESSES: usize = 16;

/// The most endpoint ids the Store may name as known collaborators
/// ([`CollaboratorPort::set_known_endpoints`]).
pub const MAX_KNOWN_ENDPOINTS: usize = 256;

/// A relay URL longer than this is refused before anything is dialed.
pub const MAX_RELAY_URL_BYTES: usize = 512;

/// How many incoming sessions may wait for the Store-side listener to take
/// them. A session that finds the queue full is reset, never buffered.
pub const INCOMING_QUEUE: usize = 8;

/// The transport owner's whole budget for one open: every dial attempt and
/// the stream handshake together. An open still running at this deadline is
/// abandoned by the owner itself.
pub const OPEN_DEADLINE: Duration = Duration::from_secs(25);

/// How long [`EdgeCollaboratorPort::open`] waits for the transport owner to
/// answer: a little longer than [`OPEN_DEADLINE`], so the owner always answers
/// first; a lost answer still ends the wait, and the abandoned open is
/// cancelled at the owner.
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(30);

/// How long registering waits for the owner's confirmation.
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

    /// The rules an address must meet before anything is dialed, applied by
    /// the Store and again by the transport owner:
    ///
    /// - at most [`MAX_DIRECT_ADDRESSES`] direct addresses, none unspecified
    ///   (or in `0.0.0.0/8`), multicast, the IPv4 broadcast address, an
    ///   IPv4-compatible IPv6 address (`::a.b.c.d`, deprecated), or port 0.
    ///   Every check is made on the canonical address, so the IPv4-mapped
    ///   spellings (`::ffff:a.b.c.d`) are judged as the IPv4 address they
    ///   are. Loopback is allowed here: two roots on one machine need it, and
    ///   the transport owner decides whether its build allows it
    ///   ([`is_loopback`]);
    /// - a relay URL of at most [`MAX_RELAY_URL_BYTES`] printable ASCII, with
    ///   a scheme and **no user information** (`user:secret@`).
    ///
    /// Whether the relay is one this device uses is the transport owner's
    /// rule: it drops any relay outside its own configured relay map.
    pub fn validate(&self) -> Result<(), CollaboratorError> {
        if self.direct_addresses.len() > MAX_DIRECT_ADDRESSES {
            return Err(CollaboratorError::InvalidAddress);
        }
        if !self.direct_addresses.iter().all(direct_address_allowed) {
            return Err(CollaboratorError::InvalidAddress);
        }
        if let Some(url) = &self.relay_url {
            if !relay_url_allowed(url) {
                return Err(CollaboratorError::InvalidAddress);
            }
        }
        Ok(())
    }
}

fn direct_address_allowed(address: &SocketAddr) -> bool {
    if address.port() == 0 {
        return false;
    }
    match address.ip().to_canonical() {
        IpAddr::V4(ip) => {
            !(ip.is_unspecified() || ip.octets()[0] == 0 || ip.is_multicast() || ip.is_broadcast())
        }
        IpAddr::V6(ip) => !(ip.is_unspecified() || ip.is_multicast() || ipv4_compatible(ip)),
    }
}

/// `::a.b.c.d`, the deprecated IPv4-compatible form (`::` and `::1` are not
/// in it).
fn ipv4_compatible(ip: Ipv6Addr) -> bool {
    ip.segments()[..6] == [0; 6] && !ip.is_unspecified() && !ip.is_loopback()
}

/// Whether a direct address is this machine, in any spelling: `127.0.0.0/8`,
/// `::1`, and their IPv4-mapped forms.
pub fn is_loopback(address: &SocketAddr) -> bool {
    address.ip().to_canonical().is_loopback()
}

fn relay_url_allowed(url: &str) -> bool {
    if url.is_empty()
        || url.len() > MAX_RELAY_URL_BYTES
        || !url.bytes().all(|byte| byte.is_ascii_graphic())
    {
        return false;
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if scheme.is_empty() || !scheme.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !authority.is_empty() && !authority.contains('@')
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
    /// The registration this listener stood for is gone: the transport owner
    /// was cleared, or the bridge link was lost or replaced. Drop the
    /// listener and register again.
    RegistrationLost,
    InvalidAddress,
    /// The session's authenticated remote is not the endpoint that was asked for.
    EndpointMismatch,
    /// The dial or the transport owner's answer did not arrive in time.
    TimedOut,
    FrameTooLarge,
    /// An empty frame, or a stream that ended inside a frame.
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
            Self::RegistrationLost => formatter.write_str("collaborator registration lost"),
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

/// One frame on the wire: the 4-byte big-endian length, then the body. The
/// body is 1 to [`MAX_FRAME_BYTES`] bytes: an empty frame carries nothing a
/// protocol needs and would let a remote keep a session alive for free.
pub fn encode_frame(body: &[u8]) -> Result<Vec<u8>, CollaboratorError> {
    if body.is_empty() {
        return Err(CollaboratorError::MalformedFrame);
    }
    if body.len() > MAX_FRAME_BYTES {
        return Err(CollaboratorError::FrameTooLarge);
    }
    let mut framed = Vec::with_capacity(FRAME_HEADER_BYTES + body.len());
    framed.extend_from_slice(&(body.len() as u32).to_be_bytes());
    framed.extend_from_slice(body);
    Ok(framed)
}

/// What a decoder found at the front of the stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Frame(Vec<u8>),
    /// The Store admitted the session ([`ADMIT_MARKER`]); only a decoder made
    /// with [`FrameDecoder::with_admit_marker`] reports it.
    Admit,
    /// The Store took the session from its listener ([`TAKEN_MARKER`]); only a
    /// decoder made with [`FrameDecoder::with_admit_marker`] reports it.
    Taken,
}

/// Reassembles frames from chunks that may split or join them. It refuses a
/// declared length of 0 or over [`MAX_FRAME_BYTES`] as soon as the header is
/// complete, so it never holds more than one partial frame plus the chunk it
/// was just given.
#[derive(Debug, Default)]
pub struct FrameDecoder {
    buffer: Vec<u8>,
    offset: usize,
    markers: bool,
}

impl FrameDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// The transport owner's decoder for what the Store sends: it also
    /// recognises [`ADMIT_MARKER`] and [`TAKEN_MARKER`].
    pub fn with_admit_marker() -> Self {
        Self {
            markers: true,
            ..Self::default()
        }
    }

    /// Append one chunk. Fails if the frame now at the front declares an
    /// invalid length; the decoder is then unusable.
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
            Some(header) if self.markers && (header == ADMIT_MARKER || header == TAKEN_MARKER) => {
                Ok(())
            }
            Some(0) => Err(CollaboratorError::MalformedFrame),
            Some(len) if len as usize > MAX_FRAME_BYTES => Err(CollaboratorError::FrameTooLarge),
            _ => Ok(()),
        }
    }

    fn declared_len(&self) -> Option<u32> {
        let header = self
            .buffer
            .get(self.offset..self.offset + FRAME_HEADER_BYTES)?;
        Some(u32::from_be_bytes(
            header.try_into().expect("four header bytes"),
        ))
    }

    /// The next complete item, if one is buffered.
    pub fn next_item(&mut self) -> Result<Option<Item>, CollaboratorError> {
        let Some(header) = self.declared_len() else {
            return Ok(None);
        };
        if self.markers && (header == ADMIT_MARKER || header == TAKEN_MARKER) {
            self.offset += FRAME_HEADER_BYTES;
            self.check_front()?;
            return Ok(Some(if header == ADMIT_MARKER {
                Item::Admit
            } else {
                Item::Taken
            }));
        }
        self.check_front()?;
        let len = header as usize;
        let start = self.offset + FRAME_HEADER_BYTES;
        let Some(body) = self.buffer.get(start..start + len) else {
            return Ok(None);
        };
        let body = body.to_vec();
        self.offset = start + len;
        self.check_front()?;
        Ok(Some(Item::Frame(body)))
    }

    /// The next complete frame body, if one is buffered. A decoder that
    /// recognises markers skips them here.
    pub fn next_frame(&mut self) -> Result<Option<Vec<u8>>, CollaboratorError> {
        loop {
            match self.next_item()? {
                Some(Item::Frame(body)) => return Ok(Some(body)),
                Some(Item::Admit | Item::Taken) => continue,
                None => return Ok(None),
            }
        }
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
///
/// **A reader that pauses too long loses the session, end to end.** Every
/// hop is bounded and none buffers on the remote's behalf, so when this side
/// stops reading, the remote's transport owner stops being able to write;
/// after its write deadline (30 s by default) it cuts the session. The same
/// holds the other way round. A protocol on top must not hold a session
/// unread for longer than that — process a large frame elsewhere, or finish
/// and reopen — and must send something at least every idle deadline
/// (120 s) to keep a quiet session alive.
pub struct CollaboratorSession {
    remote: ReplicationEndpointId,
    outbound: bool,
    connection_id: u64,
    send: Arc<Mutex<Option<ByteSender>>>,
    receive: ByteReceiver,
    control: SessionControl,
    decoder: FrameDecoder,
    received_end: bool,
    /// A frame already read and put back ([`Self::unread`]): the next
    /// [`Self::recv_frame`] returns it before anything else.
    unread: Option<Vec<u8>>,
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
    /// Original transport's shared cancellation/reset state. Keeping this
    /// handle does not retain or authorize the stream; final effects recheck
    /// it alongside their independently verified current member scope.
    pub fn control(&self) -> SessionControl {
        self.control.clone()
    }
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
            send: Arc::new(Mutex::new(Some(send))),
            receive,
            control,
            decoder: FrameDecoder::new(),
            received_end: false,
            unread: None,
        })
    }

    /// Put `frame` back as the next frame [`Self::recv_frame`] returns: a
    /// [`Router`] reads a session's first frame to choose its consumer, and
    /// the consumer reads it again as if nobody had.
    pub(crate) fn unread(&mut self, frame: Vec<u8>) {
        self.unread = Some(frame);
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

    fn sender(&self) -> Result<ByteSender, CollaboratorError> {
        self.send
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or(CollaboratorError::Closed)
    }

    /// Send one frame of 1 to [`MAX_FRAME_BYTES`] bytes. Waits while the
    /// transport is full, which is how a slow remote slows the sender down;
    /// nothing is buffered beyond the bound.
    pub async fn send_frame(&self, body: &[u8]) -> Result<(), CollaboratorError> {
        let framed = encode_frame(body)?;
        self.sender()?.send(framed).await.map_err(Into::into)
    }

    /// Preencode one bounded frame and reserve its existing queue slot, with
    /// no authority guards held. After a fresh authority check the caller
    /// publishes synchronously: queue publication is the linearization point.
    /// Published frames cannot be retracted; each later frame needs a new check.
    pub async fn reserve_frame(&self, body: &[u8]) -> Result<FramePublication, CollaboratorError> {
        self.frame_sender().reserve_frame(body).await
    }

    /// A handle that reserves frames on this session, for a session read and
    /// written at once (one task waits in [`Self::recv_frame`], which needs
    /// the session itself, while another sends). It holds no sender of its
    /// own: once the session is finished, cancelled or dropped, it reserves
    /// nothing.
    pub fn frame_sender(&self) -> CollaboratorSender {
        CollaboratorSender {
            send: self.send.clone(),
        }
    }

    /// Tell the transport owner the Store has authenticated the other side
    /// (by governance) and keeps this session. An incoming session that is
    /// not admitted within the owner's deadline is reset; an admitted one is
    /// held to the idle rule only. Nothing of this reaches the remote.
    ///
    /// **The marker travels in-band, behind whatever this session already
    /// sent**, because it rides the same ordered stream to the transport
    /// owner. Call it before writing anything the remote may read slowly —
    /// typically right after the claim checks out and before the first
    /// response — or a remote that reads slowly can hold it back past the
    /// deadline. It fails once [`Self::finish`] or [`Self::cancel`] was called.
    pub async fn admit(&self) -> Result<(), CollaboratorError> {
        self.sender()?
            .send(ADMIT_MARKER.to_be_bytes().to_vec())
            .await
            .map_err(Into::into)
    }

    /// Tell the transport owner the Store has taken this session to handle
    /// it: the admission deadline runs from here, and until then the owner
    /// only bounds how long it may wait untaken (resetting it without
    /// holding anything against the remote). [`CollaboratorListener::accept`]
    /// does this itself; a Store handed sessions some other way calls it when
    /// it starts on one. Nothing of this reaches the remote.
    pub async fn mark_taken(&self) -> Result<(), CollaboratorError> {
        self.sender()?
            .send(TAKEN_MARKER.to_be_bytes().to_vec())
            .await
            .map_err(Into::into)
    }

    /// The next frame from the remote; `Ok(None)` once it finished sending.
    /// Cancel-safe: partial bytes are kept in this session decoder, and the
    /// only await is the cancel-safe byte-channel receive.
    pub async fn recv_frame(&mut self) -> Result<Option<Vec<u8>>, CollaboratorError> {
        if let Some(frame) = self.unread.take() {
            return Ok(Some(frame));
        }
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
    ///
    /// **A clean local end is not proof of delivery.** Once both sides have
    /// finished, this side reads `Ok(None)` while the transport owner is
    /// still waiting (bounded) for the remote to acknowledge the last bytes;
    /// if the remote never does, or refuses them, nothing more reaches this
    /// side, because its receiving half has already ended. A protocol that
    /// needs to know the remote received something must have the remote say
    /// so in a frame before it finishes.
    pub fn finish(&self) {
        *self.send.lock().unwrap_or_else(|error| error.into_inner()) = None;
    }

    /// End the session now: the transport owner resets both directions and
    /// the remote reads an error. Further sends fail.
    pub fn cancel(&self) {
        self.control.cancel();
        // Our sender is the transport's last one (unless a send is in flight
        // on another task); dropping it is what wakes the pump to see the
        // cancellation rather than wait for a frame that never comes.
        *self.send.lock().unwrap_or_else(|error| error.into_inner()) = None;
    }
}

/// Reserves frames on one session while its reading half is elsewhere
/// ([`CollaboratorSession::frame_sender`]).
#[derive(Clone)]
pub struct CollaboratorSender {
    send: Arc<Mutex<Option<ByteSender>>>,
}

impl CollaboratorSender {
    /// [`CollaboratorSession::reserve_frame`], on the session this came from.
    pub async fn reserve_frame(&self, body: &[u8]) -> Result<FramePublication, CollaboratorError> {
        let framed = encode_frame(body)?;
        let sender = self
            .send
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
            .ok_or(CollaboratorError::Closed)?;
        let publication = sender.reserve_publication().await?;
        Ok(FramePublication {
            slot: self.send.clone(),
            publication,
            framed,
        })
    }
}

/// A single-use reserved frame. No network wait occurs in `publish`.
pub struct FramePublication {
    slot: Arc<Mutex<Option<ByteSender>>>,
    publication: crate::BytePublication,
    framed: Vec<u8>,
}
impl FramePublication {
    pub fn publish(self) -> Result<(), CollaboratorError> {
        let slot = self.slot.lock().map_err(|_| CollaboratorError::Closed)?;
        if slot.is_none() {
            return Err(CollaboratorError::Closed);
        }
        self.publication.publish(self.framed).map_err(Into::into)
    }
}

impl Drop for CollaboratorSession {
    fn drop(&mut self) {
        let mut slot = self.send.lock().unwrap_or_else(|error| error.into_inner());
        if slot.is_some() || !self.received_end {
            // Cancel before the sender goes, as `cancel` does: the pump must
            // see a reset, never a clean end it was not given.
            self.control.cancel();
        }
        // A `CollaboratorSender` that outlives the session reserves nothing.
        *slot = None;
    }
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The Store's way onto the collaborator channel.
pub trait CollaboratorPort: Send + Sync + 'static {
    fn local_address(&self) -> BoxFuture<'_, Result<CollaboratorAddress, CollaboratorError>> {
        Box::pin(std::future::ready(Err(CollaboratorError::Unavailable)))
    }
    /// Ask the transport owner to accept collaborator sessions and deliver
    /// them here. Sessions arrive only while the returned listener is alive;
    /// dropping it withdraws the registration and the owner ends every
    /// collaborator session it carries for this Store. If the registration is
    /// lost on the owner's side, [`CollaboratorListener::accept`] says so.
    fn listen(&self) -> BoxFuture<'_, Result<CollaboratorListener, CollaboratorError>>;

    /// Open a session to another person's device. Requires a live listener:
    /// a Store that is not on the channel cannot dial on it either.
    fn open(
        &self,
        address: CollaboratorAddress,
    ) -> BoxFuture<'_, Result<CollaboratorSession, CollaboratorError>>;

    /// Name the endpoints the Store already knows (members' devices, from
    /// governance), replacing the previous set; at most
    /// [`MAX_KNOWN_ENDPOINTS`]. Their sessions take a slot from a pool of
    /// their own, which strangers can neither fill nor evict from. The set is
    /// kept and sent again whenever a listener registers; it is cleared on
    /// the transport owner's side whenever the registration ends.
    fn set_known_endpoints(
        &self,
        endpoints: Vec<ReplicationEndpointId>,
    ) -> Result<(), CollaboratorError>;
}

/// Incoming sessions while registered. Drop it to withdraw.
pub struct CollaboratorListener {
    incoming: mpsc::Receiver<CollaboratorSession>,
    ended: BoxFuture<'static, ()>,
    lost: bool,
    /// Whether `accept` marks a session taken. Off only for the listener a
    /// [`Router`] holds on the channel: it reads a session's first frame
    /// before any consumer takes it, and the consumer's listener marks it.
    marks_taken: bool,
    /// What withdraws the registration when the listener is dropped.
    _registration: Box<dyn Send + Sync>,
}

impl fmt::Debug for CollaboratorListener {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CollaboratorListener")
            .field("lost", &self.lost)
            .finish()
    }
}

impl CollaboratorListener {
    /// The next incoming session, or [`CollaboratorError::RegistrationLost`]
    /// once the registration is gone for any reason other than this listener
    /// being dropped. After that, drop the listener and call `listen` again.
    pub async fn accept(&mut self) -> Result<CollaboratorSession, CollaboratorError> {
        if self.lost {
            return Err(CollaboratorError::RegistrationLost);
        }
        let session = tokio::select! {
            biased;
            session = self.incoming.recv() => session.ok_or(CollaboratorError::RegistrationLost)?,
            () = &mut self.ended => {
                self.lost = true;
                return Err(CollaboratorError::RegistrationLost);
            }
        };
        // The admission clock starts now, not when the session was queued. A
        // session that cannot be marked has already ended; its next read says
        // so.
        if self.marks_taken {
            let _ = session.mark_taken().await;
        }
        Ok(session)
    }

    /// A listener fed by a [`Router`] for one of its consumers.
    pub(crate) fn routed(
        incoming: mpsc::Receiver<CollaboratorSession>,
        ended: BoxFuture<'static, ()>,
        registration: Box<dyn Send + Sync>,
    ) -> Self {
        Self {
            incoming,
            ended,
            lost: false,
            marks_taken: true,
            _registration: registration,
        }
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
    /// The known set, and the sequence of its last sending.
    known: Mutex<(u64, Vec<ReplicationEndpointId>)>,
}

impl Shared {
    /// Send the known set under a new sequence, so a stale one never
    /// overwrites it at the transport owner.
    fn send_known(&self) {
        let (sequence, endpoints) = {
            let mut known = self.known.lock().unwrap_or_else(|error| error.into_inner());
            known.0 += 1;
            (known.0, known.1.clone())
        };
        self.egress
            .set_known_collaborators(self.owner, sequence, endpoints);
    }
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
                known: Mutex::new((0, Vec::new())),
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

    /// Register with the transport owner. `marks_taken` off is the
    /// [`Router`]'s listener, which reads each session's first frame before
    /// a consumer takes it.
    pub(crate) async fn listen_marking(
        &self,
        marks_taken: bool,
    ) -> Result<CollaboratorListener, CollaboratorError> {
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
            Ok(Ok(token)) => {
                // A registration starts with no known set at the owner.
                self.shared.send_known();
                Ok(CollaboratorListener {
                    incoming,
                    ended: self
                        .shared
                        .egress
                        .collaborator_registration_ended(self.shared.owner, token),
                    lost: false,
                    marks_taken,
                    _registration: Box::new(registration),
                })
            }
            // The registration's drop clears the slot and withdraws.
            Ok(Err(_)) => Err(CollaboratorError::Unavailable),
            Err(_) => Err(CollaboratorError::TimedOut),
        }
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
    fn local_address(&self) -> BoxFuture<'_, Result<CollaboratorAddress, CollaboratorError>> {
        Box::pin(async move {
            let address = tokio::time::timeout(
                LISTEN_TIMEOUT,
                self.shared.egress.collaborator_local_address(),
            )
            .await
            .map_err(|_| CollaboratorError::Unavailable)??;
            address.validate()?;
            Ok(address)
        })
    }
    fn listen(&self) -> BoxFuture<'_, Result<CollaboratorListener, CollaboratorError>> {
        Box::pin(self.listen_marking(true))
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

    fn set_known_endpoints(
        &self,
        mut endpoints: Vec<ReplicationEndpointId>,
    ) -> Result<(), CollaboratorError> {
        endpoints.sort();
        endpoints.dedup();
        if endpoints.len() > MAX_KNOWN_ENDPOINTS {
            return Err(CollaboratorError::InvalidAddress);
        }
        self.shared
            .known
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .1 = endpoints;
        if self.listening() {
            self.shared.send_known();
        }
        Ok(())
    }
}

mod router;
pub use router::{
    Classifier, FIRST_FRAME_WAIT, READING, ROUTER_FAMILY, Refusal, Router, RouterPort,
};

#[cfg(test)]
mod tests;
