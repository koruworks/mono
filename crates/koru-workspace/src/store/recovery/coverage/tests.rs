// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn full_scoped_ranges_verify_length_checksum_and_one_bounded_eof() {
    let limit = koru_store_core::shared_blobs::MAX_RANGE;
    let bytes: Vec<u8> = (0..limit * 2 + 17)
        .map(|index| (index % 251) as u8)
        .collect();
    let digest = koru_store_core::checksum(&bytes);
    let mut requests = Vec::new();
    verify_ranges(bytes.len(), &digest, |offset, length| {
        requests.push((offset, length));
        let start = offset as usize;
        Ok(bytes[start..(start + length).min(bytes.len())].to_vec())
    })
    .unwrap();
    assert_eq!(
        requests,
        [
            (0, limit),
            (limit as u64, limit),
            ((limit * 2) as u64, 17),
            ((limit * 2 + 17) as u64, 1)
        ]
    );
}

#[test]
fn matching_prefix_truncation_overrun_and_wrong_bytes_never_claim_full_coverage() {
    let original = b"original retained attachment";
    let digest = koru_store_core::checksum(original);
    for mode in 0..4 {
        let result = verify_ranges(original.len(), &digest, |offset, length| {
            if offset == original.len() as u64 {
                return Ok(if mode == 0 { vec![1] } else { Vec::new() });
            }
            Ok(match mode {
                1 => original[..original.len() - 1].to_vec(),
                2 => vec![9; length],
                3 => vec![9; length + 1],
                _ => original.to_vec(),
            })
        });
        assert!(result.is_err(), "mode {mode}");
    }
}

#[test]
fn unavailable_scope_or_eof_keeps_coverage_uncertain_even_after_all_prefix_bytes_match() {
    let bytes = b"retained";
    let digest = koru_store_core::checksum(bytes);
    for fail_at_eof in [false, true] {
        let mut calls = 0;
        let result = verify_ranges(bytes.len(), &digest, |offset, _| {
            calls += 1;
            if fail_at_eof && offset == 0 {
                Ok(bytes.to_vec())
            } else {
                Err("original resource grant/read unavailable".into())
            }
        });
        assert!(result.is_err());
        assert_eq!(calls, if fail_at_eof { 2 } else { 1 });
    }
}

#[test]
fn an_empty_copy_still_requires_an_authorized_eof_and_exact_empty_checksum() {
    let mut calls = 0;
    verify_ranges(0, &koru_store_core::checksum(&[]), |offset, length| {
        calls += 1;
        assert_eq!((offset, length), (0, 1));
        Ok(Vec::new())
    })
    .unwrap();
    assert_eq!(calls, 1);
    assert!(
        verify_ranges(0, &koru_store_core::checksum(&[]), |_, _| Err(
            "eligible object is absent".into()
        ))
        .is_err()
    );
    assert!(
        verify_ranges(0, &koru_store_core::checksum(b"wrong"), |_, _| Ok(
            Vec::new()
        ))
        .is_err()
    );
}
