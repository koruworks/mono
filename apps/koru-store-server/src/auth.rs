// SPDX-License-Identifier: MPL-2.0

//! The Store's side of auth: where a Store worker gets its root's auth
//! from, and the Store's governance ledger over it. Auth itself is
//! `koru_auth_server`'s; nothing here opens a database or decides.
//!
//! **What the Store asks of it.** [`Ledger`] is the Store's
//! [`GovernanceLedger`]: every governance write is decided by auth first, and
//! every load of the Store's copy is reconciled with auth
//! (`koru_store_core::collaboration::ledger`). The Store's local authority
//! fence reads the same value's identity state
//! ([`crate::local_authority::LocalAuthority::over`]).
//!
//! **What the Store hears from it.** Auth closes and reopens a workspace in
//! its gate on every change of its governance, wherever the change came
//! from (this Store, or auth's own membership session with other members'
//! devices). The Store registers as one of the gate's consumers while it
//! runs ([`follow`]): on each change it loads its committed copy again,
//! which reconciles it with auth, and acknowledges. That feed is the one
//! in-process signal that membership changed.
//!
//! **Unavailable is closed, not absent.** A database that will not open
//! leaves [`Ledger::closed`] installed: every shared workspace refuses with
//! `StorageFailed` until the process restarts with a database that opens.
//! Private workspaces never ask. Nothing falls back to the Store deciding
//! alone.

use std::collections::BTreeMap;
use std::sync::{Arc, Weak};

use koru_auth_server::gate::{Installed, Pending, Registration};
use koru_auth_server::{Offer, Refusal, RootAuth};
use koru_store_api::AppState;
use koru_store_core::collaboration::{
    FactId, Generation, GovernanceLedger, Held, Missing, SignedGenesis,
};
use koru_store_core::{Code, Error, ProfileId, Result, WorkspaceId};

/// Where a Store worker gets its root's auth from.
#[derive(Clone, Default)]
pub enum Source {
    /// Open it beside the Store's own root ([`koru_auth_server::open`]).
    /// For a Store with no gateway above it.
    #[default]
    Own,
    /// The value the host opened, shared with its other workers.
    Given(Arc<RootAuth>),
    /// The host tried and could not open it: closed, never opened again by
    /// the Store behind the host's back.
    Unavailable,
}

/// The Store's governance ledger: auth, or closed.
pub struct Ledger(Option<Arc<RootAuth>>);

impl Ledger {
    pub fn new(auth: Arc<RootAuth>) -> Self {
        Self(Some(auth))
    }

    /// Auth could not be opened: every shared workspace refuses.
    pub fn closed() -> Self {
        Self(None)
    }

    fn auth(&self) -> Result<&RootAuth> {
        self.0.as_deref().ok_or_else(|| {
            Error::new(
                Code::StorageFailed,
                "the membership service did not start; shared workspaces are unavailable",
            )
        })
    }

    fn union(&self, genesis: &SignedGenesis, held: &Held, offer: Offer) -> Result<Missing> {
        let missing = self
            .auth()?
            .union(genesis, &held.references, &held.facts, offer)
            .map_err(refused)?;
        Ok(Missing {
            references: missing.references,
            facts: missing.facts,
        })
    }
}

/// Auth's refusal in the Store's codes. Logged here once; it names nothing.
fn refused(refusal: Refusal) -> Error {
    tracing::warn!(%refusal, "auth: a governance change was refused");
    match refusal {
        Refusal::Conflict => Error::new(
            Code::IdempotencyConflict,
            "the membership service holds a different record for this workspace",
        ),
        Refusal::Invalid(_) | Refusal::Foreign(_) | Refusal::Retired | Refusal::Unknown => {
            Error::bare(Code::Forbidden)
        }
        Refusal::Closed(_) | Refusal::Repository(_) => Error::new(
            Code::StorageFailed,
            "the membership record for this workspace is unavailable",
        ),
    }
}

impl GovernanceLedger for Ledger {
    fn begin(&self, genesis: &SignedGenesis, held: &Held) -> Result<()> {
        self.union(genesis, held, Offer::FirstShare).map(|_| ())
    }

    fn accept(&self, genesis: &SignedGenesis, held: &Held) -> Result<()> {
        // Every writer loaded the copy first, and loading reconciles, so
        // auth holds this governance already. An addition finalizes nothing:
        // only a load of the committed copy does.
        self.union(genesis, held, Offer::Addition).map(|_| ())
    }

    fn admit(&self, genesis: &SignedGenesis, held: &Held, grant: FactId) -> Result<()> {
        // Decided and stored apart: auth answers nothing from it until the
        // committed copy, offered by a later load, holds the Grant.
        self.auth()?
            .admit(genesis, &held.references, &held.facts, grant)
            .map_err(refused)
    }

