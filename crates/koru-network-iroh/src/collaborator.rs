// SPDX-License-Identifier: MPL-2.0

//! The transport half of the collaborator channel: sessions with devices of
//! other people, on their own ALPN.
//!
//! **Off unless the Store asked.** The ALPN is in the endpoint's list only
//! while a registration is held ([`CollaboratorHub::listen`]); without one an
//! incoming handshake for it fails exactly as any unknown protocol does today,
//! and a dial on it is refused before the network is touched. A registration
//! is withdrawn by its owner or when the bridge link that made it closes, and
//! withdrawal ends every collaborator session at once.
//!
//! **Nothing about the remote is trusted but its endpoint.** QUIC proves the
//! remote holds the key of `connection.remote_id()`; that id is the session's
//! whole principal. What the remote says about itself travels inside the
//! session, and this layer never reads it.
//!
//! **Everything is bounded on behalf of someone who has proved nothing**:
//! a hard cap on incoming sessions and, inside it, on those still in their
//! handshake; a per-endpoint cap; a handshake deadline; an idle deadline;
//! a deadline on every frame once it has started; a write deadline; a frame
//! size cap; and at most one frame held per direction on the remote's
//! behalf. One session is one QUIC connection with exactly one bidirectional
//! stream; any other stream the remote opens closes the connection.

use super::*;

use koru_network_edge::collaborator::{
    CollaboratorAddress, CollaboratorPrincipal, FRAME_HEADER_BYTES, FrameDecoder, MAX_FRAME_BYTES,
    collaborator_protocol,
};
use koru_network_edge::{EdgeError, PathMetadata};

/// The collaborator protocol's ALPN; its version is its own.
pub const COLLABORATOR_ALPN_V1: &[u8] = b"koru/collab/1";

/// Written by the dialer as the first bytes of the stream. A QUIC stream is
/// invisible to the other side until something is written on it, so the
/// dialer announces it; the acceptor reads exactly this before the session
/// exists. It is never forwarded.
const HELLO: [u8; 4] = *b"KCO1";

/// Chunks held between the QUIC pumps and the session's other half.
const SESSION_QUEUE: usize = 8;

/// The limits of the channel. The defaults are the product's; tests shorten
/// the deadlines.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    /// Incoming sessions alive at once, handshakes included.
    pub(crate) incoming: usize,
    /// Of those, how many may still be in their handshake.
    pub(crate) pending: usize,
    /// Incoming sessions from one remote endpoint at once.
    pub(crate) per_endpoint: usize,
    /// Sessions this Store dialed, alive or being dialed.
    pub(crate) outgoing: usize,
    /// From an incoming connection to its stream and hello.
    pub(crate) handshake: Duration,
    /// From a frame's first byte to its last.
    pub(crate) frame: Duration,
    /// The longest the remote may stay silent.
    pub(crate) idle: Duration,
    /// The longest one write may wait for the remote to take it.
    pub(crate) write: Duration,
    /// One dial attempt.
    pub(crate) dial: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            incoming: 16,
            pending: 8,
            per_endpoint: 2,
            outgoing: 16,
            handshake: Duration::from_secs(10),
            frame: Duration::from_secs(10),
            idle: Duration::from_secs(120),
            write: Duration::from_secs(30),
            dial: Duration::from_secs(20),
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
    outgoing: Arc<Semaphore>,
}

#[derive(Default)]
struct HubState {
    owner: Option<u64>,
    per_endpoint: HashMap<EndpointId, usize>,
    live: HashMap<u64, iroh::endpoint::Connection>,
    next_key: u64,
}

impl CollaboratorHub {
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            limits,
            state: Mutex::new(HubState::default()),
            incoming: Arc::new(Semaphore::new(limits.incoming)),
            pending: Arc::new(Semaphore::new(limits.pending)),
            outgoing: Arc::new(Semaphore::new(limits.outgoing)),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, HubState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn is_listening(&self) -> bool {
        self.state().owner.is_some()
    }

    /// Start or stop accepting for `owner`. A withdrawal by anyone but the
    /// current owner changes nothing — an old bridge link closing after its
    /// replacement registered must not withdraw the replacement. A new owner
    /// replaces the previous one and ends the previous one's sessions.
    pub(crate) fn listen(&self, owner: u64, listening: bool) {
        let closing = {
            let mut state = self.state();
            if listening {
                match state.owner.replace(owner) {
                    Some(previous) if previous != owner => drain(&mut state),
                    _ => Vec::new(),
                }
            } else if state.owner == Some(owner) {
                state.owner = None;
                drain(&mut state)
            } else {
                Vec::new()
            }
        };
        for connection in closing {
            connection.close(0u32.into(), b"collaborator registration withdrawn");
        }
    }

