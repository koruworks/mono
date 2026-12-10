// SPDX-License-Identifier: MPL-2.0

//! Shared workspaces in this window: what the Store stated about each, and
//! what this member may therefore do there.
//!
//! **The identity comes from the Store, never from the manifest.** A shared
//! manifest is stamped with a format an older build reads as too new, and
//! this build's replica writes it only after
//! [`Manifest::accept_sharing`](koru_store_core::manifest::Manifest::accept_sharing)
//! is given the identity to expect. The manifest route states that identity,
//! from the Store's activation receipt, to a member admitted to read the
//! workspace (`SharedStanding`); [`adopt`] is the one place it is accepted.
//! A workspace the Store did not state as shared stays exactly as it was: a
//! stamped manifest with no statement behind it stays too new.
//!
//! **Standing belongs to a workspace, not to the window**, and is remembered
//! for as long as the window lives. A window shows documents from more than
//! one workspace — tabs kept across a switch, a document opened in place from
//! another — so every rule here applies to one workspace's rooms only. A
//! private workspace's document is never held, restored or dropped because of
//! another workspace's standing.
//!
//! **Opening never waits on a standing read.** A document of a workspace the
//! window has not asked about opens at once, writable, with its room
//! *deferred*: edits stay in the replica (and its outbox), nothing is sent.
//! The Store is asked off the event loop; the answer, normally one request
//! later, either lets the room send (private, or a member who writes) or holds
//! it and puts the document back to the Store's copy (a member who reads
//! only: what was typed in that moment was typed without the right to write).
//! A failed transport answer counts as private: the Store still enforces a
//! shared workspace's rules, and a room refusal asks again with bounded
//! retries. An explicit no-standing answer holds even without a cached
//! identity. What is remembered changes
//! when that workspace opens as the current one (the manifest route's
//! statement replaces it) and when one of its rooms is refused or stops (it
//! is asked again).
//!
//! **No network call on the event loop.** A local edit a member may not make
//! is refused at the source (`WorkspaceDoc::set_read_only`). Asking the Store
//! and putting a document back to its copy run on threads of their own,
//! bounded to one probe in flight per workspace, and are collected later.
//!
//! **A room that stops does not change a workspace's standing.** One
//! document's refusal (too new, a closed feature) is about that document; the
//! window asks the Store about the member, and only the answer changes the
//! state:
//!
//! | Store's answer to the probe | State |
//! | --- | --- |
//! | a statement, same identity, `may_write`, known role | `Writable` |
//! | a statement, same identity, no write permission or unknown role | `ReadOnly` |
//! | a statement of another identity, or none | `IdentityMismatch` |
//! | `forbidden` carrying a standing token (`not_a_member`, `no_longer_a_member`) | `Refused` |
//! | `forbidden` or `read_only` without one (vouching not current, no local member yet, a repository activated behind a cached one) | `Unconfirmed`, asked again at 1, 2, 4, 8, 16 s and then every 16 s while it lasts |
//! | anything else (unreachable, internal) | unchanged; asked again on the same schedule, five times |
//!
//! **Work held while the member could not write**, on the way back to
//! `Writable`: work held while `Unconfirmed` — the Store never said this
//! member lost standing — is sent. Work held in any state the Store stated
//! (`Refused`, `ReadOnly`, `IdentityMismatch`) was written without the right
//! to write, and is discarded: every document and the list are put back to
//! the Store's copy, off the event loop, before they write again, and the
//! system document is reopened. A stated denial remains remembered through
//! later transient probe errors; those cannot make denied work sendable.

use koru_store_core::local_read_publication::OwnCopyBasisV1;
use std::collections::HashSet;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use koru_api_client::{
    LocalPendingProbeReply, LocalPendingProbeRequest, ManifestRef, MemberRole, MembershipEnded,
    SharedStanding,
};
use koru_core::schema::WorkspaceDoc;
use koru_store_core::errors::{Code, Error};
use koru_store_core::ids::{DocumentId as StoreDocumentId, WorkspaceId as StoreWorkspaceId};
use koru_store_core::manifest::Manifest;

use crate::{Workspace, explore, store};

/// What this window may do in one shared workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shared {
    /// This member's role, as the Store last stated it.
    pub role: MemberRole,
    pub state: SharedState,
}

/// Whether, and why not, this window writes to a shared workspace. See the
/// module's table for what enters each state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SharedState {
    /// The Store states this member may write, and the manifest carries the
    /// identity it stated. Everything works as in a private workspace.
    Writable,
    /// The Store states this member may not write.
    ReadOnly,
    /// The manifest does not carry the identity the Store stated, or the
    /// Store stated another. Read-only, as a newer build's manifest is.
    IdentityMismatch,
    /// The Store refused this member in a way that can pass. Read-only and
    /// asked again until it answers.
    Unconfirmed {
        /// The last answer, as diagnostic text, not copy.
        reason: String,
    },
    /// The Store states this member has no standing: never a member, or
    /// removed. Read-only; left again if the Store later states standing.
    Refused {
        /// The refusal as the Store worded it. Diagnostic text, not copy.
        reason: String,
        /// The Store stated that this member's membership **ended** (left or
        /// removed): the manifest's ending, or the `no_longer_a_member`
        /// standing. False for a member this device never had, or a device
        /// the membership is not pinned to, which the Store refuses without
        /// saying anything ended.
        ended: bool,
    },
}

impl SharedState {
    /// Whether a member in this state may write.
    pub fn is_writable(&self) -> bool {
        matches!(self, Self::Writable)
    }

    /// Why this state does not write, for a read-only report; `None` while
    /// writable. Developer text, the same register as a schema refusal.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Writable => None,
            Self::ReadOnly => Some("this member reads this shared workspace and cannot change it"),
            Self::IdentityMismatch => {
                Some("this shared workspace does not carry the identity the store stated")
            }
            Self::Unconfirmed { .. } => {
                Some("asking the store whether this member may still write here")
            }
            Self::Refused { reason, .. } => Some(reason),
        }
    }
}

/// **Decide what a window may do in its current workspace from what the
/// Store stated**, accepting the manifest's identity if the statement names
/// it.
///
/// `None` means the Store said the workspace is private, and the manifest is
/// left exactly as it is — a stamp with no statement behind it keeps it too
/// new to write. A statement whose identity the manifest does not carry, or
/// cannot be read, answers [`SharedState::IdentityMismatch`] and leaves the
/// manifest unwritable; a role this build does not know answers
/// [`SharedState::ReadOnly`]. Nothing read from the manifest is ever used to
/// accept it.
pub fn adopt(manifest: &mut Manifest, stated: Option<&SharedStanding>) -> Option<Shared> {
    let stated = stated?;
    let state = match koru_api_client::accept_stated_sharing(manifest, stated) {
        Err(_) => SharedState::IdentityMismatch,
        Ok(()) => standing_of(stated),
    };
    Some(Shared {
        role: stated.role,
        state,
    })
}

/// What a readable statement allows, apart from the manifest.
///
/// A statement that the membership ended is a former member opening their
/// own copy: [`SharedState::Refused`], read-only, with the notice that it is
/// no longer shared, exactly as when the standing is lost while open.
fn standing_of(stated: &SharedStanding) -> SharedState {
    if stated.genesis_id().is_none() {
        SharedState::IdentityMismatch
    } else if let Some(ended) = stated.ended {
        SharedState::Refused {
            reason: format!("no longer a member: {ended:?}").to_lowercase(),
            ended: true,
        }
    } else if stated.may_write && stated.role != MemberRole::Unknown {
        SharedState::Writable
    } else {
        // **`ReadOnly` is settled, not polled**: a wanted edit re-asks only an
        // `Unconfirmed` or `Refused` standing. A promotion reaches an open
        // document only through a room's `RejoinSuggested`, which the Store
        // sends when it next writes a frame to that subscriber and the read
        // permit the room was joined under no longer holds (as after a role
        // change), not when the role changes. The session turns the notice
        // into a standing hint, and `notice_stopped_rooms` asks the Store.
        SharedState::ReadOnly
    }
}

/// Whether a held room of this workspace may rejoin when told to: the Store
/// states this member reads, and has said so in answer to a question asked
/// after the last notice.
fn follows(standing: &Standing) -> bool {
    matches!(
        standing.shared().map(|shared| &shared.state),
        Some(SharedState::ReadOnly)
    ) && standing.notice_settled()
}

/// A compare-only basis from an exact former Store statement.
pub fn stated_own_copy_basis(stated: &SharedStanding) -> Option<OwnCopyBasisV1> {
    let confirmed = !stated.may_write
        && stated.publication_basis.is_none()
        && matches!(
            stated.ended,
            Some(MembershipEnded::Left | MembershipEnded::Removed)
        );
    if confirmed {
        stated.own_copy_basis
    } else {
        None
    }
}

/// Whether a refusal states that this member's membership ended, as a
/// typed standing rather than prose.
fn ended_by(error: &Error) -> bool {
    error.standing() == Some(koru_store_core::shared_local::Standing::NO_LONGER_A_MEMBER)
}

/// The refusal's text without the code repeated in front of it: a local
/// client's detail already reads `forbidden: …`, and a bare one `forbidden: `.
fn reason_of(error: &Error) -> String {
    let code = error.code().as_str();
    let detail = error
        .message()
        .strip_prefix(code)
        .and_then(|rest| rest.strip_prefix(':'))
        .unwrap_or(error.message())
        .trim();
    if detail.is_empty() {
        code.to_owned()
    } else {
        format!("{code}: {detail}")
    }
}

/// Retries of an answer that is not about the member, and the first ones of
/// an `Unconfirmed` answer: at 1, 2, 4, 8 and 16 seconds.
const PROBE_RETRIES: u32 = 5;

/// How often an `Unconfirmed` workspace is asked once the first retries are
/// spent: there is always a next probe due while it lasts.
const UNCONFIRMED_EVERY: Duration = Duration::from_secs(16);

