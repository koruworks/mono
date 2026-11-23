// SPDX-License-Identifier: MPL-2.0

//! Immutable bootstrap index and complete-resource integrity. These values are
//! never membership authority. The host separately verifies the fresh scoped
//! proof and fences every publication against current authority/resource state.
//!
//! Index entries carry semantic position/metadata digests, not a whole encoded
//! version vector or snapshot. Large resources and large replica histories do
//! not acquire an accidental one-frame metadata limit. A resource header binds
//! its materialized exact payload; only complete verified resources are reusable.
use crate::admission::Digest;
use crate::collaboration::{FactId, ResourceDescriptor, ResourceKind};
use crate::ids::{DocumentVersionId, HistoryEntryId};
use crate::shared_blobs::SemanticVersion;
use crate::{Code, DocumentId, Error, Result, WorkspaceId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

mod capture;
pub use capture::{CapturedCut, capture_repository_snapshot};
mod history;
pub use history::{
    check_history_clocks, decode_history_marker, decode_history_version, encode_history_version,
};
mod resource;
pub use resource::{PreparedResource, ResourceView, prepare_resource};
mod installation;
pub use installation::{StagedGovernance, VerifiedInstallation, verify_installation};
mod display;
pub use display::{CapturedAdoptionDisplay, PreparedAdoptionDisplay};
mod name;
pub(crate) mod snapshot;
pub use name::{PreparedNameCommit, check_name_candidate, prepare_name_body, prepare_name_commit};
pub(crate) use snapshot::{Admission, admit_received_updates};

/// Cheap selected-resource checks under the same writer reservation as frame
/// publication. Content VVs are intentionally absent: typing does not revoke
/// an already captured immutable cut. Governance/member/grant changes do.
pub enum ReadResource {
    Current(ResourceDescriptor),
    HistoryVersion {
        descriptor: ResourceDescriptor,
        version: DocumentVersionId,
    },
    HistoryMarker {
        descriptor: ResourceDescriptor,
        entry: HistoryEntryId,
    },
    Authority(FactId),
}

fn invalid() -> Error {
    Error::bare(Code::InvalidRequest)
}

/// The kinds of document a shared workspace runs: the shared table. A Join
/// audits the references of these kinds only. A document of any other kind
/// (a Run, a Schedule, a Social post, or a kind a newer build adds) is still
/// installed when a Join carries it, contributes no references, and is never
/// served to a local client of a shared workspace, so it stays inert on this
/// device. This build never writes one into a shared workspace itself.
///
/// Reading leaves are audited and replicated through their parent binding,
/// with no generic local listing or opening.
/// The Koru application literals live in `koru_core::explore`, which this
/// crate cannot name (ADR-80); the Store server pins them equal by a test.
pub const SHARED_KINDS: [&str; 7] = [
    "koru-system",
    "page",
    "file",
    "note",
    "canvas",
    "task-list",
    crate::shared_blobs::READING_KIND,
];

/// Whether `kind` is in the shared table ([`SHARED_KINDS`]).
pub fn is_shared_kind(kind: &str) -> bool {
    SHARED_KINDS.contains(&kind)
}

/// Shared readings have a parent-scoped consumer, not a generic document
/// room or listing. Other locally supported kinds use the ordinary routes.
pub fn is_locally_visible_shared_kind(kind: &str) -> bool {
    is_shared_kind(kind) && kind != crate::shared_blobs::READING_KIND
}

/// Current node-document resources whose content can bear canonical tasks.
pub fn is_shared_task_content_kind(kind: &str) -> bool {
    is_locally_visible_shared_kind(kind) && kind != "koru-system"
}

/// A Join's audit of one content document: the application auditor for a
/// kind in the shared table, nothing for any other kind. A kind this build
/// does not know is skipped, never refused: refusing it would make one
/// document a newer build (or a hostile member) listed stop every Join.
fn join_references(
    extractor: &dyn crate::shared_blobs::ReferenceExtractor,
    kind: Option<&str>,
    doc: loro::LoroDoc,
) -> Result<Vec<String>> {
    let kind = kind.ok_or_else(invalid)?;
    if !is_shared_kind(kind) {
        return Ok(Vec::new());
    }
    extractor.extract(kind, doc)
}

/// Distinct namespaces prevent a history UUID becoming a current document
/// identity.
///
/// **There is no identity for a blob.** The Join carries the signed list of
/// pictures and files sealed at sharing ([`Identity::BlobAuthority`]) and no
/// bytes, for pictures and files alike (Q68, phase 2): a joiner holds a
/// sealed fingerprint whose bytes it lacks as a placeholder. An index that
/// names a blob (an older build's, or a sender trying to push bytes through
/// the Join) does not parse, so it is refused before anything is staged.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Identity {
    Current {
        document: DocumentId,
    },
    HistoryVersion {
        document: DocumentId,
        version: DocumentVersionId,
    },
    HistoryMarker {
        document: DocumentId,
        entry: HistoryEntryId,
    },
    BlobAuthority,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub identity: Identity,
    /// Current descriptor for the owning eligible resource, including history
    /// entries. Blob objects/initial signed blob-cut proof have no descriptor.
    pub descriptor: Option<ResourceDescriptor>,
    /// Application kind only for Content. The application auditor, not a wire
    /// kind string, decides whether its actual retained contents are permitted.
    pub application_kind: Option<String>,
    /// Canonical semantic VV digest for current/history snapshots, canonical
    /// marker metadata digest for history markers, and the signed initial
    /// blob-cut commitment for BlobAuthority.
    pub position: Digest,
}
impl Entry {
    pub fn validate(&self, workspace: WorkspaceId, genesis: FactId) -> Result<()> {
        if self.position.0 == [0; 32] {
            return Err(invalid());
        }
        match &self.identity {
            Identity::Current { document }
            | Identity::HistoryVersion { document, .. }
            | Identity::HistoryMarker { document, .. } => {
                let descriptor = self.descriptor.as_ref().ok_or_else(invalid)?;
                if descriptor.workspace != workspace
                    || descriptor.genesis != genesis
                    || descriptor.resource != *document
                {
                    return Err(invalid());
                }
                let format = match descriptor.kind {
                    ResourceKind::Content => 1,
                    ResourceKind::Manifest => crate::collaboration::SHARED_MANIFEST_FORMAT,
                    ResourceKind::Governance => crate::collaboration::INVITATION_GOVERNANCE_FORMAT,
                };
                if descriptor.format != format {
                    return Err(Error::bare(Code::SharedWorkspaceUnsupported));
                }
                match (&self.application_kind, descriptor.kind) {
                    (Some(kind), ResourceKind::Content)
                        if !kind.is_empty() && kind.len() <= 128 => {}
                    (None, ResourceKind::Manifest | ResourceKind::Governance) => {}
                    _ => return Err(invalid()),
                }
            }
            Identity::BlobAuthority => {
                if self.descriptor.is_some() || self.application_kind.is_some() {
                    return Err(invalid());
                }
            }
        }
        Ok(())
    }
}

