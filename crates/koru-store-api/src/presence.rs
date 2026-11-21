// SPDX-License-Identifier: MPL-2.0

//! **Presence**: who has a shared document open and where their caret and
//! selection are, relayed by this Store between its own windows and, over
//! each live session, to the other members' Stores.
//!
//! Ephemeral from end to end: nothing here is stored, acknowledged or
//! replayed after a restart. Identity is never a field a sender writes: a
//! window's is the placed local member the Store admits it as, a peer's is
//! the actor its live session proved. Positions are the CRDT's stable cursors
//! inside the payload ([`Presence`]), never numeric offsets.
//!
//! ```text
//! window ──%EPH Join/OwnRequest──► Hub ──ServerObservation──► other windows
//!                                   │ ▲
//!               LocalEvent (bcast)  ▼ │ RemotePresence::receive
//!                         LivePublisher   (kind 12 from the peer)
//!                               │
//!                               ▼ kind 12 to the peer (paced, coalesced)
//! ```
//!
//! **Sources and watchers.** A *source* is one window's presence in one
//! document (local) or one peer window's (remote). A *watcher* is a local
//! window joined to a document's presence room: it receives every other
//! source of that document, never its own. Per document at most
//! [`MAX_SESSIONS_PER_DOCUMENT`] sources, of which other members' never take
//! the last [`LOCAL_PLACES`] and one peer holds at most
//! [`PEER_SOURCES_PER_DOCUMENT`]; per connection (a window's, or a live
//! session's) at most [`MAX_SOURCES_PER_CONNECTION`]. Over a cap a new
//! source is refused, never evicted.
//!
//! **Ordering.** Each source's sequence only grows and its privacy
//! generation only grows through a Clear: an Update must carry the current
//! generation, a Clear a newer one, a Retire the current one. A frame that
//! fails that is stale and changes nothing, so an old sequence never revives
//! a caret. A retired source is gone: its handle names nothing afterwards.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use koru_store_core::collaboration::{Actor, Generation, MemberProfile};
use koru_store_core::ids::{DocumentId, WorkspaceId};
use koru_store_core::presence::envelope::{
    JoinAuth, LiveObservation, LiveOperation, OwnChange, OwnRequest, ServerObservation,
    SourceAllocation, SourceMeta,
};
use koru_store_core::presence::{
    MAX_SESSIONS_PER_DOCUMENT, MAX_SOURCES_PER_CONNECTION, Presence, PresenceId, Reads, View,
};
use loro_protocol::protocol::{BatchId, CrdtType, JoinErrorCode, Permission, ProtocolMessage};
use tokio::sync::{broadcast, mpsc};

use crate::auth::Caller;
use crate::rooms::{ConnectionId, QueuedFrame, Room, Subscription};
use crate::state::AppState;

#[cfg(test)]
mod tests;

/// The protocol a presence room speaks on the sync WebSocket.
pub const CRDT: CrdtType = CrdtType::LoroEphemeralStore;

/// A peer's presence frames this Store will look at, per live session: a
/// sustained rate and a burst. Over it a frame is dropped before it is
/// decoded, costing the session nothing else. An honest sender paces itself
/// at [`SEND_SPACING`], under this.
pub const RECEIVE_PER_SECOND: u32 = 60;
pub const RECEIVE_BURST: u32 = 120;

/// The least time between two presence frames a live session sends.
pub const SEND_SPACING: Duration = Duration::from_millis(20);

/// Presence frames waiting to go to one peer, after coalescing (an Update
/// replaces the waiting Update of the same source). Past it the queue is
/// rebuilt from what is present now.
pub const MAX_QUEUED: usize = 512;

/// A remote source that sent nothing for this long is retired. Its app
/// heartbeats every five seconds and the app hides a caret after fifteen;
/// this bounds what a peer that went quiet can leave behind.
pub const REMOTE_SILENCE: Duration = Duration::from_secs(60);

/// Sources one peer session may hold in one document: a person with a few
/// windows on it. One member cannot fill a page with carets.
pub const PEER_SOURCES_PER_DOCUMENT: usize = 4;

/// Places in each document kept for this device's own windows: other
/// members' sources together never take them.
pub const LOCAL_PLACES: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Key {
    owner: PresenceId,
    subscription: PresenceId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Origin {
    Local(ConnectionId),
    Remote,
}

/// Why a presence frame changed nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// Over the session's flood limit; not decoded.
    Flood,
    /// Not a well-formed presence frame.
    Malformed,
    /// For a document this side does not hold in the session's workspace.
    NotHeld,
    /// An old sequence, a wrong privacy generation, a duplicate admission
    /// or an admission whose subscription is not past the session's last.
    Stale,
    /// Names a source this sender does not own here.
    Unknown,
    /// A cap is reached.
    Capacity,
}

struct Source {
    origin: Origin,
    metadata: SourceMeta,
    sequence: u64,
    privacy: u64,
    /// The sequence of the Clear that set the current privacy generation.
    clear_sequence: u64,
    /// The last Update at the current privacy generation.
    latest: Option<(u64, Presence)>,
    heard: Instant,
}

impl Source {
    fn new(origin: Origin, metadata: SourceMeta, now: Instant) -> Self {
        Self {
            origin,
            metadata,
            sequence: 0,
            privacy: 0,
            clear_sequence: 0,
            latest: None,
            heard: now,
        }
    }

    /// The ordering rules, shared by local and remote sources. Returns
    /// whether the source retired.
    fn apply(&mut self, change: &OwnChange, now: Instant) -> Result<bool, Refused> {
        match change {
            OwnChange::Update {
                sequence,
                privacy,
                state,
            } if *sequence > self.sequence && *privacy == self.privacy => {
                self.sequence = *sequence;
                self.latest = Some((*sequence, state.clone()));
            }
            OwnChange::Clear { sequence, privacy }
                if *sequence > self.sequence && *privacy > self.privacy =>
            {
                self.sequence = *sequence;
                self.privacy = *privacy;
                self.clear_sequence = *sequence;
                self.latest = None;
            }
            OwnChange::Retire { sequence, privacy }
                if *sequence > self.sequence && *privacy == self.privacy =>
            {
                return Ok(true);
            }
            _ => return Err(Refused::Stale),
        }
        self.heard = now;
        Ok(false)
    }

    /// What a watcher that joins now needs to stand where this source is:
    /// its admission, the Clear that set its privacy generation, and its
    /// last Update, each valid after the one before.
    fn catch_up(&self, key: Key) -> Vec<ServerObservation> {
        let mut out = vec![ServerObservation::Admitted {
            owner: key.owner,
            subscription: key.subscription,
            metadata: self.metadata.clone(),
        }];
        if self.privacy > 0 {
            out.push(ServerObservation::Clear {
                owner: key.owner,
                subscription: key.subscription,
                sequence: self.clear_sequence,
                privacy: self.privacy,
            });
        }
        if let Some((sequence, state)) = &self.latest {
            out.push(ServerObservation::Update {
                owner: key.owner,
                subscription: key.subscription,
                sequence: *sequence,
                privacy: self.privacy,
                state: state.clone(),
            });
        }
        out
    }
}

