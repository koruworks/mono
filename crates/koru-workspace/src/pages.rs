// SPDX-License-Identifier: MPL-2.0

//! Page documents on Tasks pages: the registry that makes one exist
//! (page-document plan §6.9).
//!
//! A Tasks page's document is written before it exists anywhere: the first
//! keystroke lands in a document this process built from the page's
//! deterministic genesis (`WorkspaceDoc::page_genesis`), and only then is the
//! store asked to hold it — create-or-join, off the thread that answers the
//! user, through the store's candidate-seed route, which answers an id that
//! already exists with its stored bytes and so is safe to repeat.
//!
//! The registry keeps no second editing path beside the one every tab has.
//! A page's document is parked in the workspace under its derived id the
//! moment the page is shown, with no store session yet; selecting the Tasks
//! tab activates it like any document, so the page body is a leaf over the
//! active document and every dispatch, catch-up and release rule that holds
//! for a document tab holds for it unchanged. What the registry owns is the
//! state of that id, the request in flight for it, and the pending revisions
//! on disk that let unsent writing survive a crash
//! ([`revisions`](crate::store::revisions)). A document the workspace lets
//! go of while its registration is still owed comes back here rather than
//! being dropped.
//!
//! The first input writes a revision before anything is sent; later edits
//! are written again at most once a second, and unconditionally on the way
//! out. A revision is released only once the store's durable acknowledgement
//! covers its version (§6.3), never on a timer. An image reaches the store
//! before its node can exist (the host's image import puts the bytes first),
//! so a record lists the hashes the document references and holds no copy.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use koru_core::ids::{DocumentId, PageKey, WorkspaceId, page_document_id};
use koru_core::schema::WorkspaceDoc;

use crate::explore;
use crate::store::revisions::{Record, ReleaseRevision, RevisionName, WriteRevision, discover};
use crate::store::{StoreSession, outbox};
use crate::{Pending, Workspace};

/// How long typing is left to settle before the pending revision is
/// rewritten — the outbox's own interval, for the same reason.
const REVISION_INTERVAL: Duration = Duration::from_secs(1);

/// Where a page's document stands, as the Tasks page shows it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum PagePhase {
    /// The id is known and no document exists anywhere; a document built
    /// from the genesis waits in the workspace for the first input.
    Empty,
    /// Something was written and create-or-join is running.
    Registering,
    /// An existing document is being opened off-thread.
    Loading,
    /// Store-backed, like any open document.
    Ready,
    /// Create-or-join or the open failed; the document and its writing are
    /// kept, and *Retry* runs it again. `opening` says which it was: a
    /// document the store already listed would not open, or a note written
    /// here could not be registered.
    Failed { why: String, opening: bool },
}

/// A page's document and its phase, answered to the Tasks page every turn.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct PageState {
    pub page: PageKey,
    pub document: DocumentId,
    pub generation: u64,
    pub phase: PagePhase,
    /// Whether a superseded or current generation of this page is in
    /// conflict — deleted on one device, written on another (plan §6.2).
    /// The Tasks page shows the *Keep deleted* / *Recover* band when set.
    pub conflict: bool,
    /// Whether the page shows its note inline (the `+` menu's *Inline
    /// description*): written on the page's record, else shown exactly when
    /// the page has ever had a document.
    pub note_shown: bool,
    /// The files attached to the page as context, in attached order — the
    /// `+` menu's *Attachment*; references to workspace files.
    pub attachments: Vec<DocumentId>,
}

/// The person's answer to a page document's deletion conflict (plan §6.3).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum PageDecision {
    /// Keep it deleted — close the conflict, the body stays retained.
    Keep,
    /// Bring it back under the same id.
    Recover,
}

/// What the registration thread hands back: the room joined, and the
/// store's state to fold in.
pub(crate) struct Registration {
    session: StoreSession,
    snapshot: Vec<u8>,
}

enum Completed {
    Opened(Registration),
    Seeded(crate::store::seed::SeededCandidate),
}

type Outcome = Result<Completed, String>;

