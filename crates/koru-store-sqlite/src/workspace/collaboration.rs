// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::collaboration::{
    ActivationCommit, ActivationReceipt, FactId, ResourceDescriptor, ResourceKind,
};

// Deterministically interleave another real Store after core captured its
// lifecycle basis, immediately before this repository acquires its writer.
#[cfg(test)]
thread_local! {
    pub(super) static BEFORE_ACTIVATION_LOCK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
    pub(super) static LAST_ACTIVATION_TRANSACTION: std::cell::Cell<std::time::Duration> = const { std::cell::Cell::new(std::time::Duration::ZERO) };
}

pub(super) fn activation(connection: &Connection) -> Result<Option<ActivationReceipt>> {
    let bytes: Option<Vec<u8>> = connection
        .query_row(
            "SELECT receipt FROM shared_activation WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_failed)?;
    bytes
        .map(|bytes| {
            let receipt: ActivationReceipt =
                serde_json::from_slice(&bytes).map_err(|_| Error::bare(Code::CorruptState))?;
            if receipt.genesis.id()? != receipt.genesis_id {
                return Err(Error::bare(Code::CorruptState));
            }
            Ok(receipt)
        })
        .transpose()
}

pub(super) fn descriptor(
    connection: &Connection,
    id: DocumentId,
) -> Result<Option<ResourceDescriptor>> {
    let row = connection.query_row("SELECT workspace_id, kind, format, genesis FROM resource_descriptors WHERE resource_id = ?1", [id.to_storage()], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, i64>(2)?, row.get::<_, Vec<u8>>(3)?))
    }).optional().map_err(sql_failed)?;
    row.map(|(workspace, kind, format, genesis)| {
        Ok(ResourceDescriptor {
            workspace: koru_store_core::WorkspaceId::parse(&workspace)
                .ok_or_else(|| Error::bare(Code::CorruptState))?,
            resource: id,
            kind: match kind.as_str() {
                "content" => ResourceKind::Content,
                "manifest" => ResourceKind::Manifest,
                "governance" => ResourceKind::Governance,
                _ => return Err(Error::bare(Code::CorruptState)),
            },
            format,
            genesis: FactId(
                genesis
                    .try_into()
                    .map_err(|_| Error::bare(Code::CorruptState))?,
            ),
        })
    })
    .transpose()
}

pub(super) fn descriptors(connection: &Connection) -> Result<Vec<ResourceDescriptor>> {
    let mut statement = connection
        .prepare("SELECT resource_id FROM resource_descriptors ORDER BY resource_id")
        .map_err(sql_failed)?;
    let ids = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(sql_failed)?
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(sql_failed)?;
    ids.into_iter()
        .map(|id| {
            descriptor(
                connection,
                DocumentId::parse(&id).ok_or_else(|| Error::bare(Code::CorruptState))?,
            )?
            .ok_or_else(|| Error::bare(Code::CorruptState))
        })
        .collect()
}

pub(super) fn same_position(
    connection: &Connection,
    id: DocumentId,
    expected: &loro::VersionVector,
) -> Result<()> {
    let bytes: Vec<u8> = connection
        .query_row(
            "SELECT version_vector FROM loro_documents WHERE id = ?1",
            [id.to_storage()],
            |row| row.get(0),
        )
        .map_err(sql_failed)?;
    let current = if bytes.is_empty() {
        loro::VersionVector::default()
    } else {
        loro::VersionVector::decode(&bytes).map_err(|_| Error::bare(Code::CorruptState))?
    };
    if &current != expected {
        return Err(Error::bare(Code::IdempotencyConflict));
    }
    Ok(())
}