fn observation(key: Key, change: &OwnChange) -> ServerObservation {
    match change {
        OwnChange::Update {
            sequence,
            privacy,
            state,
        } => ServerObservation::Update {
            owner: key.owner,
            subscription: key.subscription,
            sequence: *sequence,
            privacy: *privacy,
            state: state.clone(),
        },
        OwnChange::Clear { sequence, privacy } => ServerObservation::Clear {
            owner: key.owner,
            subscription: key.subscription,
            sequence: *sequence,
            privacy: *privacy,
        },
        OwnChange::Retire { .. } => ServerObservation::Retired {
            owner: key.owner,
            subscription: key.subscription,
        },
    }
}

struct Watcher {
    own: Key,
    sender: mpsc::UnboundedSender<QueuedFrame>,
    subscription: Arc<Subscription>,
    /// What the window said it reads of the payload (`JoinAuth`). An older
    /// app's window is sent every Update cut to what it reads: the first
    /// rung (before W16), or a member on a canvas as "away" (before W17).
    reads: Reads,
}

/// An Update cut to what `reads` understands; `None` when the observation
/// is already what it reads.
fn cut_for(reads: Reads, observation: &ServerObservation) -> Option<ServerObservation> {
    match observation {
        ServerObservation::Update {
            owner,
            subscription,
            sequence,
            privacy,
            state,
        } => {
            let cut = state.read_as(reads);
            (cut != *state).then(|| ServerObservation::Update {
                owner: *owner,
                subscription: *subscription,
                sequence: *sequence,
                privacy: *privacy,
                state: cut,
            })
        }
        _ => None,
    }
}

struct DocumentRoom {
    workspace: WorkspaceId,
    sources: BTreeMap<Key, Source>,
    watchers: HashMap<ConnectionId, Watcher>,
}

struct Connection {
    owner: PresenceId,
    rooms: HashMap<DocumentId, PresenceId>,
}

#[derive(Default)]
struct Inner {
    rooms: HashMap<DocumentId, DocumentRoom>,
    connections: HashMap<ConnectionId, Connection>,
    /// Remote sources per live session owner: (document, subscription).
    remote: HashMap<PresenceId, Vec<(DocumentId, PresenceId)>>,
}

/// A change to one of this device's own sources, for the live sessions.
/// `sequence` is the source's own, to tell a change already reflected in a
/// [`LocalSource`] snapshot from a newer one.
#[derive(Clone, Debug)]
pub enum LocalEvent {
    Admitted {
        workspace: WorkspaceId,
        document: DocumentId,
        window: PresenceId,
        source: PresenceId,
    },
    Changed {
        workspace: WorkspaceId,
        document: DocumentId,
        source: PresenceId,
        change: OwnChange,
    },
    Retired {
        workspace: WorkspaceId,
        document: DocumentId,
        source: PresenceId,
    },
}

/// One of this device's own sources as it stands now.
#[derive(Clone, Debug)]
pub struct LocalSource {
    pub document: DocumentId,
    pub window: PresenceId,
    pub source: PresenceId,
    pub sequence: u64,
    pub privacy: u64,
    pub latest: Option<Presence>,
}

/// Every presence source and watcher this Store holds. One lock, held only
/// for in-memory work and channel sends; never across a Store turn.
pub struct Hub {
    inner: Mutex<Inner>,
    events: broadcast::Sender<LocalEvent>,
}

impl Default for Hub {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            events: broadcast::channel(1024).0,
        }
    }
}

fn frame(document: DocumentId, observation: &ServerObservation) -> Option<Vec<u8>> {
    let update = observation.encode().ok()?;
    loro_protocol::encoding::encode(&ProtocolMessage::DocUpdate {
        crdt: CRDT,
        room_id: Room::Document(document).to_id(),
        updates: vec![update],
        batch_id: BatchId([0; 8]),
    })
    .ok()
}

impl DocumentRoom {
    /// To every watcher but the source's own window. A watcher whose
    /// connection has gone is dropped.
    fn deliver(&mut self, document: DocumentId, key: Key, observation: &ServerObservation) {
        let Some(bytes) = frame(document, observation) else {
            return;
        };
        // Cut once per kind of older reader present, not per watcher.
        let cut = |reads: Reads| {
            self.watchers
                .values()
                .any(|watcher| watcher.reads == reads)
                .then(|| cut_for(reads, observation))
                .flatten()
                .and_then(|cut| frame(document, &cut))
        };
        let first_rung = cut(Reads::FirstRung);
        let views = cut(Reads::Views);
        self.watchers.retain(|_, watcher| {
            let bytes = match (watcher.reads, &first_rung, &views) {
                (Reads::FirstRung, Some(cut), _) | (Reads::Views, _, Some(cut)) => cut,
                _ => &bytes,
            };
            watcher.own == key
                || watcher
                    .sender
                    .send(QueuedFrame::subscribed(
                        bytes.clone(),
                        &watcher.subscription,
                    ))
                    .is_ok()
        });
    }
}

impl Hub {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The live sessions' feed of this device's own sources. Subscribe
    /// before taking [`Self::local_sources`], so nothing falls between.
    pub fn subscribe(&self) -> broadcast::Receiver<LocalEvent> {
        self.events.subscribe()
    }

    /// This device's own sources in `workspace`, as they stand.
    pub fn local_sources(&self, workspace: WorkspaceId) -> Vec<LocalSource> {
        let Ok(inner) = self.inner.lock() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (document, room) in &inner.rooms {
            if room.workspace != workspace {
                continue;
            }
            for (key, source) in &room.sources {
                if matches!(source.origin, Origin::Local(_)) {
                    out.push(LocalSource {
                        document: *document,
                        window: source.metadata.window,
                        source: key.subscription,
                        sequence: source.sequence,
                        privacy: source.privacy,
                        latest: source.latest.as_ref().map(|(_, state)| state.clone()),
                    });
                }
            }
        }
        out
    }

    /// Whether a presence room for `document` exists here in `workspace`.
    fn holds_room(&self, workspace: WorkspaceId, document: DocumentId) -> bool {
        self.inner.lock().is_ok_and(|inner| {
            inner
                .rooms
                .get(&document)
                .is_some_and(|room| room.workspace == workspace)
        })
    }

    /// How many of `document`'s sources are other members' (tests).
    pub fn remote_sources(&self, document: DocumentId) -> usize {
        self.inner
            .lock()
            .ok()
            .and_then(|inner| {
                inner.rooms.get(&document).map(|room| {
                    room.sources
                        .values()
                        .filter(|source| source.origin == Origin::Remote)
                        .count()
                })
            })
            .unwrap_or(0)
    }

