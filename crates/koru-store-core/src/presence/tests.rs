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
        navigator: None,
        viewport: None,
        task_caret: None,
        selection: PresenceV1::OnlineOnly,
        view: View::Here {
            top: Uuid::from_u128(1),
            offset: -2,
        },
        pointer: Some(Pointer::Row {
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
        navigator: None,
        viewport: None,
        task_caret: None,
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

// ------------------------------------------------------------------ W17

/// A canvas view: its camera, a pointer over it, following someone.
fn on_canvas() -> Presence {
    Presence {
        navigator: None,
        viewport: None,
        task_caret: None,
        selection: PresenceV1::OnlineOnly,
        view: View::Canvas {
            center_x: -300,
            center_y: 1_500_000,
            zoom: 2500,
        },
        pointer: Some(Pointer::Canvas { x: -1, y: 70_000 }),
        following: Some(FollowTarget {
            profile: Uuid::from_u128(5),
            window: Uuid::from_u128(6),
        }),
    }
}

/// W17: a canvas view is payload version 3, exactly these bytes; a page's
/// state keeps its version-2 bytes (`frozen_view_payload_vectors`).
#[test]
fn frozen_canvas_payload_vectors() {
    // v3 | OnlineOnly | canvas x -300 y 1,500,000 zoom 2500 | pointer canvas
    // x -1 y 70,000 | following profile ..05 window ..06.
    let mut expected = vec![3, 0, 4];
    expected.extend_from_slice(&[0xff, 0xff, 0xfe, 0xd4]);
    expected.extend_from_slice(&[0x00, 0x16, 0xe3, 0x60]);
    expected.extend_from_slice(&[0x09, 0xc4]);
    expected.push(2);
    expected.extend_from_slice(&[0xff, 0xff, 0xff, 0xff]);
    expected.extend_from_slice(&[0x00, 0x01, 0x11, 0x70]);
    expected.push(1);
    expected.extend_from_slice(Uuid::from_u128(5).as_bytes());
    expected.extend_from_slice(Uuid::from_u128(6).as_bytes());
    assert_eq!(expected.len(), 55);
    assert_eq!(on_canvas().encode().unwrap(), expected);
    assert_eq!(Presence::decode(&expected).unwrap(), on_canvas());

    let bare = Presence {
        pointer: None,
        following: None,
        ..on_canvas()
    };
    let bytes = [
        3, 0, 4, 0xff, 0xff, 0xfe, 0xd4, 0x00, 0x16, 0xe3, 0x60, 0x09, 0xc4, 0, 0,
    ];
    assert_eq!(bare.encode().unwrap(), bytes);
    assert_eq!(Presence::decode(&bytes).unwrap(), bare);
    assert_eq!(
        here().encode().unwrap()[0],
        VIEW_VERSION,
        "a page is still 2"
    );
}

/// What the builds before W17 do with a canvas payload. The first rung's
/// decoder refuses it whole; W16's decoder took versions 1 and 2 only, so it
/// refuses it too, and even read as version 2 its view kind (4) is one that
/// version never had. A Store therefore sends such builds the state cut
/// down (`Presence::without_canvas`, or the first rung).
#[test]
fn builds_before_the_canvas_refuse_its_payload() {
    let bytes = on_canvas().encode().unwrap();
    assert_eq!(bytes[0], CANVAS_VERSION);
    assert!(PresenceV1::decode(&bytes).is_err());
    let mut as_version_2 = bytes.clone();
    as_version_2[0] = VIEW_VERSION;
    assert!(Presence::decode(&as_version_2).is_err());
}

/// W17: what a reader of version 2 is sent instead: the member is "away",
/// with no pointer, and keeps the selection and whom they follow; in that
/// version's bytes. Every state that is not a canvas is left as it is.
#[test]
fn without_the_canvas_a_member_on_one_is_away() {
    let cut = on_canvas().without_canvas();
    assert_eq!(cut.view, View::Away);
    assert_eq!(cut.pointer, None);
    assert_eq!(cut.following, on_canvas().following);
    assert_eq!(cut.selection, on_canvas().selection);
    let bytes = cut.encode().unwrap();
    assert_eq!(&bytes[..4], &[VIEW_VERSION, 0, 3, 0]);
    assert_eq!(Presence::decode(&bytes).unwrap(), cut);
    assert_eq!(here().without_canvas(), here());
    assert_eq!(Presence::online().without_canvas(), Presence::online());
    // With nobody followed, "away" is all that is left past the selection.
    let alone = Presence {
        following: None,
        ..on_canvas()
    }
    .without_canvas();
    assert_eq!(
        alone,
        Presence {
            view: View::Away,
            ..Presence::online()
        }
    );
}

/// W17: each version carries only its own view and pointer kinds, a canvas
/// zoom is never zero, and a pointer stands only beside the view it belongs
/// to. Undo any of the checks in `Presence::decode` and its line here reads.
#[test]
fn malformed_canvas_payloads_are_refused() {
    let good = on_canvas().encode().unwrap();
    // Version 3 without a canvas view must be version 2.
    for view in [0u8, 1, 2, 3] {
        let mut invalid = good.clone();
        invalid[2] = view;
        assert!(Presence::decode(&invalid).is_err(), "view kind {view}");
    }
    assert!(Presence::decode(&[3, 0, 3, 0, 0]).is_err());
    // A canvas view under version 2.
    assert!(Presence::decode(&[2, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 3, 0xe8, 0, 0]).is_err());
    // Zoom zero.
    let mut zero = good.clone();
    zero[11..13].fill(0);
    assert!(Presence::decode(&zero).is_err());
    assert!(
        Presence {
            view: View::Canvas {
                center_x: 0,
                center_y: 0,
                zoom: 0
            },
            ..on_canvas()
        }
        .encode()
        .is_err()
    );
    // A row pointer over a canvas, a canvas pointer over a page or nowhere.
    let mut row = good[..13].to_vec();
    row.push(1);
    row.extend_from_slice(Uuid::from_u128(2).as_bytes());
    row.extend_from_slice(&[0, 0, 0, 0, 0]);
    assert!(Presence::decode(&row).is_err());
    assert!(
        Presence {
            pointer: here().pointer,
            ..on_canvas()
        }
        .encode()
        .is_err()
    );
    let mut page = here().encode().unwrap()[..23].to_vec();
    page.push(2);
    page.extend_from_slice(&[0; 8]);
    page.push(0);
    assert!(Presence::decode(&page).is_err());
    for view in [View::Away, here().view, View::Unstated] {
        assert!(
            Presence {
                view,
                ..on_canvas()
            }
            .encode()
            .is_err(),
            "{view:?}"
        );
    }
    // Trailing and truncated.
    let mut trailing = good.clone();
    trailing.push(0);
    assert!(Presence::decode(&trailing).is_err());
    assert!(Presence::decode(&good[..good.len() - 1]).is_err());
    let mut flag = good.clone();
    flag[13] = 3;
    assert!(Presence::decode(&flag).is_err());
}

#[test]
fn surface_pointer_wire_vectors_are_bounded_to_a_current_document_view() {
    for mut state in [here(), on_canvas()] {
        state.pointer = Some(Pointer::Surface {
            x: 0x1234,
            y: 0xabcd,
        });
        state.following = None;
        let bytes = state.encode().unwrap();
        let pointer_at = if state.is_canvas() { 13 } else { 23 };
        assert_eq!(&bytes[pointer_at..], &[3, 0x12, 0x34, 0xab, 0xcd, 0]);
        assert_eq!(Presence::decode(&bytes).unwrap(), state);
        assert!(Presence::decode(&bytes[..bytes.len() - 1]).is_err());
        let mut unknown = bytes.clone();
        unknown[pointer_at] = 4;
        assert!(Presence::decode(&unknown).is_err());
        assert!(state.first_rung().pointer.is_none());
    }
    for view in [
        View::Unstated,
        View::Away,
        View::Elsewhere {
            document: Uuid::from_u128(9),
        },
    ] {
        let state = Presence {
            view,
            pointer: Some(Pointer::Surface { x: 0, y: u16::MAX }),
            ..here()
        };
        assert!(state.encode().is_err());
    }
    // Hand-crafted payloads cannot attach surface coordinates to an Away view.
    assert!(Presence::decode(&[2, 0, 3, 3, 0, 0, 0, 0, 0]).is_err());
}

#[test]
fn actual_navigator_round_trips_independently_of_document_content() {
    for base in [here(), on_canvas()] {
        for navigator in [
            Navigator::Documents,
            Navigator::Files,
            Navigator::Tasks,
            Navigator::Chats,
            Navigator::Home,
            Navigator::Agents,
            Navigator::Artifacts,
            Navigator::Canvases,
            Navigator::Socials,
        ] {
            let mut state = base.clone();
            state.navigator = Some(navigator);
            let bytes = state.encode().unwrap();
            assert_eq!(bytes[0], NAVIGATOR_VERSION);
            assert_eq!(Presence::decode(&bytes).unwrap(), state);
            assert!(state.read_as(Reads::FirstRung).navigator.is_none());
            assert!(state.read_as(Reads::Views).navigator.is_none());
            assert_eq!(state.read_as(Reads::Canvas), state);
            assert!(Presence::decode(&bytes[..bytes.len() - 1]).is_err());
            let mut unknown = bytes.clone();
            *unknown.last_mut().unwrap() = 10;
            assert!(Presence::decode(&unknown).is_err());
            let mut trailing = bytes;
            trailing.push(0);
            assert!(Presence::decode(&trailing).is_err());
            for view in [View::Unstated] {
                state.view = view;
                state.pointer = None;
                assert!(state.encode().is_err());
            }
        }
    }
    // A workspace can announce its section without identifying private content.
    for view in [
        View::Away,
        View::Elsewhere {
            document: Uuid::from_u128(9),
        },
    ] {
        let state = Presence {
            view,
            navigator: Some(Navigator::Documents),
            ..Presence::online()
        };
        assert_eq!(Presence::decode(&state.encode().unwrap()).unwrap(), state);
        assert_eq!(state.selection, PresenceV1::OnlineOnly);
        assert_eq!(state.pointer, None);
    }
}

#[test]
fn task_list_destination_roundtrips_without_document_selection() {
    let state = Presence {
        view: View::TaskList {
            list: Uuid::from_u128(42),
        },
        following: Some(FollowTarget {
            profile: Uuid::from_u128(7),
            window: Uuid::from_u128(8),
        }),
        ..Presence::online()
    };
    let bytes = state.encode().unwrap();
    assert_eq!(bytes[0], TASK_LIST_VERSION);
    assert_eq!(Presence::decode(&bytes).unwrap(), state);
    assert_eq!(state.read_as(Reads::Views).view, View::Away);
    for version in [VERSION, VIEW_VERSION, CANVAS_VERSION, NAVIGATOR_VERSION] {
        let mut malformed = bytes.clone();
        malformed[0] = version;
        assert!(Presence::decode(&malformed).is_err());
    }
    for end in 0..bytes.len() {
        assert!(Presence::decode(&bytes[..end]).is_err());
    }
    let mut malformed = bytes;
    malformed.push(0);
    assert!(Presence::decode(&malformed).is_err());
    assert!(
        Presence {
            view: View::TaskList { list: Uuid::nil() },
            ..state.clone()
        }
        .encode()
        .is_err()
    );
    assert!(
        Presence {
            selection: PresenceV1::SelectionUnavailable,
            ..state.clone()
        }
        .encode()
        .is_err()
    );
    let surface = Presence {
        pointer: Some(Pointer::Surface { x: 1, y: 2 }),
        ..state.clone()
    };
    assert_eq!(surface.encode().unwrap()[0], SURFACE_VERSION);
    assert_eq!(
        Presence::decode(&surface.encode().unwrap()).unwrap(),
        surface
    );
    let with_sidebar = Presence {
        navigator: Some(Navigator::Files),
        ..state
    };
    assert_eq!(
        Presence::decode(&with_sidebar.encode().unwrap()).unwrap(),
        with_sidebar
    );
}

#[test]
fn built_in_task_destinations_are_bounded_and_roundtrip() {
    for bucket in [
        TaskBucket::Today,
        TaskBucket::Next,
        TaskBucket::Upcoming,
        TaskBucket::Later,
        TaskBucket::Completed,
    ] {
        let state = Presence {
            view: View::TaskBucket { bucket },
            ..Presence::online()
        };
        let bytes = state.encode().unwrap();
        assert_eq!(bytes, vec![TASK_LIST_VERSION, 0, 6, bucket as u8, 0, 0]);
        assert_eq!(Presence::decode(&bytes).unwrap(), state);
        for end in 0..bytes.len() {
            assert!(Presence::decode(&bytes[..end]).is_err());
        }
        assert!(
            Presence {
                selection: PresenceV1::SelectionUnavailable,
                ..state.clone()
            }
            .encode()
            .is_err()
        );
        let surface = Presence {
            pointer: Some(Pointer::Surface { x: 0, y: 0 }),
            ..state
        };
        assert_eq!(
            Presence::decode(&surface.encode().unwrap()).unwrap(),
            surface
        );
    }
    for unknown in [0, 6, 255] {
        assert!(Presence::decode(&[TASK_LIST_VERSION, 0, 6, unknown, 0, 0]).is_err());
    }
}

#[test]
fn region_pointer_messages_round_trip_and_reject_invalid_destinations() {
    let node = Uuid::from_u128(12);
    for pointer in [
        Pointer::Text {
            node,
            byte: 123,
            downstream: true,
            x: -64,
            y: 320,
        },
        Pointer::Picture {
            node,
            x: 16384,
            y: 49151,
        },
        Pointer::Whitespace {
            before: Some(node),
            after: Some(node),
            x: 49151,
            y: 32768,
        },
        Pointer::Whitespace {
            before: Some(node),
            after: Some(Uuid::from_u128(13)),
            x: -2048,
            y: 12345,
        },
        Pointer::Whitespace {
            before: Some(node),
            after: None,
            x: 49151,
            y: 900 * 64,
        },
        Pointer::Whitespace {
            before: None,
            after: Some(node),
            x: 49151,
            y: -900 * 64,
        },
        Pointer::Sidebar {
            navigator: Navigator::Documents,
            node: Some(node),
            x: 12,
            y: 34,
        },
        Pointer::Sidebar {
            navigator: Navigator::Tasks,
            node: None,
            x: 12,
            y: 34,
        },
    ] {
        let state = Presence {
            pointer: Some(pointer),
            ..here()
        };
        let bytes = state.encode().unwrap();
        assert_eq!(Presence::decode(&bytes).unwrap(), state);
        assert!(Presence::decode(&bytes[..bytes.len() - 1]).is_err());
        let mut trailing = bytes;
        trailing.push(0);
        assert!(Presence::decode(&trailing).is_err());
    }
    let sidebar = Presence {
        view: View::Away,
        pointer: Some(Pointer::Sidebar {
            navigator: Navigator::Documents,
            node: None,
            x: 0,
            y: u16::MAX,
        }),
        ..Presence::online()
    };
    assert_eq!(
        Presence::decode(&sidebar.encode().unwrap()).unwrap(),
        sidebar
    );
    assert!(
        Presence {
            view: View::Unstated,
            ..sidebar.clone()
        }
        .encode()
        .is_err()
    );
    assert!(
        Presence {
            pointer: Some(Pointer::Sidebar {
                navigator: Navigator::Chats,
                node: None,
                x: 0,
                y: 0
            }),
            ..sidebar
        }
        .encode()
        .is_err()
    );
    assert!(
        Presence {
            pointer: Some(Pointer::Text {
                node: Uuid::nil(),
                byte: 0,
                downstream: false,
                x: 0,
                y: 0
            }),
            ..here()
        }
        .encode()
        .is_err()
    );
}

#[test]
fn whitespace_requires_a_real_document_anchor() {
    for (before, after) in [
        (None, None),
        (Some(Uuid::nil()), None),
        (None, Some(Uuid::nil())),
    ] {
        assert!(
            Presence {
                pointer: Some(Pointer::Whitespace {
                    before,
                    after,
                    x: 0,
                    y: 0
                }),
                ..here()
            }
            .encode()
            .is_err()
        );
    }
    let value = Presence {
        pointer: Some(Pointer::Whitespace {
            before: Some(Uuid::from_u128(12)),
            after: None,
            x: 0,
            y: 900 * 64,
        }),
        ..here()
    };
    assert!(
        Presence {
            view: View::Away,
            ..value.clone()
        }
        .encode()
        .is_err()
    );
    let bytes = value.encode().unwrap();
    for end in 0..bytes.len() {
        assert!(Presence::decode(&bytes[..end]).is_err());
    }
}

#[test]
fn media_destinations_roundtrip_and_reject_partial_or_nil_identifiers() {
    for node in [None, Some(Uuid::from_u128(8))] {
        for navigator in [None, Some(Navigator::Files), Some(Navigator::Documents)] {
            let state = Presence {
                view: View::Media {
                    document: Uuid::from_u128(7),
                    node,
                },
                navigator,
                ..Presence::online()
            };
            let bytes = state.encode().unwrap();
            assert_eq!(bytes[0], MEDIA_VERSION);
            assert_eq!(Presence::decode(&bytes).unwrap(), state);
            for end in 0..bytes.len() {
                assert!(Presence::decode(&bytes[..end]).is_err());
            }
            let mut trailing = bytes.clone();
            trailing.push(0);
            assert!(Presence::decode(&trailing).is_err());
            assert!(
                Presence {
                    selection: PresenceV1::SelectionUnavailable,
                    ..state.clone()
                }
                .encode()
                .is_err()
            );
            assert!(
                Presence {
                    view: View::Media {
                        document: Uuid::nil(),
                        node
                    },
                    ..state.clone()
                }
                .encode()
                .is_err()
            );
            assert!(
                Presence {
                    view: View::Media {
                        document: Uuid::from_u128(7),
                        node: Some(Uuid::nil())
                    },
                    ..state
                }
                .encode()
                .is_err()
            );
        }
    }
}

#[test]
fn task_and_media_viewports_round_trip_and_reject_cross_surface_payloads() {
    let id = Uuid::from_u128(42);
    for (view, pointer, viewport) in [
        (
            View::TaskBucket {
                bucket: TaskBucket::Today,
            },
            Pointer::Task {
                document: id,
                node: id,
                x: 123,
                y: 456,
            },
            SurfaceViewport::Tasks {
                top: Some((id, id)),
                offset: -125,
            },
        ),
        (
            View::Media {
                document: id,
                node: None,
            },
            Pointer::Media {
                x: -100,
                y: 750_000,
            },
            SurfaceViewport::Media {
                x: 500_000,
                y: 750_000,
                zoom: 4770,
            },
        ),
    ] {
        let state = Presence {
            view,
            pointer: Some(pointer),
            viewport: Some(viewport),
            navigator: Some(Navigator::Tasks),
            ..Presence::online()
        };
        let bytes = state.encode().unwrap();
        assert_eq!(bytes[0], SURFACE_VERSION);
        assert_eq!(Presence::decode(&bytes).unwrap(), state);
        for end in 0..bytes.len() {
            assert!(Presence::decode(&bytes[..end]).is_err());
        }
        assert!(
            Presence {
                view: View::Away,
                ..state.clone()
            }
            .encode()
            .is_err()
        );
        assert_eq!(state.without_canvas().viewport, None);
    }
    assert!(
        Presence {
            view: View::Media {
                document: id,
                node: None
            },
            viewport: Some(SurfaceViewport::Media {
                x: 0,
                y: 0,
                zoom: 0
            }),
            ..Presence::online()
        }
        .encode()
        .is_err()
    );
}

#[test]
fn task_carets_and_landmarks_round_trip_without_text_and_reject_invalid_views() {
    let id = Uuid::from_u128(42);
    for task in [None, Some((id, id))] {
        for part in [0, 1, 2, 16, 18, 19] {
            let state = Presence {
                view: View::TaskBucket {
                    bucket: TaskBucket::Today,
                },
                navigator: Some(Navigator::Tasks),
                pointer: Some(Pointer::TaskPart {
                    document: id,
                    node: id,
                    part,
                    x: -250_000,
                    y: 32768,
                }),
                viewport: Some(SurfaceViewport::Tasks {
                    top: Some((id, id)),
                    offset: 0,
                }),
                task_caret: Some(TaskCaret { task, x: 4_000_000 }),
                ..Presence::online()
            };
            let bytes = state.encode().unwrap();
            assert_eq!(bytes[0], TASK_CARET_VERSION);
            assert_eq!(Presence::decode(&bytes).unwrap(), state);
            for end in 0..bytes.len() {
                assert!(Presence::decode(&bytes[..end]).is_err());
            }
            let mut trailing = bytes;
            trailing.push(0);
            assert!(Presence::decode(&trailing).is_err());
            assert!(state.first_rung().task_caret.is_none());
            assert!(state.without_canvas().task_caret.is_none());
            assert!(
                Presence {
                    view: View::Away,
                    ..state.clone()
                }
                .encode()
                .is_err()
            );
            assert!(
                Presence {
                    task_caret: Some(TaskCaret {
                        task: Some((id, Uuid::nil())),
                        x: 0
                    }),
                    ..state.clone()
                }
                .encode()
                .is_err()
            );
            assert!(
                Presence {
                    pointer: Some(Pointer::TaskPart {
                        document: id,
                        node: id,
                        part: 255,
                        x: 0,
                        y: 0
                    }),
                    ..state
                }
                .encode()
                .is_err()
            );
        }
    }
    let capture = Presence {
        view: View::TaskBucket {
            bucket: TaskBucket::Today,
        },
        task_caret: Some(TaskCaret { task: None, x: 0 }),
        ..Presence::online()
    };
    assert_eq!(
        capture.encode().unwrap().len(),
        14,
        "only a field identifier and geometry, never draft text"
    );
}
