// SPDX-License-Identifier: MPL-2.0

//! The transport half of the collaborator channel: sessions with devices of
//! other people, on their own ALPN.
//!
//! **Off unless the Store asked.** The ALPN is in the endpoint's list only
//! while a registration is held ([`CollaboratorHub::listen`]); without one an
//! incoming handshake for it fails exactly as any unknown protocol does today,
//! and a dial on it is refused before the network is touched. A registration
//! is withdrawn by its owner or when the bridge link that made it closes, and
//! withdrawal ends every collaborator session at once. Each registration has a
//! token, and whoever holds one can wait for it to end
//! ([`CollaboratorHub::registration_ended`]).
//!
//! **Nothing about the remote is trusted but its endpoint.** QUIC proves the
//! remote holds the key of `connection.remote_id()`; that id is the session's
//! whole principal. What the remote says about itself travels inside the
//! session, and this layer never reads it.
//!
//! **Everything is bounded on behalf of someone who has proved nothing.** A
//! hard cap on incoming sessions and, inside it, on those still in their
//! handshake; a per-endpoint cap; a handshake deadline; an admission deadline
//! (the Store must admit an incoming session — after authenticating it by
//! governance — or it is reset), and when the pool is full a newcomer evicts
//! the oldest session that is not admitted; an idle deadline; a deadline on
//! every frame once it has started; a write deadline; frame sizes of 1 to
//! 64 KiB. One session is one QUIC connection with exactly one bidirectional
//! stream; any other stream the remote opens, uni or bidi, during the
//! handshake or after, closes the connection. What QUIC itself may buffer for
//! a stranger before that is bounded by the endpoint's transport limits
//! ([`endpoint_transport`]).
//!
//! **No session can hold anything shared.** Each direction is carried under
//! credit across the bridge (see the bridge's `wire/collaborator.rs`): when the
//! Store stops reading, this side stops reading the QUIC stream, and QUIC's
//! flow control holds the remote back.

use super::*;

use koru_network_edge::collaborator::{
    CollaboratorAddress, CollaboratorPrincipal, FRAME_HEADER_BYTES, FrameDecoder, Item,
    MAX_FRAME_BYTES, OPEN_DEADLINE, collaborator_protocol, encode_frame,
};
use koru_network_edge::{EdgeError, PathMetadata};

/// The collaborator protocol's ALPN; its version is its own.
pub const COLLABORATOR_ALPN_V1: &[u8] = b"koru/collab/1";

/// Written by the dialer as the first bytes of the stream. A QUIC stream is
/// invisible to the other side until something is written on it, so the
/// dialer announces it; the acceptor reads exactly this before the session
/// exists. It is never forwarded.
pub(crate) const HELLO: [u8; 4] = *b"KCO1";

/// Frames held between the QUIC pumps and the session's other half.
const SESSION_QUEUE: usize = 2;

/// How long a newcomer waits for the slot an eviction frees.
const EVICTION_WAIT: Duration = Duration::from_secs(2);

/// Remote endpoints remembered in back-off at once; the oldest is forgotten
/// first when more arrive.
const MAX_BACKOFF_ENTRIES: usize = 1024;

/// Endpoint-wide QUIC limits: incoming bidirectional streams per connection.
/// Replication opens one stream per request, and a peer has at most one sync
/// pass, four blob hydrations and the odd announcement, trust delivery or
/// range read in flight; pairing, enrollment and the collaborator channel use
/// one. A peer over the limit waits for a stream to finish; nothing fails.
pub(crate) const MAX_REMOTE_BIDI_STREAMS: u32 = 16;
/// Per-stream receive window: the transport's default (1.25 MB), unchanged
/// from before the collaborator channel, so a 1 MiB blob chunk fits in one
/// window and every own-device and Cloud stream behaves exactly as before.
pub(crate) const STREAM_RECEIVE_WINDOW: u32 = 1_250_000;
/// Per-connection receive window granted at the handshake: what any one
/// remote, a stranger included, can make this endpoint buffer across all its
/// streams before anything is known about it. QUIC cannot take back what the
/// handshake granted, so this is the stranger bound. A connection
/// authenticated as an own device or the Agent's own Cloud dial is raised to
/// [`TRUSTED_RECEIVE_WINDOW`] at once ([`trust_connection`]).
pub(crate) const CONNECTION_RECEIVE_WINDOW: u32 = 2 * 1024 * 1024;
/// A collaborator connection's own window once it is in the pool: QUIC cannot
/// take back what the handshake granted, so this bounds what it is given
/// after that.
const COLLABORATOR_RECEIVE_WINDOW: u32 = 256 * 1024;

/// What an authenticated own-device or Cloud connection is raised to: the
/// transport's default before the collaborator channel existed (unlimited).
pub(crate) fn trusted_receive_window() -> iroh::endpoint::VarInt {
    iroh::endpoint::VarInt::MAX
}

/// Raise an authenticated connection's window to what it was before the
/// stranger bound existed. Called where the existing code has decided the
/// remote is a trusted own device ([`RuntimeState::establish_connection`],
/// both directions) or the Agent's own Cloud dial reached its route's
/// endpoint ([`RuntimeState::connect_cloud`]).
pub(crate) fn trust_connection(connection: &iroh::endpoint::Connection) {
    connection.set_receive_window(trusted_receive_window());
}

/// The endpoint's transport limits, for every protocol on it. No Koru
/// protocol uses unidirectional streams or QUIC datagrams, so a remote gets
/// neither; the rest is above.
pub(crate) fn endpoint_transport() -> iroh::endpoint::QuicTransportConfig {
    iroh::endpoint::QuicTransportConfig::builder()
        .max_concurrent_bidi_streams(MAX_REMOTE_BIDI_STREAMS.into())
        .max_concurrent_uni_streams(0u32.into())
        .stream_receive_window(STREAM_RECEIVE_WINDOW.into())
        .receive_window(CONNECTION_RECEIVE_WINDOW.into())
        .datagram_receive_buffer_size(None)
        .build()
}

/// A collaborator dial's limits: the remote may open no stream at all on it,
/// and its window is the collaborator one from the start.
fn dial_transport() -> iroh::endpoint::QuicTransportConfig {
    iroh::endpoint::QuicTransportConfig::builder()
        .max_concurrent_bidi_streams(0u32.into())
        .max_concurrent_uni_streams(0u32.into())
        .stream_receive_window(COLLABORATOR_RECEIVE_WINDOW.into())
        .receive_window(COLLABORATOR_RECEIVE_WINDOW.into())
        .datagram_receive_buffer_size(None)
        .build()
}

