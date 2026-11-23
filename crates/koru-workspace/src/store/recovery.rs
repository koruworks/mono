// SPDX-License-Identifier: MPL-2.0

//! Background delivery of retained original branches. The immutable revision
//! remains the byte owner; this worker never imports it into a fresh editor,
//! changes its basis, deletes it, or uploads an uncovered owned blob.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use koru_store_core::ids::{DocumentId, WorkspaceId};
use koru_store_core::local_pending::{
    LocalPendingBranchId, LocalPendingHoldReason, LocalPendingResourceKind, LocalPendingStatus,
};

use super::{StoreSession, Synced, revisions};
use revisions::shared;

pub(super) mod coverage;
mod mailbox;
use mailbox::Key;
pub(crate) use mailbox::{CaptureMeta, ImportActivity, Notice, Sink};

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Summary {
    pub documents: BTreeSet<DocumentId>,
    pub manifest: bool,
    pub reason: Option<String>,
    pub not_buffered: Option<String>,
    pub active: bool,
}

pub(crate) struct Coverage {
    pub document: DocumentId,
    pub branch: LocalPendingBranchId,
    pub version: loro::VersionVector,
    pub sources: Vec<(String, PathBuf)>,
}

pub(crate) struct Recovery {
    pub since: Instant,
    pub summary: Summary,
    sink: Sink,
    submitted: HashMap<Key, (loro::VersionVector, Vec<(String, PathBuf)>)>,
    scanned: BTreeSet<WorkspaceId>,
    retry: Option<Instant>,
}
impl Default for Recovery {
    fn default() -> Self {
        Self {
            since: Instant::now(),
            summary: Summary::default(),
            sink: Sink::new(),
            submitted: HashMap::new(),
            scanned: BTreeSet::new(),
            retry: None,
        }
    }
}
impl Recovery {
    pub fn sink(&self) -> Sink {
        self.sink.clone()
    }
    pub fn set_waker(&self, waker: super::link::Waker) {
        let _ = self.sink.0.waker.set(waker);
    }
    pub fn scan(&mut self, template: StoreSession) {
        if self.scanned.insert(template.workspace()) {
            self.sink
                .0
                .state
                .lock()
                .unwrap()
                .scans
                .insert(template.workspace(), template);
            self.sink.0.wake.notify_one();
        }
    }
    pub fn poll(&mut self) -> Vec<Coverage> {
        self.ensure_worker();
        let mut mail = self.sink.0.state.lock().unwrap();
        let had_reason = self.summary.reason.is_some();
        // Ordinary UI turns need status, not a copy of every retained
        // document id. Full accounting is read explicitly for close/trouble.
        self.summary = Summary {
            reason: mail.summary.reason.clone(),
            active: mail.summary.active,
            ..Summary::default()
        };
        mailbox::overlay_status(&mut self.summary, &mail);
        if !had_reason && self.summary.reason.is_some() {
            self.since = Instant::now();
        }
        std::mem::take(&mut mail.results).into_values().collect()
    }
    pub fn current_summary(&self) -> Summary {
        let mail = self.sink.0.state.lock().unwrap();
        let mut summary = mail.summary.clone();
        mailbox::overlay(&mut summary, &mail);
        summary
    }
    pub fn status(&self) -> (Option<String>, bool) {
        let mail = self.sink.0.state.lock().unwrap();
        let mut summary = Summary {
            reason: mail.summary.reason.clone(),
            active: mail.summary.active,
            ..Summary::default()
        };
        mailbox::overlay_status(&mut summary, &mail);
        (summary.reason, summary.active)
    }
    pub fn preserving(&self) -> bool {
        let mail = self.sink.0.state.lock().unwrap();
        !mail.imports.is_empty() || mail.captures.values().any(|row| !row.pending.is_empty())
    }
    pub fn try_quiesce(&self) -> bool {
        self.sink.try_quiesce()
    }
    #[cfg(test)]
    pub(crate) fn set_summary(&mut self, summary: Summary) {
        self.summary = summary.clone();
        self.sink.0.state.lock().unwrap().summary = summary;
    }
    pub fn submit(&mut self, template: StoreSession, request: crate::pages::PageCoverageRequest) {
        let key = (request.workspace, request.branch_id);
        let identity = (request.version.clone(), request.owned.clone());
        if self.submitted.get(&key) == Some(&identity) {
            return;
        }
        self.sink.page(template, request);
        self.submitted.insert(key, identity);
    }
    pub fn busy(&self) -> bool {
        self.summary.active || self.sink.0.state.lock().unwrap().summary.active
    }
    fn ensure_worker(&mut self) {
        if self.retry.is_some_and(|at| at > Instant::now()) {
            return;
        }
        let mut mail = self.sink.0.state.lock().unwrap();
        if mail.running || mail.closed {
            return;
        }
        let needed = !mail.scans.is_empty() || !mail.pages.is_empty() || !mail.artifacts.is_empty();
        if !needed {
            return;
        }
        mail.running = true;
        mail.summary.active = true;
        drop(mail);
        let sink = self.sink.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("koru-retained-branches".into())
            .spawn(move || run(sink))
        {
            let mut mail = self.sink.0.state.lock().unwrap();
            mail.running = false;
            mail.summary.manifest = true;
            mail.summary.not_buffered =
                Some(format!("could not start retained-work discovery: {error}"));
            mail.summary.reason = mail.summary.not_buffered.clone();
            self.retry = Some(Instant::now() + Duration::from_secs(2));
        }
    }
}
impl Drop for Recovery {
    fn drop(&mut self) {
        let mut mail = self.sink.0.state.lock().unwrap();
        mail.closed = true;
        mail.scans.clear();
        mail.artifacts.clear();
        mail.pages.clear();
        mail.captures.clear();
        self.sink.0.wake.notify_all();
    }
}

