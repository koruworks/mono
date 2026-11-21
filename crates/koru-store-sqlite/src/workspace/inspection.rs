// SPDX-License-Identifier: MPL-2.0

//! Reuse the repository's readers and the recovery loader without its opener.

use super::*;
use koru_store_core::ids::WorkspaceId;
use koru_store_core::manifest::Manifest;
use koru_store_core::ports::Opened;
use koru_store_core::service::{VerifiedWorkspaceManifest, WorkspaceManifestInspection};
mod document;

// Explicit disposable persistence lane, never part of ordinary unit tests.
#[cfg(all(test, feature = "disk-tests"))]
mod disk_tests;

impl SqliteWorkspace {
    /// A retention decision over the already pinned, read-only snapshot. It
    /// grants no access and never authenticates a member. Unknown bytes stay.
    pub(crate) fn inspect_retention(
        &self,
        workspace: WorkspaceId,
    ) -> Result<koru_store_core::service::WorkspaceRetentionInspection> {
        use koru_store_core::service::WorkspaceRetentionInspection;
        if self.shared_activation()?.is_some() {
            return Ok(WorkspaceRetentionInspection::Shared);
        }
        let documents = self.documents()?;
        if !self.resource_descriptors()?.is_empty()
            || attachment_remnants(&self.connection)?
            || documents
                .iter()
                .any(|row| row.kind == DocumentKind::Governance)
        {
            return Err(Error::new(
                Code::CorruptState,
                "orphaned shared authority is retained",
            ));
        }
        let mut manifests = documents
            .iter()
            .filter(|row| row.kind == DocumentKind::Manifest);
        let state = manifests
            .next()
            .ok_or_else(|| Error::bare(Code::CorruptState))?;
        if manifests.next().is_some() {
            return Err(Error::bare(Code::CorruptState));
        }
        let Opened::Normal(live) = koru_store_core::recovery::open_document(self, state.id)? else {
            return Err(Error::new(
                Code::CorruptState,
                "unverified manifest is retained",
            ));
        };
        let manifest = Manifest::from_snapshot(&live.export_snapshot()?)?;
        if manifest.workspace_id() != Some(workspace)
            || !matches!(manifest.schema_version(), Some(1..=2))
            || manifest.version().is_empty()
            || manifest.has_shared_history()
            || manifest.created_at().is_none()
            || manifest.name().is_none_or(|name| name.trim().is_empty())
        {
            return Err(Error::new(
                Code::CorruptState,
                "unknown workspace authority is retained",
            ));
        }
        let version = manifest.version();
        for frame in self.updates_after(state.id, None)? {
            let metadata = loro::LoroDoc::decode_import_blob_meta(&frame.bytes, true)
                .map_err(|_| Error::bare(Code::CorruptState))?;
            if !version.includes_vv(&metadata.partial_end_vv) {
                return Err(Error::new(
                    Code::CrdtRejected,
                    "pending manifest authority is retained",
                ));
            }
        }
        Ok(WorkspaceRetentionInspection::Private)
    }

    pub(crate) fn prepare_retention_reservation(connection: Connection) -> Result<Self> {
        // Match koru-sqlite's existing bounded busy policy. No configure/DDL or
        // migration: the caller opened only an existing repository.
        connection
            .busy_timeout(std::time::Duration::from_secs(2))
            .map_err(sql_failed)?;
        connection
            .execute_batch("BEGIN IMMEDIATE; PRAGMA query_only=ON;")
            .map_err(sql_failed)?;
        if db::user_version(&connection)? != WORKSPACE_SCHEMA_VERSION {
            return Err(Error::new(
                Code::ReadOnly,
                "unknown workspace schema is retained",
            ));
        }
        Ok(Self { connection })
    }

    /// Refusal-only legacy reader classification. This scans document-type
    /// metadata, never Loro snapshots or history, and never migrates. The
    /// transaction makes schema and authority rows one consistent read view.
    pub(crate) fn inspect_authority_metadata(
        connection: Connection,
        workspace: WorkspaceId,
    ) -> Result<bool> {
        connection
            .execute_batch("PRAGMA query_only = ON; BEGIN DEFERRED")
            .map_err(sql_failed)?;
        Self::authority_metadata(&connection, workspace)
    }

