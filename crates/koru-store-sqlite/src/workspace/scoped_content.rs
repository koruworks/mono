// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::collaboration::ResourceKind;
use koru_store_core::local_read_publication::RepositoryReadBasis;
use koru_store_core::scoped_content::Commit;

fn validate(connection: &Connection, commit: &Commit, content_position: bool) -> Result<()> {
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
    for (index, (id, expected)) in [
        (commit.governance, &commit.governance_version),
        (descriptor.resource, &commit.content_version),
    ]
    .into_iter()
    .enumerate()
    {
        if index == 1 && !content_position {
            continue;
        }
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
        validate(&tx, commit, true)?;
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
        validate(&tx, commit, true)?;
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

    pub(super) fn publish_live_content(
        &mut self,
        commit: &Commit,
        local: &RepositoryReadBasis,
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        bind_local_target(commit, local)?;
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        // Already accepted frozen bytes stay readable across later typing.
        // Original descriptor/governance/local audience must still be current.
        validate(&tx, commit, false)?;
        super::read_publication::check(&tx, local)?;
        publish()?;
        tx.rollback().map_err(sql_failed)
    }

    pub(super) fn commit_live_content(
        &mut self,
        commit: &Commit,
        local: &RepositoryReadBasis,
        reserve: &mut dyn FnMut(&mut dyn FnMut() -> Result<()>) -> Result<()>,
    ) -> Result<u64> {
        bind_local_target(commit, local)?;
        if commit.batch.origins.len() != commit.batch.updates.len()
            || commit.batch.origins.iter().any(|origin| !matches!(
                origin,
                UpdateOrigin::SharedContentV1 { delivery }
                    if matches!(delivery.carrier, koru_store_core::scoped_content::Carrier::Collaborator { .. })
            ))
        {
            return Err(Error::bare(Code::Forbidden));
        }
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        validate(&tx, commit, true)?;
        super::read_publication::check(&tx, local)?;
        let mut tx = Some(tx);
        let mut head = None;
        // The caller's catalog reservation surrounds the actual durable
        // append+commit, and its original session/control recheck runs here,
        // after acquiring this workspace writer. Never call the effect twice.
        reserve(&mut || {
            let tx = tx.take().ok_or_else(|| Error::bare(Code::Internal))?;
            let committed = collaboration::append(&tx, &commit.batch)?;
            tx.commit().map_err(sql_failed)?;
            head = Some(committed);
            Ok(())
        })?;
        head.ok_or_else(|| Error::bare(Code::Internal))
    }
}

fn bind_local_target(commit: &Commit, local: &RepositoryReadBasis) -> Result<()> {
    if local.workspace != commit.descriptor.workspace
        || local.document != commit.descriptor.resource
        || local.shared.is_none()
    {
        return Err(Error::bare(Code::Forbidden));
    }
    Ok(())
}

#[cfg(test)]
mod tests;