/// The semantic position of `version`: the generic Loro unit crate's
/// (`koru_loro_unit::position`), one implementation for every cut an index
/// entry names, over entries the signed format's canonical rule accepts.
pub fn semantic_position(version: &SemanticVersion) -> Result<Digest> {
    let position = koru_loro_unit::position::position_of_entries(version.entries());
    koru_auth_core::governance::check_semantic_version(version.entries())?;
    Ok(Digest(position))
}

fn current_entry(entry: &Entry, kind: ResourceKind) -> Result<()> {
    let descriptor = entry.descriptor.as_ref().ok_or_else(invalid)?;
    if !matches!(entry.identity,Identity::Current {document} if document==descriptor.resource)
        || descriptor.kind != kind
    {
        return Err(invalid());
    }
    Ok(())
}
fn at_position(doc: &loro::LoroDoc, entry: &Entry) -> Result<()> {
    if semantic_position(&SemanticVersion::of(&doc.oplog_vv()))? != entry.position {
        return Err(Error::bare(Code::VersionUnavailable));
    }
    Ok(())
}

/// One complete current resource ANOTHER DEVICE SENT, after its exact
/// stream/media digest was checked: rebuilt by the snapshot gate, at the
/// selected semantic cut. The returned export is what may be installed.
fn received_current(bytes: &[u8], entry: &Entry, kind: ResourceKind) -> Result<snapshot::Admitted> {
    current_entry(entry, kind)?;
    let admitted = snapshot::admit_received(bytes)?;
    at_position(&admitted.doc, entry)?;
    Ok(admitted)
}

