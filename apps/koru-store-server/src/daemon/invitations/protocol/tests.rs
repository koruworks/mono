// SPDX-License-Identifier: MPL-2.0

use super::*;

#[test]
fn closed_transfer_requires_exact_request_result_and_canonical_header() {
    use koru_store_core::admission::workspace::{Closure, Decision, WorkspaceResult};
    use koru_store_core::admission::{Invitation, Mode, Target};
    let request = Request {
        invitation: Invitation {
            target: Target::Workspace(WorkspaceId::from_uuid(uuid::Uuid::from_u128(1))),
            instance: AdmissionInvitationId::from_uuid(uuid::Uuid::from_u128(2)),
            mode: Mode::OneOff,
            policy: Digest([3; 32]),
            digest: Digest([4; 32]),
            expires_at_ms: 100,
        },
        claimant: ProfileId::from_uuid(uuid::Uuid::from_u128(5)),
        effect: Digest([6; 32]),
    };
    let result = WorkspaceResult {
        request: request.clone(),
        decision: Decision::Closed {
            reason: Closure::Expired,
            membership: None,
        },
        policy: FactId([3; 32]),
        basis: vec![],
        resource_generation: 1,
        resource_transfer: koru_store_core::ids::AdmissionTransferId::from_uuid(
            uuid::Uuid::from_u128(7),
        ),
        decided_at_ms: 100,
    };
    let bytes = result.canonical().unwrap();
    let outcome = result.outcome().unwrap();
    let digest = *blake3::hash(&bytes).as_bytes();
    let frame = Message::ClosedResult {
        outcome: outcome.clone(),
        total: bytes.len() as u32,
        chunks: 1,
        digest,
    }
    .encode()
    .unwrap();
    assert_eq!(&frame[..2], &[1, 9]);
    assert_eq!(
        &frame[frame.len() - 40..frame.len() - 36],
        &(bytes.len() as u32).to_be_bytes()
    );
    assert_eq!(Message::decode(&frame).unwrap().encode().unwrap(), frame);
    let mut terminal = ClosedBuffer::new(&request, Message::decode(&frame).unwrap()).unwrap();
    assert!(terminal.push(Message::Refused(Refusal::Expired)).is_err());
    terminal
        .push(Message::AdmittedChunk {
            index: 0,
            bytes: bytes.clone(),
        })
        .unwrap();
    assert_eq!(terminal.finish().unwrap(), bytes);
    assert!(ClosedBuffer::new(&request, Message::Refused(Refusal::Expired)).is_err());
    for end in 0..frame.len() {
        assert!(Message::decode(&frame[..end]).is_err());
    }
    let mut trailing = frame.to_vec();
    trailing.push(0);
    assert!(Message::decode(&trailing).is_err());
    let mut buffer = ResultBuffer::new(bytes.len() as u32, 1, digest).unwrap();
    assert!(buffer.push(1, &bytes).is_err());
    buffer.push(0, &bytes).unwrap();
    assert!(buffer.push(0, &bytes).is_err());
    assert_eq!(
        verify_closed(&request, &outcome, &buffer.finish().unwrap()).unwrap(),
        result
    );
    let mut changed = request.clone();
    changed.effect = Digest([8; 32]);
    assert!(verify_closed(&changed, &outcome, &bytes).is_err());
    let mut changed = outcome.clone();
    changed.result_digest = Digest([8; 32]);
    assert!(verify_closed(&request, &changed, &bytes).is_err());
    let mut changed = result.clone();
    changed.policy = FactId([8; 32]);
    assert!(verify_closed_bytes(&request, &changed.canonical().unwrap()).is_err());
    let mut changed = result;
    changed.decided_at_ms = 99;
    assert!(verify_closed_bytes(&request, &changed.canonical().unwrap()).is_err());
}

