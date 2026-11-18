// SPDX-License-Identifier: MPL-2.0

//! Active fetch requests and one batched status wait, independent of decoding.
use super::*;
use koru_store_core::{collaboration::FactId, shared_blobs::canonical_hash};
use koru_store_wire::{
    AttachmentDemand, AttachmentRevision, AttachmentScope, AttachmentStatusUpdate,
    WaitAttachmentStatus,
};
use koru_workspace::store::StoreBlobs;
use std::sync::{Arc, Mutex};

const MAX_ACTIVE: usize = 32;
const MAX_WATCHES: usize = koru_store_wire::MAX_ATTACHMENT_STATUS_BATCH;
pub(super) const MAX_TRANSFERS: usize = MAX_ACTIVE + MAX_WATCHES;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Watch {
    Active,
    Standby,
}

#[derive(Clone)]
pub(super) struct Job {
    pub key: Key,
    pub epoch: u64,
    pub access_epoch: u64,
    serial: u64,
    scope: AttachmentScope,
    blobs: StoreBlobs,
    demand: AttachmentDemand,
}

#[derive(Clone)]
struct WatchEntry {
    job: Job,
    after: AttachmentRevision,
}

type Completion = (Job, Result<AttachmentStatusUpdate, Error>);
type BatchReply = Result<Vec<(Job, AttachmentStatusUpdate)>, Error>;

pub(super) struct Transfers {
    active: Option<mpsc::SyncSender<Job>>,
    replies: mpsc::Receiver<Completion>,
    watch: Option<mpsc::SyncSender<Vec<WatchEntry>>>,
    watched: mpsc::Receiver<BatchReply>,
    watch_in_flight: bool,
    retry_at: Option<Instant>,
    ready: VecDeque<Completion>,
    serial: u64,
    pending: HashMap<Key, (u64, AttachmentDemand)>,
    held: HashMap<Key, WatchEntry>,
}

fn spawn_requests(
    results: &mpsc::SyncSender<Completion>,
    proxy: &EventLoopProxy<Wake>,
) -> Option<mpsc::SyncSender<Job>> {
    let (tx, requests) = mpsc::sync_channel::<Job>(MAX_ACTIVE);
    let requests = Arc::new(Mutex::new(requests));
    let mut started = 0;
    for index in 0..3 {
        let requests = requests.clone();
        let results = results.clone();
        let proxy = proxy.clone();
        let worker = std::thread::Builder::new()
            .name(format!("koru-attachment-request-{index}"))
            .spawn(move || {
                loop {
                    let Ok(job) = requests.lock().unwrap_or_else(|p| p.into_inner()).recv() else {
                        break;
                    };
                    let status = job.blobs.request_attachment(&job.scope, job.demand);
                    if results.send((job, status)).is_err() {
                        break;
                    }
                    let _ = proxy.send_event(Wake::Store);
                }
            });
        if worker.is_ok() {
            started += 1;
        }
    }
    (started != 0).then_some(tx)
}

fn spawn_watcher(
    results: mpsc::SyncSender<BatchReply>,
    proxy: &EventLoopProxy<Wake>,
) -> Option<mpsc::SyncSender<Vec<WatchEntry>>> {
    let (tx, batches) = mpsc::sync_channel::<Vec<WatchEntry>>(1);
    let proxy = proxy.clone();
    let worker = std::thread::Builder::new()
        .name("koru-attachment-watch".to_owned())
        .spawn(move || {
            while let Ok(batch) = batches.recv() {
                let Some(first) = batch.first() else {
                    continue;
                };
                let requests: Vec<_> = batch
                    .iter()
                    .map(|entry| WaitAttachmentStatus {
                        scope: entry.job.scope.clone(),
                        after: entry.after,
                    })
                    .collect();
                let response =
                    first
                        .job
                        .blobs
                        .wait_attachment_status_batch(&requests)
                        .map(|updates| {
                            let mut expected: HashMap<_, _> = batch
                                .into_iter()
                                .map(|entry| (entry.job.scope.clone(), entry.job))
                                .collect();
                            updates
                                .into_iter()
                                .filter_map(|update| {
                                    expected.remove(&update.scope).map(|job| (job, update))
                                })
                                .collect()
                        });
                if results.send(response).is_err() {
                    break;
                }
                let _ = proxy.send_event(Wake::Store);
            }
        });
    worker.is_ok().then_some(tx)
}

impl Transfers {
    pub fn spawn(proxy: &EventLoopProxy<Wake>) -> Self {
        let (results, replies) = mpsc::sync_channel(MAX_ACTIVE);
        let (batch_results, watched) = mpsc::sync_channel(1);
        Self::new(
            spawn_requests(&results, proxy),
            replies,
            spawn_watcher(batch_results, proxy),
            watched,
        )
    }

    fn new(
        active: Option<mpsc::SyncSender<Job>>,
        replies: mpsc::Receiver<Completion>,
        watch: Option<mpsc::SyncSender<Vec<WatchEntry>>>,
        watched: mpsc::Receiver<BatchReply>,
    ) -> Self {
        Self {
            active,
            replies,
            watch,
            watched,
            watch_in_flight: false,
            retry_at: None,
            ready: VecDeque::new(),
            serial: 0,
            pending: HashMap::new(),
            held: HashMap::new(),
        }
    }

