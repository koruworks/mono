// SPDX-License-Identifier: MPL-2.0

//! Every frame round-trips through one canonical encoding, and nothing else
//! decodes.

use super::*;
use koru_auth_core::governance::Actor;
use koru_auth_core::governance::fixtures::{profile, reference};

fn context(scope: Scope) -> Context {
    Context {
        workspace: WorkspaceId::from_uuid(uuid::Uuid::from_u128(10)),
        genesis: FactId([1; 32]),
        actor: Actor {
            profile: profile(1),
            device: [1; 16],
            binding: reference(1).id().unwrap(),
        },
        generation: Generation::Initial,
        claimant_endpoint: [2; 32],
        provider_endpoint: [3; 32],
        scope,
        nonce: [4; 32],
    }
}

fn frames() -> Vec<Frame> {
    let transfer = TransferId::of_payload(b"payload");
    vec![
        Frame::Begin {
            workspace: WorkspaceId::from_uuid(uuid::Uuid::from_u128(10)),
            genesis: FactId([1; 32]),
            generation: Generation::Granted(FactId([5; 32])),
            reference: reference(2),
            nonce: [6; 32],
        },
        Frame::Challenge {
            initiator: context(Scope::Membership),
            provider: context(Scope::Membership),
            reference: reference(1),
            signature: [7; 64],
        },
        Frame::Proof([8; 64]),
        Frame::Ready,
        Frame::Have {
            cut: GovernanceCut::from_bytes([9; 32]).unwrap(),
            facts: vec![FactId([1; 32]), FactId([2; 32])],
        },
        Frame::Header {
            transfer,
            total: 100,
            facts: 2,
            references: 1,
            terminal: None,
        },
        Frame::Header {
            transfer,
            total: 100,
            facts: 2,
            references: 1,
            terminal: Some(Terminal {
                mode: TerminalMode::RecipientRemoved,
                profile: profile(2),
                generation: Generation::Granted(FactId([5; 32])),
                loss: FactId([3; 32]),
            }),
        },
        Frame::Chunk {
            transfer,
            offset: 0,
            bytes: vec![1, 2, 3],
        },
        Frame::Accepted { transfer },
        Frame::Unavailable {
            reason: Reason::PayloadRefused,
            transfer: Some(transfer),
        },
        Frame::Unavailable {
            reason: Reason::AuthorityChanged,
            transfer: None,
        },
    ]
}

#[test]
fn every_frame_round_trips_exactly() {
    for frame in frames() {
        let bytes = frame.encode().unwrap();
        assert_eq!(&bytes[..3], &[COMMON_VERSION, FAMILY, VERSION]);
        assert_eq!(Frame::decode(&bytes).unwrap().encode().unwrap(), bytes);
    }
}

#[test]
fn a_begin_is_recognized_by_its_first_four_bytes_and_nothing_else_is() {
    let begin = frames().remove(0).encode().unwrap();
    assert!(crate::peer::is_begin(&begin));
    assert!(!crate::peer::is_begin(&Frame::Ready.encode().unwrap()));
    // Another family on the same channel (Live is 18, attachments 19).
    let mut live = begin.clone();
    live[1] = 18;
    assert!(!crate::peer::is_begin(&live));
}

#[test]
fn trailing_truncated_or_other_family_bytes_refuse() {
    for frame in frames() {
        let bytes = frame.encode().unwrap();
        // A chunk's bytes run to the end of its frame, so a shorter one is
        // still a chunk; every other frame is fixed by its own fields.
        let truncated = if matches!(frame, Frame::Chunk { .. }) {
            0..bytes.len() - 3
        } else {
            0..bytes.len()
        };
        for end in truncated {
            assert!(Frame::decode(&bytes[..end]).is_err(), "{end}");
        }
        if !matches!(frame, Frame::Chunk { .. }) {
            let mut longer = bytes.clone();
            longer.push(0);
            assert!(Frame::decode(&longer).is_err());
        }
        let mut other = bytes;
        other[1] = 18;
        assert!(Frame::decode(&other).is_err());
    }
}

#[test]
fn a_proof_context_of_another_scope_is_not_a_membership_frame() {
    for scope in [Scope::Live, Scope::Bootstrap] {
        assert_eq!(
            Frame::Challenge {
                initiator: context(scope),
                provider: context(Scope::Membership),
                reference: reference(1),
                signature: [7; 64],
            }
            .encode()
            .err(),
            Some(Malformed)
        );
    }
}

#[test]
fn bounds_hold_both_ways() {
    let transfer = TransferId::of_payload(b"payload");
    assert!(
        Frame::Header {
            transfer,
            total: (MAX_UNIT_BYTES + 1) as u32,
            facts: 1,
            references: 1,
            terminal: None,
        }
        .encode()
        .is_err()
    );
    assert!(
        Frame::Chunk {
            transfer,
            offset: 0,
            bytes: vec![0; CHUNK_BYTES + 1],
        }
        .encode()
        .is_err()
    );
    assert!(
        Frame::Have {
            cut: GovernanceCut::from_bytes([9; 32]).unwrap(),
            facts: vec![FactId([2; 32]), FactId([1; 32])],
        }
        .encode()
        .is_err(),
        "fact ids in order, each once"
    );
}