/// The limits of the channel. The defaults are the product's; tests shorten
/// the deadlines.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    /// Incoming sessions from strangers alive at once, handshakes included.
    pub(crate) incoming: usize,
    /// Of those, how many may still be in their handshake.
    pub(crate) pending: usize,
    /// Incoming sessions from endpoints the Store named as known (members'
    /// devices): a pool of their own, never evicted by strangers. A known
    /// endpoint that finds it full takes a stranger slot instead, under the
    /// stranger rules: being known is never worse than being a stranger.
    pub(crate) known: usize,
    /// Incoming sessions from one remote endpoint at once that the Store has
    /// not admitted (handshakes, previews, claims, Joins, live handshakes).
    pub(crate) per_endpoint: usize,
    /// Incoming sessions from one remote endpoint at once that the Store has
    /// admitted (live sessions, one per shared workspace the remote opened).
    /// Counted apart from [`Self::per_endpoint`], so held sessions never take
    /// the places a pair needs for a preview, a claim or a Join. Half the
    /// known pool: two members can fill that pool with held sessions and the
    /// rest still find stranger slots.
    pub(crate) admitted_per_endpoint: usize,
    /// Admitted sessions of known endpoints that hold a stranger slot (the
    /// known pool was full when they arrived), at most this many at once:
    /// half the stranger pool. The other half can never be held by members'
    /// admitted sessions, so a new person can always preview or Join. A
    /// session admitted past it ends, like one past
    /// [`Self::admitted_per_endpoint`], without backing anyone off.
    pub(crate) fallback_admitted: usize,
    /// Sessions this Store dialed, alive or being dialed.
    pub(crate) outgoing: usize,
    /// Sessions that have ended (both directions finished, in either pool or
    /// dialed) and wait, at most [`Self::write`], for the remote to
    /// acknowledge their end in a closing place instead of their pool slot
    /// and per-endpoint share: at most this many at once, and at most
    /// [`Self::per_endpoint`] of one remote endpoint's. One that finds no
    /// closing place keeps its slot and waits there; it never closes before
    /// its end is acknowledged for want of a place.
    pub(crate) closing: usize,
    /// Newcomers that may wait at once for a slot their eviction freed.
    pub(crate) eviction_waiters: usize,
    /// From an incoming connection to its stream and hello.
    pub(crate) handshake: Duration,
    /// From an incoming session's delivery until the Store takes it from its
    /// listener. Past it the session is reset, without back-off: waiting for
    /// the Store is not the remote's fault.
    pub(crate) queue: Duration,
    /// From the Store taking a session to admitting it. Past it the session
    /// is reset and its endpoint backs off.
    pub(crate) admission: Duration,
    /// The youngest a stranger's session may be and still be evicted: the
    /// window a newcomer always has for the Store to admit it. (Accepted
    /// limit: fresh strangers that leave and reconnect before this age keep
    /// the stranger pool full of sessions too young to evict, so they can
    /// keep out other people joining for the first time; they cannot reach
    /// the known pool or admitted sessions.)
    pub(crate) eviction_age: Duration,
    /// How long an endpoint is refused after a session of its was reset at
    /// the admission deadline or broke the protocol. Being evicted is not
    /// misbehaviour and never backs an endpoint off.
    pub(crate) backoff: Duration,
    /// From a frame's first byte to its last.
    pub(crate) frame: Duration,
    /// The longest the remote may stay silent.
    pub(crate) idle: Duration,
    /// The longest one write may wait for the remote to take it.
    pub(crate) write: Duration,
    /// One dial attempt.
    pub(crate) dial: Duration,
    /// One whole open: every attempt and the stream handshake.
    pub(crate) open: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            incoming: 16,
            pending: 8,
            known: 16,
            per_endpoint: 2,
            admitted_per_endpoint: 8,
            fallback_admitted: 8,
            outgoing: 16,
            closing: 16,
            eviction_waiters: 2,
            handshake: Duration::from_secs(10),
            queue: Duration::from_secs(10),
            admission: Duration::from_secs(30),
            eviction_age: Duration::from_secs(10),
            backoff: Duration::from_secs(60),
            frame: Duration::from_secs(10),
            idle: Duration::from_secs(120),
            write: Duration::from_secs(30),
            dial: Duration::from_secs(10),
            open: OPEN_DEADLINE,
        }
    }
}

/// The endpoint's ALPN list. The collaborator ALPN is in it only while a
/// registration is held.
pub(crate) fn endpoint_alpns(collaborators: bool) -> Vec<Vec<u8>> {
    let mut alpns = vec![
        REPLICATION_ALPN_V1.to_vec(),
        PAIRING_ALPN_V1.to_vec(),
        ENROLLMENT_ALPN_V1.to_vec(),
    ];
    if collaborators {
        alpns.push(COLLABORATOR_ALPN_V1.to_vec());
    }
    alpns
}

