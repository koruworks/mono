// SPDX-License-Identifier: MPL-2.0

//! Where a workspace's storage lives on disk.
//!
//! The one place that turns a [`WorkspaceId`] into a directory, and therefore
//! the one place that knows the physical layout at all:
//!
//! ```text
//! <root>/blobs/objects/b3-<digest>                     every blob, once
//! <root>/workspaces/<workspace-id>/workspace.db
//! <root>/workspaces/<workspace-id>/backups/<name>-<epoch_ms>.db
//! <root>/workspaces/<workspace-id>/blobs/<hash>        legacy, read-only
//! <root>/workspaces/.adoption/<operation>-<nonce>/    receipt-owned Join stage
//! <root>/workspaces/.adoption-leases/<operation>-<nonce> non-authoritative lease
//! ```
//!
//! **Bytes are per store, not per Workspace.** A picture used in two
//! Workspaces is one file; which Workspaces may read it is the
//! `workspace.db.blobs` row, and this module has no opinion about that at all.
//! The last line is the layout older builds wrote: it is still read, is
//! promoted into the object store the first time somebody asks for those
//! bytes, and is never moved or deleted — which is what lets an older build
//! still open this store.
//!
//! Join stages require an exact immutable receipt written and synced before
//! SQLite initialization; directory shape never grants ownership. Catalog
//! intent and allocation nonce fence promotion. Windows keeps its allocation
//! lease outside the directory: the isolated fixture observed AccessDenied
//! from no-replace rename with an open child receipt, even with share-delete.
//! All child handles close before promotion while the sibling lease stays held
//! and denies pathname removal. This proves process-interruption recovery, not
//! whole-device power-loss durability. Other platforms explicitly refuse the
//! native staging contract.
//!
//! **Everything physical is id-based.** Not the workspace's name, not its
//! owner's, not a profile hierarchy — names are translatable, renameable and
//! full of characters that are legal in one filesystem and not another, and a
//! directory named after one is a rename away from being lost. An id is a v4
//! UUID: 36 ASCII characters, valid everywhere, and immutable.
//!
//! This is also why a workspace can be a replica in several channels at once.
//! Each channel has its own root; the id under it is the same, and nothing
//! about the path says which channel it belongs to.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use koru_store_core::errors::Result;
use koru_store_core::ids::{DocumentId, WorkspaceId};
use koru_store_core::model::BlobHash;
use koru_store_core::ports::LegacyPromotion;
use koru_store_core::service::Backend;
use koru_store_core::version::WORKSPACE_SCHEMA_VERSION;

use crate::backup::SqliteBackups;
use crate::workspace::SqliteWorkspace;

mod adoption;

pub const WORKSPACES_DIR: &str = "workspaces";
pub const WORKSPACE_FILE: &str = "workspace.db";
pub const BLOBS_DIR: &str = "blobs";
pub const BACKUPS_DIR: &str = "backups";

/// Workspace storage under one store root, or in this process's memory.
pub struct SqliteBackend {
    root: PathBuf,
    /// `Some` for a Store kept entirely in memory ([`SqliteBackend::in_memory`]).
    memory: Option<MemoryWorkspaces>,
}

/// Every Workspace database of an in-memory backend, each held open by one
/// keeper connection.
///
/// **The keeper is what makes a Workspace outlive one open.** The Store opens
/// a Workspace's repository more than once — to create it, then again to
/// serve it, and once more to count a deleted one's documents — and a private
/// in-memory database would be a new, empty one each time. A named database
/// in memory is the same one for every connection to its name, and lives
/// while the keeper does; deleting the Workspace drops the keeper.
struct MemoryWorkspaces {
    held: Mutex<HashMap<WorkspaceId, (koru_sqlite::MemoryName, rusqlite::Connection)>>,
}