/// The least time between two probes a write attempt asks for.
const PROBE_SPACING: Duration = Duration::from_secs(10);

/// The least time between a probe and the next one a room's notice asks
/// for (a rejoin notice, a new socket under a held reader, a branch the
/// Store newly holds). The first notice after a quiet spell asks at once; a
/// Store that answers every join with another notice is asked at most this
/// often, not once per turn.
const NOTICE_SPACING: Duration = Duration::from_secs(2);

/// What asks the Store about a member's standing: `probe_pending` itself,
/// or a test's stand-in for it. Runs on the probe's own thread.
pub(crate) type Prober = std::sync::Arc<
    dyn Fn(
            &koru_api_client::Client,
            StoreWorkspaceId,
            Vec<koru_api_client::LocalPendingRegistration>,
        ) -> Result<LocalPendingProbeReply, Error>
        + Send
        + Sync,
>;

/// What this window knows about a workspace it has documents of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Known {
    /// Asked, not yet answered: its rooms are deferred.
    Pending,
    /// The Store said private, or could not say through a transport failure:
    /// permissive until a room refusal invalidates the cached answer.
    Private,
    /// The Store stated it shared.
    Shared(Shared),
}

/// One workspace's standing in this window, with the bookkeeping of asking
/// the Store about it. Kept for the window's life.
pub(crate) struct Standing {
    pub(crate) known: Known,
    manifest: Option<StoreDocumentId>,
    private_image_confirmed: bool,
    unavailable_resources: HashSet<StoreDocumentId>,
    listing_probe_pending: bool,
    own_copy_basis: Option<OwnCopyBasisV1>,
    attachment_epoch: u64,
    /// The identity the Store stated, compared with every later statement.
    identity: Option<(StoreDocumentId, String)>,
    basis: Option<koru_store_core::local_pending::LocalPublicationBasisV1>,
    /// A stated denial is not undone by a later transient probe failure.
    /// Held work must be restored before a future writable answer releases it.
    discard_on_recovery: bool,
    /// A client for the probe; the same Store every session here reaches.
    client: koru_api_client::Client,
    /// Rooms whose stop has been asked about, so a stop is asked about once.
    asked: HashSet<String>,
    /// Rooms started again after the Store confirmed the member, so a room
    /// that stops again is not restarted a second time.
    resumed: HashSet<String>,
    probe: Option<mpsc::Receiver<Result<LocalPendingProbeReply, Error>>>,
    /// How many probes have been started, and which one is in flight: a
    /// probe's number says whether it was asked after a notice.
    started: u64,
    probe_number: u64,
    retries: u32,
    next_probe: Option<Instant>,
    last_probe: Option<Instant>,
    /// **A room's notice is unanswered**: the number of the first probe
    /// whose answer may settle it, one started after the notice. Until a
    /// statement from such a probe arrives, the workspace's rooms stay
    /// deferred (a writer's is let go on a failed answer, unless the notice
    /// is a reconnect) and no held room rejoins: the notice may have been a
    /// removal.
    notice: Option<u64>,
    /// The open notice is, or includes, a new socket. Only a statement asked
    /// after it settles it, and a failed answer lets nothing go: the writer
    /// stays deferred, its typing kept and owed, and the Store is asked
    /// again on the retry schedule for as long as it does not answer.
    reconnect_notice: bool,
    /// **Pacing, for a writer.** A room's notice (not a reconnect) arrived
    /// while a question asked after the open notice was already in flight:
    /// that question's answer still settles the open notice, so notices
    /// faster than an answer cannot keep a writer's typing unsent, and the
    /// later notice is asked about afterwards, without holding the writer.
    followup: bool,
    adopting_manifest: bool,
    /// A view asked whether it may edit and was told no: ask the Store again
    /// at the next spacing, as a refused write would.
    edit_wanted: std::cell::Cell<bool>,
}

impl Standing {
    /// Restart a room once after a positive standing answer. Shared by open
    /// documents and the page registry, which can take ownership of a room.
    pub(crate) fn resume_session(&mut self, session: &mut store::StoreSession) {
        if session.stopped().is_some() && self.resumed.insert(session.room().to_owned()) {
            self.asked.remove(session.room());
            session.resume();
        }
    }

    fn new(known: Known, client: koru_api_client::Client) -> Self {
        Self {
            known,
            manifest: None,
            private_image_confirmed: false,
            unavailable_resources: HashSet::new(),
            listing_probe_pending: false,
            own_copy_basis: None,
            attachment_epoch: 0,
            identity: None,
            basis: None,
            discard_on_recovery: false,
            client,
            asked: HashSet::new(),
            resumed: HashSet::new(),
            probe: None,
            started: 0,
            probe_number: 0,
            retries: 0,
            next_probe: None,
            last_probe: None,
            notice: None,
            reconnect_notice: false,
            followup: false,
            adopting_manifest: false,
            edit_wanted: std::cell::Cell::new(false),
        }
    }

    fn shared(&self) -> Option<&Shared> {
        match &self.known {
            Known::Shared(shared) => Some(shared),
            _ => None,
        }
    }

    fn writable(&self) -> bool {
        self.shared()
            .is_none_or(|shared| shared.state.is_writable())
    }

    /// Ask again no sooner than the spacing after the last probe, unless a
    /// probe is already in flight or due.
    fn ask_soon(&mut self) {
        if self.probe.is_some() || self.next_probe.is_some() {
            return;
        }
        let now = Instant::now();
        self.next_probe = Some(
            self.last_probe
                .map_or(now, |last| (last + PROBE_SPACING).max(now)),
        );
    }

    /// Ask for an unanswered notice: no sooner than [`NOTICE_SPACING`]
    /// after the last probe started, and never later than a probe already
    /// due. Nothing while one is in flight: its answer, if it was asked
    /// before the notice, asks again.
    fn ask_for_notice(&mut self) {
        if self.probe.is_some() {
            return;
        }
        let now = Instant::now();
        let at = self
            .last_probe
            .map_or(now, |last| (last + NOTICE_SPACING).max(now));
        self.next_probe = Some(self.next_probe.map_or(at, |due| due.min(at)));
    }

    /// A probe is in flight from now: the bookkeeping `start_probe` keeps,
    /// apart from the thread, so a test can stand in the answer.
    fn begin_probe(&mut self, answer: mpsc::Receiver<Result<LocalPendingProbeReply, Error>>) {
        self.started += 1;
        self.probe_number = self.started;
        self.last_probe = Some(Instant::now());
        self.next_probe = None;
        self.probe = Some(answer);
    }

    /// Whether held rooms may rejoin: no notice is waiting for its answer.
    fn notice_settled(&self) -> bool {
        self.notice.is_none()
    }
}

/// How a session just opened in a workspace is to behave.
pub(crate) enum OpenAs {
    /// Private, or a member who writes: as before.
    Writable,
    /// A member who may not write: held, refusing edits at the source.
    Held,
    /// Not known yet: edits stay local until the Store answers.
    Deferred,
}

/// What a restore puts back.
enum Restored {
    Document(WorkspaceDoc),
    Manifest(Manifest),
}

/// A document or the list being put back to the Store's copy, off the event
/// loop.
pub(crate) struct Restore {
    /// `None` for the manifest.
    document: Option<koru_core::DocumentId>,
    workspace: StoreWorkspaceId,
    /// Lift the hold once the copy is in: the way back to `Writable`.
    release: bool,
    answer: mpsc::Receiver<Option<Restored>>,
    copy: Option<Restored>,
}

impl Workspace {
    fn pending_registrations(
        &self,
        workspace: StoreWorkspaceId,
    ) -> Vec<koru_api_client::LocalPendingRegistration> {
        let mut seen = HashSet::new();
        self.doc_sessions
            .values()
            .chain(self.manifest_session.iter())
            .chain(self.page_sessions())
            .chain(self.system.iter().flat_map(|system| system.sessions()))
            .filter(|session| session.workspace() == workspace)
            .filter_map(store::StoreSession::pending_registration)
            .filter(|registration| seen.insert(registration.branch_id))
            .collect()
    }

    fn observe_branch_states(&mut self, states: &[koru_api_client::LocalPendingBranchState]) {
        for session in self
            .doc_sessions
            .values_mut()
            .chain(self.manifest_session.iter_mut())
        {
            session.observe_branch_states(states);
        }
        self.observe_page_branch_states(states);
        if let Some(system) = &mut self.system {
            system.observe_branch_states(states);
        }
    }

    /// A newly opened accepted replica has no local branch to rebase. Configure
    /// it before replay or publish; shared legacy files remain separate.
    pub(crate) fn configure_opened_session(&self, session: &mut store::StoreSession) {
        session.set_recovery_sink(self.recovery.sink());
        if let Some(factory) = &self.revision_fs {
            session.set_revision_fs(factory.clone());
        }
        if let Some(standing) = self.standings.get(&session.workspace())
            && matches!(standing.known, Known::Shared(_))
        {
            session.configure_shared(standing.basis.as_ref(), true);
        }
    }

    /// The shared workspace this window has current, as the Store stated it,
    /// or `None` for a private workspace (and for no workspace).
    pub fn shared(&self) -> Option<&Shared> {
        let current = self.current?;
        self.standings
            .get(&explore::store_workspace(current))
            .and_then(Standing::shared)
    }

