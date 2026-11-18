// SPDX-License-Identifier: MPL-2.0

//! An admitted local member's write to a shared workspace, in one transaction.

use super::*;
use koru_store_core::collaboration::ResourceKind;
use koru_store_core::ports::SeededDocument;
use koru_store_core::shared_local::{LocalCommit, LocalCommitted};

/// Where a test stops the transaction, to show a crash leaves neither the
/// manifest change nor its descriptors.
#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum FailPoint {
    AfterDescriptors,
    AfterJournal,
}

#[cfg(test)]
thread_local! {
    pub(crate) static FAIL_LOCAL_COMMIT: std::cell::Cell<Option<FailPoint>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
fn fail_at(point: FailPoint) -> Result<()> {
    if FAIL_LOCAL_COMMIT.with(|slot| slot.get()) == Some(point) {
        return Err(Error::new(Code::StorageFailed, "injected crash"));
    }
    Ok(())
}

impl SqliteWorkspace {
    pub(super) fn commit_local(
        &mut self,
        commit: &LocalCommit<'_>,
        recheck_owners: &mut dyn FnMut() -> Result<()>,
    ) -> Result<LocalCommitted> {
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        let active: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM shared_activation WHERE singleton = 1)",
                [],
                |row| row.get(0),
            )
            .map_err(sql_failed)?;
        if !active {
            return Err(Error::bare(Code::Forbidden));
        }
        // This writer is reserved; another workspace's claim on a resource
        // this commit describes is read now, as close to the commit as two
        // databases allow (workspace then catalog, never the reverse).
        recheck_owners()?;
        let receipt = commit.receipt;
        let body = &receipt.genesis.body;
        // Descriptors are written with the activation and never change, so a
        // governance descriptor bound to this genesis proves the receipt is
        // this workspace's.
        let governance = collaboration::descriptor(&tx, body.governance)?
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        if governance.kind != ResourceKind::Governance
            || governance.genesis != receipt.genesis_id
            || governance.workspace != body.basis.workspace
        {
            return Err(Error::bare(Code::Forbidden));
        }
        // Admission was decided at this governance position; a fact that
        // landed since could have removed or demoted the member.
        collaboration::same_position(&tx, body.governance, &commit.governance_version)?;
        if let Some(reading) = commit.reading {
            check_reading_commit(&tx, commit, reading)?;
        }
        if let Some(publication) = commit.publication {
            let branch = super::local_pending::read(&tx, publication.branch_id)?
                .ok_or_else(|| Error::bare(Code::Forbidden))?;
            if matches!(
                branch.status,
                koru_store_core::local_pending::LocalPendingStatus::Held(_)
            ) {
                return Err(koru_store_core::local_pending::authoritative_denial(
                    "local pending branch is held",
                ));
            }
            let expected_document = commit
                .create
                .as_ref()
                .map_or(commit.batch.document, |new| new.id);
            let expected_kind = if commit.create.is_some() || commit.kind == ResourceKind::Content {
                koru_store_core::local_pending::LocalPendingResourceKind::Content
            } else {
                koru_store_core::local_pending::LocalPendingResourceKind::Manifest
            };
            if branch.workspace != body.basis.workspace
                || branch.document != expected_document
                || branch.kind != expected_kind
                || branch.basis.as_ref() != Some(&publication.basis)
                || branch.status != koru_store_core::local_pending::LocalPendingStatus::Pending
                || publication.basis.genesis != receipt.genesis_id
                || !commit.batch.origins.iter().all(|origin| {
                    matches!(origin,
                    UpdateOrigin::SharedContentV1 { delivery } if delivery.actor == branch.actor
                        && delivery.generation == publication.basis.membership.generation)
                })
            {
                return Err(Error::bare(Code::Forbidden));
            }
        }
        let batch = commit.batch;
        let target = collaboration::descriptor(&tx, batch.document)?
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        let expected_format = match commit.kind {
            ResourceKind::Content => 1,
            ResourceKind::Manifest => koru_store_core::collaboration::SHARED_MANIFEST_FORMAT,
            ResourceKind::Governance => return Err(Error::bare(Code::Forbidden)),
        };
        if target.kind != commit.kind
            || target.format != expected_format
            || target.workspace != body.basis.workspace
            || target.genesis != receipt.genesis_id
            || (commit.kind == ResourceKind::Manifest && batch.document != body.manifest)
        {
            return Err(Error::bare(Code::Forbidden));
        }
        if batch
            .origins
            .iter()
            .any(|origin| !matches!(origin, UpdateOrigin::SharedContentV1 { .. }))
        {
            return Err(Error::bare(Code::Forbidden));
        }
        if commit.kind == ResourceKind::Content
            && (!commit.descriptors.is_empty() || commit.create.is_some())
        {
            return Err(Error::bare(Code::InvalidRequest));
        }
        if let Some(new) = &commit.create {
            if !commit
                .descriptors
                .iter()
                .any(|descriptor| descriptor.resource == new.id)
            {
                return Err(Error::bare(Code::InvalidRequest));
            }
            if let Some(record) = &new.creation {
                tx.execute(
                    "DELETE FROM document_creations WHERE created_at < ?1",
                    params![record.expires_before.millis()],
                )
                .map_err(sql_failed)?;
                let existing: Option<(String, String, Vec<u8>)> = tx
                    .query_row(
                        "SELECT request_hash, document_id, initial_update
                           FROM document_creations
                          WHERE scope = ?1 AND request_key = ?2",
                        params![record.scope, record.key],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                    )
                    .optional()
                    .map_err(sql_failed)?;
                if let Some((request_hash, document, initial_update)) = existing {
                    if request_hash != record.request_hash {
                        return Err(Error::new(
                            Code::IdempotencyConflict,
                            "that idempotency key was already used for a different request",
                        ));
                    }
                    let document = DocumentId::parse(&document)
                        .ok_or_else(|| Error::bare(Code::CorruptState))?;
                    if commit.publication.is_some()
                        && (document != new.id
                            || new
                                .initial
                                .as_ref()
                                .is_none_or(|initial| initial.bytes != initial_update))
                    {
                        return Err(Error::bare(Code::IdempotencyConflict));
                    }
                    // Nothing is written: the request already landed.
                    return Ok(LocalCommitted::Replayed(SeededDocument {
                        document,
                        initial_update,
                        replayed: true,
                    }));
                }
            }
            if let Some(attachment) = &new.attachment {
                if commit.kind != ResourceKind::Manifest
                    || commit.publication.is_some()
                    || new.initial.is_none()
                    || new.creation.is_none()
                    || attachment.genesis != receipt.genesis_id
                    || attachment.governance_version != commit.governance_version
                {
                    return Err(Error::bare(Code::Forbidden));
                }
                if super::shared_blobs::position(&tx, body.manifest)? != attachment.manifest_cut {
                    return Err(Error::bare(Code::IdempotencyConflict));
                }
            }
            let (version_vector, frontiers) = new
                .initial
                .as_ref()
                .map(|initial| (initial.version_vector.clone(), initial.frontiers.clone()))
                .unwrap_or_default();
            let inserted = tx
                .execute(
                    "INSERT OR IGNORE INTO loro_documents
                       (id, kind, latest_checkpoint_seq, version_vector, frontiers, updated_at)
                     VALUES (?1, ?2, NULL, ?3, ?4, ?5)",
                    params![
                        new.id.to_storage(),
                        DocumentKind::Document.as_str(),
                        version_vector,
                        frontiers,
                        batch.received_at.millis()
                    ],
                )
                .map_err(sql_failed)?;
            if inserted == 0 {
                return Err(Error::new(
                    Code::DocumentExists,
                    "already in this workspace",
                ));
            }
            if let Some(initial) = &new.initial {
                if !matches!(initial.origin, UpdateOrigin::SharedContentV1 { .. }) {
                    return Err(Error::bare(Code::Forbidden));
                }
                let origin =
                    serde_json::to_vec(&initial.origin).map_err(|_| Error::bare(Code::Internal))?;
                tx.execute(
                    "INSERT INTO loro_updates
                       (document_id, seq, update_bytes, received_at, from_client, origin_json)
                     VALUES (?1, 1, ?2, ?3, NULL, ?4)",
                    params![
                        new.id.to_storage(),
                        initial.bytes,
                        batch.received_at.millis(),
                        origin
                    ],
                )
                .map_err(sql_failed)?;
                if let Some(record) = &new.creation {
                    tx.execute(
                        "INSERT INTO document_creations
                           (scope, request_key, request_hash, document_id, initial_update, created_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![
                            record.scope,
                            record.key,
                            record.request_hash,
                            new.id.to_storage(),
                            initial.bytes,
                            batch.received_at.millis()
                        ],
                    )
                    .map_err(sql_failed)?;
                }
            }
        }
        for descriptor in &commit.descriptors {
            if descriptor.workspace != body.basis.workspace
                || descriptor.genesis != receipt.genesis_id
                || descriptor.kind != ResourceKind::Content
                || descriptor.format != 1
                || descriptor.resource == body.manifest
                || descriptor.resource == body.governance
            {
                return Err(Error::bare(Code::InvalidRequest));
            }
            // Append-only: an id described once is never described again,
            // so a removed document's id cannot come back as another resource.
            if collaboration::descriptor(&tx, descriptor.resource)?.is_some() {
                return Err(Error::new(
                    Code::Forbidden,
                    "that resource id was already used in this workspace",
                ));
            }
            let planted = commit
                .create
                .as_ref()
                .is_some_and(|new| new.id == descriptor.resource);
            if !planted {
                let held: Option<i64> = tx
                    .query_row(
                        "SELECT 1 FROM loro_documents WHERE id = ?1",
                        [descriptor.resource.to_storage()],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(sql_failed)?;
                if held.is_some() {
                    return Err(Error::new(
                        Code::Forbidden,
                        "retained bytes cannot be published into a shared workspace",
                    ));
                }
            }
            tx.execute(
                "INSERT INTO resource_descriptors (resource_id, workspace_id, kind, format, genesis)
                 VALUES (?1, ?2, 'content', 1, ?3)",
                params![
                    descriptor.resource.to_storage(),
                    descriptor.workspace.to_storage(),
                    descriptor.genesis.0.as_slice()
                ],
            )
            .map_err(sql_failed)?;
        }
        if let Some(new) = &commit.create
            && let Some(attachment) = &new.attachment
        {
            let descriptor = commit
                .descriptors
                .iter()
                .find(|descriptor| descriptor.resource == new.id)
                .ok_or_else(|| Error::bare(Code::InvalidRequest))?;
            super::shared_blobs::record_local_attachment(
                &tx,
                descriptor,
                &attachment.blob,
                "uploaded",
            )?;
        }
        #[cfg(test)]
        fail_at(FailPoint::AfterDescriptors)?;
        let head = collaboration::append(&tx, batch)?;
        #[cfg(test)]
        fail_at(FailPoint::AfterJournal)?;
        tx.commit().map_err(sql_failed)?;
        Ok(LocalCommitted::Committed(head))
    }
}

impl SqliteWorkspace {
    /// A shared document's derived starting point. Nothing is pruned.
    pub(super) fn checkpoint_local(
        &mut self,
        id: DocumentId,
        checkpoint: &Checkpoint,
    ) -> Result<()> {
        if checksum(&checkpoint.snapshot) != checkpoint.checksum {
            return Err(Error::new(
                Code::CorruptState,
                "the checkpoint's checksum does not match its bytes",
            ));
        }
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        if collaboration::activation(&tx)?.is_none() {
            return Err(Error::bare(Code::Forbidden));
        }
        let described = collaboration::descriptor(&tx, id)?
            .is_some_and(|d| matches!(d.kind, ResourceKind::Content | ResourceKind::Manifest));
        if !described {
            return Err(Error::bare(Code::Forbidden));
        }
        // Checked against the journal at the moment it is written: exactly
        // the durable position, at exactly the journal head.
        let stored: Vec<u8> = tx
            .query_row(
                "SELECT version_vector FROM loro_documents WHERE id = ?1",
                [id.to_storage()],
                |row| row.get(0),
            )
            .map_err(sql_failed)?;
        let decode = |bytes: &[u8]| {
            if bytes.is_empty() {
                Ok(loro::VersionVector::default())
            } else {
                loro::VersionVector::decode(bytes).map_err(|_| Error::bare(Code::CorruptState))
            }
        };
        if decode(&stored)? != decode(&checkpoint.version_vector)?
            || SqliteWorkspace::head(&tx, id)? != checkpoint.seq
        {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let key = id.to_storage();
        tx.execute(
            "INSERT OR REPLACE INTO loro_checkpoints
               (document_id, seq, snapshot, version_vector, frontiers, checksum, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                key,
                checkpoint.seq as i64,
                checkpoint.snapshot.as_slice(),
                checkpoint.version_vector.as_slice(),
                checkpoint.frontiers.as_slice(),
                checkpoint.checksum,
                checkpoint.created_at.millis()
            ],
        )
        .map_err(sql_failed)?;
        // Derived data only: keep this one and the one before it (the fall
        // back if this one fails its checksum), never a journal row.
        tx.execute(
            "DELETE FROM loro_checkpoints WHERE document_id = ?1 AND seq < (
                 SELECT max(seq) FROM loro_checkpoints WHERE document_id = ?1 AND seq < ?2)",
            params![key, checkpoint.seq as i64],
        )
        .map_err(sql_failed)?;
        tx.execute(
            "UPDATE loro_documents SET latest_checkpoint_seq = ?2 WHERE id = ?1",
            params![key, checkpoint.seq as i64],
        )
        .map_err(sql_failed)?;
        tx.commit().map_err(sql_failed)
    }
}

#[cfg(test)]
mod tests;

fn check_reading_commit(
    tx: &Connection,
    commit: &LocalCommit<'_>,
    reading: &koru_store_core::shared_local::ReadingCommitCheck,
) -> Result<()> {
    use super::shared_blobs::{check_attachment_basis, local_attachment_size, position};
    let body = &commit.receipt.genesis.body;
    if commit.publication.is_some()
        || reading.basis.workspace != body.basis.workspace
        || reading.basis.genesis != commit.receipt.genesis_id
        || !commit.batch.origins.iter().all(|origin| {
            matches!(origin,
            UpdateOrigin::SharedContentV1 { delivery } if delivery.actor == reading.basis.actor
                && delivery.generation == reading.basis.membership.generation)
        })
        || reading.parent.manifest_cut.resource != body.manifest
        || reading.parent.governance_version != commit.governance_version
    {
        return Err(Error::bare(Code::Forbidden));
    }
    check_attachment_basis(tx, &reading.parent)?;
    if local_attachment_size(tx, &reading.parent)? != reading.size {
        return Err(Error::bare(Code::Forbidden));
    }
    let leaf = koru_store_core::ids::shared_reading_document_id(
        &body.basis,
        body.request_id,
        reading.parent.descriptor.resource,
    );
    match &reading.leaf {
        Some(cut)
            if cut.resource == leaf
                && commit.kind == ResourceKind::Content
                && commit.batch.document == leaf =>
        {
            if position(tx, leaf)? != *cut {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
        }
        None if commit.kind == ResourceKind::Manifest
            && commit.create.as_ref().is_some_and(|new| {
                new.id == leaf
                    && new.initial.is_some()
                    && new.creation.is_none()
                    && new.attachment.is_none()
            }) => {}
        _ => return Err(Error::bare(Code::Forbidden)),
    }
    Ok(())
}