/// Registration and every live collaborator connection of one runtime.
pub(crate) struct CollaboratorHub {
    limits: Limits,
    state: Mutex<HubState>,
    incoming: Arc<Semaphore>,
    pending: Arc<Semaphore>,
    known: Arc<Semaphore>,
    outgoing: Arc<Semaphore>,
    /// Ended sessions waiting for their end to be acknowledged.
    closing: Arc<Semaphore>,
    /// Tests only: hold every ended session before it closes, so a test can
    /// open more sessions inside the window a slow acknowledgement leaves.
    #[cfg(test)]
    hold_closing: watch::Sender<bool>,
    /// Newcomers currently waiting for a slot an eviction freed.
    waiters: std::sync::atomic::AtomicUsize,
    /// Bumped whenever a registration ends or a new owner takes over; a
    /// registration's token is the value while it is held.
    epoch: watch::Sender<u64>,
    /// Whether the runtime's relays are switched off, which refuses
    /// relay-only collaborator connections in both directions.
    relays_off: std::sync::atomic::AtomicBool,
    /// Whether a Store-supplied direct address may be loopback. Two roots on
    /// one machine need it; the Agent turns it off in published builds.
    allow_loopback: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
pub(crate) struct HubState {
    owner: Option<u64>,
    /// Incoming sessions of each remote endpoint that still hold a slot and
    /// are not admitted.
    per_endpoint: HashMap<EndpointId, usize>,
    /// Incoming sessions of each remote endpoint that still hold a slot and
    /// are admitted (see [`Limits::admitted_per_endpoint`]).
    admitted_per_endpoint: HashMap<EndpointId, usize>,
    /// Incoming sessions of each remote endpoint that have ended and are
    /// waiting for their end to be acknowledged (see [`Limits::closing`]).
    closing_per_endpoint: HashMap<EndpointId, usize>,
    /// Admitted sessions of known endpoints in stranger slots (see
    /// [`Limits::fallback_admitted`]).
    fallback_admitted: usize,
    pub(crate) live: HashMap<u64, LiveEntry>,
    next_key: u64,
    /// The endpoints the Store named as known, and the sequence of that set.
    known: BTreeSet<EndpointId>,
    known_sequence: u64,
    /// Endpoints refused until the instant given.
    backoff: HashMap<EndpointId, Instant>,
    /// The direct (IP) addresses each remote endpoint was last in a
    /// collaborator session on, in memory for the life of this runtime and
    /// never written anywhere ([`CollaboratorHub::route`]).
    remembered: HashMap<EndpointId, Vec<std::net::SocketAddr>>,
}

/// Remote endpoints whose last direct addresses are remembered at once; one
/// is forgotten when more arrive. Collaborators are a handful of people.
const MAX_REMEMBERED: usize = 256;

pub(crate) struct LiveEntry {
    pub(crate) connection: iroh::endpoint::Connection,
    remote: EndpointId,
    /// Dialed by someone else; only these need admission.
    incoming: bool,
    /// In the known pool: never evicted, never backed off.
    known: bool,
    handshaking: bool,
    pub(crate) admitted: bool,
    /// Ended: it holds no slot, so it is never a victim for eviction.
    closing: bool,
    since: Instant,
}

impl CollaboratorHub {
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            limits,
            state: Mutex::new(HubState::default()),
            incoming: Arc::new(Semaphore::new(limits.incoming)),
            pending: Arc::new(Semaphore::new(limits.pending)),
            known: Arc::new(Semaphore::new(limits.known)),
            outgoing: Arc::new(Semaphore::new(limits.outgoing)),
            closing: Arc::new(Semaphore::new(limits.closing)),
            #[cfg(test)]
            hold_closing: watch::channel(false).0,
            waiters: std::sync::atomic::AtomicUsize::new(0),
            epoch: watch::channel(0).0,
            relays_off: std::sync::atomic::AtomicBool::new(false),
            allow_loopback: std::sync::atomic::AtomicBool::new(true),
        }
    }

    pub(crate) fn state(&self) -> std::sync::MutexGuard<'_, HubState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn is_listening(&self) -> bool {
        self.state().owner.is_some()
    }

    /// A registration ended: its known set goes with it.
    fn end_registration(&self, state: &mut HubState) {
        state.known.clear();
        state.known_sequence = 0;
        self.epoch
            .send_modify(|epoch| *epoch = epoch.wrapping_add(1));
    }

    /// Start or stop accepting for `owner`; answers the registration's token.
    /// A withdrawal by anyone but the current owner changes nothing — an old
    /// bridge link closing after its replacement registered must not withdraw
    /// the replacement. A new owner replaces the previous one and ends the
    /// previous one's sessions.
    pub(crate) fn listen(&self, owner: u64, listening: bool) -> u64 {
        let closing = {
            let mut state = self.state();
            if listening {
                match state.owner.replace(owner) {
                    Some(previous) if previous == owner => Vec::new(),
                    Some(_) => {
                        self.end_registration(&mut state);
                        drain(&mut state)
                    }
                    None => {
                        self.end_registration(&mut state);
                        Vec::new()
                    }
                }
            } else if state.owner == Some(owner) {
                state.owner = None;
                self.end_registration(&mut state);
                drain(&mut state)
            } else {
                Vec::new()
            }
        };
        for connection in closing {
            connection.close(0u32.into(), b"collaborator registration withdrawn");
        }
        *self.epoch.borrow()
    }

    /// Replace the known set of `owner`'s registration, if `owner` holds it
    /// and `sequence` is newer than the set it has. Sessions already in a
    /// pool stay where they are.
    pub(crate) fn set_known(&self, owner: u64, sequence: u64, endpoints: &[ReplicationEndpointId]) {
        if endpoints.len() > koru_network_edge::collaborator::MAX_KNOWN_ENDPOINTS {
            return;
        }
        let mut state = self.state();
        if state.owner != Some(owner) || sequence <= state.known_sequence {
            return;
        }
        state.known_sequence = sequence;
        state.known = endpoints
            .iter()
            .filter_map(|endpoint| EndpointId::from_bytes(endpoint.as_bytes()).ok())
            .collect();
    }

    /// Resolves once `owner`'s registration `token` is no longer held.
    pub(crate) fn registration_ended(
        &self,
        owner: u64,
        token: u64,
    ) -> impl Future<Output = ()> + Send + 'static {
        let held = {
            let state = self.state();
            state.owner == Some(owner) && *self.epoch.borrow() == token
        };
        let mut epoch = self.epoch.subscribe();
        async move {
            if held {
                let _ = epoch.wait_for(|epoch| *epoch != token).await;
            }
        }
    }

    /// The runtime is going away: no registration survives it.
    pub(crate) fn shut(&self) {
        let closing = {
            let mut state = self.state();
            if state.owner.take().is_some() {
                self.end_registration(&mut state);
            }
            state.backoff.clear();
            drain(&mut state)
        };
        for connection in closing {
            connection.close(0u32.into(), b"network runtime stopped");
        }
    }

    pub(crate) fn set_allow_loopback(&self, allowed: bool) {
        self.allow_loopback.store(allowed, Ordering::Release);
    }

    pub(crate) fn set_relays_off(&self, off: bool) {
        self.relays_off.store(off, Ordering::Release);
    }

    fn relays_off(&self) -> bool {
        self.relays_off.load(Ordering::Acquire)
    }

    /// Relays were switched off: a collaborator connection that only a relay
    /// carries ends, as an own-device one does.
    pub(crate) fn close_relay_only(&self) {
        let relay_only: Vec<_> = self
            .state()
            .live
            .values()
            .filter(|entry| path_kind(&entry.connection) == PathKind::Relay)
            .map(|entry| entry.connection.clone())
            .collect();
        for connection in relay_only {
            connection.close(0u32.into(), b"relays disabled");
        }
    }

    /// Live collaborator connections, for tests of the caps.
    #[cfg(test)]
    pub(crate) fn live(&self) -> usize {
        self.state().live.len()
    }

    /// Permits currently free (strangers, of which in handshake, outgoing),
    /// for tests that nothing leaked.
    #[cfg(test)]
    pub(crate) fn free_permits(&self) -> (usize, usize, usize) {
        (
            self.incoming.available_permits(),
            self.pending.available_permits(),
            self.outgoing.available_permits(),
        )
    }

    /// Free permits in the known pool, for tests.
    #[cfg(test)]
    pub(crate) fn free_known(&self) -> usize {
        self.known.available_permits()
    }

    /// Free closing places, for tests.
    #[cfg(test)]
    pub(crate) fn free_closing(&self) -> usize {
        self.closing.available_permits()
    }

    /// One remote endpoint's sessions: holding a slot, and ended and waiting
    /// for their end to be acknowledged. For tests.
    #[cfg(test)]
    pub(crate) fn endpoint_counts(&self, remote: &ReplicationEndpointId) -> (usize, usize) {
        let remote = EndpointId::from_bytes(remote.as_bytes()).expect("a valid endpoint id");
        let state = self.state();
        (
            state.per_endpoint.get(&remote).copied().unwrap_or(0),
            state
                .closing_per_endpoint
                .get(&remote)
                .copied()
                .unwrap_or(0),
        )
    }

    /// One remote endpoint's admitted sessions holding a slot, for tests.
    #[cfg(test)]
    pub(crate) fn endpoint_admitted(&self, remote: &ReplicationEndpointId) -> usize {
        let remote = EndpointId::from_bytes(remote.as_bytes()).expect("a valid endpoint id");
        self.state()
            .admitted_per_endpoint
            .get(&remote)
            .copied()
            .unwrap_or(0)
    }

    /// Admitted sessions of known endpoints in stranger slots, for tests.
    #[cfg(test)]
    pub(crate) fn fallback_admitted(&self) -> usize {
        self.state().fallback_admitted
    }

    /// Whether the session on the connection with this id is in the known
    /// pool, for tests.
    #[cfg(test)]
    pub(crate) fn in_known_pool(&self, connection: u64) -> Option<bool> {
        self.state()
            .live
            .values()
            .find(|entry| entry.connection.stable_id() as u64 == connection)
            .map(|entry| entry.known)
    }

    /// Every remote endpoint's counts are back to nothing, for tests.
    #[cfg(test)]
    pub(crate) fn endpoint_counts_empty(&self) -> bool {
        let state = self.state();
        state.per_endpoint.is_empty()
            && state.admitted_per_endpoint.is_empty()
            && state.fallback_admitted == 0
            && state.closing_per_endpoint.is_empty()
    }

    /// Ended sessions still waiting to close, for tests.
    #[cfg(test)]
    pub(crate) fn closing_entries(&self) -> usize {
        self.state()
            .live
            .values()
            .filter(|entry| entry.closing)
            .count()
    }

    /// Tests only: hold ended sessions open (`true`) or let them close.
    #[cfg(test)]
    pub(crate) fn set_hold_closing(&self, hold: bool) {
        self.hold_closing.send_replace(hold);
    }

    #[cfg(test)]
    async fn held_closing(&self) {
        let mut hold = self.hold_closing.subscribe();
        let _ = hold.wait_for(|hold| !*hold).await;
    }

    /// Put an endpoint in back-off: refused for the back-off period (a known
    /// one from the known pool too; it never falls into the stranger pool),
    /// and its sessions the Store has not admitted end now. Admitted sessions
    /// are never touched.
    fn back_off(
        &self,
        state: &mut HubState,
        remote: EndpointId,
    ) -> Vec<iroh::endpoint::Connection> {
        let now = Instant::now();
        state.backoff.retain(|_, until| *until > now);
        if state.backoff.len() >= MAX_BACKOFF_ENTRIES
            && let Some(soonest) = state
                .backoff
                .iter()
                .min_by_key(|(_, until)| **until)
                .map(|(endpoint, _)| *endpoint)
        {
            state.backoff.remove(&soonest);
        }
        state.backoff.insert(remote, now + self.limits.backoff);
        state
            .live
            .values()
            .filter(|entry| entry.remote == remote && entry.incoming && !entry.admitted)
            .map(|entry| entry.connection.clone())
            .collect()
    }

    fn backing_off(&self, state: &HubState, remote: &EndpointId) -> bool {
        state
            .backoff
            .get(remote)
            .is_some_and(|until| *until > Instant::now())
    }

    /// A session of `remote` was reset at its admission deadline, or broke
    /// the protocol: the endpoint backs off.
    fn misbehaved(&self, remote: EndpointId) {
        let closing = {
            let mut state = self.state();
            self.back_off(&mut state, remote)
        };
        for connection in closing {
            connection.close(1u32.into(), b"collaborator endpoint backing off");
        }
    }

    /// Close the oldest stranger session that is not admitted and at least
    /// the eviction age old (only those still in their handshake, when
    /// `handshaking`). Its task gives its slots back as it ends. Its endpoint
    /// is not backed off — being evicted is not misbehaviour — and may retry
    /// at once under the per-endpoint cap. False when there is none: admitted
    /// sessions, known members and sessions younger than the eviction age are
    /// never evicted.
    fn evict_oldest(&self, handshaking: bool) -> bool {
        let victim = {
            let state = self.state();
            let now = Instant::now();
            state
                .live
                .values()
                .filter(|entry| {
                    entry.incoming
                        && !entry.known
                        && !entry.admitted
                        && !entry.closing
                        && (!handshaking || entry.handshaking)
                        && now.duration_since(entry.since) >= self.limits.eviction_age
                })
                .min_by_key(|entry| entry.since)
                .map(|entry| entry.connection.clone())
        };
        match victim {
            Some(connection) => {
                connection.close(1u32.into(), b"collaborator session evicted");
                true
            }
            None => false,
        }
    }

    /// A stranger's slot: at once if one is free; otherwise by evicting, and
    /// only while fewer than [`Limits::eviction_waiters`] newcomers already
    /// wait for theirs, so waiting newcomers are counted too.
    async fn slot(
        &self,
        semaphore: &Arc<Semaphore>,
        handshaking: bool,
    ) -> Result<tokio::sync::OwnedSemaphorePermit, &'static [u8]> {
        if let Ok(permit) = Arc::clone(semaphore).try_acquire_owned() {
            return Ok(permit);
        }
        let waiting = self.waiters.fetch_add(1, Ordering::AcqRel);
        let _waiter = Waiter(&self.waiters);
        if waiting >= self.limits.eviction_waiters || !self.evict_oldest(handshaking) {
            return Err(b"collaborator capacity");
        }
        tokio::time::timeout(EVICTION_WAIT, Arc::clone(semaphore).acquire_owned())
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or(b"collaborator capacity".as_slice())
    }

    /// Admit one incoming connection into a pool, or say why not. A known
    /// endpoint takes the known pool, which nobody is evicted from; a
    /// stranger takes the stranger pool, which makes room by evicting its
    /// oldest unadmitted session past the eviction age.
    async fn admit_incoming(
        self: &Arc<Self>,
        connection: &iroh::endpoint::Connection,
    ) -> Result<Live, &'static [u8]> {
        let remote = connection.remote_id();
        let (known, mut live) = {
            let mut state = self.state();
            if state.owner.is_none() {
                return Err(b"collaborators not accepted");
            }
            let known = state.known.contains(&remote);
            if self.backing_off(&state, &remote) {
                return Err(if known {
                    b"collaborator member backing off"
                } else {
                    b"collaborator endpoint backing off"
                });
            }
            let count = state.per_endpoint.get(&remote).copied().unwrap_or(0);
            if count >= self.limits.per_endpoint {
                return Err(b"collaborator endpoint limit");
            }
            state.per_endpoint.insert(remote, count + 1);
            // From here the guard gives the endpoint's share back on any exit.
            (
                known,
                Live {
                    hub: Arc::clone(self),
                    key: None,
                    remote: Some(remote),
                    permit: None,
                    pending: None,
                    closing: None,
                    released: false,
                    admitted_share: false,
                    fallback: false,
                },
            )
        };
        // A known endpoint takes the known pool; when that is full it takes a
        // stranger slot like anyone else, and is then evictable like one
        // until admitted.
        let known_pool = known
            && match Arc::clone(&self.known).try_acquire_owned() {
                Ok(permit) => {
                    live.permit = Some(permit);
                    true
                }
                Err(_) => false,
            };
        if !known_pool {
            live.permit = Some(self.slot(&self.incoming, false).await?);
            live.pending = Some(self.slot(&self.pending, true).await?);
        }
        live.fallback = known && !known_pool;
        let mut state = self.state();
        if state.owner.is_none() {
            return Err(b"collaborators not accepted");
        }
        if self.backing_off(&state, &remote) {
            return Err(b"collaborator endpoint backing off");
        }
        live.key = Some(insert(&mut state, connection, true, known_pool));
        Ok(live)
    }

    /// Keep the direct addresses `connection`'s remote is reachable on now:
    /// the IP paths of a session that got through its handshake. QUIC
    /// authenticated the remote, so the addresses are filed under the
    /// endpoint that answered on them. A session this side `dialed` is to an
    /// endpoint the Store named; an incoming one is remembered only for an
    /// endpoint the Store named as known, so strangers cannot crowd members
    /// out of the memory.
    fn remember(&self, connection: &iroh::endpoint::Connection, dialed: bool) {
        let mut addresses: Vec<std::net::SocketAddr> = Vec::new();
        for path in connection.paths().iter() {
            if let iroh::TransportAddr::Ip(address) = path.remote_addr()
                && !addresses.contains(address)
            {
                if path.is_selected() {
                    addresses.insert(0, *address);
                } else {
                    addresses.push(*address);
                }
            }
        }
        addresses.truncate(koru_network_edge::collaborator::MAX_DIRECT_ADDRESSES);
        if addresses.is_empty() {
            return;
        }
        let remote = connection.remote_id();
        let mut state = self.state();
        if !dialed && !state.known.contains(&remote) {
            return;
        }
        if !state.remembered.contains_key(&remote)
            && state.remembered.len() >= MAX_REMEMBERED
            && let Some(any) = state.remembered.keys().next().copied()
        {
            state.remembered.remove(&any);
        }
        state.remembered.insert(remote, addresses);
    }

    /// **The address to dial, with what this runtime remembers.** The Store
    /// names a member by endpoint id alone, and an id-only dial needs the
    /// endpoint's own memory of that remote or address lookup. Iroh forgets a
    /// remote it has had no connection with for a minute (its remote-state
    /// actor stops, `ACTOR_MAX_IDLE_TIMEOUT`), and with no Internet there is
    /// no lookup and no relay: after a minute of Work offline the two copies
    /// could never dial each other again. An address the Store gave no direct
    /// addresses gets the ones the remote was last in a session on. Where
    /// loopback is refused, a remembered loopback address and one of this
    /// machine's own are left out, so this never turns a dial the rules would
    /// let through into a refused one. Lookup still runs beside them.
    fn route(
        &self,
        address: &CollaboratorAddress,
        own: &[std::net::IpAddr],
    ) -> CollaboratorAddress {
        let mut address = address.clone();
        if !address.direct_addresses.is_empty() {
            return address;
        }
        let Ok(remote) = EndpointId::from_bytes(address.endpoint_id.as_bytes()) else {
            return address;
        };
        let allow_loopback = self.allow_loopback.load(Ordering::Acquire);
        if let Some(remembered) = self.state().remembered.get(&remote) {
            address.direct_addresses = remembered
                .iter()
                .filter(|direct| {
                    allow_loopback
                        || !(koru_network_edge::collaborator::is_loopback(*direct)
                            || own.contains(&direct.ip().to_canonical()))
                })
                .copied()
                .collect();
        }
        address
    }

    /// The direct addresses remembered for `remote` (tests).
    #[cfg(test)]
    pub(crate) fn remembered(&self, remote: &ReplicationEndpointId) -> Vec<std::net::SocketAddr> {
        EndpointId::from_bytes(remote.as_bytes())
            .ok()
            .and_then(|remote| self.state().remembered.get(&remote).cloned())
            .unwrap_or_default()
    }

    /// Take an outgoing slot before dialing, so a burst of opens is bounded
    /// before any of them touches the network.
    fn reserve_outgoing(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        if !self.is_listening() {
            return None;
        }
        Arc::clone(&self.outgoing).try_acquire_owned().ok()
    }

    fn register_outgoing(
        self: &Arc<Self>,
        connection: &iroh::endpoint::Connection,
        permit: tokio::sync::OwnedSemaphorePermit,
    ) -> Option<Live> {
        let mut state = self.state();
        state.owner?;
        let key = insert(&mut state, connection, false, false);
        Some(Live {
            hub: Arc::clone(self),
            key: Some(key),
            remote: None,
            permit: Some(permit),
            pending: None,
            closing: None,
            released: false,
            admitted_share: false,
            fallback: false,
        })
    }
}

