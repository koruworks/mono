// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::collaboration::*;
use crate::{Manifest, Timestamp};
use std::collections::BTreeSet;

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
    remaining: BTreeSet<DocumentId>,
    resources: Vec<ResourceCut>,
    lifecycle: crate::service::collaboration::ActivationLifecycleBasis,
}

pub struct SealedActivation {
    pub(crate) commit: ActivationCommit,
    pub(crate) lifecycle: crate::service::collaboration::ActivationLifecycleBasis,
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
        let mut remaining = BTreeSet::new();
        for entry in manifest.entries() {
            for id in std::iter::once(entry.id).chain(entry.note) {
                if id == position.resource || id == self.governance {
                    return Err(invalid());
                }
                remaining.insert(id);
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
        };
        Ok(ActivationPreparation {
            body,
            manifest,
            peer: self.peer,
            positions: vec![position],
            remaining,
            resources: vec![],
            lifecycle: self.lifecycle,
        })
    }
}
impl ActivationPreparation {
    pub fn basis(&self) -> &ActivationBasis {
        &self.body.basis
    }
    pub fn next_resource(&self) -> Option<DocumentId> {
        self.remaining.first().copied()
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
            || !self.remaining.contains(&position.resource)
        {
            return Err(invalid());
        }
        let mut hashes = extractor.extract(doc)?;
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
        let governance = Governance::create(&genesis, self.peer, authority)?;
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
