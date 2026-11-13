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
    let mut frozen = vec![1, 17, 2];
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
