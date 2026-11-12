// SPDX-License-Identifier: MPL-2.0

//! A shared workspace in this window: what the Store stated, and what this
//! member may therefore do.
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
//! **The standing comes from the Store too**, so a Viewer's window knows it
//! reads only before it tries anything, rather than learning it from a room
//! that refuses an update.
//!
//! The states a window can be in, which the UI slice shows:
//!
//! | [`SharedState`] | Writes | What this crate does |
//! | --- | --- | --- |
//! | `Writable` | yes | as a private workspace |
//! | `ReadOnly` | refused up front | publishes, buffers and replays nothing; a local edit made anyway is replaced by the Store's copy |
//! | `IdentityMismatch` | refused up front | the same; the manifest is as unwritable as a newer build's |
//! | `Refused` | refused up front | the Store refused this member after it opened (a room refused a write, or a stopped room made the window ask and the Store said so): every room is held, nothing is resent or buffered; the window's copy stays as it was and is never sent |

use koru_api_client::{MemberRole, SharedStanding};
use koru_core::schema::WorkspaceDoc;
use koru_store_core::errors::{Code, Error};
use koru_store_core::manifest::Manifest;

use crate::{Workspace, store};

/// What this window may do in the shared workspace it has open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shared {
    /// This member's role, as the Store stated it when the workspace opened.
    pub role: MemberRole,
    pub state: SharedState,
}

/// Whether, and why not, this window writes to the shared workspace it has
/// open. See the module's table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SharedState {
    /// The Store said this member may write, and the manifest carries the
    /// identity it stated. Everything works as in a private workspace.
    Writable,
    /// This member reads only (a Viewer). Every write is refused before it
    /// changes anything; no room publishes or buffers.
    ReadOnly,
    /// The manifest does not carry the identity the Store stated, or stopped
    /// carrying it while open. Read-only, as a newer build's manifest is: the
    /// window must not keep writing under an identity it can no longer prove.
    IdentityMismatch,
    /// The Store refused this member after the workspace opened — removed,
    /// no longer vouched for, or no longer allowed to write. Terminal for this
    /// open: every room is held, nothing is resent, nothing is buffered to
    /// disk, and nothing is pushed later. What the window showed stays in
    /// memory until the workspace closes; reopening asks the Store again.
    Refused {
        /// The refusal as the room reported it. Diagnostic text, not copy.
        reason: String,
    },
}

/// **Decide what a window may do from what the Store stated.**
///
/// `stated` is the manifest route's statement (`StoreSession::stated_sharing`);
/// `None` means the Store said the workspace is private, and the manifest is
/// left exactly as it is — a stamp on it with no statement behind it keeps it
/// too new to write. A statement whose identity the manifest does not carry
/// answers [`SharedState::IdentityMismatch`] and leaves the manifest
/// unwritable; nothing read from the manifest is ever used to accept it.
pub fn adopt(manifest: &mut Manifest, stated: Option<&SharedStanding>) -> Option<Shared> {
    let stated = stated?;
    let state = match koru_api_client::accept_stated_sharing(manifest, stated) {
        Err(_) => SharedState::IdentityMismatch,
        Ok(()) if stated.may_write => SharedState::Writable,
        Ok(()) => SharedState::ReadOnly,
    };
    Some(Shared {
        role: stated.role,
        state,
    })
}

impl Workspace {
    /// The shared workspace this window has open, as the Store stated it, or
    /// `None` for a private workspace (and for no workspace).
    pub fn shared(&self) -> Option<&Shared> {
        self.shared.as_ref()
    }

    /// Whether this window may write to the workspace it has open: always for
    /// a private one, and for a shared one only while
    /// [`SharedState::Writable`].
    pub fn may_write(&self) -> bool {
        self.shared
            .as_ref()
            .is_none_or(|shared| shared.state == SharedState::Writable)
    }

    /// The refusal a write answers when this window may not write. Returned
    /// before anything changes, so the replica stays equal to the Store's.
    pub(crate) fn require_writable(&self) -> Result<(), Error> {
        match self.shared.as_ref().map(|shared| &shared.state) {
            None | Some(SharedState::Writable) => Ok(()),
            Some(SharedState::ReadOnly) => Err(Error::new(
                Code::Forbidden,
                "this member reads this shared workspace and cannot change it",
            )),
            Some(SharedState::IdentityMismatch) => Err(Error::new(
                Code::SchemaTooNew,
                "this workspace's list does not carry the sharing identity the store stated",
            )),
            Some(SharedState::Refused { reason }) => Err(Error::new(
                Code::Forbidden,
                format!("the store no longer accepts this member's changes: {reason}"),
            )),
        }
    }

    /// Hold a session just joined in this workspace if this window may not
    /// write — before anything is replayed into its replica.
    pub(crate) fn hold_if_read_only(&self, session: &mut store::StoreSession) {
        if !self.may_write() {
            session.set_read_only();
        }
    }

