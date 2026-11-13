// SPDX-License-Identifier: MPL-2.0

//! One UI controller per actual hosted window. Only its private worker can
//! produce a ready source or a received-peer snapshot.
use super::{
    PresenceScope, Refused,
    capture::{LocalSelection, ViewDisposition},
    received::DocumentSnapshot,
};
use crate::Workspace;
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
}
struct CaptureKey {
    source: PublicationSource,
    privacy: u64,
    version: Vec<u8>,
    selection: LocalSelection,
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
    has_location: bool,
    deferred: HashMap<PresenceScope, worker::PendingRoom>,
    desired_dirty: bool,
    demand_reentered: HashSet<PresenceScope>,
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
            has_location: false,
            deferred: HashMap::new(),
            desired_dirty: false,
            demand_reentered: HashSet::new(),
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
            let predecessor = old.worker.take();
            let mut next = Self::new(window, wake);
            next.worker = predecessor;
            *slot = Some(next);
            return;
        }
        *slot = Some(Self::new(window, wake));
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
            .map(|_| std::time::Instant::now() + std::time::Duration::from_millis(50))
    }
    pub fn retire(&mut self) {
        self.closed.store(true, Ordering::Release);
        if let Some(worker) = &self.worker {
            worker.stop();
        }
        self.rooms.clear();
        self.desired.clear();
        self.demand_reentered.clear();
        self.deferred.clear();
        self.captured = None;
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
        if self.captured.as_ref().is_some_and(|key| {
            key.source == ready.source
                && key.privacy == privacy
                && key.version == prepared_version
                && key.selection == selection
        }) {
            return;
        }
        // Raw editor byte indices describe its prepared body, not an arbitrary
        // newer replica. Validate only when the captured input changes; equal
        // cached frames never decode vectors or walk text again.
        if !actual.matches_version(prepared_version) {
            self.clear_location();
            return;
        }
        let Some(location) =
            workspace.capture_presence_location(actual, disposition, selection.clone())
        else {
            self.clear_location();
            return;
        };
        let has_location = matches!(
            location.payload,
            PresenceV1::Text { .. } | PresenceV1::Blocks { .. }
        );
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
        Some(self.rooms.get(&scope)?.ready.as_ref()?.metadata.clone())
    }
}
impl Drop for WindowPresence {
    fn drop(&mut self) {
        self.retire();
    }
}
