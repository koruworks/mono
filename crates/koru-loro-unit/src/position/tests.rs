// SPDX-License-Identifier: MPL-2.0

use super::*;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// What Store hashed before the position moved here: the domain, then
/// `serde_json`'s bytes for the entries.
fn serde_position(entries: &[(u64, i32)]) -> [u8; 32] {
    let mut bytes = POSITION_DOMAIN.to_vec();
    bytes.extend(serde_json::to_vec(entries).unwrap());
    *blake3::hash(&bytes).as_bytes()
}

#[test]
fn a_position_is_the_entries_under_their_domain() {
    // Store's governance vector: peer 7 at counter 17.
    let version = VersionVector::from_iter([(7u64, 17i32)]);
    assert_eq!(semantic_entries(&version), vec![(7, 17)]);
    assert_eq!(
        hex(&position_of(&version)),
        "5752eb32526d3434f39049db6f003f66987f03cffe0f1ad18bee4ad4a0d05c7b"
    );
    let mut bytes = POSITION_DOMAIN.to_vec();
    bytes.extend_from_slice(b"[[7,17]]");
    assert_eq!(position_of(&version), *blake3::hash(&bytes).as_bytes());
}

#[test]
fn the_spelling_is_serde_jsons_for_every_shape() {
    for entries in [
        vec![],
        vec![(0u64, 1i32)],
        vec![(3, 2), (9, 4)],
        vec![(u64::MAX, i32::MAX), (1, -1)],
        (0..50u64)
            .map(|peer| (peer * 7919, peer as i32 + 1))
            .collect(),
    ] {
        assert_eq!(
            position_of_entries(&entries),
            serde_position(&entries),
            "{entries:?}"
        );
    }
}

#[test]
fn zero_counters_and_peer_order_do_not_change_a_position() {
    let sorted = VersionVector::from_iter([(3u64, 2i32), (9, 4)]);
    let padded = VersionVector::from_iter([(9u64, 4i32), (5, 0), (3, 2)]);
    assert_eq!(semantic_entries(&padded), vec![(3, 2), (9, 4)]);
    assert_eq!(position_of(&padded), position_of(&sorted));
    assert_eq!(semantic_entries(&VersionVector::default()), vec![]);
}
