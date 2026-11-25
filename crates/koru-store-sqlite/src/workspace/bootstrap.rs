// SPDX-License-Identifier: MPL-2.0

//! Only the receipt-owned leased native stage calls these writes. No route or
//! generic workspace port can plant foreign governance/activation this way.
use super::collaboration::append;
use super::*;

#[cfg(test)]
mod tests;
use koru_store_core::bootstrap::{PreparedResource, ResourceView};
use koru_store_core::collaboration::{ResourceDescriptor, ResourceKind};

/// Developer details of each history refusal, so a test asserts the reason it
/// claims rather than only a code several checks share.
pub(super) const HELD_ROW_DIFFERS: &str = "a different row already holds this history id";
pub(super) const SAME_FRONTIER: &str =
    "this document already holds a saved version at this frontier";
pub(super) const VERSIONS_DIFFER: &str = "installed saved versions differ from the index";
pub(super) const MARKERS_DIFFER: &str = "installed markers differ from the index";
pub(super) const MARKER_VERSION: &str =
    "a marker names a version that is missing or belongs to another document";
pub(super) const UNNAMED_VERSION: &str = "a saved version no marker names";
pub(super) const CAPTURE_TIME: &str =
    "a saved version's capture time is not the recorded time of a marker naming it";
pub(super) const PINNED: &str = "a marker's pinned flag is not what its reason implies";

fn install_version(connection: &Connection, version: &DocumentVersion) -> Result<()> {
    let held = connection.query_row("SELECT id,document_id,snapshot,version_vector,frontiers,checksum,captured_at FROM document_versions WHERE id=?1", [version.id.to_storage()], read_document_version).optional().map_err(sql_failed)?.transpose()?;
    if let Some(held) = held {
        return if held == *version {
            Ok(())
        } else {
            Err(Error::new(Code::IdempotencyConflict, HELD_ROW_DIFFERS))
        };
    }
    if collaboration::activation(connection)?.is_some() {
        return Err(Error::bare(Code::Forbidden));
    }
    // Clocks are compared as bytes below and by UNIQUE(document_id,
    // frontiers): only Loro's own spelling may be stored, or one state could
    // hold two rows. The core receive and seal check this too.
    koru_store_core::bootstrap::check_history_clocks(&version.version_vector, &version.frontiers)?;
    let duplicate: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM document_versions WHERE document_id=?1 AND frontiers=?2)",
            params![version.document.to_storage(), version.frontiers],
            |row| row.get(0),
        )
        .map_err(sql_failed)?;
    if duplicate {
        return Err(Error::new(Code::IdempotencyConflict, SAME_FRONTIER));
    }
    connection.execute("INSERT INTO document_versions(id,document_id,snapshot,version_vector,frontiers,checksum,captured_at) VALUES(?1,?2,?3,?4,?5,?6,?7)", params![version.id.to_storage(),version.document.to_storage(),version.snapshot,version.version_vector,version.frontiers,version.checksum,version.captured_at.millis()]).map_err(sql_failed)?;
    Ok(())
}

fn install_marker(connection: &Connection, marker: &HistoryEntry) -> Result<()> {
    let held = connection.query_row("SELECT id,document_id,version_id,reason,recorded_at,label,message,boundary,pinned FROM document_history WHERE id=?1", [marker.id.to_storage()], read_history_entry).optional().map_err(sql_failed)?.transpose()?;
    if let Some(held) = held {
        return if held == *marker {
            Ok(())
        } else {
            Err(Error::new(Code::IdempotencyConflict, HELD_ROW_DIFFERS))
        };
    }
    if collaboration::activation(connection)?.is_some() {
        return Err(Error::bare(Code::Forbidden));
    }
    let version_present: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM document_versions WHERE id=?1 AND document_id=?2)",
            params![marker.version.to_storage(), marker.document.to_storage()],
            |row| row.get(0),
        )
        .map_err(sql_failed)?;
    if !version_present {
        return Err(Error::new(Code::VersionUnavailable, MARKER_VERSION));
    }
    connection.execute("INSERT INTO document_history(id,document_id,version_id,reason,recorded_at,label,message,boundary,pinned) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)", params![marker.id.to_storage(),marker.document.to_storage(),marker.version.to_storage(),marker.reason.as_str(),marker.recorded_at.millis(),marker.label,marker.message,marker.boundary,i64::from(marker.pinned)]).map_err(sql_failed)?;
    Ok(())
}

