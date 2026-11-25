// SPDX-License-Identifier: MPL-2.0

//! One root's auth, as this process opens it: the membership worker over
//! `auth.db` and the identity state, and the Store's ledger adapter over
//! them.
//!
//! **Where it lives.** `<root>/auth/auth.db`
//! ([`koru_channel::auth_root_beside`]): beside the Store's directory under
//! a channel or `--root` stack, inside a bare test root. Two roots never
//! share auth state. Opened once per process, by the gateway when there is
//! one (so its other workers hold the same value), by the Store worker
//! itself otherwise ([`Source::Own`]).
//!
//! **What the Store asks of it.** [`Ledger`] is the Store's
//! [`GovernanceLedger`]: every governance write is decided here first, and
//! every load of the Store's copy is reconciled here
//! (`koru_store_core::collaboration::ledger`). The Store's local authority
//! fence reads the same value's identity state
//! ([`crate::local_authority::LocalAuthority::over`]).
//!
//! **Unavailable is closed, not absent.** A database that will not open
//! leaves [`Ledger::closed`] installed: every shared workspace refuses with
//! `StorageFailed` until the process restarts with a database that opens.
//! Private workspaces never ask. Nothing falls back to the Store deciding
//! alone.

use std::path::Path;
use std::sync::Arc;

use koru_auth_worker::worker::Refusal;
use koru_auth_worker::{Auth, Offer};
use koru_store_core::collaboration::{GovernanceLedger, Held, Missing, SignedGenesis};
use koru_store_core::{Code, Error, Result};

/// One root's auth over its SQLite repository.
pub type RootAuth = Auth<koru_auth_sqlite::Repository>;

/// Where a Store worker gets its root's auth from.
#[derive(Clone, Default)]
pub enum Source {
    /// Open it beside the Store's own root. For a Store with no gateway
    /// above it.
    #[default]
    Own,
    /// The value the host opened, shared with its other workers.
    Given(Arc<RootAuth>),
    /// The host tried and could not open it: closed, never opened again by
    /// the Store behind the host's back.
    Unavailable,
}

/// Open `<dir>/auth.db` and start auth over it: every stored governance is
/// read, verified and projected before this returns.
pub fn open(dir: &Path) -> std::result::Result<Arc<RootAuth>, String> {
    let repository = koru_auth_sqlite::Repository::open(dir).map_err(|error| error.to_string())?;
    let auth = Auth::start(repository).map_err(|error| error.to_string())?;
    tracing::info!(incarnation = ?auth.incarnation(), "auth: started");
    Ok(Arc::new(auth))
}

/// Auth over a database in memory: for compositions with no disk.
pub fn in_memory() -> Arc<RootAuth> {
    let repository =
        koru_auth_sqlite::Repository::open_in_memory().expect("an in-memory auth database opens");
    Arc::new(Auth::start(repository).expect("an empty auth database starts"))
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
        Refusal::Invalid(_) | Refusal::Retired | Refusal::Unknown => Error::bare(Code::Forbidden),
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
}
