// SPDX-License-Identifier: MPL-2.0

use super::{FetchError, Pair, budget};
use crate::daemon::invitations::{LocalAuthority, authority, live::session};
use koru_store_api::AppState;
use koru_store_core::scoped_content::Target;
use koru_store_core::service::LocalReadPublication;
use koru_store_core::shared_blobs::ReferenceExtractor;
use koru_store_core::{BlobHash, Code, DocumentId, Error, ProfileId, Result, WorkspaceId};
use koru_store_wire::{
    AttachmentDemand, AttachmentRevision, AttachmentScope, AttachmentStatus,
    AttachmentStatusUpdate, MAX_ATTACHMENT_STATUS_BATCH, WaitAttachmentStatus,
};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, watch};
use tokio::time::Instant;

const MAX_TRACKED: usize = 512;
const MAX_RUNNING: usize = 4;
const MAX_PEERS: usize = 8;
const MAX_SERVING: usize = 4;
pub(in crate::daemon::invitations) const STATUS_WAIT: Duration = Duration::from_secs(8);

struct Job {
    permit: Option<LocalReadPublication>,
    demand: AttachmentDemand,
    visible: bool,
    updates: watch::Sender<AttachmentStatusUpdate>,
    running: bool,
    retry_missing: bool,
    woke_during_round: bool,
    backoff: HashMap<ProfileId, Instant>,
}

impl Job {
    fn matches(&self, original: Option<&LocalReadPublication>) -> bool {
        match (self.permit.as_ref(), original) {
            (Some(held), Some(original)) => held.same_original_shared_reader(original),
            (None, None) => cfg!(test),
            _ => false,
        }
    }

    fn schedule_after_round(
        &mut self,
        demand: AttachmentDemand,
        status: AttachmentStatus,
        retry_missing: bool,
        failed_peers: Vec<ProfileId>,
    ) -> AttachmentStatus {
        self.running = false;
        self.retry_missing = retry_missing;
        for peer in failed_peers {
            if self.backoff.len() < MAX_PEERS {
                self.backoff
                    .insert(peer, Instant::now() + Duration::from_secs(30 * 60));
            }
        }
        let upgraded = matches!(status, AttachmentStatus::LargePicture { .. })
            && demand == AttachmentDemand::BackgroundPicture
            && self.demand != demand;
        if upgraded || (retry_missing && self.woke_during_round) {
            AttachmentStatus::Queued
        } else {
            status
        }
    }
}

pub(in crate::daemon::invitations) struct Jobs {
    jobs: Mutex<HashMap<AttachmentScope, Job>>,
    receives_enabled: bool,
    scans: Mutex<HashSet<(WorkspaceId, Option<DocumentId>)>>,
    instance: uuid::Uuid,
    sequence: AtomicU64,
    changes: watch::Sender<()>,
    work_mode: watch::Sender<()>,
    budget: budget::Budget,
    serving: Arc<tokio::sync::Semaphore>,
    pulses: broadcast::Sender<WorkspaceId>,
}

impl Default for Jobs {
    fn default() -> Self {
        Self {
            jobs: Default::default(),
            receives_enabled: true,
            scans: Default::default(),
            instance: uuid::Uuid::new_v4(),
            sequence: AtomicU64::new(0),
            changes: watch::channel(()).0,
            work_mode: watch::channel(()).0,
            budget: Default::default(),
            serving: Arc::new(tokio::sync::Semaphore::new(MAX_SERVING)),
            pulses: broadcast::channel(32).0,
        }
    }
}

fn refused() -> Error {
    Error::bare(Code::Forbidden)
}

impl Jobs {
    pub(in crate::daemon::invitations) fn disable_receives(&mut self) {
        self.receives_enabled = false;
    }

    pub(in crate::daemon::invitations) fn update(
        &self,
        scope: AttachmentScope,
        status: AttachmentStatus,
    ) -> AttachmentStatusUpdate {
        // Job mutations call this under the jobs lock and install the new
        // value before unlocking, so a woken snapshot sees the change.
        self.changes.send_replace(());
        AttachmentStatusUpdate {
            scope,
            revision: AttachmentRevision {
                instance: self.instance,
                sequence: self.sequence.fetch_add(1, Ordering::Relaxed) + 1,
            },
            status,
        }
    }