impl SqliteWorkspace {
    pub(super) fn activate_shared_atomic(
        &mut self,
        commit: &ActivationCommit,
        recheck_lifecycle: &mut dyn FnMut() -> Result<()>,
        decide: &mut dyn FnMut() -> Result<()>,
    ) -> Result<ActivationReceipt> {
        #[cfg(test)]
        BEFORE_ACTIVATION_LOCK.with(|slot| {
            let hook = slot.borrow_mut().take();
            if let Some(hook) = hook {
                hook();
            }
        });
        #[cfg(test)]
        let transaction_started = std::time::Instant::now();
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        // Workspace -> catalog order matches root deletion reservations. This
        // trusted callback reads fresh lifecycle only; it never reenters Store
        // or begins a catalog writer while another catalog writer is held.
        recheck_lifecycle()?;
        if let Some(existing) = activation(&tx)? {
            return if existing == commit.receipt {
                if let Some(sealed) = &commit.sealed {
                    super::shared_blobs::check_retry(&tx, sealed, &existing)?;
                } else if existing.genesis.body.initial_attachments.is_some() {
                    return Err(Error::bare(Code::Forbidden));
                }
                Ok(existing)
            } else {
                Err(Error::bare(Code::IdempotencyConflict))
            };
        }
        let receipt = &commit.receipt;
        let body = &receipt.genesis.body;
        if receipt.genesis.id()? != receipt.genesis_id
            || commit.manifest_update.document != body.manifest
            || commit.governance_update.document != body.governance
            || body.manifest == body.governance
        {
            return Err(Error::bare(Code::InvalidRequest));
        }
        if body.initial_attachments.is_some() != commit.sealed.is_some() {
            return Err(Error::bare(Code::Forbidden));
        }
        let expected = koru_store_core::collaboration::manifest_head(body)?;
        same_position(&tx, body.manifest, &expected)?;
        let existing = {
            let mut query = tx
                .prepare("SELECT id, kind FROM loro_documents ORDER BY id")
                .map_err(sql_failed)?;
            let rows = query
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(sql_failed)?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(sql_failed)?
        };
        if existing
            .iter()
            .filter(|(_, kind)| kind == "manifest")
            .count()
            != 1
        {
            return Err(Error::bare(Code::CorruptState));
        }
        // The service supplies a complete staged manifest, not an unchecked
        // position claim. Descriptors are exactly its authority set, not every
        // physical row (which can retain another workspace's moved-away bytes).
        if commit.manifest_update.updates.len() != 1 || commit.governance_update.updates.len() != 1
        {
            return Err(Error::bare(Code::InvalidRequest));
        }
        if let Some(sealed) = &commit.sealed {
            // The owned sealed input was reconstructed, audited and staged
            // outside Store/current fences. No history decode under this writer.
            super::shared_blobs::check_initial(&tx, sealed, receipt, &commit.descriptors)?;
        } else {
            let manifest =
                koru_store_core::Manifest::from_snapshot(&commit.manifest_update.updates[0])?;
            if commit.descriptors
                != koru_store_core::collaboration::descriptors_for(&manifest, receipt)?
                || loro::VersionVector::decode(&commit.manifest_update.version_vector)
                    .map_err(|_| Error::bare(Code::InvalidRequest))?
                    != manifest.version()
                || loro::Frontiers::decode(&commit.manifest_update.frontiers)
                    .map_err(|_| Error::bare(Code::InvalidRequest))?
                    != manifest.frontiers()
            {
                return Err(Error::bare(Code::InvalidRequest));
            }
        }
        let mut described = std::collections::BTreeSet::new();
        for item in &commit.descriptors {
            if !described.insert(item.resource)
                || item.workspace != body.basis.workspace
                || item.genesis != receipt.genesis_id
                || item.format
                    != match item.kind {
                        ResourceKind::Content => 1,
                        ResourceKind::Manifest => {
                            koru_store_core::collaboration::SHARED_MANIFEST_FORMAT
                        }
                        ResourceKind::Governance => body.governance_format(),
                    }
            {
                return Err(Error::bare(Code::InvalidRequest));
            }
        }
        let existing: std::collections::BTreeMap<_, _> = existing.into_iter().collect();
        for item in &commit.descriptors {
            if let Some(kind) = existing.get(&item.resource.to_storage()) {
                let expected_kind = match kind.as_str() {
                    "manifest" if item.resource == body.manifest => ResourceKind::Manifest,
                    "document" => ResourceKind::Content,
                    _ => return Err(Error::bare(Code::Forbidden)),
                };
                if item.kind != expected_kind || item.resource == body.governance {
                    return Err(Error::bare(Code::Forbidden));
                }
                // Repeat causal completeness under the same write transaction:
                // a pending raw append may leave the visible VV unchanged.
                if commit.sealed.is_none() {
                    let encoded: Vec<u8> = tx
                        .query_row(
                            "SELECT version_vector FROM loro_documents WHERE id=?1",
                            [item.resource.to_storage()],
                            |row| row.get(0),
                        )
                        .map_err(sql_failed)?;
                    let version = if encoded.is_empty() {
                        loro::VersionVector::default()
                    } else {
                        loro::VersionVector::decode(&encoded)
                            .map_err(|_| Error::bare(Code::CorruptState))?
                    };
                    let mut statement = tx
                        .prepare("SELECT update_bytes FROM loro_updates WHERE document_id=?1")
                        .map_err(sql_failed)?;
                    let frames = statement
                        .query_map([item.resource.to_storage()], |row| row.get::<_, Vec<u8>>(0))
                        .map_err(sql_failed)?;
                    for frame in frames {
                        let frame = frame.map_err(sql_failed)?;
                        let metadata = loro::LoroDoc::decode_import_blob_meta(&frame, true)
                            .map_err(|_| Error::bare(Code::CorruptState))?;
                        if !version.includes_vv(&metadata.partial_end_vv) {
                            return Err(Error::bare(Code::IdempotencyConflict));
                        }
                    }
                }
            } else if item.kind == ResourceKind::Manifest {
                return Err(Error::bare(Code::CorruptState));
            }
        }
        let governance = commit
            .descriptors
            .iter()
            .find(|item| item.resource == body.governance)
            .ok_or_else(|| Error::bare(Code::InvalidRequest))?;
        if governance.kind != ResourceKind::Governance {
            return Err(Error::bare(Code::Forbidden));
        }
        tx.execute("INSERT INTO loro_documents (id, kind, latest_checkpoint_seq, version_vector, frontiers, updated_at) VALUES (?1, 'governance', NULL, x'', x'', ?2)", params![body.governance.to_storage(), commit.governance_update.received_at.millis()]).map_err(sql_failed)?;
        if let Some(sealed) = &commit.sealed {
            for seed in sealed.reading_seeds() {
                let batch = seed.batch();
                if batch.updates.len() != 1 || existing.contains_key(&batch.document.to_storage()) {
                    return Err(Error::bare(Code::DocumentExists));
                }
                tx.execute(
                    "INSERT INTO loro_documents (id, kind, latest_checkpoint_seq, version_vector, frontiers, updated_at)
                     VALUES (?1, 'document', NULL, x'', x'', ?2)",
                    params![batch.document.to_storage(), batch.received_at.millis()],
                ).map_err(sql_failed)?;
                append(&tx, batch)?;
            }
        }
        for item in &commit.descriptors {
            let kind = match item.kind {
                ResourceKind::Content => "content",
                ResourceKind::Manifest => "manifest",
                ResourceKind::Governance => "governance",
            };
            tx.execute("INSERT INTO resource_descriptors (resource_id, workspace_id, kind, format, genesis) VALUES (?1, ?2, ?3, ?4, ?5)", params![item.resource.to_storage(), item.workspace.to_storage(), kind, item.format, item.genesis.0.as_slice()]).map_err(sql_failed)?;
        }
        append(&tx, &commit.governance_update)?;
        append(&tx, &commit.manifest_update)?;
        if let Some(sealed) = &commit.sealed {
            super::shared_blobs::install(&tx, sealed, receipt)?;
        }
        let encoded = serde_json::to_vec(receipt).map_err(|_| Error::bare(Code::InvalidRequest))?;
        tx.execute(
            "INSERT INTO shared_activation (singleton, receipt) VALUES (1, ?1)",
            [encoded],
        )
        .map_err(sql_failed)?;
        // The ledger's decision, last: everything above has passed.
        decide()?;
        tx.commit().map_err(sql_failed)?;
        #[cfg(test)]
        LAST_ACTIVATION_TRANSACTION.set(transaction_started.elapsed());
        Ok(receipt.clone())
    }