/// One complete current resource whose bytes THIS STORE holds or rebuilt,
/// read for comparison only. No partial update, shallow state or
/// latest-position substitute can stand in for the selected semantic cut.
fn own_current(bytes: &[u8], entry: &Entry, kind: ResourceKind) -> Result<loro::LoroDoc> {
    current_entry(entry, kind)?;
    let doc = snapshot::read_own(bytes)?;
    at_position(&doc, entry)?;
    Ok(doc)
}

/// The snapshot gate for bytes another device sent, for a caller outside the
/// bootstrap (the Join's admission decodes the sharer's governance unit):
/// returns Loro's own rebuild of the same changes, safe to decode, or a
/// `CrdtRejected` refusal. Never decode the input bytes themselves.
pub fn rebuild_received_snapshot(bytes: &[u8]) -> Result<Vec<u8>> {
    Ok(snapshot::admit_received(bytes)?.snapshot)
}

/// Bytes this Store holds, or a rebuild the gate produced; never bytes
/// another device sent.
pub fn verify_own_manifest_snapshot(
    bytes: &[u8],
    entry: &Entry,
    receipt: &crate::collaboration::ActivationReceipt,
) -> Result<crate::Manifest> {
    entry.validate(receipt.genesis.body.basis.workspace, receipt.genesis_id)?;
    if entry
        .descriptor
        .as_ref()
        .is_none_or(|descriptor| descriptor.resource != receipt.genesis.body.manifest)
    {
        return Err(invalid());
    }
    let manifest = crate::Manifest::from_bootstrap_doc(
        own_current(bytes, entry, ResourceKind::Manifest)?,
        receipt,
    )?;
    let body = &receipt.genesis.body;
    crate::shared_blobs::reading_bindings(&manifest, |parent| {
        crate::ids::shared_reading_document_id(&body.basis, body.request_id, parent)
    })?;
    Ok(manifest)
}

/// For a kind in the shared table the application auditor rejects unknown
/// retained roots; a kind outside it is skipped and returns nothing
/// ([`join_references`]). The references returned are what the document
/// names, never a grant: only the signed list sealed at sharing is, and a
/// Join carries no bytes for either. Bytes this Store holds, or a rebuild
/// the gate produced; never bytes another device sent.
pub fn verify_own_content_snapshot(
    bytes: &[u8],
    entry: &Entry,
    extractor: &dyn crate::shared_blobs::ReferenceExtractor,
) -> Result<Vec<String>> {
    let doc = own_current(bytes, entry, ResourceKind::Content)?;
    let mut hashes = join_references(extractor, entry.application_kind.as_deref(), doc)?;
    for hash in &hashes {
        crate::shared_blobs::canonical_hash(hash)?;
    }
    hashes.sort_unstable();
    hashes.dedup();
    Ok(hashes)
}