    /// At most one visible update per percentage point. The guarded status
    /// publication still validates the original reader before delivering it.
    fn receiving(&self, scope: &AttachmentScope, received: u64, total: u64) {
        let Ok(mut jobs) = self.jobs.lock() else {
            return;
        };
        let Some(job) = jobs.get_mut(scope).filter(|job| job.running) else {
            return;
        };
        let received = received.min(total);
        let status = AttachmentStatus::Receiving { received, total };
        let old = job.updates.borrow().status;
        if matches!(old, AttachmentStatus::Available { .. }) {
            return;
        }
        if let AttachmentStatus::Receiving {
            received: before,
            total: previous,
        } = old
        {
            let percent = |n: u64| u128::from(n) * 100 / u128::from(total.max(1));
            if previous == total && percent(before) == percent(received) {
                return;
            }
        }
        job.updates.send_replace(self.update(scope.clone(), status));
    }

    pub(in crate::daemon::invitations) fn try_serve(
        &self,
    ) -> Option<tokio::sync::OwnedSemaphorePermit> {
        self.serving.clone().try_acquire_owned().ok()
    }

    pub(in crate::daemon::invitations) fn supplied(&self, scope: AttachmentScope, size: u64) {
        let workspace = scope.workspace;
        if let Ok(mut jobs) = self.jobs.lock()
            && let Some(job) = jobs.get_mut(&scope)
        {
            job.retry_missing = false;
            job.updates
                .send_replace(self.update(scope, AttachmentStatus::Available { size }));
        }
        let _ = self.pulses.send(workspace);
    }

    pub(in crate::daemon::invitations) fn pulses(&self) -> broadcast::Receiver<WorkspaceId> {
        self.pulses.subscribe()
    }

    pub(in crate::daemon::invitations) fn remember(
        &self,
        scope: AttachmentScope,
        demand: AttachmentDemand,
        permit: Option<LocalReadPublication>,
        visible: bool,
    ) -> Result<AttachmentStatusUpdate> {
        self.remember_demand(scope, demand, permit, visible, false)
    }

    pub(in crate::daemon::invitations) fn remember_offline(
        &self,
        scope: AttachmentScope,
        demand: AttachmentDemand,
        permit: LocalReadPublication,
    ) -> Result<AttachmentStatusUpdate> {
        self.remember_demand(scope, demand, Some(permit), true, true)
    }

    pub(in crate::daemon::invitations) fn working_mode_changed(&self) {
        self.work_mode.send_replace(());
    }

    pub(in crate::daemon::invitations) async fn until_offline(
        &self,
        shared: &session::Shared,
        workspace: WorkspaceId,
    ) {
        let mut mode = self.work_mode.subscribe();
        while !shared.working_offline(workspace) && mode.changed().await.is_ok() {}
    }