/// Counts one newcomer waiting for an evicted slot, for as long as it waits.
struct Waiter<'a>(&'a std::sync::atomic::AtomicUsize);

impl Drop for Waiter<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn insert(
    state: &mut HubState,
    connection: &iroh::endpoint::Connection,
    incoming: bool,
    known: bool,
) -> u64 {
    state.next_key = state.next_key.wrapping_add(1);
    let key = state.next_key;
    state.live.insert(
        key,
        LiveEntry {
            connection: connection.clone(),
            remote: connection.remote_id(),
            incoming,
            known,
            handshaking: incoming,
            admitted: !incoming,
            closing: false,
            since: Instant::now(),
        },
    );
    key
}

fn drain(state: &mut HubState) -> Vec<iroh::endpoint::Connection> {
    state
        .live
        .drain()
        .map(|(_, entry)| entry.connection)
        .collect()
}

/// One connection's place in the pool. [`Live::release_early`] trades its
/// slots for a closing place as soon as the session has ended, when one is
/// free; dropping it — the session's task ending, however it ends — gives
/// back whatever it still holds, exactly once.
struct Live {
    hub: Arc<CollaboratorHub>,
    key: Option<u64>,
    remote: Option<EndpointId>,
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
    pending: Option<tokio::sync::OwnedSemaphorePermit>,
    /// The closing place it took on an early release.
    closing: Option<tokio::sync::OwnedSemaphorePermit>,
    /// Released early: its pool slot and its share of the per-endpoint count
    /// are given back and it holds a closing place instead.
    released: bool,
    /// Admitted: its share is in the admitted count, not the count of
    /// sessions awaiting admission.
    admitted_share: bool,
    /// A known endpoint's session in a stranger slot.
    fallback: bool,
}