    /// How many sources (local and remote) `document` has: tests and the
    /// debug routes.
    pub fn sources(&self, document: DocumentId) -> usize {
        self.inner
            .lock()
            .ok()
            .and_then(|inner| inner.rooms.get(&document).map(|room| room.sources.len()))
            .unwrap_or(0)
    }

    /// Register a window's join. Answers the allocation, or why not. The
    /// reply and the catch-up go to the joiner before any later observation.
    /// A window that reads everything; `join` names what each one reads.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn join_local(
        &self,
        who: ConnectionId,
        sender: &mpsc::UnboundedSender<QueuedFrame>,
        subscription: Arc<Subscription>,
        workspace: WorkspaceId,
        document: DocumentId,
        metadata: SourceMeta,
        now: Instant,
    ) -> Result<(), Refused> {
        self.join_local_reading(
            who,
            sender,
            subscription,
            workspace,
            document,
            metadata,
            Reads::Canvas,
            now,
        )
    }

    /// [`Self::join_local`], for a window that reads everything (`views`)
    /// or only the first rung.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn join_local_as(
        &self,
        who: ConnectionId,
        sender: &mpsc::UnboundedSender<QueuedFrame>,
        subscription: Arc<Subscription>,
        workspace: WorkspaceId,
        document: DocumentId,
        metadata: SourceMeta,
        views: bool,
        now: Instant,
    ) -> Result<(), Refused> {
        let reads = if views {
            Reads::Canvas
        } else {
            Reads::FirstRung
        };
        self.join_local_reading(
            who,
            sender,
            subscription,
            workspace,
            document,
            metadata,
            reads,
            now,
        )
    }

    /// [`Self::join_local`], for a window that reads `reads` of the payload.
    #[allow(clippy::too_many_arguments)]
    fn join_local_reading(
        &self,
        who: ConnectionId,
        sender: &mpsc::UnboundedSender<QueuedFrame>,
        subscription: Arc<Subscription>,
        workspace: WorkspaceId,
        document: DocumentId,
        metadata: SourceMeta,
        reads: Reads,
        now: Instant,
    ) -> Result<(), Refused> {
        let mut inner = self.inner.lock().map_err(|_| Refused::Capacity)?;
        let inner = &mut *inner;
        // A second join of the same room replaces the first.
        if inner
            .connections
            .get(&who)
            .is_some_and(|connection| connection.rooms.contains_key(&document))
        {
            Self::leave_locked(inner, &self.events, who, document);
        }
        let connection = inner.connections.entry(who).or_insert_with(|| Connection {
            owner: PresenceId::new_v4(),
            rooms: HashMap::new(),
        });
        if connection.rooms.len() >= MAX_SOURCES_PER_CONNECTION {
            return Err(Refused::Capacity);
        }
        let room = inner.rooms.entry(document).or_insert_with(|| DocumentRoom {
            workspace,
            sources: BTreeMap::new(),
            watchers: HashMap::new(),
        });
        if room.workspace != workspace {
            return Err(Refused::NotHeld);
        }
        if room.sources.len() >= MAX_SESSIONS_PER_DOCUMENT {
            return Err(Refused::Capacity);
        }
        let key = Key {
            owner: connection.owner,
            subscription: PresenceId::new_v4(),
        };
        let allocation = SourceAllocation {
            receive_owner: key.owner,
            subscription: key.subscription,
            metadata: metadata.clone(),
        }
        .encode()
        .map_err(|_| Refused::Malformed)?;
        let reply = loro_protocol::encoding::encode(&ProtocolMessage::JoinResponseOk {
            crdt: CRDT,
            room_id: Room::Document(document).to_id(),
            // Presence publication, never document write: a Viewer is
            // present too.
            permission: Permission::Write,
            version: Vec::new(),
            extra: Some(allocation),
        })
        .map_err(|_| Refused::Malformed)?;
        let mut frames = vec![reply];
        for (other, source) in &room.sources {
            for observation in source.catch_up(*other) {
                let observation = cut_for(reads, &observation).unwrap_or(observation);
                frames.extend(frame(document, &observation));
            }
        }
        for bytes in frames {
            sender
                .send(QueuedFrame::subscribed(bytes, &subscription))
                .map_err(|_| Refused::Unknown)?;
        }
        let window = metadata.window;
        let admitted = ServerObservation::Admitted {
            owner: key.owner,
            subscription: key.subscription,
            metadata: metadata.clone(),
        };
        room.deliver(document, key, &admitted);
        room.sources
            .insert(key, Source::new(Origin::Local(who), metadata, now));
        room.watchers.insert(
            who,
            Watcher {
                own: key,
                sender: sender.clone(),
                subscription,
                reads,
            },
        );
        connection.rooms.insert(document, key.subscription);
        let _ = self.events.send(LocalEvent::Admitted {
            workspace,
            document,
            window,
            source: key.subscription,
        });
        Ok(())
    }

    /// A window's own change. The request must name the subscription this
    /// connection was allocated for this room: naming any other source,
    /// another window's or another member's, is refused.
    fn change_local(
        &self,
        who: ConnectionId,
        document: DocumentId,
        request: OwnRequest,
        now: Instant,
    ) -> Result<(), Refused> {
        let mut inner = self.inner.lock().map_err(|_| Refused::Unknown)?;
        let inner = &mut *inner;
        let connection = inner.connections.get(&who).ok_or(Refused::Unknown)?;
        if connection.rooms.get(&document) != Some(&request.subscription) {
            return Err(Refused::Unknown);
        }
        let key = Key {
            owner: connection.owner,
            subscription: request.subscription,
        };
        let room = inner.rooms.get_mut(&document).ok_or(Refused::Unknown)?;
        if !room
            .watchers
            .get(&who)
            .is_some_and(|watcher| watcher.subscription.is_current())
        {
            return Err(Refused::Unknown);
        }
        let source = room.sources.get_mut(&key).ok_or(Refused::Unknown)?;
        let retired = source.apply(&request.change, now)?;
        let workspace = room.workspace;
        room.deliver(document, key, &observation(key, &request.change));
        // A window that retires its own source still watches the others
        // until it leaves; its handle names nothing from now on.
        if retired {
            room.sources.remove(&key);
        }
        let _ = self.events.send(LocalEvent::Changed {
            workspace,
            document,
            source: key.subscription,
            change: request.change,
        });
        Ok(())
    }

    fn leave_locked(
        inner: &mut Inner,
        events: &broadcast::Sender<LocalEvent>,
        who: ConnectionId,
        document: DocumentId,
    ) {
        let Some(connection) = inner.connections.get_mut(&who) else {
            return;
        };
        let Some(subscription) = connection.rooms.remove(&document) else {
            return;
        };
        let key = Key {
            owner: connection.owner,
            subscription,
        };
        if let Some(room) = inner.rooms.get_mut(&document) {
            room.watchers.remove(&who);
            if room.sources.remove(&key).is_some() {
                room.deliver(
                    document,
                    key,
                    &ServerObservation::Retired {
                        owner: key.owner,
                        subscription: key.subscription,
                    },
                );
                let _ = events.send(LocalEvent::Retired {
                    workspace: room.workspace,
                    document,
                    source: subscription,
                });
            }
        }
        Self::forget_empty(inner, document);
    }

    fn forget_empty(inner: &mut Inner, document: DocumentId) {
        if inner
            .rooms
            .get(&document)
            .is_some_and(|room| room.sources.is_empty() && room.watchers.is_empty())
        {
            inner.rooms.remove(&document);
        }
    }

    /// Reallocate local sources after their signed public appearance changes.
    /// Metadata is immutable per source; the existing room-rejoin protocol
    /// replaces it without restarting the app or its content connection.
    pub fn refresh_local_profile(
        &self,
        workspace: WorkspaceId,
        profile: koru_store_core::ProfileId,
    ) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let mut refresh = Vec::new();
        for (document, room) in &inner.rooms {
            if room.workspace != workspace {
                continue;
            }
            for source in room.sources.values() {
                if source.metadata.actor.profile == profile
                    && let Origin::Local(who) = source.origin
                    && let Some(watcher) = room.watchers.get(&who)
                {
                    refresh.push((who, *document, watcher.sender.clone()));
                }
            }
        }
        for (who, document, sender) in refresh {
            Self::leave_locked(&mut inner, &self.events, who, document);
            let message = ProtocolMessage::RoomError {
                crdt: CRDT,
                room_id: Room::Document(document).to_id(),
                code: loro_protocol::protocol::RoomErrorCode::RejoinSuggested,
                message: "public profile appearance changed; join again".into(),
            };
            if let Ok(bytes) = loro_protocol::encoding::encode(&message) {
                let _ = sender.send(QueuedFrame::control(bytes));
            }
        }
    }

    /// A window left a document's presence room.
    pub fn leave(&self, who: ConnectionId, document: DocumentId) {
        if let Ok(mut inner) = self.inner.lock() {
            Self::leave_locked(&mut inner, &self.events, who, document);
        }
    }

    /// A window's connection closed, however it closed: its sources retire.
    pub fn close(&self, who: ConnectionId) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let documents: Vec<DocumentId> = inner
            .connections
            .get(&who)
            .map(|connection| connection.rooms.keys().copied().collect())
            .unwrap_or_default();
        for document in documents {
            Self::leave_locked(&mut inner, &self.events, who, document);
        }
        inner.connections.remove(&who);
    }

    /// Admit a peer window's source (the receiver derived its metadata).
    fn admit_remote(
        &self,
        owner: PresenceId,
        workspace: WorkspaceId,
        document: DocumentId,
        metadata: SourceMeta,
        now: Instant,
    ) -> Result<PresenceId, Refused> {
        let mut inner = self.inner.lock().map_err(|_| Refused::Capacity)?;
        let inner = &mut *inner;
        let room = inner.rooms.entry(document).or_insert_with(|| DocumentRoom {
            workspace,
            sources: BTreeMap::new(),
            watchers: HashMap::new(),
        });
        if room.workspace != workspace {
            return Err(Refused::NotHeld);
        }
        let remote = room
            .sources
            .values()
            .filter(|source| source.origin == Origin::Remote)
            .count();
        let this_peer = room.sources.keys().filter(|key| key.owner == owner).count();
        if room.sources.len() >= MAX_SESSIONS_PER_DOCUMENT
            || remote >= MAX_SESSIONS_PER_DOCUMENT - LOCAL_PLACES
            || this_peer >= PEER_SOURCES_PER_DOCUMENT
        {
            Self::forget_empty(inner, document);
            return Err(Refused::Capacity);
        }
        let key = Key {
            owner,
            subscription: PresenceId::new_v4(),
        };
        let admitted = ServerObservation::Admitted {
            owner,
            subscription: key.subscription,
            metadata: metadata.clone(),
        };
        room.deliver(document, key, &admitted);
        room.sources
            .insert(key, Source::new(Origin::Remote, metadata, now));
        inner
            .remote
            .entry(owner)
            .or_default()
            .push((document, key.subscription));
        Ok(key.subscription)
    }

    fn change_remote(
        &self,
        owner: PresenceId,
        document: DocumentId,
        subscription: PresenceId,
        change: &OwnChange,
        now: Instant,
    ) -> Result<bool, Refused> {
        let mut inner = self.inner.lock().map_err(|_| Refused::Unknown)?;
        let inner = &mut *inner;
        let key = Key {
            owner,
            subscription,
        };
        let room = inner.rooms.get_mut(&document).ok_or(Refused::Unknown)?;
        let source = room.sources.get_mut(&key).ok_or(Refused::Unknown)?;
        if source.origin != Origin::Remote {
            return Err(Refused::Unknown);
        }
        let retired = source.apply(change, now)?;
        room.deliver(document, key, &observation(key, change));
        if retired {
            room.sources.remove(&key);
            if let Some(list) = inner.remote.get_mut(&owner) {
                list.retain(|entry| *entry != (document, subscription));
            }
            Self::forget_empty(inner, document);
        }
        Ok(retired)
    }

    /// A peer's source shown again with its name and color as this side's
    /// governance now states them: retired under its old handle and admitted
    /// under a fresh one with its state as it stands (a source's metadata
    /// never changes under one handle). Answers the fresh handle.
    fn rename_remote(
        &self,
        owner: PresenceId,
        document: DocumentId,
        subscription: PresenceId,
        member: Option<MemberProfile>,
    ) -> Option<PresenceId> {
        let mut inner = self.inner.lock().ok()?;
        let inner = &mut *inner;
        let room = inner.rooms.get_mut(&document)?;
        let key = Key {
            owner,
            subscription,
        };
        let mut source = room.sources.remove(&key)?;
        room.deliver(
            document,
            key,
            &ServerObservation::Retired {
                owner,
                subscription,
            },
        );
        source.metadata.member = member;
        let fresh = Key {
            owner,
            subscription: PresenceId::new_v4(),
        };
        for observation in source.catch_up(fresh) {
            room.deliver(document, fresh, &observation);
        }
        room.sources.insert(fresh, source);
        if let Some(list) = inner.remote.get_mut(&owner) {
            for entry in list.iter_mut() {
                if *entry == (document, subscription) {
                    entry.1 = fresh.subscription;
                }
            }
        }
        Some(fresh.subscription)
    }

    /// Retire a peer's sources: all of them, or those not heard from since
    /// `before`. Answers the retired ones.
    fn retire_remote(
        &self,
        owner: PresenceId,
        before: Option<Instant>,
    ) -> Vec<(DocumentId, PresenceId)> {
        let Ok(mut inner) = self.inner.lock() else {
            return Vec::new();
        };
        let inner = &mut *inner;
        let Some(list) = inner.remote.get(&owner).cloned() else {
            return Vec::new();
        };
        let mut retired = Vec::new();
        for (document, subscription) in list {
            let key = Key {
                owner,
                subscription,
            };
            let Some(room) = inner.rooms.get_mut(&document) else {
                retired.push((document, subscription));
                continue;
            };
            let quiet = room
                .sources
                .get(&key)
                .is_none_or(|source| before.is_none_or(|before| source.heard < before));
            if !quiet {
                continue;
            }
            if room.sources.remove(&key).is_some() {
                room.deliver(
                    document,
                    key,
                    &ServerObservation::Retired {
                        owner,
                        subscription,
                    },
                );
            }
            retired.push((document, subscription));
            Self::forget_empty(inner, document);
        }
        if let Some(list) = inner.remote.get_mut(&owner) {
            list.retain(|entry| !retired.contains(entry));
            if list.is_empty() {
                inner.remote.remove(&owner);
            }
        }
        retired
    }
}

