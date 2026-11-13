// SPDX-License-Identifier: MPL-2.0

use super::*;

fn content() -> Content {
    let doc = loro::LoroDoc::new();
    doc.set_peer_id(7).unwrap();
    doc.get_text("text").insert(0, "opaque").unwrap();
    doc.commit();
    Content {
        mode: ExportMode::Updates,
        workspace: WorkspaceId::from_uuid(uuid::Uuid::from_u128(1)),
        genesis: FactId([2; 32]),
        resource: DocumentId::from_uuid(uuid::Uuid::from_u128(3)),
        governance_cut: GovernanceCut::from_bytes([4; 32]).unwrap(),
        source_version: doc.oplog_vv(),
        reported_author: Some(ReportedAuthor {
            profile: crate::ProfileId::from_uuid(uuid::Uuid::from_u128(5)),
            device: Some([6; 16]),
        }),
        updates: vec![doc.export(loro::ExportMode::all_updates()).unwrap()],
    }
}

#[test]
fn exact_content_framing_roundtrips_semantic_position_and_opaque_data() {
    let value = content();
    let bytes = value.encode().unwrap();
    assert_eq!(&bytes[..2], &[3, 1]);
    assert_eq!(&bytes[2..18], value.workspace.as_uuid().as_bytes());
    assert_eq!(&bytes[18..50], &value.genesis.0);
    assert_eq!(&bytes[50..66], value.resource.as_uuid().as_bytes());
    assert_eq!(&bytes[66..98], &value.governance_cut.bytes());
    let decoded = Content::decode(&bytes).unwrap();
    assert_eq!(decoded.source_version, value.source_version);
    assert_eq!(decoded.updates, value.updates);
    assert_eq!(decoded.reported_author, value.reported_author);
    assert_eq!(decoded.resource, value.resource);
    for end in 0..bytes.len() {
        assert!(Content::decode(&bytes[..end]).is_err(), "{end}");
    }
    let mut trailing = bytes;
    trailing.push(0);
    assert!(Content::decode(&trailing).is_err());
}

#[test]
fn payload_digest_is_bound_to_target_and_mode_but_is_not_governance_cut() {
    let mut value = content();
    let first = TransferId::of_payload(&value.encode().unwrap());
    assert_ne!(first.bytes(), value.governance_cut.bytes());
    value.resource = DocumentId::from_uuid(uuid::Uuid::from_u128(9));
    assert_ne!(first, TransferId::of_payload(&value.encode().unwrap()));
    value.mode = ExportMode::Snapshot;
    let snapshot = value.encode().unwrap();
    assert_eq!(snapshot[1], 2);
    assert!(Content::decode(&snapshot).unwrap().mode == ExportMode::Snapshot);
    let mut unsupported = snapshot;
    unsupported[0] = 4;
    assert!(Content::decode(&unsupported).is_err());
}

#[test]
fn hostile_lengths_counts_and_vv_hints_refuse_without_large_declared_vectors() {
    let value = content();
    let bytes = value.encode().unwrap();
    let vv_len = u32::from_be_bytes(bytes[98..102].try_into().unwrap()) as usize;
    let author_at = 102 + vv_len;
    let author_len =
        u16::from_be_bytes(bytes[author_at..author_at + 2].try_into().unwrap()) as usize;
    let count_at = author_at + 2 + author_len;
    let mut bad = bytes.clone();
    bad[98..102].copy_from_slice(&((version::MAX_VERSION_BYTES + 1) as u32).to_be_bytes());
    let error = match Content::decode(&bad) {
        Ok(_) => panic!("Live1 clock cap must refuse"),
        Err(error) => error,
    };
    assert_eq!(error.code(), Code::PayloadTooLarge);
    let mut bad = bytes.clone();
    bad[98..102].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(Content::decode(&bad).is_err());
    bad = bytes.clone();
    bad[author_at..author_at + 2].copy_from_slice(&u16::MAX.to_be_bytes());
    assert!(Content::decode(&bad).is_err());
    bad = bytes.clone();
    bad[count_at..count_at + 2].copy_from_slice(&u16::MAX.to_be_bytes());
    assert!(Content::decode(&bad).is_err());
    bad = bytes.clone();
    bad[count_at + 2..count_at + 6].copy_from_slice(&u32::MAX.to_be_bytes());
    assert!(Content::decode(&bad).is_err());
    let hostile = [0xff; 10];
    let mut bad = bytes[..98].to_vec();
    bad.extend_from_slice(&(hostile.len() as u32).to_be_bytes());
    bad.extend_from_slice(&hostile);
    bad.extend_from_slice(&bytes[102 + vv_len..]);
    assert!(Content::decode(&bad).is_err());
}

#[test]
fn codec_does_not_require_canonical_vv_peer_order_or_allow_empty_update_success() {
    let mut value = content();
    value.source_version = version::decode(&[2, 2, 2, 1, 2]).unwrap();
    let bytes = value.encode().unwrap();
    let len = u32::from_be_bytes(bytes[98..102].try_into().unwrap()) as usize;
    assert_eq!(len, 5);
    let mut swapped = bytes.clone();
    swapped[102..107].copy_from_slice(&[2, 1, 2, 2, 2]);
    assert_eq!(
        Content::decode(&bytes).unwrap().source_version,
        Content::decode(&swapped).unwrap().source_version
    );
    value.updates.clear();
    assert!(value.encode().is_err());
    value.updates = vec![vec![]];
    assert!(value.encode().is_err());
    value.updates = vec![vec![1]; MAX_BATCH_FRAMES + 1];
    assert!(value.encode().is_err());
}
