// SPDX-License-Identifier: MPL-2.0

use super::*;

fn request() -> Request {
    Request {
        invitation: Invitation {
            target: Target::Workspace(WorkspaceId::from_uuid(uuid::Uuid::from_bytes([1; 16]))),
            instance: AdmissionInvitationId::from_uuid(uuid::Uuid::from_bytes([2; 16])),
            mode: Mode::OneOff,
            policy: Digest([3; 32]),
            digest: Digest([4; 32]),
            expires_at_ms: 0x0102030405060708,
        },
        claimant: ProfileId::from_uuid(uuid::Uuid::from_bytes([5; 16])),
        effect: Digest([6; 32]),
    }
}

#[test]
fn fixed_request_bytes_and_uuid_namespace_are_pinned() {
    let request = request();
    let mut expected = b"koru:admission-request:v1\0".to_vec();
    // Independent layout fixture: target tag, target UUID, invitation UUID,
    // mode, Profile UUID, policy, invitation digest, deadline, requested effect.
    expected.extend([0]);
    expected.extend([1; 16]);
    expected.extend([2; 16]);
    expected.extend([0]);
    expected.extend([5; 16]);
    expected.extend([3; 32]);
    expected.extend([4; 32]);
    expected.extend([1, 2, 3, 4, 5, 6, 7, 8]);
    expected.extend([6; 32]);
    assert_eq!(request.canonical(), expected);
    let mut conversation = request.clone();
    conversation.invitation.target =
        Target::Conversation(ConversationId::from_uuid(request.invitation.target.uuid()));
    assert_ne!(request.key(), conversation.key());
    assert_ne!(request.digest(), conversation.digest());
    assert_eq!(
        conversation.invitation.target.uuid(),
        request.invitation.target.uuid()
    );
    assert_eq!(
        ConversationId::parse(&request.invitation.target.uuid().to_string())
            .unwrap()
            .as_uuid(),
        request.invitation.target.uuid()
    );
}

#[test]
fn every_semantic_field_is_bound_but_retry_device_is_not_a_slot() {
    let base = request();
    let mutations: Vec<Box<dyn Fn(&mut Request)>> = vec![
        Box::new(|r| r.invitation.target = Target::Workspace(WorkspaceId::new())),
        Box::new(|r| r.invitation.instance = AdmissionInvitationId::new()),
        Box::new(|r| r.invitation.mode = Mode::Open),
        Box::new(|r| r.invitation.policy.0[0] ^= 1),
        Box::new(|r| r.invitation.digest.0[0] ^= 1),
        Box::new(|r| r.invitation.expires_at_ms += 1),
        Box::new(|r| r.claimant = ProfileId::new()),
        Box::new(|r| r.effect.0[0] ^= 1),
    ];
    for mutate in mutations {
        let mut changed = base.clone();
        mutate(&mut changed);
        assert_ne!(changed.digest(), base.digest());
    }
    let mut other = base.clone();
    other.claimant = ProfileId::new();
    assert_eq!(
        other.key(),
        base.key(),
        "competing OneOff claimants conflict on one slot"
    );
    other.invitation.mode = Mode::Open;
    let mut open = base;
    open.invitation.mode = Mode::Open;
    assert_ne!(open.key(), other.key());
}

#[test]
fn exact_outcome_binds_history_and_expiry_equality_refuses() {
    let request = request();
    let mut outcome = Outcome {
        request: request.clone(),
        terminal: Terminal::Completed,
        authority_generation: 7,
        decided_at_ms: request.invitation.expires_at_ms - 1,
        result_id: Digest([8; 32]),
        result_digest: Digest([9; 32]),
    };
    outcome.validate().unwrap();
    let mut expected = b"koru:admission-outcome:v1\0".to_vec();
    expected.extend(request.canonical());
    expected.extend([0]);
    expected.extend(7i64.to_be_bytes());
    expected.extend((request.invitation.expires_at_ms - 1).to_be_bytes());
    expected.extend([8; 32]);
    expected.extend([9; 32]);
    assert_eq!(outcome.canonical(), expected);
    let bytes = outcome.canonical();
    outcome.result_digest.0[0] ^= 1;
    assert_ne!(outcome.canonical(), bytes);
    outcome.decided_at_ms = request.invitation.expires_at_ms;
    assert!(outcome.validate().is_err());
    outcome.terminal = Terminal::Closed;
    outcome.validate().unwrap();
    assert_ne!(outcome.canonical(), bytes);
}

#[test]
fn generations_are_explicit_checked_and_inactive_is_not_an_allow() {
    let inactive = Coordinator::inactive(request().invitation.target);
    let transfer = AdmissionTransferId::new();
    assert!(
        Change::Fence {
            expected: inactive.clone(),
            transfer
        }
        .next()
        .is_err()
    );
    assert!(
        Change::Activate {
            expected: inactive.clone(),
            generation: 0,
            transfer
        }
        .next()
        .is_err()
    );
    let active = Change::Activate {
        expected: inactive,
        generation: 1,
        transfer,
    }
    .next()
    .unwrap();
    let fenced = Change::Fence {
        expected: active,
        transfer,
    }
    .next()
    .unwrap();
    assert!(
        Change::Activate {
            expected: fenced.clone(),
            generation: 2,
            transfer: AdmissionTransferId::new()
        }
        .next()
        .is_err()
    );
    let mut next = Change::Activate {
        expected: fenced,
        generation: 2,
        transfer,
    }
    .next()
    .unwrap();
    next.revision = i64::MAX;
    assert!(
        Change::Fence {
            expected: next,
            transfer
        }
        .next()
        .is_err()
    );
    assert!(Unavailable.verify_request(&request()).is_err());
}