    /// The standing in any workspace this window holds documents of, or
    /// `None` for a private workspace or one not yet known.
    /// See `crate::testing::share_documents`.
    #[cfg(feature = "test-support")]
    pub(crate) fn hold_standing_for_tests(
        &mut self,
        workspace: StoreWorkspaceId,
        shared: Shared,
        client: koru_api_client::Client,
    ) {
        self.standings
            .insert(workspace, Standing::new(Known::Shared(shared), client));
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn remember_manifest_for_tests(
        &mut self,
        workspace: StoreWorkspaceId,
        manifest: StoreDocumentId,
    ) {
        if let Some(standing) = self.standings.get_mut(&workspace) {
            standing.manifest = Some(manifest);
        }
    }

    /// Whether this window has asked the Store about `workspace` again: a
    /// probe in flight or one scheduled. For host tests.
    #[cfg(feature = "test-support")]
    pub(crate) fn probe_asked_for_tests(&self, workspace: StoreWorkspaceId) -> bool {
        self.standings
            .get(&workspace)
            .is_some_and(|standing| standing.probe.is_some() || standing.next_probe.is_some())
    }

    /// Ask the Store about this member's standing in `workspace` at the next
    /// spacing, as a refused write would: after this member left from this
    /// device, so the copy goes read-only without waiting for a write to be
    /// refused. Nothing for a workspace this window holds no standing for.
    pub fn recheck_sharing(&mut self, workspace: koru_core::WorkspaceId) {
        if let Some(standing) = self.standings.get_mut(&explore::store_workspace(workspace)) {
            standing.ask_soon();
        }
    }

    pub fn shared_in(&self, workspace: koru_core::WorkspaceId) -> Option<&Shared> {
        self.standings
            .get(&explore::store_workspace(workspace))
            .and_then(Standing::shared)
    }

    /// The last known manifest document id for `workspace`, remembered across
    /// workspace switches so a retained tab can keep its workspace presence room.
    pub(crate) fn shared_manifest_id(
        &self,
        workspace: koru_core::WorkspaceId,
    ) -> Option<koru_store_core::ids::DocumentId> {
        self.standings
            .get(&explore::store_workspace(workspace))
            .and_then(|standing| standing.manifest)
    }

    /// The statement for this document's actual workspace, including a tab
    /// retained across a switch. This projection never probes or changes state.
    pub fn shared_for_document(&self, document: koru_core::DocumentId) -> Option<&Shared> {
        let workspace = self.document_workspace(document)?;
        self.standings.get(&workspace).and_then(Standing::shared)
    }

    /// Current shared task query scope as seen by this window. A notice
    /// keeps cached task rows hidden until the Store confirms the member.
    pub fn shared_task_read_epoch(&self, workspace: koru_core::WorkspaceId) -> Option<u64> {
        let standing = self.standings.get(&explore::store_workspace(workspace))?;
        if standing.notice.is_some() {
            return None;
        }
        match &standing.known {
            Known::Shared(shared)
                if matches!(shared.state, SharedState::Writable | SharedState::ReadOnly) =>
            {
                Some(standing.attachment_epoch)
            }
            _ => None,
        }
    }

    /// The render scope is confirmed without asking the Store on the frame
    /// thread. The inner identity is present only for a shared document.
    pub fn image_authority(
        &self,
        document: koru_core::DocumentId,
    ) -> Option<(koru_core::WorkspaceId, Option<[u8; 64]>)> {
        self.image_authority_in(self.document_workspace(document)?)
    }

    fn image_authority_in(
        &self,
        workspace: StoreWorkspaceId,
    ) -> Option<(koru_core::WorkspaceId, Option<[u8; 64]>)> {
        let genesis = match self.standings.get(&workspace) {
            Some(standing) if standing.notice.is_some() => return None,
            Some(standing) => match &standing.known {
                Known::Shared(shared)
                    if matches!(shared.state, SharedState::Writable | SharedState::ReadOnly) =>
                {
                    let (_, genesis) = standing.identity.as_ref()?;
                    Some(genesis.as_bytes().try_into().ok()?)
                }
                Known::Private if standing.private_image_confirmed => None,
                Known::Shared(_) | Known::Pending | Known::Private => return None,
            },
            None if self.store.is_none() => None,
            None => return None,
        };
        Some((
            koru_core::WorkspaceId::from_uuid(workspace.as_uuid()),
            genesis,
        ))
    }

    /// The Store positively stated this is the local former-member copy.
    /// A membership denial on its own never authorizes retained pixels.
    pub fn own_copy_identity(
        &self,
        workspace: StoreWorkspaceId,
    ) -> Option<([u8; 64], u64, OwnCopyBasisV1)> {
        let standing = self.standings.get(&workspace)?;
        if standing.notice.is_some()
            || !matches!(&standing.known, Known::Shared(shared) if matches!(shared.state, SharedState::Refused { ended: true, .. }))
        {
            return None;
        }
        let (_, genesis) = standing.identity.as_ref()?;
        Some((
            genesis.as_bytes().try_into().ok()?,
            standing.attachment_epoch,
            standing.own_copy_basis?,
        ))
    }

    pub fn own_copy_image_authority(
        &self,
        document: koru_core::DocumentId,
    ) -> Option<(koru_core::WorkspaceId, [u8; 64], u64, OwnCopyBasisV1)> {
        let workspace = self.document_workspace(document)?;
        let (genesis, epoch, basis) = self.own_copy_identity(workspace)?;
        Some((
            koru_core::WorkspaceId::from_uuid(workspace.as_uuid()),
            genesis,
            epoch,
            basis,
        ))
    }

    /// A changed membership statement or Store room notice invalidates
    /// queued preview replies, even when the genesis stays the same.
    pub fn attachment_access_epoch(&self, document: koru_core::DocumentId) -> Option<u64> {
        let (_, Some(_)) = self.image_authority(document)? else {
            return None;
        };
        self.standings
            .get(&self.document_workspace(document)?)
            .map(|standing| standing.attachment_epoch)
    }

    /// Captured Store authority for a deferred Writer attachment operation.
    pub fn attachment_write_basis(
        &self,
        document: koru_core::DocumentId,
    ) -> Option<koru_store_core::local_pending::LocalPublicationBasisV1> {
        self.attachment_basis_in(self.document_workspace(document)?)
    }

    pub fn attachment_basis_in(
        &self,
        workspace: StoreWorkspaceId,
    ) -> Option<koru_store_core::local_pending::LocalPublicationBasisV1> {
        let standing = self.standings.get(&workspace)?;
        if standing.notice.is_some()
            || !matches!(&standing.known, Known::Shared(shared) if shared.state == SharedState::Writable)
        {
            return None;
        }
        standing.basis.clone()
    }

    pub fn image_blobs_for_document(
        &self,
        document: koru_core::DocumentId,
    ) -> Option<store::StoreBlobs> {
        let workspace = self.document_workspace(document)?;
        Some(store::StoreBlobs::new(self.client.clone()?, workspace))
    }

    fn document_workspace(&self, document: koru_core::DocumentId) -> Option<StoreWorkspaceId> {
        self.doc_sessions
            .get(&document)
            .map(store::StoreSession::workspace)
            .or_else(|| {
                self.pages
                    .workspace_of(document)
                    .map(explore::store_workspace)
            })
            .or_else(|| self.current.map(explore::store_workspace))
    }

    /// Whether this window may write to the workspace it has current: always
    /// for a private one, and for a shared one only while writable.
    pub fn may_write(&self) -> bool {
        self.current
            .is_none_or(|current| self.writable_in(explore::store_workspace(current)))
            && !self
                .manifest_session
                .as_ref()
                .is_some_and(|session| session.is_held())
    }

    /// **May this document be edited now?** A cheap, synchronous answer for a
    /// view deciding whether to draw itself read-only, with no I/O. An open
    /// document answers from its own session and its own workspace's
    /// standing, an unopened one from the current workspace's.
    ///
    /// A `false` from a workspace waiting on the Store counts as the person
    /// trying to write: the Store is asked again at the next spacing, as a
    /// refused write asks it.
    pub fn may_edit(&self, document: koru_core::DocumentId) -> bool {
        let (may, standing) = self.editable(document);
        if !may && let Some(standing) = standing {
            standing.edit_wanted.set(true);
        }
        may
    }

    /// [`Self::may_edit`] without counting as the person trying to write:
    /// for anything that runs on every tick or every frame (keeping the
    /// listing's title in step, a view drawing itself read-only), which must
    /// not keep a refused window asking the Store.
    pub fn may_edit_quietly(&self, document: koru_core::DocumentId) -> bool {
        self.editable(document).0
    }

    fn editable(&self, document: koru_core::DocumentId) -> (bool, Option<&Standing>) {
        let owner = self
            .doc_sessions
            .get(&document)
            .or_else(|| self.pages.session(document));
        let (workspace, held) = match owner {
            Some(session) => (Some(session.workspace()), session.is_held()),
            None => (self.document_workspace(document), false),
        };
        let Some(standing) = workspace.and_then(|ws| self.standings.get(&ws)) else {
            return (!held, None);
        };
        let missing_page_owner = owner.is_none()
            && self.pages.workspace_of(document).is_some()
            && matches!(standing.known, Known::Shared(_));
        (
            !held && !missing_page_owner && standing.writable(),
            Some(standing),
        )
    }

    /// Why this window may not write to `workspace`, if it may not.
    pub(crate) fn shared_reason_in(&self, workspace: StoreWorkspaceId) -> Option<&str> {
        self.standings
            .get(&workspace)
            .and_then(Standing::shared)
            .and_then(|shared| shared.state.reason())
    }

    /// Whether a workspace's sessions may write: a private workspace, or one
    /// not yet known, always; a shared one while writable.
    pub(crate) fn writable_in(&self, workspace: StoreWorkspaceId) -> bool {
        self.standings
            .get(&workspace)
            .is_none_or(Standing::writable)
    }

    /// The refusal a write to the current workspace answers when it may not
    /// write. Returned before anything changes.
    pub(crate) fn require_writable(&mut self) -> Result<(), Error> {
        match self.current {
            Some(current) => self.require_writable_in(explore::store_workspace(current)),
            None => Ok(()),
        }?;
        if self
            .manifest_session
            .as_ref()
            .is_some_and(|session| session.is_held())
        {
            return Err(Error::new(
                Code::Forbidden,
                "the workspace list is being restored before it can be changed",
            ));
        }
        Ok(())
    }

    /// The refusal a write to `document` answers when it may not be edited.
    pub(crate) fn require_editable(
        &mut self,
        document: koru_core::DocumentId,
    ) -> Result<(), Error> {
        match self.doc_sessions.get(&document).map(|s| s.workspace()) {
            Some(workspace) => self.require_writable_in(workspace),
            None => self.require_writable(),
        }
    }

    /// The refusal for a write to `workspace`, and — while the Store's answer
    /// is outstanding or refused — a reason to ask it again, at most every
    /// ten seconds.
    pub(crate) fn require_writable_in(&mut self, workspace: StoreWorkspaceId) -> Result<(), Error> {
        let Some(standing) = self.standings.get_mut(&workspace) else {
            return Ok(());
        };
        let Some(shared) = standing.shared() else {
            return Ok(());
        };
        let refusal = match &shared.state {
            SharedState::Writable => return Ok(()),
            SharedState::ReadOnly => Error::new(
                Code::Forbidden,
                "this member reads this shared workspace and cannot change it",
            ),
            SharedState::IdentityMismatch => Error::new(
                Code::SchemaTooNew,
                "this shared workspace does not carry the identity the store stated",
            ),
            SharedState::Unconfirmed { reason } => Error::new(
                Code::Forbidden,
                format!("asking the store whether this member may still write here ({reason})"),
            ),
            SharedState::Refused { reason, .. } => Error::new(
                Code::Forbidden,
                format!("the store no longer accepts this member's changes ({reason})"),
            ),
        };
        if matches!(
            shared.state,
            SharedState::Unconfirmed { .. } | SharedState::Refused { .. }
        ) {
            standing.ask_soon();
        }
        Err(refusal)
    }

    /// Record what the Store stated about the workspace just opened as the
    /// current one. Replaces what was known, and keeps a probe in flight.
    pub(crate) fn record_standing(
        &mut self,
        workspace: StoreWorkspaceId,
        shared: Option<Shared>,
        stated: Option<&SharedStanding>,
        client: &koru_api_client::Client,
    ) {
        let previous = self
            .standings
            .get(&workspace)
            .and_then(Standing::shared)
            .map(|shared| shared.state.clone());
        let next = shared.as_ref().map(|shared| shared.state.clone());
        let manifest = self
            .manifest_session
            .as_ref()
            .filter(|session| session.workspace() == workspace)
            .map(|session| session.document());
        let standing = self
            .standings
            .entry(workspace)
            .or_insert_with(|| Standing::new(Known::Pending, client.clone()));
        if let Some(manifest) = manifest {
            standing.manifest = Some(manifest);
        }
        standing.private_image_confirmed = shared.is_none() && stated.is_none();
        standing.unavailable_resources = stated
            .into_iter()
            .flat_map(|standing| standing.unavailable_resources.iter().copied())
            .collect();
        let previous_former = standing.own_copy_basis;
        standing.own_copy_basis = stated.and_then(stated_own_copy_basis);
        if previous_former != standing.own_copy_basis {
            standing.attachment_epoch = standing.attachment_epoch.wrapping_add(1);
        }
        match (shared, stated) {
            (Some(shared), Some(stated)) => {
                standing.discard_on_recovery |= matches!(
                    shared.state,
                    SharedState::ReadOnly
                        | SharedState::IdentityMismatch
                        | SharedState::Refused { .. }
                );
                standing.known = Known::Shared(shared);
                standing.identity = Some((stated.governance, stated.genesis.clone()));
                standing.basis = stated.publication_basis.clone();
            }
            _ => {
                standing.known = Known::Private;
                standing.identity = None;
                standing.basis = None;
            }
        }
        // Called after the new current manifest and rooms are installed.
        // Kept tabs still need the same hold/recovery transition as a probe.
        if let Some(next) = next {
            if next.is_writable() {
                if let Some(previous) = previous.filter(|state| !state.is_writable()) {
                    let discard = standing.discard_on_recovery
                        || !matches!(previous, SharedState::Unconfirmed { .. });
                    if let Known::Shared(shared) = &mut standing.known {
                        shared.state = previous;
                    }
                    self.leave_for_writable(workspace, discard);
                }
            } else {
                self.hold_rooms(
                    workspace,
                    matches!(next, SharedState::ReadOnly | SharedState::IdentityMismatch),
                );
            }
        }
    }

    /// How a session just opened in `workspace` behaves: from what is known,
    /// and for a workspace not known yet, deferred while the Store is asked
    /// off the event loop. Never a request on this thread.
    pub(crate) fn open_as(
        &mut self,
        workspace: StoreWorkspaceId,
        client: &koru_api_client::Client,
    ) -> OpenAs {
        let waker = self.waker.clone();
        let branches = self.pending_registrations(workspace);
        let prober = self.prober();
        let standing = self.standings.entry(workspace).or_insert_with(|| {
            let mut standing = Standing::new(Known::Pending, client.clone());
            standing.next_probe = Some(Instant::now());
            standing
        });
        if standing.known == Known::Pending {
            if standing.probe.is_none() && standing.next_probe.is_some() {
                start_probe(workspace, standing, branches, waker, prober);
            }
            return OpenAs::Deferred;
        }
        if standing.writable() {
            // A notice is waiting for its answer: the rooms already open
            // wait deferred, and one opened now waits with them, or it would
            // send before the Store has said this member still writes. The
            // answer, or a failed one, lets them all go together; the
            // question is made sure of, so the wait always has an end.
            if standing.notice.is_some() {
                standing.ask_for_notice();
                return OpenAs::Deferred;
            }
            OpenAs::Writable
        } else {
            OpenAs::Held
        }
    }

    /// One turn of the shared-workspace rules, before anything publishes:
    /// collect probe and restore answers, notice rooms that stopped, start
    /// what is due. Free for a window with nothing remembered. Never waits on
    /// the network. Returns whether a document changed under a view.
    pub(crate) fn tick_shared(&mut self) -> bool {
        if self.standings.is_empty() && self.restores.is_empty() {
            return false;
        }
        self.reconcile_publications();
        let mut changed = self.poll_restores();
        self.notice_stopped_rooms();
        let workspaces: Vec<StoreWorkspaceId> = self.standings.keys().copied().collect();
        for workspace in workspaces {
            changed |= self.tick_standing(workspace);
        }
        self.reconcile_publications();
        changed |= self.finish_recoveries();
        // A system room adopted since the last turn is held too.
        let writable = self.may_write();
        let recovering = self
            .current
            .map(explore::store_workspace)
            .and_then(|workspace| self.standings.get(&workspace))
            .is_some_and(|standing| standing.discard_on_recovery);
        if let Some(system) = &mut self.system {
            if !writable {
                system.hold();
            } else if recovering && !system.needs_clean_restore() {
                // A lazy system read may have opened while the manifest
                // restore still held workspace writes. Once that completes,
                // its fresh Store copy may write under the confirmed role.
                system.release();
            }
        }
        self.clear_completed_recoveries();
        changed
    }

    /// Reconcile each live replica once, using its own workspace's statement.
    /// Remembered private workspaces add no scans or timers of their own.
    fn reconcile_publications(&mut self) {
        let mut restore = Vec::new();
        for (id, session) in &mut self.doc_sessions {
            let workspace = session.workspace();
            let Some(standing) = self.standings.get(&workspace) else {
                continue;
            };
            let Some(shared) = standing.shared() else {
                continue;
            };
            session.configure_shared(standing.basis.as_ref(), false);
            if matches!(
                shared.state,
                SharedState::ReadOnly | SharedState::Refused { .. } | SharedState::IdentityMismatch
            ) {
                session.observe_denied();
            }
            let doc = if self.active == Some(*id) {
                Some(&mut self.ws)
            } else {
                self.others.get_mut(id)
            };
            let Some(doc) = doc else {
                continue;
            };
            if !shared.state.is_writable() || session.needs_clean_restore() {
                session.hold(doc);
                doc.set_read_only(true);
            }
            // A member who reads keeps following when the room asks to be
            // rejoined, once the Store has answered that it still reads; a
            // refused, mismatched or unconfirmed one does not.
            if follows(standing) {
                session.follow(doc);
            }
            // A readable replica whose positions were retired (a writer
            // demoted to Viewer while the document is open) is restored too:
            // the trusted clean restore is what lets it show a caret again,
            // without the person reopening the document.
            if session.clean_restore_due(
                shared.state.is_writable(),
                matches!(shared.state, SharedState::ReadOnly),
            ) {
                restore.push((Some(*id), workspace, shared.state.is_writable()));
            }
        }
        if let (Some(session), Some(manifest)) = (&mut self.manifest_session, &self.manifest) {
            let workspace = session.workspace();
            if let Some(standing) = self.standings.get(&workspace)
                && let Some(shared) = standing.shared()
            {
                session.configure_shared(standing.basis.as_ref(), false);
                if matches!(
                    shared.state,
                    SharedState::ReadOnly
                        | SharedState::Refused { .. }
                        | SharedState::IdentityMismatch
                ) {
                    session.observe_denied();
                }
                if !shared.state.is_writable() || session.needs_clean_restore() {
                    session.hold(manifest);
                }
                if follows(standing) {
                    session.follow(manifest);
                }
                if session.needs_clean_restore()
                    && (shared.state.is_writable() || session.is_stranded())
                {
                    restore.push((None, workspace, shared.state.is_writable()));
                }
            }
        }
        let mut reopen_system = false;
        if let Some(workspace) = self.current.map(explore::store_workspace)
            && let Some(standing) = self.standings.get(&workspace)
            && let Some(shared) = standing.shared()
            && let Some(system) = &mut self.system
        {
            let candidate = system
                .needs_local_identity()
                .then(|| {
                    self.manifest_session.as_ref().map(|manifest| {
                        manifest.unprovenanced_candidate(koru_store_core::ids::DocumentId::new())
                    })
                })
                .flatten();
            let denied = matches!(
                shared.state,
                SharedState::ReadOnly | SharedState::Refused { .. } | SharedState::IdentityMismatch
            );
            system.configure_shared(standing.basis.as_ref(), denied, candidate);
            if system.needs_clean_restore() {
                system.hold();
                reopen_system = shared.state.is_writable() && system.ready_to_restore();
            }
            if follows(standing) {
                system.follow();
            }
        }
        let reading: Vec<StoreWorkspaceId> = self
            .standings
            .iter()
            .filter(|(_, standing)| follows(standing))
            .map(|(workspace, _)| *workspace)
            .collect();
        for workspace in reading {
            self.follow_pages_in(workspace);
        }
        if reopen_system {
            if let Some(system) = self.system.take() {
                self.closing.extend(system.into_closing());
            }
            self.tags_changed = true;
            self.lists_changed = true;
        }
        for (document, workspace, release) in restore {
            self.start_restore(document, workspace, release);
        }
    }

    fn tick_standing(&mut self, workspace: StoreWorkspaceId) -> bool {
        // Notice settlement changes pixel visibility even when the same member
        // keeps the same role. A local reply must repaint without a peer event.
        let previous_images = (
            self.image_authority_in(workspace),
            self.own_copy_identity(workspace),
        );
        // A private workspace with nothing in flight costs one lookup.
        if self.standings.get(&workspace).is_some_and(|s| {
            s.known == Known::Private && s.probe.is_none() && s.next_probe.is_none()
        }) {
            return false;
        }
        let mut changed = false;
        let answer = self
            .standings
            .get(&workspace)
            .and_then(|standing| standing.probe.as_ref())
            .and_then(|probe| match probe.try_recv() {
                Ok(answer) => Some(answer),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Err(Error::new(
                    Code::Internal,
                    "the standing probe ended without answering",
                ))),
            });
        if let Some(answer) = answer {
            let mut asked_after_notice = false;
            if let Some(standing) = self.standings.get_mut(&workspace) {
                standing.probe = None;
                asked_after_notice = standing
                    .notice
                    .is_some_and(|first| standing.probe_number >= first);
            }
            let statement = match answer {
                Ok(reply) => {
                    self.observe_branch_states(&reply.branches);
                    match reply.refusal {
                        Some(failure) => Err(refusal_error(failure)),
                        None => Ok(reply.sharing),
                    }
                }
                Err(error) => Err(error),
            };
            // A statement says something about the member; a failure to
            // answer says nothing, and settles no notice.
            let stated = match &statement {
                Ok(_) => true,
                Err(error) => {
                    koru_store_core::local_pending::states_authoritative_denial(error)
                        || matches!(error.code(), Code::Forbidden | Code::ReadOnly)
                }
            };
            let settles = stated && asked_after_notice;
            changed |= self.apply_statement(workspace, statement, settles);
            if let Some(standing) = self.standings.get_mut(&workspace) {
                if settles || standing.known == Known::Private {
                    standing.notice = None;
                    standing.reconnect_notice = false;
                    // A notice paced behind this answer is asked about now,
                    // and the writer, just let go, is not held for it.
                    if std::mem::take(&mut standing.followup)
                        && standing.known != Known::Private
                        && standing.writable()
                    {
                        standing.notice = Some(standing.started + 1);
                        standing.ask_for_notice();
                    }
                } else if stated && standing.notice.is_some() {
                    // Asked before the notice: it cannot say what the
                    // notice was. Ask again.
                    standing.ask_for_notice();
                }
            }
        }
        // A view told it may not edit asks the Store again, spaced.
        if let Some(standing) = self.standings.get_mut(&workspace)
            && standing.edit_wanted.replace(false)
            && matches!(
                standing.shared().map(|s| &s.state),
                Some(SharedState::Unconfirmed { .. } | SharedState::Refused { .. })
            )
        {
            standing.ask_soon();
        }
        // While writable, the current manifest must keep carrying the
        // identity it was accepted with.
        let current = self.current.map(explore::store_workspace) == Some(workspace);
        if current
            && self.standings.get(&workspace).is_some_and(|standing| {
                !standing.adopting_manifest
                    && standing
                        .shared()
                        .is_some_and(|shared| shared.state.is_writable())
            })
            && self
                .manifest
                .as_ref()
                .is_some_and(|manifest| !manifest.is_writable())
        {
            changed |= self.enter(workspace, SharedState::IdentityMismatch);
        }
        if let Some(standing) = self.standings.get_mut(&workspace)
            && standing.probe.is_none()
            && std::mem::take(&mut standing.listing_probe_pending)
        {
            standing.ask_soon();
        }
        let waker = self.waker.clone();
        let due = self.standings.get(&workspace).is_some_and(|standing| {
            standing.probe.is_none() && standing.next_probe.is_some_and(|at| at <= Instant::now())
        });
        if due {
            let branches = self.pending_registrations(workspace);
            let prober = self.prober();
            let standing = self.standings.get_mut(&workspace).unwrap();
            start_probe(workspace, standing, branches, waker, prober);
        }
        changed
            || previous_images
                != (
                    self.image_authority_in(workspace),
                    self.own_copy_identity(workspace),
                )
    }

