// SPDX-License-Identifier: MPL-2.0

//! One UI controller per actual hosted window. Only its private worker can
//! produce a ready source or a received-peer snapshot.
use super::{
    PresenceScope, Refused,
    capture::{LocalSelection, ViewDisposition},
    received::{DocumentSnapshot, PeerView},
};
use crate::Workspace;
use crate::store::presence::ReplicaLease;
use koru_api_client::sync::presence::PublicationSource;
use koru_core::{DocumentId, NodeId, WorkspaceDoc};
use koru_store_core::presence::{
    CANVAS_ZOOM_ONE, FollowTarget, MAX_SOURCES_PER_CONNECTION, Navigator, Pointer, Presence,
    PresenceId, PresenceV1, SurfaceViewport, TaskCaret, View,
};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

mod worker;
use worker::{Pending, Ready, Worker};

/// The least time between two publications that change only where the
/// window looks or its pointer: ten a second, well under the Store's flood
/// limit of sixty per peer. Motion in between is coalesced to the latest.
const EXTRAS_SPACING: std::time::Duration = std::time::Duration::from_millis(100);

/// How long a window keeps a document's presence after it stops showing it,
/// when someone there follows it: long enough for them to read where it
/// went. Nobody following, no linger.
const LINGER: std::time::Duration = std::time::Duration::from_secs(3);

/// Where the focused view looks, in the editor's terms: the row at the top
/// of the viewport, and how far the viewport's top is below that row's top,
/// in logical pixels (negative in the space above the row).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewAnchor {
    pub node: NodeId,
    pub offset: f32,
}

/// **Where a view looks, in its own terms** (W17): what a view adapter says
/// its view shows, for the window controller to publish, and where a
/// follower's adapter is asked to go. One arm per kind of view that can be
/// followed; every other view says nothing and reads as "away".
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ViewPlace {
    /// A page: the row at the top of its viewport.
    Page(ViewAnchor),
    /// A canvas: its camera.
    Canvas(CanvasCamera),
}

/// Where a canvas view looks: the canvas point at the middle of the view,
/// in canvas units, and the zoom (1.0 is 100 %). Units of the canvas, not
/// of the window: a window of another size shows more or less around the
/// same middle at the same scale.
///
/// On the wire the middle is in whole canvas units (objects are placed in
/// whole units) and the zoom in thousandths: at the largest zoom, 400 %, a
/// follower's middle is at most two logical pixels off the followed one's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CanvasCamera {
    pub center_x: f64,
    pub center_y: f64,
    pub zoom: f64,
}

/// The mouse pointer over the focused document, in the terms of the view
/// that shows it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PointerAt {
    TaskPart {
        document: DocumentId,
        node: NodeId,
        part: u8,
        x: f32,
        y: f32,
    },
    Task {
        document: DocumentId,
        node: NodeId,
        x: f32,
        y: f32,
    },
    Media {
        x: f32,
        y: f32,
    },
    /// Over a page: `x` logical pixels right of the start of `node`'s text
    /// column, `y` below the top of its row.
    Page {
        node: NodeId,
        x: f32,
        y: f32,
    },
    /// Over a canvas, at a canvas point in canvas units.
    Canvas {
        x: f64,
        y: f64,
    },
    /// Fractions of blank space in this document's content viewport.
    Surface {
        x: f32,
        y: f32,
    },
    Sidebar {
        navigator: Navigator,
        node: Option<NodeId>,
        x: f32,
        y: f32,
    },
    Text {
        node: NodeId,
        byte: u32,
        downstream: bool,
        x: f32,
        y: f32,
    },
    Picture {
        node: NodeId,
        x: f32,
        y: f32,
    },
    Whitespace {
        before: Option<NodeId>,
        after: Option<NodeId>,
        x: f32,
        y: f32,
    },
}

/// What a window says past its selection (W16), in wire terms.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Extras {
    pub(super) view: View,
    pub(super) pointer: Option<Pointer>,
    pub(super) following: Option<FollowTarget>,
    pub(super) navigator: Option<Navigator>,
}
impl Extras {
    pub(super) fn over(self, selection: PresenceV1) -> Presence {
        Presence {
            selection,
            view: self.view,
            pointer: self.pointer.filter(|pointer| pointer.fits(self.view)),
            following: self.following,
            navigator: self.navigator.filter(|_| self.view.is_here()),
            viewport: None,
            task_caret: None,
        }
    }
}

/// What every queued packet of one owner shares with it.
#[derive(Clone)]
pub(super) struct Lifetimes {
    pub(super) closed: Arc<AtomicBool>,
    pub(super) privacy: Arc<AtomicU64>,
    pub(super) pointer_shared: Arc<AtomicBool>,
    pub(super) pointer_epochs: Arc<AtomicU64>,
}
#[cfg(all(test, feature = "test-support"))]
mod follow_tests;
#[cfg(test)]
mod tests;
#[cfg(all(test, feature = "test-support"))]
mod typing_tests;

