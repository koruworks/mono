// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn frozen_cursor_payload_uses_the_actual_pinned_codec() {
    // None ID, Root("t", historical Text=0), Side::Middle variant1,
    // origin_pos0. The latter is encoded despite the upstream field comment.
    let cursor_bytes = [0, 0, 1, b't', 0, 1, 0];
    let cursor = Cursor::new(
        None,
        loro::ContainerID::new_root("t", loro::ContainerType::Text),
        loro::cursor::Side::Middle,
        0,
    );
    assert_eq!(cursor.encode(), cursor_bytes);
    let endpoint = TextEndpoint::new(Uuid::from_u128(1), &cursor_bytes).unwrap();
    let value = PresenceV1::Text {
        anchor: endpoint.clone(),
        focus: endpoint,
    };
    let mut expected = vec![1, 1];
    let framed_endpoint = [
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 7, 0, 0, 1, b't', 0, 1, 0,
    ];
    expected.extend_from_slice(&framed_endpoint);
    expected.extend_from_slice(&framed_endpoint);
    assert_eq!(value.encode().unwrap(), expected);
    assert_eq!(PresenceV1::decode(&expected).unwrap(), value);
    for invalid in [
        vec![0, 0, 255, 255, 255, 255, 127],
        vec![0, 255],
        vec![0, 0, 1, b't', 0, 3, 0],
        vec![0, 0, 1, b't', 0, 1, 0, 0],
    ] {
        assert!(TextEndpoint::new(Uuid::from_u128(1), &invalid).is_err());
    }
}

#[test]
fn actual_cursor_exact_byte_boundary_roundtrips_and_next_byte_is_refused() {
    let cursor = |name_len| {
        Cursor::new(
            None,
            loro::ContainerID::new_root(&"a".repeat(name_len), loro::ContainerType::Text),
            loro::cursor::Side::Middle,
            0,
        )
        .encode()
    };
    let bytes = cursor(505);
    assert_eq!(bytes.len(), MAX_CURSOR_BYTES);
    let endpoint = TextEndpoint::new(Uuid::from_u128(1), &bytes).unwrap();
    let value = PresenceV1::Text {
        anchor: endpoint.clone(),
        focus: endpoint,
    };
    let encoded = value.encode().unwrap();
    assert_eq!(encoded.len(), 1062);
    assert_eq!(PresenceV1::decode(&encoded).unwrap(), value);
    let oversized = cursor(506);
    assert_eq!(oversized.len(), MAX_CURSOR_BYTES + 1);
    assert!(TextEndpoint::new(Uuid::from_u128(1), &oversized).is_err());
}

#[test]
fn frozen_first_rung_vectors() {
    assert_eq!(PresenceV1::OnlineOnly.encode().unwrap(), [1, 0]);
    assert_eq!(PresenceV1::SelectionUnavailable.encode().unwrap(), [1, 3]);
    // v1/Blocks/count1/node ...01/focus present/node ...02.
    let bytes = [
        1, 2, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 2,
    ];
    let value = PresenceV1::Blocks {
        nodes: vec![Uuid::from_u128(1)],
        focus: Some(Uuid::from_u128(2)),
    };
    assert_eq!(value.encode().unwrap(), bytes);
    assert_eq!(PresenceV1::decode(&bytes).unwrap(), value);
}

#[test]
fn malformed_lengths_discriminants_and_trailing_bytes_are_refused() {
    for bytes in [&[][..], &[2, 0], &[1, 4], &[1, 0, 0], &[1, 2, 1, 1]] {
        assert!(PresenceV1::decode(bytes).is_err());
    }
    assert!(PresenceV1::decode(&vec![0; MAX_PAYLOAD_BYTES + 1]).is_err());
    let mut text = vec![1, 1];
    text.extend_from_slice(&[0; 16]);
    text.extend_from_slice(&513u16.to_be_bytes());
    assert!(PresenceV1::decode(&text).is_err());
    for cursor in [&[][..], &[255], &[255, 255, 255, 255, 127]] {
        assert!(TextEndpoint::new(Uuid::nil(), cursor).is_err());
    }
}

#[test]
fn block_bounds_and_canonical_order_are_enforced() {
    for nodes in [
        vec![],
        vec![Uuid::from_u128(2), Uuid::from_u128(1)],
        vec![Uuid::from_u128(1); 2],
        vec![Uuid::nil(); MAX_BLOCKS + 1],
    ] {
        assert!(PresenceV1::Blocks { nodes, focus: None }.encode().is_err());
    }
    let value = PresenceV1::Blocks {
        nodes: (1..=256).map(Uuid::from_u128).collect(),
        focus: Some(Uuid::from_u128(257)),
    };
    let encoded = value.encode().unwrap();
    assert_eq!(encoded.len(), 4117);
    assert_eq!(PresenceV1::decode(&encoded).unwrap(), value);
}
