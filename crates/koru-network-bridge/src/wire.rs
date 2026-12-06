// SPDX-License-Identifier: MPL-2.0

//! Bounded binary multiplexing over the private Agent/gateway local socket.
//!
//! The registration uses the ordinary small JSON IPC frame. After it succeeds,
//! this module switches to a fixed binary header so opaque payload bytes are
//! neither JSON encoded nor copied into a second serialization format.

use std::collections::HashMap;
#[cfg(test)]
use std::io::Read;
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use koru_network_edge::{
    ConnectionEvent, ConnectionMetadata, EdgeError, NetworkEgress, NetworkIngress,
    NetworkPrincipal, NetworkTarget, PathMetadata, ProtocolToken, SessionControl, TransportSession,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use crate::{
    BridgeCapability, BridgeIdentity, BridgeRefusal, DATA_FRAME_CAPACITY, SESSION_CAPACITY,
};

/// 3 adds supervised creation requests/replies to the version-2 principal
/// and target union. Older registration is refused with
/// [`RegistrationReply::Refused`] before any frame is read, and a version-1
/// frame header stops the reader the way a corrupt frame already did.
///
/// Still unreleased, 3 also carries the collaborator channel, changed in
/// place: the collaborator principal and target arms in open frames, and the
/// listen request/reply kinds 11 and 12 ([`collaborator`]).
///
/// Also in place: signer request/reply kinds16/17 ([`signer`]) obtain
/// membership-record signatures from the Agent's identity key; bounded
/// invitation self-route request/reply kinds18/19 ([`collaborator`]) read
/// actual transport metadata. None changes public Agent46.
pub const WIRE_VERSION: u8 = 3;
mod collaborator;
pub mod creation;
pub mod signer;
mod transport;
pub use transport::{read_registration, write_registration};
pub const DATA_CHUNK: usize = 64 * 1024;
const MAGIC: [u8; 4] = *b"KBRG";
const HEADER_LEN: usize = 18;
const MAX_CONTROL: usize = 64 * 1024;
const WRITE_CAPACITY: usize = SESSION_CAPACITY * DATA_FRAME_CAPACITY;
const CONTROL_CAPACITY: usize = 4 * SESSION_CAPACITY;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Registration {
    pub identity: BridgeIdentity,
    pub capability: BridgeCapability,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RegistrationReply {
    Accepted,
    Refused(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Agent,
    Gateway,
}

impl Side {
    fn first_session(self) -> u64 {
        match self {
            Self::Agent => 2,
            Self::Gateway => 1,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenMetadata {
    principal: NetworkPrincipal,
    protocol: ProtocolToken,
    path: PathMetadata,
    connection_id: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenRequest {
    target: NetworkTarget,
    protocol: ProtocolToken,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Kind {
    Open = 1,
    OpenRequest = 2,
    Data = 3,
    HalfClose = 4,
    Reset = 5,
    Cancel = 6,
    Connected = 7,
    Disconnected = 8,
    CreationRequest = 9,
    CreationReply = 10,
    CollaboratorListen = 11,
    CollaboratorListenReply = 12,
    CollaboratorCredit = 13,
    CollaboratorEnded = 14,
    CollaboratorKnown = 15,
    SignerRequest = 16,
    SignerReply = 17,
    CollaboratorAddressRequest = 18,
    CollaboratorAddressReply = 19,
    // 20 and 21 are reserved for Chat's two kinds, which arrive with
    // `WIRE_VERSION` 4 when the Chat branch merges after this one. Take the
    // next free number after them.
}

impl Kind {
    fn parse(value: u8) -> std::io::Result<Self> {
        match value {
            1 => Ok(Self::Open),
            2 => Ok(Self::OpenRequest),
            3 => Ok(Self::Data),
            4 => Ok(Self::HalfClose),
            5 => Ok(Self::Reset),
            6 => Ok(Self::Cancel),
            7 => Ok(Self::Connected),
            8 => Ok(Self::Disconnected),
            9 => Ok(Self::CreationRequest),
            10 => Ok(Self::CreationReply),
            11 => Ok(Self::CollaboratorListen),
            12 => Ok(Self::CollaboratorListenReply),
            13 => Ok(Self::CollaboratorCredit),
            14 => Ok(Self::CollaboratorEnded),
            15 => Ok(Self::CollaboratorKnown),
            16 => Ok(Self::SignerRequest),
            17 => Ok(Self::SignerReply),
            18 => Ok(Self::CollaboratorAddressRequest),
            19 => Ok(Self::CollaboratorAddressReply),
            _ => Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "unknown bridge frame kind",
            )),
        }
    }
}

struct WireFrame {
    kind: Kind,
    session_id: u64,
    body: Vec<u8>,
}

struct Route {
    inbound: Option<koru_network_edge::ByteSender>,
    /// A credited (collaborator) route's receiving queue, which the reader
    /// fills without ever waiting ([`collaborator::deliver_credited`]).
    credited: Option<mpsc::Sender<Vec<u8>>>,
    outbound_open: bool,
    control: SessionControl,
    /// A credited route's permission to send: one permit per chunk the other
    /// side can still take.
    credit: Option<Arc<tokio::sync::Semaphore>>,
}

impl Route {
    /// The receiving half for `delivery`: credited for a collaborator
    /// session, the ordinary awaited send for every other.
    fn new(
        core: &Arc<Core>,
        session_id: u64,
        delivery: koru_network_edge::ByteSender,
        control: SessionControl,
        credited: bool,
    ) -> Self {
        if credited {
            Self {
                inbound: None,
                credited: Some(collaborator::credited_inbound(core, session_id, delivery)),
                outbound_open: true,
                control,
                credit: Some(Arc::new(tokio::sync::Semaphore::new(
                    collaborator::CREDIT_WINDOW,
                ))),
            }
        } else {
            Self {
                inbound: Some(delivery),
                credited: None,
                outbound_open: true,
                control,
                credit: None,
            }
        }
    }

    fn receiving(&self) -> bool {
        self.inbound.is_some() || self.credited.is_some()
    }
}

impl Drop for Route {
    /// However a route goes, a pump still waiting for credit is released.
    fn drop(&mut self) {
        if let Some(credit) = &self.credit {
            credit.close();
        }
    }
}

struct Core {
    tasks: Mutex<Vec<tokio::task::AbortHandle>>,
    side: Side,
    current: RwLock<()>,
    creation: creation::State,
    collaborator: collaborator::State,
    signer: signer::State,
    /// This Link's identity as a collaborator-registration owner.
    link_id: u64,
    /// The Agent's transport owner, kept so a close can withdraw this Link's
    /// collaborator registration. `None` on the gateway side.
    egress: Option<Arc<dyn NetworkEgress>>,
    /// Agent side: open requests still being dialed, so a gateway that gave
    /// up can cancel the dial.
    opening: Mutex<HashMap<u64, tokio::task::AbortHandle>>,
    writer: mpsc::Sender<WireFrame>,
    control: mpsc::Sender<WireFrame>,
    routes: Arc<Mutex<HashMap<u64, Route>>>,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<TransportSession, EdgeError>>>>>,
    next_session: AtomicU64,
    closed: AtomicBool,
    runtime: tokio::runtime::Handle,
}

/// One authenticated long-lived local bridge connection.
#[derive(Clone)]
pub struct Link {
    core: Arc<Core>,
    _lifetime: Arc<Lifetime>,
    accepted: Arc<tokio::sync::Mutex<mpsc::Receiver<TransportSession>>>,
    connections: Arc<tokio::sync::Mutex<mpsc::Receiver<ConnectionEvent>>>,
}

// Only public Link owners retain this. I/O tasks and publication permits do
// not: dropping the last owner closes even a stalled socket and queued calls.
struct Lifetime(Arc<Core>);
impl Drop for Lifetime {
    fn drop(&mut self) {
        close(&self.0);
    }
}

fn register_task(core: &Arc<Core>, task: tokio::task::AbortHandle) {
    let _guard = core.current.read().unwrap_or_else(|e| e.into_inner());
    if core.closed.load(Ordering::Acquire) {
        task.abort();
    } else {
        let mut tasks = core.tasks.lock().unwrap_or_else(|e| e.into_inner());
        // Sweep finished tasks only when the list would grow, so a push is
        // amortized O(1) however many sessions come and go.
        if tasks.len() == tasks.capacity() {
            tasks.retain(|task| !task.is_finished());
        }
        tasks.push(task);
    }
}

impl Link {
    pub fn attach<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static>(
        stream: S,
        side: Side,
        egress: Option<Arc<dyn NetworkEgress>>,
    ) -> Result<Self, String> {
        Self::attach_with_creation(stream, side, egress, None)
    }

    /// The issuer is supplied only by the authenticated Agent composition.
    pub fn attach_with_creation<
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    >(
        stream: S,
        side: Side,
        egress: Option<Arc<dyn NetworkEgress>>,
        issuer: Option<Arc<creation::IssuerHandle>>,
    ) -> Result<Self, String> {
        transport::attach(stream, side, egress, issuer, None, false)
    }

    /// Both Agent services: creation seals and membership-record signatures.
    /// Supplied only by the authenticated Agent composition.
    pub fn attach_with_services<
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    >(
        stream: S,
        side: Side,
        egress: Option<Arc<dyn NetworkEgress>>,
        issuer: Option<Arc<creation::IssuerHandle>>,
        signer: Option<Arc<signer::SignerHandle>>,
    ) -> Result<Self, String> {
        transport::attach(stream, side, egress, issuer, signer, false)
    }

    /// Called only after BridgeAuthority registration. The writer sends the
    /// Accepted preamble before multiplexed frames, without an async wait in
    /// the Agent's registration/active-install critical section.
    pub fn attach_registered_agent<
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    >(
        stream: S,
        egress: Arc<dyn NetworkEgress>,
        issuer: Option<Arc<creation::IssuerHandle>>,
        signer: Option<Arc<signer::SignerHandle>>,
    ) -> Result<Self, String> {
        transport::attach(stream, Side::Agent, Some(egress), issuer, signer, true)
    }

    /// Forward one locally-owned session. Admission is synchronous and bounded;
    /// payload pumping runs on the caller's Tokio runtime.
    pub fn admit(&self, session: TransportSession) -> Result<(), BridgeRefusal> {
        let session_id = self.next_id();
        admit_with_id(&self.core, session_id, session).map_err(|error| match error {
            EdgeError::Closed => BridgeRefusal::Saturated,
            _ => BridgeRefusal::Saturated,
        })
    }

    pub async fn accepted(&self) -> Option<TransportSession> {
        self.accepted.lock().await.recv().await
    }

    pub async fn connection_event(&self) -> Option<ConnectionEvent> {
        self.connections.lock().await.recv().await
    }

    pub fn is_closed(&self) -> bool {
        self.core.closed.load(Ordering::Acquire)
            || self.core.writer.is_closed()
            || self.core.control.is_closed()
    }

    /// Retire this attempt. A running publication finishes before invalidation;
    /// every later publication refuses. This is an observed local-close fence.
    pub fn close(&self) {
        close(&self.core);
    }

    pub async fn open(
        &self,
        target: NetworkTarget,
        protocol: ProtocolToken,
    ) -> Result<TransportSession, EdgeError> {
        let session_id = self.next_id();
        let body =
            serde_json::to_vec(&OpenRequest { target, protocol }).map_err(|_| EdgeError::Closed)?;
        let (answer, waiting) = oneshot::channel();
        self.core
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(session_id, answer);
        // A caller that stops waiting — its own deadline, a dropped future —
        // takes its pending entry with it. The answer that may still come is
        // recognised as a late reply by its id and reset (see `dispatch`), so
        // an abandoned or lost answer neither leaks an entry nor is mistaken
        // for a session the other side opened.
        let _pending = PendingOpen {
            core: &self.core,
            session_id,
        };
        if self
            .core
            .control
            .send(WireFrame {
                kind: Kind::OpenRequest,
                session_id,
                body,
            })
            .await
            .is_err()
        {
            return Err(EdgeError::Closed);
        }
        waiting.await.unwrap_or(Err(EdgeError::Closed))
    }

    /// Whether `session_id` was allocated by this side, which is how an open
    /// answer is told apart from a session the other side opened.
    fn allocated_here(core: &Core, session_id: u64) -> bool {
        session_id % 2 == core.side.first_session() % 2
    }

    fn next_id(&self) -> u64 {
        self.core.next_session.fetch_add(2, Ordering::Relaxed)
    }
}

struct PendingOpen<'a> {
    core: &'a Arc<Core>,
    session_id: u64,
}

impl Drop for PendingOpen<'_> {
    /// A caller that stopped waiting before its answer came cancels the open
    /// at the other side too, so a dial nobody waits for does not run on.
    fn drop(&mut self) {
        let unanswered = self
            .core
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.session_id)
            .is_some();
        if unanswered && !self.core.closed.load(Ordering::Acquire) {
            collaborator::send_reliably(
                self.core,
                WireFrame {
                    kind: Kind::Cancel,
                    session_id: self.session_id,
                    body: Vec::new(),
                },
            );
        }
    }
}

impl NetworkEgress for Link {
    fn collaborator_local_address(
        &self,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<koru_network_edge::CollaboratorAddress, EdgeError>,
                > + Send
                + '_,
        >,
    > {
        Box::pin(collaborator::local_address(&self.core))
    }
    fn open(
        &self,
        target: NetworkTarget,
        protocol: ProtocolToken,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<TransportSession, EdgeError>> + Send + '_>,
    > {
        Box::pin(self.open(target, protocol))
    }

    /// The gateway's side of the Store's registration: the request is sent
    /// now and the future waits for the Agent's answer. `owner` is not sent;
    /// the Agent registers this Link instead, so a closed Link withdraws.
    fn listen_collaborators(
        &self,
        _owner: u64,
        listening: bool,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<u64, EdgeError>> + Send + 'static>>
    {
        collaborator::request(&self.core, listening)
    }

    /// Resolves when the Agent reports the registration made by request
    /// `token` ended, or this Link closes.
    fn collaborator_registration_ended(
        &self,
        _owner: u64,
        token: u64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>> {
        collaborator::ended(&self.core, token)
    }

    /// The Store's known set, sent reliably under the Store's own sequence;
    /// the Agent applies it to this Link's registration.
    fn set_known_collaborators(
        &self,
        _owner: u64,
        sequence: u64,
        endpoints: Vec<koru_device::ReplicationEndpointId>,
    ) {
        collaborator::send_known(&self.core, sequence, endpoints);
    }
}

impl NetworkIngress for Link {
    fn admit(&self, session: TransportSession) -> Result<(), EdgeError> {
        Link::admit(self, session).map_err(|_| EdgeError::Closed)
    }

    fn connected(&self, connection: ConnectionMetadata) -> Result<(), EdgeError> {
        let body = serde_json::to_vec(&connection).map_err(|_| EdgeError::Closed)?;
        self.core
            .control
            .try_send(WireFrame {
                kind: Kind::Connected,
                session_id: connection.connection_id,
                body,
            })
            .map_err(|_| EdgeError::Closed)
    }

    fn disconnected(&self, connection_id: u64) {
        if self
            .core
            .control
            .try_send(WireFrame {
                kind: Kind::Disconnected,
                session_id: connection_id,
                body: Vec::new(),
            })
            .is_err()
        {
            tracing::warn!(
                connection_id,
                "bridge control lane refused a disconnect event"
            );
        }
    }
}

fn admit_with_id(
    core: &Arc<Core>,
    session_id: u64,
    mut session: TransportSession,
) -> Result<(), EdgeError> {
    let metadata = OpenMetadata {
        principal: session.principal.clone(),
        protocol: session.protocol.clone(),
        path: session.path.clone(),
        connection_id: session.connection_id,
    };
    let body = serde_json::to_vec(&metadata).map_err(|_| EdgeError::Closed)?;
    let control = session.control();
    let credited = collaborator::credited(&session.protocol);
    let route = Route::new(core, session_id, session.send.clone(), control, credited);
    let credit = route.credit.clone();
    core.routes
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(session_id, route);
    core.control
        .try_send(WireFrame {
            kind: Kind::Open,
            session_id,
            body,
        })
        .map_err(|_| {
            core.routes
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&session_id);
            EdgeError::Closed
        })?;
    session.session_id = session_id;
    spawn_outbound_pump(Arc::clone(core), session_id, session.receive, credit);
    Ok(())
}

/// Carries one session's outgoing bytes to the shared writer. A credited
/// pump waits for the other side's credit before each chunk, so it can never
/// put more of one session in flight than the other side can take without
/// waiting; while it waits it reads nothing more from its session.
fn spawn_outbound_pump(
    core: Arc<Core>,
    session_id: u64,
    mut receive: koru_network_edge::ByteReceiver,
    credit: Option<Arc<tokio::sync::Semaphore>>,
) {
    let owner = core.clone();
    let task = core.runtime.clone().spawn(async move {
        loop {
            match receive.recv().await {
                Ok(Some(bytes)) => {
                    for chunk in bytes.chunks(DATA_CHUNK) {
                        if let Some(credit) = &credit {
                            match credit.acquire().await {
                                Ok(permit) => permit.forget(),
                                // The route is gone; its end was already sent.
                                Err(_) => return,
                            }
                        }
                        if core
                            .writer
                            .send(WireFrame {
                                kind: Kind::Data,
                                session_id,
                                body: chunk.to_vec(),
                            })
                            .await
                            .is_err()
                        {
                            reset_route(&core, session_id, 0x4252_4944);
                            return;
                        }
                    }
                }
                Ok(None) => {
                    let _ = core
                        .writer
                        .send(WireFrame {
                            kind: Kind::HalfClose,
                            session_id,
                            body: Vec::new(),
                        })
                        .await;
                    finish_outbound(&core, session_id);
                    return;
                }
                Err(EdgeError::Cancelled) => {
                    let _ = core
                        .writer
                        .send(WireFrame {
                            kind: Kind::Cancel,
                            session_id,
                            body: Vec::new(),
                        })
                        .await;
                    remove_route(&core, session_id);
                    return;
                }
                Err(EdgeError::Reset(code)) => {
                    let _ = core
                        .writer
                        .send(WireFrame {
                            kind: Kind::Reset,
                            session_id,
                            body: code.to_le_bytes().to_vec(),
                        })
                        .await;
                    remove_route(&core, session_id);
                    return;
                }
                Err(EdgeError::Closed | EdgeError::InvalidProtocol) => {
                    finish_outbound(&core, session_id);
                    return;
                }
            }
        }
    });
    register_task(&owner, task.abort_handle());
}

async fn dispatch(
    core: &Arc<Core>,
    accepted: &mpsc::Sender<TransportSession>,
    connections: &mpsc::Sender<ConnectionEvent>,
    egress: Option<&Arc<dyn NetworkEgress>>,
    frame: WireFrame,
) -> Result<(), &'static str> {
    match frame.kind {
        Kind::CreationRequest | Kind::CreationReply => {
            creation::dispatch(core, frame)?;
        }
        Kind::SignerRequest | Kind::SignerReply => {
            signer::dispatch(core, frame)?;
        }
        Kind::CollaboratorListen
        | Kind::CollaboratorListenReply
        | Kind::CollaboratorCredit
        | Kind::CollaboratorEnded
        | Kind::CollaboratorAddressRequest
        | Kind::CollaboratorAddressReply
        | Kind::CollaboratorKnown => {
            collaborator::dispatch(core, egress, frame)?;
        }
        Kind::Open => {
            let metadata: OpenMetadata =
                serde_json::from_slice(&frame.body).map_err(|_| "invalid open metadata")?;
            let waiting = core
                .pending
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&frame.session_id);
            if waiting.is_none() && Link::allocated_here(core, frame.session_id) {
                // The answer to an open whose caller already stopped waiting.
                // Reset it on the far side; it is not an incoming session.
                send_reset(core, frame.session_id, 0x4c41_5445);
                return Ok(());
            }
            let credited = collaborator::credited(&metadata.protocol);
            let (mut local, bridge) = TransportSession::pair(
                metadata.principal.clone(),
                metadata.principal,
                metadata.protocol,
                if credited {
                    collaborator::LOCAL_QUEUE
                } else {
                    DATA_FRAME_CAPACITY
                },
            );
            local.session_id = frame.session_id;
            local.connection_id = metadata.connection_id;
            local.path = metadata.path;
            let control = bridge.control();
            let route = Route::new(
                core,
                frame.session_id,
                bridge.send.clone(),
                control,
                credited,
            );
            let credit = route.credit.clone();
            core.routes
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .insert(frame.session_id, route);
            spawn_outbound_pump(Arc::clone(core), frame.session_id, bridge.receive, credit);
            if let Some(waiting) = waiting {
                // The caller stopped waiting between our lookup and now: the
                // same late answer, reset rather than half-left open.
                if let Err(Ok(local)) = waiting.send(Ok(local)) {
                    local.reset(0x4c41_5445);
                }
            } else {
                accepted
                    .send(local)
                    .await
                    .map_err(|_| "session receiver closed")?;
            }
        }
        Kind::OpenRequest => {
            let request: OpenRequest =
                serde_json::from_slice(&frame.body).map_err(|_| "invalid open request")?;
            let Some(egress) = egress.cloned() else {
                send_reset(core, frame.session_id, 0x4e4f_4547);
                return Ok(());
            };
            let owner = core.clone();
            let core = Arc::clone(core);
            let session_id = frame.session_id;
            // Held until the dial answers, so a Cancel from a gateway that
            // gave up can abort it (dropping the dial with it).
            let mut opening = owner
                .opening
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let task = core.runtime.clone().spawn(async move {
                let opened = egress.open(request.target, request.protocol).await;
                core.opening
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .remove(&session_id);
                match opened {
                    Ok(session) => {
                        if admit_with_id(&core, session_id, session).is_err() {
                            send_reset(&core, session_id, 0x4252_4944);
                        }
                    }
                    Err(_) => send_reset(&core, session_id, 0x4f50_454e),
                }
            });
            if !task.is_finished() {
                opening.insert(session_id, task.abort_handle());
            }
            drop(opening);
            register_task(&owner, task.abort_handle());
        }
        Kind::Data => {
            let (sender, credited) = core
                .routes
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .get(&frame.session_id)
                .map(|route| (route.inbound.clone(), route.credited.clone()))
                .unwrap_or_default();
            if let Some(queue) = credited {
                collaborator::deliver_credited(core, frame.session_id, queue, frame.body);
                return Ok(());
            }
            let Some(sender) = sender else {
                // A reset, cancellation, or local receiver drop may overtake a
                // payload already in the OS pipe. That closes this logical
                // stream, never the process-wide bridge used by every peer.
                send_reset(core, frame.session_id, 0x5354_414c);
                return Ok(());
            };
            if sender.send(frame.body).await.is_err() {
                reset_route(core, frame.session_id, 0x5243_5643);
                send_reset(core, frame.session_id, 0x5243_5643);
            }
        }
        Kind::HalfClose => {
            let mut routes = core
                .routes
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let remove = if let Some(route) = routes.get_mut(&frame.session_id) {
                route.inbound = None;
                route.credited = None;
                !route.outbound_open
            } else {
                false
            };
            if remove {
                routes.remove(&frame.session_id);
            }
        }
        Kind::Reset => {
            let code = frame
                .body
                .get(..8)
                .and_then(|bytes| bytes.try_into().ok())
                .map(u64::from_le_bytes)
                .unwrap_or_default();
            reset_route(core, frame.session_id, code);
            if let Some(waiting) = core
                .pending
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&frame.session_id)
            {
                let _ = waiting.send(Err(EdgeError::Reset(code)));
            }
        }
        Kind::Cancel => {
            if let Some(dial) = core
                .opening
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&frame.session_id)
            {
                dial.abort();
            }
            if let Some(route) = core
                .routes
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(&frame.session_id)
            {
                route.control.cancel();
            }
        }
        Kind::Connected => {
            let metadata: ConnectionMetadata =
                serde_json::from_slice(&frame.body).map_err(|_| "invalid connection metadata")?;
            connections
                .send(ConnectionEvent::Connected(metadata))
                .await
                .map_err(|_| "connection event receiver closed")?;
        }
        Kind::Disconnected => {
            connections
                .send(ConnectionEvent::Disconnected {
                    connection_id: frame.session_id,
                })
                .await
                .map_err(|_| "connection event receiver closed")?;
        }
    }
    Ok(())
}

/// A reset is never dropped for a full lane: the session it ends would
/// otherwise hold its slots on the other side until some deadline.
///
/// Only the authenticated bridge peer can provoke resets in bulk (Data for
/// routes the other side never had, for one), never a network stranger. A
/// reset that finds the lane full waits from a task holding one of
/// [`collaborator::RESET_PLACES`]; a peer that keeps provoking resets while
/// it stops reading runs out of places and loses the Link, rather than the
/// Agent holding one waiting task per frame. A peer that is still reading
/// drains the lane, so a legitimate burst never gets near the bound.
fn send_reset(core: &Arc<Core>, session_id: u64, code: u64) {
    let frame = WireFrame {
        kind: Kind::Reset,
        session_id,
        body: code.to_le_bytes().to_vec(),
    };
    match core.control.try_send(frame) {
        Ok(()) => {}
        Err(mpsc::error::TrySendError::Full(frame)) => {
            match core.collaborator.reset_places.take() {
                Some(place) => collaborator::send_holding(core, frame, place),
                None => {
                    tracing::warn!("bridge: resets are not being read; closing");
                    close(core);
                }
            }
        }
        Err(mpsc::error::TrySendError::Closed(_)) => {}
    }
}

fn reset_route(core: &Arc<Core>, session_id: u64, code: u64) {
    if let Some(route) = core
        .routes
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(&session_id)
    {
        route.control.reset(code);
    }
}

fn remove_route(core: &Arc<Core>, session_id: u64) {
    core.routes
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .remove(&session_id);
}

fn finish_outbound(core: &Arc<Core>, session_id: u64) {
    let mut routes = core
        .routes
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let remove = if let Some(route) = routes.get_mut(&session_id) {
        route.outbound_open = false;
        !route.receiving()
    } else {
        false
    };
    if remove {
        routes.remove(&session_id);
    }
}

fn fail_all(core: &Arc<Core>, code: u64) {
    let routes = std::mem::take(
        &mut *core
            .routes
            .lock()
            .unwrap_or_else(|error| error.into_inner()),
    );
    for (_, route) in routes {
        route.control.reset(code);
    }
    let pending = std::mem::take(
        &mut *core
            .pending
            .lock()
            .unwrap_or_else(|error| error.into_inner()),
    );
    for (_, waiting) in pending {
        let _ = waiting.send(Err(EdgeError::Reset(code)));
    }
}

struct ReaderShutdown {
    core: Arc<Core>,
}

impl ReaderShutdown {
    fn new(core: Arc<Core>) -> Self {
        Self { core }
    }
}

impl Drop for ReaderShutdown {
    fn drop(&mut self) {
        close(&self.core);
    }
}

fn close(core: &Arc<Core>) {
    {
        let _guard = core
            .current
            .write()
            .unwrap_or_else(|error| error.into_inner());
        if core.closed.swap(true, Ordering::AcqRel) {
            return;
        }
    }
    let tasks = std::mem::take(&mut *core.tasks.lock().unwrap_or_else(|e| e.into_inner()));
    for task in tasks {
        task.abort();
    }
    core.opening
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
    core.creation.close();
    core.signer.close();
    collaborator::close(core);
    fail_all(core, 0x4252_4944);
}

#[cfg(test)]
fn write_wire(writer: &mut impl Write, frame: WireFrame) -> std::io::Result<()> {
    let cap = match frame.kind {
        Kind::Data => DATA_CHUNK,
        _ => MAX_CONTROL,
    };
    if frame.body.len() > cap {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "bridge frame exceeds its bound",
        ));
    }
    let mut header = [0u8; HEADER_LEN];
    header[..4].copy_from_slice(&MAGIC);
    header[4] = WIRE_VERSION;
    header[5] = frame.kind as u8;
    header[6..14].copy_from_slice(&frame.session_id.to_le_bytes());
    header[14..18].copy_from_slice(&(frame.body.len() as u32).to_le_bytes());
    writer.write_all(&header)?;
    writer.write_all(&frame.body)?;
    writer.flush()
}