impl SqliteBackend {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            memory: None,
        }
    }

    /// Workspace storage that lives in this process's memory and nowhere else.
    ///
    /// Every `workspace.db` is a named database in memory, journal and
    /// temporary storage included, so a Store over this backend writes no
    /// file at all. **It keeps no file bytes**: [`Backend::objects`] refuses,
    /// because a blob store is a directory. The paths this type otherwise
    /// answers — [`Self::root`], [`Self::workspace_dir`], [`Self::backups`] —
    /// describe a disk layout this backend does not have; nothing on the
    /// in-memory path asks for them.
    pub fn in_memory() -> Self {
        Self {
            root: PathBuf::new(),
            memory: Some(MemoryWorkspaces {
                held: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Whether this backend keeps its Workspaces in memory.
    pub fn is_memory(&self) -> bool {
        self.memory.is_some()
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn workspace_dir(&self, id: WorkspaceId) -> PathBuf {
        self.root.join(WORKSPACES_DIR).join(id.to_storage())
    }

    pub fn workspace_db(&self, id: WorkspaceId) -> PathBuf {
        self.workspace_dir(id).join(WORKSPACE_FILE)
    }

    /// Where an older build filed this Workspace's bytes.
    ///
    /// Read, never written: [`promote_legacy_object`](Backend::promote_legacy_object)
    /// copies out of it and leaves it exactly as it found it.
    pub fn legacy_blobs_dir(&self, id: WorkspaceId) -> PathBuf {
        self.workspace_dir(id).join(BLOBS_DIR)
    }

    /// The object store's own directory, shared by every Workspace.
    pub fn objects_dir(&self) -> PathBuf {
        self.root.join(BLOBS_DIR)
    }

    pub fn objects(&self) -> crate::blobs::SqliteBlobs {
        crate::blobs::SqliteBlobs::new(self.objects_dir())
    }

    /// Clear the object store's staging directory of work a crash left behind.
    ///
    /// Called once at start-up. It hashes nothing that is not already stale
    /// and unreferenced, so it is not the eager migration B1 refused to build.
    pub fn sweep_pending_objects(
        &self,
        now: koru_store_core::model::Timestamp,
    ) -> Result<crate::blobs::PendingSweep> {
        if self.is_memory() {
            return Ok(crate::blobs::PendingSweep::default());
        }
        self.objects()
            .sweep_staging(now, crate::blobs::PENDING_MAX_AGE_MS)
    }

    pub fn backups(&self, id: WorkspaceId) -> SqliteBackups {
        SqliteBackups::new(
            self.workspace_db(id),
            self.workspace_dir(id).join(BACKUPS_DIR),
        )
    }
}

impl SqliteBackend {
    fn prepare_existing_connection(
        &self,
        id: WorkspaceId,
        writable: bool,
    ) -> Result<rusqlite::Connection> {
        let connection = if let Some(memory) = &self.memory {
            // Hold the keeper until the new connection has joined. Unlike
            // open(), this never inserts a missing entry in the map.
            let held = memory.held.lock().unwrap_or_else(|e| e.into_inner());
            let Some((name, _)) = held.get(&id) else {
                return Err(koru_store_core::Error::new(
                    koru_store_core::Code::StorageFailed,
                    "workspace storage is missing",
                ));
            };
            rusqlite::Connection::open_with_flags(
                format!("file:{}?mode=memory&cache=shared", name.as_str()),
                rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                    | rusqlite::OpenFlags::SQLITE_OPEN_URI
                    | rusqlite::OpenFlags::SQLITE_OPEN_SHARED_CACHE,
            )
            .map_err(crate::db::sql_failed)?
        } else {
            rusqlite::Connection::open_with_flags(
                self.workspace_db(id),
                if writable {
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                } else {
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
                },
            )
            .map_err(crate::db::sql_failed)?
        };
        Ok(connection)
    }

    /// No create, configuration, migration, or implicit Store cache mutation.
    fn prepare_existing_inspection(&self, id: WorkspaceId) -> Result<SqliteWorkspace> {
        SqliteWorkspace::prepare_manifest_inspection(self.prepare_existing_connection(id, false)?)
    }
}

impl Backend for SqliteBackend {
    type Workspace = SqliteWorkspace;
    type Blobs = crate::blobs::SqliteBlobs;

    fn prepare_adoption_display(
        &self,
        job: &koru_store_core::adoption::Job,
    ) -> Result<Option<koru_store_core::bootstrap::PreparedAdoptionDisplay>> {
        adoption::prepare_display(self, job)
    }

    fn allocate_adoption(
        &self,
        job: &koru_store_core::adoption::Job,
    ) -> Result<Box<dyn koru_store_core::adoption::OwnedStage<Self::Workspace>>> {
        adoption::allocate(self, job)
    }
    fn recover_adoption_promotion(
        &self,
        job: &koru_store_core::adoption::Job,
    ) -> Result<Box<dyn koru_store_core::adoption::OwnedPromotion>> {
        adoption::recover(self, job)
    }
    fn prepare_adoption_retirement(
        &self,
        job: &koru_store_core::adoption::Job,
    ) -> Result<Option<Box<dyn koru_store_core::adoption::OwnedPromotion>>> {
        adoption::retirement(self, job)
    }

    fn prepare_completed_rejoin_cleanup(
        &self,
        job: &koru_store_core::adoption::Job,
    ) -> Result<Option<koru_store_core::adoption::CompletedRejoinCleanup>> {
        adoption::prepare_completed_rejoin_cleanup(self, job)
    }

    fn inspect_workspace_authority(&self, id: WorkspaceId) -> Result<bool> {
        SqliteWorkspace::inspect_authority_metadata(
            self.prepare_existing_connection(id, false)?,
            id,
        )
    }

    fn prepare_workspace_authority_look(
        &self,
        id: WorkspaceId,
    ) -> Result<koru_store_core::service::PreparedAuthorityLook> {
        if self.memory.is_some() {
            // In memory the connection joins its keeper here; it is cheap.
            let connection = self.prepare_existing_connection(id, false)?;
            return Ok(Box::new(move || {
                SqliteWorkspace::inspect_authority_metadata(connection, id)
            }));
        }
        // On disk the look needs the path, not the Store: the file is opened
        // read-only, without create or migration, when the look runs.
        let path = self.workspace_db(id);
        Ok(Box::new(move || {
            let connection = rusqlite::Connection::open_with_flags(
                path,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .map_err(crate::db::sql_failed)?;
            SqliteWorkspace::inspect_authority_metadata(connection, id)
        }))
    }

    fn prepare_private_workspace_read(
        &self,
        id: WorkspaceId,
    ) -> Result<koru_store_core::service::PreparedWorkspaceRead> {
        let connection = self.prepare_existing_connection(id, true)?;
        Ok(Box::new(move || {
            connection
                .busy_timeout(std::time::Duration::from_secs(2))
                .map_err(crate::db::sql_failed)?;
            connection
                .execute_batch("BEGIN IMMEDIATE; PRAGMA query_only = ON")
                .map_err(crate::db::sql_failed)?;
            if SqliteWorkspace::authority_metadata(&connection, id)? {
                return Err(koru_store_core::Error::bare(
                    koru_store_core::Code::ReadOnly,
                ));
            }
            // Dropping the connection rolls back, including on sink failure.
            // Never commit an empty reservation (shared-cache data_version).
            Ok(koru_store_core::service::WorkspaceReadReservation::hold(
                connection,
            ))
        }))
    }

    fn prepare_admission_reader(
        &self,
        id: WorkspaceId,
    ) -> Result<koru_store_core::admission::workspace::AdmissionReader> {
        // Existing storage only, read-only on disk; committed isolation is
        // set on this connection by the reader itself.
        let connection = self.prepare_existing_connection(id, false)?;
        Ok(Box::new(move |key| {
            SqliteWorkspace::probe_admission_result(connection, key)
        }))
    }

    fn reserve_private_workspace(
        &self,
        id: WorkspaceId,
    ) -> Result<koru_store_core::service::WorkspaceDeletionReservation> {
        let repo = SqliteWorkspace::prepare_retention_reservation(
            self.prepare_existing_connection(id, true)?,
        )?;
        if !matches!(
            repo.inspect_retention(id)?,
            koru_store_core::service::WorkspaceRetentionInspection::Private
        ) {
            return Err(koru_store_core::Error::new(
                koru_store_core::Code::ReadOnly,
                "shared workspace retained; deletion authority is absent",
            ));
        }
        Ok(koru_store_core::service::WorkspaceDeletionReservation::hold(repo))
    }

    fn reserve_former_copy(
        &self,
        id: WorkspaceId,
        genesis: koru_store_core::collaboration::FactId,
    ) -> Result<koru_store_core::service::WorkspaceDeletionReservation> {
        // The private reservation's own write connection and transaction, so
        // a former copy and a private workspace serialize with every other
        // writer of that repository the same way.
        let repo = SqliteWorkspace::prepare_retention_reservation(
            self.prepare_existing_connection(id, true)?,
        )?;
        let receipt =
            koru_store_core::ports::WorkspaceRepo::shared_activation(&repo)?.ok_or_else(|| {
                koru_store_core::Error::new(
                    koru_store_core::Code::ReadOnly,
                    "not a shared workspace; a former copy reservation does not apply",
                )
            })?;
        if receipt.genesis_id != genesis || receipt.genesis.body.basis.workspace != id {
            return Err(koru_store_core::Error::new(
                koru_store_core::Code::IdempotencyConflict,
                "the workspace was shared again under another activation; the copy is retained",
            ));
        }
        Ok(koru_store_core::service::WorkspaceDeletionReservation::hold(repo))
    }

    fn inspect_workspace_retention(
        &self,
        id: WorkspaceId,
    ) -> koru_store_core::service::WorkspaceRetentionInspection {
        use koru_store_core::service::WorkspaceRetentionInspection;
        let present = if let Some(memory) = &self.memory {
            Ok(memory
                .held
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&id))
        } else {
            self.workspace_db(id).try_exists()
        };
        match present {
            Ok(false) => return WorkspaceRetentionInspection::Missing,
            Err(error) => {
                return WorkspaceRetentionInspection::Unavailable(koru_store_core::Error::new(
                    koru_store_core::Code::StorageFailed,
                    error.to_string(),
                ));
            }
            Ok(true) => {}
        }
        self.prepare_existing_inspection(id)
            .and_then(|repo| repo.inspect_retention(id))
            .unwrap_or_else(WorkspaceRetentionInspection::Unavailable)
    }

    fn inspect_workspace_manifest(
        &self,
        id: WorkspaceId,
    ) -> koru_store_core::service::WorkspaceManifestInspection {
        self.prepare_workspace_manifest_inspection(id)()
    }

    fn prepare_workspace_manifest_inspection(
        &self,
        id: WorkspaceId,
    ) -> Box<dyn FnOnce() -> koru_store_core::service::WorkspaceManifestInspection + Send> {
        use koru_store_core::service::WorkspaceManifestInspection;
        let prepared = self.prepare_existing_inspection(id);
        Box::new(move || {
            let span =
                koru_store_core::stats::Span::start(koru_store_core::stats::names::AUTHORITY_READ);
            let inspected = prepared.and_then(|repo| repo.inspect_prepared_manifest(id));
            span.stop();
            inspected.unwrap_or_else(WorkspaceManifestInspection::Unavailable)
        })
    }

    fn prepare_document_inspection(
        &self,
        workspace: WorkspaceId,
        document: DocumentId,
        budget: koru_store_core::service::DocumentInspectionBudget,
    ) -> koru_store_core::service::DocumentInspection {
        let prepared = self.prepare_existing_inspection(workspace);
        Box::new(move || {
            prepared.and_then(|repo| repo.inspect_prepared_document(workspace, document, budget))
        })
    }

    fn create_workspace(&self, id: WorkspaceId) -> Result<Self::Workspace> {
        if let Some(memory) = &self.memory {
            return memory.create(id);
        }
        use koru_store_core::{Code, Error};
        let directory = self.workspace_dir(id);
        std::fs::create_dir_all(self.root.join(WORKSPACES_DIR)).map_err(|e| {
            Error::new(Code::StorageFailed, format!("create workspace parent: {e}"))
        })?;
        std::fs::create_dir(&directory).map_err(|e| {
            Error::new(
                if e.kind() == std::io::ErrorKind::AlreadyExists {
                    Code::WorkspaceExists
                } else {
                    Code::StorageFailed
                },
                format!("claim workspace {}: {e}", directory.display()),
            )
        })?;
        match self.open_workspace(id) {
            Ok(repo) => Ok(repo),
            Err(error) => {
                if let Err(cleanup) = std::fs::remove_dir_all(&directory) {
                    tracing::warn!(path = %directory.display(), error = %cleanup,
                        "could not clean up fresh workspace after failed open");
                }
                Err(error)
            }
        }
    }

    fn open_workspace(&self, id: WorkspaceId) -> Result<Self::Workspace> {
        if let Some(memory) = &self.memory {
            return memory.open(id);
        }
        if self
            .workspace_dir(id)
            .join("adoption-owner.v1")
            .try_exists()
            .map_err(|_| koru_store_core::Error::bare(koru_store_core::Code::StorageFailed))?
        {
            return Err(koru_store_core::Error::bare(
                koru_store_core::Code::CorruptState,
            ));
        }
        // `SqliteWorkspace::open` creates the directory and migrates, so
        // opening a workspace that has never existed is how one is made. There
        // is no separate "create" step to forget.
        let path = self.workspace_db(id);
        SqliteWorkspace::open(&path).map_err(|error| {
            koru_store_core::Error::new(
                error.code(),
                format!(
                    "workspace {id} at {} failed to open (this build supports schema {WORKSPACE_SCHEMA_VERSION}): {}",
                    path.display(),
                    error.message()
                ),
            )
        })
    }

    fn open_existing_workspace(&self, id: WorkspaceId) -> Result<Self::Workspace> {
        SqliteWorkspace::from_existing_creation_connection(
            self.prepare_existing_connection(id, true)?,
        )
    }
    fn prepare_bootstrap_source(&self, id: WorkspaceId) -> Result<Self::Workspace> {
        SqliteWorkspace::reopen_adoption(self.prepare_existing_connection(id, false)?)
    }
    fn open_adopted_workspace(
        &self,
        job: &koru_store_core::adoption::Job,
    ) -> Result<Self::Workspace> {
        adoption::open_published(self, job)
    }

    fn open_issued_workspace(&self, id: WorkspaceId) -> Result<Self::Workspace> {
        if let Some(memory) = &self.memory {
            let mut held = memory.held.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((name, _)) = held.get(&id) {
                let connection = rusqlite::Connection::open_with_flags(
                    format!("file:{}?mode=memory&cache=shared", name.as_str()),
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
                        | rusqlite::OpenFlags::SQLITE_OPEN_URI
                        | rusqlite::OpenFlags::SQLITE_OPEN_SHARED_CACHE,
                )
                .map_err(crate::db::sql_failed)?;
                return SqliteWorkspace::from_existing_creation_connection(connection);
            }
            let name = koru_sqlite::MemoryName::fresh("issued-workspace.db");
            let keeper = koru_sqlite::open_memory(&name).map_err(crate::db::sql_failed)?;
            // Retain the claim even when schema initialization fails. A later
            // opener must not mistake an abandoned partial DB for absence.
            held.insert(id, (name.clone(), keeper));
            return SqliteWorkspace::in_named_memory(&name);
        }
        let directory = self.workspace_dir(id);
        let parent = directory.parent().expect("workspace path has a parent");
        std::fs::create_dir_all(parent).map_err(|error| {
            koru_store_core::Error::new(
                koru_store_core::Code::StorageFailed,
                format!("prepare workspace parent: {error}"),
            )
        })?;
        match std::fs::create_dir(&directory) {
            Ok(()) => {
                // This exact invocation owns absence. Unlike legacy creation,
                // every failed/partial byte stays in place after issuance.
                SqliteWorkspace::open(&directory.join(WORKSPACE_FILE))
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                self.open_existing_workspace(id)
            }
            Err(error) => Err(koru_store_core::Error::new(
                koru_store_core::Code::StorageFailed,
                format!("claim issued workspace: {error}"),
            )),
        }
    }

    fn delete_workspace(&self, id: WorkspaceId) -> Result<()> {
        if let Some(memory) = &self.memory {
            memory.forget(id);
            return Ok(());
        }
        let directory = self.workspace_dir(id);
        if !directory.exists() {
            return Ok(());
        }
        std::fs::remove_dir_all(&directory).map_err(|error| {
            koru_store_core::Error::new(
                koru_store_core::Code::StorageFailed,
                format!("remove workspace {}: {error}", directory.display()),
            )
        })
    }

    fn objects(&self) -> Result<Self::Blobs> {
        if self.is_memory() {
            return Err(koru_store_core::Error::new(
                koru_store_core::Code::BlobTransferUnavailable,
                "this Store is kept in memory and holds no file bytes",
            ));
        }
        Ok(SqliteBackend::objects(self))
    }

    fn promote_legacy_object(
        &self,
        workspace: WorkspaceId,
        hash: &BlobHash,
    ) -> Result<LegacyPromotion> {
        if self.is_memory() {
            return Ok(LegacyPromotion::NoCandidate);
        }
        // The name is built from the hash, never from anything a person typed,
        // so this cannot be made to read outside the Workspace's directory.
        let candidate = self.legacy_blobs_dir(workspace).join(hash.file_name());
        SqliteBackend::objects(self).promote(&candidate, hash)
    }
}

impl MemoryWorkspaces {
    fn create(&self, id: WorkspaceId) -> Result<SqliteWorkspace> {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if held.contains_key(&id) {
            return Err(koru_store_core::Error::bare(
                koru_store_core::Code::WorkspaceExists,
            ));
        }
        let name = koru_sqlite::MemoryName::fresh("workspace.db");
        let keeper = koru_sqlite::open_memory(&name).map_err(crate::db::sql_failed)?;
        let repo = SqliteWorkspace::in_named_memory(&name)?;
        held.insert(id, (name, keeper));
        Ok(repo)
    }

    fn open(&self, id: WorkspaceId) -> Result<SqliteWorkspace> {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        let name = match held.get(&id) {
            Some((name, _)) => name.clone(),
            None => {
                let name = koru_sqlite::MemoryName::fresh("workspace.db");
                let keeper = koru_sqlite::open_memory(&name).map_err(|error| {
                    koru_store_core::Error::new(
                        koru_store_core::Code::StorageFailed,
                        format!("workspace {id} in memory failed to open: {error}"),
                    )
                })?;
                held.insert(id, (name.clone(), keeper));
                name
            }
        };
        // Opened while the map is held, so a concurrent delete cannot drop the
        // keeper between the name being read and the database being joined.
        SqliteWorkspace::in_named_memory(&name)
    }

    fn forget(&self, id: WorkspaceId) {
        self.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
    }
}

#[cfg(test)]
mod tests;
