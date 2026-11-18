// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::collaboration::*;
use crate::{BlobHash, Manifest, Timestamp};
use std::collections::BTreeMap;

pub struct ActivationStart {
    pub(crate) basis: ActivationBasis,
    pub(crate) request: [u8; 16],
    pub(crate) governance: DocumentId,
    pub(crate) peer: u64,
    pub(crate) manifest: CapturedDocument,
    pub(crate) lifecycle: crate::service::collaboration::ActivationLifecycleBasis,
}

/// One resource is captured and decoded at a time. No complete document forks
/// survive extraction; only heads, hashes and immutable manifest state remain.
pub struct ActivationPreparation {
    body: GenesisBody,
    manifest: Manifest,
    peer: u64,
    positions: Vec<StorageCut>,
    initial_local: BTreeMap<String, u64>,
    remaining: BTreeMap<DocumentId, String>,
    resources: Vec<ResourceCut>,
    lifecycle: crate::service::collaboration::ActivationLifecycleBasis,
    /// Format 3: the Owner's binding reference, which the genesis pins.
    owner: Option<crate::profile_units::binding::BindingReference>,
}

pub struct SealedActivation {
    pub(crate) commit: ActivationCommit,
    pub(crate) lifecycle: crate::service::collaboration::ActivationLifecycleBasis,
}
impl SealedActivation {
    pub fn workspace(&self) -> crate::WorkspaceId {
        self.commit.receipt.genesis.body.basis.workspace
    }
}
impl ActivationStart {
    /// History replay/strict manifest validation occurs outside Store/fences.
    pub fn decode(self) -> Result<ActivationPreparation> {
        let (position, doc) = self.manifest.decode()?;
        if position.kind != crate::DocumentKind::Manifest {
            return Err(invalid());
        }
        let manifest = Manifest::from_activation_doc(doc)?;
        if manifest.workspace_id() != Some(self.basis.workspace) {
            return Err(invalid());
        }
        let appearance = Appearance {
            name: manifest.name().ok_or_else(invalid)?,
            icon: manifest.icon(),
            color: manifest.color(),
        };
        appearance.validate()?;
        let mut remaining = BTreeMap::new();
        for entry in manifest.entries() {
            // File-note references have the established application kind even
            // if their own manifest row is absent. Conflicting bindings refuse.
            for (id, kind) in std::iter::once((entry.id, entry.kind.as_str()))
                .chain(entry.note.map(|id| (id, "note")))
            {
                if id == position.resource || id == self.governance {
                    return Err(invalid());
                }
                if remaining
                    .insert(id, kind.to_owned())
                    .is_some_and(|known| known != kind)
                {
                    return Err(invalid());
                }
            }
        }
        let body = GenesisBody {
            basis: self.basis,
            request_id: self.request,
            manifest: position.resource,
            governance: self.governance,
            manifest_version: position.version.bytes()?,
            appearance,
            initial_attachments: None,
            invitations: None,
        };
        Ok(ActivationPreparation {
            body,
            manifest,
            peer: self.peer,
            positions: vec![position],
            initial_local: BTreeMap::new(),
            remaining,
            resources: vec![],
            lifecycle: self.lifecycle,
            owner: None,
        })
    }
}
impl ActivationPreparation {
    pub fn basis(&self) -> &ActivationBasis {
        &self.body.basis
    }
    pub fn next_resource(&self) -> Option<DocumentId> {
        self.remaining.first_key_value().map(|(id, _)| *id)
    }
    /// Trusted application composition consumes one immutable source. Hashes
    /// cannot be supplied by a wire request or an ordinary content reference.
    pub fn extract(
        &mut self,
        captured: CapturedDocument,
        extractor: &dyn ReferenceExtractor,
    ) -> Result<()> {
        let (position, doc) = captured.decode()?;
        if position.kind != crate::DocumentKind::Document
            || !self.remaining.contains_key(&position.resource)
        {
            return Err(invalid());
        }
        let kind = self.remaining.get(&position.resource).ok_or_else(invalid)?;
        let mut hashes = extractor.extract(kind, doc)?;
        for hash in &hashes {
            canonical_hash(hash)?;
        }
        hashes.sort_unstable();
        hashes.dedup();
        self.remaining.remove(&position.resource);
        self.resources.push(ResourceCut {
            resource: position.resource,
            version: position.version.clone(),
            hashes,
        });
        self.positions.push(position);
        Ok(())
    }
    /// Exact hashes extracted from this private activation cut.
    pub fn initial_hashes(&self) -> Result<Vec<BlobHash>> {
        if self.next_resource().is_some() {
            return Err(Error::bare(Code::VersionUnavailable));
        }
        self.resources
            .iter()
            .flat_map(|item| &item.hashes)
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .map(|hash| canonical_hash(hash))
            .collect()
    }