    fn remember_demand(
        &self,
        scope: AttachmentScope,
        demand: AttachmentDemand,
        permit: Option<LocalReadPublication>,
        visible: bool,
        offline: bool,
    ) -> Result<AttachmentStatusUpdate> {
        if !self.receives_enabled {
            return Ok(self.update(scope, AttachmentStatus::Unavailable));
        }
        let mut jobs = self.jobs.lock().map_err(|_| refused())?;
        if let Some(job) = jobs.get(&scope)
            && !job.matches(permit.as_ref())
        {
            if job.running {
                return Ok(self.update(scope, AttachmentStatus::Unavailable));
            }
            jobs.remove(&scope);
        }
        if let Some(job) = jobs.get_mut(&scope) {
            job.visible |= visible;
            if offline {
                job.demand = demand;
                job.retry_missing = true;
                if !job.running {
                    job.updates
                        .send_replace(self.update(scope, AttachmentStatus::Unavailable));
                }
                return Ok(job.updates.borrow().clone());
            }
            if !job.running
                && matches!(
                    job.updates.borrow().status,
                    AttachmentStatus::Available { .. }
                )
            {
                // This caller only remembers a pair whose object was absent.
                job.updates
                    .send_replace(self.update(scope.clone(), AttachmentStatus::Queued));
            }
            if demand != AttachmentDemand::BackgroundPicture {
                job.demand = demand;
                if !job.running
                    && matches!(
                        job.updates.borrow().status,
                        AttachmentStatus::LargePicture { .. }
                            | AttachmentStatus::FreeSpace
                            | AttachmentStatus::WorkspaceBudget
                    )
                {
                    job.updates
                        .send_replace(self.update(scope, AttachmentStatus::Queued));
                }
            }
            return Ok(job.updates.borrow().clone());
        }
        if jobs.len() >= MAX_TRACKED {
            let evict = jobs
                .iter()
                .filter(|(_, job)| !job.running && job.updates.receiver_count() == 0)
                .filter_map(|(scope, job)| {
                    let status = job.updates.borrow();
                    let available = matches!(status.status, AttachmentStatus::Available { .. });
                    (available || (visible && !job.visible)).then_some((
                        !available,
                        status.revision.sequence,
                        scope,
                    ))
                })
                .min_by_key(|(missing, sequence, _)| (*missing, *sequence))
                .map(|(_, _, scope)| scope.clone());
            let Some(evict) = evict else {
                return Ok(self.update(scope, AttachmentStatus::Unavailable));
            };
            jobs.remove(&evict);
        }
        let status = if offline {
            AttachmentStatus::Unavailable
        } else {
            AttachmentStatus::Queued
        };
        let update = self.update(scope.clone(), status);
        jobs.insert(
            scope,
            Job {
                permit,
                demand,
                visible,
                updates: watch::channel(update.clone()).0,
                running: false,
                retry_missing: offline,
                woke_during_round: false,
                backoff: HashMap::new(),
            },
        );
        Ok(update)
    }

    pub(in crate::daemon::invitations) async fn wait(
        &self,
        scope: AttachmentScope,
        after: AttachmentRevision,
        original: &LocalReadPublication,
    ) -> Result<AttachmentStatusUpdate> {
        let mut updates = self
            .jobs
            .lock()
            .map_err(|_| refused())?
            .get(&scope)
            .filter(|job| job.matches(Some(original)))
            .map(|job| job.updates.subscribe());
        let Some(updates) = updates.as_mut() else {
            tokio::time::sleep(STATUS_WAIT).await;
            return Ok(AttachmentStatusUpdate {
                scope,
                revision: after,
                status: AttachmentStatus::Unavailable,
            });
        };
        if updates.borrow_and_update().revision == after {
            let _ = tokio::time::timeout(STATUS_WAIT, updates.changed()).await;
        }
        let current = updates.borrow().clone();
        Ok(current)
    }

    pub(in crate::daemon::invitations) async fn wait_batch(
        &self,
        requests: Vec<WaitAttachmentStatus>,
    ) -> Result<Vec<(AttachmentStatusUpdate, LocalReadPublication)>> {
        if requests.len() > MAX_ATTACHMENT_STATUS_BATCH
            || requests
                .iter()
                .map(|request| &request.scope)
                .collect::<HashSet<_>>()
                .len()
                != requests.len()
        {
            return Err(Error::bare(Code::InvalidRequest));
        }
        // Subscribe before capturing watches, so a change between these
        // operations remains observable even if the publisher already left.
        let mut changes = self.changes.subscribe();
        let deadline = Instant::now() + STATUS_WAIT;
        let requested: Vec<_> = {
            let jobs = self.jobs.lock().map_err(|_| refused())?;
            requests
                .into_iter()
                .filter_map(|request| {
                    let permit = jobs.get(&request.scope)?.permit.as_ref()?.clone();
                    Some((request, permit))
                })
                .collect()
        };
        if requested.is_empty() {
            tokio::time::sleep_until(deadline).await;
            return Ok(Vec::new());
        }
        loop {
            changes.borrow_and_update();
            let changed: Vec<_> = {
                let jobs = self.jobs.lock().map_err(|_| refused())?;
                requested
                    .iter()
                    .filter_map(|(request, permit)| {
                        let job = jobs.get(&request.scope)?;
                        if !job.matches(Some(permit)) {
                            return None;
                        }
                        let update = job.updates.borrow();
                        let revision = update.revision;
                        (revision.instance != request.after.instance
                            || revision.sequence > request.after.sequence)
                            .then(|| (update.clone(), permit.clone()))
                    })
                    .collect()
            };
            if !changed.is_empty() {
                return Ok(changed);
            }
            if !matches!(
                tokio::time::timeout_at(deadline, changes.changed()).await,
                Ok(Ok(()))
            ) {
                return Ok(Vec::new());
            }
        }
    }

