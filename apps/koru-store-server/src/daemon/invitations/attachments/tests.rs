// SPDX-License-Identifier: MPL-2.0

use super::*;

fn pair() -> Pair {
    Pair {
        document: DocumentId::new(),
        hash: BlobHash::from_digest("b3", blake3::hash(b"picture").to_hex().as_str()).unwrap(),
    }
}

#[test]
fn attachment_frames_round_trip_with_strict_envelopes() {
    let pair = pair();
    for frame in [
        Frame::Want(pair.clone()),
        Frame::Header {
            pair,
            transfer: 9,
            size: 7,
        },
        Frame::Chunk {
            transfer: 9,
            offset: 4,
            bytes: b"ure".to_vec(),
        },
        Frame::Done { transfer: 9 },
        Frame::Unavailable,
        Frame::Progress {
            transfer: 9,
            staged: CHUNK_LIMIT as u64,
        },
    ] {
        let encoded = frame.encode().unwrap();
        assert_eq!(Frame::decode(&encoded).unwrap(), frame);
        let mut malformed = encoded;
        malformed[0] ^= 1;
        assert!(Frame::decode(&malformed).is_err());
    }
}

#[test]
fn attachment_frames_refuse_trailing_metadata_zero_ids_and_overlong_chunks() {
    let mut extra = Frame::Unavailable.encode().unwrap();
    extra.push(0);
    assert!(Frame::decode(&extra).is_err());
    assert!(Frame::Done { transfer: 0 }.encode().is_err());
    assert!(
        Frame::Header {
            pair: pair(),
            transfer: 1,
            size: BLOB_UPLOAD_BODY_LIMIT + 1
        }
        .encode()
        .is_err()
    );
    for (offset, len) in [
        (0, 0),
        (0, CHUNK_LIMIT + 1),
        (BLOB_UPLOAD_BODY_LIMIT, 1),
        (u64::MAX, 1),
    ] {
        assert!(
            Frame::Chunk {
                transfer: 1,
                offset,
                bytes: vec![0; len]
            }
            .encode()
            .is_err()
        );
    }
    assert!(Frame::decode(&BEGIN).is_err(), "authentication owns Begin");
}

#[test]
fn availability_pulses_coalesce_jitter_and_preserve_broadcast_overflow() {
    use std::time::Duration;
    use tokio::sync::broadcast::error::RecvError;

    let workspace = koru_store_core::WorkspaceId::new();
    let mut pulse = Pulse::default();
    let now = tokio::time::Instant::now();
    pulse.local_notice(workspace, Ok(koru_store_core::WorkspaceId::new()));
    assert!(!pulse.take_due(now));
    pulse.local_notice(workspace, Err(RecvError::Lagged(2)));
    assert!(pulse.take_due(now));
    pulse.notice();
    assert!(!pulse.take_due(now + Duration::from_millis(980)));
    pulse.notice();
    assert_eq!(pulse.deadline(), Some(now + Duration::from_secs(1)));
    assert!(pulse.take_due(now + Duration::from_secs(1)));
    assert!(!pulse.take_due(now + Duration::from_secs(2)));
}

#[test]
fn progress_rejects_replay_ahead_of_sender_wrong_transfer_and_final_offsets() {
    let chunk = CHUNK_LIMIT as u64;
    let mut progress = HolderProgress::new(chunk * 4);
    progress.sent = chunk * 2;
    let frame = |transfer, staged| Frame::Progress { transfer, staged };
    assert!(progress.record(frame(TRANSFER + 1, chunk)).is_err());
    assert!(progress.record(frame(TRANSFER, 0)).is_err());
    assert!(progress.record(frame(TRANSFER, chunk - 1)).is_err());
    assert!(progress.record(frame(TRANSFER, chunk * 3)).is_err());
    assert!(progress.record(frame(TRANSFER, chunk)).is_ok());
    assert!(progress.record(frame(TRANSFER, chunk)).is_err());
    assert!(progress.record(frame(TRANSFER, chunk * 2)).is_ok());
    progress.sent = progress.size;
    assert!(progress.record(frame(TRANSFER, progress.size)).is_err());
}

#[test]
fn progress_requires_new_staged_bytes_and_keeps_final_eof_distinct() {
    let start = Instant::now();
    let size = PROGRESS_BYTES * 3;
    let chunk = CHUNK_LIMIT as u64;
    let mut progress = ReceiveProgress::new(start);
    assert!(!progress.advance(chunk, size, start));
    assert!(progress.advance(chunk * 2, size, start + PROGRESS_TIME));
    assert!(!progress.advance(chunk * 2, size, start + PROGRESS_TIME * 2));
    assert!(progress.advance(PROGRESS_BYTES * 2, size, start + PROGRESS_TIME * 2));
    assert!(!progress.advance(size, size, start + PROGRESS_TIME * 3));
}
