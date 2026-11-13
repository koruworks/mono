// SPDX-License-Identifier: MPL-2.0

use super::*;

fn version() -> DocumentVersion {
    let doc = loro::LoroDoc::new();
    doc.set_peer_id(128).unwrap();
    doc.get_text("text").insert(0, "original history").unwrap();
    doc.commit();
    let snapshot = doc.export(loro::ExportMode::Snapshot).unwrap();
    DocumentVersion {
        id: DocumentVersionId::from_uuid(uuid::Uuid::from_u128(2)),
        document: DocumentId::from_uuid(uuid::Uuid::from_u128(1)),
        version_vector: doc.oplog_vv().encode(),
        frontiers: doc.oplog_frontiers().encode(),
        checksum: crate::lifecycle::checksum(&snapshot),
        snapshot,
        captured_at: Timestamp::from_millis(-1234567),
    }
}

#[test]
fn history_payload_preserves_every_original_row_field_and_rejects_truncation() {
    let value = version();
    let bytes = encode_history_version(&value).unwrap();
    assert_eq!(decode_history_version(&bytes).unwrap(), value);
    assert_eq!(
        encode_history_version(&decode_history_version(&bytes).unwrap()).unwrap(),
        bytes
    );
    for end in 0..bytes.len() {
        assert!(decode_history_version(&bytes[..end]).is_err());
    }
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert!(decode_history_version(&trailing).is_err());
    let mut damaged = bytes;
    *damaged.last_mut().unwrap() ^= 1;
    assert!(decode_history_version(&damaged).is_err());
}

#[test]
fn hostile_clock_counts_lengths_and_snapshot_clock_mismatch_refuse() {
    let value = version();
    let bytes = encode_history_version(&value).unwrap();
    let lengths = DOMAIN.len() + 16 + 16 + 8 + 32;
    for at in [lengths, lengths + 4, lengths + 8] {
        let mut changed = bytes.clone();
        changed[at..at + 4].fill(0xff);
        assert!(decode_history_version(&changed).is_err());
    }
    let clock = lengths + 4 + 4 + 8;
    let mut hostile = bytes.clone();
    hostile[clock] = 127;
    assert!(decode_history_version(&hostile).is_err());
    let frontier = clock + value.version_vector.len();
    let mut hostile = bytes;
    hostile[frontier] = 127;
    assert!(decode_history_version(&hostile).is_err());
    let mut mismatch = value;
    mismatch.frontiers = vec![0];
    assert!(encode_history_version(&mismatch).is_err());
    let mut mismatch = version();
    mismatch.version_vector = vec![0];
    assert!(encode_history_version(&mismatch).is_err());
}

#[test]
fn empty_history_and_marker_metadata_roundtrip_without_new_ids_or_times() {
    let doc = loro::LoroDoc::new();
    let mut row = version();
    row.snapshot = doc.export(loro::ExportMode::Snapshot).unwrap();
    row.version_vector = doc.oplog_vv().encode();
    row.frontiers = doc.oplog_frontiers().encode();
    row.checksum = crate::lifecycle::checksum(&row.snapshot);
    assert_eq!(
        decode_history_version(&encode_history_version(&row).unwrap()).unwrap(),
        row
    );
    let marker = HistoryEntry {
        id: HistoryEntryId::from_uuid(uuid::Uuid::from_u128(3)),
        document: row.document,
        version: row.id,
        reason: HistoryReason::Manual,
        recorded_at: Timestamp::from_millis(-99),
        label: Some("saved\nname".into()),
        message: Some("message".into()),
        boundary: None,
        pinned: true,
    };
    let bytes = super::super::capture::marker_bytes(&marker).unwrap();
    assert_eq!(decode_history_marker(&bytes).unwrap(), marker);
    let mut whitespace = bytes.clone();
    whitespace.push(b' ');
    assert!(decode_history_marker(&whitespace).is_err());
    let mut trailing = bytes;
    trailing.extend_from_slice(b"[]");
    assert!(decode_history_marker(&trailing).is_err());
}