#[derive(Clone)]
pub struct OwnerWitness(Arc<AtomicBool>);
impl OwnerWitness {
    pub fn is_current(&self) -> bool {
        !self.0.load(Ordering::Acquire)
    }
    pub fn same_owner(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Focus {
    view: u64,
    root: Option<NodeId>,
    scope: Option<PresenceScope>,
    replica: Option<u64>,
    disposition: ViewDisposition,
}
struct Room {
    ready: Option<Ready>,
    snapshot: Arc<DocumentSnapshot>,
    /// Host-test fixture only: this window's own metadata for a room no
    /// worker joined, so a host test can hand its tabs a context. It never
    /// supplies a publication source, so nothing is ever published from it.
    #[cfg(feature = "test-support")]
    fixture_own: Option<Arc<super::SourceMeta>>,
}
/// What the last queued location was captured from. Generic over the source
/// only so its decision can be tested without an authenticated allocation.
struct CaptureKey<S = PublicationSource> {
    source: S,
    privacy: u64,
    version: Vec<u8>,
    selection: LocalSelection,
    /// The accepted-replica lease a published position was captured under;
    /// `None` when the payload claimed no position.
    lease: Option<(PresenceScope, ReplicaLease)>,
}
#[derive(Debug, PartialEq, Eq)]
enum Reuse {
    /// Same inputs, lease still current: the queued location stands.
    Unchanged,
    /// The position it published is no longer vouched for (a writer's hold,
    /// a restore, the editor gone): clear it, whatever the inputs say.
    Retired,
    /// Inputs changed: capture again.
    Changed,
}
impl<S: PartialEq> CaptureKey<S> {
    /// The lease is checked before the unchanged-input shortcut: a caret that
    /// does not move must still be withdrawn when its replica stops vouching
    /// for it, or the peer keeps showing a position nobody accepted.
    fn reuse(&self, source: &S, privacy: u64, version: &[u8], selection: &LocalSelection) -> Reuse {
        if self.lease.as_ref().is_some_and(|(scope, lease)| {
            !lease.is_current_for(
                koru_store_core::WorkspaceId::from_uuid(scope.workspace),
                koru_store_core::DocumentId::from_uuid(scope.document),
            )
        }) {
            return Reuse::Retired;
        }
        if self.source == *source
            && self.privacy == privacy
            && self.version == version
            && self.selection == *selection
        {
            Reuse::Unchanged
        } else {
            Reuse::Changed
        }
    }
}

/// Inputs that were refused a position, with the replica's acceptance stamp
/// at the time. Equal inputs under an equal stamp are refused again without
/// decoding a version or asking the replica. Generic over the source only so
/// the decision can be tested without an authenticated allocation.
struct Refusal<S = PublicationSource> {
    source: S,
    privacy: u64,
    version: Vec<u8>,
    selection: LocalSelection,
    stamp: Option<u64>,
    /// The document whose replica was asked, so a changed answer (the
    /// person's own typing acknowledged) can be noticed without a frame:
    /// see [`WindowPresence::capture_owed`].
    document: Option<DocumentId>,
}
impl<S: PartialEq> Refusal<S> {
    fn holds(
        &self,
        source: &S,
        privacy: u64,
        version: &[u8],
        selection: &LocalSelection,
        stamp: Option<u64>,
    ) -> bool {
        self.source == *source
            && self.privacy == privacy
            && self.version == version
            && self.selection == *selection
            && self.stamp == stamp
    }
}

/// How often a window looks again at a worker told to stop that has not yet
/// finished. The first look is soon, because a finishing worker's last wake
/// can arrive before its thread is done; after that the looks back off and
/// stop altogether, so a worker stuck in a system call cannot keep the
/// window waking forever. Ordinary maintenance still polls it, and a worker
/// that finishes after the looks have stopped wakes the window itself: the
/// last thing its thread does is call the window's wake (`worker.rs`,
/// `End`), and the poll that follows starts the next worker.
#[derive(Clone, Copy, Debug, PartialEq)]
struct StopRecheck {
    since: std::time::Instant,
    interval: std::time::Duration,
    next: std::time::Instant,
}
impl StopRecheck {
    const FIRST: std::time::Duration = std::time::Duration::from_millis(50);
    const LONGEST: std::time::Duration = std::time::Duration::from_secs(2);
    const GIVE_UP: std::time::Duration = std::time::Duration::from_secs(30);
    fn start(now: std::time::Instant) -> Self {
        Self {
            since: now,
            interval: Self::FIRST,
            next: now + Self::FIRST,
        }
    }
    /// The look that came due has happened; schedule the next, doubling.
    fn advance(&mut self, now: std::time::Instant) {
        if now >= self.next {
            self.interval = (self.interval * 2).min(Self::LONGEST);
            self.next = now + self.interval;
        }
    }
    fn deadline(&self) -> Option<std::time::Instant> {
        (self.next.saturating_duration_since(self.since) <= Self::GIVE_UP).then_some(self.next)
    }
}

pub struct WindowPresence {
    window: PresenceId,
    wake: Arc<dyn Fn() + Send + Sync>,
    closed: Arc<AtomicBool>,
    privacy: Arc<AtomicU64>,
    worker: Option<Worker>,
    rooms: HashMap<PresenceScope, Room>,
    desired: HashSet<PresenceScope>,
    focus: Option<Focus>,
    captured: Option<CaptureKey>,
    refused: Option<Refusal>,
    has_location: bool,
    deferred: HashMap<PresenceScope, worker::PendingRoom>,
    desired_dirty: bool,
    demand_reentered: HashSet<PresenceScope>,
    /// The `Workspace::store_client_epoch` of the client the running worker
    /// was started with; `None` while no worker of this owner runs.
    client_epoch: Option<u64>,
    stop_recheck: Option<StopRecheck>,
    /// The mouse-pointer setting; packets read it again as they leave.
    pointer_shared: Arc<AtomicBool>,
    /// How many times the pointer was withdrawn; see `Pending`.
    pointer_epochs: Arc<AtomicU64>,
    /// Whom this window follows, said while following, and only in the
    /// rooms of a workspace where this window saw the target: a room of
    /// another workspace never learns the target's Profile or window.
    following: Option<FollowTarget>,
    /// The workspaces whose rooms have shown the target.
    follow_seen: HashSet<PresenceId>,
    /// Where the focused view looks, as last captured.
    view: View,
    /// The actual navigator selected beside the focused shared view.
    navigator: Option<Navigator>,
    /// The pointer over the focused document, as last set.
    pointer: Option<Pointer>,
    /// The last location queued for the focused room, which a change of
    /// extras alone republishes, and the extras it carried.
    published: Option<(PresenceScope, Pending, Extras)>,
    last_queued: Option<std::time::Instant>,
    /// A republish of extras held back by [`EXTRAS_SPACING`].
    extras_due: Option<std::time::Instant>,
    sidebar_due: Option<std::time::Instant>,
    last_sidebar_queued: Option<std::time::Instant>,
    sidebar_pointer: Option<Pointer>,
    surface_viewport: Option<SurfaceViewport>,
    task_caret: Option<TaskCaret>,
    published_task_caret: Option<TaskCaret>,
    published_viewport: Option<SurfaceViewport>,
    /// What each room other than the focused one was last told.
    away: HashMap<PresenceScope, Presence>,
    /// The workspace room and shown documents, before lingering ones are added.
    shown: HashSet<PresenceScope>,
    workspace_room: Option<PresenceScope>,
    /// Host-validated Tasks destination, published only in its workspace room.
    task_view: Option<(PresenceScope, View)>,
    /// Rooms kept after their document stopped showing, until when.
    lingering: HashMap<PresenceScope, std::time::Instant>,
}

impl WindowPresence {
    pub fn new(window: PresenceId, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            window,
            wake,
            closed: Arc::new(AtomicBool::new(false)),
            privacy: Arc::new(AtomicU64::new(0)),
            worker: None,
            rooms: HashMap::new(),
            desired: HashSet::new(),
            focus: None,
            captured: None,
            refused: None,
            has_location: false,
            deferred: HashMap::new(),
            desired_dirty: false,
            demand_reentered: HashSet::new(),
            client_epoch: None,
            stop_recheck: None,
            pointer_shared: Arc::new(AtomicBool::new(true)),
            pointer_epochs: Arc::new(AtomicU64::new(0)),
            following: None,
            follow_seen: HashSet::new(),
            view: View::Unstated,
            navigator: None,
            pointer: None,
            published: None,
            last_queued: None,
            extras_due: None,
            sidebar_due: None,
            last_sidebar_queued: None,
            sidebar_pointer: None,
            surface_viewport: None,
            task_caret: None,
            published_task_caret: None,
            published_viewport: None,
            away: HashMap::new(),
            shown: HashSet::new(),
            workspace_room: None,
            task_view: None,
            lingering: HashMap::new(),
        }
    }
    pub fn attach(slot: &mut Option<Self>, window: PresenceId, wake: Arc<dyn Fn() + Send + Sync>) {
        if slot
            .as_ref()
            .is_some_and(|old| old.window == window && old.witness().is_current())
        {
            return;
        }
        if let Some(mut old) = slot.take() {
            old.retire();
            let mut next = Self::new(window, wake);
            next.inherit_stopping(&mut old);
            *slot = Some(next);
            return;
        }
        *slot = Some(Self::new(window, wake));
    }
    /// Take over a retired owner's stopping worker, so no new one starts
    /// until it has finished.
    fn inherit_stopping(&mut self, old: &mut Self) {
        self.worker = old.worker.take();
        self.stop_recheck = old.stop_recheck.take();
    }
    /// The window's Store client changed (another workspace or Profile in
    /// the same window). Everything the old connection carried is retired
    /// with its owner, and a new owner waits for the old worker to finish
    /// before connecting with the new client.
    fn replace_owner(&mut self) {
        self.retire();
        let mut next = Self::new(self.window, self.wake.clone());
        next.inherit_stopping(self);
        next.pointer_shared.store(
            self.pointer_shared.load(Ordering::Acquire),
            Ordering::Release,
        );
        // Whom the old owner followed is not carried: under another
        // workspace or Profile it would tie the two together.
        *self = next;
    }
    fn lifetimes(&self) -> Lifetimes {
        Lifetimes {
            closed: self.closed.clone(),
            privacy: self.privacy.clone(),
            pointer_shared: self.pointer_shared.clone(),
            pointer_epochs: self.pointer_epochs.clone(),
        }
    }
    pub fn window(&self) -> PresenceId {
        self.window
    }
    pub fn witness(&self) -> OwnerWitness {
        OwnerWitness(self.closed.clone())
    }
    /// Merged into the hosted View's existing maintenance deadline. A final
    /// thread wake may precede JoinHandle completion; bounded rechecking keeps
    /// replacement moving without a user event or a separate timer service.
    pub fn maintenance_deadline(&self) -> Option<std::time::Instant> {
        let stopping = self
            .worker
            .as_ref()
            .filter(|worker| worker.stopping())
            .and(self.stop_recheck)
            .and_then(|recheck| recheck.deadline());
        [stopping, self.extras_due, self.sidebar_due]
            .into_iter()
            .chain(self.lingering.values().copied().map(Some))
            .flatten()
            .min()
    }
    pub fn retire(&mut self) {
        self.closed.store(true, Ordering::Release);
        if let Some(worker) = &self.worker {
            worker.stop();
            self.stop_recheck
                .get_or_insert_with(|| StopRecheck::start(std::time::Instant::now()));
        }
        self.client_epoch = None;
        self.rooms.clear();
        self.desired.clear();
        self.demand_reentered.clear();
        self.deferred.clear();
        self.captured = None;
        self.refused = None;
        self.has_location = false;
        self.published = None;
        self.extras_due = None;
        self.away.clear();
        self.shown.clear();
        self.workspace_room = None;
        self.task_view = None;
        self.sidebar_pointer = None;
        self.surface_viewport = None;
        self.task_caret = None;
        self.published_task_caret = None;
        self.published_viewport = None;
        self.sidebar_due = None;
        self.last_sidebar_queued = None;
        self.lingering.clear();
    }

    /// Hold the shared workspace's Manifest room and its shown documents.
    /// Positive shared standing is required; no HTTP/discovery or document
    /// traversal occurs here.
    pub fn reconcile(
        &mut self,
        workspace: &Workspace,
        documents: impl IntoIterator<Item = DocumentId>,
    ) -> Result<(), Refused> {
        self.reconcile_with_workspace(workspace, workspace.workspace_presence_scope(), documents)
    }

    /// Same as [`reconcile`](Self::reconcile), with an explicit Manifest room
    /// resolved from the focused tab's own workspace rather than `workspace.current()`.
    pub fn reconcile_with_workspace(
        &mut self,
        workspace: &Workspace,
        workspace_room: Option<PresenceScope>,
        documents: impl IntoIterator<Item = DocumentId>,
    ) -> Result<(), Refused> {
        if !self.witness().is_current() {
            return Err(Refused::UnknownSource);
        }
        if self
            .client_epoch
            .is_some_and(|epoch| epoch != workspace.store_client_epoch())
        {
            self.replace_owner();
        }
        self.workspace_room = workspace_room;
        let mut shown: HashSet<_> = self.workspace_room.into_iter().collect();
        for scope in documents
            .into_iter()
            .filter_map(|document| workspace.presence_scope_for_document(document))
        {
            if !shown.contains(&scope) && shown.len() == MAX_SOURCES_PER_CONNECTION {
                return Err(Refused::Capacity);
            }
            shown.insert(scope);
        }
        let desired = self.with_lingering(shown, std::time::Instant::now());
        if desired != self.desired {
            self.demand_reentered
                .extend(desired.difference(&self.desired).copied());
            self.boundary();
            self.set_desired(desired);
        }
        if self.desired.is_empty() {
            self.flush();
            return Ok(());
        }
        if self.worker.is_none()
            && let Some(client) = workspace.store_client()
        {
            self.worker = Worker::start(
                self.window,
                client,
                workspace.store.clone(),
                self.lifetimes(),
                self.wake.clone(),
            )
            .ok();
            self.client_epoch = self
                .worker
                .is_some()
                .then(|| workspace.store_client_epoch());
            self.desired_dirty = true;
        }
        self.publish_away();
        self.flush();
        Ok(())
    }

    /// The rooms to hold: those `shown`, and for [`LINGER`] those that
    /// stopped showing while someone there follows this window, so the
    /// follower reads where it went.
    fn with_lingering(
        &mut self,
        shown: HashSet<PresenceScope>,
        now: std::time::Instant,
    ) -> HashSet<PresenceScope> {
        let leaving: Vec<_> = self.desired.difference(&shown).copied().collect();
        for scope in leaving {
            if !self.lingering.contains_key(&scope) && self.is_followed_in(scope) {
                self.lingering.insert(scope, now + LINGER);
            }
        }
        self.lingering
            .retain(|scope, until| *until > now && !shown.contains(scope));
        self.shown = shown;
        let mut desired = self.shown.clone();
        for scope in self.lingering.keys() {
            if desired.len() < MAX_SOURCES_PER_CONNECTION {
                desired.insert(*scope);
            }
        }
        desired
    }

    fn set_desired(&mut self, desired: HashSet<PresenceScope>) {
        self.rooms.retain(|scope, _| desired.contains(scope));
        self.deferred.retain(|scope, _| desired.contains(scope));
        self.away.retain(|scope, _| desired.contains(scope));
        for scope in &desired {
            self.rooms.entry(*scope).or_insert_with(|| Room {
                ready: None,
                snapshot: DocumentSnapshot::empty(*scope),
                #[cfg(feature = "test-support")]
                fixture_own: None,
            });
        }
        self.desired = desired;
        self.desired_dirty = true;
    }

    /// Called before presenting a changed focus/private view. Tab instance is
    /// part of the boundary even when duplicate leaves share one document.
    pub fn focus(
        &mut self,
        view: u64,
        root: Option<NodeId>,
        scope: Option<PresenceScope>,
        replica: Option<u64>,
        disposition: ViewDisposition,
    ) {
        let focus = Focus {
            view,
            root,
            scope,
            replica,
            disposition,
        };
        self.focus_destination(focus, None);
    }

    /// Focus a host-validated list atomically: never announce Away between
    /// leaving a document and publishing its workspace list destination.
    pub fn focus_task_list(&mut self, view: u64, room: PresenceScope, list: PresenceId) {
        self.focus_tasks(view, room, View::TaskList { list });
    }

    pub fn focus_task_bucket(&mut self, view: u64, room: PresenceScope, bucket: super::TaskBucket) {
        self.focus_tasks(view, room, View::TaskBucket { bucket });
    }

    /// Publish a host-validated internal media preview in the workspace room.
    pub fn focus_media(
        &mut self,
        view: u64,
        room: PresenceScope,
        document: PresenceId,
        node: Option<PresenceId>,
    ) {
        self.focus_tasks(view, room, View::Media { document, node });
    }

    fn focus_tasks(&mut self, view: u64, room: PresenceScope, destination: View) {
        let valid = match destination {
            View::TaskList { list } => !list.is_nil(),
            View::TaskBucket { .. } => true,
            View::Media { document, node } => {
                !document.is_nil() && node.is_none_or(|node| !node.is_nil())
            }
            _ => false,
        };
        let destination =
            (Some(room) == self.workspace_room && valid).then_some((room, destination));
        self.focus_destination(
            Focus {
                view,
                root: None,
                scope: None,
                replica: None,
                disposition: ViewDisposition::Unsupported,
            },
            destination,
        );
    }

    fn focus_destination(&mut self, focus: Focus, task_view: Option<(PresenceScope, View)>) {
        if self.focus != Some(focus) || self.task_view != task_view {
            self.boundary();
            self.focus = Some(focus);
            self.task_view = task_view;
        }
        self.publish_away();
    }

    /// `anchor` is where the focused view looks (W16): published with the
    /// location, and alone (at most every [`EXTRAS_SPACING`]) when only it
    /// moved.
    #[allow(clippy::too_many_arguments)]
    pub fn capture(
        &mut self,
        view: u64,
        workspace: &Workspace,
        actual: &WorkspaceDoc,
        disposition: ViewDisposition,
        selection: LocalSelection,
        prepared_version: &[u8],
        place: Option<ViewPlace>,
    ) {
        let Some(scope) = actual
            .id()
            .zip(actual.own_document_id())
            .map(|(workspace, document)| PresenceScope {
                workspace: workspace.as_uuid(),
                document: document.as_uuid(),
            })
        else {
            self.clear_location();
            return;
        };
        if !self.focus.is_some_and(|focus| {
            focus.view == view
                && focus.scope == Some(scope)
                && focus.replica == Some(actual.peer_id())
                && focus.disposition == disposition
        }) {
            return;
        }
        let Some(ready) = self.rooms.get(&scope).and_then(|room| room.ready.clone()) else {
            self.clear_location();
            return;
        };
        let view_state = place.map_or(View::Unstated, wire_view);
        if view_state != self.view {
            self.view = view_state;
            if self
                .pointer
                .is_some_and(|pointer| !pointer.fits(view_state))
            {
                self.pointer = None;
            }
        }
        let privacy = self.privacy.load(Ordering::Acquire);
        match self
            .captured
            .as_ref()
            .map(|key| key.reuse(&ready.source, privacy, prepared_version, &selection))
        {
            Some(Reuse::Unchanged) => {
                self.republish_extras(std::time::Instant::now());
                return;
            }
            // Queue the Clear, then fall through: a fresh capture either
            // finds a current lease (after a clean restore) or clears again,
            // which is a no-op once nothing is captured.
            Some(Reuse::Retired) => self.clear_location(),
            Some(Reuse::Changed) | None => {}
        }
        let stamp = workspace.presence_stamp(actual);
        let privacy = self.privacy.load(Ordering::Acquire);
        if self.refused.as_ref().is_some_and(|refusal| {
            refusal.holds(&ready.source, privacy, prepared_version, &selection, stamp)
        }) {
            return;
        }
        // Raw editor byte indices describe its prepared body, not an arbitrary
        // newer replica. Validate only when the captured input changes; equal
        // cached frames never decode vectors or walk text again, and neither
        // do equal frames that were refused under the same acceptance stamp.
        let prepared = actual.matches_version(prepared_version);
        let location = prepared
            .then(|| workspace.capture_presence_location(actual, disposition, selection.clone()))
            .flatten();
        let Some(location) = location else {
            // Asked only when the inputs or the replica's answer changed, so
            // a keystroke's refusal is counted once, not every frame.
            worker::tally(if prepared {
                "a caret was not published: the accepted copy does not hold it yet"
            } else {
                "a caret was not published: the view's rows are behind its document"
            });
            // **The caret said last stands; nothing is withdrawn.** It is a
            // position the accepted copy holds, its lease still guards it
            // (`CaptureKey::reuse` here, `Pending::stale_because` before each
            // send and repeat), and the first capture the replica can answer
            // replaces it in the same privacy. A refusal is not a boundary:
            // withdrawing here queued a Clear at every keystroke not yet
            // acknowledged, and the other members saw this window's caret,
            // its name and its pointer blink out until the acknowledgement.
            self.refused = Some(Refusal {
                source: ready.source,
                privacy: self.privacy.load(Ordering::Acquire),
                version: prepared_version.to_vec(),
                selection,
                stamp,
                document: Some(DocumentId::from_uuid(scope.document)),
            });
            return;
        };
        // Captured: whatever was refused before is answered, and no frame is
        // owed for it any more (`capture_owed`).
        self.refused = None;
        let has_location = matches!(
            location.payload,
            PresenceV1::Text { .. } | PresenceV1::Blocks { .. }
        );
        let lease = has_location.then(|| (location.scope, location.lease.clone()));
        if self.has_location && !has_location {
            self.boundary();
        }
        let privacy = self.privacy.load(Ordering::Acquire);
        let extras = self.extras(scope);
        let pending = Pending::location(ready.source, privacy, location, extras, &self.lifetimes());
        self.queue(scope, pending.clone());
        self.published = Some((scope, pending, extras));
        self.last_queued = Some(std::time::Instant::now());
        self.extras_due = None;
        self.has_location = has_location;
        self.captured = Some(CaptureKey {
            source: ready.source,
            privacy,
            version: prepared_version.to_vec(),
            selection,
            lease,
        });
    }
    /// **A refused location is captured again once the replica's answer
    /// can have changed.** The focused view's caret is refused while it
    /// names text the accepted copy lacks: the person's own typing, until
    /// the Store acknowledges it. The acknowledgement moves no row and
    /// asks for no frame, and the capture runs only in a frame, so the
    /// new caret stayed unsaid (the one said before it standing) until
    /// something else drew the window (a blink in a focused one, nothing
    /// at all in one in the background). Asked
    /// after each turn of the store loop: the window draws once when this
    /// is true, and that frame's capture either publishes or is refused
    /// again under the new answer, which ends it. One map lookup.
    pub fn capture_owed(&self, workspace: &Workspace) -> bool {
        self.witness().is_current()
            && self.refused.as_ref().is_some_and(|refusal| {
                refusal
                    .document
                    .is_some_and(|document| workspace.presence_stamp_for(document) != refusal.stamp)
            })
    }
    pub fn clear_location(&mut self) {
        if self.has_location || self.captured.is_some() {
            self.boundary();
        }
    }
    fn boundary(&mut self) {
        let Ok(previous) =
            self.privacy
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                    value.checked_add(1)
                })
        else {
            self.retire();
            return;
        };
        let privacy = previous + 1;
        self.task_view = None;
        self.navigator = None;
        self.pointer = None;
        self.sidebar_pointer = None;
        self.surface_viewport = None;
        self.task_caret = None;
        self.published_task_caret = None;
        self.published_viewport = None;
        self.sidebar_due = None;
        self.captured = None;
        self.refused = None;
        self.has_location = false;
        self.published = None;
        self.extras_due = None;
        self.away.clear();
        // Every retained room must advance its transport privacy before an
        // update at this generation. Clear resets location to OnlineOnly; it
        // does not retire the source or remove its workspace avatar.
        let sources: Vec<_> = self
            .rooms
            .iter()
            .filter_map(|(scope, room)| Some((*scope, room.ready.as_ref()?.source)))
            .collect();
        for (scope, source) in sources {
            let clear = Pending::clear(source, privacy, &self.lifetimes());
            self.queue(scope, clear);
        }
    }
    fn queue(&mut self, scope: PresenceScope, pending: Pending) {
        self.deferred.entry(scope).or_default().insert(pending);
        self.flush();
    }
    fn flush(&mut self) {
        let Some(worker) = &self.worker else {
            return;
        };
        if worker.stopping() {
            return;
        }
        if worker.submit(
            self.desired_dirty.then_some(&self.desired),
            &mut self.deferred,
            &mut self.demand_reentered,
        ) {
            self.desired_dirty = false;
        }
    }
    pub fn poll(&mut self) -> bool {
        let timed = self.on_timers(std::time::Instant::now());
        // A contention wake can carry no output: it still releases deferred
        // demand/Clear commands after the worker has drained its mailbox.
        self.flush();
        let Some(worker) = &self.worker else {
            return timed;
        };
        let stopped = worker.stopped();
        if !stopped
            && worker.stopping()
            && let Some(recheck) = &mut self.stop_recheck
        {
            recheck.advance(std::time::Instant::now());
        }
        let mut batch = worker.poll().unwrap_or_default();
        if stopped {
            batch.reset = true;
        }
        if !batch.reset && batch.deliveries.is_empty() {
            return timed;
        }
        let mut changed = timed;
        if batch.reset {
            for (scope, room) in &mut self.rooms {
                room.ready = None;
                room.snapshot = DocumentSnapshot::empty(*scope);
            }
            self.captured = None;
            self.refused = None;
            self.has_location = false;
            self.deferred.clear();
            self.published = None;
            self.away.clear();
            changed = true;
        }
        let mut fresh = vec![];
        for (scope, delivery) in batch.deliveries {
            let Some(room) = self.rooms.get_mut(&scope) else {
                continue;
            };
            let source_changed =
                room.ready.as_ref().map(|r| r.source) != delivery.ready.as_ref().map(|r| r.source);
            if source_changed {
                self.captured = None;
                self.has_location = false;
                self.away.remove(&scope);
                if self
                    .published
                    .as_ref()
                    .is_some_and(|(published, ..)| *published == scope)
                {
                    self.published = None;
                }
            }
            if source_changed && let Some(ready) = &delivery.ready {
                fresh.push((scope, ready.source));
            }
            room.ready = delivery.ready;
            room.snapshot = delivery.snapshot;
            changed = true;
        }
        if stopped {
            self.worker.take();
            self.stop_recheck = None;
            self.client_epoch = None;
            self.desired_dirty = true;
        }
        let privacy = self.privacy.load(Ordering::Acquire);
        if privacy > 0 {
            for (scope, source) in fresh {
                let clear = Pending::clear(source, privacy, &self.lifetimes());
                self.queue(scope, clear);
            }
        }
        // The target may have shown up in a room: say whom this window
        // follows there too.
        if self.note_target_rooms() {
            self.republish_extras(std::time::Instant::now());
        }
        self.publish_away();
        self.flush();
        changed
    }

    /// A held-back republish of extras that came due, and lingering rooms
    /// whose time is up. Answers whether the rooms changed.
    fn on_timers(&mut self, now: std::time::Instant) -> bool {
        if self.sidebar_due.is_some_and(|due| now >= due) {
            self.sidebar_due = None;
            self.republish_sidebar_pointer(now);
        }
        if self.extras_due.is_some_and(|due| now >= due) {
            self.extras_due = None;
            self.republish_extras(now);
        }
        if !self.lingering.values().any(|until| *until <= now) {
            return false;
        }
        self.lingering.retain(|_, until| *until > now);
        let mut desired = self.shown.clone();
        desired.extend(self.lingering.keys().copied());
        if desired == self.desired {
            return false;
        }
        // Only rooms going: nothing this window says moves, so no boundary.
        self.set_desired(desired);
        true
    }

    /// The extras as they leave now: no pointer once the setting is off, and
    /// a pointer only over the document the window looks at.
    fn extras(&self, room: PresenceScope) -> Extras {
        Extras {
            view: self.view,
            pointer: self
                .pointer
                .filter(|_| self.pointer_shared.load(Ordering::Acquire))
                .filter(|pointer| {
                    !matches!(pointer, Pointer::Sidebar { .. }) && pointer.fits(self.view)
                }),
            following: self.following_in(room),
            navigator: self.navigator.filter(|_| self.view.is_here()),
        }
    }

    /// Whom this window follows, as `room` may be told: only in a room of a
    /// workspace where the target was seen.
    fn following_in(&self, room: PresenceScope) -> Option<FollowTarget> {
        self.following
            .filter(|_| self.follow_seen.contains(&room.workspace))
    }

    /// Note the workspaces whose rooms show the target now. Answers whether
    /// one was added.
    fn note_target_rooms(&mut self) -> bool {
        let Some(target) = self.following else {
            return false;
        };
        let mut added = false;
        for (scope, room) in &self.rooms {
            if room.snapshot.peers().iter().any(|peer| {
                peer.metadata().actor.profile.as_uuid() == target.profile
                    && peer.metadata().window == target.window
            }) {
                added |= self.follow_seen.insert(scope.workspace);
            }
        }
        added
    }

    /// The focused room's last location again, with the extras as they are
    /// now, unless it already says that; held back to [`EXTRAS_SPACING`].
    fn republish_extras(&mut self, now: std::time::Instant) {
        self.republish_sidebar_pointer(now);
        let Some(room) = self.published.as_ref().map(|(scope, ..)| *scope) else {
            return;
        };
        let extras = self.extras(room);
        let Some((scope, pending, sent)) = &self.published else {
            return;
        };
        if *sent == extras {
            self.extras_due = None;
            return;
        }
        // Withdrawing the pointer never waits.
        let withdrawing = sent.pointer.is_some() && extras.pointer.is_none();
        if !withdrawing
            && let Some(due) = self.last_queued.map(|at| at + EXTRAS_SPACING)
            && now < due
        {
            self.extras_due = Some(due);
            return;
        }
        let scope = *scope;
        let Some(next) = pending.with_extras(extras) else {
            return;
        };
        self.queue(scope, next.clone());
        self.published = Some((scope, next, extras));
        self.last_queued = Some(now);
        self.extras_due = None;
    }

    /// Every room but the one the window looks at is told where it looks
    /// instead: another document of that room's own workspace by its id, or
    /// "away", naming nothing (another workspace, a private or unsupported
    /// view, no view). Plus whom the window follows. Sent once per change.
    fn publish_away(&mut self) {
        let focused = self
            .focus
            .filter(|focus| focus.disposition == ViewDisposition::AcceptedDocument)
            .and_then(|focus| focus.scope);
        let privacy = self.privacy.load(Ordering::Acquire);
        let lifetimes = self.lifetimes();
        let mut packets = Vec::new();
        for (scope, room) in &self.rooms {
            let Some(ready) = &room.ready else {
                continue;
            };
            if focused == Some(*scope) {
                continue;
            }
            let mut state = away_state(*scope, focused, self.following_in(*scope));
            if Some(*scope) == self.workspace_room {
                state.navigator = self.navigator;
            }
            if let Some((room, destination)) = self.task_view
                && Some(room) == self.workspace_room
                && room == *scope
            {
                state.view = destination;
                state.viewport = self
                    .published_viewport
                    .filter(|viewport| viewport.fits(destination));
                state.task_caret = self
                    .published_task_caret
                    .clone()
                    .filter(|edit| edit.fits(destination));
            }
            if Some(*scope) == self.workspace_room && self.pointer_shared.load(Ordering::Acquire) {
                state.pointer = self
                    .sidebar_pointer
                    .filter(|pointer| self.pointer.is_some() && pointer.fits(state.view));
            }
            if self.away.get(scope) == Some(&state) {
                continue;
            }
            packets.push((
                *scope,
                Pending::state(ready.source, privacy, state.clone(), &lifetimes),
                state,
            ));
        }
        for (scope, pending, state) in packets {
            self.away.insert(scope, state);
            self.queue(scope, pending);
        }
    }

    /// Sidebar motion uses the workspace room, so another open document (or
    /// a closed content tab) does not make the navigator pointer disappear.
    /// Use the existing extras cadence; a withdrawal is always immediate.
    fn republish_sidebar_pointer(&mut self, now: std::time::Instant) {
        if self.workspace_room.is_none() {
            return;
        }
        let old = self.sidebar_pointer;
        let next = self.pointer.filter(|pointer| {
            (matches!(pointer, Pointer::Sidebar { .. })
                || self.task_view.is_some_and(|(_, view)| pointer.fits(view)))
                && self.pointer_shared.load(Ordering::Acquire)
        });
        let viewport = self
            .surface_viewport
            .filter(|viewport| self.task_view.is_some_and(|(_, view)| viewport.fits(view)));
        let edit = self
            .task_caret
            .clone()
            .filter(|edit| self.task_view.is_some_and(|(_, view)| edit.fits(view)));
        if old == next && self.published_viewport == viewport && self.published_task_caret == edit {
            self.sidebar_due = None;
            return;
        }
        if !(old.is_some() && next.is_none())
            && !(self.published_task_caret.is_some() && edit.is_none())
            && (next.is_some()
                || viewport != self.published_viewport
                || edit != self.published_task_caret)
            && let Some(due) = self.last_sidebar_queued.map(|at| at + EXTRAS_SPACING)
            && now < due
        {
            self.sidebar_due = Some(due);
            return;
        }
        self.sidebar_pointer = next;
        self.published_viewport = viewport;
        self.published_task_caret = edit;
        self.sidebar_due = None;
        self.last_sidebar_queued = Some(now);
        self.publish_away();
    }

    /// The selected sidebar section, independent of private content. The host
    /// withdraws it for blocked/recovery surfaces. Only the workspace room and
    /// the focused accepted document publish it.
    pub fn set_navigator(&mut self, navigator: Option<Navigator>) {
        if self.navigator == navigator {
            return;
        }
        self.navigator = navigator;
        self.publish_away();
        self.republish_extras(std::time::Instant::now());
    }

    /// The pointer over the focused document or the shared left navigator,
    /// or `None` outside the shared area. Coalesced at [`EXTRAS_SPACING`] and
    /// withdrawn immediately when sharing is off.
    pub fn set_pointer(&mut self, scope: Option<PresenceScope>, pointer: Option<PointerAt>) {
        let focused = self.focus.and_then(|focus| focus.scope);
        let pointer = pointer
            .filter(|pointer| {
                scope.is_some()
                    && if matches!(pointer, PointerAt::Sidebar { .. }) {
                        scope == self.workspace_room
                    } else {
                        scope == focused
                            || self.task_view.is_some_and(|(room, _)| Some(room) == scope)
                    }
            })
            .and_then(wire_pointer);
        if pointer == self.pointer {
            return;
        }
        if pointer.is_none() {
            // Withdrawn: every packet made before now loses its pointer,
            // including the one the heartbeat repeats.
            self.pointer_epochs.fetch_add(1, Ordering::AcqRel);
        }
        self.pointer = pointer;
        self.republish_extras(std::time::Instant::now());
    }

    /// The mouse-pointer setting. Off takes effect at once: nothing queued
    /// or repeated carries a pointer afterwards, and the others' copy of it
    /// is replaced by a state without one (never by a Clear, which would
    /// take the caret too).
    pub fn set_pointer_shared(&mut self, shared: bool) {
        if self.pointer_shared.swap(shared, Ordering::AcqRel) == shared {
            return;
        }
        self.republish_extras(std::time::Instant::now());
    }

    /// Host-validated task caret geometry; never contains draft text. Clearing
    /// it bypasses motion coalescing so an ended edit leaves no stale caret.
    pub fn set_task_caret(&mut self, caret: Option<TaskCaret>) {
        if self.task_caret != caret {
            self.task_caret = caret;
            self.republish_sidebar_pointer(std::time::Instant::now());
        }
    }

    /// Host-validated task scroll or media camera, at the workspace pointer cadence.
    pub fn set_surface_viewport(&mut self, viewport: Option<SurfaceViewport>) {
        if self.surface_viewport != viewport {
            self.surface_viewport = viewport;
            self.republish_sidebar_pointer(std::time::Instant::now());
        }
    }

    pub fn pointer_shared(&self) -> bool {
        self.pointer_shared.load(Ordering::Acquire)
    }

    /// Whom this window follows; `None` once it stops. Said only in rooms of
    /// a workspace where this window saw the target.
    pub fn set_following(&mut self, target: Option<FollowTarget>) {
        if self.following == target {
            return;
        }
        self.following = target;
        self.follow_seen.clear();
        self.note_target_rooms();
        self.republish_extras(std::time::Instant::now());
        self.publish_away();
    }

    /// This window as a follow target in `scope`'s room: its member's
    /// Profile and its window id.
    pub fn own_target(&self, scope: PresenceScope) -> Option<FollowTarget> {
        let own = self.own_metadata_shared(scope)?;
        Some(FollowTarget {
            profile: own.actor.profile.as_uuid(),
            window: self.window,
        })
    }

    fn is_followed_in(&self, scope: PresenceScope) -> bool {
        let Some(own) = self.own_target(scope) else {
            return false;
        };
        self.rooms.get(&scope).is_some_and(|room| {
            room.snapshot
                .peers()
                .iter()
                .any(|peer| peer.state().following == Some(own))
        })
    }

    /// The people following this window, from every room it holds: one
    /// entry per Profile.
    pub fn followers(&self) -> Vec<PeerView> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for (scope, room) in &self.rooms {
            let Some(own) = self.own_target(*scope) else {
                continue;
            };
            for peer in room.snapshot.peers() {
                if peer.state().following == Some(own) && seen.insert(peer.metadata().actor.profile)
                {
                    out.push(peer.clone());
                }
            }
        }
        out.sort_unstable_by_key(|peer| peer.key().bytes());
        out
    }

    /// Where `target` is, as this window's rooms see it: preferably the room
    /// it says it looks at, then one saying where it went, then any.
    pub fn locate(&self, target: FollowTarget) -> Option<(PresenceScope, PeerView)> {
        // The workspace source survives tab changes. Its destination wins over
        // a document source still draining an earlier frame. Use the destination
        // room only for its current scroll/camera anchor.
        let matches = |peer: &&PeerView| {
            peer.metadata().actor.profile.as_uuid() == target.profile
                && peer.metadata().window == target.window
        };
        if let Some(scope) = self.workspace_room
            && let Some(peer) = self
                .rooms
                .get(&scope)?
                .snapshot
                .peers()
                .iter()
                .find(matches)
        {
            if let View::Elsewhere { document } = peer.state().view {
                let destination = PresenceScope {
                    workspace: scope.workspace,
                    document,
                };
                if let Some(here) = self.rooms.get(&destination).and_then(|room| {
                    room.snapshot
                        .peers()
                        .iter()
                        .find(|candidate| matches(candidate) && candidate.state().view.is_here())
                }) {
                    return Some((destination, here.clone()));
                }
            }
            return Some((scope, peer.clone()));
        }
        let mut best: Option<(u8, PresenceScope, &PeerView)> = None;
        for (scope, room) in &self.rooms {
            for peer in room.snapshot.peers() {
                let meta = peer.metadata();
                if meta.actor.profile.as_uuid() != target.profile || meta.window != target.window {
                    continue;
                }
                let rank = match peer.state().view {
                    View::Here { .. } | View::Canvas { .. } => 3,
                    View::Elsewhere { .. }
                    | View::TaskList { .. }
                    | View::TaskBucket { .. }
                    | View::Media { .. }
                    | View::Away => 2,
                    View::Unstated => 1,
                };
                if best.is_none_or(|(old, ..)| rank > old) {
                    best = Some((rank, *scope, peer));
                }
            }
        }
        best.map(|(_, scope, peer)| (scope, peer.clone()))
    }
    pub fn workspace_scope(&self) -> Option<PresenceScope> {
        self.workspace_room
    }

    pub fn snapshot(&self, scope: PresenceScope) -> Option<&Arc<DocumentSnapshot>> {
        Some(&self.rooms.get(&scope)?.snapshot)
    }
    pub fn own_metadata(
        &self,
        scope: PresenceScope,
    ) -> Option<&koru_store_core::presence::envelope::SourceMeta> {
        Some(&self.rooms.get(&scope)?.ready.as_ref()?.metadata)
    }
    pub fn own_metadata_shared(&self, scope: PresenceScope) -> Option<Arc<super::SourceMeta>> {
        let room = self.rooms.get(&scope)?;
        #[cfg(feature = "test-support")]
        if room.ready.is_none() {
            return room.fixture_own.clone();
        }
        Some(room.ready.as_ref()?.metadata.clone())
    }
    /// See `crate::testing::presence_room`.
    #[cfg(feature = "test-support")]
    pub(crate) fn install_fixture_room(
        &mut self,
        scope: PresenceScope,
        own: Arc<super::SourceMeta>,
        snapshot: Arc<DocumentSnapshot>,
    ) {
        self.rooms.insert(
            scope,
            Room {
                ready: None,
                snapshot,
                fixture_own: Some(own),
            },
        );
    }
    /// See `crate::testing::presence_ready_room`.
    #[cfg(feature = "test-support")]
    pub(crate) fn install_ready_fixture_room(
        &mut self,
        scope: PresenceScope,
        own: Arc<super::SourceMeta>,
    ) {
        let source = PublicationSource::fixture(
            koru_store_core::WorkspaceId::from_uuid(scope.workspace),
            koru_store_core::DocumentId::from_uuid(scope.document),
            self.window,
        );
        self.rooms.insert(
            scope,
            Room {
                ready: Some(Ready {
                    source,
                    metadata: own,
                }),
                snapshot: DocumentSnapshot::empty(scope),
                fixture_own: None,
            },
        );
        self.desired.insert(scope);
    }
    /// See `crate::testing::presence_queued`.
    #[cfg(feature = "test-support")]
    pub(crate) fn queued_for_tests(&self, scope: PresenceScope) -> Option<Presence> {
        self.deferred.get(&scope)?.latest()?.outgoing()
    }
}
/// What a room other than the one looked at is told.
fn away_state(
    room: PresenceScope,
    focused: Option<PresenceScope>,
    following: Option<FollowTarget>,
) -> Presence {
    let view = match focused {
        Some(focused) if focused.workspace == room.workspace && focused != room => {
            View::Elsewhere {
                document: focused.document,
            }
        }
        _ => View::Away,
    };
    Presence {
        selection: PresenceV1::OnlineOnly,
        view,
        pointer: None,
        following,
        navigator: None,
        viewport: None,
        task_caret: None,
    }
}