/// Repair a previously published appearance once a current desktop joins.
/// Uses the same signed member refresh as an appearance edit; an already-current
/// record is a no-op. A refused repair never turns an otherwise valid read off.
pub async fn refresh_profile_for_join(
    state: &Arc<AppState>,
    caller: &Caller,
    message: &ProtocolMessage,
) {
    let ProtocolMessage::JoinRequest { room_id, auth, .. } = message else {
        return;
    };
    if !caller.allows(koru_store_core::model::Scope::ManageSharing) {
        tracing::debug!("presence appearance refresh skipped: connection lacks manage_sharing");
        return;
    }
    if JoinAuth::decode(auth).is_err() {
        return;
    }
    let Some(Room::Document(document)) = Room::parse(room_id) else {
        return;
    };
    let Some(authority) = state.collaboration_authority() else {
        return;
    };
    let target = (|| {
        let mut store = state.store.lock().ok()?;
        let mut local = store.local_client();
        let workspace = local.locate(document).ok()??;
        let permit = local
            .prepare_local_read_publication(workspace, document)
            .ok()?;
        let identity = local
            .local_presence_identity(&permit, authority.as_ref())
            .ok()?;
        Some((workspace, identity.actor.profile))
    })();
    if let Some((workspace, profile)) = target
        && let Some(service) = state.sharing_service()
        && let Err(error) = service.refresh_member_profile(workspace, profile).await
    {
        tracing::warn!(%workspace, code = error.code().as_str(), "presence appearance refresh deferred");
    }
}

