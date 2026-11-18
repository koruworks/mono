// SPDX-License-Identifier: MPL-2.0

//! Scoped attachment requests and status waits are independent of decoding.
use super::*;
use koru_store_core::{collaboration::FactId, shared_blobs::canonical_hash};
use koru_store_wire::{
    AttachmentDemand, AttachmentRevision, AttachmentScope, AttachmentStatusUpdate,
};
use koru_workspace::store::StoreBlobs;
use std::sync::{Arc, Mutex};

pub(super) const MAX_TRANSFERS: usize = 32;
const STATUS_WORKERS: usize = 4;

pub(super) struct Job {
    pub key: Key,
    pub epoch: u64,
    pub access_epoch: u64,
    serial: u64,
    scope: AttachmentScope,
    blobs: StoreBlobs,
    demand: AttachmentDemand,
    after: Option<AttachmentRevision>,
}

type Completion = (Job, Result<AttachmentStatusUpdate, Error>);

pub(super) struct Transfers {
    tx: Option<mpsc::SyncSender<Job>>,
    rx: mpsc::Receiver<Completion>,
    serial: u64,
    pending: HashMap<Key, (u64, AttachmentDemand)>,
}

impl Transfers {
    pub fn spawn(proxy: &EventLoopProxy<Wake>) -> Self {
        let (tx, requests) = mpsc::sync_channel::<Job>(MAX_TRANSFERS);
        let (results, rx) = mpsc::sync_channel(MAX_TRANSFERS);
        let requests = Arc::new(Mutex::new(requests));
        let mut workers = 0;
        for index in 0..STATUS_WORKERS {
            let requests = requests.clone();
            let results = results.clone();
            let proxy = proxy.clone();
            let worker = std::thread::Builder::new()
                .name(format!("koru-attachment-status-{index}"))
                .spawn(move || {
                    loop {
                        let Ok(request) = requests.lock().unwrap_or_else(|p| p.into_inner()).recv()
                        else {
                            break;
                        };
                        let status = match request.after {
                            Some(revision) => request
                                .blobs
                                .wait_attachment_status(&request.scope, revision),
                            None => request
                                .blobs
                                .request_attachment(&request.scope, request.demand),
                        };
                        if results.send((request, status)).is_err() {
                            break;
                        }
                        let _ = proxy.send_event(Wake::Store);
                    }
                });
            if worker.is_ok() {
                workers += 1;
            }
        }
        Self {
            tx: (workers != 0).then_some(tx),
            rx,
            serial: 0,
            pending: HashMap::new(),
        }
    }

    #[cfg(test)]
    pub(super) fn disabled() -> Self {
        let (_, rx) = mpsc::channel();
        Self {
            tx: None,
            rx,
            serial: 0,
            pending: HashMap::new(),
        }
    }

    pub fn begin(
        &mut self,
        key: Key,
        epoch: u64,
        access_epoch: u64,
        blobs: StoreBlobs,
        demand: AttachmentDemand,
    ) -> bool {
        if let Some((_, active)) = self.pending.get(&key) {
            if *active == demand || demand == AttachmentDemand::BackgroundPicture {
                return true;
            }
        } else if self.pending.len() >= MAX_TRANSFERS {
            return false;
        }
        let Some(scope) = attachment_scope(&key) else {
            return false;
        };
        self.serial = self.serial.wrapping_add(1);
        self.schedule(Job {
            key,
            epoch,
            access_epoch,
            serial: self.serial,
            scope,
            blobs,
            demand,
            after: None,
        })
    }

    pub fn wait(&mut self, mut job: Job, after: AttachmentRevision) -> bool {
        job.after = Some(after);
        self.schedule(job)
    }

    fn schedule(&mut self, job: Job) -> bool {
        let key = job.key.clone();
        let pending = (job.serial, job.demand);
        if self.tx.as_ref().is_some_and(|tx| tx.try_send(job).is_ok()) {
            self.pending.insert(key, pending);
            true
        } else {
            false
        }
    }

    pub fn receive(&mut self) -> Option<Completion> {
        while let Ok((job, status)) = self.rx.try_recv() {
            if self.pending.get(&job.key) == Some(&(job.serial, job.demand)) {
                self.pending.remove(&job.key);
                return Some((job, status));
            }
        }
        None
    }

    pub fn available(&self) -> bool {
        self.tx.is_some()
    }

    pub fn has_scope(&self, scope: ImageViewScope) -> bool {
        self.pending.keys().any(|(pending, _)| *pending == scope)
    }

    pub fn invalidate(&mut self, scope: ImageViewScope) {
        self.pending.retain(|(pending, _), _| *pending != scope);
    }

    pub fn clear(&mut self) {
        self.pending.clear();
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
    Some(AttachmentScope {
        workspace: koru_store_core::WorkspaceId::from_uuid(uuid::Uuid::from_u128(workspace)),
        genesis: FactId::from_key(std::str::from_utf8(&genesis).ok()?).ok()?,
        document: koru_store_core::DocumentId::from_uuid(uuid::Uuid::from_u128(document)),
        hash: canonical_hash(&key.1).ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_scope_preserves_exact_ready_generation_and_parent() {
        let hash = format!("b3:{}", "cd".repeat(32));
        let a = ImageViewScope::Shared {
            workspace: 1,
            document: 2,
            genesis: [b'a'; 64],
        };
        let b = ImageViewScope::Shared {
            workspace: 1,
            document: 3,
            genesis: [b'a'; 64],
        };
        let first = attachment_scope(&(a, hash.clone())).unwrap();
        let other = attachment_scope(&(b, hash.clone())).unwrap();
        assert_eq!(first.workspace.as_uuid().as_u128(), 1);
        assert_eq!(first.document.as_uuid().as_u128(), 2);
        assert_eq!(first.genesis.0, [0xaa; 32]);
        assert_eq!(first.hash, other.hash);
        assert_ne!(first, other);
        assert!(attachment_scope(&(ImageViewScope::Private(1), hash)).is_none());
        assert!(attachment_scope(&(a, "b3:abcd".into())).is_none());
    }
}
