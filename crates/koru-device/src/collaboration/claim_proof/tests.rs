// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::DeviceSigningKey;
use koru_store_core::DocumentId;
use koru_store_core::admission::{Outcome, Terminal};
use koru_store_core::collaboration::{
    Action, ActivationBasis, Appearance, BindingEvidenceId, FactBody, FactId, Generation,
    GenesisBody, SignedFact, SignedGenesis,
};

fn request(claimant: ProfileId) -> Request {
    Request {
        invitation: Invitation {
            target: Target::Workspace(WorkspaceId::new()),
            instance: AdmissionInvitationId::new(),
            mode: Mode::Open,
            policy: Digest([1; 32]),
            digest: Digest([2; 32]),
            expires_at_ms: 1_800_000_000_000,
        },
        claimant,
        effect: Digest([3; 32]),
    }
}

fn actor(profile: ProfileId) -> Actor {
    Actor {
        profile,
        device: [4; 16],
        binding: BindingEvidenceId([5; 32]),
    }
}

const INVITER: [u8; 32] = [6; 32];
const SESSION: [u8; 32] = [7; 32];

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The frozen vector: fixed inputs, the exact message, and the Ed25519
/// signature a fixed key makes over it. A change to any field's place or
/// width, or to the domain, fails here.
#[test]
fn the_claim_proof_message_and_signature_are_frozen() {
    let request = Request {
        invitation: Invitation {
            target: Target::Workspace(
                WorkspaceId::parse("00000000-0000-4000-8000-00000000000a").unwrap(),
            ),
            instance: AdmissionInvitationId::parse("00000000-0000-4000-8000-00000000000b").unwrap(),
            mode: Mode::OneOff,
            policy: Digest([0x11; 32]),
            digest: Digest([0x22; 32]),
            expires_at_ms: 1_800_000_000_000,
        },
        claimant: ProfileId::parse("00000000-0000-4000-8000-00000000000c").unwrap(),
        effect: Digest([0x33; 32]),
    };
    let actor = Actor {
        profile: request.claimant,
        device: [0x44; 16],
        binding: BindingEvidenceId([0x55; 32]),
    };
    let bytes = message(&request, &actor, &[0x66; 32], &[0x77; 32]).unwrap();
    assert_eq!(bytes.len(), MESSAGE_LEN);
    assert_eq!(MESSAGE_LEN, 174);
    assert_eq!(&bytes[..30], b"koru:workspace-claim-proof:v1\0");
    assert_eq!(&bytes[30..62], &request.digest().0);
    assert_eq!(&bytes[62..78], &[0x44; 16]);
    assert_eq!(&bytes[78..110], &[0x55; 32]);
    assert_eq!(&bytes[110..142], &[0x66; 32]);
    assert_eq!(&bytes[142..174], &[0x77; 32]);
    assert_eq!(
        hex(&request.digest().0),
        "6e2691459b11a4d88b1bff4221987d42e319449daf24505356355c73d155287d"
    );
    let key = DeviceSigningKey::from_secret_bytes([7; 32]);
    assert_eq!(
        hex(key.sign_message(&bytes).as_bytes()),
        "2310f54a74e9c56f1b9769de2d2b66405d1c0ebfc804bff2bf78724ab9e8fe2b36b97332227f9a2baf5eecd31be454560323f75640cb0b24f623cf490f334103"
    );
}

#[test]
fn the_request_decodes_back_exactly_and_nothing_else_does() {
    let request = request(ProfileId::new());
    let bytes = request.canonical();
    assert_eq!(bytes.len(), request_len());
    assert_eq!(decode(&bytes).unwrap(), request);
    let conversation = Request {
        invitation: Invitation {
            target: Target::Conversation(ConversationId::new()),
            ..request.invitation.clone()
        },
        ..request.clone()
    };
    assert_eq!(decode(&conversation.canonical()).unwrap(), conversation);
    let domain = request_domain().len();
    let mut cases: Vec<Vec<u8>> = vec![
        Vec::new(),
        bytes[..bytes.len() - 1].to_vec(),
        [bytes.as_slice(), &[0]].concat(),
        bytes[1..].to_vec(),
    ];
    let mut kind = bytes.clone();
    kind[domain] = 2;
    cases.push(kind);
    let mut mode = bytes.clone();
    mode[domain + 1 + 16 + 16] = 2;
    cases.push(mode);
    let mut other = bytes.clone();
    other[5] ^= 1;
    cases.push(other);
    for case in cases {
        assert_eq!(decode(&case).unwrap_err().code(), Code::InvalidRequest);
    }
}