/// One local presence connection's message, already decoded and known to
/// speak [`CRDT`]. `Err` closes the connection: a malformed frame or one the
/// Store only ever sends.
pub fn handle(
    state: &AppState,
    caller: &Caller,
    who: ConnectionId,
    outgoing: &mpsc::UnboundedSender<QueuedFrame>,
    message: ProtocolMessage,
) -> Result<(), ()> {
    match message {
        ProtocolMessage::JoinRequest {
            room_id,
            auth,
            version,
            ..
        } => {
            if let Err((code, app)) = join(state, caller, who, outgoing, &room_id, &auth, &version)
            {
                let refusal = ProtocolMessage::JoinError {
                    crdt: CRDT,
                    room_id,
                    code,
                    message: "presence join refused".into(),
                    receiver_version: None,
                    app_code: app.map(|code| code.as_str().to_owned()),
                };
                let bytes = loro_protocol::encoding::encode(&refusal).map_err(|_| ())?;
                outgoing.send(QueuedFrame::control(bytes)).map_err(|_| ())?;
            }
            Ok(())
        }
        ProtocolMessage::DocUpdate {
            room_id, updates, ..
        } => {
            let Some(Room::Document(document)) = Room::parse(&room_id) else {
                return Err(());
            };
            let [update] = updates.as_slice() else {
                return Err(());
            };
            let request = OwnRequest::decode(update).map_err(|_| ())?;
            if let Err(refused) =
                state
                    .presence
                    .change_local(who, document, request, Instant::now())
            {
                // A window's caret the Store would not take is a caret the
                // others never see; said once a minute, so a run where carets
                // stay missing shows why (no content, no names).
                if refusal_worth_saying() {
                    tracing::info!(
                        connection = who.0,
                        ?refused,
                        "a window's presence change was refused"
                    );
                } else {
                    tracing::debug!(connection = who.0, ?refused, "presence change refused");
                }
            }
            Ok(())
        }
        ProtocolMessage::Leave { room_id, .. } => {
            if let Some(Room::Document(document)) = Room::parse(&room_id) {
                state.presence.leave(who, document);
            }
            Ok(())
        }
        _ => Err(()),
    }
}

/// Whether a refused presence change may be logged at INFO now: once a
/// minute for the whole Store.
fn refusal_worth_saying() -> bool {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let Ok(mut last) = LAST.lock() else {
        return false;
    };
    let now = Instant::now();
    if last.is_some_and(|at| now.duration_since(at) < Duration::from_secs(60)) {
        return false;
    }
    *last = Some(now);
    true
}

type JoinRefusal = (JoinErrorCode, Option<koru_store_core::Code>);

fn app(code: koru_store_core::Code) -> JoinRefusal {
    (JoinErrorCode::AppError, Some(code))
}

#[allow(clippy::too_many_arguments)]
fn join(
    state: &AppState,
    caller: &Caller,
    who: ConnectionId,
    outgoing: &mpsc::UnboundedSender<QueuedFrame>,
    room_id: &str,
    auth: &[u8],
    version: &[u8],
) -> Result<(), JoinRefusal> {
    use koru_store_core::Code;
    use koru_store_core::model::Scope;
    if !caller.allows(Scope::ReadDocuments) {
        return Err((JoinErrorCode::AuthFailed, None));
    }
    let Some(Room::Document(document)) = Room::parse(room_id) else {
        return Err(app(Code::InvalidRequest));
    };
    let auth = JoinAuth::decode(auth).map_err(|_| app(Code::InvalidRequest))?;
    let window = auth.window;
    if !version.is_empty() {
        return Err(app(Code::InvalidRequest));
    }
    let authority = state
        .collaboration_authority()
        .ok_or_else(|| app(Code::SharedWorkspaceUnsupported))?;
    // One Store turn: where the document is, the window's read of it, and
    // who the placed local member is there. Nothing a window sent names it.
    let (workspace, permit, identity) = {
        let mut store = state.store.lock().map_err(|_| app(Code::Internal))?;
        let mut local = store.local_client();
        let workspace = local
            .locate(document)
            .map_err(|error| app(error.code()))?
            .ok_or_else(|| app(Code::DocumentNotFound))?;
        let permit = local
            .prepare_local_read_publication(workspace, document)
            .map_err(|error| app(error.code()))?;
        let identity = local
            .local_presence_identity(&permit, authority.as_ref())
            .map_err(|error| app(error.code()))?;
        (workspace, permit, identity)
    };
    let metadata = SourceMeta {
        workspace,
        document,
        window,
        actor: identity.actor,
        generation: identity.generation,
        endpoint: identity.endpoint,
        member: identity.member,
    };
    let subscription = Subscription::speaking(Room::Document(document), Some(permit), CRDT);
    state
        .presence
        .join_local_reading(
            who,
            outgoing,
            subscription,
            workspace,
            document,
            metadata,
            auth.reads(),
            Instant::now(),
        )
        .map_err(|refused| match refused {
            Refused::Capacity => app(Code::PayloadTooLarge),
            _ => app(Code::InvalidRequest),
        })
}