    fn rebuild(&self, genesis: &SignedGenesis, held: &Held) -> Result<()> {
        self.auth()?
            .rebuild(genesis, &held.references, &held.facts)
            .map_err(refused)
    }

    fn forget(&self, workspace: koru_store_core::WorkspaceId) -> Result<()> {
        self.auth()?.forget(workspace).map_err(refused)
    }

    fn reconcile(&self, genesis: &SignedGenesis, held: &Held) -> Result<Missing> {
        self.union(genesis, held, Offer::Committed)
    }

    fn set_untold(
        &self,
        workspace: WorkspaceId,
        profile: ProfileId,
        generation: Option<Generation>,
    ) -> Result<()> {
        let auth = self.auth()?;
        match generation {
            Some(generation) => auth.set_untold_removal(workspace, profile, generation),
            None => auth.clear_untold_removal(workspace, profile),
        }
        .map_err(refused)
    }

    fn untold(&self, workspace: WorkspaceId, profile: ProfileId) -> Result<Option<Generation>> {
        self.auth()?
            .untold_removal(workspace, profile)
            .map_err(refused)
    }
}

/// The Store as a consumer of auth's gate, while it runs. Dropping it ends
/// the consumer and deregisters it, so a stopped Store never holds a change
/// back from counting as enforced.
pub struct Follower {
    auth: Arc<RootAuth>,
    registration: Arc<Registration>,
    stop: tokio::sync::watch::Sender<bool>,
}

impl Drop for Follower {
    fn drop(&mut self) {
        self.stop.send_replace(true);
        let _ = self.auth.gate().deregister(&self.registration);
    }
}

/// Register the Store with auth's gate and follow it: on each change, load
/// the committed copy of that workspace again (which reconciles it with
/// auth and installs what auth holds beyond it), follow the appearance and
/// tell the catalog's watchers, then acknowledge the generation. A workspace
/// whose copy was last reconciled at auth's current revision is only
/// acknowledged. Runs on the Store's runtime; holds the state only weakly.
pub fn follow(state: &Arc<AppState>, auth: Arc<RootAuth>) -> Option<Follower> {
    let wake = Arc::new(tokio::sync::Notify::new());
    let signal = Arc::clone(&wake);
    let registration = Arc::new(
        auth.gate()
            .register("store", Some(Arc::new(move || signal.notify_one())))
            .ok()?,
    );
    let (stop, mut stopped) = tokio::sync::watch::channel(false);
    let follower = Follower {
        auth: Arc::clone(&auth),
        registration: Arc::clone(&registration),
        stop,
    };
    let state = Arc::downgrade(state);
    tokio::spawn(async move {
        // The revision of auth's view each workspace's copy was last
        // reconciled at.
        let mut installed: BTreeMap<WorkspaceId, u64> = BTreeMap::new();
        // A new consumer starts closed for every workspace: read every cut.
        let mut first = true;
        loop {
            if !first {
                tokio::select! {
                    () = wake.notified() => {}
                    changed = stopped.changed() => {
                        if changed.is_err() || *stopped.borrow() {
                            return;
                        }
                    }
                }
            }
            let changes = match (first, auth.gate().pending(&registration)) {
                (true, _) | (_, Ok(Pending::Gap)) => {
                    let _ = auth.gate().pending(&registration);
                    auth.gate()
                        .cuts()
                        .map(|cuts| {
                            cuts.into_iter()
                                .map(|(workspace, cut)| (workspace, cut.generation))
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default()
                }
                (false, Ok(Pending::Changes(changes))) => changes,
                (false, Err(_)) => return,
            };
            first = false;
            for (workspace, generation) in changes {
                if !reconcile(&state, &auth, &mut installed, workspace).await {
                    return;
                }
                let _ =
                    auth.gate()
                        .acknowledge(&registration, workspace, generation, Installed::View);
            }
        }
    });
    Some(follower)
}

/// One workspace's copy brought up to auth's view. `false` once the Store
/// is gone.
async fn reconcile(
    state: &Weak<AppState>,
    auth: &RootAuth,
    installed: &mut BTreeMap<WorkspaceId, u64>,
    workspace: WorkspaceId,
) -> bool {
    let revision = auth.view(workspace).map(|view| view.revision);
    if revision.is_some() && installed.get(&workspace) == revision.as_ref() {
        return true;
    }
    let Some(state) = state.upgrade() else {
        return false;
    };
    let refreshed = tokio::task::spawn_blocking(move || {
        let authority = state.collaboration_authority()?;
        let refreshed = state
            .store
            .lock()
            .ok()?
            .refresh_shared_governance(workspace, authority.as_ref())
            .is_ok();
        if refreshed {
            state.notify_catalog_change();
        }
        Some(refreshed)
    })
    .await
    .ok()
    .flatten()
    .unwrap_or(false);
    match revision {
        Some(revision) if refreshed => {
            installed.insert(workspace, revision);
        }
        _ => {
            installed.remove(&workspace);
        }
    }
    true
}