/// A view's place as the payload says it.
fn wire_view(place: ViewPlace) -> View {
    match place {
        ViewPlace::Page(anchor) => View::Here {
            top: anchor.node.as_uuid(),
            offset: wire_offset(anchor.offset),
        },
        ViewPlace::Canvas(camera) => View::Canvas {
            center_x: wire_canvas(camera.center_x),
            center_y: wire_canvas(camera.center_y),
            zoom: wire_zoom(camera.zoom),
        },
    }
}

/// A place a member's payload says, in the terms of the view that shows
/// it; `None` when it says the member is not here.
pub(super) fn place_of(view: View) -> Option<ViewPlace> {
    match view {
        View::Here { top, offset } => Some(ViewPlace::Page(ViewAnchor {
            node: NodeId::from_uuid(top),
            offset: offset as f32,
        })),
        View::Canvas {
            center_x,
            center_y,
            zoom,
        } => Some(ViewPlace::Canvas(CanvasCamera {
            center_x: f64::from(center_x),
            center_y: f64::from(center_y),
            zoom: f64::from(zoom) / f64::from(CANVAS_ZOOM_ONE),
        })),
        View::Unstated
        | View::Elsewhere { .. }
        | View::TaskList { .. }
        | View::TaskBucket { .. }
        | View::Media { .. }
        | View::Away => None,
    }
}

