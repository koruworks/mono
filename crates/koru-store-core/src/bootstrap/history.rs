// SPDX-License-Identifier: MPL-2.0

//! Original immutable history rows inside a resource payload. The index still
//! binds the semantic VV; the resource header binds these exact metadata/media
//! bytes. No identifier, capture time, or clock is regenerated on receipt.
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
    let version = decode_history_version_fields(bytes)?;
    validate_history_version(&version, entry, extractor)?;
    Ok(version)
}

pub(super) fn validate_history_version(
    version: &DocumentVersion,
    entry: &Entry,
    extractor: &dyn crate::shared_blobs::ReferenceExtractor,
) -> Result<()> {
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
    let doc = clocks(version)?;
    if semantic_position(&SemanticVersion::of(&doc.oplog_vv()))? != entry.position {
        return Err(invalid());
    }
    // Historical references are audited application data, never new blob grants.
    for hash in extractor.extract(entry.application_kind.as_deref().ok_or_else(invalid)?, doc)? {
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
    Ok(marker)
}

/// A marker is only accepted when the version it names is in the same index
/// under the same document. Receive and seal share this one rule.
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
    if !index.entries.iter().any(|entry| entry.identity == named) {
        return Err(invalid());
    }
    Ok(marker)
}

fn clocks(version: &DocumentVersion) -> Result<loro::LoroDoc> {
    crate::collaborator_live::version::preflight_raw_clock(&version.version_vector)?;
    crate::collaborator_live::version::preflight_raw_clock(&version.frontiers)?;
    let vv = loro::VersionVector::decode(&version.version_vector).map_err(|_| invalid())?;
    let frontiers = loro::Frontiers::decode(&version.frontiers).map_err(|_| invalid())?;
    let doc = loro::LoroDoc::new();
    let imported = doc.import(&version.snapshot).map_err(|_| invalid())?;
    if imported.pending.is_some()
        || doc.is_shallow()
        || doc.oplog_vv() != vv
        || doc.oplog_frontiers() != frontiers
        || crate::lifecycle::checksum(&version.snapshot) != version.checksum
    {
        return Err(invalid());
    }
    Ok(doc)
}

pub fn encode_history_version(version: &DocumentVersion) -> Result<Vec<u8>> {
    clocks(version)?;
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
    clocks(&version)?;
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
    crate::collaborator_live::version::preflight_raw_clock(vv)?;
    crate::collaborator_live::version::preflight_raw_clock(frontiers)?;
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