    /// The test's stand-in for asking the Store, if it installed one.
    fn prober(&self) -> Option<Prober> {
        #[cfg(test)]
        {
            self.probe_for_tests.clone()
        }
        #[cfg(not(test))]
        {
            None
        }
    }

    /// A room stop invalidates even a cached private answer: another window
    /// may have shared it, or the first probe may have failed transiently.
    /// Scan held sessions once per turn, not once per remembered workspace.
    /// A healthy private workspace schedules no request and no timer.
    fn notice_stopped_rooms(&mut self) {
        let sessions = self
            .doc_sessions
            .values()
            .chain(self.page_sessions())
            .chain(self.manifest_session.iter())
            .chain(self.system.iter().flat_map(|system| system.sessions()));
        // Collect only new stops before mutating the disjoint standing map.
        let stopped: Vec<_> = sessions
            .filter_map(|session| {
                let hint = session.take_standing_hint();
                let reconnect = session.take_reconnect_hint() && hint;
                let unseen_stop = session.stopped().is_some()
                    && self
                        .standings
                        .get(&session.workspace())
                        .is_some_and(|standing| {
                            standing.known != Known::Pending
                                && !standing.asked.contains(session.room())
                        });
                (hint || unseen_stop).then(|| {
                    (
                        session.workspace(),
                        session.room().to_owned(),
                        hint,
                        reconnect,
                        unseen_stop,
                    )
                })
            })
            .collect();
        let mut defer = HashSet::new();
        for (workspace, room, hint, reconnect, unseen_stop) in stopped {
            if let Some(standing) = self.standings.get_mut(&workspace) {
                // Only a stop is asked about once. A hint is not a stop: were
                // it recorded, this room's later refusal would never be asked
                // about, and the window would stay writable over a stopped room.
                if unseen_stop {
                    standing.asked.insert(room);
                }
                standing.retries = 0;
                if hint {
                    // A writer's room notice arriving while a question asked
                    // after the open notice is in flight is paced behind
                    // it: that answer settles the open notice, and this one
                    // is asked about afterwards. Anything else, a reconnect
                    // always, is settled only by a probe started after this
                    // point; one in flight was asked before, and its answer
                    // asks again.
                    let covered = standing.probe.is_some()
                        && standing
                            .notice
                            .is_some_and(|first| standing.probe_number >= first);
                    if covered && !reconnect && standing.writable() {
                        standing.followup = true;
                    } else {
                        standing.attachment_epoch = standing.attachment_epoch.wrapping_add(1);
                        standing.notice = Some(standing.started + 1);
                        standing.reconnect_notice |= reconnect;
                        standing.ask_for_notice();
                    }
                    defer.insert(workspace);
                }
                if unseen_stop && standing.probe.is_none() {
                    standing.next_probe = Some(Instant::now());
                }
            }
        }
        for workspace in defer {
            self.defer_rooms(workspace);
        }
    }

