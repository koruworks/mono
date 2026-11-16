// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::DocumentId;
use koru_store_core::collaborator_live::GovernanceCut;

fn header(bytes: &[u8], frames: u16) -> Frame {
    Frame::ResourceHeader {
        kind: super::super::protocol::ResourceHeaderKind::Content,
        transfer: TransferId::of_payload(bytes),
        cut: GovernanceCut::from_bytes([3; 32]).unwrap(),
        document: DocumentId::new(),
        total: bytes.len() as u32,
        frames,
    }
}
fn chunk(bytes: &[u8], offset: u32, data: &[u8]) -> Frame {
    Frame::Chunk {
        transfer: TransferId::of_payload(bytes),
        offset,
        bytes: data.to_vec(),
    }
}

#[test]
fn only_exact_contiguous_digest_bound_payload_can_complete_once() {
    let bytes = b"original exact payload";
    let mut transfer = Transfer::from_header(&header(bytes, 2)).unwrap();
    assert!(transfer.bytes.is_empty());
    assert!(
        transfer
            .push(chunk(bytes, 0, &bytes[..4]))
            .unwrap()
            .is_none()
    );
    assert_eq!(
        transfer
            .push(chunk(bytes, 4, &bytes[4..]))
            .unwrap()
            .unwrap(),
        bytes
    );
    assert!(transfer.bytes.is_empty());
    assert!(transfer.push(chunk(bytes, 0, bytes)).is_err());
}

#[test]
fn corrupt_wrong_source_reordered_and_truncated_transfer_never_complete() {
    let bytes = b"abcdefgh";
    for bad in [
        chunk(bytes, 1, b"abcd"),
        chunk(b"another", 0, b"abcd"),
        chunk(bytes, 0, b""),
        chunk(bytes, 0, b"abcdefghx"),
        chunk(bytes, 0, b"xxxxxxxx"),
    ] {
        let mut transfer = Transfer::from_header(&header(bytes, 1)).unwrap();
        assert!(transfer.push(bad).is_err());
        assert!(transfer.push(chunk(bytes, 0, bytes)).is_err());
    }
    let mut truncated = Transfer::from_header(&header(bytes, 1)).unwrap();
    assert!(truncated.push(chunk(bytes, 0, b"abcd")).is_err());
    assert!(Transfer::from_header(&header(bytes, 9)).is_err());
    let huge = vec![1; CHUNK_BYTES + 1];
    assert!(Transfer::from_header(&header(&huge, 1)).is_err());
}

#[test]
fn governance_tiny_chunks_cannot_exhaust_an_unbounded_frame_budget() {
    let payload = vec![3; MAX_BATCH_FRAMES + 1];
    let header = Frame::GovernanceHeader {
        transfer: TransferId::of_payload(&payload),
        total: payload.len() as u32,
        facts: 1,
        references: 1,
        terminal: None,
    };
    let mut transfer = Transfer::from_header(&header).unwrap();
    for offset in 0..MAX_BATCH_FRAMES {
        assert!(
            transfer
                .push(chunk(&payload, offset as u32, &[3]))
                .unwrap()
                .is_none()
        );
    }
    assert!(
        transfer
            .push(chunk(&payload, MAX_BATCH_FRAMES as u32, &[3]))
            .is_err()
    );
    assert!(transfer.failed);
    assert!(transfer.bytes.is_empty());
    assert!(transfer.push(chunk(&payload, 0, &payload)).is_err());
}

fn content(
    doc: &loro::LoroDoc,
    updates: Vec<Vec<u8>>,
) -> koru_store_core::collaborator_live::content::Content {
    use koru_store_core::collaboration::FactId;
    koru_store_core::collaborator_live::content::Content {
        mode: koru_store_core::collaborator_live::content::ExportMode::Updates,
        workspace: koru_store_core::WorkspaceId::new(),
        genesis: FactId([4; 32]),
        resource: DocumentId::new(),
        governance_cut: GovernanceCut::from_bytes([5; 32]).unwrap(),
        source_version: doc.oplog_vv(),
        reported_author: None,
        updates,
    }
}

fn transport(
    value: koru_store_core::collaborator_live::content::Content,
) -> (usize, loro::LoroDoc) {
    use koru_store_core::collaborator_live::content::Content;
    let payload = value.encode().unwrap();
    let frames = payload.len().div_ceil(CHUNK_BYTES);
    let header = Frame::ResourceHeader {
        kind: super::super::protocol::ResourceHeaderKind::Content,
        transfer: TransferId::of_payload(&payload),
        cut: value.governance_cut,
        document: value.resource,
        total: payload.len() as u32,
        frames: frames as u16,
    };
    let header = Frame::decode(&header.encode().unwrap()).unwrap();
    let mut incoming = Transfer::from_header(&header).unwrap();
    let mut complete = None;
    for (index, bytes) in payload.chunks(CHUNK_BYTES).enumerate() {
        let frame = chunk(&payload, (index * CHUNK_BYTES) as u32, bytes);
        let frame = Frame::decode(&frame.encode().unwrap()).unwrap();
        complete = incoming.push(frame).unwrap();
        assert_eq!(complete.is_some(), index + 1 == frames);
    }
    let decoded = Content::decode(&complete.unwrap()).unwrap();
    assert_eq!(decoded.updates, value.updates);
    assert_eq!(decoded.source_version, value.source_version);
    let replica = loro::LoroDoc::new();
    for update in decoded.updates {
        replica.import(&update).unwrap();
    }
    assert!(replica.oplog_vv().includes_vv(&value.source_version));
    (frames, replica)
}

#[test]
fn one_real_snapshot_spans_multiple_transport_chunks() {
    let doc = loro::LoroDoc::new();
    doc.set_peer_id(71).unwrap();
    let mut state = 0x1234_5678_9abc_def0u64;
    let text: String = (0..CHUNK_BYTES * 4)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            char::from(b'!' + (state % 94) as u8)
        })
        .collect();
    doc.get_text("text").insert(0, &text).unwrap();
    doc.commit();
    let snapshot = doc.export(loro::ExportMode::Snapshot).unwrap();
    assert!(
        snapshot.len() > CHUNK_BYTES,
        "fixture must contain one genuinely large raw update"
    );
    let mut value = content(&doc, vec![snapshot]);
    value.mode = koru_store_core::collaborator_live::content::ExportMode::Snapshot;
    assert_eq!(value.updates.len(), 1);
    let (frames, replica) = transport(value);
    assert!(frames > 1);
    assert_eq!(replica.get_text("text").to_string(), text);
}

#[test]
fn multiple_real_updates_fit_one_transport_chunk() {
    let doc = loro::LoroDoc::new();
    doc.set_peer_id(72).unwrap();
    doc.get_text("text").insert(0, "first").unwrap();
    doc.commit();
    let first = doc.export(loro::ExportMode::all_updates()).unwrap();
    let base = doc.oplog_vv();
    doc.get_text("text").insert(5, " second").unwrap();
    doc.commit();
    let second = doc.export(loro::ExportMode::updates(&base)).unwrap();
    let value = content(&doc, vec![first, second]);
    assert_eq!(value.updates.len(), 2);
    let (frames, replica) = transport(value);
    assert_eq!(frames, 1);
    assert_eq!(replica.get_text("text").to_string(), "first second");
}