    pub(super) fn commit_governance_atomic(
        &mut self,
        batch: &UpdateBatch,
        expected: &loro::VersionVector,
        decide: &mut dyn FnMut() -> Result<()>,
    ) -> Result<u64> {
        self.commit_governance_checked(batch, expected, &mut |_| Ok(()), decide)
    }

    pub(super) fn commit_invitation_fact_atomic(
        &mut self,
        batch: &UpdateBatch,
        expected: &loro::VersionVector,
        expected_admission: &koru_store_core::admission::Coordinator,
        expires_at_ms: Option<i64>,
        now: &mut dyn FnMut() -> Result<i64>,
        recheck_lifecycle: &mut dyn FnMut() -> Result<()>,
        decide: &mut dyn FnMut() -> Result<()>,
    ) -> Result<u64> {
        self.commit_admission_fenced_governance(
            batch,
            expected,
            expected_admission,
            expires_at_ms,
            now,
            recheck_lifecycle,
            decide,
        )
    }
    pub(super) fn commit_admission_fenced_governance(
        &mut self,
        batch: &UpdateBatch,
        expected: &loro::VersionVector,
        expected_admission: &koru_store_core::admission::Coordinator,
        expires_at_ms: Option<i64>,
        now: &mut dyn FnMut() -> Result<i64>,
        recheck_lifecycle: &mut dyn FnMut() -> Result<()>,
        decide: &mut dyn FnMut() -> Result<()>,
    ) -> Result<u64> {
        self.commit_governance_checked(
            batch,
            expected,
            &mut |tx| {
                let receipt = activation(tx)?.ok_or_else(|| Error::bare(Code::Forbidden))?;
                if super::admission::fence(tx)?.as_ref()
                    != Some(&(expected_admission.clone(), receipt.genesis_id))
                {
                    return Err(Error::bare(Code::Forbidden));
                }
                recheck_lifecycle()?;
                if let Some(expiry) = expires_at_ms {
                    if now()? >= expiry {
                        return Err(Error::bare(Code::Forbidden));
                    }
                }
                Ok(())
            },
            decide,
        )
    }

