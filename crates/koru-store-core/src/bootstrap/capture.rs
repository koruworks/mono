// SPDX-License-Identifier: MPL-2.0

//! Detached repository snapshot capture. The adapter holds one committed read
//! snapshot across this call, outside Store/UI/current-authority guards. Only
//! one document/history payload is reconstructed at a time.
use super::*;
use crate::ports::{HistoryEntry, WorkspaceRepo};
use crate::shared_blobs::{InitialCut, ReferenceExtractor};
use std::collections::BTreeSet;

pub struct CapturedCut {
    pub index: VerifiedIndex,
    /// Exact frontiers, used to fork the retained cut after subsequent typing.
    /// Failure to reproduce them refuses; latest is never a substitute.
    pub frontiers: BTreeMap<DocumentId, Vec<u8>>,
    blob_owners: BTreeMap<String, ResourceDescriptor>,
    governance_version: loro::VersionVector,
    seal: FactId,
}
impl CapturedCut {
    /// Reproduce an immutable indexed history row; a missing retained version
    /// refuses rather than substituting a newer document or capture time.
    pub fn history<R: WorkspaceRepo>(
        &self,
        repo: &R,
        ordinal: u64,
    ) -> Result<(ResourceHeader, Vec<u8>)> {
        let entry = self
            .index
            .index()
            .entries
            .get(usize::try_from(ordinal).map_err(|_| invalid())?)
            .ok_or_else(invalid)?;
        let bytes = match entry.identity {
            Identity::HistoryVersion { document, version } => {
                let row = repo
                    .document_version(version)?
                    .ok_or_else(|| Error::bare(Code::VersionUnavailable))?;
                if row.document != document || row.id != version {
                    return Err(invalid());
                }
                let bytes = super::history::encode_history_version(&row)?;
                let vv = loro::VersionVector::decode(&row.version_vector).map_err(|_| invalid())?;
                if semantic_position(&SemanticVersion::of(&vv))? != entry.position {
                    return Err(invalid());
                }
                bytes
            }
            Identity::HistoryMarker {
                document,
                entry: id,
            } => {
                let row = repo
                    .history_entry(id)?
                    .ok_or_else(|| Error::bare(Code::VersionUnavailable))?;
                if row.document != document || row.id != id {
                    return Err(invalid());
                }
                let bytes = marker_bytes(&row)?;
                super::history::verify_history_marker(&bytes, entry)?;
                bytes
            }
            _ => return Err(invalid()),
        };
        let header = ResourceHeader {
            cut: self.index.digest(),
            ordinal,
            length: bytes.len().try_into().map_err(|_| invalid())?,
            digest: Digest(*blake3::hash(&bytes).as_bytes()),
        };
        header.check(&self.index)?;
        Ok((header, bytes))
    }
    pub fn reads(&self, start: usize, length: usize) -> Result<Vec<ReadResource>> {
        let end = start.checked_add(length).ok_or_else(invalid)?;
        let entries = self
            .index
            .index()
            .entries
            .get(start..end)
            .ok_or_else(invalid)?;
        let seal = self.seal;
        entries
            .iter()
            .map(|entry| {
                Ok(match &entry.identity {
                    Identity::Current { .. } => {
                        ReadResource::Current(entry.descriptor.clone().ok_or_else(invalid)?)
                    }
                    Identity::HistoryVersion { version, .. } => ReadResource::HistoryVersion {
                        descriptor: entry.descriptor.clone().ok_or_else(invalid)?,
                        version: *version,
                    },
                    Identity::HistoryMarker { entry: id, .. } => ReadResource::HistoryMarker {
                        descriptor: entry.descriptor.clone().ok_or_else(invalid)?,
                        entry: *id,
                    },
                    Identity::BlobAuthority => ReadResource::Authority(seal),
                    Identity::Blob { hash } => ReadResource::Blob(crate::shared_blobs::BlobCheck {
                        descriptor: self.blob_owners.get(hash).ok_or_else(invalid)?.clone(),
                        governance: self.index.index().governance,
                        governance_version: self.governance_version.clone(),
                        seal,
                        hash: crate::shared_blobs::canonical_hash(hash)?,
                    }),
                })
            })
            .collect()
    }
    /// Materialize only the selected immutable current cut. Concurrent typing
    /// is harmless while its ancestors remain reproducible; purge/compaction
    /// refuses and requires a fresh capture. This is not publication authority.
    pub fn current<R: WorkspaceRepo>(
        &self,
        repo: &R,
        ordinal: u64,
    ) -> Result<(ResourceHeader, Vec<u8>)> {
        let entry = self
            .index
            .index()
            .entries
            .get(usize::try_from(ordinal).map_err(|_| invalid())?)
            .ok_or_else(invalid)?;
        let Identity::Current { document } = entry.identity else {
            return Err(invalid());
        };
        let expected = self.frontiers.get(&document).ok_or_else(invalid)?;
        let (_, doc) = repo.capture_activation_document(document)?.decode()?;
        let at = loro::Frontiers::decode(expected).map_err(|_| invalid())?;
        let fork = doc
            .fork_at(&at)
            .map_err(|_| Error::bare(Code::VersionUnavailable))?;
        if fork.is_shallow()
            || semantic_position(&SemanticVersion::of(&fork.oplog_vv()))? != entry.position
        {
            return Err(Error::bare(Code::VersionUnavailable));
        }
        let bytes = fork
            .export(loro::ExportMode::Snapshot)
            .map_err(|_| Error::bare(Code::CorruptState))?;
        let header = ResourceHeader {
            cut: self.index.digest(),
            ordinal,
            length: u64::try_from(bytes.len()).map_err(|_| invalid())?,
            digest: Digest(*blake3::hash(&bytes).as_bytes()),
        };
        header.check(&self.index)?;
        Ok((header, bytes))
    }
}

