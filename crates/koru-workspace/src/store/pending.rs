// SPDX-License-Identifier: MPL-2.0

//! One immutable publication identity per shared editing session. Network and
//! preservation workers report back independently. Capture identity stays fixed;
//! current authorization may resume publication after a refusal.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use koru_api_client::{Client, LocalPendingProbeReply, LocalPendingProbeRequest};
use koru_store_core::ids::{DocumentId, WorkspaceId};
use koru_store_core::local_pending::{
    LocalPendingAuthV1, LocalPendingBranchId, LocalPendingRegistration, LocalPendingResourceKind,
    LocalPendingStatus, LocalPublicationBasisV1, LocalPublicationV1,
};

use super::Synced;
use super::link::WorkerWaker;
use super::revisions::{RevisionName, shared};

pub(super) struct Pending {
    pub registration: LocalPendingRegistration,
    pub status: Option<LocalPendingStatus>,
    /// Current authorization, separate from immutable capture metadata.
    authority: Option<LocalPublicationBasisV1>,
    handshake: Option<Receiver<Result<LocalPendingProbeReply, String>>>,
    capture: Option<shared::Capture>,
    capture_generation: u64,
    inflight_generation: Option<u64>,
    pub preserved: Vec<shared::Preserved>,
    pub written: Option<loro::VersionVector>,
    next_revision: u64,
    retry_at: Option<Instant>,
    retries: u32,
    capture_retry_at: Option<Instant>,
    pub preservation_failure: Option<String>,
    pub handshake_failure: Option<String>,
    refresh_standing: bool,
    page: Option<shared::Page>,
    blob_sources: Vec<(String, PathBuf)>,
    pub recovered: bool,
    /// The owning session's in-memory position-live token. In memory only:
    /// nothing here is persisted or sent. Observing a hold this branch did
    /// not start with retires it, so a writer whose work the Store denied
    /// stops vouching for positions in its replica. A branch born held (a
    /// clean Viewer) never retires it by observing that hold again.
    position: Option<Arc<AtomicBool>>,
}

impl Pending {
    pub fn recovered(preserved: shared::Preserved) -> Result<Self, String> {
        let record = &preserved.record;
        let version = loro::VersionVector::decode(&record.version).map_err(|e| e.to_string())?;
        let mut pending = Self::new(record.registration.document, record.registration.kind, None);
        pending.registration = record.registration.clone();
        pending.recovered = true;
        pending.written = Some(version);
        pending.page = record.page.clone();
        pending.blob_sources = record
            .blobs
            .iter()
            .map(|hash| {
                (
                    hash.clone(),
                    preserved
                        .directory
                        .join(preserved.name.dir_name())
                        .join(format!("{hash}.{}", super::revisions::BLOB_EXT)),
                )
            })
            .collect();
        pending.next_revision = preserved
            .name
            .rev
            .checked_add(1)
            .ok_or_else(|| "the retained revision counter is exhausted".to_owned())?;
        pending.preserved.push(preserved);
        Ok(pending)
    }

    pub fn new(
        document: DocumentId,
        kind: LocalPendingResourceKind,
        basis: Option<LocalPublicationBasisV1>,
    ) -> Self {
        let unprovenanced = basis.is_none();
        Self {
            registration: LocalPendingRegistration {
                branch_id: LocalPendingBranchId::new(),
                document,
                kind,
                basis: basis.clone(),
                observed_held: unprovenanced,
            },
            status: None,
            authority: basis,
            handshake: None,
            capture: None,
            capture_generation: 0,
            inflight_generation: None,
            preserved: Vec::new(),
            written: None,
            next_revision: 1,
            retry_at: None,
            retries: 0,
            capture_retry_at: None,
            preservation_failure: None,
            handshake_failure: None,
            refresh_standing: false,
            page: None,
            blob_sources: Vec::new(),
            recovered: false,
            position: None,
        }
    }

    /// Observe the session's position token. `live: false` binds it retired
    /// at once: unprovenanced creation and a recovered branch already held.
    pub fn bind_position(&mut self, token: Arc<AtomicBool>, live: bool) {
        if !live {
            token.store(false, Ordering::Release);
        }
        self.position = Some(token);
    }

    pub fn observe_held(&mut self) {
        if self.authority.is_some() {
            if let Some(position) = &self.position {
                position.store(false, Ordering::Release);
            }
        }
        self.authority = None;
        // Do not apply a permissive reply from before this denial.
        self.handshake = None;
        if !self.registration.observed_held {
            self.registration.observed_held = true;
            // The original writer's positions are no longer accepted work.
            // A later authorized acceptance can issue a fresh token, but
            // never turns this retired token back on.
            if let Some(position) = &self.position {
                position.store(false, Ordering::Release);
            }
            // An in-flight permissive answer cannot erase this observation.
            self.status = None;
            self.written = None;
            self.retry_at = None;
        }
    }