    pub(crate) fn authority_metadata(
        connection: &Connection,
        workspace: WorkspaceId,
    ) -> Result<bool> {
        let version = db::user_version(&connection)?;
        if version == 0 || version > WORKSPACE_SCHEMA_VERSION {
            return Err(Error::bare(if version > WORKSPACE_SCHEMA_VERSION {
                Code::SchemaTooNew
            } else {
                Code::CorruptState
            }));
        }
        let authority_tables: i64 = connection.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('shared_activation', 'resource_descriptors')", [], |row| row.get(0)
        ).map_err(sql_failed)?;
        if authority_tables != if version >= 13 { 2 } else { 0 } {
            return Err(Error::bare(Code::CorruptState));
        }
        // Every supported pre-13 schema has this same type metadata. Unknown
        // kinds and orphan governance cannot establish private custody.
        let manifests: i64 = connection
            .query_row(
                "SELECT count(*) FROM (SELECT 1 FROM loro_documents WHERE kind='manifest' LIMIT 2)",
                [],
                |row| row.get(0),
            )
            .map_err(sql_failed)?;
        // Explicit binary ranges allow a kind index to prove absence without
        // scanning every content row. Old schemas can answer without migrating.
        let foreign: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM loro_documents WHERE kind < 'document' OR (kind > 'document' AND kind < 'manifest') OR kind > 'manifest')", [], |row| row.get(0)
        ).map_err(sql_failed)?;
        if version >= 13 {
            if let Some(receipt) = super::collaboration::activation(&connection)? {
                if receipt.genesis.body.basis.workspace != workspace {
                    return Err(Error::bare(Code::CorruptState));
                }
                return Ok(true);
            }
            let descriptors: bool = connection
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM resource_descriptors)",
                    [],
                    |row| row.get(0),
                )
                .map_err(sql_failed)?;
            if descriptors {
                return Err(Error::bare(Code::CorruptState));
            }
        }
        if attachment_remnants(connection)? {
            return Err(Error::bare(Code::CorruptState));
        }
        if manifests != 1 || foreign {
            return Err(Error::bare(Code::CorruptState));
        }
        Ok(false)
    }

    /// Pin the SQLite snapshot while serialized with Store catalog changes.
    /// Reading user_version starts the deferred transaction's read view.
    pub(crate) fn prepare_manifest_inspection(connection: Connection) -> Result<Self> {
        // Connection-local guards only. No configure, migrations or DDL. BEGIN
        // pins one consistent snapshot for schema, discovery and journal reads.
        connection
            .execute_batch("PRAGMA query_only = ON; BEGIN DEFERRED")
            .map_err(sql_failed)?;
        let version = db::user_version(&connection)?;
        if version != WORKSPACE_SCHEMA_VERSION {
            return Err(Error::new(
                if version > WORKSPACE_SCHEMA_VERSION {
                    Code::SchemaTooNew
                } else {
                    Code::CorruptState
                },
                format!(
                    "workspace inspection requires schema {WORKSPACE_SCHEMA_VERSION}; found {version}"
                ),
            ));
        }
        // Intentionally bypass from_connection: it creates/migrates. This
        // private read-only handle uses the exact ordinary repository readers.
        Ok(Self { connection })
    }

    /// Replay only the captured durable view, with no Store mutex held.
    pub(crate) fn inspect_prepared_manifest(
        self,
        workspace: WorkspaceId,
    ) -> Result<WorkspaceManifestInspection> {
        let repo = self;
        let documents = repo.documents()?;
        let mut manifests = documents
            .iter()
            .filter(|d| d.kind == DocumentKind::Manifest);
        let Some(state) = manifests.next() else {
            return Err(Error::new(Code::CorruptState, "workspace has no manifest"));
        };
        if manifests.next().is_some() {
            return Err(Error::new(
                Code::CorruptState,
                "workspace has multiple manifests",
            ));
        }
        let live = match koru_store_core::recovery::open_document(&repo, state.id)? {
            Opened::Recovered(_, recovery) => {
                return Ok(WorkspaceManifestInspection::Recovered(recovery));
            }
            Opened::Fresh(_) => {
                return Err(Error::new(
                    Code::CorruptState,
                    "manifest disappeared during inspection",
                ));
            }
            Opened::Normal(live) => live,
        };
        let manifest = Manifest::from_snapshot(&live.export_snapshot()?)?;
        if manifest.version().is_empty() {
            return Ok(WorkspaceManifestInspection::Pending { manifest: state.id });
        }
        // Activation stamps the manifest with the shared format, which reads
        // as too new to a private reader. It is a known format here exactly
        // when this repository's own activation receipt names that stamp; a
        // stamp on a manifest no receipt vouches for stays refused.
        // The receipt is read only for a manifest stamped shared, as before:
        // a private inspection never depends on reading it. A shared one is
        // known exactly when the receipt names its stamp.
        let receipt = match manifest.schema_version() {
            Some(koru_store_core::collaboration::SHARED_MANIFEST_FORMAT) => repo
                .shared_activation()?
                .filter(|receipt| manifest.matches_shared(receipt)),
            _ => None,
        };
        let format_known = match manifest.schema_version() {
            Some(1..=koru_store_core::version::CRDT_SCHEMA_VERSION) => true,
            Some(koru_store_core::collaboration::SHARED_MANIFEST_FORMAT) => receipt.is_some(),
            _ => false,
        };
        if manifest.workspace_id() != Some(workspace) || !format_known {
            return Err(Error::new(
                Code::CorruptState,
                "manifest identity or format is invalid",
            ));
        }
        let name = manifest
            .name()
            .ok_or_else(|| Error::new(Code::CorruptState, "manifest name is missing"))?;
        let created_at = manifest
            .created_at()
            .ok_or_else(|| Error::new(Code::CorruptState, "manifest creation time is missing"))?;
        if name.trim().is_empty() {
            return Err(Error::new(Code::CorruptState, "manifest name is empty"));
        }
        let unavailable: std::collections::BTreeSet<_> = match &receipt {
            Some(receipt) => repo.shared_unavailable_resources(receipt.genesis_id)?,
            None => Vec::new(),
        }
        .into_iter()
        .collect();
        let members = documents
            .iter()
            .filter(|d| {
                d.id == state.id || (manifest.contains(d.id) && !unavailable.contains(&d.id))
            })
            .map(|d| d.id)
            .collect();
        Ok(WorkspaceManifestInspection::Verified(
            VerifiedWorkspaceManifest {
                manifest: state.id,
                workspace,
                name,
                created_at,
                icon: manifest.icon_state(),
                color: manifest.color_state(),
                pinned: manifest.pinned().unwrap_or(false),
                archived: manifest.archived().unwrap_or(false),
                deleted_at: manifest.workspace_deleted_at(),
                documents: members,
                governed: receipt.is_some(),
            },
        ))
    }
}