/// A proof verifies only for its own request, device, binding, inviter and
/// session, under its own key; the earlier form (a signature over the
/// request's canonical bytes) and a signature over the bare digest verify as
/// nothing.
#[test]
fn a_proof_is_bound_to_its_exchange() {
    let key = DeviceSigningKey::from_secret_bytes([4; 32]);
    let profile = ProfileId::new();
    let request = request(profile);
    let actor = actor(profile);
    let signature = key
        .sign_message(&message(&request, &actor, &INVITER, &SESSION).unwrap())
        .as_bytes()
        .to_vec();
    let public = key.public_key();
    verify(&public, &request, &actor, &INVITER, &SESSION, &signature).unwrap();

    let other_key = DeviceSigningKey::from_secret_bytes([5; 32]).public_key();
    assert!(verify(&other_key, &request, &actor, &INVITER, &SESSION, &signature).is_err());
    let mut changed = request.clone();
    changed.effect = Digest([9; 32]);
    assert!(verify(&public, &changed, &actor, &INVITER, &SESSION, &signature).is_err());
    let device = Actor {
        device: [8; 16],
        ..actor.clone()
    };
    assert!(verify(&public, &request, &device, &INVITER, &SESSION, &signature).is_err());
    let binding = Actor {
        binding: BindingEvidenceId([8; 32]),
        ..actor.clone()
    };
    assert!(verify(&public, &request, &binding, &INVITER, &SESSION, &signature).is_err());
    assert!(verify(&public, &request, &actor, &[8; 32], &SESSION, &signature).is_err());
    assert!(verify(&public, &request, &actor, &INVITER, &[8; 32], &signature).is_err());
    assert!(
        verify(
            &public,
            &request,
            &actor,
            &INVITER,
            &SESSION,
            &signature[..63]
        )
        .is_err()
    );

    for old in [request.canonical(), request.digest().0.to_vec()] {
        let old = key.sign_message(&old).as_bytes().to_vec();
        assert!(verify(&public, &request, &actor, &INVITER, &SESSION, &old).is_err());
    }
}

#[test]
fn a_message_needs_a_workspace_claim_by_the_actor_in_a_real_session() {
    let profile = ProfileId::new();
    let request = request(profile);
    let actor = actor(profile);
    assert!(message(&request, &actor, &INVITER, &[0; 32]).is_err());
    assert!(message(&request, &self::actor(ProfileId::new()), &INVITER, &SESSION).is_err());
    let conversation = Request {
        invitation: Invitation {
            target: Target::Conversation(ConversationId::new()),
            ..request.invitation.clone()
        },
        ..request
    };
    assert!(message(&conversation, &actor, &INVITER, &SESSION).is_err());
}

/// The domain up to and including its first NUL.
fn domain_of(bytes: &[u8]) -> &[u8] {
    &bytes[..=bytes.iter().position(|byte| *byte == 0).unwrap()]
}

/// A claim-proof message can never be taken for a governance genesis, a
/// governance fact, an admission request or an admission outcome: its domain
/// differs from each of theirs, none of their decoders accepts it, and it
/// does not decode as a request.
#[test]
fn a_claim_proof_is_no_other_record() {
    let profile = ProfileId::new();
    let request = request(profile);
    let actor = actor(profile);
    let claim = message(&request, &actor, &INVITER, &SESSION).unwrap();
    let genesis = SignedGenesis::signing_bytes(&GenesisBody {
        basis: ActivationBasis {
            workspace: WorkspaceId::new(),
            authority_id: [1; 32],
            actor: actor.clone(),
        },
        request_id: [2; 16],
        manifest: DocumentId::new(),
        governance: DocumentId::new(),
        manifest_version: vec![],
        appearance: Appearance {
            name: "Name".into(),
            icon: None,
            color: None,
        },
        initial_attachments: None,
        invitations: None,
    })
    .unwrap();
    let fact = SignedFact::signing_bytes(&FactBody {
        workspace: WorkspaceId::new(),
        governance: DocumentId::new(),
        genesis: FactId([1; 32]),
        actor: actor.clone(),
        issuer_generation: Generation::Initial,
        dependencies: Default::default(),
        action: Action::SetAppearance(Appearance {
            name: "Name".into(),
            icon: None,
            color: None,
        }),
    })
    .unwrap();
    let outcome = Outcome {
        request: request.clone(),
        terminal: Terminal::Completed,
        authority_generation: 1,
        decided_at_ms: 1,
        result_id: Digest([1; 32]),
        result_digest: Digest([2; 32]),
    }
    .canonical();
    for other in [&genesis, &fact, &request.canonical(), &outcome] {
        assert_ne!(domain_of(&claim), domain_of(other));
        assert!(!claim.starts_with(domain_of(other)));
        assert!(!other.starts_with(DOMAIN));
    }
    let json = &claim[DOMAIN.len()..];
    assert!(serde_json::from_slice::<GenesisBody>(json).is_err());
    assert!(serde_json::from_slice::<FactBody>(json).is_err());
    assert!(decode(&claim).is_err());
}

/// The claim proof's device and binding are exactly what the admission path
/// requires of the claimant beside its reference (`check_actor_reference`):
/// the actor built from the claimant's zero-edge reference passes that check,
/// its proof verifies under the key the reference names, and the endpoint the
/// network must authenticate (`check_claimant_endpoint`) is the reference's
/// own, which the binding id already commits to.
#[test]
fn a_proof_matches_the_claimants_reference() {
    use koru_store_core::collaboration::check_actor_reference;
    use koru_store_core::profile_units::binding::{BindingReference, DeviceIdentity};
    let key = DeviceSigningKey::from_secret_bytes([9; 32]);
    let profile = ProfileId::new();
    let identity = DeviceIdentity {
        device: [9; 16],
        public_key: *key.public_key().as_bytes(),
        endpoint: [10; 32],
    };
    let reference = BindingReference::device_chain(profile, identity, identity, vec![]).unwrap();
    let actor = Actor {
        profile,
        device: reference.actor().device,
        binding: reference.id().unwrap(),
    };
    check_actor_reference(&reference, &actor).unwrap();
    koru_store_core::service::check_claimant_endpoint(&reference, &[10; 32]).unwrap();
    let request = request(profile);
    let proof = key
        .sign_message(&message(&request, &actor, &INVITER, &SESSION).unwrap())
        .as_bytes()
        .to_vec();
    let named = DevicePublicKey::from_bytes(reference.actor().public_key);
    verify(&named, &request, &actor, &INVITER, &SESSION, &proof).unwrap();
}
