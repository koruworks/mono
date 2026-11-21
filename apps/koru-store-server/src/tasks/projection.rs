// SPDX-License-Identifier: MPL-2.0

//! The task-only projection. The general derived readers never open this
//! partition. A shared cohort is readable only after its exact manifest and
//! member basis have completed a sweep in this process.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use koru_projection::model::ListedDocument;
use koru_projection::worker::{PositionsError, Source, Sweeps};
use koru_store_api::AppState;
use koru_store_core::service::{Committed, LocalReadPublication};
use koru_store_core::{Code, DocumentId, Error, Result, WorkspaceId};

use crate::WorkerStore;

pub(crate) type Feed = Arc<Mutex<BTreeMap<(WorkspaceId, DocumentId), Committed>>>;

pub(super) struct ProjectionScope {
    pub(super) private: BTreeSet<WorkspaceId>,
    shared: BTreeMap<WorkspaceId, SharedCut>,
}

impl ProjectionScope {
    pub(super) fn capture(state: &AppState, requested: &[WorkspaceId]) -> Result<Self> {
        let mut store = state
            .store
            .lock()
            .map_err(|_| Error::bare(Code::Internal))?;
        let ids: BTreeSet<_> = requested.iter().copied().collect();
        let mut scope = Self {
            private: BTreeSet::new(),
            shared: BTreeMap::new(),
        };
        for workspace in store.workspaces()? {
            let id = workspace.id;
            if !ids.is_empty() && !ids.contains(&id) {
                continue;
            }
            match current_cut(&mut store, id) {
                Ok(Some(cut)) => {
                    scope.shared.insert(id, cut);
                }
                Ok(None) => {
                    scope.private.insert(id);
                }
                Err(_) if ids.is_empty() => {}
                Err(error) => return Err(error),
            }
        }
        if !ids.is_empty() && scope.private.len() + scope.shared.len() != ids.len() {
            return Err(Error::bare(Code::Forbidden));
        }
        Ok(scope)
    }

    pub(super) fn workspaces(&self) -> impl Iterator<Item = WorkspaceId> + '_ {
        self.private.iter().chain(self.shared.keys()).copied()
    }

    pub(super) fn validate_membership(&self, store: &mut WorkerStore) -> Result<()> {
        crate::legacy_private::validate(store, &self.private)?;
        for cut in self.shared.values() {
            let mut local = store.local_client();
            local.refresh_local_read_publication(&cut.reader)?;
            local.publish_local_read_frame(&cut.reader, &mut || Ok(()))?;
        }
        Ok(())
    }

    pub(super) fn validate(&self, store: &mut WorkerStore) -> Result<()> {
        crate::legacy_private::validate(store, &self.private)?;
        for (&workspace, cut) in &self.shared {
            validate_cut(store, workspace, cut)?;
        }
        Ok(())
    }
}

#[derive(Clone)]
struct SharedCut {
    manifest: DocumentId,
    version: loro::VersionVector,
    reader: LocalReadPublication,
}

fn current_cut(store: &mut WorkerStore, workspace: WorkspaceId) -> Result<Option<SharedCut>> {
    if !store.has_shared_authority(workspace)? {
        return Ok(None);
    }
    let mut store = store.local_client();
    let manifest = store.manifest_id(workspace)?;
    let reader = store.prepare_local_read_publication(workspace, manifest)?;
    let version = store.version(workspace, manifest)?;
    Ok(Some(SharedCut {
        manifest,
        version,
        reader,
    }))
}

fn validate_cut(store: &mut WorkerStore, workspace: WorkspaceId, cut: &SharedCut) -> Result<()> {
    let mut store = store.local_client();
    store.refresh_local_read_publication(&cut.reader)?;
    store.publish_local_read_frame(&cut.reader, &mut || Ok(()))?;
    if store.version(workspace, cut.manifest)? != cut.version {
        return Err(Error::bare(Code::IdempotencyConflict));
    }
    Ok(())
}

struct Cohort {
    cut: SharedCut,
    ticket: u64,
    requested_at: std::time::Instant,
}

#[derive(Default)]
pub(crate) struct Cohorts {
    pub(crate) publication: Arc<Mutex<()>>,
    scopes: Mutex<BTreeMap<WorkspaceId, Cohort>>,
    pulse: Pulse,
}