#[cfg(test)]
fn read_wire(reader: &mut impl Read) -> std::io::Result<WireFrame> {
    let mut header = [0u8; HEADER_LEN];
    reader.read_exact(&mut header)?;
    if header[..4] != MAGIC || header[4] != WIRE_VERSION {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "bridge framing/version mismatch",
        ));
    }
    let kind = Kind::parse(header[5])?;
    let session_id = u64::from_le_bytes(header[6..14].try_into().expect("fixed session id"));
    let body_len =
        u32::from_le_bytes(header[14..18].try_into().expect("fixed body length")) as usize;
    let cap = if kind == Kind::Data {
        DATA_CHUNK
    } else {
        MAX_CONTROL
    };
    if body_len > cap {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "bridge frame declared an oversized body",
        ));
    }
    let mut body = vec![0; body_len];
    reader.read_exact(&mut body)?;
    Ok(WireFrame {
        kind,
        session_id,
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use koru_device::cloud::{CloudId, CloudPrincipalV1, CloudReplicaPrincipalV1};
    use koru_device::{DeviceId, RelationshipId, ReplicationEndpointSecret};
    use koru_network_edge::{DevicePrincipal, PathKind, ProtocolToken};

    fn principal() -> NetworkPrincipal {
        DevicePrincipal {
            device_id: DeviceId::new(),
            relationship_id: RelationshipId::new(),
            endpoint_id: ReplicationEndpointSecret::generate().endpoint_id(),
            authorization_revision: 4,
        }
        .into()
    }

    fn cloud_id(byte: u8) -> CloudId {
        let mut bytes = [byte; 16];
        bytes[6] = 0x40 | (bytes[6] & 0x0f);
        bytes[8] = 0x80 | (bytes[8] & 0x3f);
        CloudId::from_bytes(bytes)
    }

    fn dataset() -> CloudReplicaPrincipalV1 {
        CloudReplicaPrincipalV1::Workspace {
            workspace_id: cloud_id(0x44),
            incarnation_id: cloud_id(0x55),
            logical_replica_id: cloud_id(0x66),
        }
    }

    fn cloud_principal() -> NetworkPrincipal {
        CloudPrincipalV1 {
            version: 1,
            permit_id: cloud_id(0x11).as_uuid(),
            account_id: cloud_id(0x22),
            profile_id: cloud_id(0x33),
            dataset: dataset(),
            client_endpoint_id: ReplicationEndpointSecret::generate().endpoint_id(),
            worker_endpoint_id: ReplicationEndpointSecret::generate().endpoint_id(),
            credential_id: cloud_id(0x77),
            authorization_version: 3,
            membership_epoch: 4,
            cloud_access_epoch: 5,
            authority_workspace_id: cloud_id(0x88),
            authority_workspace_incarnation_id: cloud_id(0x99),
            control_session_id: cloud_id(0xaa).as_uuid(),
            account_generation: 2,
            session_generation: 1,
            expires_at_seconds: 1_800_000_000,
            credential_issued_at_seconds: None,
        }
        .into()
    }

    async fn links() -> (Link, Link) {
        links_with_egress(None).await
    }

    async fn links_with_egress(egress: Option<Arc<dyn NetworkEgress>>) -> (Link, Link) {
        let (agent_stream, gateway_stream) = tokio::io::duplex(DATA_CHUNK * 2);
        (
            Link::attach(agent_stream, Side::Agent, egress).unwrap(),
            Link::attach(gateway_stream, Side::Gateway, None).unwrap(),
        )
    }

    /// Answers every open by handing back one half of a local pair, and keeps
    /// the target it was asked for so a test can prove the union survived the
    /// crossing rather than being flattened into a device id.
    #[derive(Clone, Default)]
    struct RecordingEgress {
        targets: Arc<Mutex<Vec<NetworkTarget>>>,
        /// The far halves of the pairs this egress answered with. Dropping one
        /// would half-close its stream immediately, so the fake keeps them for
        /// as long as the test does.
        held: Arc<Mutex<Vec<TransportSession>>>,
    }

    impl NetworkEgress for RecordingEgress {
        fn open(
            &self,
            target: NetworkTarget,
            protocol: ProtocolToken,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<TransportSession, EdgeError>> + Send + '_>,
        > {
            let principal = match &target {
                NetworkTarget::Device { .. } => principal(),
                NetworkTarget::Cloud { .. } => cloud_principal(),
                NetworkTarget::Collaborator { address } => NetworkPrincipal::Collaborator {
                    collaborator: koru_network_edge::CollaboratorPrincipal {
                        endpoint_id: address.endpoint_id,
                    },
                },
            };
            let (held, opened) =
                TransportSession::pair(principal.clone(), principal, protocol, DATA_FRAME_CAPACITY);
            self.targets
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(target);
            self.held
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .push(held);
            Box::pin(async move { Ok(opened) })
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn lifecycle_frames_survive_a_saturated_data_lane() {
        let (writer, _outgoing) = mpsc::channel(WRITE_CAPACITY);
        let (control, mut controls) = mpsc::channel(CONTROL_CAPACITY);
        for session_id in 0..WRITE_CAPACITY as u64 {
            writer
                .try_send(WireFrame {
                    kind: Kind::Data,
                    session_id,
                    body: vec![0],
                })
                .unwrap();
        }
        assert!(writer.try_reserve().is_err());
        let (_accepted_tx, accepted_rx) = mpsc::channel(SESSION_CAPACITY);
        let (_connection_tx, connection_rx) = mpsc::channel(SESSION_CAPACITY);
        let core = Arc::new(Core {
            tasks: Mutex::new(Vec::new()),
            side: Side::Gateway,
            current: RwLock::new(()),
            creation: creation::State::new().0,
            collaborator: collaborator::State::new(),
            signer: signer::State::new(None),
            link_id: collaborator::next_owner(),
            egress: None,
            opening: Mutex::new(HashMap::new()),
            writer,
            control,
            routes: Arc::new(Mutex::new(HashMap::new())),
            pending: Arc::new(Mutex::new(HashMap::new())),
            next_session: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            runtime: tokio::runtime::Handle::current(),
        });
        let link = Link {
            _lifetime: Arc::new(Lifetime(core.clone())),
            core,
            accepted: Arc::new(tokio::sync::Mutex::new(accepted_rx)),
            connections: Arc::new(tokio::sync::Mutex::new(connection_rx)),
        };
        let connection = ConnectionMetadata {
            connection_id: 44,
            principal: principal(),
            path: PathMetadata {
                kind: PathKind::Direct,
                outbound: true,
                selected_is_ip: false,
            },
        };

        NetworkIngress::connected(&link, connection).unwrap();
        NetworkIngress::disconnected(&link, 44);

        assert_eq!(controls.try_recv().unwrap().kind, Kind::Connected);
        assert_eq!(controls.try_recv().unwrap().kind, Kind::Disconnected);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn poisoned_route_state_does_not_disable_the_bridge() {
        let (agent, gateway) = links().await;
        let routes = Arc::clone(&agent.core.routes);
        let _ = std::panic::catch_unwind(move || {
            let _guard = routes.lock().unwrap();
            panic!("poison bridge routes for the regression test");
        });
        let (_peer, admitted) = TransportSession::pair(
            principal(),
            principal(),
            ProtocolToken::parse("koru/replication/1").unwrap(),
            DATA_FRAME_CAPACITY,
        );

        agent.admit(admitted).unwrap();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), gateway.accepted())
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn opaque_bytes_cross_both_directions_and_half_close() {
        let (agent, gateway) = links().await;
        let protocol = ProtocolToken::parse("koru/replication/1").unwrap();
        let (mut peer, mut admitted) =
            TransportSession::pair(principal(), principal(), protocol, DATA_FRAME_CAPACITY);
        admitted.connection_id = 91;
        admitted.path = PathMetadata {
            kind: PathKind::Direct,
            outbound: false,
            selected_is_ip: false,
        };
        agent.admit(admitted).unwrap();
        let mut received = gateway.accepted().await.unwrap();
        assert_eq!(received.connection_id, 91);
        assert_eq!(received.path.kind, PathKind::Direct);

        peer.send.send(vec![1, 2, 3]).await.unwrap();
        assert_eq!(received.receive.recv().await.unwrap(), Some(vec![1, 2, 3]));
        received.send.send(vec![4, 5]).await.unwrap();
        assert_eq!(peer.receive.recv().await.unwrap(), Some(vec![4, 5]));

        drop(peer.send);
        assert_eq!(received.receive.recv().await.unwrap(), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reset_is_terminal_and_payload_is_never_replayed() {
        let (agent, gateway) = links().await;
        let (peer, admitted) = TransportSession::pair(
            principal(),
            principal(),
            ProtocolToken::parse("koru/replication/1").unwrap(),
            DATA_FRAME_CAPACITY,
        );
        agent.admit(admitted).unwrap();
        let mut received = gateway.accepted().await.unwrap();
        peer.reset(77);
        drop(peer);
        assert_eq!(received.receive.recv().await, Err(EdgeError::Reset(77)));
        assert!(matches!(
            received.receive.recv().await,
            Ok(None) | Err(EdgeError::Reset(77))
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_closed_logical_receiver_does_not_kill_the_process_bridge() {
        let (agent, gateway) = links().await;
        let protocol = ProtocolToken::parse("koru/replication/1").unwrap();
        let (first_peer, first_admitted) = TransportSession::pair(
            principal(),
            principal(),
            protocol.clone(),
            DATA_FRAME_CAPACITY,
        );
        agent.admit(first_admitted).unwrap();
        let first_received = gateway.accepted().await.unwrap();

        // The protocol task completed and dropped its receiver while a payload
        // was already on the way. This is a stream teardown race, not a reason
        // to terminate the one bridge carrying every later peer and session.
        drop(first_received);
        first_peer.send.send(vec![1, 2, 3]).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;

        let connection = ConnectionMetadata {
            connection_id: 92,
            principal: principal(),
            path: PathMetadata {
                kind: PathKind::Relay,
                outbound: true,
                selected_is_ip: false,
            },
        };
        NetworkIngress::connected(&agent, connection.clone()).unwrap();
        let event = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            gateway.connection_event(),
        )
        .await
        .expect("the bridge stopped forwarding connection events")
        .expect("the bridge connection-event receiver closed");
        assert_eq!(event, ConnectionEvent::Connected(connection));

        let (mut second_peer, second_admitted) =
            TransportSession::pair(principal(), principal(), protocol, DATA_FRAME_CAPACITY);
        agent.admit(second_admitted).unwrap();
        let second_received =
            tokio::time::timeout(std::time::Duration::from_secs(1), gateway.accepted())
                .await
                .expect("the bridge stopped accepting logical sessions")
                .expect("the bridge reader exited");
        second_received.send.send(vec![4, 5, 6]).await.unwrap();
        assert_eq!(
            second_peer.receive.recv().await.unwrap(),
            Some(vec![4, 5, 6])
        );
        assert!(!agent.is_closed());
        assert!(!gateway.is_closed());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn fully_half_closed_sessions_release_their_routes() {
        let (agent, gateway) = links().await;
        let (peer, admitted) = TransportSession::pair(
            principal(),
            principal(),
            ProtocolToken::parse("koru/replication/1").unwrap(),
            DATA_FRAME_CAPACITY,
        );
        agent.admit(admitted).unwrap();
        let received = gateway.accepted().await.unwrap();
        drop(peer);
        drop(received);

        tokio::time::timeout(std::time::Duration::from_secs(1), async {
            loop {
                if agent.core.routes.lock().unwrap().is_empty()
                    && gateway.core.routes.lock().unwrap().is_empty()
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("fully closed logical sessions leaked bridge routes");
    }

    /// **Both principal arms cross unchanged.** The bridge carries the union
    /// rather than a device id, so a Cloud session admitted on one side arrives
    /// as a Cloud session on the other — the gateway must be able to refuse it
    /// from the peer path, which it cannot do if the arm was lost in transit.
    #[tokio::test(flavor = "multi_thread")]
    async fn both_principal_arms_survive_the_bridge() {
        let (agent, gateway) = links().await;

        let (_device_peer, device_admitted) = TransportSession::pair(
            principal(),
            principal(),
            ProtocolToken::parse("koru/replication/1").unwrap(),
            DATA_FRAME_CAPACITY,
        );
        agent.admit(device_admitted).unwrap();
        let received = gateway.accepted().await.unwrap();
        assert!(received.principal.device().is_some());

        let cloud = cloud_principal();
        let (_cloud_peer, cloud_admitted) = TransportSession::pair(
            cloud.clone(),
            cloud.clone(),
            ProtocolToken::parse("koru-cloud-content-v1").unwrap(),
            DATA_FRAME_CAPACITY,
        );
        agent.admit(cloud_admitted).unwrap();
        let received = gateway.accepted().await.unwrap();
        assert_eq!(received.principal, cloud);
        assert_eq!(received.protocol.as_str(), "koru-cloud-content-v1");
    }

    /// **Both target arms cross unchanged**, and a Cloud target carries no
    /// socket, issuer or credential — only the permit id and the dataset the
    /// Agent will resolve against its own live permit.
    #[tokio::test(flavor = "multi_thread")]
    async fn both_target_arms_survive_the_bridge() {
        let egress = Arc::new(RecordingEgress::default());
        let (_agent, gateway) = links_with_egress(Some(egress.clone())).await;

        let device_id = DeviceId::new();
        let opened = gateway
            .open(
                NetworkTarget::Device { device_id },
                ProtocolToken::parse("koru/replication/1").unwrap(),
            )
            .await
            .expect("the device target opens");
        assert!(opened.principal.device().is_some());

        let permit_id = cloud_id(0x11).as_uuid();
        let opened = gateway
            .open(
                NetworkTarget::Cloud {
                    permit_id,
                    dataset: dataset(),
                },
                ProtocolToken::parse("koru-cloud-content-v1").unwrap(),
            )
            .await
            .expect("the Cloud target opens");
        assert!(opened.principal.cloud().is_some());

        let targets = egress
            .targets
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        assert_eq!(
            targets,
            vec![
                NetworkTarget::Device { device_id },
                NetworkTarget::Cloud {
                    permit_id,
                    dataset: dataset()
                },
            ]
        );
    }

    /// A frame stamped with the previous wire version stops the reader, the
    /// same way a corrupt header already did. Version 2 is not negotiated
    /// frame by frame; it is refused at registration and, if a frame still
    /// arrives, here.
    #[test]
    fn a_version_one_frame_header_is_refused() {
        let mut encoded = Vec::new();
        write_wire(
            &mut encoded,
            WireFrame {
                kind: Kind::Data,
                session_id: 3,
                body: vec![9, 9, 9],
            },
        )
        .unwrap();
        assert_eq!(encoded[4], WIRE_VERSION);
        assert!(read_wire(&mut encoded.as_slice()).is_ok());

        let mut previous = encoded.clone();
        previous[4] = WIRE_VERSION - 1;
        let error = read_wire(&mut previous.as_slice())
            .err()
            .expect("a version-1 frame is refused");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    /// Unknown fields and unknown variants close admission rather than
    /// selecting the other arm of the union (HOST-CONTROL §3).
    #[test]
    fn unknown_open_fields_and_variants_are_refused() {
        let metadata = OpenMetadata {
            principal: cloud_principal(),
            protocol: ProtocolToken::parse("koru-cloud-content-v1").unwrap(),
            path: PathMetadata {
                kind: PathKind::Direct,
                outbound: false,
                selected_is_ip: false,
            },
            connection_id: 7,
        };
        let mut encoded: serde_json::Value = serde_json::to_value(&metadata).unwrap();
        assert!(serde_json::from_value::<OpenMetadata>(encoded.clone()).is_ok());
        encoded["lease_id"] = serde_json::json!("00000000-0000-4000-8000-000000000000");
        assert!(serde_json::from_value::<OpenMetadata>(encoded).is_err());

        let request = OpenRequest {
            target: NetworkTarget::Cloud {
                permit_id: cloud_id(0x11).as_uuid(),
                dataset: dataset(),
            },
            protocol: ProtocolToken::parse("koru-cloud-content-v1").unwrap(),
        };
        let mut encoded: serde_json::Value = serde_json::to_value(&request).unwrap();
        assert!(serde_json::from_value::<OpenRequest>(encoded.clone()).is_ok());
        encoded["target"]["kind"] = serde_json::json!("worker");
        assert!(serde_json::from_value::<OpenRequest>(encoded).is_err());
    }
}
