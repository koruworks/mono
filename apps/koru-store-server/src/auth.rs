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
//! **Unavailable is closed, not absent.** A database that will not open
//! leaves [`Ledger::closed`] installed: every shared workspace refuses with
//! `StorageFailed` until the process restarts with a database that opens.
//! Private workspaces never ask. Nothing falls back to the Store deciding
//! alone.

use std::sync::Arc;

use koru_auth_server::{Offer, Refusal, RootAuth};
use koru_store_core::collaboration::{FactId, GovernanceLedger, Held, Missing, SignedGenesis};
use koru_store_core::{Code, Error, Result};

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
}