    pub(in crate::daemon::invitations) fn retry_missing(&self, workspace: WorkspaceId) {
        let Ok(mut jobs) = self.jobs.lock() else {
            return;
        };
        for (scope, job) in jobs.iter_mut() {
            if scope.workspace != workspace {
                continue;
            }
            if job.running {
                job.woke_during_round = true;
            } else if job.retry_missing {
                job.retry_missing = false;
                job.updates
                    .send_replace(self.update(scope.clone(), AttachmentStatus::Queued));
            }
        }
    }

    pub(in crate::daemon::invitations) fn scan_current(
        &self,
        state: Arc<AppState>,
        local: Arc<LocalAuthority>,
        shared: Arc<session::Shared>,
        workspace: WorkspaceId,
        document: Option<DocumentId>,
    ) {
        if let Some(reader) = state.reading_service() {
            reader.shared_parent_changed(workspace, document);
        }
        if !self.receives_enabled || shared.working_offline(workspace) {
            return;
        }
        let key = (workspace, document);
        {
            let Ok(mut scans) = self.scans.lock() else {
                return;
            };
            if scans.len() >= MAX_RUNNING || !scans.insert(key) {
                return;
            }
        }
        tokio::spawn(async move {
            let scan_state = state.clone();
            let candidates = tokio::task::spawn_blocking(move || {
                let (genesis, documents) = scan_state
                    .store
                    .lock()
                    .map_err(|_| refused())?
                    .local_client()
                    .local_attachment_candidates(workspace, document, MAX_TRACKED)?;
                let mut candidates = Vec::new();
                for document in documents {
                    let target = Target {
                        workspace,
                        resource: document,
                        genesis,
                    };
                    let captured = scan_state
                        .store
                        .lock()
                        .map_err(|_| refused())?
                        .local_client()
                        .capture_local_attachment_candidate(target);
                    let Ok((kind, captured)) = captured else {
                        continue;
                    };
                    let Ok((_, snapshot)) = captured.decode() else {
                        continue;
                    };
                    let Ok(hashes) =
                        crate::daemon::shared_blobs::KoruReferences.extract(&kind, snapshot)
                    else {
                        continue;
                    };
                    for hash in hashes {
                        let hash = BlobHash::parse(&hash).map_err(|_| refused())?;
                        candidates.push(AttachmentScope {
                            workspace,
                            genesis,
                            document,
                            hash,
                        });
                        if candidates.len() == MAX_TRACKED {
                            return Ok::<_, Error>(candidates);
                        }
                    }
                }
                Ok(candidates)
            })
            .await;
            let jobs = &shared.attachment_jobs;
            if let Ok(Ok(candidates)) = candidates {
                for scope in candidates {
                    if let Ok((kind, None, permit)) = authorize(state.clone(), scope.clone()).await
                        && kind != "file"
                    {
                        let _ = jobs.remember(
                            scope,
                            AttachmentDemand::BackgroundPicture,
                            Some(permit),
                            false,
                        );
                    }
                }
            }
            if let Ok(mut scans) = jobs.scans.lock() {
                scans.remove(&key);
            }
            jobs.pump(state, local, shared.clone());
        });
    }

