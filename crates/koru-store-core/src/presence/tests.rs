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

fn here() -> Presence {
    Presence {
        selection: PresenceV1::OnlineOnly,
        view: View::Here {
            top: Uuid::from_u128(1),
            offset: -2,
        },
        pointer: Some(Pointer {
            node: Uuid::from_u128(2),
            x: 3,
            y: -4,
        }),
        following: Some(FollowTarget {
            profile: Uuid::from_u128(5),
            window: Uuid::from_u128(6),
        }),
    }
}

#[test]
fn frozen_view_payload_vectors() {
    // v2 | OnlineOnly | here top ..01 offset -2 | pointer ..02 x3 y-4 |
    // following profile ..05 window ..06.
    let mut expected = vec![2, 0, 1];
    expected.extend_from_slice(Uuid::from_u128(1).as_bytes());
    expected.extend_from_slice(&[0xff, 0xff, 0xff, 0xfe, 1]);
    expected.extend_from_slice(Uuid::from_u128(2).as_bytes());
    expected.extend_from_slice(&[0, 3, 0xff, 0xfc, 1]);
    expected.extend_from_slice(Uuid::from_u128(5).as_bytes());
    expected.extend_from_slice(Uuid::from_u128(6).as_bytes());
    assert_eq!(expected.len(), 77);
    assert_eq!(here().encode().unwrap(), expected);
    assert_eq!(Presence::decode(&expected).unwrap(), here());

    let elsewhere = Presence {
        view: View::Elsewhere {
            document: Uuid::from_u128(7),
        },
        pointer: None,
        following: None,
        selection: PresenceV1::OnlineOnly,
    };
    let mut bytes = vec![2, 0, 2];
    bytes.extend_from_slice(Uuid::from_u128(7).as_bytes());
    bytes.extend_from_slice(&[0, 0]);
    assert_eq!(elsewhere.encode().unwrap(), bytes);
    assert_eq!(Presence::decode(&bytes).unwrap(), elsewhere);

    let away = Presence {
        view: View::Away,
        ..elsewhere.clone()
    };
    assert_eq!(away.encode().unwrap(), [2, 0, 3, 0, 0]);
    assert_eq!(Presence::decode(&[2, 0, 3, 0, 0]).unwrap(), away);
}

/// A state that says nothing past the selection is the first rung's bytes,
/// exactly, so a build without following reads every such Update.
#[test]
fn a_selection_alone_is_encoded_as_the_first_rung() {
    for selection in [PresenceV1::OnlineOnly, PresenceV1::SelectionUnavailable] {
        let state = Presence::from(selection.clone());
        assert!(state.is_first_rung());
        assert_eq!(state.encode().unwrap(), selection.encode().unwrap());
        assert_eq!(
            Presence::decode(&selection.encode().unwrap()).unwrap(),
            state
        );
    }
    let downgraded = here().first_rung();
    assert_eq!(downgraded, Presence::online());
    assert_eq!(downgraded.encode().unwrap(), [1, 0]);
}

/// What the build before following does with the new payload: its decoder
/// is `PresenceV1::decode`, unchanged here, and it refuses every version-2
/// payload whole. So a peer on that build drops such an Update (its Store
/// refuses the frame without ending the session) and keeps the caret it had;
/// the Store therefore sends it only the first rung (`Presence::first_rung`).
#[test]
fn the_first_rung_decoder_refuses_every_view_payload() {
    let text = {
        let cursor = Cursor::new(
            None,
            loro::ContainerID::new_root("t", loro::ContainerType::Text),
            loro::cursor::Side::Middle,
            0,
        )
        .encode();
        let endpoint = TextEndpoint::new(Uuid::from_u128(1), &cursor).unwrap();
        PresenceV1::Text {
            anchor: endpoint.clone(),
            focus: endpoint,
        }
    };
    for selection in [PresenceV1::OnlineOnly, text] {
        let state = Presence {
            selection,
            ..here()
        };
        let bytes = state.encode().unwrap();
        assert_eq!(bytes[0], VIEW_VERSION);
        assert!(PresenceV1::decode(&bytes).is_err());
        assert_eq!(Presence::decode(&bytes).unwrap(), state);
    }
}

#[test]
fn malformed_view_payloads_are_refused() {
    let good = here().encode().unwrap();
    // Nothing past the selection must be version 1.
    assert!(Presence::decode(&[2, 0, 0, 0, 0]).is_err());
    // Trailing byte, truncation, unknown view kind and flags.
    let mut trailing = good.clone();
    trailing.push(0);
    assert!(Presence::decode(&trailing).is_err());
    assert!(Presence::decode(&good[..good.len() - 1]).is_err());
    for (index, value) in [(2, 4), (23, 2), (44, 2)] {
        let mut invalid = good.clone();
        invalid[index] = value;
        assert!(Presence::decode(&invalid).is_err(), "byte {index}");
    }
    assert!(Presence::decode(&[3, 0, 3, 0, 0]).is_err());
    // A pointer is only ever over the document the window is looking at.
    let mut away_pointer = vec![2, 0, 3, 1];
    away_pointer.extend_from_slice(Uuid::from_u128(2).as_bytes());
    away_pointer.extend_from_slice(&[0, 0, 0, 0, 0]);
    assert!(Presence::decode(&away_pointer).is_err());
    assert!(
        Presence {
            view: View::Away,
            ..here()
        }
        .encode()
        .is_err()
    );
    // Nil ids, in each place one is carried.
    assert!(
        Presence {
            view: View::Here {
                top: Uuid::nil(),
                offset: 0
            },
            ..here()
        }
        .encode()
        .is_err()
    );
    for index in [3, 24, 45, 61] {
        let mut invalid = good.clone();
        invalid[index..index + 16].fill(0);
        assert!(Presence::decode(&invalid).is_err(), "nil id at {index}");
    }
}

#[test]
fn the_largest_view_payloads_fit() {
    let cursor = Cursor::new(
        None,
        loro::ContainerID::new_root(&"a".repeat(505), loro::ContainerType::Text),
        loro::cursor::Side::Middle,
        0,
    )
    .encode();
    let endpoint = TextEndpoint::new(Uuid::from_u128(1), &cursor).unwrap();
    let text = Presence {
        selection: PresenceV1::Text {
            anchor: endpoint.clone(),
            focus: endpoint,
        },
        ..here()
    };
    assert_eq!(text.encode().unwrap().len(), 1137);
    let blocks = Presence {
        selection: PresenceV1::Blocks {
            nodes: (1..=256).map(Uuid::from_u128).collect(),
            focus: Some(Uuid::from_u128(257)),
        },
        ..here()
    };
    let encoded = blocks.encode().unwrap();
    assert_eq!(encoded.len(), 4192);
    assert_eq!(Presence::decode(&encoded).unwrap(), blocks);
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
