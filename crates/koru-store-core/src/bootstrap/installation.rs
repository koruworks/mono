// SPDX-License-Identifier: MPL-2.0

//! Full owned-stage validation, after durable resource writes/receipt install.
//! A structural index or media-complete token cannot construct this seal.
use super::*;
use crate::adoption::{AllocationReceipt, Job, Phase};
use crate::collaboration::{ActivationReceipt, Authority, Generation};
use crate::ports::WorkspaceRepo;
use crate::shared_blobs::{InitialCut, ObjectReader, ReferenceExtractor};
use std::collections::BTreeSet;

pub struct VerifiedInstallation {
    allocation: AllocationReceipt,
    receipt: ActivationReceipt,
    index: VerifiedIndex,
    appearance: crate::collaboration::Appearance,
    /// The verified membership record as it stands in the stage (the
    /// sharer's, plus this person's own name fact once committed), and the
    /// role it gives this device's member. A rejoin rebuilds the copy's
    /// record from exactly these bytes (Q66).
    governance: StagedGovernance,
}
/// The stage's verified membership record, for a rejoin.
#[derive(Clone)]
pub struct StagedGovernance {
    pub snapshot: Vec<u8>,
    pub version: loro::VersionVector,
    pub frontiers: Vec<u8>,
    pub role: crate::collaboration::Role,
}
impl VerifiedInstallation {
    pub fn governance(&self) -> &StagedGovernance {
        &self.governance
    }
    pub fn allocation(&self) -> &AllocationReceipt {
        &self.allocation
    }
    pub fn receipt(&self) -> &ActivationReceipt {
        &self.receipt
    }
    pub fn index(&self) -> &VerifiedIndex {
        &self.index
    }
    pub fn appearance(&self) -> &crate::collaboration::Appearance {
        &self.appearance
    }
}
pub fn verify_installation<R: WorkspaceRepo>(
    allocation: &AllocationReceipt,
    repo: &R,
    job: &Job,
    index: &VerifiedIndex,
    receipt: &ActivationReceipt,
    authority: &dyn Authority,
    extractor: &dyn ReferenceExtractor,
    objects: &dyn ObjectReader,
) -> Result<VerifiedInstallation> {
    allocation.check_job(job)?;
    if !matches!(job.phase, Phase::Receiving { cut, .. } | Phase::Ready { cut, .. } | Phase::Promoted { cut, .. } if cut == index.digest())
        || index.index().workspace != job.intent.consent.workspace
        || index.index().genesis != job.intent.consent.genesis
        || receipt.genesis_id != job.intent.consent.genesis
        || receipt.genesis.id()? != receipt.genesis_id
        || receipt.genesis.body.basis.workspace != index.index().workspace
        || receipt.genesis.body.manifest != index.index().manifest
        || receipt.genesis.body.governance != index.index().governance
        || repo.shared_activation()?.as_ref() != Some(receipt)
    {
        return Err(invalid());
    }
    repo.validate_attachment_seal(receipt, None)?;
    repo.validate_bootstrap_history(index)?;
    let proof = InitialCut::decode(&repo.initial_attachment_cut(receipt)?)?;
    if !proof.matches(&receipt.genesis.body)? {
        return Err(invalid());
    }
    let grants: BTreeMap<_, BTreeSet<_>> = proof
        .resources
        .iter()
        .map(|r| (r.resource, r.hashes.iter().cloned().collect()))
        .collect();
    let mut current = BTreeSet::new();
    let mut expected_descriptors = BTreeMap::new();
    let mut expected_blobs = BTreeSet::new();
    let mut present_blobs = BTreeSet::new();
    let mut manifest_resources = None;
    let mut governance = None;
    let mut proof_seen = false;
    let mut captured = BTreeMap::new();
    let mut named: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
    for entry in &index.index().entries {
        match &entry.identity {
            Identity::Current { document } => {
                current.insert(*document);
                let descriptor = entry.descriptor.as_ref().ok_or_else(invalid)?;
                if repo.resource_descriptor(*document)?.as_ref() != Some(descriptor) {
                    return Err(invalid());
                }
                expected_descriptors.insert(*document, descriptor.clone());
                let (_, doc) = repo.capture_activation_document(*document)?.decode()?;
                let at_cut =
                    semantic_position(&SemanticVersion::of(&doc.oplog_vv()))? == entry.position;
                if !at_cut && descriptor.kind != ResourceKind::Governance {
                    return Err(Error::bare(Code::VersionUnavailable));
                }
                let bytes = doc
                    .export(loro::ExportMode::Snapshot)
                    .map_err(|_| invalid())?;
                match descriptor.kind {
                    ResourceKind::Manifest => {
                        let manifest = verify_own_manifest_snapshot(&bytes, entry, receipt)?;
                        let mut ids =
                            BTreeSet::from([index.index().manifest, index.index().governance]);
                        for item in manifest.entries() {
                            ids.insert(item.id);
                            if let Some(note) = item.note {
                                ids.insert(note);
                            }
                        }
                        manifest_resources = Some(ids);
                    }
                    ResourceKind::Governance => {
                        let original = if at_cut {
                            None
                        } else {
                            Some(
                                repo.updates_after(*document, None)?
                                    .first()
                                    .ok_or_else(invalid)?
                                    .bytes
                                    .clone(),
                            )
                        };
                        governance = Some(super::display::installed_governance(
                            job,
                            entry,
                            receipt,
                            &bytes,
                            original.as_deref(),
                            authority,
                        )?);
                    }
                    ResourceKind::Content => {
                        for hash in verify_own_content_snapshot(&bytes, entry, extractor)? {
                            if !grants
                                .get(document)
                                .is_some_and(|allowed| allowed.contains(&hash))
                            {
                                return Err(Error::bare(Code::Forbidden));
                            }
                            expected_blobs.insert(hash);
                        }
                    }
                }
            }
            Identity::BlobAuthority => {
                if entry.position.0 != proof.commitment()?.digest.0 {
                    return Err(invalid());
                }
                proof_seen = true;
            }
            Identity::Blob { hash } => {
                present_blobs.insert(hash.clone());
                let parsed = crate::shared_blobs::canonical_hash(hash)?;
                let metadata = repo
                    .blob(&parsed)?
                    .ok_or_else(|| Error::bare(Code::VersionUnavailable))?;
                if metadata.size > crate::ports::BLOB_UPLOAD_BODY_LIMIT || !objects.has(&parsed)? {
                    return Err(invalid());
                }
                let mut offset = 0u64;
                let mut hasher = blake3::Hasher::new();
                while offset < metadata.size {
                    let length = (metadata.size - offset).min(crate::shared_blobs::MAX_RANGE as u64)
                        as usize;
                    let bytes = objects.read_range(&parsed, offset, length)?;
                    if bytes.len() != length {
                        return Err(Error::bare(Code::VersionUnavailable));
                    }
                    hasher.update(&bytes);
                    offset = offset.checked_add(length as u64).ok_or_else(invalid)?;
                }
                if hasher.finalize().as_bytes() != &entry.position.0
                    || !objects.read_range(&parsed, offset, 1)?.is_empty()
                {
                    return Err(Error::bare(Code::CorruptState));
                }
            }
            Identity::HistoryVersion { document, version } => {
                let row = repo
                    .document_version(*version)?
                    .ok_or_else(|| Error::bare(Code::VersionUnavailable))?;
                if row.document != *document || row.id != *version {
                    return Err(invalid());
                }
                // What this proves is limited: a version's index position is
                // only its semantic version vector. After install, its snapshot,
                // vector, frontier and checksum bytes can be swapped for any
                // self-consistent alternative at the same semantic version (a
                // different snapshot encoding, or other content under the same
                // op ids) and this seal still passes. Binding the bytes would
                // need the index to carry their digest: a format change.
                // The stage holds the rebuilt export this Store wrote at receive, so
                // the own-bytes gate (read_own) suffices; a rebuild per saved version
                // here would spend the sharer's 25-second wait for the joiner's name.
                super::history::validate_own_version(&row, entry, extractor)?;
                captured.insert((row.document, row.id), row.captured_at);
            }
            Identity::HistoryMarker {
                document,
                entry: id,
            } => {
                let row = repo
                    .history_entry(*id)?
                    .ok_or_else(|| Error::bare(Code::VersionUnavailable))?;
                if row.document != *document || row.id != *id {
                    return Err(invalid());
                }
                super::history::verify_indexed_marker(
                    &super::capture::marker_bytes(&row)?,
                    entry,
                    index.index(),
                )?;
                named
                    .entry((row.document, row.version))
                    .or_default()
                    .insert(row.recorded_at);
            }
        }
    }
    // Capture only sends versions its markers name: an indexed version no
    // installed marker names is extra state, and one whose capture time no
    // naming marker recorded is not a row any Store wrote. Checked here on the
    // rows themselves, independently of the repository's own set check above.
    super::history::check_version_references(index.index(), &captured, &named)?;
    if !proof_seen
        || manifest_resources.as_ref() != Some(&current)
        || expected_blobs != present_blobs
        || repo
            .documents()?
            .iter()
            .map(|row| row.id)
            .collect::<BTreeSet<_>>()
            != current
    {
        return Err(invalid());
    }
    for original in &proof.resources {
        expected_descriptors
            .entry(original.resource)
            .or_insert_with(|| ResourceDescriptor {
                workspace: index.index().workspace,
                resource: original.resource,
                kind: ResourceKind::Content,
                format: 1,
                genesis: receipt.genesis_id,
            });
    }
    let held_descriptors: BTreeMap<_, _> = repo
        .resource_descriptors()?
        .into_iter()
        .map(|d| (d.resource, d))
        .collect();
    if held_descriptors != expected_descriptors {
        return Err(invalid());
    }
    let held = governance.ok_or_else(invalid)?;
    let projection = held.project(authority)?;
    let result = crate::admission::workspace::WorkspaceResult::decode(
        job.result_bytes.as_ref().ok_or_else(invalid)?,
    )?;
    let crate::admission::workspace::Decision::Admitted { fact, generation } = result.decision
    else {
        return Err(invalid());
    };
    if projection
        .active_role(job.intent.expected_profile)
        .is_none()
        || projection.pin(job.intent.expected_profile) != Some(job.intent.actor.binding)
        || projection
            .members
            .get(&job.intent.expected_profile)
            .map(|m| m.0)
            != Some(generation)
        || generation != Generation::Granted(fact.id()?)
        || held.facts()?.get(&fact.id()?) != Some(&fact)
    {
        return Err(Error::bare(Code::Forbidden));
    }
    if let Some(name) = &job.member_name {
        let id = name.fact_id()?;
        let facts = held.facts()?;
        if let Some(fact) = facts.get(&id) {
            if fact.body != name.body
                || projection.outcomes.get(&id) != Some(&crate::collaboration::Outcome::Applied)
            {
                return Err(Error::bare(Code::CorruptState));
            }
        } else if name.committed.is_some() {
            return Err(Error::bare(Code::CorruptState));
        }
    }
    Ok(VerifiedInstallation {
        allocation: allocation.clone(),
        receipt: receipt.clone(),
        index: index.index().clone().verify()?,
        appearance: projection.appearance.clone(),
        governance: StagedGovernance {
            snapshot: held.snapshot()?,
            version: held.version(),
            frontiers: held.frontiers(),
            role: projection
                .active_role(job.intent.expected_profile)
                .ok_or_else(|| Error::bare(Code::Forbidden))?,
        },
    })
}