/// The repository's own exact-history check, run when activation is written
/// and again by every seal. It reads each table once and compares in memory
/// (O(n log n)): the installed (id, document) pairs must be exactly the
/// index's, every marker names a version of its own document, every version is
/// named by a marker whose `recorded_at` is the version's `captured_at`, and
/// every marker's `pinned` is what its reason implies. `Index::validate`
/// already refuses an id listed twice, so the index side needs no count.
pub(super) fn validate_history_set(
    connection: &Connection,
    index: &koru_store_core::bootstrap::VerifiedIndex,
) -> Result<()> {
    use koru_store_core::bootstrap::Identity;
    use std::collections::{BTreeMap, BTreeSet};
    // Set mismatches are this stage's own state (what was installed against
    // the index): local. Rules about a row's content judge what the sender
    // sent, installed verbatim: the sender's (`CrdtRejected`).
    let corrupt = |detail: &'static str| Error::new(Code::CorruptState, detail);
    let sent = |detail: &'static str| Error::new(Code::CrdtRejected, detail);
    let mut expected_versions = BTreeSet::new();
    let mut expected_markers = BTreeSet::new();
    for entry in &index.index().entries {
        match entry.identity {
            Identity::HistoryVersion { document, version } => {
                expected_versions.insert((version.to_storage(), document.to_storage()));
            }
            Identity::HistoryMarker { document, entry } => {
                expected_markers.insert((entry.to_storage(), document.to_storage()));
            }
            _ => {}
        }
    }
    // id -> (document, captured_at)
    let mut versions = BTreeMap::new();
    let mut query = connection
        .prepare("SELECT id,document_id,captured_at FROM document_versions")
        .map_err(sql_failed)?;
    let rows = query
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
        .map_err(sql_failed)?;
    for row in rows {
        let (id, document, captured_at) = row.map_err(sql_failed)?;
        versions.insert(id, (document, captured_at));
    }
    drop(query);
    if versions
        .iter()
        .map(|(id, (document, _))| (id.clone(), document.clone()))
        .collect::<BTreeSet<_>>()
        != expected_versions
    {
        return Err(corrupt(VERSIONS_DIFFER));
    }
    let mut query = connection
        .prepare("SELECT id,document_id,version_id,reason,recorded_at,pinned FROM document_history")
        .map_err(sql_failed)?;
    let rows = query
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })
        .map_err(sql_failed)?
        .map(|row| row.map_err(sql_failed))
        .collect::<Result<Vec<_>>>()?;
    drop(query);
    if rows
        .iter()
        .map(|(id, document, ..)| (id.clone(), document.clone()))
        .collect::<BTreeSet<_>>()
        != expected_markers
    {
        return Err(corrupt(MARKERS_DIFFER));
    }
    // version id -> recorded_at of every marker naming it
    let mut named: BTreeMap<&str, BTreeSet<i64>> = BTreeMap::new();
    for (_, document, version, reason, recorded_at, pinned) in &rows {
        if versions
            .get(version)
            .is_none_or(|(owner, _)| owner != document)
        {
            return Err(sent(MARKER_VERSION));
        }
        let reason = HistoryReason::parse(reason).ok_or_else(|| sent(PINNED))?;
        if (*pinned != 0) != reason.pinned() {
            return Err(sent(PINNED));
        }
        named.entry(version).or_default().insert(*recorded_at);
    }
    for (id, (_, captured_at)) in &versions {
        let Some(times) = named.get(id.as_str()) else {
            return Err(sent(UNNAMED_VERSION));
        };
        if !times.contains(captured_at) {
            return Err(sent(CAPTURE_TIME));
        }
    }
    Ok(())
}