struct Raw(loro::LoroDoc);
impl Synced for Raw {
    fn version(&self) -> loro::VersionVector {
        self.0.oplog_vv()
    }
    fn peer_id(&self) -> u64 {
        self.0.peer_id()
    }
    fn pending_source(&self) -> (loro::LoroDoc, loro::Frontiers) {
        (self.0.clone(), self.0.oplog_frontiers())
    }
    fn export_all_updates(&self) -> Result<Vec<u8>, String> {
        self.0
            .export(loro::ExportMode::all_updates())
            .map_err(|e| e.to_string())
    }
    fn export_updates_since(&self, from: &loro::VersionVector) -> Result<Vec<u8>, String> {
        self.0
            .export(loro::ExportMode::updates(from))
            .map_err(|e| e.to_string())
    }
    fn import_frames(&mut self, frames: &[Vec<u8>]) -> Result<(), String> {
        for frame in frames {
            if self
                .0
                .import(frame)
                .map_err(|e| e.to_string())?
                .pending
                .is_some()
            {
                return Err("recovery room update has missing ancestors".into());
            }
        }
        Ok(())
    }
}

struct PendingSource {
    notice: Notice,
    next: Instant,
    retries: u32,
}
struct Kept {
    document: DocumentId,
    manifest: bool,
    why: String,
    locally_safe: bool,
}
struct Legacy {
    branch: LocalPendingBranchId,
    template: StoreSession,
    document: DocumentId,
    path: PathBuf,
    record: Option<revisions::Record>,
    next: Instant,
    retries: u32,
    why: String,
}
struct Unreadable {
    template: StoreSession,
    document: DocumentId,
    path: PathBuf,
    why: String,
    next: Instant,
}
enum Outcome {
    Covered(Coverage),
    Held(String),
    Retry(String),
}

fn closed(sink: &Sink) -> bool {
    sink.0.state.lock().unwrap().closed
}

fn publish_coverage(sink: &Sink, workspace: WorkspaceId, value: Coverage) {
    sink.0
        .state
        .lock()
        .unwrap()
        .results
        .insert((workspace, value.branch), value);
    if let Some(waker) = sink.0.waker.get() {
        waker.wake_worker();
    }
}