/// One page document the registry is responsible for.
pub(crate) struct PageEntry {
    pub page: PageKey,
    pub workspace: WorkspaceId,
    pub document: DocumentId,
    pub generation: u64,
    pub phase: PagePhase,
    /// The document while no workspace holds it: discovered at start-up, or
    /// handed back when its tab closed before the registration landed.
    pub held: Option<WorkspaceDoc>,
    /// Its room, while the document is held rather than parked.
    session: Option<StoreSession>,
    /// The version right after genesis; moving past it is "something was
    /// written", which is what triggers registration.
    baseline: loro::VersionVector,
    request: Option<mpsc::Receiver<Outcome>>,
    /// Whether the next request seeds the candidate (a document this
    /// process started) or only joins (one the store already lists).
    seed: bool,
    /// A shared candidate keeps its one pre-edit owner and exact raw request.
    shared: bool,
    seed_attempt: Option<crate::store::seed::CandidateSeed>,
    seen_listed: bool,
    /// Immutable copies owned by this pending source. Store objects and
    /// System attachment references are not copied again by a page record.
    owned_blobs: Vec<(String, PathBuf)>,
    owned_blobs_covered: bool,
    covered_version: Option<loro::VersionVector>,
    covered_branch: Option<koru_store_core::local_pending::LocalPendingBranchId>,
    /// The semantic title the seed carries into the manifest: a list's name
    /// or a bucket's token, never a localized label.
    title: String,
    /// The replica the revisions are named under, and the next number —
    /// `<replica>.<rev>` names are never reused.
    replica: u64,
    next_rev: u64,
    /// What the last written revision covered, and when.
    written: Option<loro::VersionVector>,
    written_at: Option<Instant>,
    revision_write: Option<mpsc::Receiver<Result<(RevisionName, loro::VersionVector), String>>>,
    revision_release: Option<mpsc::Receiver<Vec<RevisionName>>>,
    release_started: Option<Instant>,
    /// Why the last revision could not be written, if it could not — the
    /// difference between *saved on this computer* and *saved nowhere*.
    pub revision_failure: Option<String>,
    /// Revisions on disk awaiting the store's acknowledgement.
    pending: Vec<(RevisionName, loro::VersionVector)>,
    /// What discovery found and could not consume — an incomplete directory
    /// or a damaged record — kept and counted.
    pub kept: Vec<String>,
}

impl PageEntry {
    /// An entry with nothing written, no title and no replica yet; the
    /// caller sets what it knows.
    fn new(
        page: PageKey,
        workspace: WorkspaceId,
        document: DocumentId,
        generation: u64,
        phase: PagePhase,
    ) -> Self {
        Self {
            page,
            workspace,
            document,
            generation,
            phase,
            held: None,
            session: None,
            baseline: loro::VersionVector::new(),
            request: None,
            seed: true,
            shared: false,
            seed_attempt: None,
            seen_listed: false,
            owned_blobs: Vec::new(),
            owned_blobs_covered: true,
            covered_version: None,
            covered_branch: None,
            title: String::new(),
            replica: 0,
            next_rev: 1,
            written: None,
            written_at: None,
            revision_write: None,
            revision_release: None,
            release_started: None,
            revision_failure: None,
            pending: Vec::new(),
            kept: Vec::new(),
        }
    }

    fn state(&self) -> PageState {
        PageState {
            page: self.page,
            document: self.document,
            generation: self.generation,
            phase: self.phase.clone(),
            conflict: false,
            note_shown: false,
            attachments: Vec::new(),
        }
    }

    /// Whether this entry still has anything to do — a request to run or
    /// await, or writing the store has not confirmed.
    fn owes(&self) -> bool {
        self.phase != PagePhase::Ready
            || (!self.owned_blobs.is_empty() && !self.owned_blobs_covered)
            || self
                .session
                .as_ref()
                .zip(self.held.as_ref())
                .is_some_and(|(session, doc)| session.owes(doc) || session.is_preserving())
            || !self.pending.is_empty()
            || !self.kept.is_empty()
            || self.revision_write.is_some()
            || self.revision_release.is_some()
            || self.revision_failure.is_some()
    }

    #[cfg(test)]
    fn set_owned_blobs(&mut self, sources: Vec<(String, PathBuf)>) {
        if self.owned_blobs != sources {
            self.owned_blobs = sources;
            self.owned_blobs_covered = self.owned_blobs.is_empty();
            self.covered_version = None;
            self.covered_branch = None;
        }
    }
}

