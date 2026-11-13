// SPDX-License-Identifier: MPL-2.0

//! Metadata-only, latest-per-branch mailbox. Its lock never covers filesystem,
//! HTTP, Loro decoding/export, or waiting for a worker.

use super::*;
use std::collections::BTreeMap;
use std::sync::{Condvar, Mutex};

pub(super) type Key = (WorkspaceId, LocalPendingBranchId);
pub(crate) struct Notice {
    pub template: StoreSession,
    pub preserved: shared::Preserved,
}

#[derive(Clone)]
pub(crate) struct CaptureMeta {
    pub document: DocumentId,
    pub manifest: bool,
    pub observed_held: bool,
    pub version: loro::VersionVector,
    pub sources: Vec<(String, PathBuf)>,
}
impl CaptureMeta {
    fn covers(&self, old: &Self) -> bool {
        self.document == old.document
            && self.manifest == old.manifest
            && (!old.observed_held || self.observed_held)
            && self.version.includes_vv(&old.version)
            && self.sources == old.sources
    }
}
pub(super) struct CaptureFailure {
    pub meta: CaptureMeta,
    pub why: String,
    pub uncertain: bool,
}
#[derive(Default)]
pub(super) struct Captures {
    pub pending: HashMap<revisions::RevisionName, CaptureMeta>,
    pub failure: Option<CaptureFailure>,
}
pub(super) struct PageRequest {
    pub template: StoreSession,
    pub request: crate::pages::PageCoverageRequest,
}

#[derive(Default)]
pub(super) struct Mail {
    pub scans: HashMap<WorkspaceId, StoreSession>,
    pub artifacts: HashMap<Key, Notice>,
    pub artifact_documents: BTreeMap<DocumentId, usize>,
    pub artifact_manifests: usize,
    pub pages: HashMap<Key, PageRequest>,
    pub results: HashMap<Key, Coverage>,
    pub captures: HashMap<Key, Captures>,
    pub imports: HashMap<WorkspaceId, usize>,
    pub quiesced: bool,
    pub summary: Summary,
    pub closed: bool,
    pub running: bool,
}
pub(super) struct Shared {
    pub state: Mutex<Mail>,
    pub wake: Condvar,
    pub waker: super::super::link::WorkerWaker,
}

pub(super) fn overlay_status(summary: &mut Summary, mail: &Mail) {
    if !mail.imports.is_empty() {
        summary.active = true;
        summary
            .reason
            .get_or_insert_with(|| "Shared import is still finishing".into());
    }
    if !mail.artifacts.is_empty() {
        summary
            .reason
            .get_or_insert_with(|| "retained shared work is awaiting Store confirmation".into());
    }
    summary.active |=
        !mail.artifacts.is_empty() || !mail.scans.is_empty() || !mail.pages.is_empty();
    for captures in mail.captures.values() {
        if !captures.pending.is_empty() {
            summary
                .reason
                .get_or_insert_with(|| "Changes are being saved on this computer".into());
            summary
                .not_buffered
                .get_or_insert_with(|| "Changes are being saved on this computer".into());
            summary.active = true;
        }
        if let Some(failure) = &captures.failure {
            let why = if failure.uncertain {
                format!(
                    "Earlier capture dependencies also require recovery: {}",
                    failure.why
                )
            } else {
                failure.why.clone()
            };
            summary.reason.get_or_insert_with(|| why.clone());
            summary.not_buffered.get_or_insert(why);
        }
    }
}

pub(super) fn overlay(summary: &mut Summary, mail: &Mail) {
    overlay_status(summary, mail);
    summary
        .documents
        .extend(mail.artifact_documents.keys().copied());
    summary.manifest |= mail.artifact_manifests > 0;
    for captures in mail.captures.values() {
        for meta in captures
            .pending
            .values()
            .chain(captures.failure.as_ref().map(|failure| &failure.meta))
        {
            if meta.manifest {
                summary.manifest = true;
            } else {
                summary.documents.insert(meta.document);
            }
        }
    }
}

impl Mail {
    pub(super) fn replace_source_summary(&mut self, summary: Summary) -> bool {
        // Capture/import status stays in its current maps. Caching that
        // transient overlay here would outlive a successful durable handoff.
        let changed = self.summary != summary;
        self.summary = summary;
        changed
    }
    fn project_artifact(&mut self, record: &shared::Record, add: bool) {
        if record.registration.kind == LocalPendingResourceKind::Manifest {
            if add {
                self.artifact_manifests += 1;
            } else {
                self.artifact_manifests -= 1;
            }
        } else if add {
            *self
                .artifact_documents
                .entry(record.registration.document)
                .or_default() += 1;
        } else if let Some(count) = self
            .artifact_documents
            .get_mut(&record.registration.document)
        {
            *count -= 1;
            if *count == 0 {
                self.artifact_documents
                    .remove(&record.registration.document);
            }
        }
    }
    pub(super) fn take_artifacts(&mut self) -> HashMap<Key, Notice> {
        // A descriptor can arrive while the worker builds a new summary.
        // Keep its resource visible before removing the mailbox projection.
        self.summary
            .documents
            .extend(self.artifact_documents.keys().copied());
        self.summary.manifest |= self.artifact_manifests > 0;
        if !self.artifacts.is_empty() {
            self.summary.reason.get_or_insert_with(|| {
                "retained shared work is awaiting Store confirmation".into()
            });
            self.summary.active = true;
        }
        self.artifact_documents.clear();
        self.artifact_manifests = 0;
        std::mem::take(&mut self.artifacts)
    }
}
#[derive(Clone)]
pub(crate) struct Sink(pub(super) Arc<Shared>);