/// Bytes this Store holds, or a rebuild the gate produced; never bytes
/// another device sent.
pub fn verify_own_governance_snapshot(
    bytes: &[u8],
    entry: &Entry,
    receipt: &crate::collaboration::ActivationReceipt,
    authority: &dyn crate::collaboration::Authority,
) -> Result<crate::collaboration::Governance> {
    // Governance decodes its own bytes; the gate's checks run first.
    snapshot::read_own(bytes)?;
    let held = crate::collaboration::Governance::from_snapshot(bytes, receipt, authority)?;
    verify_governance_position(held, entry, receipt)
}
/// The entry names this workspace's governance resource, and the unit is
/// exactly the cut it names: the index checks here, the semantic-position
/// check the codec's (`koru_governance_codec::check_governance_position`).
fn verify_governance_position(
    held: crate::collaboration::Governance,
    entry: &Entry,
    receipt: &crate::collaboration::ActivationReceipt,
) -> Result<crate::collaboration::Governance> {
    entry.validate(receipt.genesis.body.basis.workspace, receipt.genesis_id)?;
    if entry
        .descriptor
        .as_ref()
        .is_none_or(|descriptor| descriptor.resource != receipt.genesis.body.governance)
    {
        return Err(invalid());
    }
    held.check_position(entry.position)?;
    Ok(held)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Index {
    pub workspace: WorkspaceId,
    pub genesis: FactId,
    pub manifest: DocumentId,
    pub governance: DocumentId,
    /// Sorted by typed identity, unique. Wire adapters send bounded pages;
    /// this has no workspace resource-count or whole-content byte cap.
    pub entries: Vec<Entry>,
}
impl Index {
    pub fn validate(&self) -> Result<()> {
        if self.genesis.0 == [0; 32]
            || self.manifest == self.governance
            || self
                .entries
                .windows(2)
                .any(|pair| pair[0].identity >= pair[1].identity)
        {
            return Err(invalid());
        }
        let mut current = BTreeMap::new();
        let mut manifest = false;
        let mut governance = false;
        let mut blob_authority = false;
        for entry in &self.entries {
            entry.validate(self.workspace, self.genesis)?;
            match &entry.identity {
                Identity::Current { document } => {
                    current.insert(*document, entry);
                    let descriptor = entry.descriptor.as_ref().ok_or_else(invalid)?;
                    match descriptor.kind {
                        ResourceKind::Manifest if *document == self.manifest => manifest = true,
                        ResourceKind::Governance if *document == self.governance => {
                            governance = true
                        }
                        ResourceKind::Content
                            if *document != self.manifest && *document != self.governance => {}
                        _ => return Err(invalid()),
                    }
                }
                Identity::BlobAuthority => blob_authority = true,
                _ => {}
            }
        }
        // Version and marker ids are each globally unique in a workspace, so
        // one id under two documents can only be a forged or merged index.
        let mut versions = std::collections::BTreeSet::new();
        let mut markers = std::collections::BTreeSet::new();
        for entry in &self.entries {
            let unique = match &entry.identity {
                Identity::HistoryVersion { version, .. } => versions.insert(*version),
                Identity::HistoryMarker { entry, .. } => markers.insert(*entry),
                _ => true,
            };
            if !unique {
                return Err(invalid());
            }
            if let Identity::HistoryVersion { document, .. }
            | Identity::HistoryMarker { document, .. } = &entry.identity
            {
                let owner = current.get(document).ok_or_else(invalid)?;
                if entry
                    .descriptor
                    .as_ref()
                    .is_none_or(|d| d.kind != ResourceKind::Content)
                    || entry.descriptor != owner.descriptor
                    || entry.application_kind != owner.application_kind
                    || entry.application_kind.as_deref() == Some(crate::shared_blobs::READING_KIND)
                {
                    return Err(invalid());
                }
            }
        }
        if !manifest || !governance || !blob_authority {
            return Err(invalid());
        }
        Ok(())
    }
    pub fn digest(&self) -> Result<Digest> {
        let bytes = self.canonical()?;
        Ok(Digest(*blake3::hash(&bytes).as_bytes()))
    }
    pub fn canonical(&self) -> Result<Vec<u8>> {
        self.validate()?;
        crate::collaboration::canonical(b"koru:workspace-bootstrap-index:v1\0", self)
    }
    pub fn decode(bytes: &[u8]) -> Result<VerifiedIndex> {
        let body = bytes
            .strip_prefix(b"koru:workspace-bootstrap-index:v1\0")
            .ok_or_else(invalid)?;
        let index: Self = serde_json::from_slice(body).map_err(|_| invalid())?;
        if index.canonical()? != bytes {
            return Err(invalid());
        }
        index.verify()
    }
    pub fn verify(self) -> Result<VerifiedIndex> {
        let digest = self.digest()?;
        Ok(VerifiedIndex {
            index: self,
            digest,
        })
    }
}

/// Structural validation/cache only, not current membership/read permission.
/// Private fields keep each header/frame check O(1) against this immutable cut.
pub struct VerifiedIndex {
    index: Index,
    digest: Digest,
}
impl VerifiedIndex {
    pub fn index(&self) -> &Index {
        &self.index
    }
    pub fn digest(&self) -> Digest {
        self.digest
    }
}

/// The exact materialized bytes may be produced at captured frontiers after
/// later typing. Snapshot decoding still checks its semantic position against
/// the index. This header never permits changing that captured position.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceHeader {
    pub cut: Digest,
    pub ordinal: u64,
    pub length: u64,
    pub digest: Digest,
}
impl ResourceHeader {
    pub fn check(&self, index: &VerifiedIndex) -> Result<()> {
        if self.cut != index.digest || self.digest.0 == [0; 32] {
            return Err(invalid());
        }
        let ordinal: usize = self.ordinal.try_into().map_err(|_| invalid())?;
        index.index.entries.get(ordinal).ok_or_else(invalid)?;
        if self.length == 0 {
            return Err(invalid());
        }
        Ok(())
    }
}

