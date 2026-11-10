// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::ids::AdmissionInvitationId;
use crate::{ProfileId, WorkspaceId};

fn request(expires_at_ms: i64) -> Request {
    Request {
        invitation: Invitation {
            target: Target::Workspace(WorkspaceId::from_uuid(uuid::Uuid::from_u128(1))),
            instance: AdmissionInvitationId::from_uuid(uuid::Uuid::from_u128(2)),
            mode: Mode::OneOff,
            policy: Digest([3; 32]),
            digest: Digest([4; 32]),
            expires_at_ms,
        },
        claimant: ProfileId::from_uuid(uuid::Uuid::from_u128(5)),
        effect: Digest([6; 32]),
    }
}
fn fence() -> ResourceFence {
    ResourceFence {
        target: Target::Workspace(WorkspaceId::from_uuid(uuid::Uuid::from_u128(1))),
        generation: 3,
        revision: 1,
        status: Status::Active,
        transfer: Some(AdmissionTransferId::from_uuid(uuid::Uuid::from_u128(9))),
    }
}
fn commit(plan: Plan, expires_at_ms: i64) -> AdmissionCommit {
    AdmissionCommit {
        request: request(expires_at_ms),
        policy: FactId([3; 32]),
        designation: Designation {
            generation: 3,
            transfer: AdmissionTransferId::from_uuid(uuid::Uuid::from_u128(9)),
        },
        governance: crate::DocumentId::from_uuid(uuid::Uuid::from_u128(7)),
        basis: loro::VersionVector::default(),
        plan,
    }
}

#[test]
fn closures_decide_cancellation_then_strict_deadline_then_membership() {
    let member = Some(Generation::Initial);
    let cases = [
        (Closure::Cancelled, 200, Some(Closure::Cancelled)),
        (Closure::AlreadyMember, 99, Some(Closure::AlreadyMember)),
        // Equality refuses: a deadline decision becomes the expiry closure.
        (Closure::AlreadyMember, 100, Some(Closure::Expired)),
        (Closure::Expired, 100, Some(Closure::Expired)),
        // Prepared as expired, but authority time now disagrees: retry.
        (Closure::Expired, 99, None),
    ];
    for (reason, now, expected) in cases {
        let decided = commit(Plan::Close(reason, member), 100).decide(now, &fence());
        match expected {
            Some(expected) => {
                let result = decided.unwrap();
                assert!(matches!(
                    result.decision,
                    Decision::Closed { reason, .. } if reason == expected
                ));
                assert_eq!(result.decided_at_ms, now);
                assert_eq!(result.resource_generation, 3);
                assert_eq!(result.outcome().unwrap().terminal, Terminal::Closed);
            }
            None => assert_eq!(decided.unwrap_err().code(), Code::IdempotencyConflict),
        }
    }
}

#[test]
fn retained_bytes_are_strict_and_bind_every_envelope_field() {
    let result = commit(
        Plan::Close(Closure::AlreadyMember, Some(Generation::Initial)),
        100,
    )
    .decide(50, &fence())
    .unwrap();
    let bytes = result.canonical().unwrap();
    assert_eq!(WorkspaceResult::decode(&bytes).unwrap(), result);
    let outcome = result.outcome().unwrap();
    assert_eq!(
        outcome.result_digest,
        Digest(*blake3::hash(&bytes).as_bytes())
    );
    assert_eq!(
        outcome.result_id,
        WorkspaceResult::result_id(&result.request)
    );
    // Re-encoding must be byte-exact: whitespace or a foreign domain refuses.
    let mut spaced = bytes.clone();
    spaced.push(b' ');
    assert!(WorkspaceResult::decode(&spaced).is_err());
    assert!(WorkspaceResult::decode(&bytes[1..]).is_err());
    // Another device, request ID or redeemer generation names the same slot;
    // another claimant on Open, or another invitation, does not.
    let mut open = result.request.clone();
    open.invitation.mode = Mode::Open;
    assert_ne!(
        WorkspaceResult::result_id(&open),
        WorkspaceResult::result_id(&result.request)
    );
    let probe = OutcomeProbe::new(
        WorkspaceId::from_uuid(uuid::Uuid::from_u128(1)),
        Box::new(move |_| Ok(Some(bytes))),
    );
    let observation = probe.observe(&outcome).unwrap();
    assert!(observation.matches(&outcome));
    let mut later = outcome.clone();
    later.decided_at_ms += 1;
    assert!(!observation.matches(&later));
    for altered in 0..3 {
        let mut changed = outcome.clone();
        match altered {
            0 => changed.authority_generation += 1,
            1 => changed.result_digest.0[0] ^= 1,
            _ => changed.request.effect.0[0] ^= 1,
        }
        let bytes = result.canonical().unwrap();
        let probe = OutcomeProbe::new(
            WorkspaceId::from_uuid(uuid::Uuid::from_u128(1)),
            Box::new(move |_| Ok(Some(bytes))),
        );
        assert!(probe.observe(&changed).is_err(), "field {altered}");
    }
    let missing = OutcomeProbe::new(
        WorkspaceId::from_uuid(uuid::Uuid::from_u128(1)),
        Box::new(|_| Ok(None)),
    );
    assert!(missing.observe(&outcome).is_err(), "absence never proves");
    let busy = OutcomeProbe::new(
        WorkspaceId::from_uuid(uuid::Uuid::from_u128(1)),
        Box::new(|_| Err(Error::bare(Code::StorageFailed))),
    );
    assert!(busy.observe(&outcome).is_err());
}

#[test]
fn conversation_targets_and_absent_providers_refuse() {
    let mut conversation = request(100);
    conversation.invitation.target = Target::Conversation(crate::ids::ConversationId::from_uuid(
        uuid::Uuid::from_u128(1),
    ));
    let result = WorkspaceResult {
        request: conversation,
        decision: Decision::Closed {
            reason: Closure::Expired,
            membership: None,
        },
        policy: FactId([3; 32]),
        basis: vec![],
        resource_generation: 1,
        resource_transfer: AdmissionTransferId::new(),
        decided_at_ms: 1,
    };
    assert!(result.outcome().is_err());
    assert!(
        Unavailable
            .with_batch(Target::Workspace(WorkspaceId::new()), &[], &mut || Ok(()))
            .is_err()
    );
    assert!(CurrentEvidence::now_ms(&Unavailable).is_err());
}