    /// A stated denial remains sticky until every held room has finished
    /// recovery. Scheduling a restore is not completion: another transient
    /// probe can arrive while its snapshot is still on the way.
    fn clear_completed_recoveries(&mut self) {
        if !self.standings.values().any(|standing| {
            standing.discard_on_recovery
                && standing
                    .shared()
                    .is_some_and(|shared| shared.state.is_writable())
        }) {
            return;
        }
        let held: HashSet<_> = self
            .doc_sessions
            .values()
            .chain(self.page_sessions())
            .chain(self.manifest_session.iter())
            .chain(self.system.iter().flat_map(|system| system.sessions()))
            .filter(|session| session.is_held())
            .map(|session| session.workspace())
            .collect();
        for (workspace, standing) in &mut self.standings {
            if standing
                .shared()
                .is_some_and(|shared| shared.state.is_writable())
                && !held.contains(workspace)
            {
                standing.discard_on_recovery = false;
            }
        }
    }

    /// Request local listing metadata after a received Manifest change.
    pub(crate) fn refresh_local_listing_status(&mut self) {
        if let Some(workspace) = self.current.map(explore::store_workspace)
            && let Some(standing) = self.standings.get_mut(&workspace)
            && standing.shared().is_some()
        {
            standing.listing_probe_pending = true;
            if standing.probe.is_none() {
                standing.ask_soon();
            }
        }
    }

