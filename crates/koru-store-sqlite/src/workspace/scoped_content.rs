// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::collaboration::ResourceKind;
use koru_store_core::scoped_content::Commit;

fn validate(connection: &Connection, commit: &Commit) -> Result<()> {
    let receipt =
        collaboration::activation(connection)?.ok_or_else(|| Error::bare(Code::Forbidden))?;
    let descriptor = collaboration::descriptor(connection, commit.batch.document)?
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    if descriptor != commit.descriptor
        || descriptor.kind != ResourceKind::Content
        || descriptor.format != 1
        || descriptor.workspace != receipt.genesis.body.basis.workspace
        || descriptor.genesis != receipt.genesis_id
        || commit.governance != receipt.genesis.body.governance
    {
        return Err(Error::bare(Code::Forbidden));
    }
    for (id, expected) in [
        (commit.governance, &commit.governance_version),
        (descriptor.resource, &commit.content_version),
    ] {
        let encoded: Vec<u8> = connection
            .query_row(
                "SELECT version_vector FROM loro_documents WHERE id=?1",
                [id.to_storage()],
                |row| row.get(0),
            )
            .map_err(sql_failed)?;
        let current = if encoded.is_empty() {
            loro::VersionVector::default()
        } else {
            loro::VersionVector::decode(&encoded).map_err(|_| Error::bare(Code::CorruptState))?
        };
        if &current != expected {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
    }
    Ok(())
}

impl SqliteWorkspace {
    pub(super) fn publish_scoped_content(
        &mut self,
        commit: &Commit,
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        // Reserve the writer slot through publication, including under WAL.
        // No bytes are derived here and this transaction writes no rows.
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        validate(&tx, commit)?;
        publish()?;
        // Even an empty IMMEDIATE COMMIT advances data_version in shared-cache
        // SQLite. Release this read-only reservation without an empty commit.
        tx.rollback().map_err(sql_failed)
    }
    pub(super) fn commit_scoped_content(&mut self, commit: &Commit) -> Result<u64> {
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        validate(&tx, commit)?;
        if commit
            .batch
            .origins
            .iter()
            .any(|origin| !matches!(origin, UpdateOrigin::SharedContentV1 { .. }))
        {
            return Err(Error::bare(Code::Forbidden));
        }
        let head = collaboration::append(&tx, &commit.batch)?;
        tx.commit().map_err(sql_failed)?;
        Ok(head)
    }
}

#[cfg(test)]
mod tests;