/// A sustained rate with a burst, in whole frames.
struct Bucket {
    tokens: f64,
    at: Instant,
}

impl Bucket {
    fn new(now: Instant) -> Self {
        Self {
            tokens: f64::from(RECEIVE_BURST),
            at: now,
        }
    }
    fn take(&mut self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.at).as_secs_f64();
        self.at = now;
        self.tokens =
            (self.tokens + elapsed * f64::from(RECEIVE_PER_SECOND)).min(f64::from(RECEIVE_BURST));
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

struct Active {
    document: DocumentId,
    window: PresenceId,
    source: PresenceId,
}

/// The peer's side of one live session: what it may make this Store show.
/// Every source it admits carries the session's proved actor, generation and
/// endpoint and the peer's name and color from this side's governance; the
/// frames name none of them. Dropping it (the session ended) retires them
/// all.
pub struct RemotePresence {
    hub: Arc<Hub>,
    owner: PresenceId,
    workspace: WorkspaceId,
    actor: Actor,
    generation: Generation,
    endpoint: [u8; 32],
    member: Option<MemberProfile>,
    active: HashMap<PresenceId, Active>,
    /// The highest subscription the peer admitted on this session: an
    /// admission must name a higher one, so a retired one never returns.
    highwater: u128,
    bucket: Bucket,
    /// The Profiles a follow target may name: the session's workspace's
    /// members as this side's governance cut states them, this side's own
    /// Profile included. `None` until the session says (tests).
    members: Option<Arc<HashSet<PresenceId>>>,
}

/// Drop a follow target that names no member of the room's workspace: whom
/// someone follows is told only to that workspace's members, about one of
/// them.
fn keep_members_only(state: &mut Presence, members: Option<&HashSet<PresenceId>>) {
    if let (Some(members), Some(target)) = (members, state.following)
        && !members.contains(&target.profile)
    {
        state.following = None;
    }
}

impl RemotePresence {
    pub fn new(
        hub: Arc<Hub>,
        workspace: WorkspaceId,
        actor: Actor,
        generation: Generation,
        endpoint: [u8; 32],
        member: Option<MemberProfile>,
    ) -> Self {
        Self {
            hub,
            owner: PresenceId::new_v4(),
            workspace,
            actor,
            generation,
            endpoint,
            member,
            active: HashMap::new(),
            highwater: 0,
            bucket: Bucket::new(Instant::now()),
            members: None,
        }
    }

    /// The Profiles a peer's follow target may name; see the field.
    pub fn set_members(&mut self, members: Arc<HashSet<PresenceId>>) {
        self.members = Some(members);
    }

    /// The peer's name, color and emoji, as this side's governance states them
    /// now. Sources admitted from here on carry them; when they changed, the
    /// peer's sources already shown are shown again with them.
    pub fn set_member(&mut self, member: Option<MemberProfile>) {
        if member == self.member {
            return;
        }
        self.member = member;
        for active in self.active.values_mut() {
            if let Some(fresh) = self.hub.rename_remote(
                self.owner,
                active.document,
                active.source,
                self.member.clone(),
            ) {
                active.source = fresh;
            }
        }
    }

    /// One kind-12 frame from the peer. `holds` answers whether this side
    /// holds a document of the session's workspace that presence may name.
    pub fn receive(
        &mut self,
        bytes: &[u8],
        now: Instant,
        holds: impl Fn(DocumentId) -> bool,
    ) -> Result<(), Refused> {
        if !self.bucket.take(now) {
            return Err(Refused::Flood);
        }
        let live = LiveObservation::decode(bytes).map_err(|_| Refused::Malformed)?;
        match live.operation {
            LiveOperation::Admit => {
                let number = live.subscription.as_u128();
                if number <= self.highwater
                    || self.active.values().any(|active| {
                        active.document == live.document && active.window == live.window
                    })
                {
                    return Err(Refused::Stale);
                }
                if !holds(live.document) {
                    return Err(Refused::NotHeld);
                }
                if self.active.len() >= MAX_SOURCES_PER_CONNECTION {
                    return Err(Refused::Capacity);
                }
                let metadata = SourceMeta {
                    workspace: self.workspace,
                    document: live.document,
                    window: live.window,
                    actor: self.actor.clone(),
                    generation: self.generation,
                    endpoint: self.endpoint,
                    member: self.member.clone(),
                };
                let source = self.hub.admit_remote(
                    self.owner,
                    self.workspace,
                    live.document,
                    metadata,
                    now,
                )?;
                self.highwater = number;
                self.active.insert(
                    live.subscription,
                    Active {
                        document: live.document,
                        window: live.window,
                        source,
                    },
                );
                Ok(())
            }
            LiveOperation::Change(mut change) => {
                let active = self
                    .active
                    .get(&live.subscription)
                    .filter(|active| {
                        active.document == live.document && active.window == live.window
                    })
                    .ok_or(Refused::Unknown)?;
                // A view may name only another document this side holds in
                // the session's workspace. Anything else is passed on as
                // "away", naming nothing: an honest peer never sends it, and
                // this side's windows never see an id from outside.
                if let OwnChange::Update { state, .. } = &mut change {
                    keep_members_only(state, self.members.as_deref());
                }
                if let OwnChange::Update { state, .. } = &mut change
                    && let View::Elsewhere { document } = state.view
                {
                    let document = DocumentId::from_uuid(document);
                    if document == active.document || !holds(document) {
                        state.view = View::Away;
                    }
                }
                let retired = self.hub.change_remote(
                    self.owner,
                    active.document,
                    active.source,
                    &change,
                    now,
                )?;
                if retired {
                    self.active.remove(&live.subscription);
                }
                Ok(())
            }
        }
    }

    /// Retire the peer's sources it has sent nothing for since
    /// [`REMOTE_SILENCE`]. Called from the session's own heartbeat timer.
    pub fn expire(&mut self, now: Instant) -> usize {
        let Some(before) = now.checked_sub(REMOTE_SILENCE) else {
            return 0;
        };
        let retired = self.hub.retire_remote(self.owner, Some(before));
        self.active
            .retain(|_, active| !retired.contains(&(active.document, active.source)));
        retired.len()
    }

