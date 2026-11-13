// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::DocumentId;
use koru_store_core::collaborator_live::GovernanceCut;

fn header(bytes: &[u8], frames: u16) -> Frame {
    Frame::ResourceHeader {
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
