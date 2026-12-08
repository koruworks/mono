// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::collaboration::{Actor, BindingEvidenceId, FactBody, MemberProfile};
#[test]
fn committed_name_has_frozen_closed_vector_and_direction() {
    let workspace = WorkspaceId::from_uuid(uuid::Uuid::from_u128(1));
    let bytes = Frame::NameCommitted {
        workspace,
        genesis: FactId([2; 32]),
        fact: FactId([3; 32]),
    }
    .encode()
    .unwrap();
    let mut frozen = vec![BOOTSTRAP_VERSION, 17, 2];
    frozen.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
    frozen.extend_from_slice(&[2; 32]);
    frozen.extend_from_slice(&[3; 32]);
    assert_eq!(bytes, frozen);
    assert!(Frame::decode_for(&bytes, Direction::ToJoiner).is_ok());
    assert!(Frame::decode_for(&bytes, Direction::ToProvider).is_err());
    for end in 0..bytes.len() {
        assert!(Frame::decode(&bytes[..end]).is_err());
    }
    let mut trailing = bytes.clone();
    trailing.push(0);
    assert!(Frame::decode(&trailing).is_err());
    let mut unknown = bytes;
    unknown[2] = 3;
    assert!(Frame::decode(&unknown).is_err());
}
#[test]
fn name_submit_refuses_other_actions_and_stream_chunks_are_bounded() {
    let mut fact = SignedFact {
        body: FactBody {
            workspace: WorkspaceId::new(),
            governance: koru_store_core::DocumentId::new(),
            genesis: FactId([1; 32]),
            actor: Actor {
                profile: ProfileId::new(),
                device: [2; 16],
                binding: BindingEvidenceId([3; 32]),
            },
            issuer_generation: Generation::Initial,
            dependencies: Default::default(),
            action: Action::SetMemberProfile(MemberProfile {
                icon: None,
                name: "Person".into(),
                color: None,
            }),
        },
        signature: vec![4; 64],
    };
    let encoded = Frame::NameSubmit(fact.clone()).encode().unwrap();
    assert!(Frame::decode_for(&encoded, Direction::ToProvider).is_ok());
    assert!(Frame::decode_for(&encoded, Direction::ToJoiner).is_err());
    fact.body.action = Action::Grant {
        target: ProfileId::new(),
        role: Role::Viewer,
        expected: None,
        pin: None,
    };
    assert!(Frame::NameSubmit(fact).encode().is_err());
    let chunk = Frame::Chunk {
        cut: Digest([5; 32]),
        ordinal: 7,
        offset: 8,
        bytes: vec![6; CHUNK_BYTES],
    }
    .encode()
    .unwrap();
    assert_eq!(chunk.len(), MAX_FRAME);
    assert!(Frame::decode_for(&chunk, Direction::ToJoiner).is_ok());
    assert!(Frame::decode_for(&chunk, Direction::ToProvider).is_err());
    assert!(
        Frame::Chunk {
            cut: Digest([5; 32]),
            ordinal: 7,
            offset: 8,
            bytes: vec![6; CHUNK_BYTES + 1]
        }
        .encode()
        .is_err()
    );
    assert!(Frame::decode(&vec![1; MAX_FRAME + 1]).is_err());
}

fn index_page(entries: &serde_json::Value) -> Vec<u8> {
    let mut bytes = vec![BOOTSTRAP_VERSION, 13];
    bytes.extend_from_slice(&[7; 32]);
    bytes.extend_from_slice(koru_store_core::DocumentId::new().as_uuid().as_bytes());
    bytes.extend_from_slice(koru_store_core::DocumentId::new().as_uuid().as_bytes());
    bytes.extend_from_slice(&0u64.to_be_bytes());
    bytes.extend_from_slice(&1u64.to_be_bytes());
    bytes.extend(serde_json::to_vec(entries).unwrap());
    bytes
}

/// **A Join carries no picture or file entries** (Q68, phase 2). A sender
/// that lists one, as an older build did for every sealed picture and file
/// or to push bytes through the Join, is refused at its first index page:
/// the frame does not decode, before the joiner reserves or stages anything.
#[test]
fn an_index_page_listing_a_blob_is_refused_before_anything_is_staged() {
    let authority = serde_json::json!([{
        "identity": {"kind": "blob_authority"},
        "descriptor": null,
        "application_kind": null,
        "position": vec![9u8; 32],
    }]);
    let honest = Frame::decode_for(&index_page(&authority), Direction::ToJoiner).unwrap();
    assert!(matches!(honest, Frame::IndexPage { ref entries, .. } if entries.len() == 1));
    let blob = serde_json::json!([{
        "identity": {"kind": "blob", "hash": format!("b3:{}", blake3::hash(b"picture").to_hex())},
        "descriptor": null,
        "application_kind": null,
        "position": vec![9u8; 32],
    }]);
    assert!(Frame::decode_for(&index_page(&blob), Direction::ToJoiner).is_err());
}

/// **A copy on an older build fails to join at once.** Bootstrap frames
/// carry their own version byte, 2 since the Join stopped carrying blob
/// entries; a frame at 1 (every bootstrap frame an older build sends,
/// starting with its Begin) is refused, and an older build refuses ours the
/// same way. Invitation messages and Live sessions keep version 1.
#[test]
fn a_bootstrap_frame_from_an_older_build_is_refused() {
    assert_eq!(BOOTSTRAP_VERSION, 2);
    assert_eq!(VERSION, 1);
    let bytes = Frame::Complete {
        cut: Digest([5; 32]),
        resources: 3,
    }
    .encode()
    .unwrap();
    assert_eq!(bytes[0], BOOTSTRAP_VERSION);
    assert!(Frame::decode_for(&bytes, Direction::ToJoiner).is_ok());
    let mut older = bytes;
    older[0] = 1;
    assert!(Frame::decode(&older).is_err());
}

#[test]
fn a_bootstrap_begin_frame_is_routed_to_the_store() {
    use koru_store_core::profile_units::binding::DeviceIdentity;

    let identity = DeviceIdentity {
        device: [1; 16],
        public_key: [2; 32],
        endpoint: [3; 32],
    };
    let reference =
        BindingReference::device_chain(ProfileId::new(), identity, identity, Vec::new()).unwrap();
    let mut bytes = Frame::Begin {
        workspace: WorkspaceId::new(),
        genesis: FactId([4; 32]),
        generation: Generation::Initial,
        reference,
    }
    .encode()
    .unwrap();
    assert!(crate::is_collaborator_begin(&bytes));
    bytes[0] = 1;
    assert!(!crate::is_collaborator_begin(&bytes));
}