    pub(super) fn commit_governance_checked(
        &mut self,
        batch: &UpdateBatch,
        expected: &loro::VersionVector,
        recheck: &mut dyn FnMut(&Connection) -> Result<()>,
        decide: &mut dyn FnMut() -> Result<()>,
    ) -> Result<u64> {
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        let receipt = activation(&tx)?.ok_or_else(|| Error::bare(Code::Forbidden))?;
        let descriptor =
            descriptor(&tx, batch.document)?.ok_or_else(|| Error::bare(Code::Forbidden))?;
        if batch.document != receipt.genesis.body.governance
            || descriptor.kind != ResourceKind::Governance
            || descriptor.genesis != receipt.genesis_id
        {
            return Err(Error::bare(Code::Forbidden));
        }
        same_position(&tx, batch.document, expected)?;
        recheck(&tx)?;
        let seq = append(&tx, batch)?;
        // The ledger's decision, last: everything above has passed.
        decide()?;
        tx.commit().map_err(sql_failed)?;
        Ok(seq)
    }
}

impl SqliteWorkspace {
    /// [`WorkspaceRepo::rebuild_governance`](koru_store_core::ports::WorkspaceRepo::rebuild_governance):
    /// the governance document's whole journal and every checkpoint replaced
    /// by one verified snapshot, one transaction. Its sequence numbers keep
    /// rising (the snapshot lands after the old head), so nothing that
    /// remembers a position can mistake the new record for the old one.
    pub(super) fn rebuild_governance_atomic(
        &mut self,
        receipt: &koru_store_core::collaboration::ActivationReceipt,
        batch: &UpdateBatch,
        expected: &loro::VersionVector,
        decide: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        if batch.updates.len() != 1 || batch.origins.len() != 1 {
            return Err(Error::bare(Code::InvalidRequest));
        }
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        let held = activation(&tx)?.ok_or_else(|| Error::bare(Code::Forbidden))?;
        let descriptor =
            descriptor(&tx, batch.document)?.ok_or_else(|| Error::bare(Code::Forbidden))?;
        if held != *receipt
            || batch.document != receipt.genesis.body.governance
            || descriptor.kind != ResourceKind::Governance
            || descriptor.genesis != receipt.genesis_id
        {
            return Err(Error::bare(Code::Forbidden));
        }
        same_position(&tx, batch.document, expected)?;
        let head = SqliteWorkspace::head(&tx, batch.document)?;
        let key = batch.document.to_storage();
        tx.execute(
            "DELETE FROM loro_checkpoints WHERE document_id = ?1",
            [&key],
        )
        .map_err(sql_failed)?;
        tx.execute("DELETE FROM loro_updates WHERE document_id = ?1", [&key])
            .map_err(sql_failed)?;
        let origin =
            serde_json::to_vec(&batch.origins[0]).map_err(|_| Error::bare(Code::Internal))?;
        tx.execute(
            "INSERT INTO loro_updates (document_id, seq, update_bytes, received_at, from_client, origin_json) VALUES (?1, ?2, ?3, ?4, NULL, ?5)",
            params![
                key,
                head as i64 + 1,
                batch.updates[0],
                batch.received_at.millis(),
                origin
            ],
        )
        .map_err(sql_failed)?;
        let changed = tx
            .execute(
                "UPDATE loro_documents SET version_vector = ?2, frontiers = ?3, updated_at = ?4, latest_checkpoint_seq = NULL WHERE id = ?1",
                params![
                    key,
                    &batch.version_vector,
                    &batch.frontiers,
                    batch.received_at.millis()
                ],
            )
            .map_err(sql_failed)?;
        if changed != 1 {
            return Err(Error::bare(Code::DocumentNotFound));
        }
        // The ledger's decision, last: everything above has passed.
        decide()?;
        tx.commit().map_err(sql_failed)
    }
}