    /// Resources the current workspace lists without usable local bytes.
    pub fn unavailable_listed_resources(&self) -> impl Iterator<Item = koru_core::DocumentId> + '_ {
        self.current
            .and_then(|workspace| self.standings.get(&explore::store_workspace(workspace)))
            .into_iter()
            .flat_map(|standing| standing.unavailable_resources.iter().copied())
            .map(explore::koru_document)
    }

    /// When the next standing probe is due, if one is scheduled: the clock a
    /// quiet window sleeps on. A probe in flight wakes the window itself.
    pub(crate) fn next_shared_due(&self) -> Option<Instant> {
        self.standings
            .values()
            .filter(|standing| standing.probe.is_none())
            .filter_map(|standing| standing.next_probe)
            .chain(
                self.doc_sessions
                    .values()
                    .chain(self.manifest_session.iter())
                    .chain(self.page_sessions())
                    .chain(self.system.iter().flat_map(|system| system.sessions()))
                    .filter_map(store::StoreSession::next_pending_due),
            )
            .min()
    }

    /// Act on what the Store said. See the module's table.
    #[cfg(test)]
    fn apply_answer(
        &mut self,
        workspace: StoreWorkspaceId,
        answer: Result<ManifestRef, Error>,
    ) -> bool {
        self.apply_statement(workspace, answer.map(|reference| reference.sharing), false)
    }

    /// `settles`: the answer is a statement from a probe started after the
    /// workspace's unanswered notice, so the rooms the notice deferred may
    /// send again. The caller clears the notice.
    fn apply_statement(
        &mut self,
        workspace: StoreWorkspaceId,
        answer: Result<Option<SharedStanding>, Error>,
        settles: bool,
    ) -> bool {
        let Some(standing) = self.standings.get_mut(&workspace) else {
            return false;
        };
        let noticed = standing.notice.is_some();
        // Keep authority failures diagnosable without logging names or content.
        // In particular a transport error must never be mistaken for a removal.
        match &answer {
            Ok(Some(stated)) if stated.ended.is_some() => tracing::warn!(
                %workspace, ended = ?stated.ended, role = ?stated.role,
                "shared standing: Store reports membership ended"
            ),
            Err(error) if koru_store_core::local_pending::states_authoritative_denial(error) => {
                tracing::warn!(
                    %workspace, code = error.code().as_str(), standing = ?error.standing(),
                    "shared standing: Store authoritatively refused access"
                )
            }
            _ => {}
        }
        // A workspace not known yet, or believed private: the first answer
        // decides what it is.
        if standing.shared().is_none() {
            let was_pending = standing.known == Known::Pending;
            match answer {
                Ok(Some(stated)) => {
                    let state = standing_of(&stated);
                    standing.identity = Some((stated.governance, stated.genesis.clone()));
                    standing.basis = stated.publication_basis.clone();
                    standing.own_copy_basis = stated_own_copy_basis(&stated);
                    standing.unavailable_resources =
                        stated.unavailable_resources.iter().copied().collect();
                    standing.known = Known::Shared(Shared {
                        role: stated.role,
                        state: state.clone(),
                    });
                    standing.adopting_manifest = self.current.map(explore::store_workspace)
                        == Some(workspace)
                        && self.manifest.is_some();
                    self.undefer(workspace);
                    if !state.is_writable() {
                        self.standings
                            .get_mut(&workspace)
                            .unwrap()
                            .discard_on_recovery = true;
                        // Typed while the answer was on its way, by a member
                        // who may not write: held, and put back.
                        self.hold_rooms(workspace, true);
                    } else {
                        self.resume_stopped(workspace);
                    }
                    return true;
                }
                Err(error)
                    if koru_store_core::local_pending::states_authoritative_denial(&error) =>
                {
                    standing.known = Known::Shared(Shared {
                        role: MemberRole::Unknown,
                        state: SharedState::Refused {
                            reason: reason_of(&error),
                            ended: ended_by(&error),
                        },
                    });
                    standing.discard_on_recovery = true;
                    self.undefer(workspace);
                    self.hold_rooms(workspace, false);
                    return true;
                }
                // Private, or no answer: as before. The Store still enforces
                // a shared workspace's rules, and a refusal asks again.
                other => {
                    let confirmed = other.is_ok();
                    let image_changed = standing.private_image_confirmed != confirmed;
                    standing.private_image_confirmed = confirmed;
                    standing.known = Known::Private;
                    // A healthy private open never polls. A failed reply is
                    // not evidence that cached private pixels may be shown.
                    if !confirmed {
                        standing.retries += 1;
                        standing.next_probe = (standing.retries <= PROBE_RETRIES).then(|| {
                            Instant::now() + Duration::from_secs(1 << (standing.retries - 1))
                        });
                    }
                    // A private room is never held, so nothing waits on the
                    // notice; it may send again.
                    if was_pending || noticed {
                        self.undefer(workspace);
                    }
                    return image_changed;
                }
            }
        }
        let leaving = standing.shared().map(|s| s.state.clone());
        let previous_member = standing.basis.clone();
        let previous_former = standing.own_copy_basis;
        let previous_role = standing.shared().map(|shared| shared.role);
        let mut availability_changed = false;
        let next = match answer {
            Ok(sharing) => match (&standing.identity, sharing) {
                (None, Some(stated)) => {
                    let state = standing_of(&stated);
                    standing.identity = Some((stated.governance, stated.genesis.clone()));
                    standing.basis = stated.publication_basis.clone();
                    standing.own_copy_basis = stated_own_copy_basis(&stated);
                    let unavailable: HashSet<_> =
                        stated.unavailable_resources.iter().copied().collect();
                    availability_changed = standing.unavailable_resources != unavailable;
                    standing.unavailable_resources = unavailable;
                    if let Known::Shared(shared) = &mut standing.known {
                        shared.role = stated.role;
                    }
                    Some(state)
                }
                (Some(identity), Some(stated))
                    if stated.governance == identity.0 && stated.genesis == identity.1 =>
                {
                    standing.basis = stated.publication_basis.clone();
                    standing.own_copy_basis = stated_own_copy_basis(&stated);
                    let unavailable: HashSet<_> =
                        stated.unavailable_resources.iter().copied().collect();
                    availability_changed = standing.unavailable_resources != unavailable;
                    standing.unavailable_resources = unavailable;
                    if let Known::Shared(shared) = &mut standing.known {
                        shared.role = stated.role;
                    }
                    Some(standing_of(&stated))
                }
                _ => Some(SharedState::IdentityMismatch),
            },
            Err(error) if koru_store_core::local_pending::states_authoritative_denial(&error) => {
                standing.own_copy_basis = None;
                Some(SharedState::Refused {
                    reason: reason_of(&error),
                    ended: ended_by(&error),
                })
            }
            // About this member, and able to pass: hold and keep asking.
            Err(error) if matches!(error.code(), Code::Forbidden | Code::ReadOnly) => {
                standing.retries += 1;
                let wait = if standing.retries <= PROBE_RETRIES {
                    Duration::from_secs(1 << (standing.retries - 1))
                } else {
                    UNCONFIRMED_EVERY
                };
                standing.next_probe = Some(Instant::now() + wait);
                Some(SharedState::Unconfirmed {
                    reason: reason_of(&error),
                })
            }
            // Not an answer about the member: nothing changes; ask again a
            // bounded number of times (always, while unconfirmed).
            Err(_) => {
                standing.retries += 1;
                // A held workspace's open notice keeps asking too: its rooms
                // wait deferred and unjoined for an answer, and no later
                // notice can reach a room that is not joined.
                let keeps_asking = matches!(leaving, Some(SharedState::Unconfirmed { .. }))
                    || (standing.notice.is_some()
                        && (!standing.writable() || standing.reconnect_notice));
                standing.next_probe = if standing.retries <= PROBE_RETRIES {
                    Some(Instant::now() + Duration::from_secs(1 << (standing.retries - 1)))
                } else {
                    keeps_asking.then(|| Instant::now() + UNCONFIRMED_EVERY)
                };
                None
            }
        };
        let Some(next) = next else {
            // No answer about the member. A writer keeps writing after a
            // room's notice; after a reconnect it stays deferred, as a held
            // room does, its notice open, until a statement from the retries
            // above: the membership may have ended while the socket was down.
            if noticed
                && self
                    .standings
                    .get(&workspace)
                    .is_some_and(|standing| standing.writable() && !standing.reconnect_notice)
            {
                self.undefer(workspace);
            }
            return false;
        };
        // A statement asked before the notice cannot settle it: the rooms
        // stay deferred until one asked after it arrives.
        if settles {
            self.undefer(workspace);
        }
        let authority_changed = self.standings.get_mut(&workspace).is_some_and(|standing| {
            let changed = leaving.as_ref() != Some(&next)
                || previous_member != standing.basis
                || previous_former != standing.own_copy_basis
                || previous_role != standing.shared().map(|shared| shared.role);
            if changed {
                standing.attachment_epoch = standing.attachment_epoch.wrapping_add(1);
            }
            changed
        });
        if next.is_writable() {
            if let Some(standing) = self.standings.get_mut(&workspace) {
                standing.retries = 0;
                standing.next_probe = None;
            }
            // Still writable: the room that stopped was about its own
            // document. Start it once more; a second stop leaves it stopped.
            if matches!(leaving, Some(SharedState::Writable)) {
                self.resume_stopped(workspace);
                return authority_changed || availability_changed;
            }
            // Held only while unconfirmed: the Store never said this member
            // lost standing, so what waited is sent. Anything else the Store
            // stated: written without the right to write, so discarded.
            let discard = self
                .standings
                .get(&workspace)
                .is_some_and(|s| s.discard_on_recovery)
                || !matches!(leaving, Some(SharedState::Unconfirmed { .. }));
            return self.leave_for_writable(workspace, discard);
        }
        self.enter(workspace, next) || authority_changed || availability_changed
    }

    /// Enter a state in which `workspace` is not written: hold every one of
    /// its rooms and refuse edits in its documents at the source. A document
    /// left holding work the Store did not confirm is put back to the
    /// Store's copy when the state is one the Store stated and it still
    /// serves this member.
    fn enter(&mut self, workspace: StoreWorkspaceId, state: SharedState) -> bool {
        let restore = matches!(state, SharedState::ReadOnly | SharedState::IdentityMismatch);
        if let Some(Known::Shared(shared)) =
            self.standings.get_mut(&workspace).map(|s| &mut s.known)
        {
            if shared.state == state {
                return false;
            }
            shared.state = state;
        }
        if let Some(standing) = self.standings.get_mut(&workspace) {
            standing.discard_on_recovery |= matches!(
                standing.shared().map(|s| &s.state),
                Some(
                    SharedState::ReadOnly
                        | SharedState::IdentityMismatch
                        | SharedState::Refused { .. }
                )
            );
        }
        self.hold_rooms(workspace, restore);
        true
    }

    /// Hold every room of `workspace` and make its documents refuse edits;
    /// with `restore`, put each document holding unconfirmed work back to the
    /// Store's copy.
    fn hold_rooms(&mut self, workspace: StoreWorkspaceId, restore: bool) {
        let basis = self
            .standings
            .get(&workspace)
            .and_then(|standing| standing.basis.clone());
        let denied = self
            .standings
            .get(&workspace)
            .is_some_and(|standing| standing.discard_on_recovery);
        let current = self.current.map(explore::store_workspace) == Some(workspace);
        if current {
            if let (Some(session), Some(manifest)) = (&mut self.manifest_session, &self.manifest) {
                session.configure_shared(basis.as_ref(), false);
                if denied {
                    session.observe_denied();
                }
                session.hold(manifest);
            }
            if let Some(system) = &mut self.system {
                let candidate = system
                    .needs_local_identity()
                    .then(|| {
                        self.manifest_session.as_ref().map(|manifest| {
                        manifest.unprovenanced_candidate(koru_store_core::ids::DocumentId::new())
                    })
                    })
                    .flatten();
                system.configure_shared(basis.as_ref(), denied, candidate);
                system.hold();
            }
        }
        let mut stranded = Vec::new();
        if let Some(active) = self.active
            && let Some(session) = self.doc_sessions.get_mut(&active)
            && session.workspace() == workspace
        {
            session.configure_shared(basis.as_ref(), false);
            if denied {
                session.observe_denied();
            }
            session.hold(&self.ws);
            self.ws.set_read_only(true);
            if session.is_stranded() {
                stranded.push(active);
            }
        }
        for (id, doc) in self.others.iter_mut() {
            if let Some(session) = self.doc_sessions.get_mut(id)
                && session.workspace() == workspace
            {
                session.configure_shared(basis.as_ref(), false);
                if denied {
                    session.observe_denied();
                }
                session.hold(doc);
                doc.set_read_only(true);
                if session.is_stranded() {
                    stranded.push(*id);
                }
            }
        }
        self.hold_pages_in(workspace);
        if restore {
            for document in stranded {
                self.start_restore(Some(document), workspace, false);
            }
        }
        self.entries_changed = true;
    }

    /// Let every deferred room of `workspace` send.
    fn undefer(&mut self, workspace: StoreWorkspaceId) {
        for session in self.doc_sessions.values_mut() {
            if session.workspace() == workspace {
                session.set_deferred(false);
            }
        }
        self.undefer_pages_in(workspace);
        if self.current.map(explore::store_workspace) == Some(workspace) {
            if let Some(session) = &mut self.manifest_session {
                session.set_deferred(false);
            }
            if let Some(system) = &mut self.system {
                system.set_deferred(false);
            }
        }
    }

    fn defer_rooms(&mut self, workspace: StoreWorkspaceId) {
        for session in self
            .doc_sessions
            .values_mut()
            .filter(|session| session.workspace() == workspace)
        {
            session.set_deferred(true);
        }
        self.defer_pages_in(workspace);
        if self.current.map(explore::store_workspace) == Some(workspace) {
            if let Some(session) = &mut self.manifest_session {
                session.set_deferred(true);
            }
            if let Some(system) = &mut self.system {
                system.set_deferred(true);
            }
        }
    }

    /// The Store states this member may write `workspace` again. With
    /// `discard`, every held document and the list are first put back to the
    /// Store's copy (off the event loop) and only then let write, and the
    /// system document is reopened; without it, holds are lifted at once and
    /// what waited goes out. A room that had stopped is started once more.
    fn leave_for_writable(&mut self, workspace: StoreWorkspaceId, discard: bool) -> bool {
        let Some(Known::Shared(shared)) = self.standings.get_mut(&workspace).map(|s| &mut s.known)
        else {
            return false;
        };
        if shared.state.is_writable() {
            return false;
        }
        shared.state = SharedState::Writable;
        let current = self.current.map(explore::store_workspace) == Some(workspace);
        let held: Vec<koru_core::DocumentId> = self
            .doc_sessions
            .iter()
            .filter(|(_, session)| session.workspace() == workspace && session.is_held())
            .map(|(id, _)| *id)
            .collect();
        if discard {
            for document in held {
                if self.active == Some(document) || self.others.contains_key(&document) {
                    self.start_restore(Some(document), workspace, true);
                    // The restore may not start now, or may fetch nothing:
                    // the release it owes is kept until it happens.
                    self.awaiting_release.insert(document);
                } else if let Some(session) = self.doc_sessions.get_mut(&document) {
                    session.release();
                }
            }
            if current {
                if self.manifest_session.as_ref().is_some_and(|s| s.is_held()) {
                    self.start_restore(None, workspace, true);
                }
                // Reopened from the Store on the next read: nothing of what
                // was held there survives.
                // The per-turn reconciliation retains System until exact
                // capture and the original branch's terminal SQL hold finish.
                if let Some(system) = &mut self.system {
                    system.hold();
                }
                self.tags_changed = true;
                self.lists_changed = true;
            }
            self.release_pages_in(workspace, true);
        } else {
            for document in held {
                self.release_document(workspace, document);
            }
            if current {
                if let Some(session) = &mut self.manifest_session {
                    session.release();
                }
                self.resume_once(workspace, None);
                if let Some(system) = &mut self.system {
                    system.release();
                }
            }
            self.release_pages_in(workspace, false);
        }
        self.entries_changed = true;
        true
    }

    /// **Finish the way back to writable for an open document the restore
    /// never reached.** `leave_for_writable` asks for each held document's
    /// Store copy and lifts the hold when the copy is swapped in. That swap
    /// is not certain: the restore starts only for a branch the Store
    /// reports held and preserved, and a fetch can fail. A replica with
    /// nothing of its own that the Store lets publish again (a member made
    /// Viewer and then given a writing role, with the page open throughout)
    /// has no restore coming at all: its branch is answered *pending*, not
    /// *held*, and nothing else lifted the hold. The workspace then said
    /// writable while that page refused every edit until it was reopened
    /// (acceptance round 2, 2026-11-27).
    ///
    /// Each turn, for each such document still held in a workspace still
    /// writable: wait while a restore is in flight or due (a held branch is
    /// restored by `reconcile_publications`), while it holds work the Store
    /// never confirmed, and while the Store has not answered for its branch;
    /// otherwise lift the hold. A replica read-only for another reason (a
    /// purged document held until its tab closes) is never listed here.
    fn finish_recoveries(&mut self) -> bool {
        if self.awaiting_release.is_empty() {
            return false;
        }
        let mut changed = false;
        for document in std::mem::take(&mut self.awaiting_release) {
            let Some(session) = self.doc_sessions.get(&document) else {
                continue;
            };
            let workspace = session.workspace();
            // Released by its restore, or held again by a newer statement,
            // which starts its own recovery when it ends.
            if !session.is_held() || !self.writable_in(workspace) {
                continue;
            }
            let restoring = self.restores.iter().any(|restore| {
                restore.document == Some(document) && restore.workspace == workspace
            });
            let unanswered =
                session.pending_registration().is_some() && !session.branch_may_publish();
            if restoring || session.needs_clean_restore() || session.is_stranded() || unanswered {
                self.awaiting_release.insert(document);
                continue;
            }
            self.release_document(workspace, document);
            changed = true;
        }
        changed
    }

    /// Let one held document write again, and start its room once more if it
    /// had stopped.
    fn release_document(&mut self, workspace: StoreWorkspaceId, document: koru_core::DocumentId) {
        if let Some(session) = self.doc_sessions.get_mut(&document) {
            session.release();
        }
        if self.active == Some(document) {
            self.ws.set_read_only(false);
        } else if let Some(doc) = self.others.get_mut(&document) {
            doc.set_read_only(false);
        }
        self.resume_once(workspace, Some(document));
    }

    /// Start once more every stopped room of `workspace`, after the Store
    /// confirmed the member.
    fn resume_stopped(&mut self, workspace: StoreWorkspaceId) {
        let stopped: Vec<koru_core::DocumentId> = self
            .doc_sessions
            .iter()
            .filter(|(_, s)| s.workspace() == workspace && s.stopped().is_some())
            .map(|(id, _)| *id)
            .collect();
        for document in stopped {
            self.resume_once(workspace, Some(document));
        }
        self.resume_pages_in(workspace);
        if self.current.map(explore::store_workspace) == Some(workspace) {
            self.resume_once(workspace, None);
            if let Some(system) = &mut self.system {
                system.release();
            }
        }
    }

    /// Start a stopped room once after the Store confirmed the member: the
    /// manifest's for `None`. A room that stops again is asked about again,
    /// once, and stays stopped.
    fn resume_once(
        &mut self,
        workspace: StoreWorkspaceId,
        document: Option<koru_core::DocumentId>,
    ) {
        let session = match document {
            Some(document) => self.doc_sessions.get_mut(&document),
            None => self.manifest_session.as_mut(),
        };
        let Some(session) = session else {
            return;
        };
        if session.stopped().is_none() {
            return;
        }
        let Some(standing) = self.standings.get_mut(&workspace) else {
            return;
        };
        standing.resume_session(session);
    }

    /// Fetch the Store's copy of a document (or of the list, for `None`) on
    /// a thread of its own — three tries, a second apart at most — and swap
    /// it in on a later turn.
    fn start_restore(
        &mut self,
        document: Option<koru_core::DocumentId>,
        workspace: StoreWorkspaceId,
        release: bool,
    ) {
        let session = match document {
            Some(document) => self.doc_sessions.get_mut(&document),
            None => self.manifest_session.as_mut(),
        };
        let Some(session) = session else {
            return;
        };
        let preserved = match document {
            Some(id) if self.active == Some(id) => session.ready_to_restore(&self.ws),
            Some(id) => self
                .others
                .get(&id)
                .is_some_and(|doc| session.ready_to_restore(doc)),
            None => self
                .manifest
                .as_ref()
                .is_some_and(|doc| session.ready_to_restore(doc)),
        };
        if !preserved {
            return;
        }
        if self
            .restores
            .iter()
            .any(|restore| restore.document == document && restore.workspace == workspace)
        {
            return;
        }
        let identity = self
            .standings
            .get(&workspace)
            .and_then(|standing| standing.identity.clone());
        let client = session.client().clone();
        let store_document = session.document();
        let waker = self.waker.clone();
        let (send, answer) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("koru-shared-restore".into())
            .spawn(move || {
                let mut copy = None;
                for attempt in 0..3u32 {
                    if attempt > 0 {
                        std::thread::sleep(Duration::from_millis(250 << attempt));
                    }
                    let Ok(bytes) = client.snapshot(workspace, store_document) else {
                        continue;
                    };
                    copy = match document {
                        Some(_) => WorkspaceDoc::from_snapshot(&bytes).ok().map(|mut doc| {
                            doc.set_read_only(true);
                            Restored::Document(doc)
                        }),
                        None => Manifest::from_snapshot(&bytes)
                            .ok()
                            .and_then(|mut manifest| {
                                if let Some((governance, genesis)) = &identity {
                                    let stated = SharedStanding {
                                        governance: *governance,
                                        genesis: genesis.clone(),
                                        role: MemberRole::Unknown,
                                        may_write: false,
                                        unavailable_resources: Vec::new(),
                                        own_copy_basis: None,
                                        publication_basis: None,
                                        ended: None,
                                    };
                                    koru_api_client::accept_stated_sharing(&mut manifest, &stated)
                                        .ok()?;
                                }
                                Some(Restored::Manifest(manifest))
                            }),
                    };
                    if copy.is_some() {
                        break;
                    }
                }
                let _ = send.send(copy);
                if let Some(waker) = waker {
                    waker.wake_worker();
                }
            });
        if spawned.is_ok() {
            self.restores.push(Restore {
                document,
                workspace,
                release,
                answer,
                copy: None,
            });
        }
    }

    /// Swap in every restored copy that arrived, for a room still held, and
    /// rejoin its room at the copy's version so it is complete and keeps
    /// following: what the old replica took in while the copy was on its
    /// way is handed over again by the Store. A copy that could not be
    /// fetched leaves the replica as it was, held, and reported as holding
    /// unsent work.
    fn poll_restores(&mut self) -> bool {
        let mut changed = false;
        let mut pending = Vec::with_capacity(self.restores.len());
        for mut restore in std::mem::take(&mut self.restores) {
            let copy = if let Some(copy) = restore.copy.take() {
                Some(copy)
            } else {
                match restore.answer.try_recv() {
                    Ok(copy) => copy,
                    Err(mpsc::TryRecvError::Empty) => {
                        pending.push(restore);
                        continue;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => None,
                }
            };
            let Some(copy) = copy else {
                continue;
            };
            let preserved = match restore.document {
                Some(id) => self.doc_sessions.get_mut(&id).is_some_and(|session| {
                    if self.active == Some(id) {
                        session.ready_to_restore(&self.ws)
                    } else {
                        self.others
                            .get(&id)
                            .is_some_and(|doc| session.ready_to_restore(doc))
                    }
                }),
                None => self.manifest_session.as_mut().is_some_and(|session| {
                    self.manifest
                        .as_ref()
                        .is_some_and(|doc| session.ready_to_restore(doc))
                }),
            };
            if !preserved {
                restore.copy = Some(copy);
                pending.push(restore);
                continue;
            }
            changed |= self.swap_in(restore, copy);
        }
        // Restores started while swapping are kept too.
        pending.append(&mut self.restores);
        self.restores = pending;
        changed
    }

    fn swap_in(&mut self, restore: Restore, copy: Restored) -> bool {
        match (restore.document, copy) {
            (Some(document), Restored::Document(mut copy)) => {
                let writable = self.writable_in(restore.workspace);
                let Some(session) = self.doc_sessions.get_mut(&document) else {
                    return false;
                };
                if !session.is_held() || session.workspace() != restore.workspace {
                    return false;
                }
                copy.enable_undo();
                session.accept_restored_snapshot(&copy, writable);
                let _ = session.rejoin_at(&copy);
                session.release_stranded();
                if self.active == Some(document) {
                    self.ws = copy;
                } else if let Some(doc) = self.others.get_mut(&document) {
                    *doc = copy;
                } else {
                    return false;
                }
                if restore.release && self.writable_in(restore.workspace) {
                    self.release_document(restore.workspace, document);
                }
                true
            }
            (None, Restored::Manifest(manifest)) => {
                let current = self.current.map(explore::store_workspace) == Some(restore.workspace);
                let writable = self.writable_in(restore.workspace);
                let Some(session) = self.manifest_session.as_mut() else {
                    return false;
                };
                if !current || !session.is_held() {
                    return false;
                }
                session.accept_restored_snapshot(&manifest, writable);
                let _ = session.rejoin_at(&manifest);
                session.release_stranded();
                self.manifest = Some(manifest);
                if let Some(standing) = self.standings.get_mut(&restore.workspace) {
                    standing.adopting_manifest = false;
                }
                if restore.release && self.writable_in(restore.workspace) {
                    if let Some(session) = &mut self.manifest_session {
                        session.release();
                    }
                    self.resume_once(restore.workspace, None);
                }
                self.entries_changed = true;
                false
            }
            _ => false,
        }
    }
}

