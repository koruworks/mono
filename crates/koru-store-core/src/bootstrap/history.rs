// SPDX-License-Identifier: MPL-2.0

//! Original immutable history rows inside a resource payload. The index still
//! binds the semantic VV; the resource header binds these exact metadata/media
//! bytes. No identifier, capture time, or clock is regenerated on receipt.
//! The snapshot is the one exception: like every bootstrap snapshot it passes
//! the rebuild gate (snapshot.rs), and the joiner stores Loro's own export of
//! the same changes, with the checksum of those bytes. Its clocks, which the
//! gate requires to be exactly the sender's, are stored as sent.
//!
//! Before this history becomes readable in a shared workspace it must be shown
//! as attested by its sender, and shared history needs a way to be pruned: a
//! sender who is a member can install, as history, content that can never be
//! removed and that every later joiner inherits.
use super::*;
use crate::Timestamp;
use crate::ports::{DocumentVersion, HistoryEntry, HistoryReason};

const DOMAIN: &[u8] = b"koru:bootstrap-history-version:v1\0";
const MARKER_DOMAIN: &[u8] = b"koru:bootstrap-history-marker:v1\0";

pub fn decode_history_marker(bytes: &[u8]) -> Result<HistoryEntry> {
    let body = bytes.strip_prefix(MARKER_DOMAIN).ok_or_else(invalid)?;
    let (id, document, version, reason, recorded_at, label, message, boundary, pinned): (
        HistoryEntryId,
        DocumentId,
        DocumentVersionId,
        String,
        i64,
        Option<String>,
        Option<String>,
        Option<String>,
        bool,
    ) = serde_json::from_slice(body).map_err(|_| invalid())?;
    let entry = HistoryEntry {
        id,
        document,
        version,
        reason: HistoryReason::parse(&reason).ok_or_else(invalid)?,
        recorded_at: Timestamp::from_millis(recorded_at),
        label,
        message,
        boundary,
        pinned,
    };
    if super::capture::marker_bytes(&entry)? != bytes {
        return Err(invalid());
    }
    Ok(entry)
}

pub(super) fn verify_history_version(
    bytes: &[u8],
    entry: &Entry,
    extractor: &dyn crate::shared_blobs::ReferenceExtractor,
) -> Result<DocumentVersion> {
    let mut version = decode_history_version_fields(bytes)?;
    // What is installed is the rebuilt export, never the sender's snapshot.
    version.snapshot = validate_received_version(&version, entry, extractor)?;
    version.checksum = crate::lifecycle::checksum(&version.snapshot);
    Ok(version)
}

/// A saved version ANOTHER DEVICE SENT: its snapshot is rebuilt by the gate
/// and the rebuilt export returned, the only bytes that may be installed.
pub(super) fn validate_received_version(
    version: &DocumentVersion,
    entry: &Entry,
    extractor: &dyn crate::shared_blobs::ReferenceExtractor,
) -> Result<Vec<u8>> {
    version_entry(version, entry)?;
    let super::snapshot::Admitted { doc, snapshot } = received_clocks(version)?;
    position_and_audit(doc, entry, extractor)?;
    Ok(snapshot)
}

/// A saved version whose row THIS STORE holds (its stage, or its own rows,
/// which may include rows an earlier bundle import wrote): read only.
pub(super) fn validate_own_version(
    version: &DocumentVersion,
    entry: &Entry,
    extractor: &dyn crate::shared_blobs::ReferenceExtractor,
) -> Result<()> {
    version_entry(version, entry)?;
    position_and_audit(own_clocks(version)?, entry, extractor)
}

fn version_entry(version: &DocumentVersion, entry: &Entry) -> Result<()> {
    if entry.identity
        != (Identity::HistoryVersion {
            document: version.document,
            version: version.id,
        })
        || entry
            .descriptor
            .as_ref()
            .is_none_or(|d| d.resource != version.document || d.kind != ResourceKind::Content)
    {
        return Err(invalid());
    }
    Ok(())
}