/// Every page document this process is responsible for, by id.
#[derive(Default)]
pub struct PageRegistry {
    #[cfg(test)]
    registration_for_tests:
        Option<std::sync::Arc<dyn Fn() -> Result<Registration, String> + Send + Sync>>,
    last_deletion_scan: Option<(
        Option<WorkspaceId>,
        Option<loro::VersionVector>,
        Option<loro::VersionVector>,
    )>,
    entries: HashMap<DocumentId, PageEntry>,
    /// Requested roots and the exact events they must not outlive. An empty
    /// list means classification is waiting for the system document to open.
    pending_purges: HashMap<DocumentId, Vec<(PageKey, u64, koru_core::pages::deletion::EventId)>>,
}

impl PageRegistry {
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(crate) fn workspace_of(&self, document: DocumentId) -> Option<WorkspaceId> {
        self.entries.get(&document).map(|entry| entry.workspace)
    }

    pub(crate) fn session(&self, document: DocumentId) -> Option<&StoreSession> {
        self.entries
            .get(&document)
            .and_then(|entry| entry.session.as_ref())
    }
    /// Whether the registry still owns `id`'s fate — a document the
    /// workspace hands back rather than drops when a tab lets go of it.
    pub fn is_pending(&self, id: DocumentId) -> bool {
        self.entries.get(&id).is_some_and(PageEntry::owes)
    }

    /// The phase of `id`, if the registry knows it.
    pub fn phase(&self, id: DocumentId) -> Option<PagePhase> {
        self.entries.get(&id).map(|e| e.phase.clone())
    }

    /// The document the registry holds for `id` while no tab has it.
    #[cfg(test)]
    pub(crate) fn get_held(&self, id: DocumentId) -> Option<&WorkspaceDoc> {
        self.entries.get(&id).and_then(|e| e.held.as_ref())
    }
}

/// Where a page document's revisions live: the document's outbox directory.
fn document_dir(
    root: Option<&std::path::Path>,
    workspace: WorkspaceId,
    document: DocumentId,
) -> Option<PathBuf> {
    outbox::dir(
        root,
        explore::store_workspace(workspace),
        explore::store_document(document),
    )
}

/// A fresh token for the directory a revision is filled under.
fn part_token() -> String {
    DocumentId::new().to_storage()
}

/// The create-or-join a registration thread runs: seed the candidate when
/// this process started the document, then join its room. Every step is
/// safe to repeat — the seed answers an existing candidate with its bytes,
/// and a join is a join.
fn register(
    segment: &str,
    root: Option<&std::path::Path>,
    workspace: WorkspaceId,
    document: DocumentId,
    title: &str,
    seed: Option<Vec<u8>>,
) -> Result<Registration, String> {
    let store_workspace = explore::store_workspace(workspace);
    let store_document = explore::store_document(document);
    if let Some(initial_update) = seed {
        let client = match root {
            Some(root) => koru_api_client::Client::open_at(segment, root),
            None => koru_api_client::Client::open(segment),
        }
        .map_err(|e| e.to_string())?;
        let request_hash = koru_store_core::checksum(&initial_update);
        client
            .seed_document_with_candidate(
                store_workspace,
                title,
                koru_core::explore::KIND_DOCUMENT,
                None,
                None,
                store_document,
                &format!("page:{document}"),
                &request_hash,
                initial_update,
            )
            .map_err(|e| e.to_string())?;
    }
    let (session, snapshot) = StoreSession::join(segment, root, store_workspace, store_document)
        .map_err(|e| e.to_string())?;
    Ok(Registration { session, snapshot })
}

pub(crate) mod recovery;
mod workspace;
pub(crate) use recovery::classify_shared_revision;

/// Off-thread coverage input; no content export or publication authority.
pub(crate) struct PageCoverageRequest {
    pub workspace: koru_store_core::WorkspaceId,
    pub document: koru_store_core::DocumentId,
    pub branch_id: koru_store_core::local_pending::LocalPendingBranchId,
    pub version: loro::VersionVector,
    pub owned: Vec<(String, PathBuf)>,
}

#[cfg(test)]
pub(crate) mod tests;