/// One fewer for `remote` in `counts`, never below zero.
fn decrement(counts: &mut HashMap<EndpointId, usize>, remote: EndpointId) {
    match counts.get_mut(&remote) {
        Some(count) if *count > 1 => *count -= 1,
        _ => {
            counts.remove(&remote);
        }
    }
}

impl Live {
    fn handshaken(&mut self) {
        self.pending = None;
        if let Some(key) = self.key
            && let Some(entry) = self.hub.state().live.get_mut(&key)
        {
            entry.handshaking = false;
        }
    }

    /// The Store admitted the session: its share moves from the count of
    /// sessions awaiting admission to the admitted count, if that has room,
    /// and a known endpoint's session in a stranger slot also takes a place
    /// in [`Limits::fallback_admitted`]. Answers why not, changing nothing,
    /// when the remote endpoint already has [`Limits::admitted_per_endpoint`]
    /// admitted sessions or the fallback places are all taken: the caller
    /// ends this one, backing nothing off. Exactly once; later calls change
    /// nothing.
    fn admitted(&mut self) -> std::result::Result<(), &'static [u8]> {
        let mut state = self.hub.state();
        if self.admitted_share || self.released {
            return Ok(());
        }
        if let Some(remote) = self.remote {
            let count = state
                .admitted_per_endpoint
                .get(&remote)
                .copied()
                .unwrap_or(0);
            if count >= self.hub.limits.admitted_per_endpoint {
                return Err(b"collaborator endpoint admitted limit");
            }
            if self.fallback && state.fallback_admitted >= self.hub.limits.fallback_admitted {
                return Err(b"collaborator member admitted limit");
            }
            *state.admitted_per_endpoint.entry(remote).or_default() += 1;
            decrement(&mut state.per_endpoint, remote);
            if self.fallback {
                state.fallback_admitted += 1;
            }
        }
        self.admitted_share = true;
        if let Some(key) = self.key
            && let Some(entry) = state.live.get_mut(&key)
        {
            entry.admitted = true;
        }
        Ok(())
    }

    /// The count this session's share is in.
    fn share(&self, state: &mut HubState, remote: EndpointId) {
        if self.admitted_share {
            decrement(&mut state.admitted_per_endpoint, remote);
            if self.fallback {
                state.fallback_admitted = state.fallback_admitted.saturating_sub(1);
            }
        } else {
            decrement(&mut state.per_endpoint, remote);
        }
    }

    /// Both directions of the session have ended: nothing can travel on it
    /// any more, and all that is left is to wait for the remote to
    /// acknowledge the end before closing the connection. If a closing place
    /// is free (in all, and for this remote endpoint), take it and give back
    /// the pool slot and the share of the per-endpoint count now, not when
    /// that wait is over. If none is free, change nothing: the session keeps
    /// its slot and waits for the acknowledgement exactly as before the
    /// early release existed. Running out of closing places only ever costs
    /// the early release, never the session's last bytes. Answers whether it
    /// released. Exactly once; later calls change nothing.
    fn release_early(&mut self) -> bool {
        if self.released {
            return true;
        }
        let mut state = self.hub.state();
        let room = self.remote.is_none_or(|remote| {
            state
                .closing_per_endpoint
                .get(&remote)
                .copied()
                .unwrap_or(0)
                < self.hub.limits.per_endpoint
        });
        if !room {
            return false;
        }
        let Ok(permit) = Arc::clone(&self.hub.closing).try_acquire_owned() else {
            return false;
        };
        self.released = true;
        self.closing = Some(permit);
        if let Some(remote) = self.remote {
            self.share(&mut state, remote);
            *state.closing_per_endpoint.entry(remote).or_default() += 1;
        }
        if let Some(key) = self.key
            && let Some(entry) = state.live.get_mut(&key)
        {
            entry.closing = true;
        }
        drop(state);
        self.permit = None;
        self.pending = None;
        true
    }

    /// Reset at the admission deadline after the Store took it, or broke the
    /// protocol: the endpoint backs off, a known one included (H5: a wrongly
    /// named or removed member cannot hold known slots in admission cycles).
    fn misbehaved(&self) {
        if let Some(remote) = self.remote {
            self.hub.misbehaved(remote);
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        let mut state = self.hub.state();
        if let Some(key) = self.key {
            state.live.remove(&key);
        }
        if let Some(remote) = self.remote {
            if !self.released {
                self.share(&mut state, remote);
            }
            if self.closing.is_some() {
                decrement(&mut state.closing_per_endpoint, remote);
            }
        }
        // The permits (pool, handshake, closing) go back as the fields drop.
    }
}

/// Whether the remote opened any stream beyond the one expected. Resolves
/// `true` on a new stream and `false` once the connection is gone.
async fn extra_stream(connection: &iroh::endpoint::Connection) -> bool {
    tokio::select! {
        opened = connection.accept_bi() => opened.is_ok(),
        opened = connection.accept_uni() => opened.is_ok(),
    }
}