/// Journal and position writer shared by ordinary commits and atomic activation.
/// The caller owns the transaction; this helper never begins or commits one.
pub(super) fn append(connection: &Connection, batch: &UpdateBatch) -> Result<u64> {
    if batch.origins.len() != batch.updates.len() {
        return Err(Error::bare(Code::InvalidRequest));
    }
    let mut seq = SqliteWorkspace::head(connection, batch.document)?;
    let mut insert = connection.prepare("INSERT INTO loro_updates (document_id, seq, update_bytes, received_at, from_client, origin_json) VALUES (?1, ?2, ?3, ?4, NULL, ?5)").map_err(sql_failed)?;
    for (bytes, origin) in batch.updates.iter().zip(&batch.origins) {
        seq += 1;
        let origin = serde_json::to_vec(origin).map_err(|_| Error::bare(Code::Internal))?;
        insert
            .execute(params![
                batch.document.to_storage(),
                seq as i64,
                bytes,
                batch.received_at.millis(),
                origin
            ])
            .map_err(sql_failed)?;
    }
    if !batch.updates.is_empty() {
        let changed = connection.execute("UPDATE loro_documents SET version_vector = ?2, frontiers = ?3, updated_at = ?4 WHERE id = ?1", params![batch.document.to_storage(), &batch.version_vector, &batch.frontiers, batch.received_at.millis()]).map_err(sql_failed)?;
        if changed != 1 {
            return Err(Error::bare(Code::DocumentNotFound));
        }
    }
    Ok(seq)
}

#[cfg(test)]
mod tests;