    /// The runtime is going away: no registration survives it.
    pub(crate) fn shut(&self) {
        let closing = {
            let mut state = self.state();
            state.owner = None;
            drain(&mut state)
        };
        for connection in closing {
            connection.close(0u32.into(), b"network runtime stopped");
        }
    }

    /// Live collaborator connections, for tests of the caps.
    #[cfg(test)]
    pub(crate) fn live(&self) -> usize {
        self.state().live.len()
    }

    /// Permits currently free, for tests that nothing leaked.
    #[cfg(test)]
    pub(crate) fn free_permits(&self) -> (usize, usize, usize) {
        (
            self.incoming.available_permits(),
            self.pending.available_permits(),
            self.outgoing.available_permits(),
        )
    }

    /// Admit one incoming connection into the pool, or say why not.
    fn admit_incoming(
        self: &Arc<Self>,
        connection: &iroh::endpoint::Connection,
    ) -> Result<Live, &'static [u8]> {
        let remote = connection.remote_id();
        let mut state = self.state();
        if state.owner.is_none() {
            return Err(b"collaborators not accepted");
        }
        let count = state.per_endpoint.get(&remote).copied().unwrap_or(0);
        if count >= self.limits.per_endpoint {
            return Err(b"collaborator endpoint limit");
        }
        let incoming = Arc::clone(&self.incoming)
            .try_acquire_owned()
            .map_err(|_| b"collaborator capacity".as_slice())?;
        let pending = Arc::clone(&self.pending)
            .try_acquire_owned()
            .map_err(|_| b"collaborator handshake capacity".as_slice())?;
        state.per_endpoint.insert(remote, count + 1);
        let key = insert(&mut state, connection);
        Ok(Live {
            hub: Arc::clone(self),
            key,
            remote: Some(remote),
            _permit: incoming,
            pending: Some(pending),
        })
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
        let key = insert(&mut state, connection);
        Some(Live {
            hub: Arc::clone(self),
            key,
            remote: None,
            _permit: permit,
            pending: None,
        })
    }
}

fn insert(state: &mut HubState, connection: &iroh::endpoint::Connection) -> u64 {
    state.next_key = state.next_key.wrapping_add(1);
    let key = state.next_key;
    state.live.insert(key, connection.clone());
    key
}

fn drain(state: &mut HubState) -> Vec<iroh::endpoint::Connection> {
    state
        .live
        .drain()
        .map(|(_, connection)| connection)
        .collect()
}

/// One connection's place in the pool. Dropping it — the session's task
/// ending, however it ends — gives every slot back.
struct Live {
    hub: Arc<CollaboratorHub>,
    key: u64,
    remote: Option<EndpointId>,
    _permit: tokio::sync::OwnedSemaphorePermit,
    pending: Option<tokio::sync::OwnedSemaphorePermit>,
}

impl Live {
    fn handshaken(&mut self) {
        self.pending = None;
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        let mut state = self.hub.state();
        state.live.remove(&self.key);
        if let Some(remote) = self.remote {
            match state.per_endpoint.get_mut(&remote) {
                Some(count) if *count > 1 => *count -= 1,
                _ => {
                    state.per_endpoint.remove(&remote);
                }
            }
        }
    }
}

