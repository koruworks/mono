// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn raw_clock_guard_accepts_frontiers_and_does_not_extend_the_live_cap() {
    // Loro reserves u64::MAX; one below it is the widest peer a real document
    // can carry, so its frontier holds a full ten-byte peer varint.
    let doc = loro::LoroDoc::new();
    doc.set_peer_id(u64::MAX - 1).unwrap();
    doc.get_text("clock").insert(0, "a").unwrap();
    doc.commit();
    let frontier = doc.oplog_frontiers().encode();
    assert_eq!(frontier.len(), 1 + 10 + 1, "{frontier:?}");
    preflight_raw_clock(&frontier).unwrap();
    preflight_raw_clock(&doc.oplog_vv().encode()).unwrap();
    // A concurrent edit makes a two-ID frontier: the guard walks the same
    // count/peer/counter layout Loro's own decoder accepts.
    let other = loro::LoroDoc::new();
    other.set_peer_id(7).unwrap();
    other.get_text("clock").insert(0, "b").unwrap();
    other.commit();
    doc.import(&other.export(loro::ExportMode::Snapshot).unwrap())
        .unwrap();
    let frontier = doc.oplog_frontiers().encode();
    assert_eq!(frontier[0], 2);
    preflight_raw_clock(&frontier).unwrap();
    assert_eq!(
        loro::Frontiers::decode(&frontier).unwrap(),
        doc.oplog_frontiers()
    );
    for end in 0..frontier.len() {
        assert!(preflight_raw_clock(&frontier[..end]).is_err());
    }
    // A negative frontier counter is an odd zigzag value.
    assert!(preflight_raw_clock(&[1, 1, 1]).is_err());
    //32767 pairs plus the three-byte count exceed Live's envelope but remain
    // structurally bounded by bytes present for a stored history clock.
    let mut stored = vec![0xff, 0xff, 1];
    stored.resize(3 + 32767 * 2, 0);
    assert!(preflight_raw_clock(&stored).is_ok());
    assert_eq!(
        preflight(&stored).unwrap_err().code(),
        Code::PayloadTooLarge
    );
    assert!(preflight_raw_clock(&[127, 0, 0]).is_err());
}

#[test]
fn hostile_map_count_never_reaches_the_allocating_dependency_decoder() {
    let mut count = vec![0xff; (usize::BITS / 7) as usize];
    count.push(if usize::BITS == 64 { 1 } else { 15 });
    assert!(
        decode_with(&count, |_| -> Result<()> {
            panic!("must preflight declared count first")
        })
        .is_err()
    );
    assert!(
        decode_with(&[2, 1, 2], |_| -> Result<()> {
            panic!("missing second pair")
        })
        .is_err()
    );
}

#[test]
fn every_truncated_or_overflowing_varint_and_trailing_byte_refuses() {
    for bad in [
        vec![],
        vec![1],
        vec![1, 1],
        vec![0, 0],
        vec![1, 1, 1],
        vec![0xff; 12],
        vec![
            1, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 2, 2,
        ],
    ] {
        assert!(preflight(&bad).is_err(), "{bad:?}");
    }
}

#[test]
fn ordering_is_not_canonical_and_zero_start_counters_are_valid() {
    assert_eq!(
        decode(&[2, 2, 2, 1, 2]).unwrap(),
        decode(&[2, 1, 2, 2, 2]).unwrap()
    );
    assert!(decode(&[0]).unwrap().is_empty());
    assert!(decode(&[1, 1, 0]).is_ok());
    let value = decode(&[2, 2, 2, 1, 2]).unwrap();
    assert_eq!(
        loro::VersionVector::decode(&encode(&value).unwrap()).unwrap(),
        value
    );
    assert_eq!(decode(&value.encode()).unwrap(), value);
}

#[test]
fn live1_metadata_cap_accepts_boundary_and_refuses_oversize_before_dependency() {
    //32766 structurally valid duplicate pairs plus a3byte count =65535.
    // Duplicates exercise the actual map hint bound, not new clock authority.
    let mut bytes = vec![0xfe, 0xff, 0x01];
    bytes.resize(MAX_VERSION_BYTES, 0);
    assert_eq!(bytes.len(), MAX_VERSION_BYTES);
    assert!(decode(&bytes).is_ok());
    bytes.push(0);
    let error = decode_with(&bytes, |_| -> Result<()> {
        panic!("oversize must not invoke Loro")
    })
    .unwrap_err();
    assert_eq!(error.code(), Code::PayloadTooLarge);
    let mut version = loro::VersionVector::default();
    for peer in 0..40000u64 {
        version.set_end(loro::ID::new(peer, 1));
    }
    assert_eq!(encode(&version).unwrap_err().code(), Code::PayloadTooLarge);
}

#[test]
fn bounded_encoder_and_real_loro_interoperate_at_varint_and_zigzag_edges() {
    let peers = [0, 1, 127, 128, 16383, 16384, u32::MAX as u64, u64::MAX];
    let counters = [1, 63, 64, 8191, 8192, i32::MAX - 1, i32::MAX];
    for peer in peers {
        for counter in counters {
            let mut value = loro::VersionVector::default();
            value.set_end(loro::ID::new(peer, counter));
            let bounded = encode(&value).unwrap();
            let real = value.encode();
            assert_eq!(loro::VersionVector::decode(&bounded).unwrap(), value);
            assert_eq!(decode(&real).unwrap(), value);
            // One entry has no peer-order ambiguity; freeze actual scalar
            // compatibility with the pinned codec without a general VV byte rule.
            assert_eq!(bounded, real);
        }
    }
    let zero = decode(&[1, 0, 0]).unwrap();
    assert_eq!(
        loro::VersionVector::decode(&encode(&zero).unwrap()).unwrap(),
        zero
    );
    let mut many = loro::VersionVector::default();
    for peer in 0..128 {
        many.set_end(loro::ID::new(peer, i32::MAX));
    }
    assert_eq!(
        loro::VersionVector::decode(&encode(&many).unwrap()).unwrap(),
        many
    );
    assert_eq!(decode(&many.encode()).unwrap(), many);
}