fn position_and_audit(
    doc: loro::LoroDoc,
    entry: &Entry,
    extractor: &dyn crate::shared_blobs::ReferenceExtractor,
) -> Result<()> {
    if semantic_position(&SemanticVersion::of(&doc.oplog_vv()))? != entry.position {
        return Err(invalid());
    }
    // Historical references are audited application data, never new blob grants.
    // This is the strict attachment audit, run on EVERY saved version (receive,
    // seal, and the sender's capture). An old snapshot it rejects makes the
    // whole workspace impossible to join: the sender's capture fails with the
    // audit's error, so each Join stops at the bootstrap and the owner sees no
    // message naming the version. The owner cannot repair it: history is
    // immutable, trashed documents are carried, and a shared workspace refuses
    // dropping a document. Review W9 could not build such a document. A kind
    // outside the shared table is not audited (`join_references`).
    for hash in super::join_references(extractor, entry.application_kind.as_deref(), doc)? {
        crate::shared_blobs::canonical_hash(&hash)?;
    }
    Ok(())
}

pub(super) fn verify_history_marker(bytes: &[u8], entry: &Entry) -> Result<HistoryEntry> {
    let marker = decode_history_marker(bytes)?;
    if entry.identity
        != (Identity::HistoryMarker {
            document: marker.document,
            entry: marker.id,
        })
        || entry.position.0 != *blake3::hash(bytes).as_bytes()
        || entry
            .descriptor
            .as_ref()
            .is_none_or(|d| d.resource != marker.document || d.kind != ResourceKind::Content)
    {
        return Err(invalid());
    }
    // Every Store write derives `pinned` from the reason (capture_history), and
    // nothing updates it afterwards: any other pairing is not history.
    if marker.pinned != marker.reason.pinned() {
        return Err(sender(PINNED));
    }
    Ok(marker)
}

/// Developer details of each history refusal, so a test asserts the reason it
/// claims rather than only a code several rules share.
pub(crate) const PINNED: &str = "a marker's pinned flag is not what its reason implies";
pub(crate) const UNINDEXED_VERSION: &str = "a marker names a version the index does not carry";
pub(crate) const UNNAMED_VERSION: &str = "a saved version no marker names";
pub(crate) const CAPTURE_TIME: &str =
    "a saved version's capture time is not the recorded time of a marker naming it";
pub(crate) const CLOCK_SPELLING: &str = "a saved version's clock is not Loro's own spelling";
pub(crate) const CLOCK_MISMATCH: &str =
    "a saved version's clock is not exactly its snapshot's clock";

/// A marker is only accepted when the version it names is in the same index
/// under the same document. Receive and seal share this one rule. The index's
/// entries are sorted by identity and unique (Index::validate), so this is a
/// binary search: a linear scan per marker was quadratic in history size.
pub(super) fn verify_indexed_marker(
    bytes: &[u8],
    entry: &Entry,
    index: &Index,
) -> Result<HistoryEntry> {
    let marker = verify_history_marker(bytes, entry)?;
    let named = Identity::HistoryVersion {
        document: marker.document,
        version: marker.version,
    };
    if index
        .entries
        .binary_search_by(|entry| entry.identity.cmp(&named))
        .is_err()
    {
        return Err(sender(UNINDEXED_VERSION));
    }
    Ok(marker)
}

/// Seal rule over the installed rows: every indexed version is named by at
/// least one installed marker, and its `captured_at` is the `recorded_at` of
/// one of them. `capture_history` inserts each new version in the same
/// transaction as a marker with `recorded_at == captured_at`; markers are never
/// deleted (only cascaded with their document, together with its versions),
/// versions are `ON DELETE RESTRICT`, and bundle import goes through
/// `capture_history`. So every honest row satisfies both.
pub(super) fn check_version_references(
    index: &Index,
    captured: &BTreeMap<(DocumentId, DocumentVersionId), Timestamp>,
    named: &BTreeMap<(DocumentId, DocumentVersionId), std::collections::BTreeSet<Timestamp>>,
) -> Result<()> {
    for entry in &index.entries {
        let Identity::HistoryVersion { document, version } = entry.identity else {
            continue;
        };
        let key = (document, version);
        let Some(times) = named.get(&key) else {
            return Err(sender(UNNAMED_VERSION));
        };
        if !captured.get(&key).is_some_and(|at| times.contains(at)) {
            return Err(sender(CAPTURE_TIME));
        }
    }
    Ok(())
}