/// An incoming connection on the collaborator ALPN, already through QUIC's
/// handshake. Runs for the life of the session.
pub(crate) async fn serve_incoming(
    connection: iroh::endpoint::Connection,
    hub: Arc<CollaboratorHub>,
    ingress: Option<Arc<dyn NetworkIngress>>,
) {
    // Whatever the handshake granted, nothing more: no further stream credit
    // and a small window from here on.
    connection.set_max_concurrent_bi_streams(0u32.into());
    connection.set_max_concurrent_uni_streams(0u32.into());
    connection.set_receive_window(COLLABORATOR_RECEIVE_WINDOW.into());
    if hub.relays_off() && path_kind(&connection) == PathKind::Relay {
        connection.close(0u32.into(), b"relays disabled");
        return;
    }
    let mut live = match hub.admit_incoming(&connection).await {
        Ok(live) => live,
        Err(reason) => {
            tracing::debug!(
                reason = %String::from_utf8_lossy(reason),
                "collaborator connection refused"
            );
            connection.close(1u32.into(), reason);
            return;
        }
    };
    let limits = hub.limits;
    /// How a handshake failed: a broken one is a protocol violation, a slow
    /// or lost one is not.
    enum Failed {
        Broken,
        Lost,
    }
    let handshake = tokio::time::timeout(limits.handshake, async {
        let (send, mut recv) = tokio::select! {
            opened = connection.accept_bi() => opened.map_err(|_| Failed::Lost)?,
            // A unidirectional stream is never expected.
            opened = connection.accept_uni() => {
                return Err(if opened.is_ok() { Failed::Broken } else { Failed::Lost });
            }
        };
        let mut hello = [0u8; HELLO.len()];
        tokio::select! {
            read = recv.read_exact(&mut hello) => read.map_err(|_| Failed::Lost)?,
            extra = extra_stream(&connection) => {
                return Err(if extra { Failed::Broken } else { Failed::Lost });
            }
        }
        if hello == HELLO {
            Ok((send, recv))
        } else {
            Err(Failed::Broken)
        }
    })
    .await;
    let (send, recv) = match handshake {
        Ok(Ok(streams)) => streams,
        Ok(Err(Failed::Broken)) => {
            connection.close(1u32.into(), b"collaborator handshake broken");
            live.misbehaved();
            return;
        }
        Ok(Err(Failed::Lost)) | Err(_) => {
            connection.close(1u32.into(), b"collaborator handshake failed");
            return;
        }
    };
    live.handshaken();
    hub.remember(&connection, false);
    let Some(ingress) = ingress else {
        connection.close(1u32.into(), b"collaborators not accepted");
        return;
    };
    let remote = ReplicationEndpointId::from_bytes(*connection.remote_id().as_bytes());
    let (local, pump) = session_pair(&connection, remote, false);
    if ingress.admit(local).is_err() {
        connection.close(2u32.into(), b"gateway bridge saturated");
        return;
    }
    run_session(&connection, send, recv, pump, limits, &mut live, true).await;
    drop(live);
}

/// Dial another person's device for the Store. Answers once the session
/// exists, then carries it until it ends. The whole open runs inside the
/// open deadline, and stops as soon as nobody waits for its answer.
pub(crate) async fn open(
    endpoint: Endpoint,
    hub: Arc<CollaboratorHub>,
    address: CollaboratorAddress,
    relays: Option<Vec<iroh::RelayUrl>>,
    lookup_enabled: bool,
    mut answer: oneshot::Sender<Result<TransportSession, EdgeError>>,
) {
    let limits = hub.limits;
    let opened = tokio::select! {
        biased;
        () = answer.closed() => {
            tracing::debug!("collaborator open abandoned");
            return;
        }
        opened = tokio::time::timeout(
            limits.open,
            dial(&endpoint, &hub, &address, relays.as_deref(), lookup_enabled),
        ) => opened.unwrap_or(Err("open_deadline")),
    };
    let (connection, send, recv, live) = match opened {
        Ok(opened) => opened,
        Err(code) => {
            if dial_failure_worth_saying(code) {
                tracing::info!(target: "koru::collaboration", code, "a collaborator dial failed");
            } else {
                tracing::debug!(code, "collaborator dial refused");
            }
            let _ = answer.send(Err(EdgeError::Closed));
            return;
        }
    };
    let (local, pump) = session_pair(&connection, address.endpoint_id, true);
    if answer.send(Ok(local)).is_err() {
        connection.close(0u32.into(), b"collaborator open abandoned");
        return;
    }
    let mut live = live;
    run_session(&connection, send, recv, pump, limits, &mut live, false).await;
    drop(live);
}

/// Whether a failed dial with `code` may be logged at INFO now: once a minute
/// per code, so a member that cannot be reached for an hour is named by its
/// reason without a line every few seconds. Codes only; never an address.
fn dial_failure_worth_saying(code: &'static str) -> bool {
    static LAST: Mutex<Vec<(&'static str, Instant)>> = Mutex::new(Vec::new());
    let Ok(mut last) = LAST.lock() else {
        return false;
    };
    let now = Instant::now();
    match last.iter_mut().find(|(said, _)| *said == code) {
        Some((_, at)) if now.duration_since(*at) < Duration::from_secs(60) => false,
        Some((_, at)) => {
            *at = now;
            true
        }
        None => {
            last.push((code, now));
            true
        }
    }
}

type Opened = (
    iroh::endpoint::Connection,
    iroh::endpoint::SendStream,
    iroh::endpoint::RecvStream,
    Live,
);

/// The dialable form of a Store-supplied address, by the transport owner's
/// own rules: the address's shape rules again ([`CollaboratorAddress::validate`]),
/// and a relay only if it is one of this runtime's configured relays — any
/// other is dropped, and the dial goes on with the direct addresses and,
/// where configured, lookup. `relays` is `None` when relays are off. A
/// loopback direct address is refused unless `allow_loopback`.
pub(crate) fn dial_target(
    address: &CollaboratorAddress,
    relays: Option<&[iroh::RelayUrl]>,
    allow_loopback: bool,
) -> Result<(EndpointId, EndpointAddr), &'static str> {
    address.validate().map_err(|_| "invalid_address")?;
    if !allow_loopback
        && address
            .direct_addresses
            .iter()
            .any(koru_network_edge::collaborator::is_loopback)
    {
        return Err("loopback_refused");
    }
    let expected =
        EndpointId::from_bytes(address.endpoint_id.as_bytes()).map_err(|_| "endpoint_id")?;
    let mut exact = EndpointAddr::new(expected);
    for direct in &address.direct_addresses {
        exact = exact.with_ip_addr(*direct);
    }
    if let (Some(url), Some(relays)) = (address.relay_url.as_deref(), relays) {
        match url.parse::<iroh::RelayUrl>() {
            Ok(url) if relays.contains(&url) => exact = exact.with_relay_url(url),
            _ => tracing::debug!("collaborator relay outside the configured relays dropped"),
        }
    }
    Ok((expected, exact))
}

/// The addresses this endpoint knows to be its own: the direct addresses it
/// publishes (the interfaces it enumerated, and the public address it learned
/// from its relay) and any socket it bound to a specific address. Canonical.
///
/// It is what the endpoint can tell cheaply, not a guarantee: an interface it
/// has not enumerated yet, or a NAT mapping it never learned, is not in it.
/// So where loopback is refused (published builds) this refuses literal
/// loopback and the addresses the endpoint itself knows as its own, nothing
/// more.
fn own_addresses(endpoint: &Endpoint) -> Vec<std::net::IpAddr> {
    let mut own: Vec<std::net::IpAddr> = endpoint
        .addr()
        .ip_addrs()
        .map(|address| address.ip().to_canonical())
        .collect();
    own.extend(
        endpoint
            .bound_sockets()
            .into_iter()
            .map(|socket| socket.ip().to_canonical())
            .filter(|ip| !ip.is_unspecified()),
    );
    own
}

/// Whether a direct address of `address` is one of `own`, on any port: a
/// socket bound to every interface answers on each of them.
pub(crate) fn names_this_machine(address: &CollaboratorAddress, own: &[std::net::IpAddr]) -> bool {
    address
        .direct_addresses
        .iter()
        .any(|direct| own.contains(&direct.ip().to_canonical()))
}

