// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn duplicate_backup_streams_one_gib_with_bounded_transport_and_writer_requests() {
    const LENGTH: u64 = 1024 * 1024 * 1024;
    const BYTE: u8 = 0x57;
    struct Generated(u64);
    impl Read for Generated {
        fn read(&mut self, target: &mut [u8]) -> io::Result<usize> {
            assert!(target.len() <= CHUNK);
            let count = self.0.min(target.len() as u64) as usize;
            target[..count].fill(BYTE);
            self.0 -= count as u64;
            Ok(count)
        }
    }
    let batch = [BYTE; CHUNK];
    let mut expected = koru_store_core::lifecycle::Checksum::default();
    for _ in 0..LENGTH / CHUNK as u64 {
        expected.update(&batch);
    }
    let mut largest = 0;
    let mut wrote = 0;
    copy_verified(
        Generated(LENGTH),
        &mut [0; CHUNK],
        LENGTH,
        &expected.finish(),
        |piece| {
            largest = largest.max(piece.len());
            wrote += piece.len() as u64;
            Ok(())
        },
    )
    .unwrap();
    assert_eq!((wrote, largest), (LENGTH, CHUNK));
}

#[test]
fn duplicate_backup_rejects_content_checksum_and_short_body() {
    let expected = koru_store_core::checksum(b"expected");
    assert_eq!(
        copy_verified(&b"mismatch"[..], &mut [0; CHUNK], 8, &expected, |_| Ok(()))
            .unwrap_err()
            .code(),
        Code::BlobChecksumMismatch
    );
    assert_eq!(
        copy_verified(&b"short"[..], &mut [0; CHUNK], 8, &expected, |_| Ok(()))
            .unwrap_err()
            .code(),
        Code::InvalidRequest
    );
}