/// Both clocks of a saved version must be in the canonical spelling Loro
/// writes, before Loro decodes or compares them. Every honest row was written
/// by `encode`, so honest rows always pass. The frontier is additionally
/// required to survive Loro's own `decode → encode` unchanged: a frontier that
/// lists one id twice decodes to a one-entry map whose `==` against the
/// snapshot's own frontier panics (`unreachable!()` in `Frontiers::eq`).
pub fn check_history_clocks(version_vector: &[u8], frontiers: &[u8]) -> Result<()> {
    use crate::collaborator_live::version::preflight_canonical_clock;
    let spelling = |_| sender(CLOCK_SPELLING);
    preflight_canonical_clock(version_vector, false).map_err(spelling)?;
    preflight_canonical_clock(frontiers, true).map_err(spelling)?;
    let decoded = loro::Frontiers::decode(frontiers).map_err(|_| invalid())?;
    if decoded.encode() != frontiers {
        return Err(sender(CLOCK_SPELLING));
    }
    Ok(())
}

/// The version's own clocks must be exactly the snapshot's: the same peers
/// with the same counters (no zero-counter padding), and the frontier compared
/// as canonical bytes. A frontier Loro decoded from a snapshot is never
/// compared with `Frontiers` equality, which panics on a non-normal shape.
fn clock_bytes(version: &DocumentVersion) -> Result<loro::VersionVector> {
    check_history_clocks(&version.version_vector, &version.frontiers)?;
    if crate::lifecycle::checksum(&version.snapshot) != version.checksum {
        return Err(invalid());
    }
    loro::VersionVector::decode(&version.version_vector).map_err(|_| invalid())
}
fn same_clocks(
    doc: &loro::LoroDoc,
    version: &DocumentVersion,
    vv: &loro::VersionVector,
) -> Result<()> {
    if !super::snapshot::same_entries(&doc.oplog_vv(), vv)
        || doc.oplog_frontiers().encode() != version.frontiers
    {
        return Err(sender(CLOCK_MISMATCH));
    }
    Ok(())
}
fn received_clocks(version: &DocumentVersion) -> Result<super::snapshot::Admitted> {
    let vv = clock_bytes(version)?;
    let admitted = super::snapshot::admit_received(&version.snapshot)?;
    same_clocks(&admitted.doc, version, &vv)?;
    Ok(admitted)
}
fn own_clocks(version: &DocumentVersion) -> Result<loro::LoroDoc> {
    let vv = clock_bytes(version)?;
    let doc = super::snapshot::read_own(&version.snapshot)?;
    same_clocks(&doc, version, &vv)?;
    Ok(doc)
}

/// A rule judged on what the sender sent: `CrdtRejected`, which a Join
/// reports as the sharer's data being unusable rather than this device.
fn sender(detail: &'static str) -> Error {
    Error::new(Code::CrdtRejected, detail)
}

