// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::DeviceSigningKey;

fn request() -> Request {
    Request {
        invitation: Invitation {
            target: Target::Workspace(WorkspaceId::new()),
            instance: AdmissionInvitationId::new(),
            mode: Mode::Open,
            policy: Digest([1; 32]),
            digest: Digest([2; 32]),
            expires_at_ms: 1_800_000_000_000,
        },
        claimant: ProfileId::new(),
        effect: Digest([3; 32]),
    }
}

#[test]
fn the_message_is_the_requests_canonical_bytes_and_decodes_back_exactly() {
    let request = request();
    let bytes = message(&request);
    assert_eq!(bytes, request.canonical());
    assert!(bytes.starts_with(b"koru:admission-request:v1\0"));
    assert_eq!(decode(&bytes).unwrap(), request);
    let conversation = Request {
        invitation: Invitation {
            target: Target::Conversation(ConversationId::new()),
            mode: Mode::OneOff,
            ..request.invitation.clone()
        },
        ..request.clone()
    };
    assert_eq!(decode(&message(&conversation)).unwrap(), conversation);
}

#[test]
fn anything_the_encoder_does_not_reproduce_refuses() {
    let bytes = message(&request());
    let mut cases: Vec<Vec<u8>> = vec![
        Vec::new(),
        bytes[..bytes.len() - 1].to_vec(),
        [bytes.as_slice(), &[0]].concat(),
        bytes[1..].to_vec(),
    ];
    // An unknown target kind and an unknown mode.
    let domain = domain().len();
    let mut kind = bytes.clone();
    kind[domain] = 2;
    cases.push(kind);
    let mut mode = bytes.clone();
    mode[domain + 1 + 16 + 16] = 2;
    cases.push(mode);
    // Another domain of the same length.
    let mut other = bytes.clone();
    other[5] ^= 1;
    cases.push(other);
    for case in cases {
        assert_eq!(decode(&case).unwrap_err().code(), Code::InvalidRequest);
    }
}

#[test]
fn a_proof_verifies_only_for_its_request_and_its_key() {
    let key = DeviceSigningKey::from_secret_bytes([4; 32]);
    let request = request();
    let signature = key.sign_message(&message(&request)).as_bytes().to_vec();
    verify(&key.public_key(), &request, &signature).unwrap();
    let other = DeviceSigningKey::from_secret_bytes([5; 32]);
    assert!(verify(&other.public_key(), &request, &signature).is_err());
    let mut changed = request.clone();
    changed.claimant = ProfileId::new();
    assert!(verify(&key.public_key(), &changed, &signature).is_err());
    assert!(verify(&key.public_key(), &request, &signature[..63]).is_err());
    // A signature over the bare digest is not a claim proof.
    let digest = key.sign_message(&request.digest().0).as_bytes().to_vec();
    assert!(verify(&key.public_key(), &request, &digest).is_err());
}
