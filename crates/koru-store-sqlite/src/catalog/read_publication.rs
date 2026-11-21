// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::local_read_publication::CatalogObservation;
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) fn next_incarnation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn observe(connection: &Connection, incarnation: u64) -> Result<CatalogObservation> {
    Ok(CatalogObservation {
        incarnation,
        data_version: connection
            .query_row("PRAGMA main.data_version", [], |row| row.get(0))
            .map_err(sql_failed)?,
        total_changes: connection.total_changes(),
    })
}

impl SqliteCatalog {
    /// Worker-only exact basis comparison after the cheap observation moves.
    /// These are original authority inputs, not a new read admission. Owned
    /// overlays have no revision: retain their entire immutable comparison
    /// value, including the private snapshot, base and writer.
    pub(crate) fn original_read_basis(
        &mut self,
        workspace: WorkspaceId,
        document: DocumentId,
    ) -> Result<(CatalogObservation, Vec<u8>)> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        let scope = root_catalog::local_user_scope(&tx)?;
        let placement: Option<(String, Option<i64>)> = tx
            .query_row(
                "SELECT owner, deleted_at FROM workspaces WHERE id=?1",
                [workspace.to_storage()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(sql_failed)?;
        let owner = placement
            .as_ref()
            .and_then(|(owner, _)| ProfileId::parse(owner));
        let profile: Option<(String, Option<String>, Option<i64>)> = match owner {
            Some(owner) => tx
                .query_row(
                    "SELECT kind, account, removed_at FROM profiles WHERE id=?1",
                    [owner.to_storage()],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()
                .map_err(sql_failed)?,
            None => None,
        };
        // Begin/Step/Keep is not itself a new read-denial policy. Its exact
        // original value is nevertheless part of lifecycle continuity, so a
        // permit cannot silently survive a changed removal attempt.
        let removal: Option<String> = match owner {
            Some(owner) => tx
                .query_row(
                    "SELECT value FROM store_state WHERE key=?1",
                    [koru_store_core::profile_removal::removal_key(owner)],
                    |row| row.get(0),
                )
                .optional()
                .map_err(sql_failed)?,
            None => None,
        };
        let mut units = vec![CatalogUnitRef::Workspace { workspace }];
        if let Some(profile) = owner {
            units.push(CatalogUnitRef::Profile { profile });
        }
        let mut roots = Vec::new();
        for unit in units {
            let durable = root_catalog::root_catalog_unit(&tx, scope, unit)?
                .map(|row| (row.revision, row.snapshot));
            let overlay = root_catalog::root_catalog_overlay(&tx, scope, unit)?
                .map(|row| (row.base_vv, row.private_snapshot, row.writer_peer_id));
            roots.push((unit.kind().as_str(), unit.subject_id(), durable, overlay));
        }
        let location: Option<String> = tx
            .query_row(
                "SELECT workspace_id FROM document_locations WHERE document_id=?1",
                [document.to_storage()],
                |row| row.get(0),
            )
            .optional()
            .map_err(sql_failed)?;
        let bytes = serde_json::to_vec(&(
            scope.to_storage(),
            placement,
            profile,
            removal,
            roots,
            location,
        ))
        .map_err(|_| Error::bare(Code::Internal))?;
        let observation = observe(&tx, self.read_incarnation)?;
        tx.rollback().map_err(sql_failed)?;
        Ok((observation, bytes))
    }

    /// Cheap change detector only. Runtime catalog mutations are row DML;
    /// migrations/DDL precede this connection's publication permits. SQLite's
    /// data_version omits this connection's writes; total_changes omits other
    /// connections, hence both. REPLACE's insertion still changes the count.
    pub(crate) fn read_observation(&self) -> Result<CatalogObservation> {
        observe(&self.connection, self.read_incarnation)
    }

    /// The caller already owns the workspace writer and current authority.
    /// No callback may await, acquire another Store, or mutate this catalog.
    pub(crate) fn publish_at_observation(
        &mut self,
        expected: CatalogObservation,
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.publish_at_manifest_locations(expected, &[], publish)
    }

    pub(super) fn publish_at_manifest_locations(
        &mut self,
        expected: CatalogObservation,
        locations: &[(DocumentId, Option<WorkspaceId>)],
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        if observe(&tx, self.read_incarnation)? != expected {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        for (document, owner) in locations {
            if locate_document(&tx, *document)? != *owner {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
        }
        publish()?;
        // An empty commit can move another connection's data_version.
        tx.rollback().map_err(sql_failed)
    }
}

#[cfg(test)]
mod tests;