pub fn encode_history_version(version: &DocumentVersion) -> Result<Vec<u8>> {
    // The sender's own rows (possibly from an earlier bundle import): the
    // own-bytes gate keeps a malformed row from panicking this transfer; the
    // receiver rebuilds whatever is sent.
    own_clocks(version)?;
    let vv_len = u32::try_from(version.version_vector.len()).map_err(|_| invalid())?;
    let frontier_len = u32::try_from(version.frontiers.len()).map_err(|_| invalid())?;
    let snapshot_len = u64::try_from(version.snapshot.len()).map_err(|_| invalid())?;
    let capacity = DOMAIN
        .len()
        .checked_add(16 + 16 + 8 + 32 + 4 + 4 + 8)
        .and_then(|n| n.checked_add(version.version_vector.len()))
        .and_then(|n| n.checked_add(version.frontiers.len()))
        .and_then(|n| n.checked_add(version.snapshot.len()))
        .ok_or_else(invalid)?;
    let mut out = Vec::new();
    out.try_reserve_exact(capacity)
        .map_err(|_| Error::bare(Code::PayloadTooLarge))?;
    out.extend_from_slice(DOMAIN);
    out.extend_from_slice(version.document.as_uuid().as_bytes());
    out.extend_from_slice(version.id.as_uuid().as_bytes());
    out.extend_from_slice(&version.captured_at.millis().to_be_bytes());
    out.extend_from_slice(blake3::hash(&version.snapshot).as_bytes());
    out.extend_from_slice(&vv_len.to_be_bytes());
    out.extend_from_slice(&frontier_len.to_be_bytes());
    out.extend_from_slice(&snapshot_len.to_be_bytes());
    out.extend_from_slice(&version.version_vector);
    out.extend_from_slice(&version.frontiers);
    out.extend_from_slice(&version.snapshot);
    Ok(out)
}

pub fn decode_history_version(bytes: &[u8]) -> Result<DocumentVersion> {
    let version = decode_history_version_fields(bytes)?;
    received_clocks(&version)?;
    Ok(version)
}

fn decode_history_version_fields(bytes: &[u8]) -> Result<DocumentVersion> {
    // All lengths and the raw clock count hints are checked while borrowing
    // input, before allocating any row field or invoking the Loro decoders.
    let mut input = bytes.strip_prefix(DOMAIN).ok_or_else(invalid)?;
    fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
        let result = input.get(..n).ok_or_else(invalid)?;
        *input = input.get(n..).ok_or_else(invalid)?;
        Ok(result)
    }
    fn array<const N: usize>(input: &mut &[u8]) -> Result<[u8; N]> {
        take(input, N)?.try_into().map_err(|_| invalid())
    }
    let document = DocumentId::from_uuid(uuid::Uuid::from_bytes(array(&mut input)?));
    let id = DocumentVersionId::from_uuid(uuid::Uuid::from_bytes(array(&mut input)?));
    let captured_at = Timestamp::from_millis(i64::from_be_bytes(array(&mut input)?));
    let checksum: [u8; 32] = array(&mut input)?;
    let vv_len = usize::try_from(u32::from_be_bytes(array(&mut input)?)).map_err(|_| invalid())?;
    let frontier_len =
        usize::try_from(u32::from_be_bytes(array(&mut input)?)).map_err(|_| invalid())?;
    let snapshot_len =
        usize::try_from(u64::from_be_bytes(array(&mut input)?)).map_err(|_| invalid())?;
    let total = vv_len
        .checked_add(frontier_len)
        .and_then(|n| n.checked_add(snapshot_len))
        .ok_or_else(invalid)?;
    if input.len() != total {
        return Err(invalid());
    }
    let vv = take(&mut input, vv_len)?;
    let frontiers = take(&mut input, frontier_len)?;
    let snapshot = take(&mut input, snapshot_len)?;
    let spelling = |_| sender(CLOCK_SPELLING);
    crate::collaborator_live::version::preflight_raw_clock(vv).map_err(spelling)?;
    crate::collaborator_live::version::preflight_raw_clock(frontiers).map_err(spelling)?;
    if blake3::hash(snapshot).as_bytes() != &checksum {
        return Err(invalid());
    }
    let version = DocumentVersion {
        id,
        document,
        captured_at,
        version_vector: vv.to_vec(),
        frontiers: frontiers.to_vec(),
        snapshot: snapshot.to_vec(),
        checksum: blake3::Hash::from(checksum).to_hex().to_string(),
    };
    Ok(version)
}

#[cfg(test)]
mod tests;
