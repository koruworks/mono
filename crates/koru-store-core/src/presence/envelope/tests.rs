// SPDX-License-Identifier: MPL-2.0
use super::*;
use crate::presence::PresenceV1;

fn id(byte: u8) -> PresenceId {
    PresenceId::from_bytes([byte; 16])
}
fn metadata() -> SourceMeta {
    SourceMeta {
        workspace: WorkspaceId::from_uuid(id(3)),
        document: DocumentId::from_uuid(id(4)),
        window: id(5),
        actor: Actor {
            profile: ProfileId::from_uuid(id(6)),
            device: [7; 16],
            binding: BindingEvidenceId([8; 32]),
        },
        generation: Generation::Initial,
        endpoint: [9; 32],
        member: None,
    }
}
fn hex(text: &str) -> Vec<u8> {
    text.as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

#[test]
fn frozen_allocation_and_join_vectors() {
    let golden = hex(concat!(
        "01",
        "01010101010101010101010101010101",
        "02020202020202020202020202020202",
        "03030303030303030303030303030303",
        "04040404040404040404040404040404",
        "05050505050505050505050505050505",
        "06060606060606060606060606060606",
        "07070707070707070707070707070707",
        "0808080808080808080808080808080808080808080808080808080808080808",
        "000000000000000000000000000000000000000000000000000000000000000000",
        "0909090909090909090909090909090909090909090909090909090909090909",
        "00"
    ));
    let allocation = SourceAllocation {
        receive_owner: id(1),
        subscription: id(2),
        metadata: metadata(),
    };
    assert_eq!(golden.len(), 211);
    assert_eq!(allocation.encode().unwrap(), golden);
    assert_eq!(SourceAllocation::decode(&golden).unwrap(), allocation);
    let join = hex("0105050505050505050505050505050505");
    let first = JoinAuth {
        window: id(5),
        views: false,
        canvas: false,
    };
    assert_eq!(first.encode().unwrap(), join);
    assert_eq!(JoinAuth::decode(&join).unwrap(), first);
    assert_eq!(first.reads(), crate::presence::Reads::FirstRung);
    // W16: the same join from a window that reads the view payload.
    let mut views = join.clone();
    views[0] = 2;
    let second = JoinAuth {
        window: id(5),
        views: true,
        canvas: false,
    };
    assert_eq!(second.encode().unwrap(), views);
    assert_eq!(JoinAuth::decode(&views).unwrap(), second);
    assert_eq!(second.reads(), crate::presence::Reads::Views);
    // W17: and from one that also reads a canvas.
    let mut canvas = join.clone();
    canvas[0] = 3;
    let third = JoinAuth {
        window: id(5),
        views: true,
        canvas: true,
    };
    assert_eq!(third.encode().unwrap(), canvas);
    assert_eq!(JoinAuth::decode(&canvas).unwrap(), third);
    assert_eq!(third.reads(), crate::presence::Reads::Canvas);
    assert!(
        JoinAuth {
            views: false,
            ..third
        }
        .encode()
        .is_err(),
        "a canvas reader reads the view payload"
    );
    let mut unknown = join.clone();
    unknown[0] = 4;
    assert!(JoinAuth::decode(&unknown).is_err());
}

#[test]
fn frozen_retirement_is_not_a_sender_counter_exception() {
    let golden = hex(concat!(
        "0104",
        "01010101010101010101010101010101",
        "02020202020202020202020202020202",
        "000000000000000000000000000000000000"
    ));
    let retired = ServerObservation::Retired {
        owner: id(1),
        subscription: id(2),
    };
    assert_eq!(golden.len(), 52);
    assert_eq!(retired.encode().unwrap(), golden);
    assert_eq!(ServerObservation::decode(&golden).unwrap(), retired);
    let sender = hex(concat!(
        "0104",
        "02020202020202020202020202020202",
        "000000000000000100000000000000000000"
    ));
    let request = OwnRequest {
        subscription: id(2),
        change: OwnChange::Retire {
            sequence: 1,
            privacy: 0,
        },
    };
    assert_eq!(request.encode().unwrap(), sender);
    assert_eq!(OwnRequest::decode(&sender).unwrap(), request);
    let mut invalid = sender;
    invalid[25] = 0;
    assert!(OwnRequest::decode(&invalid).is_err());
    let mut invalid = golden;
    invalid[41] = 1;
    assert!(ServerObservation::decode(&invalid).is_err());
}

#[test]
fn frozen_live_admission_and_all_operation_roundtrips() {
    let golden = hex(concat!(
        "0112010c",
        "04040404040404040404040404040404",
        "05050505050505050505050505050505",
        "02020202020202020202020202020202",
        "01",
        "000000000000000000000000000000000000"
    ));
    let live = LiveObservation {
        document: metadata().document,
        window: id(5),
        subscription: id(2),
        operation: LiveOperation::Admit,
    };
    assert_eq!(golden.len(), 71);
    assert_eq!(live.encode().unwrap(), golden);
    assert_eq!(LiveObservation::decode(&golden).unwrap(), live);
    for change in [
        OwnChange::Update {
            sequence: 1,
            privacy: 0,
            state: PresenceV1::OnlineOnly.into(),
        },
        OwnChange::Clear {
            sequence: 2,
            privacy: 1,
        },
        OwnChange::Retire {
            sequence: 3,
            privacy: 1,
        },
    ] {
        let request = OwnRequest {
            subscription: id(2),
            change: change.clone(),
        };
        assert_eq!(
            OwnRequest::decode(&request.encode().unwrap()).unwrap(),
            request
        );
        let value = LiveObservation {
            operation: LiveOperation::Change(change),
            ..live.clone()
        };
        assert_eq!(
            LiveObservation::decode(&value.encode().unwrap()).unwrap(),
            value
        );
    }
    for value in [
        ServerObservation::Admitted {
            owner: id(1),
            subscription: id(2),
            metadata: metadata(),
        },
        ServerObservation::Update {
            owner: id(1),
            subscription: id(2),
            sequence: 1,
            privacy: 0,
            state: PresenceV1::SelectionUnavailable.into(),
        },
        ServerObservation::Clear {
            owner: id(1),
            subscription: id(2),
            sequence: 2,
            privacy: 1,
        },
    ] {
        assert_eq!(
            ServerObservation::decode(&value.encode().unwrap()).unwrap(),
            value
        );
    }
}

/// Kind 12 carries a view payload in the same frame: only the payload's own
/// first byte says version 2; the frame's prefix and fields do not move.
#[test]
fn a_view_payload_rides_the_unchanged_live_frame() {
    use crate::presence::{FollowTarget, View};
    let state = Presence {
        navigator: None,
        viewport: None,
        task_caret: None,
        selection: PresenceV1::OnlineOnly,
        view: View::Elsewhere { document: id(9) },
        pointer: None,
        following: Some(FollowTarget {
            profile: id(7),
            window: id(8),
        }),
    };
    let live = LiveObservation {
        document: metadata().document,
        window: id(5),
        subscription: id(2),
        operation: LiveOperation::Change(OwnChange::Update {
            sequence: 1,
            privacy: 0,
            state: state.clone(),
        }),
    };
    let bytes = live.encode().unwrap();
    assert_eq!(&bytes[..4], &LIVE_PREFIX);
    // prefix 4, three ids 48, op 1, counters 16, length 2: the payload at 71.
    assert_eq!(bytes[71], crate::presence::VIEW_VERSION);
    assert_eq!(bytes.len(), 71 + state.encode().unwrap().len());
    assert_eq!(LiveObservation::decode(&bytes).unwrap(), live);
}

#[test]
fn exact_appearance_maxima_and_utf8_scalar_policy() {
    let mut meta = metadata();
    meta.member = Some(MemberProfile {
        icon: None,
        name: "😀".repeat(200),
        color: Some("c".repeat(4096)),
    });
    let allocation = SourceAllocation {
        receive_owner: id(1),
        subscription: id(2),
        metadata: meta.clone(),
    };
    let bytes = allocation.encode().unwrap();
    // Without an icon the original allocation stays byte-for-byte unchanged;
    // MAX_ALLOCATION_BYTES also reserves the optional icon payload.
    assert_eq!(bytes.len(), 5112);
    assert!(bytes.len() <= MAX_ALLOCATION_BYTES);
    assert_eq!(SourceAllocation::decode(&bytes).unwrap(), allocation);
    let admitted = ServerObservation::Admitted {
        owner: id(1),
        subscription: id(2),
        metadata: meta.clone(),
    };
    assert_eq!(admitted.encode().unwrap().len(), 5131);
    meta.member.as_mut().unwrap().name.push('a');
    assert!(
        SourceAllocation {
            metadata: meta,
            ..allocation.clone()
        }
        .encode()
        .is_err()
    );
    let mut invalid = bytes.clone();
    invalid[213] = 255;
    assert!(SourceAllocation::decode(&invalid).is_err());
    let mut trailing = bytes;
    trailing.push(0);
    assert!(SourceAllocation::decode(&trailing).is_err());
}

#[test]
fn malformed_scope_generation_lengths_ops_and_trailing_data_are_refused() {
    let allocation = SourceAllocation {
        receive_owner: id(1),
        subscription: id(2),
        metadata: metadata(),
    };
    let bytes = allocation.encode().unwrap();
    let granted = SourceAllocation {
        metadata: SourceMeta {
            generation: Generation::Granted(FactId([10; 32])),
            ..metadata()
        },
        ..allocation.clone()
    };
    assert_eq!(
        SourceAllocation::decode(&granted.encode().unwrap()).unwrap(),
        granted
    );
    let mut initial_with_fact = bytes.clone();
    initial_with_fact[146] = 1;
    assert!(SourceAllocation::decode(&initial_with_fact).is_err());
    let mut granted_without_fact = bytes.clone();
    granted_without_fact[145] = 1;
    assert!(SourceAllocation::decode(&granted_without_fact).is_err());
    for start in [1, 17, 33, 49, 65, 81] {
        let mut invalid = bytes.clone();
        invalid[start..start + 16].fill(0);
        assert!(SourceAllocation::decode(&invalid).is_err());
    }
    for index in [0, 145, 210] {
        let mut invalid = bytes.clone();
        invalid[index] = 255;
        assert!(SourceAllocation::decode(&invalid).is_err());
    }
    let request = OwnRequest {
        subscription: id(2),
        change: OwnChange::Update {
            sequence: 1,
            privacy: 0,
            state: PresenceV1::OnlineOnly.into(),
        },
    };
    let bytes = request.encode().unwrap();
    for index in [0, 1, 34, 35] {
        let mut invalid = bytes.clone();
        invalid[index] = 255;
        assert!(OwnRequest::decode(&invalid).is_err());
    }
    let mut invalid = bytes;
    invalid.push(0);
    assert!(OwnRequest::decode(&invalid).is_err());
    assert!(LiveObservation::decode(&vec![0; MAX_LIVE_BYTES + 1]).is_err());
    assert!(ServerObservation::decode(&vec![0; MAX_OBSERVATION_BYTES + 1]).is_err());
}

#[test]
fn public_emoji_round_trips_without_changing_old_member_bytes() {
    let mut meta = metadata();
    meta.member = Some(MemberProfile {
        name: "Ana".into(),
        color: Some("teal".into()),
        icon: None,
    });
    let old = SourceAllocation {
        receive_owner: id(1),
        subscription: id(2),
        metadata: meta.clone(),
    };
    let old_bytes = old.encode().unwrap();
    assert_eq!(SourceAllocation::decode(&old_bytes).unwrap(), old);
    meta.member.as_mut().unwrap().icon = Some("🦊".into());
    let new = SourceAllocation {
        metadata: meta,
        ..old.clone()
    };
    let bytes = new.encode().unwrap();
    assert_eq!(SourceAllocation::decode(&bytes).unwrap(), new);
    assert!(SourceAllocation::decode(&bytes[..bytes.len() - 1]).is_err());
    assert_eq!(old.encode().unwrap(), old_bytes);
    let mut invalid = new;
    invalid.metadata.member.as_mut().unwrap().icon = Some("blob:private".into());
    assert!(invalid.encode().is_err());
}