    /// Verify association candidates by reading and hashing complete objects.
    /// The daemon runs this on a blocking worker outside the Store.
    pub fn verify_initial_sources(
        &mut self,
        sources: InitialAttachmentSources,
        objects: &dyn ObjectReader,
    ) -> Result<()> {
        if sources.basis != self.body.basis {
            return Err(invalid());
        }
        for (hash, size) in sources.associated {
            if verify_complete(objects, &hash, size).unwrap_or(false) {
                self.initial_local.insert(hash.as_str().to_owned(), size);
            }
        }
        Ok(())
    }

    fn cut(&self) -> Result<InitialCut> {
        if !self.remaining.is_empty() {
            return Err(Error::bare(Code::VersionUnavailable));
        }
        let mut resources = self.resources.clone();
        resources.sort_by_key(|item| item.resource);
        Ok(InitialCut {
            basis: self.body.basis.clone(),
            request_id: self.body.request_id,
            manifest: self.body.manifest,
            governance: self.body.governance,
            manifest_version: SemanticVersion::from_bytes(&self.body.manifest_version)?,
            resources,
        })
    }
    /// Select the fresh invitation-capable genesis (governance format 3) for
    /// this newly activated resource. An existing unit can never acquire it.
    ///
    /// `owner` is the activating actor's binding reference: the genesis pins
    /// its evidence id (the actor's `binding`) and the unit carries its bytes,
    /// so every member's device can verify the Owner's signatures from the
    /// unit. It must be exactly that actor's binding and a zero-edge origin
    /// ([`check_actor_reference`]).
    pub fn enable_invitations(
        &mut self,
        owner: crate::profile_units::binding::BindingReference,
    ) -> Result<()> {
        check_actor_reference(&owner, &self.body.basis.actor)?;
        self.body.invitations = Some(InvitationRules::V1);
        self.owner = Some(owner);
        Ok(())
    }
    pub fn signing_body(&self) -> Result<GenesisBody> {
        let mut body = self.body.clone();
        body.initial_attachments = Some(self.cut()?.commitment()?);
        Ok(body)
    }
    /// Stage signed authority units before taking Store/current-authority locks.
    /// The final repository step only checks captured metadata and writes bytes.
    pub fn stage(
        self,
        genesis: SignedGenesis,
        authority: &dyn Authority,
        at: Timestamp,
    ) -> Result<SealedActivation> {
        if genesis.body != self.signing_body()? {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let cut = self.cut()?;
        let canonical = cut.canonical()?;
        let commitment = cut.commitment()?;
        let governance = match &self.owner {
            Some(owner) => Governance::create_pinned(&genesis, owner, self.peer)?,
            None => Governance::create(&genesis, self.peer, authority)?,
        };
        let receipt = ActivationReceipt {
            genesis_id: genesis.id()?,
            genesis,
        };
        self.manifest.set_peer_id(self.peer)?;
        self.manifest
            .stamp_shared(receipt.genesis.body.governance, receipt.genesis_id)?;
        let descriptors = descriptors_for(&self.manifest, &receipt)?;
        let manifest_update = batch(
            receipt.genesis.body.manifest,
            self.manifest.export_snapshot()?,
            self.manifest.version().encode(),
            self.manifest.frontiers().encode(),
            at,
        );
        let governance_update = batch(
            receipt.genesis.body.governance,
            governance.snapshot()?,
            governance.version().encode(),
            governance.frontiers(),
            at,
        );
        Ok(SealedActivation {
            commit: ActivationCommit {
                receipt,
                descriptors,
                manifest_update,
                governance_update,
                sealed: Some(SealedCommit {
                    cut,
                    positions: self.positions,
                    canonical,
                    commitment,
                    initial_local: self.initial_local,
                }),
            },
            lifecycle: self.lifecycle,
        })
    }
}
fn batch(
    document: DocumentId,
    bytes: Vec<u8>,
    version_vector: Vec<u8>,
    frontiers: Vec<u8>,
    at: Timestamp,
) -> crate::ports::UpdateBatch {
    crate::ports::UpdateBatch {
        document,
        updates: vec![bytes],
        version_vector,
        frontiers,
        received_at: at,
        origins: vec![crate::ports::UpdateOrigin::Store],
    }
}

/// A private association checked under the original activation basis. Only
/// Store construction may hand candidate sizes to the byte-verification job.
pub struct InitialAttachmentSources {
    pub(crate) basis: ActivationBasis,
    pub(crate) associated: Vec<(BlobHash, u64)>,
}

fn verify_complete(objects: &dyn ObjectReader, hash: &BlobHash, size: u64) -> Result<bool> {
    if size > crate::ports::BLOB_UPLOAD_BODY_LIMIT || !objects.has(hash)? {
        return Ok(false);
    }
    let mut hasher = blake3::Hasher::new();
    let mut offset = 0;
    while offset < size {
        let length = (size - offset).min(MAX_RANGE as u64) as usize;
        let bytes = objects.read_range(hash, offset, length)?;
        if bytes.len() != length {
            return Ok(false);
        }
        hasher.update(&bytes);
        offset += bytes.len() as u64;
    }
    Ok(objects.read_range(hash, offset, 1)?.is_empty()
        && hasher.finalize().to_hex().as_str() == hash.digest())
}

#[cfg(test)]
mod tests;