/// An incoming connection on the collaborator ALPN, already through QUIC's
/// handshake. Runs for the life of the session.
pub(crate) async fn serve_incoming(
    connection: iroh::endpoint::Connection,
    hub: Arc<CollaboratorHub>,
    ingress: Option<Arc<dyn NetworkIngress>>,
) {
    let mut live = match hub.admit_incoming(&connection) {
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
    let handshake = tokio::time::timeout(limits.handshake, async {
        let (send, mut recv) = connection.accept_bi().await.ok()?;
        let mut hello = [0u8; HELLO.len()];
        recv.read_exact(&mut hello).await.ok()?;
        (hello == HELLO).then_some((send, recv))
    })
    .await;
    let Ok(Some((send, recv))) = handshake else {
        connection.close(1u32.into(), b"collaborator handshake failed");
        return;
    };
    live.handshaken();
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
    run_session(&connection, send, recv, pump, limits).await;
    drop(live);
}

/// Dial another person's device for the Store. Answers once the session
/// exists, then carries it until it ends.
pub(crate) async fn open(
    endpoint: Endpoint,
    hub: Arc<CollaboratorHub>,
    address: CollaboratorAddress,
    relays_configured: bool,
    lookup_enabled: bool,
    answer: oneshot::Sender<Result<TransportSession, EdgeError>>,
) {
    let opened = dial(&endpoint, &hub, &address, relays_configured, lookup_enabled).await;
    let (connection, send, recv, live) = match opened {
        Ok(opened) => opened,
        Err(code) => {
            tracing::debug!(code, "collaborator dial refused");
            let _ = answer.send(Err(EdgeError::Closed));
            return;
        }
    };
    let (local, pump) = session_pair(&connection, address.endpoint_id, true);
    if answer.send(Ok(local)).is_err() {
        connection.close(0u32.into(), b"collaborator open abandoned");
        return;
    }
    run_session(&connection, send, recv, pump, hub.limits).await;
    drop(live);
}

type Opened = (
    iroh::endpoint::Connection,
    iroh::endpoint::SendStream,
    iroh::endpoint::RecvStream,
    Live,
);

async fn dial(
    endpoint: &Endpoint,
    hub: &Arc<CollaboratorHub>,
    address: &CollaboratorAddress,
    relays_configured: bool,
    lookup_enabled: bool,
) -> Result<Opened, &'static str> {
    address.validate().map_err(|_| "invalid_address")?;
    let expected =
        EndpointId::from_bytes(address.endpoint_id.as_bytes()).map_err(|_| "endpoint_id")?;
    let permit = hub.reserve_outgoing().ok_or("unavailable")?;
    let limits = hub.limits;

    // The address as given: every direct address, and the relay unless relays
    // are off (the peer dial's rule: with relays off no dial names one).
    let mut exact = EndpointAddr::new(expected);
    for direct in &address.direct_addresses {
        exact = exact.with_ip_addr(*direct);
    }
    if relays_configured && let Some(url) = address.relay_url.as_deref() {
        let url = url.parse::<iroh::RelayUrl>().map_err(|_| "relay_url")?;
        exact = exact.with_relay_url(url);
    }
    let routed = !exact.addrs.is_empty();
    let mut connection = attempt(endpoint, exact, expected, limits).await;
    // The id-only route through address lookup is the fallback: it is what a
    // reconnect after the other side moved needs, and it exists only where
    // lookup is configured.
    if connection.is_err() && routed && lookup_enabled {
        connection = attempt(endpoint, EndpointAddr::new(expected), expected, limits).await;
    }
    let connection = connection?;
    if !relays_configured && path_kind(&connection) == PathKind::Relay {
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
    Ok((connection, send, recv, live))
}

async fn attempt(
    endpoint: &Endpoint,
    target: EndpointAddr,
    expected: EndpointId,
    limits: Limits,
) -> Result<iroh::endpoint::Connection, &'static str> {
    match tokio::time::timeout(limits.dial, endpoint.connect(target, COLLABORATOR_ALPN_V1)).await {
        // QUIC authenticated the remote; it must be the endpoint the Store
        // named, whatever the routes led to.
        Ok(Ok(connection)) if connection.remote_id() == expected => Ok(connection),
        Ok(Ok(connection)) => {
            connection.close(1u32.into(), b"endpoint identity mismatch");
            Err("endpoint_mismatch")
        }
        Ok(Err(_)) => Err("connect_failed"),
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
}

/// Carry one session until it ends, then close its connection. Every
/// direction, the stream watch and the connection's own end are raced in this
/// one task, so nothing it started outlives it.
async fn run_session(
    connection: &iroh::endpoint::Connection,
    mut send: iroh::endpoint::SendStream,
    mut recv: iroh::endpoint::RecvStream,
    pump: TransportSession,
    limits: Limits,
) {
    let control = pump.control();
    let TransportSession {
        send: to_local,
        receive: from_local,
        ..
    } = pump;
    let receive = receive_loop(&mut recv, to_local, limits);
    let transmit = send_loop(&mut send, from_local, limits);
    tokio::pin!(receive, transmit);
    let mut received = false;
    let mut transmitted = false;
    let reason: &'static [u8] = loop {
        tokio::select! {
            ended = &mut receive, if !received => match ended {
                Ended::Clean => received = true,
                Ended::Cut(reason) => {
                    control.reset(1);
                    break reason;
                }
            },
            ended = &mut transmit, if !transmitted => match ended {
                Ended::Clean => transmitted = true,
                Ended::Cut(reason) => {
                    control.reset(1);
                    break reason;
                }
            },
            opened = connection.accept_bi() => {
                if opened.is_ok() {
                    control.reset(1);
                    break b"unexpected collaborator stream";
                }
                control.reset(1);
                break b"collaborator connection lost";
            }
            opened = connection.accept_uni() => {
                if opened.is_ok() {
                    control.reset(1);
                    break b"unexpected collaborator stream";
                }
                control.reset(1);
                break b"collaborator connection lost";
            }
        }
        if received && transmitted {
            break b"collaborator session ended";
        }
    };
    connection.close(0u32.into(), reason);
}