    pub fn is_held(&self) -> bool {
        match self.status {
            Some(LocalPendingStatus::Pending) => self.authority.is_none(),
            Some(LocalPendingStatus::Held(_)) => true,
            None => self.authority.is_none(),
        }
    }

    pub fn authorize(&mut self, basis: Option<&LocalPublicationBasisV1>) {
        if self.authority.as_ref() != basis {
            if basis.is_none() {
                if let Some(position) = &self.position {
                    position.store(false, Ordering::Release);
                }
            }
            self.authority = basis.cloned();
            self.handshake = None;
            self.status = None;
            self.retry_at = None;
        }
    }

    pub fn auth(&self) -> Option<Vec<u8>> {
        if self.is_held() || self.status != Some(LocalPendingStatus::Pending) {
            return None;
        }
        Some(
            serde_json::to_vec(&LocalPendingAuthV1 {
                version: koru_store_core::local_pending::AUTH_VERSION,
                publication: LocalPublicationV1 {
                    branch_id: self.registration.branch_id,
                    basis: self.authority.clone()?,
                },
            })
            .expect("publication authority is plain data"),
        )
    }

    pub fn observe_status(&mut self, status: LocalPendingStatus) {
        match status {
            LocalPendingStatus::Held(reason) => {
                self.observe_held();
                self.status = Some(LocalPendingStatus::Held(reason));
                self.handshake_failure = None;
                self.retries = 0;
                self.retry_at = None;
            }
            LocalPendingStatus::Pending => {
                self.status = Some(LocalPendingStatus::Pending);
                self.handshake_failure = None;
                self.retries = 0;
                self.retry_at = None;
            }
        }
    }

    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        if let Some(capture) = &self.capture
            && let Some(result) = capture.poll()
        {
            self.capture = None;
            let generation = self.inflight_generation.take();
            match result {
                Ok(preserved) => {
                    // A capture begun before a denial still owns its original
                    // bytes, but does not yet preserve the later observation.
                    if preserved.record.registration.observed_held
                        == self.registration.observed_held
                        && generation == Some(self.capture_generation)
                        && preserved.record.page == self.page
                        && preserved.record.blobs
                            == self
                                .blob_sources
                                .iter()
                                .map(|(hash, _)| hash.clone())
                                .collect::<Vec<_>>()
                    {
                        self.written = loro::VersionVector::decode(&preserved.record.version).ok();
                    }
                    self.preserved.push(preserved);
                    self.preservation_failure = None;
                    self.capture_retry_at = None;
                }
                Err(why) => {
                    self.preservation_failure = Some(why);
                    self.capture_retry_at = Some(Instant::now() + Duration::from_secs(1));
                }
            }
            changed = true;
        }
        let reply = self
            .handshake
            .as_ref()
            .and_then(|answer| match answer.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => {
                    Some(Err("the branch handshake ended without answering".into()))
                }
            });
        if let Some(reply) = reply {
            self.handshake = None;
            match reply {
                Ok(reply) => {
                    self.authority = reply
                        .sharing
                        .as_ref()
                        .filter(|sharing| sharing.may_write)
                        .and_then(|sharing| sharing.publication_basis.clone());
                    let status = reply
                        .branches
                        .into_iter()
                        .find(|state| state.branch_id == self.registration.branch_id)
                        .map(|state| state.status);
                    // This is a newly learned durable Store result, not the
                    // local observed_held bit (unprovenanced work starts held).
                    // Ask the workspace about current standing; an old branch
                    // can be Held while the current member is still writable.
                    if matches!(status, Some(LocalPendingStatus::Held(_)))
                        && !matches!(self.status, Some(LocalPendingStatus::Held(_)))
                    {
                        self.refresh_standing = true;
                    }
                    match status {
                        Some(status) => self.observe_status(status),
                        None => {
                            self.handshake_failed("the branch handshake omitted this branch".into())
                        }
                    }
                }
                Err(why) => self.handshake_failed(why),
            }
            changed = true;
        }
        changed
    }

    pub fn handshake(&mut self, client: &Client, workspace: WorkspaceId, waker: WorkerWaker) {
        if self.handshake.is_some()
            || self.status.is_some()
            || self.retry_at.is_some_and(|at| at > Instant::now())
        {
            return;
        }
        let client = client.clone();
        let request = LocalPendingProbeRequest {
            branches: vec![self.registration.clone()],
        };
        let (send, answer) = mpsc::channel();
        match std::thread::Builder::new()
            .name("koru-pending-branch".into())
            .spawn(move || {
                let result = (|| {
                    let status = client.store().status().map_err(|error| error.to_string())?;
                    if !status.capabilities.iter().any(|capability| capability == koru_store_core::local_pending::CAPABILITY) {
                        return Err("the running Store cannot fence shared pending work; restart with a compatible Store".into());
                    }
                    client.store().probe_local_pending(workspace, &request).map_err(|error| error.to_string())
                })();
                let _ = send.send(result);
                if let Some(waker) = waker.get() {
                    waker.wake_worker();
                }
            }) {
            Ok(_) => self.handshake = Some(answer),
            Err(error) => self.handshake_failed(error.to_string()),
        }
    }

    fn handshake_failed(&mut self, why: String) {
        self.handshake_failure = Some(why);
        self.retries = self.retries.saturating_add(1);
        self.retry_at = Some(Instant::now() + Duration::from_secs(1 << self.retries.min(4)));
    }

    pub fn covers<T: Synced + ?Sized>(&self, doc: &T) -> bool {
        self.written
            .as_ref()
            .is_some_and(|written| written.includes_vv(&doc.version()))
    }

    pub fn page_capture(&mut self, page: shared::Page, blobs: Vec<(String, PathBuf)>) {
        if self.page.as_ref() != Some(&page) || self.blob_sources != blobs {
            self.written = None;
            self.capture_generation = self
                .capture_generation
                .checked_add(1)
                .expect("a capture dependency generation cannot exhaust in one process");
        }
        self.page = Some(page);
        self.blob_sources = blobs;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn preserve<T: Synced + ?Sized>(
        &mut self,
        root: Option<PathBuf>,
        workspace: WorkspaceId,
        doc: &T,
        fs_factory: super::revisions::RevisionFsFactory,
        waker: WorkerWaker,
        notice: Option<(super::recovery::Sink, super::StoreSession)>,
        seed_request: Option<(String, String)>,
    ) -> bool {
        if self.capture.is_some()
            || self.covers(doc)
            || self.capture_retry_at.is_some_and(|at| at > Instant::now())
        {
            return false;
        }
        let source = doc.pending_source();
        let record = shared::Record {
            format: shared::FORMAT,
            workspace,
            registration: self.registration.clone(),
            version: doc.version().encode(),
            blobs: self
                .blob_sources
                .iter()
                .map(|(hash, _)| hash.clone())
                .collect(),
            page: self.page.clone(),
        };
        let name = RevisionName {
            replica: doc.peer_id(),
            rev: self.next_revision,
        };
        // A candidate's first saved revision pins its seed request, under
        // the basis it was captured with: a renewed authority later sends
        // that same request (see `seed::intent`).
        let seed = seed_request
            .filter(|_| self.registration.kind == LocalPendingResourceKind::Content)
            .zip(self.registration.basis.clone())
            .map(|((kind, title), basis)| shared::SeedRequest {
                publication: LocalPublicationV1 {
                    branch_id: self.registration.branch_id,
                    basis,
                },
                kind,
                title,
            });
        match shared::Capture::start(
            root,
            name,
            record,
            source,
            self.blob_sources.clone(),
            fs_factory,
            waker,
            notice,
            seed,
        ) {
            Ok(capture) => {
                self.next_revision += 1;
                self.capture = Some(capture);
                self.inflight_generation = Some(self.capture_generation);
                true
            }
            Err(why) => {
                self.preservation_failure = Some(why);
                self.capture_retry_at = Some(Instant::now() + Duration::from_secs(1));
                false
            }
        }
    }

    pub fn ready_to_restore<T: Synced + ?Sized>(&self, doc: &T) -> bool {
        self.covers(doc) && matches!(self.status, Some(LocalPendingStatus::Held(_)))
    }

    pub fn is_preserving(&self) -> bool {
        self.capture.is_some()
    }

    pub fn take_standing_refresh(&mut self) -> bool {
        std::mem::take(&mut self.refresh_standing)
    }

    #[cfg(test)]
    pub(super) fn inject_handshake_reply(&mut self, reply: LocalPendingProbeReply) {
        let (send, answer) = mpsc::channel();
        self.handshake = Some(answer);
        send.send(Ok(reply)).unwrap();
    }

    pub fn next_due(&self) -> Option<Instant> {
        self.retry_at.into_iter().chain(self.capture_retry_at).min()
    }
}

#[cfg(test)]
mod tests;
