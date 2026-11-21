// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::presence::{capture::CapturedLocation, received::ReceivedDocument};
use crate::store::presence::ReplicaLease;
use koru_api_client::{
    Client,
    sync::presence::{Event, PresenceConnection},
};
use koru_store_core::presence::envelope::SourceMeta;
use koru_store_core::{DocumentId as StoreDocumentId, WorkspaceId as StoreWorkspaceId};
use std::{
    net::{Shutdown, TcpStream},
    sync::{Condvar, Mutex},
    time::{Duration, Instant},
};

const READ: Duration = Duration::from_millis(50);
const HEARTBEAT: Duration = Duration::from_secs(5);
const JOIN_TIMEOUT: Duration = Duration::from_secs(15);

#[cfg(test)]
mod tests;

#[derive(Clone)]
pub(super) struct Ready {
    pub(super) source: PublicationSource,
    pub(super) metadata: Arc<SourceMeta>,
}
#[derive(Clone)]
pub(super) struct Pending {
    source: PublicationSource,
    privacy: u64,
    payload: Option<Arc<Presence>>,
    lease: Option<(PresenceScope, ReplicaLease)>,
    closed: Arc<AtomicBool>,
    current: Arc<AtomicU64>,
    /// The window's mouse-pointer setting, read again as the packet leaves:
    /// a pointer captured before the setting was turned off never goes out,
    /// whether it was queued or is the heartbeat's repeat.
    pointer_shared: Arc<AtomicBool>,
    /// The window's pointer withdrawals so far, and how many there had been
    /// when this packet was made: a packet older than the last withdrawal
    /// (the mouse left the page or the window, the window lost focus) never
    /// carries its pointer out, queued or repeated by the heartbeat.
    pointer_epochs: Arc<AtomicU64>,
    pointer_epoch: u64,
}
impl Pending {
    pub(super) fn location(
        source: PublicationSource,
        privacy: u64,
        location: CapturedLocation,
        extras: Extras,
        shared: &Lifetimes,
    ) -> Self {
        let lease = matches!(
            location.payload,
            PresenceV1::Text { .. } | PresenceV1::Blocks { .. }
        )
        .then_some((location.scope, location.lease));
        Self {
            source,
            privacy,
            payload: Some(Arc::new(extras.over(location.payload))),
            lease,
            closed: shared.closed.clone(),
            current: shared.privacy.clone(),
            pointer_shared: shared.pointer_shared.clone(),
            pointer_epochs: shared.pointer_epochs.clone(),
            pointer_epoch: shared.pointer_epochs.load(Ordering::Acquire),
        }
    }
    /// The same location with other extras (a scroll, a pointer move, a
    /// follow target): its lease and privacy stand as they were captured.
    pub(super) fn with_extras(&self, extras: Extras) -> Option<Self> {
        let selection = self.payload.as_ref()?.selection.clone();
        Some(Self {
            payload: Some(Arc::new(extras.over(selection))),
            pointer_epoch: self.pointer_epochs.load(Ordering::Acquire),
            ..self.clone()
        })
    }
    /// A state that claims no position: online, looking elsewhere, perhaps
    /// following someone. It needs no replica lease.
    pub(super) fn state(
        source: PublicationSource,
        privacy: u64,
        state: Presence,
        shared: &Lifetimes,
    ) -> Self {
        Self {
            source,
            privacy,
            payload: Some(Arc::new(state)),
            lease: None,
            closed: shared.closed.clone(),
            current: shared.privacy.clone(),
            pointer_shared: shared.pointer_shared.clone(),
            pointer_epochs: shared.pointer_epochs.clone(),
            pointer_epoch: shared.pointer_epochs.load(Ordering::Acquire),
        }
    }
    /// What leaves now: the payload, without its pointer once the setting
    /// is off.
    pub(super) fn outgoing(&self) -> Option<Presence> {
        let mut state = (**self.payload.as_ref()?).clone();
        if !self.pointer_shared.load(Ordering::Acquire)
            || self.pointer_epochs.load(Ordering::Acquire) != self.pointer_epoch
        {
            state.pointer = None;
        }
        Some(state)
    }
    pub(super) fn clear(source: PublicationSource, privacy: u64, shared: &Lifetimes) -> Self {
        Self {
            source,
            privacy,
            payload: None,
            lease: None,
            closed: shared.closed.clone(),
            current: shared.privacy.clone(),
            pointer_shared: shared.pointer_shared.clone(),
            pointer_epochs: shared.pointer_epochs.clone(),
            pointer_epoch: shared.pointer_epochs.load(Ordering::Acquire),
        }
    }
    fn online(source: PublicationSource, privacy: u64, shared: &Lifetimes) -> Self {
        Self::state(source, privacy, Presence::online(), shared)
    }
    fn current(&self) -> bool {
        self.stale_because().is_none()
    }
    /// Why this packet may no longer leave, as the sentence the log says;
    /// `None` while it may. Each is a packet made obsolete, never one that
    /// is owed: a newer packet, or the window's own Clear, says what is true.
    fn stale_because(&self) -> Option<&'static str> {
        if self.closed.load(Ordering::Acquire) {
            return Some("a presence publication was dropped: its window closed");
        }
        if self.current.load(Ordering::Acquire) != self.privacy {
            return Some("a presence publication was dropped: a newer one replaced it");
        }
        if self.lease.as_ref().is_some_and(|(scope, lease)| {
            !lease.is_current_for(
                StoreWorkspaceId::from_uuid(scope.workspace),
                StoreDocumentId::from_uuid(scope.document),
            )
        }) {
            return Some(
                "a presence publication was dropped: its position is no longer vouched for",
            );
        }
        None
    }
    /// A Clear the room has already been told: the last thing said there
    /// came from the same source at this privacy or a later one. The client
    /// refuses such a Clear as stale, so it is not offered. This is the
    /// window's Clear after a join, whose own Clear at the same privacy the
    /// worker already sent: it was refused on every page opening and logged
    /// as a publication that no longer matched its room.
    fn already_said(&self, last: Option<&Pending>) -> bool {
        self.payload.is_none()
            && last.is_some_and(|last| last.source == self.source && last.privacy >= self.privacy)
    }
    fn send(
        &self,
        connection: &mut PresenceConnection,
        shared: &Shared,
    ) -> koru_store_core::Result<()> {
        let candidate = match self.outgoing() {
            Some(payload) => self.source.selection(self.privacy, payload),
            None => self.source.clear(self.privacy),
        };
        connection.publish_if_current(candidate, || {
            self.current() && !shared.stop.load(Ordering::Acquire)
        })
    }
}
#[derive(Default)]
pub(super) struct PendingRoom {
    clear: Option<Pending>,
    latest: Option<Pending>,
}
impl PendingRoom {
    pub(super) fn insert(&mut self, pending: Pending) {
        if self
            .clear
            .as_ref()
            .or(self.latest.as_ref())
            .is_some_and(|old| old.source != pending.source)
        {
            self.clear = None;
            self.latest = None;
        }
        if pending.payload.is_none() {
            if self
                .latest
                .as_ref()
                .is_some_and(|old| old.privacy < pending.privacy)
            {
                self.latest = None;
            }
            if self
                .clear
                .as_ref()
                .is_none_or(|old| old.privacy <= pending.privacy)
            {
                self.clear = Some(pending);
            }
        } else {
            self.latest = Some(pending);
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub(super) fn latest(&self) -> Option<&Pending> {
        self.latest.as_ref()
    }
    fn take(self) -> impl Iterator<Item = Pending> {
        self.clear.into_iter().chain(self.latest)
    }
}
pub(super) struct Delivery {
    pub(super) ready: Option<Ready>,
    pub(super) snapshot: Arc<DocumentSnapshot>,
}
#[derive(Default)]
pub(super) struct Batch {
    pub(super) reset: bool,
    pub(super) deliveries: HashMap<PresenceScope, Delivery>,
}
#[derive(Default)]
struct Commands {
    desired: HashSet<PresenceScope>,
    pending: HashMap<PresenceScope, PendingRoom>,
    reentered: HashSet<PresenceScope>,
}
struct Shared {
    commands: Mutex<Commands>,
    signal: Condvar,
    output: Mutex<Batch>,
    abort: Mutex<Option<TcpStream>>,
    stop: AtomicBool,
    stopped: AtomicBool,
    ui_retry: AtomicBool,
    wake: Arc<dyn Fn() + Send + Sync>,
}
pub(super) struct Worker {
    shared: Arc<Shared>,
    completion: std::thread::JoinHandle<()>,
}
impl Worker {
    pub(super) fn start(
        window: PresenceId,
        client: Client,
        origin: Option<(String, Option<std::path::PathBuf>)>,
        lives: Lifetimes,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            commands: Mutex::new(Commands::default()),
            signal: Condvar::new(),
            output: Mutex::new(Batch::default()),
            abort: Mutex::new(None),
            stop: AtomicBool::new(false),
            stopped: AtomicBool::new(false),
            ui_retry: AtomicBool::new(false),
            wake,
        });
        let own = shared.clone();
        let completion = std::thread::Builder::new()
            .name("koru-presence".into())
            .spawn(move || {
                struct End(Arc<Shared>);
                impl Drop for End {
                    fn drop(&mut self) {
                        self.0.reset();
                        self.0.stopped.store(true, Ordering::Release);
                        (self.0.wake)();
                    }
                }
                let _end = End(own.clone());
                // Discover on the worker, never while drawing. This uses the
                // existing Agent-vouched sharing credential so the Store can
                // refresh signed self-appearance on Join. Keep the ordinary
                // reader if discovery fails; no permission check is bypassed.
                let client = match origin {
                    Some((segment, root)) => {
                        match crate::fromstore::profile_appearance_client(&segment, root.as_deref()) {
                            Ok(authorized) => authorized,
                            Err(error) => {
                                tracing::warn!(code = error.code().as_str(),
                                    "presence appearance connection unavailable; retaining ordinary reader");
                                client
                            }
                        }
                    }
                    None => client,
                };
                run(&own, window, client, &lives);
            })?;
        Ok(Self { shared, completion })
    }
    pub(super) fn submit(
        &self,
        desired: Option<&HashSet<PresenceScope>>,
        pending: &mut HashMap<PresenceScope, PendingRoom>,
        reentered: &mut HashSet<PresenceScope>,
    ) -> bool {
        let Ok(mut commands) = self.shared.commands.try_lock() else {
            self.shared.ui_retry.store(true, Ordering::Release);
            return false;
        };
        if let Some(desired) = desired {
            commands.desired = desired.clone();
            commands.pending.retain(|scope, _| desired.contains(scope));
        }
        commands.reentered.extend(reentered.drain());
        for (scope, room) in pending.drain() {
            if commands.desired.contains(&scope) {
                let target = commands.pending.entry(scope).or_default();
                for packet in room.take() {
                    target.insert(packet);
                }
            }
        }
        self.shared.signal.notify_one();
        true
    }
    pub(super) fn poll(&self) -> Option<Batch> {
        let mut output = match self.shared.output.try_lock() {
            Ok(output) => output,
            Err(std::sync::TryLockError::Poisoned(error)) => {
                self.shared.stop.store(true, Ordering::Release);
                let mut output = error.into_inner();
                output.reset = true;
                output.deliveries.clear();
                output
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                self.shared.ui_retry.store(true, Ordering::Release);
                return None;
            }
        };
        (output.reset || !output.deliveries.is_empty()).then(|| std::mem::take(&mut *output))
    }
    pub(super) fn stopped(&self) -> bool {
        self.completion.is_finished()
    }
    pub(super) fn stopping(&self) -> bool {
        self.shared.stop.load(Ordering::Acquire)
    }
    pub(super) fn stop(&self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.signal.notify_one();
        if let Ok(mut abort) = self.shared.abort.try_lock()
            && let Some(stream) = abort.take()
        {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}
impl Shared {
    fn reset(&self) {
        let mut out = self
            .output
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        out.reset = true;
        out.deliveries.clear();
        drop(out);
        (self.wake)();
    }
    fn deliver(&self, scope: PresenceScope, ready: Option<Ready>, received: &ReceivedDocument) {
        let Ok(commands) = self.commands.lock() else {
            return;
        };
        if !commands.desired.contains(&scope) {
            return;
        }
        let mut out = self
            .output
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        out.deliveries
            .retain(|scope, _| commands.desired.contains(scope));
        out.deliveries.insert(
            scope,
            Delivery {
                ready,
                snapshot: received.snapshot(),
            },
        );
        drop(out);
        drop(commands);
        (self.wake)();
    }
    fn take(
        &self,
    ) -> Option<(
        HashSet<PresenceScope>,
        HashMap<PresenceScope, PendingRoom>,
        HashSet<PresenceScope>,
    )> {
        let mut commands = self.commands.lock().ok()?;
        let result = (
            commands.desired.clone(),
            std::mem::take(&mut commands.pending),
            std::mem::take(&mut commands.reentered),
        );
        drop(commands);
        if self.ui_retry.swap(false, Ordering::AcqRel) {
            (self.wake)();
        }
        Some(result)
    }
}
struct Room {
    requested: Instant,
    ready: Option<Ready>,
    received: ReceivedDocument,
    last: Option<Pending>,
    heartbeat: Instant,
}

#[derive(Default)]
struct Refusals(HashMap<PresenceScope, (Option<Instant>, Duration)>);
impl Refusals {
    fn demand(&mut self, desired: &HashSet<PresenceScope>, reentered: HashSet<PresenceScope>) {
        self.0.retain(|scope, _| desired.contains(scope));
        for scope in reentered {
            self.0.remove(&scope);
        }
    }
    fn may_join(&self, scope: &PresenceScope, now: Instant) -> bool {
        self.0
            .get(scope)
            .is_none_or(|(retry, _)| retry.is_some_and(|retry| now >= retry))
    }
    fn refused(&mut self, scope: PresenceScope, terminal: bool, now: Instant) {
        let delay = self
            .0
            .get(&scope)
            .map_or(Duration::from_secs(1), |(_, delay)| {
                (*delay * 2).min(Duration::from_secs(16))
            });
        self.0
            .insert(scope, ((!terminal).then_some(now + delay), delay));
    }
    fn accepted(&mut self, scope: &PresenceScope) {
        self.0.remove(scope);
    }
}

/// **One INFO line per reason a window's presence went unsaid**, with how
/// many times it happened: the first at once, then at most one a minute per
/// reason across every window of the process, counting every occurrence
/// since that reason's last line. What made carets go missing is then in
/// the log, and a refusal repeated every frame is one line a minute. Fixed
/// sentences only: no name, no id, no content.
pub(in crate::presence) fn tally(what: &'static str) {
    static REASONS: Mutex<Tally> = Mutex::new(Tally(Vec::new()));
    let Ok(mut reasons) = REASONS.lock() else {
        return;
    };
    let count = reasons.note(what, Instant::now());
    drop(reasons);
    if let Some(count) = count {
        tracing::info!(target: "koru::presence", count, "{what}");
    }
}

/// Per reason: when its last line was written, and how many times it
/// happened since then.
struct Tally(Vec<(&'static str, Option<Instant>, u64)>);
impl Tally {
    const EVERY: Duration = Duration::from_secs(60);
    /// One more `what` at `now`: the count to write now, or `None` while
    /// its last line is less than a minute old.
    fn note(&mut self, what: &'static str, now: Instant) -> Option<u64> {
        let index = match self.0.iter().position(|(said, ..)| *said == what) {
            Some(index) => index,
            None => {
                self.0.push((what, None, 0));
                self.0.len() - 1
            }
        };
        let (_, at, since) = &mut self.0[index];
        *since += 1;
        if at.is_some_and(|at| now.duration_since(at) < Self::EVERY) {
            return None;
        }
        *at = Some(now);
        Some(std::mem::take(since))
    }
}

fn terminal_refusal(code: loro_protocol::protocol::JoinErrorCode, app: Option<&str>) -> bool {
    use koru_store_core::Code;
    // The local protocol carries no authoritative standing statement. Bare
    // authority/not-found/auth errors can reflect bridge or seed readiness;
    // only an unchanged malformed/unsupported request is terminal here.
    code == loro_protocol::protocol::JoinErrorCode::AppError
        && app == Some(Code::InvalidRequest.as_str())
}

/// When the worker opens its connection again after a failure: 1 s, doubling
/// to 16 s while failures follow each other, and back to 1 s once a room is
/// joined. Without the reset, a few membership changes (each one ends the
/// connection) left a healthy window waiting 16 s for presence to return.
struct Reconnect {
    wait: Duration,
}

impl Reconnect {
    const FIRST: Duration = Duration::from_secs(1);
    const MOST: Duration = Duration::from_secs(16);

    fn new() -> Self {
        Self { wait: Self::FIRST }
    }

    /// A failure at `now`: when to try again, and the wait grows.
    fn failed(&mut self, now: Instant) -> Instant {
        let at = now + self.wait;
        self.wait = (self.wait * 2).min(Self::MOST);
        at
    }

    /// The Store admitted a room on this connection: it works again.
    fn joined(&mut self) {
        self.wait = Self::FIRST;
    }
}

fn run(shared: &Shared, window: PresenceId, client: Client, lives: &Lifetimes) {
    let closed = lives.closed.clone();
    let privacy = lives.privacy.clone();
    let mut connection: Option<PresenceConnection> = None;
    let mut rooms: HashMap<PresenceScope, Room> = HashMap::new();
    let mut refusals = Refusals::default();
    let mut retry = Instant::now();
    let mut reconnect = Reconnect::new();
    while !shared.stop.load(Ordering::Acquire) && !closed.load(Ordering::Acquire) {
        let Some((desired, pending, reentered)) = shared.take() else {
            break;
        };
        let now = Instant::now();
        refusals.demand(&desired, reentered);
        if connection.is_none() {
            if desired.is_empty() || now < retry {
                let Ok(commands) = shared.commands.lock() else {
                    break;
                };
                drop(shared.signal.wait_timeout(commands, READ));
                continue;
            }
            // The existing API client renews discovery only on reconnect.
            // Healthy presence never polls HTTP or walks a document.
            let opened = client.status().and_then(|_| {
                PresenceConnection::open_cancellable(
                    &client.store().discovery(),
                    window,
                    Duration::from_secs(5),
                    || shared.stop.load(Ordering::Acquire) || closed.load(Ordering::Acquire),
                    |stream| {
                        let mut abort = shared
                            .abort
                            .lock()
                            .unwrap_or_else(|error| error.into_inner());
                        if shared.stop.load(Ordering::Acquire) || closed.load(Ordering::Acquire) {
                            return false;
                        }
                        *abort = Some(stream);
                        true
                    },
                )
            });
            match opened {
                Ok(mut fresh) => {
                    if fresh.set_read_timeout(Some(READ)).is_err() {
                        retry = now + reconnect.wait;
                        continue;
                    }
                    *shared
                        .abort
                        .lock()
                        .unwrap_or_else(|error| error.into_inner()) = fresh.abort_handle();
                    connection = Some(fresh);
                }
                _ => {
                    retry = reconnect.failed(now);
                    continue;
                }
            }
        }
        if shared.stop.load(Ordering::Acquire) || closed.load(Ordering::Acquire) {
            break;
        }
        let Some(socket) = connection.as_mut() else {
            continue;
        };
        let step = step(
            shared,
            socket,
            &mut rooms,
            &mut refusals,
            &desired,
            pending,
            &closed,
            &privacy,
            lives,
            &mut reconnect,
            now,
        );
        if step.is_err() {
            connection.take();
            rooms.clear();
            *shared
                .abort
                .lock()
                .unwrap_or_else(|error| error.into_inner()) = None;
            shared.reset();
            retry = reconnect.failed(Instant::now());
        }
    }
    drop(connection);
}

fn step(
    shared: &Shared,
    socket: &mut PresenceConnection,
    rooms: &mut HashMap<PresenceScope, Room>,
    refusals: &mut Refusals,
    desired: &HashSet<PresenceScope>,
    pending: HashMap<PresenceScope, PendingRoom>,
    closed: &Arc<AtomicBool>,
    privacy: &Arc<AtomicU64>,
    lives: &Lifetimes,
    reconnect: &mut Reconnect,
    now: Instant,
) -> Result<(), ()> {
    if shared.stop.load(Ordering::Acquire) || closed.load(Ordering::Acquire) {
        return Err(());
    }
    let removed: Vec<_> = rooms
        .keys()
        .filter(|scope| !desired.contains(scope))
        .copied()
        .collect();
    for scope in removed {
        rooms.remove(&scope);
        socket
            .leave(StoreDocumentId::from_uuid(scope.document))
            .map_err(|_| ())?;
    }
    for scope in desired {
        if !rooms.contains_key(scope) && refusals.may_join(scope, now) {
            socket
                .join(
                    StoreWorkspaceId::from_uuid(scope.workspace),
                    StoreDocumentId::from_uuid(scope.document),
                )
                .map_err(|_| ())?;
            rooms.insert(
                *scope,
                Room {
                    requested: now,
                    ready: None,
                    received: ReceivedDocument::new(*scope),
                    last: None,
                    heartbeat: now + HEARTBEAT,
                },
            );
        }
    }
    for (scope, packets) in pending {
        let Some(room) = rooms.get_mut(&scope).filter(|room| room.ready.is_some()) else {
            // Made for a room of a connection that has since gone: the window
            // was reset with it and captures again for the new one.
            tally("a presence publication was dropped: its room is not joined on this connection");
            continue;
        };
        for packet in packets.take() {
            if let Some(why) = packet.stale_because() {
                tally(why);
                continue;
            }
            if packet.already_said(room.last.as_ref()) {
                continue;
            }
            match packet.send(socket, shared) {
                Ok(()) => {
                    room.last = Some(if packet.payload.is_none() {
                        Pending::online(packet.source, packet.privacy, lives)
                    } else {
                        packet
                    });
                    room.heartbeat = now + HEARTBEAT;
                }
                Err(error) if error.code() == koru_store_core::Code::InvalidRequest => {
                    tally("a presence publication was not sent: it no longer matched the room");
                }
                Err(_) => return Err(()),
            }
        }
    }
    for (scope, room) in rooms.iter_mut() {
        if room.ready.is_none() && now.duration_since(room.requested) >= JOIN_TIMEOUT {
            return Err(());
        }
        if room.received.maintain(now) {
            shared.deliver(*scope, room.ready.clone(), &room.received);
        }
        if now >= room.heartbeat
            && let Some(last) = room.last.clone()
        {
            let current = privacy.load(Ordering::Acquire);
            let packet = if last.privacy != current {
                Pending::clear(last.source, current, lives)
            } else if !last.current() {
                let previous = privacy
                    .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                        value.checked_add(1)
                    })
                    .map_err(|_| ())?;
                Pending::clear(last.source, previous + 1, lives)
            } else {
                last
            };
            match packet.send(socket, shared) {
                Ok(()) => {
                    room.last = Some(if packet.payload.is_none() {
                        Pending::online(packet.source, packet.privacy, lives)
                    } else {
                        packet
                    });
                    room.heartbeat = now + HEARTBEAT;
                }
                Err(error) if error.code() == koru_store_core::Code::InvalidRequest => {
                    tally("a repeated presence state was not sent: it no longer matched the room");
                    room.heartbeat = now + READ
                }
                Err(_) => return Err(()),
            }
        }
    }
    match socket.next_event().map_err(|_| ())? {
        Some(Event::Joined {
            document,
            allocation,
            source,
            ..
        }) => {
            let scope = PresenceScope {
                workspace: allocation.metadata.workspace.as_uuid(),
                document: document.as_uuid(),
            };
            let Some(room) = rooms.get_mut(&scope) else {
                return Ok(());
            };
            refusals.accepted(&scope);
            reconnect.joined();
            let ready = Ready {
                source,
                metadata: Arc::new(allocation.metadata),
            };
            // Admission itself establishes online/sequence0/privacy0. A raced
            // initial Clear retries from that exact state, never a fake ACK.
            room.last = Some(Pending::online(source, 0, lives));
            room.heartbeat = Instant::now() + READ;
            let current = privacy.load(Ordering::Acquire);
            let packet = if current > 0 {
                Pending::clear(source, current, lives)
            } else {
                Pending::online(source, 0, lives)
            };
            if packet.current() {
                match packet.send(socket, shared) {
                    Ok(()) => {
                        room.last = Some(Pending::online(source, current, lives));
                        room.heartbeat = Instant::now() + HEARTBEAT;
                    }
                    Err(error) if error.code() == koru_store_core::Code::InvalidRequest => {
                        tally("a presence Clear on joining a room was not sent");
                    }
                    Err(_) => return Err(()),
                }
            }
            room.ready = Some(ready.clone());
            shared.deliver(scope, Some(ready), &room.received);
        }
        Some(Event::Observation {
            document,
            observation,
        }) => {
            if let Some((scope, room)) = rooms
                .iter_mut()
                .find(|(scope, _)| scope.document == document.as_uuid())
            {
                if room
                    .received
                    .apply(observation, Instant::now())
                    .map_err(|_| ())?
                {
                    shared.deliver(*scope, room.ready.clone(), &room.received);
                }
            }
        }
        Some(Event::JoinRefused {
            document,
            code,
            app_code,
        }) => {
            if let Some(scope) = rooms
                .keys()
                .find(|scope| scope.document == document.as_uuid())
                .copied()
            {
                tally("a presence room join was refused; asked again after a pause");
                rooms.remove(&scope);
                refusals.refused(
                    scope,
                    terminal_refusal(code, app_code.as_deref()),
                    Instant::now(),
                );
            }
        }
        Some(Event::RoomProblem { .. }) => return Err(()),
        None => {}
    }
    Ok(())
}
