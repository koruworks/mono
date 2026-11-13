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
    let receipt = collaboration::activation(&tx)?;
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
                || collaboration::descriptor(&tx, basis.document)?.as_ref()
                    != Some(&expected.descriptor)
            {
                return Err(Error::bare(Code::Forbidden));
            }
            let current: Vec<u8> = tx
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
    let exists: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM loro_documents WHERE id=?1)",
            [basis.document.to_storage()],
            |row| row.get(0),
        )
        .map_err(sql_failed)?;
    if !exists {
        return Err(Error::bare(Code::DocumentNotFound));
    }
    publish()?;
    tx.rollback().map_err(sql_failed)
}