    pub(in crate::daemon::invitations) fn pump(
        &self,
        state: Arc<AppState>,
        local: Arc<LocalAuthority>,
        shared: Arc<session::Shared>,
    ) {
        let Ok(mut jobs) = self.jobs.lock() else {
            return;
        };
        let mut active = jobs.values().filter(|job| job.running).count();
        if active >= MAX_RUNNING {
            return;
        }
        let mut by_workspace = HashMap::<WorkspaceId, usize>::new();
        for (scope, _) in jobs.iter().filter(|(_, job)| job.running) {
            *by_workspace.entry(scope.workspace).or_default() += 1;
        }
        let mut queued: Vec<_> = jobs
            .iter()
            .filter_map(|(scope, job)| {
                let update = job.updates.borrow();
                (!job.running && update.status == AttachmentStatus::Queued).then(|| {
                    (
                        !job.visible,
                        job.demand == AttachmentDemand::BackgroundPicture,
                        update.revision.sequence,
                        scope.clone(),
                        job.permit.clone(),
                    )
                })
            })
            .collect();
        queued
            .sort_by_key(|(hidden, background, sequence, _, _)| (*hidden, *background, *sequence));
        for (_, _, _, scope, permit) in queued {
            if active >= MAX_RUNNING {
                break;
            }
            let count = by_workspace.entry(scope.workspace).or_default();
            if *count >= 2 || shared.working_offline(scope.workspace) {
                continue;
            }
            let Some(permit) = permit else {
                continue;
            };
            let job = jobs
                .get_mut(&scope)
                .expect("queued jobs remain under the same lock");
            job.running = true;
            job.woke_during_round = false;
            job.backoff.retain(|_, until| *until > Instant::now());
            let backoff = job.backoff.clone();
            *count += 1;
            active += 1;
            let scope = scope.clone();
            let demand = job.demand;
            job.updates
                .send_replace(self.update(scope.clone(), AttachmentStatus::Arriving));
            let (state, local, shared) = (state.clone(), local.clone(), shared.clone());
            tokio::spawn(async move {
                let (status, retry_missing, failed_peers) = fetch(
                    state.clone(),
                    local.clone(),
                    shared.clone(),
                    &scope,
                    permit,
                    demand,
                    &backoff,
                )
                .await;
                let jobs = &shared.attachment_jobs;
                {
                    let Ok(mut held) = jobs.jobs.lock() else {
                        return;
                    };
                    let Some(job) = held.get_mut(&scope) else {
                        return;
                    };
                    let status =
                        job.schedule_after_round(demand, status, retry_missing, failed_peers);
                    job.updates.send_replace(jobs.update(scope, status));
                }
                jobs.pump(state, local, shared.clone());
            });
        }
    }
}

pub(in crate::daemon::invitations) async fn authorize(
    state: Arc<AppState>,
    scope: AttachmentScope,
) -> Result<(
    String,
    Option<u64>,
    koru_store_core::service::LocalReadPublication,
)> {
    authorize_with(state, scope, None, |kind, size, permit| {
        (kind, size, permit)
    })
    .await
}

pub(in crate::daemon::invitations) async fn authorize_with<T: Send + 'static>(
    state: Arc<AppState>,
    scope: AttachmentScope,
    original: Option<koru_store_core::service::LocalReadPublication>,
    publish: impl FnOnce(String, Option<u64>, koru_store_core::service::LocalReadPublication) -> T
    + Send
    + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(move || {
        let target = Target {
            workspace: scope.workspace,
            resource: scope.document,
            genesis: scope.genesis,
        };
        let (permit, interest, size) = {
            let mut store = state.store.lock().map_err(|_| refused())?;
            let mut client = store.local_client();
            let permit = match original {
                Some(permit) => permit,
                None => client.prepare_local_read_publication(scope.workspace, scope.document)?,
            };
            let (interest, size) =
                client.prepare_local_attachment_interest(target, scope.hash.clone())?;
            (permit, interest, size)
        };
        let checked = interest.check_interest(&crate::daemon::shared_blobs::KoruReferences)?;
        let available = match size {
            Some(size)
                if state
                    .shared_blob_objects()
                    .ok_or_else(refused)?
                    .has(&scope.hash)? =>
            {
                Some(size)
            }
            _ => None,
        };
        state
            .store
            .lock()
            .map_err(|_| refused())?
            .local_client()
            .publish_local_attachment_interest(&permit, checked, available, |kind, size| {
                publish(kind, size, permit.clone())
            })
    })
    .await
    .map_err(|_| refused())?
}