/// Remote to local. Holds at most one frame; a frame that is too large, too
/// slow once started, or cut short ends the session, and the local side reads
/// an error rather than a clean end.
async fn receive_loop(
    recv: &mut iroh::endpoint::RecvStream,
    to_local: koru_network_edge::ByteSender,
    limits: Limits,
) -> Ended {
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
            Err(_) => return Ended::Cut(b"collaborator session idle"),
            Ok(Err(iroh::endpoint::ReadExactError::FinishedEarly(0))) => return Ended::Clean,
            Ok(Err(_)) => return Ended::Cut(b"collaborator stream failed"),
            Ok(Ok(())) => {}
        }
        let frame = tokio::time::timeout(limits.frame, async {
            recv.read_exact(&mut header[1..])
                .await
                .map_err(|_| b"collaborator stream failed".as_slice())?;
            let len = u32::from_be_bytes(header) as usize;
            if len > MAX_FRAME_BYTES {
                return Err(b"collaborator frame too large".as_slice());
            }
            let mut frame = vec![0u8; FRAME_HEADER_BYTES + len];
            frame[..FRAME_HEADER_BYTES].copy_from_slice(&header);
            recv.read_exact(&mut frame[FRAME_HEADER_BYTES..])
                .await
                .map_err(|_| b"collaborator stream failed".as_slice())?;
            Ok(frame)
        })
        .await;
        let frame = match frame {
            Err(_) => return Ended::Cut(b"collaborator frame too slow"),
            Ok(Err(reason)) => return Ended::Cut(reason),
            Ok(Ok(frame)) => frame,
        };
        // Waiting here is the local side being slow: QUIC's flow control
        // then holds the remote back, and nothing more is read. A refusal
        // means the local side left; whether it left cleanly is the other
        // direction's to say.
        if to_local.send(frame).await.is_err() {
            let _ = recv.stop(0u32.into());
            return Ended::Clean;
        }
    }
}

/// Local to remote. The local side frames; this checks the framing again so
/// nothing malformed reaches the remote, and bounds every write.
async fn send_loop(
    send: &mut iroh::endpoint::SendStream,
    mut from_local: koru_network_edge::ByteReceiver,
    limits: Limits,
) -> Ended {
    let mut decoder = FrameDecoder::new();
    loop {
        match from_local.recv().await {
            Ok(Some(bytes)) => {
                let valid = decoder.push(&bytes).and_then(|()| {
                    while decoder.next_frame()?.is_some() {}
                    Ok(())
                });
                if valid.is_err() {
                    let _ = send.reset(1u32.into());
                    return Ended::Cut(b"collaborator frame too large");
                }
                match tokio::time::timeout(limits.write, send.write_all(&bytes)).await {
                    Err(_) => return Ended::Cut(b"collaborator write stalled"),
                    Ok(Err(_)) => return Ended::Cut(b"collaborator stream failed"),
                    Ok(Ok(())) => {}
                }
            }
            Ok(None) => {
                if !decoder.is_empty() {
                    let _ = send.reset(1u32.into());
                    return Ended::Cut(b"collaborator frame truncated");
                }
                if send.finish().is_err() {
                    return Ended::Cut(b"collaborator stream failed");
                }
                // `finish` queues the FIN; wait (bounded) until the remote has
                // everything, or the close that follows could drop it.
                return match tokio::time::timeout(limits.write, send.stopped()).await {
                    Ok(Ok(None)) => Ended::Clean,
                    Ok(_) => Ended::Cut(b"collaborator stream stopped"),
                    Err(_) => Ended::Cut(b"collaborator write stalled"),
                };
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
