// SPDX-License-Identifier: MPL-2.0

//! The auth server: who is a member of each shared workspace, verified from
//! that workspace's signed governance, and which Profiles this device speaks
//! for right now.
//!
//! **One value per root.** A host opens its root's auth once ([`open`]) and
//! hands the same [`Arc`] to every worker that needs an authority answer:
//! the Store today, Chat next. Two roots never share auth state. In the
//! desktop the gateway opens it; a Store with no gateway above it opens its
//! own.
//!
//! **What a host asks.** Standing and members of a workspace
//! ([`Auth::standing`], [`Auth::members`], [`Auth::local_standing`]); the one
//! write a holder of a governance makes ([`Auth::union`]), plus a rejoin's
//! rebuild and forgetting a workspace; the publication [`Gate`] a consumer
//! checks under its own fence; and the [`Identity`] the Agent publishes this
//! device's Profiles into. A host never needs the worker, the storage
//! adapter or the core crate by name: everything its calls take and return
//! is re-exported here, the core's values under [`core`].
//!
//! **Where it lives on disk.** `<root>/auth/auth.db`
//! (`koru_channel::auth_root_beside`): beside the Store's directory under a
//! channel or `--root` stack, inside a bare test root.
//!
//! **Over another repository.** [`Auth`] is generic over koru-auth-core's
//! [`FactRepository`](core::repository::FactRepository) port; [`RootAuth`]
//! is the local root's, over `auth.db`. A host that keeps governance
//! elsewhere starts [`Auth::start`] over its own implementation of the port
//! and holds the same service.
//!
//! **Unavailable is closed, not absent.** When [`open`] fails the host hands
//! its workers no auth, and each refuses shared work until a restart opens
//! it. Nothing falls back to deciding alone.
//!
//! What is deliberately not here: a thread. Auth runs on its callers'
//! threads, in short critical sections; nothing in it calls back into a
//! caller, so the only lock order is "the caller's own locks, then auth".

use std::path::Path;
use std::sync::Arc;

#[cfg(feature = "peer")]
pub mod peer;

pub use koru_auth_core as core;
pub use koru_auth_worker::{
    Auth, AuthWorker, Closed, Committed, Gate, Identity, Incarnation, LocalStanding, Member,
    Missing, Offer, Refusal, Slot, Standing, View, gate, identity, snapshot, view, worker,
};

/// One local root's auth, over its `auth.db`.
pub type RootAuth = Auth<koru_auth_sqlite::Repository>;

/// Open `<dir>/auth.db` and start auth over it: every stored governance is
/// read, verified and projected before this returns.
pub fn open(dir: &Path) -> Result<Arc<RootAuth>, String> {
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

/// The name of an in-memory database that outlives one connection.
pub use koru_auth_sqlite::MemoryName;

/// Auth over the named in-memory database `name`, as a new incarnation. The
/// rows outlive this value while another connection holds the name, so a
/// host's test can stop auth and start it again over the same rows: a
/// restart with no disk.
pub fn in_named_memory(name: &MemoryName) -> Result<Arc<RootAuth>, String> {
    let repository =
        koru_auth_sqlite::Repository::open_memory(name).map_err(|error| error.to_string())?;
    let auth = Auth::start(repository).map_err(|error| error.to_string())?;
    Ok(Arc::new(auth))
}