impl Cohorts {
    fn ticket(&self, workspace: WorkspaceId) -> Option<u64> {
        self.scopes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&workspace)
            .map(|cohort| cohort.ticket)
    }

    pub(super) fn partition(
        &self,
        scope: &ProjectionScope,
        sweeps: &Sweeps,
        mut clear: impl FnMut(WorkspaceId) -> std::result::Result<(), super::TaskServiceError>,
    ) -> std::result::Result<(Vec<WorkspaceId>, Vec<WorkspaceId>), super::TaskServiceError> {
        let mut ready: Vec<_> = scope.private.iter().copied().collect();
        let mut updating = Vec::new();
        let mut cohorts = self.scopes.lock().unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        for (&workspace, cut) in &scope.shared {
            let previous = cohorts.get(&workspace);
            let new_reader = previous
                .is_none_or(|cohort| !cohort.cut.reader.same_original_shared_reader(&cut.reader));
            if new_reader {
                // The worker and query use the same database. Clear before
                // issuing the new ticket, so no old row can satisfy readiness.
                clear(workspace)?;
            }
            let stalled = previous.is_some_and(|cohort| {
                sweeps.finished(workspace) < cohort.ticket
                    && now.duration_since(cohort.requested_at) >= std::time::Duration::from_secs(10)
            });
            if stalled && !new_reader {
                // Once per bounded retry, not once per query. A successful
                // HTTP response can still contain no readable shared rows.
                tracing::warn!(
                    "shared task index has not finished its admitted sweep; requesting another pass"
                );
            }
            let needs_sweep = new_reader
                || stalled
                || previous.is_some_and(|cohort| cohort.cut.version != cut.version);
            if needs_sweep {
                cohorts.insert(
                    workspace,
                    Cohort {
                        cut: cut.clone(),
                        ticket: sweeps.request(workspace),
                        requested_at: now,
                    },
                );
            }
            if cohorts
                .get(&workspace)
                .is_some_and(|cohort| sweeps.finished(workspace) >= cohort.ticket)
            {
                ready.push(workspace);
            } else {
                updating.push(workspace);
            }
        }
        Ok((ready, updating))
    }
}

struct Pulse {
    instance: uuid::Uuid,
    sequence: Mutex<BTreeMap<WorkspaceId, u64>>,
    changed: std::sync::Condvar,
}

impl Default for Pulse {
    fn default() -> Self {
        Self {
            instance: uuid::Uuid::new_v4(),
            sequence: Mutex::default(),
            changed: std::sync::Condvar::new(),
        }
    }
}

impl Cohorts {
    pub(super) fn wait(
        &self,
        watch: koru_store_wire::tasks::WatchTasks,
    ) -> koru_store_wire::tasks::TaskRevision {
        self.wait_for(watch, std::time::Duration::from_secs(4))
    }

    fn wait_for(
        &self,
        watch: koru_store_wire::tasks::WatchTasks,
        timeout: std::time::Duration,
    ) -> koru_store_wire::tasks::TaskRevision {
        let pulse = &self.pulse;
        let read = |sequence: &BTreeMap<WorkspaceId, u64>| koru_store_wire::tasks::TaskRevision {
            instance: pulse.instance,
            sequence: sequence.get(&watch.workspace).copied().unwrap_or(0),
        };
        let sequence = pulse
            .sequence
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let (sequence, _) = pulse
            .changed
            .wait_timeout_while(sequence, timeout, |sequence| {
                watch.after == Some(read(sequence))
            })
            .unwrap_or_else(|error| error.into_inner());
        read(&sequence)
    }

    fn signal(&self, workspace: WorkspaceId) {
        let mut sequence = self
            .pulse
            .sequence
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let revision = sequence.entry(workspace).or_default();
        *revision = revision.wrapping_add(1);
        drop(sequence);
        self.pulse.changed.notify_all();
    }
}

pub(crate) struct TaskWake {
    cohorts: Arc<Cohorts>,
    task_digests: BTreeMap<(WorkspaceId, DocumentId), u64>,
}

impl TaskWake {
    pub(crate) fn new(cohorts: Arc<Cohorts>) -> Self {
        Self {
            cohorts,
            task_digests: BTreeMap::new(),
        }
    }
}