pub(crate) struct ImportActivity {
    sink: Sink,
    workspace: WorkspaceId,
}
impl Drop for ImportActivity {
    fn drop(&mut self) {
        let mut mail = self.sink.0.state.lock().unwrap();
        if let Some(count) = mail.imports.get_mut(&self.workspace) {
            *count -= 1;
            if *count == 0 {
                mail.imports.remove(&self.workspace);
            }
        }
        drop(mail);
        self.sink.changed();
    }
}

impl Sink {
    pub(crate) fn begin_import(&self, workspace: WorkspaceId) -> Result<ImportActivity, String> {
        let mut mail = self.0.state.lock().unwrap();
        if mail.closed || mail.quiesced {
            return Err("the window is closing; shared import has not started".into());
        }
        *mail.imports.entry(workspace).or_default() += 1;
        drop(mail);
        self.changed();
        Ok(ImportActivity {
            sink: self.clone(),
            workspace,
        })
    }
    pub(crate) fn try_quiesce(&self) -> bool {
        let mut mail = self.0.state.lock().unwrap();
        if !mail.imports.is_empty() || mail.captures.values().any(|row| !row.pending.is_empty()) {
            return false;
        }
        mail.quiesced = true;
        true
    }
    pub(crate) fn capture_started(
        &self,
        key: Key,
        name: revisions::RevisionName,
        meta: CaptureMeta,
    ) -> Result<(), String> {
        let mut mail = self.0.state.lock().unwrap();
        if mail.closed || mail.quiesced {
            return Err("the window is closing; retained capture has not started".into());
        }
        if mail
            .captures
            .get(&key)
            .is_some_and(|row| row.pending.contains_key(&name))
        {
            return Err("another capture owns this immutable revision name".into());
        }
        mail.captures
            .entry(key)
            .or_default()
            .pending
            .insert(name, meta);
        drop(mail);
        self.changed();
        Ok(())
    }
    pub(crate) fn capture_failed(&self, key: Key, name: revisions::RevisionName, why: String) {
        let mut mail = self.0.state.lock().unwrap();
        if mail.closed {
            return;
        }
        if let Some(captures) = mail.captures.get_mut(&key)
            && let Some(meta) = captures.pending.remove(&name)
        {
            let uncertain = captures
                .failure
                .as_ref()
                .is_some_and(|old| old.uncertain || !meta.covers(&old.meta));
            captures.failure = Some(CaptureFailure {
                meta,
                why,
                uncertain,
            });
        }
        drop(mail);
        self.changed();
    }
    pub(super) fn new() -> Self {
        Self(Arc::new(Shared {
            state: Mutex::new(Mail::default()),
            wake: Condvar::new(),
            waker: Arc::new(std::sync::OnceLock::new()),
        }))
    }
    pub(crate) fn offer(&self, notice: Notice) {
        let key = (
            notice.preserved.record.workspace,
            notice.preserved.record.registration.branch_id,
        );
        let mut mail = self.0.state.lock().unwrap();
        if mail.closed {
            return;
        }
        let had_capture = mail
            .captures
            .get(&key)
            .is_some_and(|row| row.pending.contains_key(&notice.preserved.name));
        let first_document =
            if notice.preserved.record.registration.kind == LocalPendingResourceKind::Manifest {
                mail.artifact_manifests == 0
            } else {
                !mail
                    .artifact_documents
                    .contains_key(&notice.preserved.record.registration.document)
            };
        if let Some(captures) = mail.captures.get_mut(&key) {
            if let Some(meta) = captures.pending.remove(&notice.preserved.name)
                && captures
                    .failure
                    .as_ref()
                    .is_some_and(|old| !old.uncertain && meta.covers(&old.meta))
            {
                captures.failure = None;
            }
            if captures.pending.is_empty() && captures.failure.is_none() {
                mail.captures.remove(&key);
            }
        }
        // A branch's writer increments rev without changing its identity.
        // Startup's maximal selection handles incomparable source frontiers.
        if mail
            .artifacts
            .get(&key)
            .is_none_or(|old| old.preserved.name.rev <= notice.preserved.name.rev)
        {
            if let Some(old) = mail.artifacts.remove(&key) {
                mail.project_artifact(&old.preserved.record, false);
            }
            mail.project_artifact(&notice.preserved.record, true);
            // Preserve the document projection until the worker replaces its
            // whole summary after taking these descriptors off the mailbox.
            let record = &notice.preserved.record;
            add_summary(
                &mut mail.summary,
                record.registration.document,
                record.registration.kind == LocalPendingResourceKind::Manifest,
                "retained shared work is awaiting Store confirmation",
                true,
            );
            mail.summary.active = true;
            mail.artifacts.insert(key, notice);
        }
        self.0.wake.notify_one();
        drop(mail);
        if (had_capture || first_document)
            && let Some(waker) = self.0.waker.get()
        {
            waker.wake_worker();
        }
    }
    pub(crate) fn changed(&self) {
        self.0.wake.notify_one();
        if let Some(waker) = self.0.waker.get() {
            waker.wake_worker();
        }
    }
    pub(super) fn page(&self, template: StoreSession, request: crate::pages::PageCoverageRequest) {
        let key = (request.workspace, request.branch_id);
        let mut mail = self.0.state.lock().unwrap();
        if mail.closed {
            return;
        }
        mail.pages.insert(key, PageRequest { template, request });
        self.0.wake.notify_one();
    }
}