async fn dial(
    endpoint: &Endpoint,
    hub: &Arc<CollaboratorHub>,
    address: &CollaboratorAddress,
    relays: Option<&[iroh::RelayUrl]>,
    lookup_enabled: bool,
) -> Result<Opened, &'static str> {
    let allow_loopback = hub.allow_loopback.load(Ordering::Acquire);
    let own = own_addresses(endpoint);
    let address = &hub.route(address, &own);
    let (expected, exact) = dial_target(address, relays, allow_loopback)?;
    if !allow_loopback && names_this_machine(address, &own) {
        return Err("own_address_refused");
    }
    let permit = hub.reserve_outgoing().ok_or("unavailable")?;
    let limits = hub.limits;
    let routed = !exact.addrs.is_empty();
    if !routed && !lookup_enabled {
        return Err("no_route");
    }
    let mut connection = attempt(endpoint, exact, expected, limits).await;
    // The id-only route through address lookup is the fallback: it is what a
    // reconnect after the other side moved needs, and it exists only where
    // lookup is configured.
    if connection.is_err() && routed && lookup_enabled {
        connection = attempt(endpoint, EndpointAddr::new(expected), expected, limits).await;
    }
    let connection = connection?;
    if relays.is_none() && path_kind(&connection) == PathKind::Relay {
        connection.close(0u32.into(), b"relays disabled");
        return Err("relays_disabled");
    }
    let Some(live) = hub.register_outgoing(&connection, permit) else {
        connection.close(0u32.into(), b"collaborator registration withdrawn");
        return Err("unavailable");
    };
    let streams = tokio::time::timeout(limits.handshake, async {
        let (mut send, recv) = connection.open_bi().await.ok()?;
        send.write_all(&HELLO).await.ok()?;
        Some((send, recv))
    })
    .await;
    let Ok(Some((send, recv))) = streams else {
        connection.close(1u32.into(), b"collaborator handshake failed");
        return Err("handshake");
    };
    hub.remember(&connection, true);
    Ok((connection, send, recv, live))
}

async fn attempt(
    endpoint: &Endpoint,
    target: EndpointAddr,
    expected: EndpointId,
    limits: Limits,
) -> Result<iroh::endpoint::Connection, &'static str> {
    let connecting = async {
        let options = iroh::endpoint::ConnectOptions::new().with_transport_config(dial_transport());
        endpoint
            .connect_with_opts(target, COLLABORATOR_ALPN_V1, options)
            .await
            .map_err(|_| "connect_failed")?
            .await
            .map_err(|_| "connect_failed")
    };
    match tokio::time::timeout(limits.dial, connecting).await {
        // QUIC authenticated the remote; it must be the endpoint the Store
        // named, whatever the routes led to.
        Ok(Ok(connection)) if connection.remote_id() == expected => Ok(connection),
        Ok(Ok(connection)) => {
            connection.close(1u32.into(), b"endpoint identity mismatch");
            Err("endpoint_mismatch")
        }
        Ok(Err(code)) => Err(code),
        Err(_) => Err("dial_timeout"),
    }
}

fn session_pair(
    connection: &iroh::endpoint::Connection,
    remote: ReplicationEndpointId,
    outbound: bool,
) -> (TransportSession, TransportSession) {
    let principal = koru_network_edge::NetworkPrincipal::Collaborator {
        collaborator: CollaboratorPrincipal {
            endpoint_id: remote,
        },
    };
    let (mut local, pump) = TransportSession::pair(
        principal.clone(),
        principal,
        collaborator_protocol(),
        SESSION_QUEUE,
    );
    local.connection_id = connection.stable_id() as u64;
    local.path = PathMetadata {
        kind: path_kind(connection),
        outbound,
        selected_is_ip: blob_path::selected_path_is_ip(connection),
    };
    (local, pump)
}

/// How one direction ended.
enum Ended {
    /// Finished in order: FIN seen, or the local side finished.
    Clean,
    /// Cut off. The connection is closed with this reason.
    Cut(&'static [u8]),
    /// Cut off for breaking the protocol (an empty or oversized frame): the
    /// remote endpoint backs off.
    Violation(&'static [u8]),
}

/// Where an incoming session is on its way to admission, as the Store's
/// markers say. Ordered: a later marker never moves it back.
const UNTAKEN: u8 = 0;
const TAKEN: u8 = 1;
const ADMITTED: u8 = 2;

/// Carry one session until it ends, then close its connection. Every
/// direction, the stream watch, the admission clock and the connection's own
/// end are raced in this one task, so nothing it started outlives it.
///
/// A clean end is both directions ended (the remote finished, the local side
/// finished) and then the remote's acknowledgement of the local end, waited
/// for at most [`Limits::write`] so the close cannot drop the last bytes.
/// From the moment both directions have ended, the session trades its slot
/// for a closing place if one is free ([`Live::release_early`]); if none is,
/// it keeps its slot. Either way it waits for the acknowledgement under every
/// rule of the live session: another stream is still a protocol violation,
/// withdrawal and a cleared runtime still end it, the admission clock still
/// runs. A session cut off closes at once and gives its slots back as its
/// task ends.
async fn run_session(
    connection: &iroh::endpoint::Connection,
    send: iroh::endpoint::SendStream,
    mut recv: iroh::endpoint::RecvStream,
    pump: TransportSession,
    limits: Limits,
    live: &mut Live,
    incoming: bool,
) {
    let control = pump.control();
    let TransportSession {
        send: to_local,
        receive: from_local,
        ..
    } = pump;
    // An incoming session must first be taken by the Store (within the queue
    // bound, no fault of the remote's if not), then admitted (within the
    // admission deadline, counted from the taking). A session this side
    // dialed needs neither.
    let (marks, mut marks_rx) = watch::channel(if incoming { UNTAKEN } else { ADMITTED });
    // Whether the admission the Store marked was accepted: what the sending
    // half waits for before it writes anything after the mark.
    let (accept, accepted) = watch::channel(!incoming);
    let mut phase = *marks_rx.borrow();
    let mut violation = false;
    #[cfg(test)]
    let hub = Arc::clone(&live.hub);
    let ended: std::result::Result<(), &'static [u8]> = {
        let deadline = tokio::time::sleep(limits.queue);
        let receive = receive_loop(&mut recv, to_local, control.clone(), limits);
        let transmit = send_loop(send, from_local, limits, marks, accepted);
        tokio::pin!(receive, transmit, deadline);
        // The wait for the remote to acknowledge the local end, once there is
        // one: `Ok` when acknowledged, else why not.
        let mut acknowledged: Option<
            std::pin::Pin<Box<dyn Future<Output = std::result::Result<(), &'static [u8]>> + Send>>,
        > = None;
        let mut received = false;
        let mut transmitted = false;
        let mut tried_release = false;
        let outcome = loop {
            tokio::select! {
                ended = &mut receive, if !received => match ended {
                    Ended::Clean => received = true,
                    Ended::Cut(reason) => break Err(reason),
                    Ended::Violation(reason) => {
                        violation = true;
                        break Err(reason);
                    }
                },
                ended = &mut transmit, if !transmitted => match ended {
                    (Ended::Clean, Some(send)) => {
                        transmitted = true;
                        #[cfg(test)]
                        let hub = Arc::clone(&hub);
                        acknowledged = Some(Box::pin(async move {
                            // Tests stand a slow acknowledgement in for here.
                            #[cfg(test)]
                            hub.held_closing().await;
                            match tokio::time::timeout(limits.write, send.stopped()).await {
                                Ok(Ok(None)) => Ok(()),
                                Ok(_) => Err(b"collaborator stream stopped".as_slice()),
                                Err(_) => Err(b"collaborator write stalled".as_slice()),
                            }
                        }));
                    }
                    (Ended::Cut(reason) | Ended::Violation(reason), _) => break Err(reason),
                    (Ended::Clean, None) => break Err(b"collaborator stream failed"),
                },
                outcome = async {
                    match acknowledged.as_mut() {
                        Some(wait) => wait.await,
                        None => std::future::pending().await,
                    }
                }, if received && acknowledged.is_some() => break outcome,
                changed = marks_rx.changed(), if phase != ADMITTED => {
                    let mark = *marks_rx.borrow();
                    if changed.is_ok() && mark > phase {
                        if mark == TAKEN {
                            deadline
                                .as_mut()
                                .reset(tokio::time::Instant::now() + limits.admission);
                        }
                        phase = mark;
                        if mark == ADMITTED
                            && incoming
                            && let Err(reason) = live.admitted()
                        {
                            // As many admitted sessions as may be: not
                            // misbehaviour.
                            break Err(reason);
                        }
                        if mark == ADMITTED {
                            accept.send_replace(true);
                        }
                    }
                }
                () = &mut deadline, if phase != ADMITTED => {
                    if phase == UNTAKEN {
                        break Err(b"collaborator session not taken");
                    }
                    violation = true;
                    break Err(b"collaborator session not admitted");
                }
                extra = extra_stream(connection) => {
                    if extra {
                        violation = true;
                        break Err(b"unexpected collaborator stream");
                    }
                    break Err(b"collaborator connection lost");
                }
            }
            if received && transmitted && !tried_release {
                // Both directions have ended: nothing can travel any more.
                tried_release = true;
                live.release_early();
            }
        };
        // The reset goes in before the receiving future drops the local
        // side's sender at the end of this block: otherwise the local side
        // could see its stream close without the error, as a clean end.
        if outcome.is_err() {
            control.reset(1);
        }
        outcome
    };
    match ended {
        Ok(()) => connection.close(0u32.into(), b"collaborator session ended"),
        Err(reason) => {
            control.reset(1);
            // Closed with its own reason first; the back-off then ends the
            // endpoint's other unadmitted sessions.
            connection.close(0u32.into(), reason);
            if violation && incoming {
                live.misbehaved();
            }
        }
    }
}

/// Remote to local. Holds at most one frame; a frame that is empty, too
/// large, too slow once started, or cut short ends the session, and the local
/// side reads an error rather than a clean end.
async fn receive_loop(
    recv: &mut iroh::endpoint::RecvStream,
    to_local: koru_network_edge::ByteSender,
    control: koru_network_edge::SessionControl,
    limits: Limits,
) -> Ended {
    // The reset goes in before this future ends and drops `to_local`, so the
    // local side can never see the stream close without the error.
    let cut = |reason: &'static [u8]| {
        control.reset(1);
        Ended::Cut(reason)
    };
    let violated = |reason: &'static [u8]| {
        control.reset(1);
        Ended::Violation(reason)
    };
    loop {
        let mut header = [0u8; FRAME_HEADER_BYTES];
        let first = tokio::select! {
            biased;
            _ = to_local.closed() => {
                let _ = recv.stop(0u32.into());
                return Ended::Clean;
            }
            first = tokio::time::timeout(limits.idle, recv.read_exact(&mut header[..1])) => first,
        };
        match first {
            Err(_) => return cut(b"collaborator session idle"),
            Ok(Err(iroh::endpoint::ReadExactError::FinishedEarly(0))) => return Ended::Clean,
            Ok(Err(_)) => return cut(b"collaborator stream failed"),
            Ok(Ok(())) => {}
        }
        let frame = tokio::time::timeout(limits.frame, async {
            recv.read_exact(&mut header[1..])
                .await
                .map_err(|_| (false, b"collaborator stream failed".as_slice()))?;
            let len = u32::from_be_bytes(header) as usize;
            if len == 0 {
                return Err((true, b"collaborator empty frame".as_slice()));
            }
            if len > MAX_FRAME_BYTES {
                return Err((true, b"collaborator frame too large".as_slice()));
            }
            let mut frame = vec![0u8; FRAME_HEADER_BYTES + len];
            frame[..FRAME_HEADER_BYTES].copy_from_slice(&header);
            recv.read_exact(&mut frame[FRAME_HEADER_BYTES..])
                .await
                .map_err(|_| (false, b"collaborator stream failed".as_slice()))?;
            Ok(frame)
        })
        .await;
        let frame = match frame {
            Err(_) => return cut(b"collaborator frame too slow"),
            Ok(Err((true, reason))) => return violated(reason),
            Ok(Err((false, reason))) => return cut(reason),
            Ok(Ok(frame)) => frame,
        };
        // Waiting here is the local side being slow: nothing more is read,
        // and QUIC's flow control holds the remote back. An incoming session
        // the Store has not admitted cannot wait here past its admission
        // deadline; an admitted one is the Store's to read at its pace.
        if to_local.send(frame).await.is_err() {
            let _ = recv.stop(0u32.into());
            return Ended::Clean;
        }
    }
}