/// Ask the Store, on a thread of its own, what this member may do in
/// `workspace`. One in flight per workspace: the caller checks.
fn start_probe(
    workspace: StoreWorkspaceId,
    standing: &mut Standing,
    branches: Vec<koru_api_client::LocalPendingRegistration>,
    waker: Option<store::link::Waker>,
    prober: Option<Prober>,
) {
    let client = standing.client.clone();
    let identity = standing.identity.clone();
    let (send, receive) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("koru-shared-standing".into())
        .spawn(move || {
            let answer = match prober {
                Some(prober) => prober(&client, workspace, branches),
                None => probe_pending(&client, workspace, branches).map(|mut reply| {
                    if let Some(identity) = identity.as_ref()
                        && reply.sharing.is_none()
                        && reply
                            .refusal
                            .clone()
                            .is_some_and(|refusal| ended_by(&refusal_error(refusal)))
                        && let Ok(manifest) = client.manifest_ref(workspace)
                    {
                        confirm_probe_former(&mut reply, identity, manifest);
                    }
                    reply
                }),
            };
            let _ = send.send(answer);
            if let Some(waker) = waker {
                waker.wake_worker();
            }
        });
    if spawned.is_ok() {
        standing.begin_probe(receive);
    } else {
        standing.last_probe = Some(Instant::now());
        standing.next_probe = None;
    }
}