    #[cfg(test)]
    pub(super) fn disabled() -> Self {
        let (_, replies) = mpsc::channel();
        let (_, watched) = mpsc::channel();
        Self::new(None, replies, None, watched)
    }

    pub fn begin(
        &mut self,
        key: Key,
        epoch: u64,
        access_epoch: u64,
        blobs: StoreBlobs,
        demand: AttachmentDemand,
    ) -> bool {
        if self
            .pending
            .get(&key)
            .is_some_and(|(_, active)| *active == demand)
            || (demand == AttachmentDemand::BackgroundPicture
                && (self.held.contains_key(&key) || self.pending.contains_key(&key)))
        {
            return true;
        }
        if self.pending.len() >= MAX_ACTIVE && !self.pending.contains_key(&key) {
            return false;
        }
        let Some(scope) = attachment_scope(&key) else {
            return false;
        };
        self.serial = self.serial.wrapping_add(1);
        let job = Job {
            key: key.clone(),
            epoch,
            access_epoch,
            serial: self.serial,
            scope,
            blobs,
            demand,
        };
        if self
            .active
            .as_ref()
            .is_some_and(|tx| tx.try_send(job).is_ok())
        {
            self.held.remove(&key);
            self.pending.insert(key, (self.serial, demand));
            true
        } else {
            false
        }
    }

    pub fn wait(&mut self, job: Job, after: AttachmentRevision) -> bool {
        if self.watch.is_none()
            || (self.held.len() >= MAX_WATCHES && !self.held.contains_key(&job.key))
        {
            return false;
        }
        self.held.insert(job.key.clone(), WatchEntry { job, after });
        true
    }

    pub fn retain_holds(&mut self, mut keep: impl FnMut(&Key) -> bool) {
        self.held.retain(|key, _| keep(key));
        self.ready.retain(|(job, _)| keep(&job.key));
        if self.held.is_empty() {
            self.retry_at = None;
        }
    }

    pub fn start_watch(&mut self, now: Instant) {
        if self.watch_in_flight
            || self.held.is_empty()
            || self.retry_at.is_some_and(|due| now < due)
        {
            return;
        }
        self.retry_at = None;
        if let Some(tx) = &self.watch {
            let batch = self.held.values().cloned().collect();
            self.watch_in_flight = tx.try_send(batch).is_ok();
        }
    }

    pub fn retry_due(&self) -> Option<Instant> {
        self.retry_at
    }

    pub fn receive(&mut self) -> Option<Completion> {
        if let Ok(response) = self.watched.try_recv() {
            self.watch_in_flight = false;
            match response {
                Ok(updates) => {
                    for (job, update) in updates {
                        if self
                            .held
                            .get(&job.key)
                            .is_some_and(|held| held.job.serial == job.serial)
                        {
                            self.held.remove(&job.key);
                            self.ready.push_back((job, Ok(update)));
                        }
                    }
                }
                Err(_) if !self.held.is_empty() => {
                    // Access errors from a passive watch never enqueue a transfer.
                    self.retry_at = Some(Instant::now() + IMAGE_RETRY_EVERY);
                }
                Err(_) => {}
            }
        }
        if let Some(completion) = self.ready.pop_front() {
            return Some(completion);
        }
        while let Ok((job, status)) = self.replies.try_recv() {
            if self.pending.get(&job.key) == Some(&(job.serial, job.demand)) {
                self.pending.remove(&job.key);
                return Some((job, status));
            }
        }
        None
    }

    pub fn available(&self) -> bool {
        self.active.is_some()
    }

    pub fn has_scope(&self, scope: ImageViewScope) -> bool {
        self.pending
            .keys()
            .chain(self.held.keys())
            .any(|(pending, _)| *pending == scope)
    }

    pub fn invalidate(&mut self, scope: ImageViewScope) {
        self.pending.retain(|(pending, _), _| *pending != scope);
        self.held.retain(|(pending, _), _| *pending != scope);
        self.ready.retain(|(job, _)| job.key.0 != scope);
        if self.held.is_empty() {
            self.retry_at = None;
        }
    }

    pub fn clear(&mut self) {
        self.pending.clear();
        self.held.clear();
        self.ready.clear();
        self.retry_at = None;
    }
}

pub(crate) fn attachment_scope(key: &Key) -> Option<AttachmentScope> {
    let ImageViewScope::Shared {
        workspace,
        genesis,
        document,
    } = key.0
    else {
        return None;
    };
    scoped_attachment(workspace, genesis, document, &key.1)
}

pub(crate) fn own_copy_attachment_scope(key: &Key) -> Option<AttachmentScope> {
    let ImageViewScope::OwnCopy {
        workspace,
        genesis,
        document,
        ..
    } = key.0
    else {
        return None;
    };
    scoped_attachment(workspace, genesis, document, &key.1)
}

fn scoped_attachment(
    workspace: u128,
    genesis: [u8; 64],
    document: u128,
    hash: &str,
) -> Option<AttachmentScope> {
    Some(AttachmentScope {
        workspace: koru_store_core::WorkspaceId::from_uuid(uuid::Uuid::from_u128(workspace)),
        genesis: FactId::parse_key(std::str::from_utf8(&genesis).ok()?)?,
        document: koru_store_core::DocumentId::from_uuid(uuid::Uuid::from_u128(document)),
        hash: canonical_hash(hash).ok()?,
    })
}

#[cfg(test)]
mod tests;
