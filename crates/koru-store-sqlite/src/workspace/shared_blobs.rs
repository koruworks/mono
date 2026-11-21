// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::collaboration::{ActivationReceipt, ResourceKind};
use koru_store_core::shared_blobs::{CapturedDocument, SemanticVersion, StorageCut};
use koru_store_core::shared_blobs::{InitialCut, SealedCommit};

#[cfg(test)]
thread_local! {
    static DURING_CAPTURE:std::cell::RefCell<Option<Box<dyn FnOnce()>>>=const {std::cell::RefCell::new(None)};
    static MAX_CAPTURE_US:std::cell::Cell<u128>=const {std::cell::Cell::new(0)};
    static MAX_CAPTURE_BYTES:std::cell::Cell<usize>=const {std::cell::Cell::new(0)};
}

fn check_attachment_authority(
    connection: &Connection,
    expected: &koru_store_core::collaboration::ResourceDescriptor,
    governance: DocumentId,
    governance_version: &loro::VersionVector,
    manifest_cut: &StorageCut,
) -> Result<ActivationReceipt> {
    let receipt = super::collaboration::activation(connection)?
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    let descriptor = super::collaboration::descriptor(connection, expected.resource)?
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    if &descriptor != expected
        || descriptor.kind != ResourceKind::Content
        || descriptor.format != 1
        || descriptor.workspace != receipt.genesis.body.basis.workspace
        || descriptor.genesis != receipt.genesis_id
        || governance != receipt.genesis.body.governance
    {
        return Err(Error::bare(Code::Forbidden));
    }
    let encoded: Vec<u8> = connection
        .query_row(
            "SELECT version_vector FROM loro_documents WHERE id=?1",
            [governance.to_storage()],
            |row| row.get(0),
        )
        .map_err(sql_failed)?;
    let version =
        loro::VersionVector::decode(&encoded).map_err(|_| Error::bare(Code::CorruptState))?;
    if &version != governance_version
        || &position(connection, receipt.genesis.body.manifest)? != manifest_cut
    {
        return Err(Error::bare(Code::IdempotencyConflict));
    }
    Ok(receipt)
}

pub(super) fn check_attachment_basis(
    connection: &Connection,
    check: &koru_store_core::shared_blobs::BlobCheck,
) -> Result<()> {
    check_attachment_authority(
        connection,
        &check.descriptor,
        check.governance,
        &check.governance_version,
        &check.manifest_cut,
    )?;
    if position(connection, check.descriptor.resource)? != check.reference_cut {
        return Err(Error::bare(Code::IdempotencyConflict));
    }
    Ok(())
}

pub(super) fn check_read(
    connection: &Connection,
    check: &koru_store_core::shared_blobs::BlobCheck,
) -> Result<()> {
    check_attachment_basis(connection, check)?;
    local_attachment_size(connection, check).map(|_| ())
}

pub(super) fn local_attachment_size(
    connection: &Connection,
    check: &koru_store_core::shared_blobs::BlobCheck,
) -> Result<u64> {
    connection.query_row(
        "SELECT size FROM shared_attachment_local WHERE genesis=?1 AND resource_id=?2 AND hash=?3",
        params![check.descriptor.genesis.0.as_slice(), check.descriptor.resource.to_storage(), check.hash.as_str()],
        |row| row.get(0),
    ).optional().map_err(sql_failed)?.ok_or_else(|| Error::bare(Code::Forbidden))
}

