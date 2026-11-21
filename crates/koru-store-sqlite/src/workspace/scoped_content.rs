// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::collaboration::ResourceKind;
use koru_store_core::local_read_publication::RepositoryReadBasis;
use koru_store_core::scoped_content::Commit;

/// The activation, `commit`'s descriptor (exactly a content resource of this
/// workspace, or exactly its shared Manifest: `kind` says which, and nothing
/// else is ever scoped), the governance position and, when asked, the
/// resource's own position.
fn validate(
    connection: &Connection,
    commit: &Commit,
    content_position: bool,
    kind: ResourceKind,
) -> Result<()> {
    let receipt =
        collaboration::activation(connection)?.ok_or_else(|| Error::bare(Code::Forbidden))?;
    let descriptor = collaboration::descriptor(connection, commit.batch.document)?
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    let shape = match kind {
        ResourceKind::Content => {
            descriptor.format == 1
                && descriptor.resource != receipt.genesis.body.manifest
                && descriptor.resource != receipt.genesis.body.governance
        }
        ResourceKind::Manifest => {
            descriptor.format == koru_store_core::collaboration::SHARED_MANIFEST_FORMAT
                && descriptor.resource == receipt.genesis.body.manifest
        }
        ResourceKind::Governance => false,
    };
    if descriptor != commit.descriptor
        || descriptor.kind != kind
        || !shape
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
        validate(&tx, commit, true, ResourceKind::Content)?;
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
        validate(&tx, commit, true, ResourceKind::Content)?;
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
        validate(&tx, commit, false, ResourceKind::Content)?;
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
        validate(&tx, commit, true, ResourceKind::Content)?;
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

impl SqliteWorkspace {
    /// The shared Manifest's frozen accepted bytes going out: the same
    /// checks as content's, against the Manifest's own descriptor.
    pub(super) fn publish_live_manifest(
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
        validate(&tx, commit, false, ResourceKind::Manifest)?;
        super::read_publication::check(&tx, local)?;
        publish()?;
        tx.rollback().map_err(sql_failed)
    }

    /// A collaborator's Manifest change coming in: both positions compared
    /// and the local read checked under one workspace writer; then, inside
    /// the caller's reservation, materializable rows, local-only unavailable
    /// dispositions, and the Manifest journal are committed together.
    /// A pre-existing local descriptor still refuses the whole change.
    pub(super) fn commit_live_manifest(
        &mut self,
        commit: &koru_store_core::scoped_content::ManifestCommit,
        local: &RepositoryReadBasis,
        reserve: &mut dyn FnMut(&mut dyn FnMut() -> Result<()>) -> Result<()>,
    ) -> Result<u64> {
        let check = &commit.check;
        bind_local_target(check, local)?;
        if check.batch.updates.is_empty()
            || check.batch.origins.len() != check.batch.updates.len()
            || check.batch.origins.iter().any(|origin| !matches!(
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
        validate(&tx, check, true, ResourceKind::Manifest)?;
        super::read_publication::check(&tx, local)?;
        let receipt =
            collaboration::activation(&tx)?.ok_or_else(|| Error::bare(Code::Forbidden))?;
        let body = &receipt.genesis.body;
        let mut seen = std::collections::BTreeSet::new();
        for descriptor in &commit.added {
            if descriptor.workspace != body.basis.workspace
                || descriptor.genesis != receipt.genesis_id
                || descriptor.kind != ResourceKind::Content
                || descriptor.format != 1
                || descriptor.resource == body.manifest
                || descriptor.resource == body.governance
                || !seen.insert(descriptor.resource)
            {
                return Err(Error::bare(Code::InvalidRequest));
            }
        }
        for (resource, _) in &commit.unavailable {
            if *resource == body.manifest || *resource == body.governance || !seen.insert(*resource)
            {
                return Err(Error::bare(Code::InvalidRequest));
            }
        }
        let mut tx = Some(tx);
        let mut head = None;
        reserve(&mut || {
            let tx = tx.take().ok_or_else(|| Error::bare(Code::Internal))?;
            for descriptor in &commit.added {
                // Append-only: an id described once is never described again,
                // so a removed document's id cannot come back.
                if collaboration::descriptor(&tx, descriptor.resource)?.is_some() {
                    return Err(Error::new(
                        Code::Forbidden,
                        "that resource id was already used in this workspace",
                    ));
                }
                let inserted = tx
                    .execute(
                        "INSERT OR IGNORE INTO loro_documents
                           (id, kind, latest_checkpoint_seq, version_vector, frontiers, updated_at)
                         VALUES (?1, ?2, NULL, ?3, ?4, ?5)",
                        params![
                            descriptor.resource.to_storage(),
                            DocumentKind::Document.as_str(),
                            Vec::<u8>::new(),
                            Vec::<u8>::new(),
                            check.batch.received_at.millis()
                        ],
                    )
                    .map_err(sql_failed)?;
                if inserted == 0 {
                    // Retained bytes are not shared by being named.
                    return Err(Error::new(
                        Code::Forbidden,
                        "retained bytes cannot be published into a shared workspace",
                    ));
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
            for (resource, reason) in &commit.unavailable {
                use koru_store_core::scoped_content::UnavailableResourceReason;
                if collaboration::descriptor(&tx, *resource)?.is_some()
                    || (*reason == UnavailableResourceReason::ParentUnavailable
                        && tx
                            .query_row(
                                "SELECT EXISTS (SELECT 1 FROM loro_documents WHERE id=?1)",
                                [resource.to_storage()],
                                |row| row.get::<_, bool>(0),
                            )
                            .map_err(sql_failed)?)
                {
                    return Err(Error::bare(Code::IdempotencyConflict));
                }
                let reason = match reason {
                    UnavailableResourceReason::LocalIdCollision => "local_id_collision",
                    UnavailableResourceReason::ParentUnavailable => "parent_unavailable",
                };
                tx.execute(
                    "INSERT INTO shared_unavailable_resources (genesis, resource_id, reason)
                     VALUES (?1, ?2, ?3)",
                    params![
                        receipt.genesis_id.0.as_slice(),
                        resource.to_storage(),
                        reason
                    ],
                )
                .map_err(sql_failed)?;
            }
            let committed = collaboration::append(&tx, &check.batch)?;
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
