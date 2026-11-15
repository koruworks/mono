// SPDX-License-Identifier: MPL-2.0

//! One UI controller per actual hosted window. Only its private worker can
//! produce a ready source or a received-peer snapshot.
use super::{
    PresenceScope, Refused,
    capture::{LocalSelection, ViewDisposition},
    received::DocumentSnapshot,
};
use crate::Workspace;
use crate::store::presence::ReplicaLease;
use koru_api_client::sync::presence::PublicationSource;
use koru_core::{DocumentId, NodeId, WorkspaceDoc};
use koru_store_core::presence::{MAX_SOURCES_PER_CONNECTION, PresenceId, PresenceV1};
use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

mod worker;
use worker::{Pending, Ready, Worker};
#[cfg(test)]
mod tests;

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
        *self = next;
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
        self.worker
            .as_ref()
            .filter(|worker| worker.stopping())
            .and(self.stop_recheck)
            .and_then(|recheck| recheck.deadline())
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
    }

    /// Demand comes only from actual shown document owners with positive
    /// shared standing. No HTTP/discovery or document traversal occurs here.
    pub fn reconcile(
        &mut self,
        workspace: &Workspace,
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
        let mut desired = HashSet::new();
        for scope in documents
            .into_iter()
            .filter_map(|document| workspace.presence_scope_for_document(document))
        {
            if !desired.contains(&scope) && desired.len() == MAX_SOURCES_PER_CONNECTION {
                return Err(Refused::Capacity);
            }
            desired.insert(scope);
        }
        if desired != self.desired {
            self.demand_reentered
                .extend(desired.difference(&self.desired).copied());
            self.boundary();
            self.rooms.retain(|scope, _| desired.contains(scope));
            self.deferred.retain(|scope, _| desired.contains(scope));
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
                self.closed.clone(),
                self.privacy.clone(),
                self.wake.clone(),
            )
            .ok();
            self.client_epoch = self
                .worker
                .is_some()
                .then(|| workspace.store_client_epoch());
            self.desired_dirty = true;
        }
        self.flush();
        Ok(())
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
        if self.focus != Some(focus) {
            self.boundary();
            self.focus = Some(focus);
        }
    }

    pub fn capture(
        &mut self,
        view: u64,
        workspace: &Workspace,
        actual: &WorkspaceDoc,
        disposition: ViewDisposition,
        selection: LocalSelection,
        prepared_version: &[u8],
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
        let privacy = self.privacy.load(Ordering::Acquire);
        match self
            .captured
            .as_ref()
            .map(|key| key.reuse(&ready.source, privacy, prepared_version, &selection))
        {
            Some(Reuse::Unchanged) => return,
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
        let location = actual
            .matches_version(prepared_version)
            .then(|| workspace.capture_presence_location(actual, disposition, selection.clone()))
            .flatten();
        let Some(location) = location else {
            self.clear_location();
            self.refused = Some(Refusal {
                source: ready.source,
                privacy: self.privacy.load(Ordering::Acquire),
                version: prepared_version.to_vec(),
                selection,
                stamp,
            });
            return;
        };
        let has_location = matches!(
            location.payload,
            PresenceV1::Text { .. } | PresenceV1::Blocks { .. }
        );
        let lease = has_location.then(|| (location.scope, location.lease.clone()));
        if self.has_location && !has_location {
            self.boundary();
        }
        let privacy = self.privacy.load(Ordering::Acquire);
        let pending = Pending::location(
            ready.source,
            privacy,
            location,
            self.closed.clone(),
            self.privacy.clone(),
        );
        self.queue(scope, pending);
        self.has_location = has_location;
        self.captured = Some(CaptureKey {
            source: ready.source,
            privacy,
            version: prepared_version.to_vec(),
            selection,
            lease,
        });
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
        self.captured = None;
        self.refused = None;
        self.has_location = false;
        let sources: Vec<_> = self
            .rooms
            .iter()
            .filter_map(|(scope, room)| Some((*scope, room.ready.as_ref()?.source)))
            .collect();
        for (scope, source) in sources {
            self.queue(
                scope,
                Pending::clear(source, privacy, self.closed.clone(), self.privacy.clone()),
            );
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
        // A contention wake can carry no output: it still releases deferred
        // demand/Clear commands after the worker has drained its mailbox.
        self.flush();
        let Some(worker) = &self.worker else {
            return false;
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
            return false;
        }
        let mut changed = false;
        if batch.reset {
            for (scope, room) in &mut self.rooms {
                room.ready = None;
                room.snapshot = DocumentSnapshot::empty(*scope);
            }
            self.captured = None;
            self.refused = None;
            self.has_location = false;
            self.deferred.clear();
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
                self.queue(
                    scope,
                    Pending::clear(source, privacy, self.closed.clone(), self.privacy.clone()),
                );
            }
        }
        self.flush();
        changed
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
}
impl Drop for WindowPresence {
    fn drop(&mut self) {
        self.retire();
    }
}