pub(super) fn check_initial(
    connection: &Connection,
    sealed: &SealedCommit,
    receipt: &ActivationReceipt,
    descriptors: &[koru_store_core::collaboration::ResourceDescriptor],
) -> Result<()> {
    let cut = sealed.cut();
    if receipt.genesis.body.initial_attachments.as_ref() != Some(sealed.commitment()) {
        return Err(Error::bare(Code::InvalidRequest));
    }
    let expected: std::collections::BTreeSet<_> = descriptors
        .iter()
        .filter(|item| item.kind == ResourceKind::Content)
        .map(|item| item.resource)
        .collect();
    if expected != cut.resources.iter().map(|item| item.resource).collect() {
        return Err(Error::bare(Code::InvalidRequest));
    }
    let mut positions = expected;
    positions.insert(cut.manifest);
    let mut replaced = std::collections::BTreeSet::new();
    for seed in sealed.reading_seeds() {
        let target = seed.batch().document;
        if target == cut.manifest
            || !positions.remove(&target)
            || !positions.insert(seed.source())
            || !replaced.insert(target)
            || !cut.resources.iter().any(|item| {
                item.resource == target && &item.version == seed.version() && item.hashes.is_empty()
            })
        {
            return Err(Error::bare(Code::InvalidRequest));
        }
    }
    if sealed.positions().len() != positions.len()
        || sealed
            .positions()
            .iter()
            .map(|item| item.resource)
            .collect::<std::collections::BTreeSet<_>>()
            != positions
    {
        return Err(Error::bare(Code::InvalidRequest));
    }
    for captured in sealed.positions() {
        if position(connection, captured.resource)? != *captured {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
    }
    Ok(())
}

pub(super) fn install(
    connection: &Connection,
    sealed: &SealedCommit,
    receipt: &ActivationReceipt,
) -> Result<()> {
    install_cut(
        connection,
        sealed.cut(),
        sealed.canonical(),
        sealed.commitment(),
        receipt,
    )?;
    let mut insert = connection
        .prepare(
            "INSERT INTO shared_attachment_local(genesis, resource_id, hash, source, size)
         SELECT ?1, ?2, hash, 'initial_local', size FROM blobs WHERE hash=?3 AND size=?4",
        )
        .map_err(sql_failed)?;
    for resource in &sealed.cut().resources {
        for hash in &resource.hashes {
            if let Some(size) = sealed.initial_local_size(hash) {
                insert
                    .execute(params![
                        receipt.genesis_id.0.as_slice(),
                        resource.resource.to_storage(),
                        hash,
                        size
                    ])
                    .map_err(sql_failed)?;
            }
        }
    }
    Ok(())
}

pub(super) fn install_cut(
    connection: &Connection,
    cut: &InitialCut,
    canonical: &[u8],
    commitment: &koru_store_core::shared_blobs::Commitment,
    receipt: &ActivationReceipt,
) -> Result<()> {
    // Both callers own already verified immutable canonical input. Never
    // rehash/re-encode the whole cut under activation's final Store fence.
    if receipt.genesis.body.initial_attachments.as_ref() != Some(commitment) {
        return Err(Error::bare(Code::InvalidRequest));
    }
    connection.execute("INSERT INTO shared_attachment_seal(singleton,format,genesis,digest,canonical_cut,resource_count,hash_count) VALUES(1,1,?1,?2,?3,?4,?5)",
        params![receipt.genesis_id.0.as_slice(),commitment.digest.0.as_slice(),canonical,i64::try_from(commitment.resources).map_err(|_| Error::bare(Code::InvalidRequest))?,i64::try_from(commitment.hashes).map_err(|_| Error::bare(Code::InvalidRequest))?]).map_err(sql_failed)?;
    let mut statement = connection
        .prepare("INSERT INTO shared_attachment_grants(resource_id,hash) VALUES(?1,?2)")
        .map_err(sql_failed)?;
    for resource in &cut.resources {
        for hash in &resource.hashes {
            statement
                .execute(params![resource.resource.to_storage(), hash])
                .map_err(sql_failed)?;
        }
    }
    Ok(())
}

pub(super) fn check_retry(
    connection: &Connection,
    sealed: &SealedCommit,
    receipt: &ActivationReceipt,
) -> Result<()> {
    let commitment = sealed.commitment();
    let matches:bool=connection.query_row("SELECT EXISTS(SELECT 1 FROM shared_attachment_seal WHERE singleton=1 AND format=1 AND genesis=?1 AND digest=?2 AND canonical_cut=?3 AND resource_count=?4 AND hash_count=?5 AND hash_count=(SELECT COUNT(*) FROM shared_attachment_grants))",
        params![receipt.genesis_id.0.as_slice(),commitment.digest.0.as_slice(),sealed.canonical(),i64::try_from(commitment.resources).map_err(|_|Error::bare(Code::InvalidRequest))?,i64::try_from(commitment.hashes).map_err(|_|Error::bare(Code::InvalidRequest))?],|row|row.get(0)).map_err(sql_failed)?;
    if !matches {
        return Err(Error::bare(Code::CorruptState));
    }
    Ok(())
}

/// Complete seal validation is preparation/reopen work, never done during a
/// bounded range publication. The final reservation checks immutable identities.
pub(super) fn validate_seal(
    connection: &Connection,
    receipt: &ActivationReceipt,
    staged: Option<&SealedCommit>,
) -> Result<()> {
    if let Some(staged) = staged {
        if receipt.genesis.body.initial_attachments.as_ref() != Some(staged.commitment()) {
            return Err(Error::bare(Code::CorruptState));
        }
        // The owned staged cut already has canonical bytes and a checked
        // commitment. Compare those exact bytes, then stream every grant;
        // neither a count alone nor a second parse/hash is the retry proof.
        check_retry(connection, staged, receipt)?;
        return validate_available_initial_cut(connection, receipt, staged.cut());
    }
    let row:Option<(i64,Vec<u8>,Vec<u8>,Vec<u8>,i64,i64)> = connection.query_row(
        "SELECT format,genesis,digest,canonical_cut,resource_count,hash_count FROM shared_attachment_seal WHERE singleton=1",[],
        |row|Ok((row.get(0)?,row.get(1)?,row.get(2)?,row.get(3)?,row.get(4)?,row.get(5)?))).optional().map_err(sql_failed)?;
    let Some(commitment) = &receipt.genesis.body.initial_attachments else {
        if row.is_some() {
            return Err(Error::bare(Code::CorruptState));
        }
        return Ok(());
    };
    let (format, genesis, digest, bytes, resources, hashes) =
        row.ok_or_else(|| Error::bare(Code::CorruptState))?;
    let cut = InitialCut::decode(&bytes)?;
    if format != 1
        || genesis != receipt.genesis_id.0
        || digest != commitment.digest.0
        || resources < 0
        || hashes < 0
        || resources as u64 != commitment.resources
        || hashes as u64 != commitment.hashes
        || cut.canonical()? != bytes
        || !cut.matches(&receipt.genesis.body)?
    {
        return Err(Error::bare(Code::CorruptState));
    }
    validate_available_initial_cut(connection, receipt, &cut)
}

fn validate_available_initial_cut(
    connection: &Connection,
    receipt: &ActivationReceipt,
    cut: &InitialCut,
) -> Result<()> {
    let unavailable: std::collections::BTreeSet<_> =
        super::unavailable_resource_ids(connection, receipt.genesis_id)?
            .into_iter()
            .collect();
    if cut
        .resources
        .iter()
        .any(|resource| unavailable.contains(&resource.resource))
    {
        return Err(Error::bare(Code::CorruptState));
    }
    validate_grants(connection, cut)
}

fn validate_grants(connection: &Connection, cut: &InitialCut) -> Result<()> {
    let mut query = connection
        .prepare("SELECT resource_id,hash FROM shared_attachment_grants ORDER BY resource_id,hash")
        .map_err(sql_failed)?;
    let mut rows = query.query([]).map_err(sql_failed)?;
    for resource in &cut.resources {
        let resource_id = resource.resource.to_storage();
        for hash in &resource.hashes {
            let row = rows
                .next()
                .map_err(sql_failed)?
                .ok_or_else(|| Error::bare(Code::CorruptState))?;
            if row
                .get_ref(0)
                .map_err(sql_failed)?
                .as_str()
                .map_err(|_| Error::bare(Code::CorruptState))?
                != resource_id
                || row
                    .get_ref(1)
                    .map_err(sql_failed)?
                    .as_str()
                    .map_err(|_| Error::bare(Code::CorruptState))?
                    != hash
            {
                return Err(Error::bare(Code::CorruptState));
            }
        }
    }
    if rows.next().map_err(sql_failed)?.is_some() {
        return Err(Error::bare(Code::CorruptState));
    }
    Ok(())
}

pub(super) fn position(connection: &Connection, id: DocumentId) -> Result<StorageCut> {
    let state = connection.query_row(
        "SELECT id,kind,latest_checkpoint_seq,version_vector,frontiers,updated_at FROM loro_documents WHERE id=?1",
        [id.to_storage()], read_state).optional().map_err(sql_failed)?
        .transpose()?.ok_or_else(|| Error::bare(Code::DocumentNotFound))?;
    let version = if state.version_vector.is_empty() {
        loro::VersionVector::default()
    } else {
        loro::VersionVector::decode(&state.version_vector)
            .map_err(|_| Error::bare(Code::CorruptState))?
    };
    let checkpoint = state
        .latest_checkpoint_seq
        .map(|seq| {
            let checksum: String = connection
                .query_row(
                    "SELECT checksum FROM loro_checkpoints WHERE document_id=?1 AND seq=?2",
                    params![id.to_storage(), seq as i64],
                    |row| row.get(0),
                )
                .map_err(sql_failed)?;
            Ok::<_, Error>((seq, checksum))
        })
        .transpose()?;
    let journal_head: Option<i64> = connection
        .query_row(
            "SELECT seq FROM loro_updates WHERE document_id=?1 ORDER BY seq DESC LIMIT 1",
            [id.to_storage()],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql_failed)?;
    Ok(StorageCut {
        resource: id,
        kind: state.kind,
        version: SemanticVersion::of(&version),
        checkpoint,
        journal_head: journal_head
            .map(|seq| u64::try_from(seq).map_err(|_| Error::bare(Code::CorruptState)))
            .transpose()?,
    })
}

pub(super) fn check_copy_source(
    connection: &Connection,
    source: &koru_store_core::local_read_publication::RepositoryReadBasis,
    check: &koru_store_core::shared_blobs::AttachmentCopyCheck,
) -> Result<()> {
    super::read_publication::check(connection, source)?;
    if source.document != check.reference_cut.resource
        || position(connection, source.document)? != check.reference_cut
        || position(connection, check.manifest_cut.resource)? != check.manifest_cut
    {
        return Err(Error::bare(Code::IdempotencyConflict));
    }
    let size = connection
        .query_row(
            "SELECT size FROM blobs WHERE hash=?1",
            [check.hash.as_str()],
            |row| row.get::<_, u64>(0),
        )
        .optional()
        .map_err(sql_failed)?;
    if size != Some(check.size) {
        return Err(Error::bare(Code::Forbidden));
    }
    if let Some(shared) = &source.shared {
        let proven = connection.query_row(
            "SELECT size FROM shared_attachment_local WHERE genesis=?1 AND resource_id=?2 AND hash=?3",
            params![shared.genesis.0.as_slice(), source.document.to_storage(), check.hash.as_str()],
            |row| row.get::<_, u64>(0),
        ).optional().map_err(sql_failed)?;
        if proven != Some(check.size) {
            return Err(Error::bare(Code::Forbidden));
        }
    }
    Ok(())
}

fn record_attachment_blob(connection: &Connection, blob: &Blob) -> Result<()> {
    connection.execute(
        "INSERT INTO blobs (hash, size, mime, filename, created_at) VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(hash) DO NOTHING",
        params![blob.hash.as_str(), blob.size, blob.mime, blob.filename, blob.created_at.millis()],
    ).map_err(sql_failed)?;
    let association_size: u64 = connection
        .query_row(
            "SELECT size FROM blobs WHERE hash=?1",
            [blob.hash.as_str()],
            |row| row.get(0),
        )
        .map_err(sql_failed)?;
    if association_size != blob.size {
        return Err(Error::bare(Code::BlobChecksumMismatch));
    }
    Ok(())
}

pub(super) fn record_local_attachment(
    connection: &Connection,
    descriptor: &koru_store_core::collaboration::ResourceDescriptor,
    blob: &Blob,
    source: &str,
) -> Result<bool> {
    let previous = connection.query_row(
        "SELECT size FROM shared_attachment_local WHERE genesis=?1 AND resource_id=?2 AND hash=?3",
        params![descriptor.genesis.0.as_slice(), descriptor.resource.to_storage(), blob.hash.as_str()],
        |row| row.get::<_, u64>(0),
    ).optional().map_err(sql_failed)?;
    if previous.is_some_and(|previous| previous != blob.size) {
        return Err(Error::bare(Code::CorruptState));
    }
    record_attachment_blob(connection, blob)?;
    if previous.is_some() {
        return Ok(false);
    }
    connection.execute(
        "INSERT INTO shared_attachment_local (genesis, resource_id, hash, source, size) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![descriptor.genesis.0.as_slice(), descriptor.resource.to_storage(), blob.hash.as_str(), source, blob.size],
    ).map_err(sql_failed)?;
    Ok(true)
}

impl SqliteWorkspace {
    pub(super) fn install_supplied_attachment(
        &mut self,
        local: &koru_store_core::local_read_publication::RepositoryReadBasis,
        check: &koru_store_core::shared_blobs::AttachmentWriteCheck,
        blob: &Blob,
        source: koru_store_core::shared_blobs::SuppliedFrom,
        reserve: &mut dyn FnMut(&mut dyn FnMut() -> Result<()>) -> Result<()>,
    ) -> Result<bool> {
        self.install_local_attachment(local, Some(check), None, blob, source.as_str(), reserve)
    }

    pub(super) fn install_attachment_copy(
        &mut self,
        target: &koru_store_core::local_read_publication::RepositoryReadBasis,
        shared: Option<&koru_store_core::shared_blobs::AttachmentWriteCheck>,
        same_repository: Option<(
            &koru_store_core::local_read_publication::RepositoryReadBasis,
            &koru_store_core::shared_blobs::AttachmentCopyCheck,
        )>,
        blob: &Blob,
        reserve: &mut dyn FnMut(&mut dyn FnMut() -> Result<()>) -> Result<()>,
    ) -> Result<bool> {
        self.install_local_attachment(target, shared, same_repository, blob, "copied", reserve)
    }

    fn install_local_attachment(
        &mut self,
        target: &koru_store_core::local_read_publication::RepositoryReadBasis,
        shared: Option<&koru_store_core::shared_blobs::AttachmentWriteCheck>,
        same_repository: Option<(
            &koru_store_core::local_read_publication::RepositoryReadBasis,
            &koru_store_core::shared_blobs::AttachmentCopyCheck,
        )>,
        blob: &Blob,
        provenance: &str,
        reserve: &mut dyn FnMut(&mut dyn FnMut() -> Result<()>) -> Result<()>,
    ) -> Result<bool> {
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        super::read_publication::check(&tx, target)?;
        if target.shared.is_some() != shared.is_some() {
            return Err(Error::bare(Code::Forbidden));
        }
        if let Some(shared) = shared {
            if shared.descriptor.resource != target.document
                || shared.descriptor.workspace != target.workspace
            {
                return Err(Error::bare(Code::Forbidden));
            }
            check_attachment_authority(
                &tx,
                &shared.descriptor,
                shared.governance,
                &shared.governance_version,
                &shared.manifest_cut,
            )?;
        }
        if let Some((source, check)) = same_repository {
            if source.workspace != target.workspace
                || check.hash != blob.hash
                || check.size != blob.size
            {
                return Err(Error::bare(Code::Forbidden));
            }
            check_copy_source(&tx, source, check)?;
        }
        let mut tx = Some(tx);
        let mut installed = None;
        reserve(&mut || {
            let tx = tx.take().ok_or_else(|| Error::bare(Code::Internal))?;
            installed = Some(if let Some(shared) = shared {
                record_local_attachment(&tx, &shared.descriptor, blob, provenance)?
            } else {
                record_attachment_blob(&tx, blob)?;
                false
            });
            tx.commit().map_err(sql_failed)
        })?;
        installed.ok_or_else(|| Error::bare(Code::Internal))
    }

    pub(super) fn install_received_attachment(
        &mut self,
        local: &koru_store_core::local_read_publication::RepositoryReadBasis,
        check: &koru_store_core::shared_blobs::BlobCheck,
        size: u64,
        at: Timestamp,
        reserve: &mut dyn FnMut(&mut dyn FnMut() -> Result<()>) -> Result<()>,
    ) -> Result<bool> {
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        super::read_publication::check(&tx, local)?;
        check_attachment_basis(&tx, check)?;
        let blob = Blob {
            hash: check.hash.clone(),
            size,
            mime: "application/octet-stream".to_owned(),
            filename: None,
            created_at: at,
            attributes: Default::default(),
        };
        let mut tx = Some(tx);
        let mut installed = None;
        reserve(&mut || {
            let tx = tx.take().ok_or_else(|| Error::bare(Code::Internal))?;
            installed = Some(record_local_attachment(
                &tx,
                &check.descriptor,
                &blob,
                "received",
            )?);
            tx.commit().map_err(sql_failed)
        })?;
        installed.ok_or_else(|| Error::bare(Code::Internal))
    }

    pub(super) fn publish_attachment(
        &mut self,
        check: &koru_store_core::shared_blobs::BlobCheck,
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        check_read(&tx, check)?;
        publish()?;
        tx.rollback().map_err(sql_failed)
    }
    pub(super) fn capture_attachment_source(&self, id: DocumentId) -> Result<CapturedDocument> {
        // Named-memory connections permit dirty reads; a deferred read alone
        // is not a snapshot there. Normal WAL connections retain their ordinary
        // deferred read snapshot. Never toggle a connection's isolation pragma.
        let dirty_reads: bool = self
            .connection
            .pragma_query_value(None, "read_uncommitted", |row| row.get(0))
            .map_err(sql_failed)?;
        #[cfg(test)]
        let capture_started = std::time::Instant::now();
        let tx = self
            .connection
            .is_autocommit()
            .then(|| {
                rusqlite::Transaction::new_unchecked(
                    &self.connection,
                    if dirty_reads {
                        rusqlite::TransactionBehavior::Immediate
                    } else {
                        rusqlite::TransactionBehavior::Deferred
                    },
                )
            })
            .transpose()
            .map_err(sql_failed)?;
        let cut = position(&self.connection, id)?;
        #[cfg(test)]
        DURING_CAPTURE.with(|slot| {
            let hook = slot.borrow_mut().take();
            if let Some(hook) = hook {
                hook();
            }
        });
        let checkpoint = cut
            .checkpoint
            .as_ref()
            .map(|(seq, _)| self.checkpoint(id, *seq))
            .transpose()?
            .flatten();
        let updates = self.updates_after(id, None)?;
        if let Some(tx) = tx {
            tx.rollback().map_err(sql_failed)?;
        }
        #[cfg(test)]
        {
            MAX_CAPTURE_US.set(
                MAX_CAPTURE_US
                    .get()
                    .max(capture_started.elapsed().as_micros()),
            );
            let bytes = checkpoint.as_ref().map_or(0, |value| value.snapshot.len())
                + updates.iter().map(|value| value.bytes.len()).sum::<usize>();
            MAX_CAPTURE_BYTES.set(MAX_CAPTURE_BYTES.get().max(bytes));
        }
        Ok(CapturedDocument::from_storage(cut, checkpoint, updates))
    }
}

#[cfg(test)]
mod tests;

pub(super) fn local_attachment_pairs(
    connection: &Connection,
    genesis: koru_store_core::collaboration::FactId,
    parent: Option<DocumentId>,
    after: Option<&(DocumentId, BlobHash)>,
    limit: usize,
) -> Result<Vec<(DocumentId, BlobHash)>> {
    let after_id = after.map(|(id, _)| id.to_storage()).unwrap_or_default();
    let after_hash = after.map_or("", |(_, hash)| hash.as_str());
    let parent = parent.map(|id| id.to_storage());
    let mut statement = connection
        .prepare(
            "SELECT resource_id, hash FROM shared_attachment_local
         WHERE genesis=?1 AND (resource_id, hash)>(?2, ?3)
           AND (?4 IS NULL OR resource_id=?4)
         ORDER BY resource_id, hash LIMIT ?5",
        )
        .map_err(sql_failed)?;
    let mut rows = statement
        .query(params![
            genesis.0.as_slice(),
            after_id,
            after_hash,
            parent,
            limit.min(64)
        ])
        .map_err(sql_failed)?;
    let mut pairs = Vec::new();
    while let Some(row) = rows.next().map_err(sql_failed)? {
        let id: String = row.get(0).map_err(sql_failed)?;
        let hash: String = row.get(1).map_err(sql_failed)?;
        pairs.push((
            DocumentId::parse(&id).ok_or_else(|| Error::bare(Code::CorruptState))?,
            BlobHash::parse(&hash)?,
        ));
    }
    Ok(pairs)
}
