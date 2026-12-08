// SPDX-License-Identifier: MPL-2.0

//! Reusable Koru Store server worker and its standalone host.
//!
//! The worker owns Store lifecycle and resources. [`host`] is the optional
//! process adapter used by development, diagnostics, vertical tests, and a
//! future separate deployment. Embedders use [`StoreWorker`] directly.

mod attributes;
pub mod auth;
pub mod bot_peers;
mod cli;
pub mod cloud_inspection;
pub mod cloud_inspection_host;
mod console;
mod daemon;
mod derived;
mod events_feed;
pub mod host;
mod legacy_private;
pub mod log;
mod projection;
mod readings;
mod replication;
mod root_inspection;
mod search;
#[cfg(test)]
mod shared_workspace_client_tests;
#[cfg(test)]
mod shared_workspace_readers_tests;
mod store_backup;
mod sync_control;
/// The Store's part of an Agent control session a host (the gateway) serves.
pub use sync_control::{ControlHandler, HandlerSlot};
mod systemdoc;
mod tagnames;
mod tasks;
mod tray;

pub use bot_peers::{BotPeer, BotPeers, BotPeersSnapshot};
pub use daemon::admission;
pub use daemon::blob_sync;
pub use daemon::cloud_driver;
pub use daemon::cloud_sync;
/// An in-memory Cloud worker on the real carrier, for a host's tests across
/// crates. Off in every product build.
#[cfg(feature = "test-support")]
pub use daemon::fake_cloud;
pub use daemon::invitations::is_collaborator_begin;
pub use daemon::invitations::protocol as invitation_protocol;
/// The local collaboration fence the worker installs on itself, for the
/// supervised host's joint bridge test only. Off in every product build: a
/// caller that could name `LocalBindings` could install a permissive policy.
#[cfg(feature = "test-support")]
pub use daemon::local_authority;
pub mod identity_feed;
pub use daemon::memory;
pub use daemon::shared_blobs;
/// The supervised collaboration composition in memory, for a host's start-up
/// order tests (`koru-agent`). Off in every product build: it installs
/// whatever signer and issuer its caller hands it.
#[cfg(feature = "test-support")]
pub use daemon::supervised_memory;
// The workspace ResourceOwner, exported as `admission` is: it awaits the
// production evidence/signer provider and has no in-crate caller yet.
pub use daemon::trash_sweep;
pub use daemon::workspace_admission;
pub use daemon::{
    Announcements, INTERNAL_READY_ENV, StandaloneReady, StoreJobs, StoreReply, StoreRootClaim,
    StoreWorker, StoreWorkerClient, StoreWorkerInfo, WorkerConfig, WorkerError, WorkerExit,
    WorkerHandle, WorkerStatus,
};

/// The concrete Store owned by [`StoreWorker`]. Exposed only to its typed
/// in-process task port; callers receive no lock or direct persistent handle.
pub type WorkerStore = koru_store_core::service::Store<
    koru_store_sqlite::SqliteCatalog,
    koru_store_sqlite::SqliteBackend,
>;