pub fn marker_bytes(marker: &HistoryEntry) -> Result<Vec<u8>> {
    crate::collaboration::canonical(
        b"koru:bootstrap-history-marker:v1\0",
        &(
            marker.id,
            marker.document,
            marker.version,
            marker.reason.as_str(),
            marker.recorded_at.millis(),
            &marker.label,
            &marker.message,
            &marker.boundary,
            marker.pinned,
        ),
    )
}

/// The caller must provide a single repository read snapshot. This captures
/// immutable content, not continuing read authority; every publication still
/// needs the fresh provider/member/resource/grant fence.
pub fn capture_repository_snapshot<R: WorkspaceRepo>(
    repo: &R,
    receipt: &crate::collaboration::ActivationReceipt,
    authority: &dyn crate::collaboration::Authority,
    extractor: &dyn ReferenceExtractor,
) -> Result<CapturedCut> {
    let workspace = receipt.genesis.body.basis.workspace;
    let manifest_id = receipt.genesis.body.manifest;
    let governance_id = receipt.genesis.body.governance;
    if receipt.genesis.body.initial_attachments.is_none() {
        return Err(Error::bare(Code::SharedWorkspaceUnsupported));
    }
    if repo.shared_activation()?.as_ref() != Some(receipt) {
        return Err(invalid());
    }
    let proof = repo.initial_attachment_cut(receipt)?;
    let initial = InitialCut::decode(&proof)?;
    if !initial.matches(&receipt.genesis.body)? {
        return Err(invalid());
    }
    let mut descriptors = BTreeMap::new();
    for descriptor in repo.resource_descriptors()? {
        if descriptors
            .insert(descriptor.resource, descriptor)
            .is_some()
        {
            return Err(invalid());
        }
    }
    let mut entries = Vec::new();
    let mut frontiers = BTreeMap::new();
    let (_, manifest_doc) = repo.capture_activation_document(manifest_id)?.decode()?;
    let manifest = crate::Manifest::from_bootstrap_doc(manifest_doc, receipt)?;
    let mut resources = BTreeSet::from([manifest_id, governance_id]);
    let mut kinds = BTreeMap::new();
    for entry in manifest.entries() {
        resources.insert(entry.id);
        for (id, kind) in std::iter::once((entry.id, entry.kind.as_str()))
            .chain(entry.note.map(|id| (id, "note")))
        {
            if kinds
                .insert(id, kind.to_owned())
                .is_some_and(|known| known != kind)
            {
                return Err(invalid());
            }
            resources.insert(id);
        }
    }
    let grants: BTreeMap<_, BTreeSet<_>> = initial
        .resources
        .iter()
        .map(|r| (r.resource, r.hashes.iter().cloned().collect()))
        .collect();
    let mut hashes = BTreeSet::new();
    let mut versions = BTreeSet::new();
    let mut blob_owners = BTreeMap::new();
    let mut governance_version = None;
    for id in resources {
        let descriptor = descriptors.get(&id).ok_or_else(invalid)?.clone();
        let state = repo
            .document(id)?
            .ok_or_else(|| Error::bare(Code::VersionUnavailable))?;
        let (_, doc) = repo.capture_activation_document(id)?.decode()?;
        if id == governance_id {
            governance_version = Some(doc.oplog_vv());
        }
        let expected_kind = match descriptor.kind {
            ResourceKind::Content => crate::DocumentKind::Document,
            ResourceKind::Manifest => crate::DocumentKind::Manifest,
            ResourceKind::Governance => crate::DocumentKind::Governance,
        };
        if state.kind != expected_kind {
            return Err(invalid());
        }
        let application_kind = if descriptor.kind == ResourceKind::Content {
            Some(kinds.get(&id).ok_or_else(invalid)?.clone())
        } else {
            None
        };
        let entry = Entry {
            identity: Identity::Current { document: id },
            descriptor: Some(descriptor.clone()),
            application_kind: application_kind.clone(),
            position: semantic_position(&SemanticVersion::of(&doc.oplog_vv()))?,
        };
        entry.validate(workspace, receipt.genesis_id)?;
        frontiers.insert(id, doc.oplog_frontiers().encode());
        let snapshot = doc
            .export(loro::ExportMode::Snapshot)
            .map_err(|_| Error::bare(Code::CorruptState))?;
        match descriptor.kind {
            ResourceKind::Manifest => {
                verify_own_manifest_snapshot(&snapshot, &entry, receipt)?;
            }
            ResourceKind::Governance => {
                verify_own_governance_snapshot(&snapshot, &entry, receipt, authority)?;
            }
            ResourceKind::Content => {
                for hash in verify_own_content_snapshot(&snapshot, &entry, extractor)? {
                    if !grants.get(&id).is_some_and(|set| set.contains(&hash)) {
                        return Err(Error::bare(Code::Forbidden));
                    }
                    let parsed = crate::shared_blobs::canonical_hash(&hash)?;
                    if repo.blob(&parsed)?.is_none() {
                        return Err(Error::bare(Code::VersionUnavailable));
                    }
                    hashes.insert(hash);
                    blob_owners
                        .entry(parsed.as_str().to_owned())
                        .or_insert_with(|| descriptor.clone());
                }
                // `history_entries` starts below the cursor (i64::MAX, all-ones
                // id), so a marker with exactly that time and id is never listed
                // and never sent from here. No honest Store mints one (ids are
                // random v4), but the receiver still installs one a hostile
                // sender indexes, and B's own listing then hides it. The fix
                // belongs in that starting cursor (make it inclusive of the
                // largest key), not in a bootstrap rule: neither recorded_at nor
                // the id has a local validity rule a bootstrap could enforce.
                let mut before = None;
                loop {
                    let markers = repo.history_entries(id, before, 128)?;
                    if markers.is_empty() {
                        break;
                    }
                    for marker in &markers {
                        if marker.document != id {
                            return Err(invalid());
                        }
                        let version = repo
                            .document_version(marker.version)?
                            .ok_or_else(|| Error::bare(Code::VersionUnavailable))?;
                        if version.document != id
                            || version.id != marker.version
                            || crate::lifecycle::checksum(&version.snapshot) != version.checksum
                        {
                            return Err(invalid());
                        }
                        // This Store's own rows, but one may come from an earlier
                        // bundle import, whose snapshots were only probe-imported.
                        // The own-bytes gate decodes the whole state inside its
                        // guard, so a malformed row refuses this capture cleanly
                        // (and leaks at most a bounded document) instead of
                        // panicking the sharer's process on a later read. It is
                        // not rebuilt: this document is only read here, never
                        // made live, and a rebuild per saved version would cost
                        // O(history) before the index is even sent.
                        let historic = super::snapshot::read_own(&version.snapshot)?;
                        let vv = loro::VersionVector::decode(&version.version_vector)
                            .map_err(|_| invalid())?;
                        if !super::snapshot::same_entries(&historic.oplog_vv(), &vv) {
                            return Err(Error::bare(Code::VersionUnavailable));
                        }
                        // Historical-only references do not authorize exporting
                        // arbitrary retained blob objects (Q11/Q21).
                        for hash in extractor
                            .extract(application_kind.as_deref().ok_or_else(invalid)?, historic)?
                        {
                            crate::shared_blobs::canonical_hash(&hash)?;
                        }
                        let identity = Identity::HistoryVersion {
                            document: id,
                            version: version.id,
                        };
                        if versions.insert((id, version.id)) {
                            entries.push(Entry {
                                identity,
                                descriptor: Some(descriptor.clone()),
                                application_kind: application_kind.clone(),
                                position: semantic_position(&SemanticVersion::of(&vv))?,
                            });
                        }
                        entries.push(Entry {
                            identity: Identity::HistoryMarker {
                                document: id,
                                entry: marker.id,
                            },
                            descriptor: Some(descriptor.clone()),
                            application_kind: application_kind.clone(),
                            position: Digest(*blake3::hash(&marker_bytes(marker)?).as_bytes()),
                        });
                    }
                    let last = markers.last().ok_or_else(invalid)?;
                    let next = Some((last.recorded_at, last.id));
                    if next == before {
                        return Err(invalid());
                    }
                    before = next;
                }
            }
        }
        entries.push(entry);
    }
    let seal = initial.commitment()?.digest;
    entries.push(Entry {
        identity: Identity::BlobAuthority,
        descriptor: None,
        application_kind: None,
        position: Digest(seal.0),
    });
    for hash in hashes {
        let parsed = crate::shared_blobs::canonical_hash(&hash)?;
        let digest = blake3::Hash::from_hex(parsed.digest()).map_err(|_| invalid())?;
        entries.push(Entry {
            identity: Identity::Blob { hash },
            descriptor: None,
            application_kind: None,
            position: Digest(*digest.as_bytes()),
        });
    }
    entries.sort_by(|a, b| a.identity.cmp(&b.identity));
    let index = Index {
        workspace,
        genesis: receipt.genesis_id,
        manifest: manifest_id,
        governance: governance_id,
        entries,
    }
    .verify()?;
    Ok(CapturedCut {
        index,
        frontiers,
        blob_owners,
        governance_version: governance_version.ok_or_else(invalid)?,
        seal,
    })
}