    /// How many of the peer's sources this side shows.
    pub fn active(&self) -> usize {
        self.active.len()
    }
}

impl Drop for RemotePresence {
    fn drop(&mut self) {
        self.hub.retire_remote(self.owner, None);
    }
}

struct Out {
    live: PresenceId,
    document: DocumentId,
    window: PresenceId,
    /// The live sequence: this session's own, one per frame sent.
    sequence: u64,
    privacy: u64,
    /// The source's own sequence last reflected.
    local: u64,
}

/// This device's own sources of one workspace, as one live session sends
/// them to its peer. Nothing goes out until [`Self::enable`]: only once the
/// peer has shown it understands presence. Each session numbers its own
/// subscriptions (ever higher) and its own sequences.
pub struct LivePublisher {
    hub: Arc<Hub>,
    workspace: WorkspaceId,
    events: broadcast::Receiver<LocalEvent>,
    enabled: bool,
    out: HashMap<PresenceId, Out>,
    next: u128,
}

impl LivePublisher {
    pub fn new(hub: Arc<Hub>, workspace: WorkspaceId) -> Self {
        let events = hub.subscribe();
        Self {
            hub,
            workspace,
            events,
            enabled: false,
            out: HashMap::new(),
            next: 0,
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// The peer understands presence: everything present now. Once.
    pub fn enable(&mut self) -> Vec<LiveObservation> {
        if self.enabled {
            return Vec::new();
        }
        self.enabled = true;
        self.catch_up()
    }

    fn catch_up(&mut self) -> Vec<LiveObservation> {
        let mut frames = Vec::new();
        for mut source in self.hub.local_sources(self.workspace) {
            if self.out.contains_key(&source.source) {
                continue;
            }
            source.latest = source
                .latest
                .map(|state| self.checked(source.document, state));
            let Some(out) = self.admit(source.source, source.document, source.window, &mut frames)
            else {
                break;
            };
            out.local = source.sequence;
            if source.privacy > 0 {
                out.sequence += 1;
                out.privacy = source.privacy;
                frames.push(LiveObservation {
                    document: out.document,
                    window: out.window,
                    subscription: out.live,
                    operation: LiveOperation::Change(OwnChange::Clear {
                        sequence: out.sequence,
                        privacy: out.privacy,
                    }),
                });
            }
            if let Some(state) = source.latest {
                out.sequence += 1;
                frames.push(LiveObservation {
                    document: out.document,
                    window: out.window,
                    subscription: out.live,
                    operation: LiveOperation::Change(OwnChange::Update {
                        sequence: out.sequence,
                        privacy: out.privacy,
                        state,
                    }),
                });
            }
        }
        frames
    }

    fn admit(
        &mut self,
        source: PresenceId,
        document: DocumentId,
        window: PresenceId,
        frames: &mut Vec<LiveObservation>,
    ) -> Option<&mut Out> {
        if self.out.len() >= MAX_SOURCES_PER_CONNECTION {
            return None;
        }
        self.next += 1;
        let live = PresenceId::from_u128(self.next);
        frames.push(LiveObservation {
            document,
            window,
            subscription: live,
            operation: LiveOperation::Admit,
        });
        Some(self.out.entry(source).or_insert(Out {
            live,
            document,
            window,
            sequence: 0,
            privacy: 0,
            local: 0,
        }))
    }

    /// Everything sent so far retired, and what is present now sent again
    /// under fresh subscriptions: after this session's queue overflowed or
    /// its feed lagged.
    ///
    /// Frames that were dropped may include a Clear, so the peer's privacy
    /// number for a subscription may be any up to this side's. Each is first
    /// cleared to a number past every one sent (a Clear needs only a newer
    /// one) and then retired at that number, so the peer accepts both
    /// whatever it missed, and the window's fresh admission is not refused
    /// as still active.
    pub fn resync(&mut self) -> Vec<LiveObservation> {
        let mut frames = Vec::new();
        for (_, out) in self.out.drain() {
            let privacy = out.privacy.saturating_add(1);
            let clear = OwnChange::Clear {
                sequence: out.sequence + 1,
                privacy,
            };
            let retire = OwnChange::Retire {
                sequence: out.sequence + 2,
                privacy,
            };
            for change in [clear, retire] {
                frames.push(LiveObservation {
                    document: out.document,
                    window: out.window,
                    subscription: out.live,
                    operation: LiveOperation::Change(change),
                });
            }
        }
        if self.enabled {
            frames.extend(self.catch_up());
        }
        frames
    }

    /// A view may name only another document of this session's workspace
    /// that this Store holds a presence room for there (the room a local
    /// window joined when it went to that document, which the Store located
    /// in that workspace). Anything else, a private workspace's document
    /// included, leaves as "away", naming nothing: the sending Store is
    /// where that truth is, so a window cannot carry a foreign id across.
    fn checked(&self, room: DocumentId, mut state: Presence) -> Presence {
        if let View::Elsewhere { document } = state.view {
            let document = DocumentId::from_uuid(document);
            if document == room || !self.hub.holds_room(self.workspace, document) {
                state.view = View::Away;
            }
        }
        state
    }

    /// The next change to this device's own sources, as frames for the peer
    /// (none when not enabled or not this workspace's).
    pub async fn next(&mut self) -> Vec<LiveObservation> {
        match self.events.recv().await {
            Ok(event) => self.on_event(event),
            Err(broadcast::error::RecvError::Lagged(_)) => self.resync(),
            Err(broadcast::error::RecvError::Closed) => std::future::pending().await,
        }
    }

    fn on_event(&mut self, event: LocalEvent) -> Vec<LiveObservation> {
        let mut frames = Vec::new();
        if !self.enabled {
            return frames;
        }
        match event {
            LocalEvent::Admitted {
                workspace,
                document,
                window,
                source,
            } if workspace == self.workspace && !self.out.contains_key(&source) => {
                self.admit(source, document, window, &mut frames);
            }
            LocalEvent::Changed {
                workspace,
                document,
                source,
                change,
            } if workspace == self.workspace => {
                let change = match change {
                    OwnChange::Update {
                        sequence,
                        privacy,
                        state,
                    } => OwnChange::Update {
                        sequence,
                        privacy,
                        state: self.checked(document, state),
                    },
                    other => other,
                };
                let Some(out) = self.out.get_mut(&source) else {
                    return frames;
                };
                let (local, privacy) = match &change {
                    OwnChange::Update {
                        sequence, privacy, ..
                    }
                    | OwnChange::Clear { sequence, privacy }
                    | OwnChange::Retire { sequence, privacy } => (*sequence, *privacy),
                };
                if local <= out.local {
                    return frames;
                }
                out.local = local;
                let mut push = |out: &mut Out, change: OwnChange| {
                    frames.push(LiveObservation {
                        document: out.document,
                        window: out.window,
                        subscription: out.live,
                        operation: LiveOperation::Change(change),
                    });
                };
                if privacy > out.privacy {
                    out.sequence += 1;
                    out.privacy = privacy;
                    let clear = OwnChange::Clear {
                        sequence: out.sequence,
                        privacy,
                    };
                    push(out, clear);
                }
                match change {
                    OwnChange::Update { state, .. } => {
                        out.sequence += 1;
                        let update = OwnChange::Update {
                            sequence: out.sequence,
                            privacy: out.privacy,
                            state,
                        };
                        push(out, update);
                    }
                    OwnChange::Clear { .. } => {}
                    OwnChange::Retire { .. } => {
                        out.sequence += 1;
                        let retire = OwnChange::Retire {
                            sequence: out.sequence,
                            privacy: out.privacy,
                        };
                        push(out, retire);
                        self.out.remove(&source);
                    }
                }
            }
            LocalEvent::Retired {
                workspace, source, ..
            } if workspace == self.workspace => {
                if let Some(out) = self.out.remove(&source) {
                    frames.push(LiveObservation {
                        document: out.document,
                        window: out.window,
                        subscription: out.live,
                        operation: LiveOperation::Change(OwnChange::Retire {
                            sequence: out.sequence + 1,
                            privacy: out.privacy,
                        }),
                    });
                }
            }
            _ => {}
        }
        frames
    }
}

/// Presence frames waiting to go to one peer. An Update replaces the
/// waiting Update of the same subscription when nothing of that
/// subscription follows it: only the latest motion goes out.
///
/// **What the peer reads.** Until [`Self::set_extended`] says the peer has
/// stated it reads the view payload, every Update leaves as the first rung
/// alone ([`Presence::first_rung`]): a build without following refuses a
/// version-2 payload whole, so sending it would freeze that peer's view of
/// this side's carets. Until [`Self::set_canvas`] says it also reads the
/// canvas payload (W17), a member on a canvas leaves as "away"
/// ([`Presence::without_canvas`]), for the same reason one version up.
/// Frames are kept whole in the queue and cut down only as they leave.
#[derive(Default)]
pub struct LiveQueue {
    frames: VecDeque<LiveObservation>,
    extended: bool,
    canvas: bool,
    /// The Profiles a follow target sent to this peer may name: the
    /// session's workspace's members. `None` until the session says (tests).
    members: Option<Arc<HashSet<PresenceId>>>,
    /// For a peer that reads only the first rung, and for an Update cut for
    /// a peer without the canvas: the payload last sent per subscription,
    /// and when. An Update the cut leaves byte-identical to it (a scroll, a
    /// camera or a pointer move, which that peer cannot see) is not sent,
    /// unless [`FIRST_RUNG_REPEAT`] has passed, so the peer's liveness keeps
    /// its refresh.
    first_rung_sent: HashMap<PresenceId, (Vec<u8>, Instant)>,
}

/// How long an unchanged first-rung Update may be held back from a peer
/// that reads only that: under the app's five-second heartbeat, so every
/// heartbeat still reaches it.
pub const FIRST_RUNG_REPEAT: Duration = Duration::from_secs(4);

impl LiveQueue {
    /// Queue `frames`. Answers false when the queue is over [`MAX_QUEUED`]
    /// and must be rebuilt ([`LivePublisher::resync`]).
    pub fn push(&mut self, frames: impl IntoIterator<Item = LiveObservation>) -> bool {
        for frame in frames {
            let is_update = matches!(
                frame.operation,
                LiveOperation::Change(OwnChange::Update { .. })
            );
            if is_update
                && let Some(last) = self
                    .frames
                    .iter_mut()
                    .rev()
                    .find(|queued| queued.subscription == frame.subscription)
                && matches!(
                    last.operation,
                    LiveOperation::Change(OwnChange::Update { .. })
                )
            {
                *last = frame;
                continue;
            }
            self.frames.push_back(frame);
        }
        self.frames.len() <= MAX_QUEUED
    }

    pub fn clear(&mut self) {
        self.frames.clear();
        self.first_rung_sent.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    pub fn len(&self) -> usize {
        self.frames.len()
    }

    /// The peer stated it reads the view payload (or, `false`, has not).
    /// The Profiles a follow target sent to this peer may name.
    pub fn set_members(&mut self, members: Arc<HashSet<PresenceId>>) {
        self.members = Some(members);
    }

    pub fn set_extended(&mut self, extended: bool) {
        self.extended = extended;
    }

    pub fn is_extended(&self) -> bool {
        self.extended
    }

    /// The peer stated it reads the canvas payload (W17). Counts only with
    /// [`Self::set_extended`]: a canvas reader reads the view payload.
    pub fn set_canvas(&mut self, canvas: bool) {
        self.canvas = canvas;
    }

    pub fn is_canvas(&self) -> bool {
        self.canvas
    }

    fn reads(&self) -> Reads {
        match (self.extended, self.canvas) {
            (true, true) => Reads::Canvas,
            (true, false) => Reads::Views,
            (false, _) => Reads::FirstRung,
        }
    }

    /// The next frame's bytes, as the peer reads them.
    pub fn pop(&mut self) -> Option<Vec<u8>> {
        while let Some(mut frame) = self.frames.pop_front() {
            if let LiveOperation::Change(OwnChange::Update { state, .. }) = &mut frame.operation {
                keep_members_only(state, self.members.as_deref());
            }
            let reads = self.reads();
            if reads != Reads::Canvas {
                match &mut frame.operation {
                    LiveOperation::Change(OwnChange::Update { state, .. }) => {
                        let cut = state.read_as(reads);
                        let was_cut = cut != *state;
                        *state = cut;
                        // A state a reader of the view payload sees whole
                        // moves its view: whatever follows is new to it.
                        if reads == Reads::Views && !was_cut {
                            self.first_rung_sent.remove(&frame.subscription);
                        } else {
                            let now = Instant::now();
                            let payload = state.encode().unwrap_or_default();
                            if self.first_rung_sent.get(&frame.subscription).is_some_and(
                                |(last, at)| {
                                    *last == payload
                                        && now.saturating_duration_since(*at) < FIRST_RUNG_REPEAT
                                },
                            ) {
                                continue;
                            }
                            self.first_rung_sent
                                .insert(frame.subscription, (payload, now));
                        }
                    }
                    // A Clear or a Retire moves the peer's state: whatever
                    // follows is new to it.
                    _ => {
                        self.first_rung_sent.remove(&frame.subscription);
                    }
                }
            }
            if let Ok(bytes) = frame.encode() {
                return Some(bytes);
            }
        }
        None
    }
}