#[test]
fn invitation_protocol_is_bounded_closed_and_canonical() {
    let message = Message::PreviewRequest {
        workspace: WorkspaceId::new(),
        instance: AdmissionInvitationId::new(),
        secret: InvitationSecret::from_bytes([71; 32]).unwrap(),
    };
    let frame = message.encode().unwrap();
    assert_eq!(frame.len(), 66);
    assert_eq!(
        Message::decode(&frame)
            .unwrap()
            .encode()
            .unwrap()
            .as_slice(),
        frame.as_slice()
    );
    for end in 0..frame.len() {
        assert!(Message::decode(&frame[..end]).is_err());
    }
    let mut trailing = frame.to_vec();
    trailing.push(0);
    assert!(Message::decode(&trailing).is_err());
    assert!(Message::decode(&vec![1; MAX_FRAME + 1]).is_err());
    for tag in [0, 10, 255] {
        assert!(Message::decode(&[VERSION, tag]).is_err());
    }
    assert!(Message::decode(&[2, 6, 1]).is_err());
    assert!(
        Message::Challenge {
            request: Digest([2; 32]),
            nonce: [0; 32]
        }
        .encode()
        .is_err()
    );
    for refusal in [
        Refusal::Invalid,
        Refusal::Cancelled,
        Refusal::Expired,
        Refusal::Consumed,
        Refusal::Unavailable,
        Refusal::Pending,
        Refusal::Unsupported,
    ] {
        let frame = Message::Refused(refusal).encode().unwrap();
        assert!(
            matches!(Message::decode(&frame).unwrap(), Message::Refused(reason) if reason == refusal)
        );
    }
}

#[test]
fn admitted_transfer_header_bounds_every_allocation_and_chunk() {
    assert!(
        Message::AdmittedHeader {
            total: 0,
            chunks: 0,
            digest: [1; 32]
        }
        .encode()
        .is_err()
    );
    assert!(
        Message::AdmittedHeader {
            total: MAX_RESULT as u32 + 1,
            chunks: MAX_CHUNKS as u32,
            digest: [1; 32]
        }
        .encode()
        .is_err()
    );
    assert!(
        Message::AdmittedHeader {
            total: 1,
            chunks: 2,
            digest: [1; 32]
        }
        .encode()
        .is_err()
    );
    let frame = Message::AdmittedHeader {
        total: MAX_RESULT as u32,
        chunks: MAX_CHUNKS as u32,
        digest: [1; 32],
    }
    .encode()
    .unwrap();
    assert!(Message::decode(&frame).is_ok());
    assert!(
        Message::AdmittedChunk {
            index: 0,
            bytes: vec![]
        }
        .encode()
        .is_err()
    );
    assert!(
        Message::AdmittedChunk {
            index: MAX_CHUNKS as u32,
            bytes: vec![1]
        }
        .encode()
        .is_err()
    );
    assert_eq!(
        Message::AdmittedChunk {
            index: 0,
            bytes: vec![1; CHUNK_BYTES]
        }
        .encode()
        .unwrap()
        .len(),
        MAX_FRAME
    );
}

#[test]
fn admitted_transfer_cannot_complete_partial_reordered_or_corrupt_bytes() {
    let bytes = vec![72; CHUNK_BYTES + 1];
    let digest = *blake3::hash(&bytes).as_bytes();
    let mut buffer = ResultBuffer::new(bytes.len() as u32, 2, digest).unwrap();
    assert!(buffer.push(1, &bytes[..CHUNK_BYTES]).is_err());
    assert!(buffer.push(0, &[72]).is_err());
    buffer.push(0, &bytes[..CHUNK_BYTES]).unwrap();
    assert!(buffer.push(0, &bytes[..CHUNK_BYTES]).is_err());
    buffer.push(1, &bytes[CHUNK_BYTES..]).unwrap();
    assert_eq!(buffer.finish().unwrap(), bytes);
    assert!(
        ResultBuffer::new(bytes.len() as u32, 2, digest)
            .unwrap()
            .finish()
            .is_err()
    );
    let mut corrupt = ResultBuffer::new(1, 1, [0; 32]).unwrap();
    corrupt.push(0, &[1]).unwrap();
    assert!(corrupt.finish().is_err());
}

#[test]
fn preview_summary_has_no_member_list_and_refuses_unknown_fields() {
    let summary = Summary {
        workspace: WorkspaceId::new(),
        instance: AdmissionInvitationId::new(),
        workspace_name: "Workspace".into(),
        inviter: ProfileId::new(),
        inviter_name: Some("Person".into()),
        inviter_color: None,
        role: Role::Editor,
        mode: koru_store_core::admission::Mode::OneOff,
        disclosure: Disclosure {
            history: true,
            trash: true,
        },
        expires_at_ms: 10000,
        policy: FactId([1; 32]),
        policy_digest: Digest([2; 32]),
        genesis: FactId([3; 32]),
    };
    let frame = Message::PreviewSummary(summary).encode().unwrap();
    assert!(Message::decode(&frame).is_ok());
    let mut value: serde_json::Value = serde_json::from_slice(&frame[2..]).unwrap();
    value
        .as_object_mut()
        .unwrap()
        .insert("members".into(), serde_json::json!([]));
    let mut invalid = vec![VERSION, 2];
    invalid.extend(serde_json::to_vec(&value).unwrap());
    assert!(Message::decode(&invalid).is_err());
}
