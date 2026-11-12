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
//! **Standing belongs to a workspace, not to the window.** A window shows
//! documents from more than one workspace — tabs kept across a switch, a
//! document opened in place from another workspace — so every rule here is
//! applied per workspace, to that workspace's sessions only. A private
//! workspace's document is never held, restored or dropped because of
//! another workspace's standing; a shared workspace's state never depends on
//! which workspace is current. A document from a workspace the window has not
//! asked about yet is asked about once, when it opens, over the same HTTP
//! client the open already uses.
//!
//! **No network call on the event loop.** A local edit a member may not make
//! is refused at the source (`WorkspaceDoc::set_read_only`), so there is
//! nothing to undo afterwards. What does need the Store — asking what this
//! member may do after a room stops, and putting a document back to the
//! Store's copy after a member loses write access — runs on a thread of its
//! own, bounded, and its answer is collected on a later turn.
//!
//! | [`SharedState`] | Entered when | Writes | Rooms |
//! | --- | --- | --- | --- |
//! | `Writable` | the Store states the member may write (at open, or answering a probe) | as private | as private |
//! | `ReadOnly` | the Store states the member may not write: a Viewer, a credential without the edit scope, a role this build does not know, or a demotion while open | refused before anything changes | held: nothing published, buffered or replayed; documents refuse edits at the source; a document holding refused work is restored from the Store off the event loop |
//! | `IdentityMismatch` | the manifest does not carry the stated identity, stops carrying it, or a probe states another or none | refused | held, restored as `ReadOnly` |
//! | `Unconfirmed` | a room of a writable workspace stopped or was refused, until the Store answers; or the Store's answer could be transient | refused | held; asked again at 1, 2, 4, 8 and 16 s, then on the next write attempt or room stop |
//! | `Refused` | the Store states the member has no standing: never a member, or removed | refused | held, nothing restored (the Store will not serve the copy); asked again on a write attempt, at most every 10 s, and left if the Store states standing again |