/// A streaming integrity check, with no allocation proportional to content.
/// The sink is owned temporary storage. Receiving bytes is not a publication.
pub struct Receiving {
    header: ResourceHeader,
    received: u64,
    hasher: blake3::Hasher,
    failed: bool,
}
/// Integrity only: the resource-kind/causality/grant verifier must additionally
/// validate its owned bytes before durably recording reusable progress.
pub struct CompleteResource {
    header: ResourceHeader,
}
impl CompleteResource {
    pub fn header(&self) -> &ResourceHeader {
        &self.header
    }
}
impl Receiving {
    pub fn start(index: &VerifiedIndex, header: ResourceHeader) -> Result<Self> {
        header.check(index)?;
        Ok(Self {
            header,
            received: 0,
            hasher: blake3::Hasher::new(),
            failed: false,
        })
    }
    /// All identity/range checks happen before the sink runs. A failed sink
    /// advances no progress and cannot produce CompleteResource.
    pub fn chunk(
        &mut self,
        cut: Digest,
        ordinal: u64,
        offset: u64,
        bytes: &[u8],
        max_chunk: usize,
        sink: impl FnOnce(&[u8]) -> Result<()>,
    ) -> Result<()> {
        if self.failed
            || cut != self.header.cut
            || ordinal != self.header.ordinal
            || offset != self.received
            || bytes.is_empty()
            || bytes.len() > max_chunk
        {
            return Err(invalid());
        }
        let end = offset
            .checked_add(bytes.len().try_into().map_err(|_| invalid())?)
            .ok_or_else(invalid)?;
        if end > self.header.length {
            return Err(invalid());
        }
        if let Err(error) = sink(bytes) {
            self.failed = true;
            return Err(error);
        }
        self.hasher.update(bytes);
        self.received = end;
        Ok(())
    }
    pub fn finish(self) -> Result<CompleteResource> {
        if self.failed
            || self.received != self.header.length
            || self.hasher.finalize().as_bytes() != &self.header.digest.0
        {
            return Err(Error::bare(Code::CorruptState));
        }
        Ok(CompleteResource {
            header: self.header,
        })
    }
}

#[cfg(test)]
mod tests;