/// Compare real accepted content before registration or any delivery attempt.
/// This also permits an old, already-covered artifact to remain untouched.
fn covered(
    notice: &Notice,
    fs: &dyn revisions::RevisionFs,
    bytes: &[u8],
) -> Result<Option<Coverage>, String> {
    let template = &notice.template;
    let record = &notice.preserved.record;
    let snapshot = match template
        .client()
        .snapshot(record.workspace, record.registration.document)
    {
        Ok(snapshot) => snapshot,
        Err(error) if error.code() == koru_store_core::Code::DocumentNotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    let accepted = coverage::complete(&snapshot)?;
    let recorded = loro::VersionVector::decode(&record.version).map_err(|e| e.to_string())?;
    if !accepted.oplog_vv().includes_vv(&recorded)
        || !coverage::frame_covered(&accepted, bytes, None)?
    {
        return Ok(None);
    }
    let owned = owned(&notice.preserved)?;
    coverage::blobs(
        template.client(),
        record.workspace,
        record.registration.document,
        fs,
        &owned,
    )?;
    Ok(Some(Coverage {
        document: record.registration.document,
        branch: record.registration.branch_id,
        version: accepted.oplog_vv(),
        sources: owned,
    }))
}

fn owned(preserved: &shared::Preserved) -> Result<Vec<(String, PathBuf)>, String> {
    let directory = preserved.directory.join(preserved.name.dir_name());
    preserved
        .record
        .blobs
        .iter()
        .map(|key| {
            if !shared::valid_blob_copy_key(key) {
                return Err("retained blob copy has an unsafe filename key".into());
            }
            Ok((
                key.clone(),
                directory.join(format!("{key}.{}", revisions::BLOB_EXT)),
            ))
        })
        .collect()
}

fn source(record: &shared::Record, bytes: &[u8]) -> Result<Raw, String> {
    let doc = Raw(coverage::complete(bytes)?);
    if doc.version() != loro::VersionVector::decode(&record.version).map_err(|e| e.to_string())? {
        return Err("retained payload differs from its recorded frontier".into());
    }
    Ok(doc)
}

fn attempt(notice: &Notice, sink: &Sink) -> Result<Outcome, String> {
    if !notice.template.link.management_io() {
        return Err("injected recovery cannot contact a production Store".into());
    }
    let fs = (notice.template.revision_fs)();
    let record = &notice.preserved.record;
    validate_notice(notice)?;
    // Metadata barriers precede even covered accounting: a selected frontier
    // cannot speak for an incomparable or damaged sibling artifact.
    branch_barrier(fs.as_ref(), &notice.preserved.directory, record)?;
    let bytes = fs
        .read_file(
            &notice
                .preserved
                .directory
                .join(notice.preserved.name.dir_name())
                .join(revisions::UPDATES),
        )
        .map_err(|e| e.to_string())?;
    // Validate the exact original source even if both a damaged record's VV
    // and its different payload happen to exist separately in Store.
    let doc = source(record, &bytes)?;
    if let Some(value) = covered(notice, fs.as_ref(), &bytes)? {
        return Ok(Outcome::Covered(value));
    }
    if notice.template.live.load(Ordering::Acquire) && !record.registration.observed_held {
        return Ok(Outcome::Retry(
            "the original live editor still owns delivery of this branch".into(),
        ));
    }
    if closed(sink) {
        return Err("retained-work owner closed".into());
    }
    // Only one source is decoded at a time, and it is released when this
    // attempt finishes. Historical immutable payloads remain on disk.
    let mut session = notice
        .template
        .candidate_from_revision(notice.preserved.clone())?;
    let registration = session
        .pending_registration()
        .ok_or("retained branch lost its registration")?;
    let status = session
        .client()
        .store()
        .status()
        .map_err(|e| e.to_string())?;
    if !status
        .capabilities
        .iter()
        .any(|cap| cap == koru_store_core::local_pending::CAPABILITY)
    {
        return Err("the running Store cannot fence retained shared work".into());
    }
    let reply = session
        .client()
        .store()
        .probe_local_pending(
            session.workspace(),
            &koru_api_client::LocalPendingProbeRequest {
                branches: vec![registration.clone()],
            },
        )
        .map_err(|e| e.to_string())?;
    let state = reply
        .branches
        .iter()
        .find(|state| state.branch_id == registration.branch_id)
        .ok_or("retained branch probe omitted its status")?
        .status;
    session.configure_shared(
        reply
            .sharing
            .as_ref()
            .filter(|sharing| sharing.may_write)
            .and_then(|sharing| sharing.publication_basis.as_ref()),
        false,
    );
    session.observe_branch_states(&reply.branches);
    if let LocalPendingStatus::Held(reason) = state {
        session.buffer_now(&doc);
        let deadline = Instant::now() + Duration::from_secs(2);
        while session.is_preserving() && Instant::now() < deadline && !closed(sink) {
            session.poll_pending(&doc);
            std::thread::sleep(Duration::from_millis(5));
        }
        if !session.buffered_covers(&doc) {
            return Err(session
                .buffer_failure()
                .unwrap_or("retained denial observation is not yet saved")
                .into());
        }
        return Ok(Outcome::Held(held_reason(reason).into()));
    }
    // A missing/unavailable owned blob is not a membership denial. Keep this
    // original branch eligible and retry observation, without uploading bytes.
    coverage::blobs(
        session.client(),
        session.workspace(),
        session.document(),
        fs.as_ref(),
        &owned(&notice.preserved)?,
    )?;
    let seed = session
        .candidate_seed("", "")
        .ok_or("original branch is not eligible for delivery")?;
    let exists = match session
        .client()
        .snapshot(session.workspace(), session.document())
    {
        Ok(_) => true,
        Err(error) if error.code() == koru_store_core::Code::DocumentNotFound => false,
        Err(error) => return Err(error.to_string()),
    };
    let connection = if exists {
        seed.resume_existing()
    } else {
        seed.publish()
    }?;
    session.seed_accepted(connection);
    let mut doc = doc;
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline && !closed(sink) {
        session.publish(&doc).map_err(|e| e.to_string())?;
        session.drain(&mut doc).map_err(|e| e.to_string())?;
        if session.accepted(&doc) {
            return Ok(Outcome::Covered(Coverage {
                document: registration.document,
                branch: registration.branch_id,
                version: doc.version(),
                sources: owned(&notice.preserved)?,
            }));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(Outcome::Retry(
        "Store has not yet confirmed this retained branch".into(),
    ))
}

fn validate_notice(notice: &Notice) -> Result<(), String> {
    let record = &notice.preserved.record;
    let directory = &notice.preserved.directory;
    if record.format != shared::FORMAT
        || record.workspace != notice.template.workspace()
        || (record.registration.kind == LocalPendingResourceKind::Manifest
            && (record.registration.document != notice.template.document()
                || notice.template.room() != super::manifest_room(record.workspace)))
        || record
            .registration
            .basis
            .as_ref()
            .is_some_and(|basis| basis.workspace != record.workspace)
        || directory.file_name().and_then(|v| v.to_str())
            != Some(&record.registration.branch_id.to_storage())
        || directory
            .parent()
            .and_then(Path::file_name)
            .and_then(|v| v.to_str())
            != Some(&record.registration.document.to_storage())
        || directory
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .and_then(|v| v.to_str())
            != Some(&record.workspace.to_storage())
    {
        return Err("retained artifact does not match its original namespace".into());
    }
    if record.page.is_some() {
        let page = crate::pages::classify_shared_revision(notice.preserved.clone())?;
        let _ = page.page;
        let _ = page.owned_blobs();
    }
    Ok(())
}

fn branch_barrier(
    fs: &dyn revisions::RevisionFs,
    dir: &Path,
    original: &shared::Record,
) -> Result<bool, String> {
    let entries = fs
        .list(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let selected = loro::VersionVector::decode(&original.version).map_err(|e| e.to_string())?;
    let mut held = original.registration.observed_held;
    for entry in &entries {
        if entry.name == super::seed::intent::NAME {
            continue;
        }
        if entry.name.ends_with(revisions::PART_SUFFIX) {
            return Err("retained branch still has unfinished metadata".into());
        }
        if entry.is_dir {
            if let Some(name) = revisions::RevisionName::parse(&entry.name)
                && !entries.iter().any(|item| item.name == name.record_name())
            {
                return Err("retained branch has a revision without its record".into());
            }
            continue;
        }
        if !entry.name.ends_with(".json") {
            continue;
        }
        let bytes = fs
            .read_file(&dir.join(&entry.name))
            .map_err(|e| e.to_string())?;
        let record =
            shared::Record::decode(&bytes).ok_or("retained branch has unreadable metadata")?;
        if record.workspace != original.workspace
            || record.registration.document != original.registration.document
            || record.registration.branch_id != original.registration.branch_id
            || record.registration.kind != original.registration.kind
            || record.registration.basis != original.registration.basis
            || loro::VersionVector::decode(&record.version).is_err()
        {
            return Err("conflicting immutable identities are retained in one branch".into());
        }
        let version = loro::VersionVector::decode(&record.version).map_err(|e| e.to_string())?;
        if !selected.includes_vv(&version) {
            return Err(
                "retained branch has another frontier not covered by the selected artifact".into(),
            );
        }
        held |= record.registration.observed_held;
    }
    Ok(held)
}

fn listing(
    fs: &dyn revisions::RevisionFs,
    path: &Path,
    template: &StoreSession,
    document: DocumentId,
    errors: &mut Vec<Unreadable>,
) -> Vec<revisions::Entry> {
    match fs.list(path) {
        Ok(entries) => entries,
        Err(error) => {
            errors.push(Unreadable {
                template: template.recovery_template(),
                document,
                path: path.to_owned(),
                why: format!("{}: {error}", path.display()),
                next: Instant::now() + Duration::from_secs(16),
            });
            Vec::new()
        }
    }
}

/// Keep maximal complete frontiers, not one decoded Loro tree per historical
/// capture. Equal frontiers retain the newer dependency revision.
fn maximal(
    mut records: Vec<revisions::Complete<shared::Record>>,
) -> Vec<revisions::Complete<shared::Record>> {
    records.sort_by_key(|record| (record.name.rev, record.name.replica));
    let mut selected: Vec<(loro::VersionVector, revisions::Complete<shared::Record>)> = Vec::new();
    for record in records {
        let Ok(version) = loro::VersionVector::decode(&record.record.version) else {
            continue;
        };
        if selected
            .iter()
            .any(|(old, _)| old.includes_vv(&version) && old != &version)
        {
            continue;
        }
        selected.retain(|(old, _)| !version.includes_vv(old));
        selected.push((version, record));
    }
    selected.into_iter().map(|(_, record)| record).collect()
}

fn scan(template: &StoreSession) -> (Vec<Notice>, Vec<Legacy>, Vec<Unreadable>) {
    let fs = (template.revision_fs)();
    let (mut notices, mut legacy, mut errors) = (Vec::new(), Vec::new(), Vec::new());
    let super::Buffering::Under(root) = &template.outbox else {
        return (notices, legacy, errors);
    };
    let Some(workspace_dir) =
        shared::document_dir(root.as_deref(), template.workspace(), template.document())
            .and_then(|path| path.parent().map(Path::to_owned))
    else {
        errors.push(Unreadable {
            template: template.recovery_template(),
            document: template.document(),
            path: PathBuf::new(),
            why: "retained-work root is unavailable".into(),
            next: Instant::now() + Duration::from_secs(16),
        });
        return (notices, legacy, errors);
    };
    for entry in listing(
        fs.as_ref(),
        &workspace_dir,
        template,
        template.document(),
        &mut errors,
    ) {
        let Some(document) = DocumentId::parse(&entry.name).filter(|_| entry.is_dir) else {
            continue;
        };
        let document_dir = workspace_dir.join(entry.name);
        for branch in listing(fs.as_ref(), &document_dir, template, document, &mut errors) {
            let Some(branch_id) =
                LocalPendingBranchId::parse(&branch.name).filter(|_| branch.is_dir)
            else {
                continue;
            };
            let directory = document_dir.join(branch.name);
            let found = match revisions::discover_records::<shared::Record>(fs.as_ref(), &directory)
            {
                Ok(found) => found,
                Err(error) => {
                    errors.push(Unreadable {
                        template: template.recovery_template(),
                        document,
                        path: directory,
                        why: error.to_string(),
                        next: Instant::now() + Duration::from_secs(16),
                    });
                    continue;
                }
            };
            for damaged in found.damaged {
                errors.push(Unreadable {
                    template: template.recovery_template(),
                    document,
                    path: damaged.record_path.clone(),
                    why: format!("{}: {}", damaged.record_path.display(), damaged.why),
                    next: Instant::now() + Duration::from_secs(16),
                });
            }
            for incomplete in found.incomplete {
                errors.push(Unreadable {
                    template: template.recovery_template(),
                    document,
                    path: incomplete.dir.clone(),
                    why: format!(
                        "{}: retained revision has no record",
                        incomplete.dir.display()
                    ),
                    next: Instant::now() + Duration::from_secs(16),
                });
            }
            for part in found.parts {
                errors.push(Unreadable {
                    template: template.recovery_template(),
                    document,
                    path: part.clone(),
                    why: format!("{}: retained revision is incomplete", part.display()),
                    next: Instant::now() + Duration::from_secs(16),
                });
            }
            let mut valid = Vec::new();
            for complete in found.complete {
                if loro::VersionVector::decode(&complete.record.version).is_err() {
                    errors.push(Unreadable {
                        template: template.recovery_template(),
                        document,
                        path: complete.record_path,
                        why: "retained record has an unreadable frontier".into(),
                        next: Instant::now() + Duration::from_secs(16),
                    });
                } else {
                    valid.push(complete);
                }
            }
            for complete in maximal(valid) {
                if complete.record.workspace != template.workspace()
                    || complete.record.registration.document != document
                    || complete.record.registration.branch_id != branch_id
                {
                    errors.push(Unreadable {
                        template: template.recovery_template(),
                        document,
                        path: complete.record_path,
                        why: "retained record has the wrong workspace/document/branch namespace"
                            .into(),
                        next: Instant::now() + Duration::from_secs(16),
                    });
                    continue;
                }
                let mut context = template.recovery_template();
                context.live = Arc::new(std::sync::atomic::AtomicBool::new(false));
                notices.push(Notice {
                    template: context,
                    preserved: shared::Preserved {
                        name: complete.name,
                        record: complete.record,
                        directory: directory.clone(),
                    },
                });
            }
        }
    }
    let Some(base) = workspace_dir.parent().and_then(Path::parent) else {
        return (notices, legacy, errors);
    };
    let old = base.join("outbox").join(template.workspace().to_storage());
    for entry in listing(
        fs.as_ref(),
        &old,
        template,
        template.document(),
        &mut errors,
    ) {
        let Some(document) = DocumentId::parse(&entry.name).filter(|_| entry.is_dir) else {
            continue;
        };
        let directory = old.join(entry.name);
        for file in listing(fs.as_ref(), &directory, template, document, &mut errors) {
            if !file.is_dir && file.name.ends_with(".loro") {
                let path = directory.join(file.name);
                legacy.push(Legacy {
                    branch: LocalPendingBranchId::new(),
                    template: template.recovery_template(),
                    document,
                    path: path.clone(),
                    record: None,
                    next: Instant::now(),
                    retries: 0,
                    why: format!("{}: unprovenanced legacy work is retained", path.display()),
                });
            }
        }
        match revisions::discover(fs.as_ref(), &directory) {
            Ok(found) => {
                for complete in found.complete {
                    legacy.push(Legacy {
                        branch: LocalPendingBranchId::new(),
                        template: template.recovery_template(),
                        document,
                        path: complete.record_path.clone(),
                        record: Some(complete.record),
                        next: Instant::now(),
                        retries: 0,
                        why: format!(
                            "{}: unprovenanced page work is retained",
                            complete.record_path.display()
                        ),
                    });
                }
                for damaged in found.damaged {
                    errors.push(Unreadable {
                        template: template.recovery_template(),
                        document,
                        path: damaged.record_path.clone(),
                        why: format!("{}: {}", damaged.record_path.display(), damaged.why),
                        next: Instant::now() + Duration::from_secs(16),
                    });
                }
                for incomplete in found.incomplete {
                    errors.push(Unreadable {
                        template: template.recovery_template(),
                        document,
                        path: incomplete.dir.clone(),
                        why: format!(
                            "{}: legacy revision has no record",
                            incomplete.dir.display()
                        ),
                        next: Instant::now() + Duration::from_secs(16),
                    });
                }
                for part in found.parts {
                    errors.push(Unreadable {
                        template: template.recovery_template(),
                        document,
                        path: part.clone(),
                        why: format!("{}: legacy revision is incomplete", part.display()),
                        next: Instant::now() + Duration::from_secs(16),
                    });
                }
            }
            Err(error) => errors.push(Unreadable {
                template: template.recovery_template(),
                document,
                path: directory.clone(),
                why: format!("{}: {error}", directory.display()),
                next: Instant::now() + Duration::from_secs(16),
            }),
        }
    }
    (notices, legacy, errors)
}

fn legacy_covered(item: &Legacy) -> Result<bool, String> {
    if !item.template.link.management_io() {
        return Err("injected recovery cannot contact a production Store".into());
    }
    let fs = (item.template.revision_fs)();
    let (bytes, base, owned) = if let Some(record) = &item.record {
        if record.workspace != item.template.workspace().to_storage()
            || record.document != item.document.to_storage()
        {
            return Err("legacy page identity does not match its namespace".into());
        }
        let name = item
            .path
            .file_name()
            .and_then(|v| v.to_str())
            .and_then(revisions::RevisionName::parse)
            .ok_or("legacy revision name is invalid")?;
        let directory = item
            .path
            .parent()
            .ok_or("legacy revision directory is missing")?
            .join(name.dir_name());
        let bytes = fs
            .read_file(&directory.join(revisions::UPDATES))
            .map_err(|e| e.to_string())?;
        let doc = coverage::complete(&bytes)?;
        if doc.oplog_vv()
            != loro::VersionVector::decode(&record.version).map_err(|e| e.to_string())?
        {
            return Err("legacy page frontier is not complete".into());
        }
        let owned = record
            .blobs
            .iter()
            .map(|key| {
                if !shared::valid_blob_copy_key(key) {
                    return Err("legacy blob copy has an unsafe filename key".into());
                }
                Ok((
                    key.clone(),
                    directory.join(format!("{key}.{}", revisions::BLOB_EXT)),
                ))
            })
            .collect::<Result<Vec<_>, String>>()?;
        (bytes, None, owned)
    } else {
        let bytes = fs.read_file(&item.path).map_err(|e| e.to_string())?;
        let decoded = super::outbox::decode(&item.path, &bytes).map_err(|e| e.to_string())?;
        (decoded.updates, Some(decoded.acked), Vec::new())
    };
    let snapshot = item
        .template
        .client()
        .snapshot(item.template.workspace(), item.document)
        .map_err(|e| e.to_string())?;
    let accepted = coverage::complete(&snapshot)?;
    coverage::blobs(
        item.template.client(),
        item.template.workspace(),
        item.document,
        fs.as_ref(),
        &owned,
    )?;
    if coverage::frame_covered(&accepted, &bytes, base.as_ref())? {
        return Ok(true);
    }
    // Complete an old delta with the accepted history before sending it.
    // Loro can accept a delta while applying none of it when ancestors are
    // missing, so both the original base and the imported frontier matter.
    let mut doc = Raw(merge_legacy(&snapshot, &bytes, base.as_ref())?);
    let mut session = item.template.candidate_for(item.document, false);
    session.recovery_sink = None;
    // The original legacy file already owns these bytes; do not create a new
    // capture on each retry. It stays untouched even after acknowledgement.
    session.outbox = super::Buffering::Off;
    if item.document == item.template.document()
        && item.template.room() == super::manifest_room(item.template.workspace())
    {
        session.room = item.template.room().to_owned();
        session.pending = None;
        session.configure_shared(None, false);
    }
    session
        .pending
        .as_mut()
        .ok_or("legacy branch is missing")?
        .registration
        .branch_id = item.branch;
    let registration = session
        .pending_registration()
        .ok_or("legacy branch is missing")?;
    let reply = session
        .client()
        .store()
        .probe_local_pending(
            session.workspace(),
            &koru_api_client::LocalPendingProbeRequest {
                branches: vec![registration],
            },
        )
        .map_err(|e| e.to_string())?;
    let basis = reply
        .sharing
        .as_ref()
        .filter(|sharing| sharing.may_write)
        .and_then(|sharing| sharing.publication_basis.as_ref())
        .ok_or("saved changes are waiting for current edit access")?;
    session.configure_shared(Some(basis), false);
    session.observe_branch_states(&reply.branches);
    if session.is_held() {
        return Err("saved changes are waiting for current edit access".into());
    }
    let connection = super::seed::CandidateSeed::resume_retained(
        session.client().clone(),
        session.workspace(),
        session.document(),
        session.link.management_io(),
    )?;
    session.seed_accepted(connection);
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        session.publish(&doc).map_err(|e| e.to_string())?;
        session.drain(&mut doc).map_err(|e| e.to_string())?;
        if session.accepted(&doc) {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(false)
}

fn merge_legacy(
    snapshot: &[u8],
    bytes: &[u8],
    base: Option<&loro::VersionVector>,
) -> Result<loro::LoroDoc, String> {
    let doc = coverage::complete(snapshot)?;
    if base.is_some_and(|base| !doc.oplog_vv().includes_vv(base)) {
        return Err("saved changes are waiting for their document history".into());
    }
    let metadata =
        loro::LoroDoc::decode_import_blob_meta(bytes, true).map_err(|e| e.to_string())?;
    let status = doc.import(bytes).map_err(|e| e.to_string())?;
    if status.pending.is_some() || !doc.oplog_vv().includes_vv(&metadata.partial_end_vv) {
        return Err("saved changes are waiting for their document history".into());
    }
    Ok(doc)
}

/// Why the Store keeps a retained branch, as the sentence the recovery popover
/// shows. Never the enum's name: `BasisChanged` is what a member who lost edit
/// access saw, and it told them nothing. A member with no current publication
/// basis reaches `BasisChanged` too, so both say "edit access".
fn held_reason(reason: LocalPendingHoldReason) -> &'static str {
    match reason {
        LocalPendingHoldReason::ObservedDenied
        | LocalPendingHoldReason::BasisChanged
        | LocalPendingHoldReason::ScopeDenied => {
            "you can no longer edit here, so these changes stay on this computer"
        }
        LocalPendingHoldReason::Unprovenanced => {
            "these changes were made before this copy could say who wrote them, so they stay on this computer"
        }
    }
}

fn add_summary(summary: &mut Summary, document: DocumentId, manifest: bool, why: &str, safe: bool) {
    if manifest {
        summary.manifest = true;
    } else {
        summary.documents.insert(document);
    }
    summary.reason.get_or_insert_with(|| why.to_owned());
    if !safe {
        summary.not_buffered.get_or_insert_with(|| why.to_owned());
    }
}

// A retry replaces one namespace's discovery snapshot. Extending a previous
// snapshot would multiply every damaged path each time any sibling retries.
fn replace_discovery(
    workspace: WorkspaceId,
    legacy: &mut Vec<Legacy>,
    errors: &mut Vec<Unreadable>,
    old: Vec<Legacy>,
    bad: Vec<Unreadable>,
) {
    legacy.retain(|row| row.template.workspace() != workspace);
    errors.retain(|row| row.template.workspace() != workspace);
    let mut paths = BTreeSet::new();
    legacy.extend(old.into_iter().filter(|row| paths.insert(row.path.clone())));
    paths.clear();
    errors.extend(bad.into_iter().filter(|row| paths.insert(row.path.clone())));
}

fn finish_source(
    sink: &Sink,
    key: Key,
    mut job: PendingSource,
    result: Result<Outcome, String>,
    pending: &mut HashMap<Key, PendingSource>,
    kept: &mut HashMap<Key, Kept>,
) {
    if closed(sink) {
        return;
    }
    match result {
        Ok(Outcome::Covered(_coverage)) => {
            kept.remove(&key);
        }
        Ok(Outcome::Held(why)) => {
            kept.insert(
                key,
                Kept {
                    document: job.notice.preserved.record.registration.document,
                    manifest: job.notice.preserved.record.registration.kind
                        == LocalPendingResourceKind::Manifest,
                    why,
                    locally_safe: true,
                },
            );
            // Permission can return. Keep retrying the original bytes; a past
            // refusal is not a permanent publication ban.
            job.retries += 1;
            job.next = Instant::now() + Duration::from_secs(1 << job.retries.min(4));
            pending.insert(key, job);
        }
        result => {
            let why = match result {
                Ok(Outcome::Retry(why)) | Err(why) => why,
                _ => unreachable!(),
            };
            job.retries += 1;
            job.next = Instant::now() + Duration::from_secs(1 << job.retries.min(4));
            kept.insert(
                key,
                Kept {
                    document: job.notice.preserved.record.registration.document,
                    manifest: job.notice.preserved.record.registration.kind
                        == LocalPendingResourceKind::Manifest,
                    why,
                    locally_safe: true,
                },
            );
            pending.insert(key, job);
        }
    }
}

fn run(sink: Sink) {
    let mut pending: HashMap<Key, PendingSource> = HashMap::new();
    let mut kept: HashMap<Key, Kept> = HashMap::new();
    let mut legacy: Vec<Legacy> = Vec::new();
    let mut errors: Vec<Unreadable> = Vec::new();
    let mut pages: HashMap<Key, (mailbox::PageRequest, Instant, u32)> = HashMap::new();
    loop {
        let (scans, artifacts, requests) = {
            let mut mail = sink.0.state.lock().unwrap();
            if mail.closed {
                mail.running = false;
                return;
            }
            let scans = std::mem::take(&mut mail.scans);
            let requests = std::mem::take(&mut mail.pages);
            let artifacts = mail.take_artifacts();
            (scans, artifacts, requests)
        };
        for (_, template) in scans {
            if closed(&sink) {
                break;
            }
            let (found, old, bad) = scan(&template);
            replace_discovery(template.workspace(), &mut legacy, &mut errors, old, bad);
            for notice in found {
                sink.offer(notice);
            }
        }
        for (key, notice) in artifacts {
            kept.remove(&key);
            pending.insert(
                key,
                PendingSource {
                    notice,
                    next: Instant::now(),
                    retries: 0,
                },
            );
        }
        for (key, request) in requests {
            pages.insert(key, (request, Instant::now(), 0));
        }
        let ready = pending
            .iter()
            .find(|(_, job)| job.next <= Instant::now())
            .map(|(key, _)| *key);
        if let Some(key) = ready {
            if closed(&sink) {
                break;
            }
            let job = pending.remove(&key).unwrap();
            let result = attempt(&job.notice, &sink);
            finish_source(&sink, key, job, result, &mut pending, &mut kept);
        }
        if let Some(index) = legacy.iter().position(|job| job.next <= Instant::now()) {
            if closed(&sink) {
                break;
            }
            if legacy_covered(&legacy[index]).unwrap_or(false) {
                legacy.swap_remove(index);
            } else {
                legacy[index].retries += 1;
                legacy[index].next =
                    Instant::now() + Duration::from_secs(1 << legacy[index].retries.min(4));
            }
        }
        if let Some(key) = pages
            .iter()
            .find(|(_, (_, at, _))| *at <= Instant::now())
            .map(|(key, _)| *key)
        {
            if closed(&sink) {
                break;
            }
            let (job, _, mut retries) = pages.remove(&key).unwrap();
            let fs = (job.template.revision_fs)();
            let result = if job.template.link.management_io() {
                coverage::page(job.template.client(), fs.as_ref(), &job.request)
            } else {
                Err("injected recovery cannot contact a production Store".into())
            };
            match result {
                Ok(value) => publish_coverage(&sink, key.0, value),
                Err(_) => {
                    retries += 1;
                    pages.insert(
                        key,
                        (
                            job,
                            Instant::now() + Duration::from_secs(1 << retries.min(4)),
                            retries,
                        ),
                    );
                }
            }
        }
        // Retry one affected namespace, replacing its discovery snapshot.
        // Healthy namespaces have no discovery timer.
        if let Some(index) = errors.iter().position(|job| job.next <= Instant::now()) {
            if closed(&sink) {
                break;
            }
            let job = errors.swap_remove(index);
            let (found, old, bad) = scan(&job.template);
            for notice in found {
                sink.offer(notice);
            }
            replace_discovery(job.template.workspace(), &mut legacy, &mut errors, old, bad);
        }
        let mut summary = Summary::default();
        for (key, job) in &pending {
            add_summary(
                &mut summary,
                job.notice.preserved.record.registration.document,
                job.notice.preserved.record.registration.kind == LocalPendingResourceKind::Manifest,
                kept.get(key)
                    .map(|row| row.why.as_str())
                    .unwrap_or("retained shared work is awaiting Store confirmation"),
                true,
            );
        }
        for row in kept.values() {
            add_summary(
                &mut summary,
                row.document,
                row.manifest,
                &row.why,
                row.locally_safe,
            );
        }
        for row in &legacy {
            add_summary(
                &mut summary,
                row.document,
                row.document == row.template.document(),
                &row.why,
                true,
            );
        }
        for row in &errors {
            add_summary(
                &mut summary,
                row.document,
                row.document == row.template.document(),
                &row.why,
                false,
            );
        }
        for (job, _, _) in pages.values() {
            add_summary(
                &mut summary,
                job.request.document,
                false,
                "Store coverage of owned page bytes is unconfirmed",
                true,
            );
        }
        summary.active =
            !pending.is_empty() || !legacy.is_empty() || !pages.is_empty() || !errors.is_empty();
        let mut mail = sink.0.state.lock().unwrap();
        if mail.closed {
            mail.running = false;
            return;
        }
        if mail.replace_source_summary(summary) {
            if let Some(waker) = sink.0.waker.get() {
                waker.wake_worker();
            }
        }
        let immediate =
            !mail.scans.is_empty() || !mail.pages.is_empty() || !mail.artifacts.is_empty();
        if immediate {
            continue;
        }
        let next = pending
            .values()
            .map(|job| job.next)
            .chain(legacy.iter().map(|job| job.next))
            .chain(errors.iter().map(|job| job.next))
            .chain(pages.values().map(|(_, at, _)| *at))
            .min();
        if let Some(at) = next {
            let wait = at.saturating_duration_since(Instant::now());
            let _ = sink.0.wake.wait_timeout(mail, wait).unwrap();
        } else {
            // One process-local hub may sleep indefinitely. No per-workspace
            // polling thread, body, or view tree remains for covered history.
            let _guard = sink.0.wake.wait(mail).unwrap();
        }
    }
    sink.0.state.lock().unwrap().running = false;
}

#[cfg(test)]
mod tests;
