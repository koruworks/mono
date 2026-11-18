// SPDX-License-Identifier: MPL-2.0

//! Initial, signed current-state attachment cut. No later grants, hydration or
//! foreign installation are enabled. The application owns reference extraction.
use crate::collaboration::{ActivationBasis, FactId, GenesisBody};
use crate::{Code, DocumentId, Error, Result};
use loro::{LoroDoc, VersionVector};
use serde::{Deserialize, Serialize};

mod activation;
pub use activation::{
    ActivationPreparation, ActivationStart, InitialAttachmentSources, SealedActivation,
    reading_bindings,
};
mod local;
mod read;
mod receive;
pub use local::{PreparedLocalBlobPublication, PreparedLocalBlobRead};
pub(crate) use read::{AttachmentReferenceCache, ReferenceInput};
pub use read::{
    BlobCheck, BlobRequest, BlobValue, ObjectReader, PreparedBlobPublication, PreparedBlobRead,
};
pub use receive::{AttachmentReceive, CheckedAttachmentInterest, PreparedAttachmentReceive, ReceivedAttachment};

/// One canonical semantic VV. Zero entries are omitted; peers strictly ascend.
/// Loro's encoded HashMap bytes are not a canonical signing representation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SemanticVersion(Vec<(u64, i32)>);