impl koru_projection::Consumer for TaskWake {
    fn name(&self) -> &str {
        "task-revision"
    }

    fn projected(&mut self, doc: &koru_projection::DocumentProjection) {
        use std::hash::{Hash, Hasher};
        let key = (doc.workspace, doc.document);
        if doc.nodes.is_empty() {
            if self.task_digests.remove(&key).is_some() {
                self.cohorts.signal(doc.workspace);
            }
            return;
        }
        let mut digest = std::hash::DefaultHasher::new();
        doc.nodes.hash(&mut digest);
        let digest = digest.finish();
        if self.task_digests.insert(key, digest) != Some(digest) {
            self.cohorts.signal(doc.workspace);
        }
    }

    fn removed(&mut self, workspace: WorkspaceId, document: DocumentId) {
        if self.task_digests.remove(&(workspace, document)).is_some() {
            self.cohorts.signal(workspace);
        }
    }

    fn listing_changed(&mut self, workspace: WorkspaceId) {
        self.cohorts.signal(workspace);
    }

    fn source_incompatible(&mut self, workspace: WorkspaceId, _: DocumentId) {
        self.cohorts.signal(workspace);
    }

    fn sweep_completed(&mut self, workspace: WorkspaceId, ticket: u64) {
        if self.cohorts.ticket(workspace) == Some(ticket) {
            self.cohorts.signal(workspace);
        }
    }
}

struct CapturedTaskDocument {
    workspace: WorkspaceId,
    document: DocumentId,
    cohort: Option<u64>,
    permit: Option<LocalReadPublication>,
    modified_at: Option<i64>,
}

pub(crate) struct TaskSource {
    state: Arc<AppState>,
    feed: Feed,
    cohorts: Arc<Cohorts>,
    original_document: RefCell<Option<CapturedTaskDocument>>,
    original_listing: RefCell<Option<(WorkspaceId, Option<u64>, Option<SharedCut>)>>,
}

impl TaskSource {
    pub(crate) fn new(state: Arc<AppState>, feed: Feed, cohorts: Arc<Cohorts>) -> Self {
        Self {
            state,
            feed,
            cohorts,
            original_document: RefCell::new(None),
            original_listing: RefCell::new(None),
        }
    }

    fn with_store<T>(
        &self,
        workspace: WorkspaceId,
        read: impl FnOnce(&mut WorkerStore, bool) -> Result<T>,
    ) -> std::result::Result<T, String> {
        let mut store = self
            .state
            .store
            .lock()
            .map_err(|_| "the store lock is poisoned")?;
        let cut = current_cut(&mut store, workspace).map_err(|error| error.to_string())?;
        let value = if cut.is_some() {
            read(&mut store.local_client(), true)
        } else {
            read(&mut store, false)
        }
        .map_err(|error| error.to_string())?;
        if let Some(cut) = cut {
            validate_cut(&mut store, workspace, &cut).map_err(|error| error.to_string())?;
        }
        Ok(value)
    }
}

impl Source for TaskSource {
    fn fork(&self, ws: WorkspaceId, id: DocumentId) -> std::result::Result<loro::LoroDoc, String> {
        let cohort = self.cohorts.ticket(ws);
        let (fork, permit, modified_at) = self.with_store(ws, |store, shared| {
            if shared {
                let (fork, permit, stamp) = store.fork_shared_task_document(ws, id)?;
                Ok((fork, Some(permit), stamp))
            } else {
                let fork = store.fork_document(ws, id)?;
                Ok((fork, None, None))
            }
        })?;
        self.original_document.replace(Some(CapturedTaskDocument {
            workspace: ws,
            document: id,
            cohort,
            permit,
            modified_at: modified_at.map(|at| at.millis()),
        }));
        Ok(fork)
    }