fn confirm_probe_former(
    reply: &mut LocalPendingProbeReply,
    expected: &(StoreDocumentId, String),
    manifest: ManifestRef,
) {
    let Some(stated) = manifest.sharing.filter(|stated| {
        stated_own_copy_basis(stated).is_some()
            && stated.governance == expected.0
            && stated.genesis == expected.1
    }) else {
        return;
    };
    // Branches were observed and held by the current-only probe. The
    // retained manifest contributes display standing only.
    reply.sharing = Some(stated);
    reply.refusal = None;
}

fn refusal_error(failure: koru_api_client::Failure) -> Error {
    let code = Code::ALL
        .iter()
        .copied()
        .find(|code| code.as_str() == failure.code)
        .unwrap_or(Code::Internal);
    Error::new(code, format!("{}: {}", failure.code, failure.message))
        .with_standing(failure.standing)
}

fn probe_pending(
    client: &koru_api_client::Client,
    workspace: StoreWorkspaceId,
    branches: Vec<koru_api_client::LocalPendingRegistration>,
) -> Result<LocalPendingProbeReply, Error> {
    let status = client.store().status()?;
    if !status
        .capabilities
        .iter()
        .any(|capability| capability == koru_store_core::local_pending::CAPABILITY)
    {
        // A private workspace on an older Store keeps its existing read path.
        // Shared sessions will remain held until the required capability exists.
        return client
            .manifest_ref(workspace)
            .map(|reference| LocalPendingProbeReply {
                sharing: reference.sharing,
                branches: Vec::new(),
                refusal: None,
            });
    }
    let mut combined = LocalPendingProbeReply {
        sharing: None,
        branches: Vec::new(),
        refusal: None,
    };
    let empty = Vec::new();
    let chunks: Vec<_> = if branches.is_empty() {
        vec![empty.as_slice()]
    } else {
        branches
            .chunks(koru_store_core::local_pending::MAX_PROBE_BRANCHES)
            .collect()
    };
    let mut denied = false;
    for chunk in &chunks {
        let reply = client.store().probe_local_pending(
            workspace,
            &LocalPendingProbeRequest {
                branches: chunk.to_vec(),
            },
        )?;
        denied |= reply
            .sharing
            .as_ref()
            .is_some_and(|standing| !standing.may_write)
            || reply.refusal.clone().is_some_and(|failure| {
                koru_store_core::local_pending::states_authoritative_denial(&refusal_error(failure))
            });
        combined.sharing = reply.sharing;
        combined.branches.extend(reply.branches);
        if reply.refusal.is_some() {
            combined.refusal = reply.refusal;
        }
    }
    // A denial observed between bounded chunks belongs to every active branch
    // in this workspace. Persist that observation before returning it to UI.
    if denied && chunks.len() > 1 {
        combined.branches.clear();
        for chunk in chunks {
            let branches = chunk
                .iter()
                .cloned()
                .map(|mut branch| {
                    branch.observed_held = true;
                    branch
                })
                .collect();
            let reply = client
                .store()
                .probe_local_pending(workspace, &LocalPendingProbeRequest { branches })?;
            combined.branches.extend(reply.branches);
        }
    }
    Ok(combined)
}

#[cfg(test)]
mod tests;