    /// One turn of the shared-workspace rules, before anything publishes.
    ///
    /// - A writer whose room was refused for want of permission becomes
    ///   [`SharedState::Refused`], and every room is held.
    /// - A writer with a room that newly stopped for any other reason asks
    ///   the Store once, over HTTP, what it may do now: the manifest room
    ///   answers a removed member's write with a room error rather than an
    ///   acknowledgement, so the stop alone does not say why.
    /// - A writer whose manifest stopped carrying the accepted identity
    ///   becomes [`SharedState::IdentityMismatch`], held the same way.
    /// - A replica that may not send but holds a local edit anyway is
    ///   replaced by the Store's copy.
    ///
    /// Free for a private workspace: one `Option` check. For a shared one it
    /// reads each open room's flags and the manifest's stamp, neither of which
    /// walks a document; the one HTTP read happens only on a new stop, at most
    /// once per room. Returns whether a document was replaced, so views
    /// rebuild.
    pub(crate) fn tick_shared(&mut self) -> bool {
        let Some(shared) = &self.shared else {
            return false;
        };
        if shared.state == SharedState::Writable {
            let sessions = || {
                self.manifest_session
                    .iter()
                    .chain(self.doc_sessions.values())
                    .chain(self.system.iter().flat_map(|system| system.sessions()))
            };
            let refused = sessions().find_map(|session| session.refused().map(str::to_owned));
            let stopped = sessions().filter(|s| s.stopped().is_some()).count();
            let next = match refused {
                Some(reason) => Some(SharedState::Refused { reason }),
                // A room that stopped for another reason — a refused join, or
                // the manifest room answering a write with a room error, which
                // is how the Store refuses a removed member's manifest change —
                // is asked about once: the Store says whether this member may
                // still write.
                None if stopped > self.shared_probed => {
                    self.shared_probed = stopped;
                    self.ask_standing()
                }
                None if self
                    .manifest
                    .as_ref()
                    .is_some_and(|manifest| !manifest.is_writable()) =>
                {
                    Some(SharedState::IdentityMismatch)
                }
                None => None,
            };
            if let Some(next) = next {
                self.hold_everything(next);
            }
            return false;
        }
        match shared.state {
            SharedState::ReadOnly | SharedState::IdentityMismatch => self.restore_unsendable(),
            // The Store no longer lets this member read either, so there is
            // no copy of its to restore from; nothing is sent regardless.
            _ => false,
        }
    }

    /// What the Store says about this member now, after a room stopped: the
    /// state to enter, or `None` to stay writable. One HTTP read, made only
    /// when a room has newly stopped, never on an ordinary turn.
    fn ask_standing(&self) -> Option<SharedState> {
        let session = self.manifest_session.as_ref()?;
        match session.client().manifest_ref(session.workspace()) {
            Ok(reference) => match reference.sharing {
                Some(stated) if stated.may_write => {
                    let same = session.stated_sharing().is_some_and(|accepted| {
                        accepted.governance == stated.governance
                            && accepted.genesis == stated.genesis
                    });
                    (!same).then_some(SharedState::IdentityMismatch)
                }
                Some(_) => Some(SharedState::Refused {
                    reason: "this member can no longer write here".into(),
                }),
                None => Some(SharedState::IdentityMismatch),
            },
            Err(error)
                if matches!(
                    error.code(),
                    Code::Forbidden | Code::ReadOnly | Code::WorkspaceNotFound
                ) =>
            {
                Some(SharedState::Refused {
                    reason: error.to_string(),
                })
            }
            // Not an answer about this member: the room's own trouble stands.
            Err(_) => None,
        }
    }

    /// Enter a state in which nothing is written, and hold every room.
    fn hold_everything(&mut self, state: SharedState) {
        if let Some(shared) = &mut self.shared {
            shared.state = state;
        }
        if let (Some(session), Some(manifest)) = (&mut self.manifest_session, &self.manifest) {
            session.set_read_only();
            session.mark_seen(manifest);
        }
        if let Some(active) = self.active
            && let Some(session) = self.doc_sessions.get_mut(&active)
        {
            session.set_read_only();
            session.mark_seen(&self.ws);
        }
        for (id, doc) in &self.others {
            if let Some(session) = self.doc_sessions.get_mut(id) {
                session.set_read_only();
                session.mark_seen(doc);
            }
        }
        for session in self.doc_sessions.values_mut() {
            session.set_read_only();
        }
        if let Some(system) = &mut self.system {
            system.hold();
        }
        // A page document's provisional rows and the pending creations are
        // not withdrawn: they are listings, and the next open asks again.
        self.entries_changed = true;
    }

    /// Replace any open document a read-only window changed locally with the
    /// Store's copy, so its replica equals the Store's again. The edit was
    /// never sent and is not kept.
    ///
    /// Reached only when a write got past the guards — the editor is the UI
    /// slice's to make read-only — and it costs one snapshot fetch per changed
    /// document, the same fetch opening the document makes.
    fn restore_unsendable(&mut self) -> bool {
        let mut changed = false;
        if let Some(active) = self.active
            && let Some(session) = self.doc_sessions.get_mut(&active)
            && session.diverged(&self.ws)
            && let Some(doc) = store_copy(session)
        {
            self.ws = doc;
            self.ws.enable_undo();
            session.mark_seen(&self.ws);
            changed = true;
        }
        for (id, doc) in self.others.iter_mut() {
            if let Some(session) = self.doc_sessions.get_mut(id)
                && session.diverged(doc)
                && let Some(copy) = store_copy(session)
            {
                *doc = copy;
                doc.enable_undo();
                session.mark_seen(doc);
                changed = true;
            }
        }
        changed
    }
}

/// The Store's current copy of a session's document, or `None` when it could
/// not be read (the next turn tries again; nothing is sent meanwhile).
fn store_copy(session: &store::StoreSession) -> Option<WorkspaceDoc> {
    let bytes = session
        .client()
        .snapshot(session.workspace(), session.document())
        .ok()?;
    WorkspaceDoc::from_snapshot(&bytes).ok()
}

#[cfg(test)]
mod tests;