/// A canvas coordinate on the wire: whole canvas units, inside `i32`; a
/// value that is not a number is the origin.
fn wire_canvas(value: f64) -> i32 {
    if value.is_finite() {
        value
            .round()
            .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
    } else {
        0
    }
}

/// A canvas zoom on the wire: thousandths, never zero; one that is not a
/// positive number is 100 %.
fn wire_zoom(zoom: f64) -> u16 {
    if zoom.is_finite() && zoom > 0.0 {
        (zoom * f64::from(CANVAS_ZOOM_ONE))
            .round()
            .clamp(1.0, f64::from(u16::MAX)) as u16
    } else {
        CANVAS_ZOOM_ONE
    }
}

/// A pointer as the payload says it; `None` for one naming no node.
fn wire_pointer(pointer: PointerAt) -> Option<Pointer> {
    match pointer {
        PointerAt::TaskPart {
            document,
            node,
            part,
            x,
            y,
        } => (x.is_finite() && y.is_finite() && matches!(part, 0..=2 | 16..=31)).then(|| {
            Pointer::TaskPart {
                document: document.as_uuid(),
                node: node.as_uuid(),
                part,
                x: (x * 1_000_000.).round() as i32,
                y: wire_fraction(y),
            }
        }),
        PointerAt::Task {
            document,
            node,
            x,
            y,
        } => (!document.as_uuid().is_nil()
            && !node.as_uuid().is_nil()
            && x.is_finite()
            && y.is_finite())
        .then(|| Pointer::Task {
            document: document.as_uuid(),
            node: node.as_uuid(),
            x: wire_fraction(x),
            y: wire_fraction(y),
        }),
        PointerAt::Media { x, y } => (x.is_finite() && y.is_finite()).then(|| Pointer::Media {
            x: (x * 1_000_000.).round() as i32,
            y: (y * 1_000_000.).round() as i32,
        }),
        PointerAt::Page { node, x, y } => (!node.as_uuid().is_nil()).then(|| Pointer::Row {
            node: node.as_uuid(),
            x: wire_coordinate(x),
            y: wire_coordinate(y),
        }),
        PointerAt::Canvas { x, y } => Some(Pointer::Canvas {
            x: wire_canvas(x),
            y: wire_canvas(y),
        }),
        PointerAt::Sidebar {
            navigator,
            node,
            x,
            y,
        } => (x.is_finite() && y.is_finite()).then(|| Pointer::Sidebar {
            navigator,
            node: node.map(|node| node.as_uuid()),
            x: wire_fraction(x),
            y: wire_fraction(y),
        }),
        PointerAt::Text {
            node,
            byte,
            downstream,
            x,
            y,
        } => (x.is_finite() && y.is_finite()).then(|| Pointer::Text {
            node: node.as_uuid(),
            byte,
            downstream,
            x: wire_coordinate(x * 64.),
            y: wire_coordinate(y * 64.),
        }),
        PointerAt::Whitespace {
            before,
            after,
            x,
            y,
        } => (x.is_finite() && y.is_finite() && (before.is_some() || after.is_some())).then(|| {
            Pointer::Whitespace {
                before: before.map(|node| node.as_uuid()),
                after: after.map(|node| node.as_uuid()),
                x: wire_offset(x * 65535.),
                y: wire_offset(
                    y * if before.is_some() && after.is_some() {
                        65535.
                    } else {
                        64.
                    },
                ),
            }
        }),
        PointerAt::Picture { node, x, y } => {
            (x.is_finite() && y.is_finite()).then(|| Pointer::Picture {
                node: node.as_uuid(),
                x: wire_fraction(x),
                y: wire_fraction(y),
            })
        }
        PointerAt::Surface { x, y } => (x.is_finite() && y.is_finite()).then(|| Pointer::Surface {
            x: (x.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16,
            y: (y.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16,
        }),
    }
}

fn wire_fraction(value: f32) -> u16 {
    (value.clamp(0., 1.) * f32::from(u16::MAX)).round() as u16
}

fn wire_offset(offset: f32) -> i32 {
    if offset.is_finite() {
        offset.round().clamp(i32::MIN as f32, i32::MAX as f32) as i32
    } else {
        0
    }
}

fn wire_coordinate(value: f32) -> i16 {
    if value.is_finite() {
        value
            .round()
            .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
    } else {
        0
    }
}

impl Drop for WindowPresence {
    fn drop(&mut self) {
        self.retire();
    }
}