impl SemanticVersion {
    pub fn of(version: &VersionVector) -> Self {
        let mut entries: Vec<_> = version
            .iter()
            .filter(|(_, counter)| **counter != 0)
            .map(|(peer, counter)| (*peer, *counter))
            .collect();
        entries.sort_unstable();
        Self(entries)
    }
    pub fn version(&self) -> Result<VersionVector> {
        if self.0.iter().any(|(_, counter)| *counter <= 0)
            || self.0.windows(2).any(|pair| pair[0].0 >= pair[1].0)
        {
            return Err(invalid());
        }
        Ok(VersionVector::from_iter(self.0.iter().copied()))
    }
    pub fn bytes(&self) -> Result<Vec<u8>> {
        self.version()?;
        serde_json::to_vec(self).map_err(|_| invalid())
    }
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let value: Self = serde_json::from_slice(bytes).map_err(|_| invalid())?;
        if value.bytes()? != bytes {
            return Err(invalid());
        }
        Ok(value)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum CutMode {
    #[serde(rename = "current_state_with_trash_v1")]
    CurrentStateWithTrashV1,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Commitment {
    pub mode: CutMode,
    pub digest: FactId,
    pub resources: u64,
    pub hashes: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceCut {
    pub resource: DocumentId,
    pub version: SemanticVersion,
    /// Full canonical spellings, strictly sorted and unique. Empty is explicit.
    pub hashes: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InitialCut {
    pub basis: ActivationBasis,
    pub request_id: [u8; 16],
    pub manifest: DocumentId,
    pub governance: DocumentId,
    pub manifest_version: SemanticVersion,
    pub resources: Vec<ResourceCut>,
}

impl InitialCut {
    /// Canonical original attachment proof. Current document snapshots cannot
    /// reconstruct this initial signed commitment after subsequent edits.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let body = bytes
            .strip_prefix(b"koru:workspace-attachment-cut:current-state-with-trash:v1\0")
            .ok_or_else(|| Error::bare(Code::CorruptState))?;
        let value: Self =
            serde_json::from_slice(body).map_err(|_| Error::bare(Code::CorruptState))?;
        if value.canonical()? != bytes {
            return Err(Error::bare(Code::CorruptState));
        }
        Ok(value)
    }
    pub fn canonical(&self) -> Result<Vec<u8>> {
        self.manifest_version.version()?;
        if self.manifest == self.governance
            || self
                .resources
                .windows(2)
                .any(|pair| pair[0].resource >= pair[1].resource)
        {
            return Err(invalid());
        }
        for item in &self.resources {
            item.version.version()?;
            if item.resource == self.manifest
                || item.resource == self.governance
                || item.hashes.windows(2).any(|pair| pair[0] >= pair[1])
            {
                return Err(invalid());
            }
            for hash in &item.hashes {
                canonical_hash(hash)?;
            }
        }
        crate::collaboration::canonical(
            b"koru:workspace-attachment-cut:current-state-with-trash:v1\0",
            self,
        )
    }
    pub fn commitment(&self) -> Result<Commitment> {
        let bytes = self.canonical()?;
        let hashes = self
            .resources
            .iter()
            .try_fold(0u64, |total, item| {
                total.checked_add(item.hashes.len().try_into().ok()?)
            })
            .ok_or_else(invalid)?;
        Ok(Commitment {
            mode: CutMode::CurrentStateWithTrashV1,
            digest: FactId(*blake3::hash(&bytes).as_bytes()),
            resources: self.resources.len().try_into().map_err(|_| invalid())?,
            hashes,
        })
    }
    pub fn matches(&self, body: &GenesisBody) -> Result<bool> {
        Ok(self.basis == body.basis
            && self.request_id == body.request_id
            && self.manifest == body.manifest
            && self.governance == body.governance
            && self.manifest_version.bytes()? == body.manifest_version
            && body.initial_attachments.as_ref() == Some(&self.commitment()?))
    }
}

/// Trusted application adapter, never supplied as a wire hash list. Ownership
/// transfers the immutable document so extraction needs no export/import copy.
pub const READING_KIND: &str = "koru-reading";

/// The host validates reading content; Store core knows only its resource
/// identity, parent, and opaque fresh CRDT seed.
pub trait ReadingSanitizer: Send + Sync {
    fn fresh_reading(
        &self,
        parent: LoroDoc,
        current_hashes: &[String],
        private: LoroDoc,
        seed_peer: u64,
    ) -> Result<LoroDoc>;
}

pub trait ReferenceExtractor: Send + Sync {
    /// The kind comes from the captured authoritative manifest, including its
    /// exact version in the final activation CAS. It is never a wire claim.
    fn extract(&self, kind: &str, document: loro::LoroDoc) -> Result<Vec<String>>;
}

/// Repository metadata CAS, not a portable authorization proof. Constructed
/// only by the trusted repository adapter, captured in one read transaction.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StorageCut {
    pub resource: DocumentId,
    pub kind: crate::DocumentKind,
    pub version: SemanticVersion,
    pub checkpoint: Option<(u64, String)>,
    pub journal_head: Option<u64>,
}

/// Owned durable input; reconstruction and audit happen after releasing Store.
pub struct CapturedDocument {
    cut: StorageCut,
    checkpoint: Option<crate::ports::Checkpoint>,
    updates: Vec<crate::ports::StoredUpdate>,
}

/// Validated complete initial cut supplied only by Store preparation. The
/// repository can inspect it but wire callers cannot construct proof tokens.
pub struct SealedCommit {
    pub(crate) cut: InitialCut,
    pub(crate) positions: Vec<StorageCut>,
    pub(crate) canonical: Vec<u8>,
    pub(crate) commitment: Commitment,
    pub(crate) initial_local: std::collections::BTreeMap<String, u64>,
    pub(crate) reading_seeds: Vec<ReadingSeed>,
}
/// Trusted activation data. The source is the private row whose captured cut
/// is compared during activation. Only the fresh batch is written.
pub struct ReadingSeed {
    pub(crate) source: DocumentId,
    pub(crate) version: SemanticVersion,
    pub(crate) batch: crate::ports::UpdateBatch,
}

impl ReadingSeed {
    pub fn source(&self) -> DocumentId {
        self.source
    }
    pub fn version(&self) -> &SemanticVersion {
        &self.version
    }
    pub fn batch(&self) -> &crate::ports::UpdateBatch {
        &self.batch
    }
}

impl SealedCommit {
    pub fn reading_seeds(&self) -> &[ReadingSeed] {
        &self.reading_seeds
    }

    pub fn initial_local_size(&self, hash: &str) -> Option<u64> {
        self.initial_local.get(hash).copied()
    }

    pub fn cut(&self) -> &InitialCut {
        &self.cut
    }
    pub fn positions(&self) -> &[StorageCut] {
        &self.positions
    }
    pub fn canonical(&self) -> &[u8] {
        &self.canonical
    }
    pub fn commitment(&self) -> &Commitment {
        &self.commitment
    }
}
impl CapturedDocument {
    pub fn position(&self) -> &StorageCut {
        &self.cut
    }

    /// Trusted repository construction only; no wire decoder or completeness flag.
    pub fn from_storage(
        cut: StorageCut,
        checkpoint: Option<crate::ports::Checkpoint>,
        updates: Vec<crate::ports::StoredUpdate>,
    ) -> Self {
        Self {
            cut,
            checkpoint,
            updates,
        }
    }
    pub fn decode(self) -> Result<(StorageCut, loro::LoroDoc)> {
        let doc = loro::LoroDoc::new();
        let mut ends =
            Vec::with_capacity(self.updates.len() + usize::from(self.checkpoint.is_some()));
        if let Some(checkpoint) = &self.checkpoint {
            if self.cut.checkpoint.as_ref() != Some(&(checkpoint.seq, checkpoint.checksum.clone()))
                || crate::lifecycle::checksum(&checkpoint.snapshot) != checkpoint.checksum
            {
                return Err(Error::bare(Code::CorruptState));
            }
            let meta = loro::LoroDoc::decode_import_blob_meta(&checkpoint.snapshot, true)
                .map_err(|_| Error::bare(Code::CorruptState))?;
            ends.push(meta.partial_end_vv);
            doc.import(&checkpoint.snapshot)
                .map_err(|_| Error::bare(Code::CorruptState))?;
        } else if self.cut.checkpoint.is_some() {
            return Err(Error::bare(Code::CorruptState));
        }
        for update in self.updates {
            let meta = loro::LoroDoc::decode_import_blob_meta(&update.bytes, true)
                .map_err(|_| Error::bare(Code::CorruptState))?;
            ends.push(meta.partial_end_vv);
            doc.import(&update.bytes)
                .map_err(|_| Error::bare(Code::CorruptState))?;
        }
        let version = doc.oplog_vv();
        if doc.is_shallow()
            || self.cut.version.version()? != version
            || ends.iter().any(|end| !version.includes_vv(end))
        {
            return Err(Error::bare(Code::VersionUnavailable));
        }
        Ok((self.cut, doc))
    }
}

pub const MAX_RANGE: usize = 1024 * 1024;

/// Consume bounded scoped chunks, verifying the final fingerprint. A caller
/// streaming to disk publishes the staged file only after this returns.
pub fn stream_ranges(
    hash: &crate::BlobHash,
    limit: u64,
    mut range: impl FnMut(u64, usize) -> Result<Vec<u8>>,
    mut consume: impl FnMut(&[u8]) -> Result<()>,
) -> Result<u64> {
    let mut total = 0u64;
    let mut digest = blake3::Hasher::new();
    loop {
        let chunk = range(total, MAX_RANGE)?;
        if chunk.len() > MAX_RANGE {
            return Err(Error::bare(Code::CorruptState));
        }
        total = total
            .checked_add(chunk.len() as u64)
            .ok_or_else(|| Error::bare(Code::PayloadTooLarge))?;
        if total > limit {
            return Err(Error::bare(Code::PayloadTooLarge));
        }
        digest.update(&chunk);
        consume(&chunk)?;
        if chunk.len() < MAX_RANGE {
            break;
        }
    }
    if hash.algorithm() != "b3" || digest.finalize().to_hex().as_str() != hash.digest() {
        return Err(Error::new(
            Code::CorruptState,
            "scoped blob bytes do not match their address",
        ));
    }
    Ok(total)
}

/// Shared initial authority supports only the existing full BLAKE3 address.
/// The permissive private parser remains unchanged for legacy storage.
pub fn canonical_hash(value: &str) -> Result<crate::BlobHash> {
    let hash = crate::BlobHash::parse(value)?;
    if hash.algorithm() != "b3" || hash.digest().len() != 64 || hash.as_str() != value {
        return Err(invalid());
    }
    Ok(hash)
}

fn invalid() -> Error {
    Error::bare(Code::InvalidRequest)
}

#[cfg(test)]
mod tests;