/// A seal without a receipt is corruption, never private custody. Existing
/// pre-15 repositories legitimately lack both tables; no migration is run.
fn attachment_remnants(connection: &Connection) -> Result<bool> {
    let version = db::user_version(connection)?;
    let unavailable_marks: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='shared_unavailable_resources')",
        [],
        |row| row.get(0),
    ).map_err(sql_failed)?;
    if unavailable_marks != (version >= 21) {
        return Err(Error::bare(Code::CorruptState));
    }
    if unavailable_marks
        && connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM shared_unavailable_resources)",
                [],
                |row| row.get::<_, bool>(0),
            )
            .map_err(sql_failed)?
    {
        return Ok(true);
    }
    // Admission rows exist only beside a shared activation (schema 17).
    let admission: i64 = connection.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('admission_resource_fence','admission_fence_history','admission_results','admission_outbox')", [], |r| r.get(0)).map_err(sql_failed)?;
    if admission != if version >= 17 { 4 } else { 0 } {
        return Err(Error::bare(Code::CorruptState));
    }
    if admission != 0
        && connection.query_row("SELECT EXISTS(SELECT 1 FROM admission_resource_fence) OR EXISTS(SELECT 1 FROM admission_results) OR EXISTS(SELECT 1 FROM admission_outbox) OR EXISTS(SELECT 1 FROM admission_fence_history)", [], |r| r.get::<_, bool>(0)).map_err(sql_failed)?
    {
        return Ok(true);
    }
    let tables:i64=connection.query_row("SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('shared_attachment_seal','shared_attachment_grants')",[],|r|r.get(0)).map_err(sql_failed)?;
    if tables != if version >= 15 { 2 } else { 0 } {
        return Err(Error::bare(Code::CorruptState));
    }
    if tables == 0 {
        return Ok(false);
    }
    connection.query_row("SELECT EXISTS(SELECT 1 FROM shared_attachment_seal) OR EXISTS(SELECT 1 FROM shared_attachment_grants)",[],|r|r.get(0)).map_err(sql_failed)
}