    fn before_replace(&self, ws: WorkspaceId, id: DocumentId) -> std::result::Result<(), String> {
        let Some(original) = self.original_document.take() else {
            return Err("the task projection has no captured source".into());
        };
        if original.workspace != ws
            || original.document != id
            || original.cohort != self.cohorts.ticket(ws)
        {
            return Err("the task projection source changed".into());
        }
        let mut store = self
            .state
            .store
            .lock()
            .map_err(|_| "the store lock is poisoned")?;
        let result = match original.permit {
            Some(permit) => {
                let mut local = store.local_client();
                local
                    .refresh_local_read_publication(&permit)
                    .and_then(|()| local.publish_local_read_frame(&permit, &mut || Ok(())))
            }
            None if matches!(store.has_shared_authority(ws), Ok(false)) => Ok(()),
            None => Err(Error::bare(Code::IdempotencyConflict)),
        };
        result.map_err(|error| error.to_string())
    }

    fn revision(&self, ws: WorkspaceId, id: DocumentId) -> std::result::Result<Vec<u8>, String> {
        self.with_store(ws, |store, _| store.version(ws, id).map(|v| v.encode()))
    }

    fn positions(
        &self,
        ws: WorkspaceId,
    ) -> std::result::Result<Vec<(DocumentId, Vec<u8>)>, PositionsError> {
        self.with_store(ws, |store, shared| {
            if shared {
                store.shared_task_document_positions(ws)
            } else {
                store.document_positions(ws)
            }
        })
        .map_err(PositionsError::Other)
    }

    fn modified_at(
        &self,
        ws: WorkspaceId,
        id: DocumentId,
    ) -> std::result::Result<Option<i64>, String> {
        let original = self.original_document.borrow();
        let source = original
            .as_ref()
            .filter(|source| source.workspace == ws && source.document == id)
            .ok_or_else(|| "the task projection has no matching durable source stamp".to_owned())?;
        if source.permit.is_some() {
            return Ok(source.modified_at);
        }
        self.with_store(ws, |store, _| {
            store
                .document_updated_at(ws, id)
                .map(|at| at.map(|at| at.millis()))
        })
    }

    fn entries(&self, ws: WorkspaceId) -> std::result::Result<Vec<ListedDocument>, String> {
        let cohort = self.cohorts.ticket(ws);
        let mut store = self
            .state
            .store
            .lock()
            .map_err(|_| "the store lock is poisoned")?;
        let original = current_cut(&mut store, ws).map_err(|error| error.to_string())?;
        let entries = if original.is_some() {
            store.local_client().documents(ws)
        } else {
            store.documents(ws)
        }
        .map_err(|error| error.to_string())?
        .into_iter()
        .map(|e| ListedDocument {
            document: e.id,
            parent: e.parent,
            ordinal: e.ordinal,
            title: e.title,
            kind: e.kind,
            mime: e.mime,
            trashed_at: e.trashed_at.map(|at| at.millis()),
            trashed_by: e.trashed_by,
        })
        .collect();
        self.original_listing.replace(Some((ws, cohort, original)));
        Ok(entries)
    }

    fn before_replace_listing(&self, ws: WorkspaceId) -> std::result::Result<(), String> {
        let Some((workspace, cohort, cut)) = self.original_listing.take() else {
            return Err("the task listing has no captured source".into());
        };
        if workspace != ws || cohort != self.cohorts.ticket(ws) {
            return Err("the task listing source changed".into());
        }
        let mut store = self
            .state
            .store
            .lock()
            .map_err(|_| "the store lock is poisoned")?;
        let result = match cut {
            Some(cut) => validate_cut(&mut store, ws, &cut),
            None if matches!(store.has_shared_authority(ws), Ok(false)) => Ok(()),
            None => Err(Error::bare(Code::IdempotencyConflict)),
        };
        result.map_err(|error| error.to_string())
    }

    fn workspaces(&self) -> std::result::Result<Vec<(WorkspaceId, String)>, String> {
        let store = self
            .state
            .store
            .lock()
            .map_err(|_| "the store lock is poisoned")?;
        store
            .workspaces()
            .map_err(|e| e.to_string())
            .map(|workspaces| workspaces.into_iter().map(|w| (w.id, w.name)).collect())
    }

    fn take_committed(&self) -> Vec<Committed> {
        let mut changes = std::mem::take(&mut *self.feed.lock().unwrap_or_else(|e| e.into_inner()));
        if let Ok(mut store) = self.state.store.lock() {
            for change in store.take_shared_task_committed() {
                changes.insert((change.workspace, change.document), change);
            }
        }
        changes.into_values().collect()
    }
}

#[cfg(test)]
mod tests;