async fn fetch(
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    shared: Arc<session::Shared>,
    scope: &AttachmentScope,
    permit: LocalReadPublication,
    demand: AttachmentDemand,
    backoff: &HashMap<ProfileId, Instant>,
) -> (AttachmentStatus, bool, Vec<ProfileId>) {
    match authorize_with(
        state.clone(),
        scope.clone(),
        Some(permit.clone()),
        |kind, size, _| (kind, size),
    )
    .await
    {
        Ok((_, Some(size))) => return (AttachmentStatus::Available { size }, false, Vec::new()),
        Ok(_) => {}
        Err(_) => return (AttachmentStatus::Unavailable, false, Vec::new()),
    }
    let pair = Pair {
        document: scope.document,
        hash: scope.hash.clone(),
    };
    let mut failed = Vec::new();
    for work in shared
        .attachment_holders(scope.workspace)
        .into_iter()
        .filter(|work| !backoff.contains_key(&work.peer))
        .take(MAX_PEERS)
    {
        let lifetime = authority::Lifetime::new();
        let deadline = Instant::now() + Duration::from_secs(25);
        let ready = tokio::select! {
            biased;
            _ = shared.attachment_jobs.until_offline(&shared, scope.workspace) => {
                lifetime.cancel();
                return (AttachmentStatus::Unavailable, true, failed);
            }
            ready = session::initiate_attachment(state.clone(), local.clone(), &shared, &work,
                deadline, lifetime.clone(), super::BEGIN) => ready,
        };
        let ready = match ready {
            Ok(ready) if ready.genesis == scope.genesis => ready,
            _ => {
                lifetime.cancel();
                continue;
            }
        };
        if authorize_with(
            state.clone(),
            scope.clone(),
            Some(permit.clone()),
            |_, _, _| (),
        )
        .await
        .is_err()
        {
            ready.lifetime.cancel();
            return (AttachmentStatus::Unavailable, false, failed);
        }
        let result = tokio::select! {
            biased;
            _ = shared.attachment_jobs.until_offline(&shared, scope.workspace) => {
                lifetime.cancel();
                return (AttachmentStatus::Unavailable, true, failed);
            }
            result = super::receive_one(state.clone(), ready, pair.clone(),
                demand == AttachmentDemand::BackgroundPicture, shared.attachment_jobs.budget.clone(),
                |received, total| shared.attachment_jobs.receiving(scope, received, total)) => result,
        };
        match result {
            Ok((_installed, size)) => {
                // This path completed a full authenticated transfer. Bytes
                // can have become available even when retained proof made
                // the metadata insertion idempotent.
                let _ = shared.attachment_jobs.pulses.send(scope.workspace);
                if let Some(reader) = state.reading_service() {
                    reader.shared_attachment_arrived(scope.clone());
                }
                return (AttachmentStatus::Available { size }, false, failed);
            }
            Err(FetchError::Missing) => {}
            Err(FetchError::Held(held)) => {
                let status = match held {
                    budget::Held::Large(size) => AttachmentStatus::LargePicture { size },
                    budget::Held::WorkspaceBudget => AttachmentStatus::WorkspaceBudget,
                    budget::Held::FreeSpace => AttachmentStatus::FreeSpace,
                    _ => AttachmentStatus::Unavailable,
                };
                return (status, false, failed);
            }
            Err(FetchError::Failed(error)) => {
                tracing::debug!(code = ?error.code(), "shared attachment attempt refused");
                failed.push(work.peer);
            }
        }
    }
    (AttachmentStatus::Unavailable, true, failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn unknown_batch_scope_waits_once_and_returns_no_inventory() {
        let jobs = Jobs::default();
        let now = Instant::now();
        let request = WaitAttachmentStatus {
            scope: scope(WorkspaceId::new(), 1),
            after: AttachmentRevision {
                instance: jobs.instance,
                sequence: 0,
            },
        };
        assert!(jobs.wait_batch(vec![request]).await.unwrap().is_empty());
        assert_eq!(now.elapsed(), STATUS_WAIT);
    }

    #[tokio::test]
    async fn batch_rejects_duplicate_scopes_and_the_129th_scope() {
        let jobs = Jobs::default();
        let workspace = WorkspaceId::new();
        let request = |ordinal| WaitAttachmentStatus {
            scope: scope(workspace, ordinal),
            after: AttachmentRevision {
                instance: jobs.instance,
                sequence: 0,
            },
        };
        assert_eq!(
            jobs.wait_batch(vec![request(1), request(1)])
                .await
                .err()
                .unwrap()
                .code(),
            Code::InvalidRequest
        );
        assert_eq!(
            jobs.wait_batch((1..=129).map(request).collect())
                .await
                .err()
                .unwrap()
                .code(),
            Code::InvalidRequest
        );
    }

    #[test]
    fn failed_owned_startup_cleanup_blocks_receives_while_serving_remains_available() {
        let allowed = crate::daemon::shared_attachment_receives_allowed(true, || {
            Err(Error::bare(Code::StorageFailed))
        });
        assert!(!allowed);
        let mut jobs = Jobs::default();
        if !allowed {
            jobs.disable_receives();
        }
        let pair = scope(WorkspaceId::new(), 1);
        let update = jobs
            .remember(pair, AttachmentDemand::ShowPicture, None, true)
            .unwrap();
        assert_eq!(update.status, AttachmentStatus::Unavailable);
        assert!(jobs.jobs.lock().unwrap().is_empty());
        assert!(jobs.try_serve().is_some());
    }

    #[test]
    fn incoming_attachments_leave_handshake_capacity_and_release_it() {
        let jobs = Jobs::default();
        let held: Vec<_> = (0..MAX_SERVING)
            .map(|_| jobs.try_serve().unwrap())
            .collect();
        assert!(jobs.try_serve().is_none());
        drop(held);
        assert!(jobs.try_serve().is_some());
    }

    fn scope(workspace: WorkspaceId, ordinal: u64) -> AttachmentScope {
        AttachmentScope {
            workspace,
            genesis: koru_store_core::collaboration::FactId([1; 32]),
            document: DocumentId::from_uuid(uuid::Uuid::from_u128(ordinal.into())),
            hash: BlobHash::from_digest("b3", blake3::hash(b"test").to_hex().as_str()).unwrap(),
        }
    }

    #[test]
    fn an_availability_pulse_during_a_round_keeps_the_next_round_and_corrupt_peer_backoff() {
        let jobs = Jobs::default();
        let workspace = WorkspaceId::new();
        let pair = scope(workspace, 1);
        let corrupt_peer = ProfileId::new();
        jobs.remember(pair.clone(), AttachmentDemand::ShowPicture, None, true)
            .unwrap();
        jobs.jobs.lock().unwrap().get_mut(&pair).unwrap().running = true;
        jobs.retry_missing(workspace);
        let mut held = jobs.jobs.lock().unwrap();
        let job = held.get_mut(&pair).unwrap();
        assert_eq!(
            job.schedule_after_round(
                AttachmentDemand::ShowPicture,
                AttachmentStatus::Unavailable,
                true,
                vec![corrupt_peer],
            ),
            AttachmentStatus::Queued
        );
        assert!(job.backoff[&corrupt_peer] > Instant::now());
        assert!(job.retry_missing);
    }

    #[test]
    fn visible_picture_can_admit_a_pair_after_the_background_table_fills() {
        let jobs = Jobs::default();
        let workspace = WorkspaceId::new();
        for ordinal in 1..=1000 {
            let scope = scope(workspace, ordinal);
            let _ = jobs
                .remember(scope, AttachmentDemand::BackgroundPicture, None, false)
                .unwrap();
        }
        assert_eq!(jobs.jobs.lock().unwrap().len(), MAX_TRACKED);
        let visible = scope(workspace, 1001);
        let status = jobs
            .remember(
                visible.clone(),
                AttachmentDemand::BackgroundPicture,
                None,
                true,
            )
            .unwrap();
        assert_eq!(status.status, AttachmentStatus::Queued);
        let held = jobs.jobs.lock().unwrap();
        assert_eq!(held.len(), MAX_TRACKED);
        assert!(held.contains_key(&visible));
    }
}

#[cfg(test)]
mod progress_tests;