fn describe(connection: &Connection, descriptor: &ResourceDescriptor) -> Result<()> {
    if let Some(held) = collaboration::descriptor(connection, descriptor.resource)? {
        return if held == *descriptor {
            Ok(())
        } else {
            Err(Error::bare(Code::IdempotencyConflict))
        };
    }
    let kind = match descriptor.kind {
        ResourceKind::Content => "content",
        ResourceKind::Manifest => "manifest",
        ResourceKind::Governance => "governance",
    };
    connection.execute("INSERT INTO resource_descriptors(resource_id,workspace_id,kind,format,genesis) VALUES(?1,?2,?3,?4,?5)", params![descriptor.resource.to_storage(), descriptor.workspace.to_storage(),kind,descriptor.format,descriptor.genesis.0.as_slice()]).map_err(sql_failed)?;
    Ok(())
}
impl SqliteWorkspace {
    pub(super) fn publish_governance_cut(
        &mut self,
        genesis: koru_store_core::collaboration::FactId,
        governance: DocumentId,
        version: &[u8],
        expected_admission: &koru_store_core::admission::Coordinator,
        resources: &[koru_store_core::bootstrap::ReadResource],
        recheck: &mut dyn FnMut() -> Result<()>,
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        use koru_store_core::bootstrap::ReadResource;
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        let receipt =
            collaboration::activation(&tx)?.ok_or_else(|| Error::bare(Code::Forbidden))?;
        if receipt.genesis_id != genesis
            || receipt.genesis.body.governance != governance
            || admission::fence(&tx)?.as_ref() != Some(&(expected_admission.clone(), genesis))
        {
            return Err(Error::bare(Code::Forbidden));
        }
        let current: Vec<u8> = tx
            .query_row(
                "SELECT version_vector FROM loro_documents WHERE id=?1",
                [governance.to_storage()],
                |row| row.get(0),
            )
            .map_err(sql_failed)?;
        if current != version {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        for resource in resources {
            let descriptor = match resource {
                ReadResource::Current(d)
                | ReadResource::HistoryVersion { descriptor: d, .. }
                | ReadResource::HistoryMarker { descriptor: d, .. } => Some(d),
                ReadResource::Authority(seal) => {
                    let matches: bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM shared_attachment_seal WHERE singleton=1 AND genesis=?1 AND digest=?2)",params![genesis.0.as_slice(),seal.0.as_slice()],|row|row.get(0)).map_err(sql_failed)?;
                    if !matches {
                        return Err(Error::bare(Code::Forbidden));
                    }
                    None
                }
            };
            if let Some(d) = descriptor {
                if collaboration::descriptor(&tx, d.resource)?.as_ref() != Some(d) {
                    return Err(Error::bare(Code::Forbidden));
                }
                let kind: Option<String> = tx
                    .query_row(
                        "SELECT kind FROM loro_documents WHERE id=?1",
                        [d.resource.to_storage()],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(sql_failed)?;
                let expected = match d.kind {
                    ResourceKind::Content => "document",
                    ResourceKind::Manifest => "manifest",
                    ResourceKind::Governance => "governance",
                };
                if kind.as_deref() != Some(expected) {
                    return Err(Error::bare(Code::Forbidden));
                }
            }
            let present=match resource {
                ReadResource::HistoryVersion { descriptor, version } => tx.query_row("SELECT EXISTS(SELECT 1 FROM document_versions WHERE id=?1 AND document_id=?2)",params![version.to_storage(),descriptor.resource.to_storage()],|row|row.get::<_,bool>(0)).map_err(sql_failed)?,
                ReadResource::HistoryMarker { descriptor, entry } => tx.query_row("SELECT EXISTS(SELECT 1 FROM document_history WHERE id=?1 AND document_id=?2)",params![entry.to_storage(),descriptor.resource.to_storage()],|row|row.get::<_,bool>(0)).map_err(sql_failed)?,
                _=>true,
            };
            if !present {
                return Err(Error::bare(Code::Forbidden));
            }
        }
        recheck()?;
        publish()?;
        tx.rollback().map_err(sql_failed)
    }
    pub(crate) fn commit_bootstrap_name(
        &mut self,
        commit: &koru_store_core::bootstrap::PreparedNameCommit,
        recheck: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        if let Some(batch) = commit.batch() {
            // A stage is not a workspace yet: the ledger takes this
            // governance when the joined workspace is first loaded.
            self.commit_governance_checked(
                batch,
                commit.expected(),
                &mut |connection| {
                    if collaboration::activation(connection)?.as_ref() != Some(commit.receipt()) {
                        return Err(Error::bare(Code::Forbidden));
                    }
                    recheck()
                },
                &mut || Ok(()),
            )?;
            Ok(())
        } else {
            let tx = self
                .connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .map_err(sql_failed)?;
            if collaboration::activation(&tx)?.as_ref() != Some(commit.receipt()) {
                return Err(Error::bare(Code::Forbidden));
            }
            let encoded: Vec<u8> = tx
                .query_row(
                    "SELECT version_vector FROM loro_documents WHERE id=?1",
                    [commit.receipt().genesis.body.governance.to_storage()],
                    |row| row.get(0),
                )
                .map_err(sql_failed)?;
            if loro::VersionVector::decode(&encoded).map_err(|_| Error::bare(Code::CorruptState))?
                != *commit.expected()
            {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
            recheck()?;
            tx.rollback().map_err(sql_failed)
        }
    }
    pub(crate) fn install_bootstrap_receipt(
        &mut self,
        job: &koru_store_core::adoption::Job,
        index: &koru_store_core::bootstrap::VerifiedIndex,
        receipt: &koru_store_core::collaboration::ActivationReceipt,
        recheck: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        use koru_store_core::bootstrap::Identity;
        use koru_store_core::shared_blobs::SemanticVersion;
        if !matches!(job.phase, koru_store_core::adoption::Phase::Receiving { cut, .. } if cut == index.digest())
            || index.index().workspace != job.intent.consent.workspace
            || index.index().genesis != job.intent.consent.genesis
            || receipt.genesis_id != job.intent.consent.genesis
            || receipt.genesis.id()? != receipt.genesis_id
        {
            return Err(Error::bare(Code::InvalidRequest));
        }
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        recheck()?;
        let forbidden: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM workspace_creation_custody) OR EXISTS(SELECT 1 FROM admission_resource_fence) OR EXISTS(SELECT 1 FROM admission_results) OR EXISTS(SELECT 1 FROM admission_outbox)", [], |row|row.get(0)).map_err(sql_failed)?;
        if forbidden {
            return Err(Error::bare(Code::Forbidden));
        }
        let mut resources = std::collections::BTreeSet::new();
        for entry in &index.index().entries {
            match entry.identity {
                Identity::Current { document } => {
                    resources.insert(document);
                    if collaboration::descriptor(&tx, document)?.as_ref()
                        != entry.descriptor.as_ref()
                    {
                        return Err(Error::bare(Code::CorruptState));
                    }
                    let bytes: Vec<u8> = tx
                        .query_row(
                            "SELECT version_vector FROM loro_documents WHERE id=?1",
                            [document.to_storage()],
                            |row| row.get(0),
                        )
                        .map_err(sql_failed)?;
                    let vv = loro::VersionVector::decode(&bytes)
                        .map_err(|_| Error::bare(Code::CorruptState))?;
                    if koru_store_core::bootstrap::semantic_position(&SemanticVersion::of(&vv))?
                        != entry.position
                    {
                        return Err(Error::bare(Code::IdempotencyConflict));
                    }
                }
                Identity::HistoryVersion { document, version } => {
                    let present: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM document_versions WHERE id=?1 AND document_id=?2)", params![version.to_storage(),document.to_storage()], |row|row.get(0)).map_err(sql_failed)?;
                    if !present {
                        return Err(Error::bare(Code::VersionUnavailable));
                    }
                }
                Identity::HistoryMarker { document, entry } => {
                    let present: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM document_history WHERE id=?1 AND document_id=?2)", params![entry.to_storage(),document.to_storage()], |row|row.get(0)).map_err(sql_failed)?;
                    if !present {
                        return Err(Error::bare(Code::VersionUnavailable));
                    }
                }
                _ => {}
            }
        }
        let mut query = tx
            .prepare("SELECT id FROM loro_documents")
            .map_err(sql_failed)?;
        let actual: std::collections::BTreeSet<_> = query
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(sql_failed)?
            .map(|row| row.map_err(sql_failed))
            .collect::<Result<_>>()?;
        drop(query);
        if actual != resources.iter().map(|id| id.to_storage()).collect() {
            return Err(Error::bare(Code::CorruptState));
        }
        validate_history_set(&tx, index)?;
        let held = collaboration::activation(&tx)?;
        match held {
            Some(held) if held == *receipt => {}
            Some(_) => return Err(Error::bare(Code::IdempotencyConflict)),
            None => {
                let encoded =
                    serde_json::to_vec(receipt).map_err(|_| Error::bare(Code::InvalidRequest))?;
                tx.execute(
                    "INSERT INTO shared_activation(singleton,receipt) VALUES(1,?1)",
                    [encoded],
                )
                .map_err(sql_failed)?;
            }
        }
        tx.commit().map_err(sql_failed)
    }
    pub(crate) fn install_bootstrap_resource(
        &mut self,
        resource: &PreparedResource,
        recheck: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        let tx = self
            .connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(sql_failed)?;
        recheck()?;
        match resource.view() {
            ResourceView::HistoryVersion(version) => {
                install_version(&tx, version)?;
            }
            ResourceView::HistoryMarker(marker) => {
                install_marker(&tx, marker)?;
            }
            ResourceView::Current {
                descriptor,
                snapshot,
                version,
                frontiers,
            } => {
                let kind = match descriptor.kind {
                    ResourceKind::Content => DocumentKind::Document,
                    ResourceKind::Manifest => DocumentKind::Manifest,
                    ResourceKind::Governance => DocumentKind::Governance,
                };
                let held: Option<String> = tx
                    .query_row(
                        "SELECT kind FROM loro_documents WHERE id=?1",
                        [descriptor.resource.to_storage()],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(sql_failed)?;
                if let Some(held) = held {
                    let first: Option<Vec<u8>> = tx.query_row("SELECT update_bytes FROM loro_updates WHERE document_id=?1 ORDER BY seq LIMIT 1", [descriptor.resource.to_storage()], |row|row.get(0)).optional().map_err(sql_failed)?;
                    if held != kind.as_str() || first.as_deref() != Some(snapshot) {
                        return Err(Error::bare(Code::IdempotencyConflict));
                    }
                    if collaboration::descriptor(&tx, descriptor.resource)?.as_ref()
                        != Some(descriptor)
                    {
                        return Err(Error::bare(Code::CorruptState));
                    }
                } else {
                    if collaboration::activation(&tx)?.is_some() {
                        return Err(Error::bare(Code::Forbidden));
                    }
                    let at = Timestamp::now();
                    tx.execute("INSERT INTO loro_documents(id,kind,latest_checkpoint_seq,version_vector,frontiers,updated_at) VALUES(?1,?2,NULL,x'',x'',?3)", params![descriptor.resource.to_storage(),kind.as_str(),at.millis()]).map_err(sql_failed)?;
                    describe(&tx, descriptor)?;
                    append(
                        &tx,
                        &UpdateBatch {
                            document: descriptor.resource,
                            updates: vec![snapshot.to_vec()],
                            version_vector: version.to_vec(),
                            frontiers: frontiers.to_vec(),
                            origins: vec![koru_store_core::ports::UpdateOrigin::Store],
                            received_at: at,
                        },
                    )?;
                }
            }
            ResourceView::Authority {
                receipt,
                cut,
                canonical,
                commitment,
            } => {
                let held: Option<Vec<u8>> = tx
                    .query_row(
                        "SELECT canonical_cut FROM shared_attachment_seal WHERE singleton=1",
                        [],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(sql_failed)?;
                if let Some(held) = held {
                    if held != canonical {
                        return Err(Error::bare(Code::IdempotencyConflict));
                    }
                    shared_blobs::validate_seal(&tx, receipt, None)?;
                } else {
                    if collaboration::activation(&tx)?.is_some() {
                        return Err(Error::bare(Code::Forbidden));
                    }
                    // Retained initial grant descriptors may outlive a purged
                    // document. They do not create content or routing, and do
                    // not authorize transferring historical-only blob bytes.
                    for original in &cut.resources {
                        describe(
                            &tx,
                            &ResourceDescriptor {
                                workspace: cut.basis.workspace,
                                resource: original.resource,
                                kind: ResourceKind::Content,
                                format: 1,
                                genesis: receipt.genesis_id,
                            },
                        )?;
                    }
                    shared_blobs::install_cut(&tx, cut, canonical, commitment, receipt)?;
                }
            }
        }
        tx.commit().map_err(sql_failed)
    }
}
