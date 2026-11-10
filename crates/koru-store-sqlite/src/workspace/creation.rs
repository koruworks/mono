// SPDX-License-Identifier: MPL-2.0

//! Durable initial manifest and local custody. No current-host authority is
//! inferred here; the final catalog publication has its own live attempt fence.

use super::*;
use koru_store_core::creation::{Preparation, PreparationStatus};

impl SqliteWorkspace {
    pub(crate) fn from_existing_creation_connection(connection: Connection) -> Result<Self> {
        // Published seals were created at version 16. A retry never migrates or
        // constructs missing schema; supported recovery is a separate action.
        if db::user_version(&connection)? != WORKSPACE_SCHEMA_VERSION {
            return Err(Error::bare(Code::CreationUnavailable));
        }
        let retained: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM workspace_creation_custody WHERE singleton = 1",
                [],
                |row| row.get(0),
            )
            .map_err(sql_failed)?;
        if retained != 1 {
            // Even a current empty schema is not fresh ownership. A crash
            // before the first manifest/seal COMMIT stays incomplete.
            return Err(Error::bare(Code::CreationUnavailable));
        }
        Ok(Self { connection })
    }
    pub(super) fn prepare_creation_atomic(
        &mut self,
        preparation: &Preparation,
    ) -> Result<PreparationStatus> {
        let request = &preparation.request;
        let seal = &preparation.seal;
        seal.check_request(request)?;
        let canonical = request.intent.canonical()?;
        let encoded = serde_json::to_vec(seal).map_err(|_| Error::bare(Code::InvalidRequest))?;
        // Decode/hash/proof work is outside the SQLite writer. Only this exact
        // private, complete initial manifest can enter a fresh repository.
        preparation.validate()?;
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        let previous: Option<(String, String, Vec<u8>, Vec<u8>)> = tx.query_row(
            "SELECT workspace_id, manifest_id, request_bytes, seal_json FROM workspace_creation_custody WHERE singleton = 1",
            [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        ).optional().map_err(sql_failed)?;
        if let Some((workspace, manifest, stored, bytes)) = previous {
            // This is canonical owned JSON, compared with the already verified
            // exact candidate. No signature work runs under the SQL writer.
            if bytes != encoded
                || stored != canonical
                || workspace != seal.allocation.workspace.to_storage()
                || manifest != seal.allocation.manifest.to_storage()
            {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
            let kind: Option<String> = tx
                .query_row(
                    "SELECT kind FROM loro_documents WHERE id = ?1",
                    [&manifest],
                    |row| row.get(0),
                )
                .optional()
                .map_err(sql_failed)?;
            if kind.as_deref() != Some(DocumentKind::Manifest.as_str()) {
                return Err(Error::bare(Code::CorruptState));
            }
            tx.commit().map_err(sql_failed)?;
            // Noncreating retry openers intentionally defer even connection
            // configuration until the exact retained request/seal is checked.
            // The adopted repository still needs the ordinary FK/durability
            // policy for subsequent writes; this performs no migration.
            koru_sqlite::configure("workspace", &self.connection)
                .map_err(|error| Error::new(Code::StorageFailed, error.to_string()))?;
            return Ok(PreparationStatus::Replayed);
        }
        // Every current schema table starts empty. Unknown or partial retained
        // rows are not permission to overwrite a repository, even when its
        // document index is empty. This also protects orphaned blob metadata.
        let tables: Vec<String> = {
            let mut statement = tx.prepare("SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%'").map_err(sql_failed)?;
            statement
                .query_map([], |row| row.get(0))
                .map_err(sql_failed)?
                .collect::<std::result::Result<_, _>>()
                .map_err(sql_failed)?
        };
        for table in tables {
            let quoted = table.replace('"', "\"\"");
            let occupied: bool = tx
                .query_row(
                    &format!("SELECT EXISTS(SELECT 1 FROM \"{quoted}\")"),
                    [],
                    |row| row.get(0),
                )
                .map_err(sql_failed)?;
            if occupied {
                return Err(Error::bare(Code::WorkspaceExists));
            }
        }
        let batch = &preparation.manifest;
        tx.execute("INSERT INTO loro_documents (id, kind, latest_checkpoint_seq, version_vector, frontiers, updated_at) VALUES (?1, ?2, NULL, x'', x'', ?3)",
            params![batch.document.to_storage(), DocumentKind::Manifest.as_str(), batch.received_at.millis()]).map_err(sql_failed)?;
        collaboration::append(&tx, batch)?;
        tx.execute("INSERT INTO workspace_creation_custody(singleton, workspace_id, manifest_id, request_bytes, seal_json) VALUES(1, ?1, ?2, ?3, ?4)",
            params![seal.allocation.workspace.to_storage(), seal.allocation.manifest.to_storage(), canonical, encoded]).map_err(sql_failed)?;
        tx.commit().map_err(sql_failed)?;
        Ok(PreparationStatus::Prepared)
    }
}

#[cfg(test)]
mod tests;