use std::collections::HashSet;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use koru_api_client::{ManifestRef, MemberRole, SharedStanding};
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
    /// A room stopped or was refused and the Store has not yet said why, or
    /// answered in a way that can pass. Read-only until it says.
    Unconfirmed {
        /// The last answer, as diagnostic text, not copy.
        reason: String,
    },
    /// The Store states this member has no standing: never a member, or
    /// removed. Read-only; left again if the Store later states standing.
    Refused {
        /// The refusal as the Store worded it. Diagnostic text, not copy.
        reason: String,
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
            Self::Refused { reason } => Some(reason),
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
fn standing_of(stated: &SharedStanding) -> SharedState {
    if stated.genesis_id().is_none() {
        SharedState::IdentityMismatch
    } else if stated.may_write && stated.role != MemberRole::Unknown {
        SharedState::Writable
    } else {
        SharedState::ReadOnly
    }
}

/// How many times an answer that can pass is asked again before the window
/// waits for a write attempt or a room stop: at 1, 2, 4, 8 and 16 seconds.
const PROBE_RETRIES: u32 = 5;

/// The least time between two probes a write attempt asks for.
const PROBE_SPACING: Duration = Duration::from_secs(10);

/// One shared workspace's standing in this window, with the bookkeeping of
/// asking the Store about it.
pub(crate) struct Standing {
    pub(crate) shared: Shared,
    /// The identity the Store stated when this window learned of the
    /// workspace, compared with every later statement.
    identity: (StoreDocumentId, String),
    /// A client for the probe; the same Store every session here reaches.
    client: koru_api_client::Client,
    /// Rooms whose stop has been asked about, so a stop is asked about once.
    asked: HashSet<String>,
    /// Rooms started again after the Store confirmed the member, so a room
    /// that stops again is not restarted a second time.
    resumed: HashSet<String>,
    probe: Option<mpsc::Receiver<Result<ManifestRef, Error>>>,
    retries: u32,
    next_probe: Option<Instant>,
    last_probe: Option<Instant>,
}

impl Standing {
    pub(crate) fn new(
        shared: Shared,
        stated: &SharedStanding,
        client: koru_api_client::Client,
    ) -> Self {
        Self {
            shared,
            identity: (stated.governance, stated.genesis.clone()),
            client,
            asked: HashSet::new(),
            resumed: HashSet::new(),
            probe: None,
            retries: 0,
            next_probe: None,
            last_probe: None,
        }
    }
}

/// A document being put back to the Store's copy, off the event loop.
pub(crate) struct Restore {
    document: koru_core::DocumentId,
    answer: mpsc::Receiver<Option<WorkspaceDoc>>,
}

impl Workspace {
    /// The shared workspace this window has current, as the Store stated it,
    /// or `None` for a private workspace (and for no workspace).
    pub fn shared(&self) -> Option<&Shared> {
        let current = self.current?;
        self.standings
            .get(&explore::store_workspace(current))
            .map(|standing| &standing.shared)
    }

    /// The standing in any workspace this window holds documents of, or
    /// `None` for a private workspace or one it has not asked about.
    pub fn shared_in(&self, workspace: koru_core::WorkspaceId) -> Option<&Shared> {
        self.standings
            .get(&explore::store_workspace(workspace))
            .map(|standing| &standing.shared)
    }

    /// Whether this window may write to the workspace it has current: always
    /// for a private one, and for a shared one only while writable.
    pub fn may_write(&self) -> bool {
        self.current
            .is_none_or(|current| self.writable_in(explore::store_workspace(current)))
    }

    /// **May this document be edited now?** A cheap, synchronous answer for a
    /// view deciding whether to draw itself read-only: an open document
    /// answers from its own session and its own workspace's standing, an
    /// unopened one from the current workspace's. No I/O.
    pub fn may_edit(&self, document: koru_core::DocumentId) -> bool {
        match self.doc_sessions.get(&document) {
            Some(session) => !session.is_held() && self.writable_in(session.workspace()),
            None => self.may_write(),
        }
    }

    /// Why this window may not write to `workspace`, if it may not.
    pub(crate) fn shared_reason_in(&self, workspace: StoreWorkspaceId) -> Option<&str> {
        self.standings
            .get(&workspace)
            .and_then(|standing| standing.shared.state.reason())
    }

    /// Whether a workspace's sessions may write: a private workspace, or one
    /// not asked about, always; a shared one while writable.
    pub(crate) fn writable_in(&self, workspace: StoreWorkspaceId) -> bool {
        self.standings
            .get(&workspace)
            .is_none_or(|standing| standing.shared.state.is_writable())
    }

    /// The refusal a write to the current workspace answers when it may not
    /// write. Returned before anything changes.
    pub(crate) fn require_writable(&mut self) -> Result<(), Error> {
        match self.current {
            Some(current) => self.require_writable_in(explore::store_workspace(current)),
            None => Ok(()),
        }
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
        let refusal = match &standing.shared.state {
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
                format!("asking the store whether this member may still write here: {reason}"),
            ),
            SharedState::Refused { reason } => Error::new(
                Code::Forbidden,
                format!("the store no longer accepts this member's changes: {reason}"),
            ),
        };
        if matches!(
            standing.shared.state,
            SharedState::Unconfirmed { .. } | SharedState::Refused { .. }
        ) && standing.probe.is_none()
            && standing.next_probe.is_none()
        {
            let now = Instant::now();
            standing.next_probe = Some(
                standing
                    .last_probe
                    .map_or(now, |last| (last + PROBE_SPACING).max(now)),
            );
        }
        Err(refusal)
    }

    /// When the next standing probe is due, if one is scheduled: the clock a
    /// quiet window sleeps on. A probe in flight wakes the window itself.
    pub(crate) fn next_shared_due(&self) -> Option<Instant> {
        self.standings
            .values()
            .filter(|standing| standing.probe.is_none())
            .filter_map(|standing| standing.next_probe)
            .min()
    }

    /// Learn whether `workspace` is shared before a document of it is used,
    /// when it is not the current workspace and has not been asked about.
    /// One HTTP read, on the open path that already fetched the document.
    pub(crate) fn learn_standing(
        &mut self,
        workspace: StoreWorkspaceId,
        client: &koru_api_client::Client,
    ) -> Result<(), Error> {
        if self.standings.contains_key(&workspace) || self.known_private.contains(&workspace) {
            return Ok(());
        }
        match client.manifest_ref(workspace)?.sharing {
            None => {
                self.known_private.insert(workspace);
            }
            Some(stated) => {
                let shared = Shared {
                    role: stated.role,
                    state: standing_of(&stated),
                };
                self.standings
                    .insert(workspace, Standing::new(shared, &stated, client.clone()));
            }
        }
        Ok(())
    }

    /// One turn of the shared-workspace rules, before anything publishes:
    /// collect probe and restore answers, notice rooms that stopped, start
    /// what is due. Free for a window with no shared workspace: one empty
    /// map. Never waits on the network. Returns whether a document changed
    /// under a view.
    pub(crate) fn tick_shared(&mut self) -> bool {
        if self.standings.is_empty() && self.restores.is_empty() {
            return false;
        }
        let mut changed = self.poll_restores();
        let workspaces: Vec<StoreWorkspaceId> = self.standings.keys().copied().collect();
        for workspace in workspaces {
            changed |= self.tick_standing(workspace);
        }
        // A system room adopted since the last turn is held too.
        if !self.may_write()
            && let Some(system) = &mut self.system
        {
            system.hold();
        }
        changed
    }

    fn tick_standing(&mut self, workspace: StoreWorkspaceId) -> bool {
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
            if let Some(standing) = self.standings.get_mut(&workspace) {
                standing.probe = None;
            }
            changed |= self.apply_answer(workspace, answer);
        }
        let Some(standing) = self.standings.get(&workspace) else {
            return changed;
        };
        if standing.shared.state.is_writable() {
            let current = self.current.map(explore::store_workspace) == Some(workspace);
            if current
                && self
                    .manifest
                    .as_ref()
                    .is_some_and(|manifest| !manifest.is_writable())
            {
                changed |= self.enter(workspace, SharedState::IdentityMismatch);
                return changed;
            }
            let stopped: Vec<(String, String)> = self
                .sessions_in(workspace)
                .into_iter()
                .filter_map(|session| {
                    let why = session.refused().or(session.stopped())?;
                    (!standing.asked.contains(session.room()))
                        .then(|| (session.room().to_owned(), why.to_owned()))
                })
                .collect();
            if let Some((_, reason)) = stopped.first().cloned() {
                if let Some(standing) = self.standings.get_mut(&workspace) {
                    standing
                        .asked
                        .extend(stopped.into_iter().map(|(room, _)| room));
                    standing.retries = 0;
                    standing.next_probe = Some(Instant::now());
                }
                changed |= self.enter(workspace, SharedState::Unconfirmed { reason });
            }
        }
        let due = self.standings.get(&workspace).is_some_and(|standing| {
            standing.probe.is_none() && standing.next_probe.is_some_and(|at| at <= Instant::now())
        });
        if due {
            self.start_probe(workspace);
        }
        changed
    }

    /// Every session of `workspace` this window holds: its manifest and
    /// system rooms when it is current, and its documents wherever they are
    /// shown.
    fn sessions_in(&self, workspace: StoreWorkspaceId) -> Vec<&store::StoreSession> {
        let current = self.current.map(explore::store_workspace) == Some(workspace);
        let mut sessions: Vec<&store::StoreSession> = self
            .doc_sessions
            .values()
            .filter(|session| session.workspace() == workspace)
            .collect();
        if current {
            sessions.extend(self.manifest_session.iter());
            if let Some(system) = &self.system {
                sessions.extend(system.sessions());
            }
        }
        sessions
    }

    /// Ask the Store, on a thread of its own, what this member may do.
    fn start_probe(&mut self, workspace: StoreWorkspaceId) {
        let Some(standing) = self.standings.get_mut(&workspace) else {
            return;
        };
        let client = standing.client.clone();
        let waker = self.waker.clone();
        let (send, receive) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("koru-shared-standing".into())
            .spawn(move || {
                let _ = send.send(client.manifest_ref(workspace));
                if let Some(waker) = waker {
                    waker.wake();
                }
            });
        standing.last_probe = Some(Instant::now());
        standing.next_probe = None;
        if spawned.is_ok() {
            standing.probe = Some(receive);
        }
    }

    /// Act on what the Store said about this member. See the module's table.
    fn apply_answer(
        &mut self,
        workspace: StoreWorkspaceId,
        answer: Result<ManifestRef, Error>,
    ) -> bool {
        let Some(standing) = self.standings.get_mut(&workspace) else {
            return false;
        };
        let next = match answer {
            Ok(reference) => match reference.sharing {
                Some(stated)
                    if stated.governance == standing.identity.0
                        && stated.genesis == standing.identity.1 =>
                {
                    standing.shared.role = stated.role;
                    standing_of(&stated)
                }
                _ => SharedState::IdentityMismatch,
            },
            Err(error) if koru_store_core::shared_local::states_no_standing(&error) => {
                SharedState::Refused {
                    reason: error.to_string(),
                }
            }
            Err(error) => {
                // An answer that can pass: retry with a bound, then wait for
                // the person to try again or another room to stop.
                standing.retries += 1;
                standing.next_probe = (standing.retries <= PROBE_RETRIES)
                    .then(|| Instant::now() + Duration::from_secs(1 << (standing.retries - 1)));
                SharedState::Unconfirmed {
                    reason: error.to_string(),
                }
            }
        };
        if next.is_writable() {
            standing.retries = 0;
            standing.next_probe = None;
            return self.leave_for_writable(workspace);
        }
        self.enter(workspace, next)
    }

    /// Enter a state in which `workspace` is not written: hold every one of
    /// its rooms, refuse edits in its documents at the source, and restore
    /// from the Store any document left holding work it will not send, when
    /// the Store still serves this member. Another workspace's sessions are
    /// not touched.
    fn enter(&mut self, workspace: StoreWorkspaceId, state: SharedState) -> bool {
        let restorable = matches!(state, SharedState::ReadOnly | SharedState::IdentityMismatch);
        if let Some(standing) = self.standings.get_mut(&workspace) {
            if standing.shared.state == state {
                return false;
            }
            standing.shared.state = state;
        }
        let current = self.current.map(explore::store_workspace) == Some(workspace);
        if current {
            if let (Some(session), Some(manifest)) = (&mut self.manifest_session, &self.manifest) {
                session.hold(manifest);
            }
            if let Some(system) = &mut self.system {
                system.hold();
            }
        }
        let mut stranded = Vec::new();
        if let Some(active) = self.active
            && let Some(session) = self.doc_sessions.get_mut(&active)
            && session.workspace() == workspace
        {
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
                session.hold(doc);
                doc.set_read_only(true);
                if session.is_stranded() {
                    stranded.push(*id);
                }
            }
        }
        if restorable {
            for document in stranded {
                self.start_restore(document);
            }
        }
        self.entries_changed = true;
        true
    }

    /// The Store states this member may write `workspace`: lift every hold
    /// on its rooms and documents, and start once more any room that had
    /// stopped. Refused work held in a replica goes out with its next publish.
    fn leave_for_writable(&mut self, workspace: StoreWorkspaceId) -> bool {
        let Some(standing) = self.standings.get_mut(&workspace) else {
            return false;
        };
        if standing.shared.state.is_writable() {
            return false;
        }
        standing.shared.state = SharedState::Writable;
        let mut resumed = std::mem::take(&mut standing.resumed);
        let mut asked = std::mem::take(&mut standing.asked);
        let mut restart = |session: &mut store::StoreSession| {
            session.release();
            if session.stopped().is_some() && resumed.insert(session.room().to_owned()) {
                // Asked about again if it stops again, once.
                asked.remove(session.room());
                session.resume();
            }
        };
        let current = self.current.map(explore::store_workspace) == Some(workspace);
        if current {
            if let Some(session) = &mut self.manifest_session {
                restart(session);
            }
            if let Some(system) = &mut self.system {
                system.release();
            }
        }
        if let Some(active) = self.active
            && let Some(session) = self.doc_sessions.get_mut(&active)
            && session.workspace() == workspace
        {
            self.ws.set_read_only(false);
            restart(session);
        }
        for (id, doc) in self.others.iter_mut() {
            if let Some(session) = self.doc_sessions.get_mut(id)
                && session.workspace() == workspace
            {
                doc.set_read_only(false);
                restart(session);
            }
        }
        for session in self.doc_sessions.values_mut() {
            if session.workspace() == workspace && session.is_held() {
                restart(session);
            }
        }
        if let Some(standing) = self.standings.get_mut(&workspace) {
            standing.resumed = resumed;
            standing.asked = asked;
        }
        self.entries_changed = true;
        true
    }

    /// Fetch and decode the Store's copy of `document` on a thread of its
    /// own — three tries, a second apart at most — and swap it in on a later
    /// turn.
    fn start_restore(&mut self, document: koru_core::DocumentId) {
        let Some(session) = self.doc_sessions.get(&document) else {
            return;
        };
        if self
            .restores
            .iter()
            .any(|restore| restore.document == document)
        {
            return;
        }
        let client = session.client().clone();
        let (workspace, store_document) = (session.workspace(), session.document());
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
                    if let Ok(bytes) = client.snapshot(workspace, store_document)
                        && let Ok(mut doc) = WorkspaceDoc::from_snapshot(&bytes)
                    {
                        doc.set_read_only(true);
                        copy = Some(doc);
                        break;
                    }
                }
                let _ = send.send(copy);
                if let Some(waker) = waker {
                    waker.wake();
                }
            });
        if spawned.is_ok() {
            self.restores.push(Restore { document, answer });
        }
    }

    /// Swap in every restored copy that arrived, for a document still held.
    /// A copy that could not be fetched leaves the document as it was,
    /// read-only and reported as holding unsent work.
    fn poll_restores(&mut self) -> bool {
        let mut changed = false;
        let mut pending = Vec::with_capacity(self.restores.len());
        for restore in std::mem::take(&mut self.restores) {
            let copy = match restore.answer.try_recv() {
                Ok(copy) => copy,
                Err(mpsc::TryRecvError::Empty) => {
                    pending.push(restore);
                    continue;
                }
                Err(mpsc::TryRecvError::Disconnected) => None,
            };
            let Some(mut copy) = copy else {
                continue;
            };
            let Some(session) = self.doc_sessions.get_mut(&restore.document) else {
                continue;
            };
            if !session.is_held() {
                continue;
            }
            copy.enable_undo();
            if self.active == Some(restore.document) {
                self.ws = copy;
            } else if let Some(doc) = self.others.get_mut(&restore.document) {
                *doc = copy;
            } else {
                continue;
            }
            session.release_stranded();
            changed = true;
        }
        self.restores = pending;
        changed
    }
}

#[cfg(test)]
mod tests;
