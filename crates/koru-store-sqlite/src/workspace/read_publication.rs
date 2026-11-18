// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::local_read_publication::RepositoryReadBasis;

pub(super) fn publish(
    connection: &mut Connection,
    basis: &RepositoryReadBasis,
    publish: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let tx = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(sql_failed)?;
    check(&tx, basis)?;
    publish()?;
    tx.rollback().map_err(sql_failed)
}

pub(super) fn check(connection: &Connection, basis: &RepositoryReadBasis) -> Result<()> {
    let receipt = collaboration::activation(connection)?;
    match (&basis.shared, receipt) {
        (None, None) => {}
        (Some(expected), Some(receipt))
            if receipt.genesis_id == expected.genesis
                && receipt.genesis.body.basis.workspace == basis.workspace
                && receipt.genesis.body.governance == expected.governance =>
        {
            if expected.descriptor.resource != basis.document
                || expected.descriptor.workspace != basis.workspace
                || expected.descriptor.genesis != expected.genesis
                || collaboration::descriptor(connection, basis.document)?.as_ref()
                    != Some(&expected.descriptor)
            {
                return Err(Error::bare(Code::Forbidden));
            }
            let current: Vec<u8> = connection
                .query_row(
                    "SELECT version_vector FROM loro_documents WHERE id=?1",
                    [expected.governance.to_storage()],
                    |row| row.get(0),
                )
                .map_err(sql_failed)?;
            if current != expected.governance_version {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
        }
        _ => return Err(Error::bare(Code::Forbidden)),
    }
    let exists: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM loro_documents WHERE id=?1)",
            [basis.document.to_storage()],
            |row| row.get(0),
        )
        .map_err(sql_failed)?;
    if !exists {
        return Err(Error::bare(Code::DocumentNotFound));
    }
    Ok(())
}

pub(super) fn publish_own_copy_export(
    connection: &mut Connection,
    basis: &RepositoryReadBasis,
    manifest: &koru_store_core::shared_blobs::StorageCut,
    resources: Option<&[(koru_store_core::shared_blobs::StorageCut, String)]>,
    blobs: &[&koru_store_core::shared_blobs::BlobCheck],
    publish: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let tx = connection
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(sql_failed)?;
    check(&tx, basis)?;
    let shared = basis
        .shared
        .as_ref()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    if basis.document != manifest.resource
        || shared.descriptor.kind != koru_store_core::collaboration::ResourceKind::Manifest
        || super::shared_blobs::position(&tx, manifest.resource)? != *manifest
    {
        return Err(Error::bare(Code::IdempotencyConflict));
    }
    if let Some(resources) = resources {
        for (cut, _) in resources {
            if super::shared_blobs::position(&tx, cut.resource)? != *cut {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
        }
    }
    for blob in blobs {
        if blob.manifest_cut != *manifest
            || blob.descriptor.genesis != shared.genesis
            || blob.descriptor.workspace != basis.workspace
        {
            return Err(Error::bare(Code::Forbidden));
        }
        super::shared_blobs::check_read(&tx, blob)?;
    }
    publish()?;
    tx.rollback().map_err(sql_failed)
}