/// Local to remote. The local side frames; this decodes the frames again so
/// nothing malformed reaches the remote, takes out the Store's admission
/// marker, and bounds every write.
async fn send_loop(
    mut send: iroh::endpoint::SendStream,
    from_local: koru_network_edge::ByteReceiver,
    limits: Limits,
    marks: watch::Sender<u8>,
    accepted: watch::Receiver<bool>,
) -> (Ended, Option<iroh::endpoint::SendStream>) {
    match send_frames(&mut send, from_local, limits, marks, accepted).await {
        Ended::Clean => (Ended::Clean, Some(send)),
        ended => (ended, None),
    }
}

/// [`send_loop`]'s frames, up to the local end (`finish` queued) or a cut.
async fn send_frames(
    send: &mut iroh::endpoint::SendStream,
    mut from_local: koru_network_edge::ByteReceiver,
    limits: Limits,
    marks: watch::Sender<u8>,
    mut accepted: watch::Receiver<bool>,
) -> Ended {
    let mut decoder = FrameDecoder::with_admit_marker();
    loop {
        match from_local.recv().await {
            Ok(Some(bytes)) => {
                if decoder.push(&bytes).is_err() {
                    let _ = send.reset(1u32.into());
                    return Ended::Cut(b"collaborator frame invalid");
                }
                loop {
                    let body = match decoder.next_item() {
                        Ok(Some(Item::Frame(body))) => body,
                        Ok(Some(Item::Admit)) => {
                            let raised = marks.send_if_modified(|mark| {
                                let raised = *mark < ADMITTED;
                                *mark = ADMITTED;
                                raised
                            });
                            // Nothing the Store writes after its admission
                            // goes out until the admission is accepted: one
                            // past a cap ends the session here, with nothing
                            // more written.
                            if raised && accepted.wait_for(|accepted| *accepted).await.is_err() {
                                return Ended::Cut(b"collaborator admission refused");
                            }
                            continue;
                        }
                        Ok(Some(Item::Taken)) => {
                            marks.send_if_modified(|mark| {
                                let raised = *mark < TAKEN;
                                *mark = (*mark).max(TAKEN);
                                raised
                            });
                            continue;
                        }
                        Ok(None) => break,
                        Err(_) => {
                            let _ = send.reset(1u32.into());
                            return Ended::Cut(b"collaborator frame invalid");
                        }
                    };
                    let Ok(framed) = encode_frame(&body) else {
                        let _ = send.reset(1u32.into());
                        return Ended::Cut(b"collaborator frame invalid");
                    };
                    match tokio::time::timeout(limits.write, send.write_all(&framed)).await {
                        Err(_) => return Ended::Cut(b"collaborator write stalled"),
                        Ok(Err(_)) => return Ended::Cut(b"collaborator stream failed"),
                        Ok(Ok(())) => {}
                    }
                }
            }
            Ok(None) => {
                if !decoder.is_empty() {
                    let _ = send.reset(1u32.into());
                    return Ended::Cut(b"collaborator frame truncated");
                }
                // `finish` queues the FIN. The local side has finished: this
                // direction carries nothing more. [`run_session`] then waits
                // for the remote to acknowledge it, still enforcing every
                // other rule of the session.
                if send.finish().is_err() {
                    return Ended::Cut(b"collaborator stream failed");
                }
                return Ended::Clean;
            }
            Err(EdgeError::Reset(code)) => {
                let _ = send.reset(u32::try_from(code).unwrap_or(u32::MAX).into());
                return Ended::Cut(b"collaborator session reset");
            }
            Err(EdgeError::Cancelled) => {
                let _ = send.reset(1u32.into());
                return Ended::Cut(b"collaborator session cancelled");
            }
            Err(EdgeError::Closed | EdgeError::InvalidProtocol) => {
                let _ = send.reset(1u32.into());
                return Ended::Cut(b"collaborator session closed");
            }
        }
    }
}

#[cfg(test)]
mod tests;
