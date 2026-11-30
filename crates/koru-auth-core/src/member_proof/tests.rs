// SPDX-License-Identifier: MPL-2.0

//! The member read proof's frozen bytes, its closed parser and its scopes.

use super::*;

fn key() -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&[7; 32])
}

fn sign(message: &[u8]) -> [u8; 64] {
    use ed25519_dalek::Signer as _;
    key().sign(message).to_bytes()
}

fn public() -> [u8; 32] {
    key().verifying_key().to_bytes()
}

fn context() -> Context {
    Context {
        workspace: WorkspaceId::parse("00000000-0000-4000-8000-00000000000a").unwrap(),
        genesis: FactId([0x11; 32]),
        actor: Actor {
            profile: ProfileId::parse("00000000-0000-4000-8000-00000000000c").unwrap(),
            device: [0x44; 16],
            binding: BindingEvidenceId([0x55; 32]),
        },
        generation: Generation::Granted(FactId([0x33; 32])),
        claimant_endpoint: [0x66; 32],
        provider_endpoint: [0x88; 32],
        scope: Scope::Bootstrap,
        nonce: [0x77; 32],
    }
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn member_read_message_and_signature_are_frozen() {
    let context = context();
    let bytes = context.message().unwrap();
    assert_eq!(DOMAIN.len(), 36);
    assert_eq!(CONTEXT_LEN, 242);
    assert_eq!(bytes.len(), 278);
    assert_eq!(
        hex(&bytes),
        concat!(
            "6b6f72753a776f726b73706163652d6d656d6265722d726561642d70726f6f663a763100",
            "0000000000004000800000000000000a",
            "1111111111111111111111111111111111111111111111111111111111111111",
            "0000000000004000800000000000000c",
            "44444444444444444444444444444444",
            "5555555555555555555555555555555555555555555555555555555555555555",
            "01",
            "3333333333333333333333333333333333333333333333333333333333333333",
            "6666666666666666666666666666666666666666666666666666666666666666",
            "8888888888888888888888888888888888888888888888888888888888888888",
            "01",
            "7777777777777777777777777777777777777777777777777777777777777777"
        )
    );
    assert!(Context::decode(&bytes).unwrap() == context);
    let signature = sign(&bytes);
    // Independently computed with Python cryptography Ed25519 for this seed.
    assert_eq!(
        hex(&signature),
        "272be93c7d2720cb92f44ef3bce3153e1ee47cca96a88e35a1f7031447914dd0e701e62040d1913332ed86ce776620d0ab73e79c02c67005342c4b2724362603"
    );
    context.verify(&public(), &signature).unwrap();
    for field in 0..10 {
        let mut changed = context.clone();
        match field {
            0 => changed.workspace = WorkspaceId::new(),
            1 => changed.genesis.0[0] ^= 1,
            2 => changed.actor.profile = ProfileId::new(),
            3 => changed.actor.device[0] ^= 1,
            4 => changed.actor.binding.0[0] ^= 1,
            5 => changed.generation = Generation::Initial,
            6 => changed.claimant_endpoint[0] ^= 1,
            7 => changed.provider_endpoint[0] ^= 1,
            8 => changed.nonce[0] ^= 1,
            _ => changed.nonce = [0; 32],
        }
        assert!(changed.verify(&public(), &signature).is_err());
    }
}

#[test]
fn member_read_parser_is_closed_and_initial_payload_is_zero() {
    let bytes = context().message().unwrap();
    for end in 0..bytes.len() {
        assert!(Context::decode(&bytes[..end]).is_err());
    }
    let mut extra = bytes.clone();
    extra.push(0);
    assert!(Context::decode(&extra).is_err());
    let mut changed = bytes.clone();
    changed[148] = 2;
    assert!(Context::decode(&changed).is_err());
    changed = bytes.clone();
    changed[148] = 0;
    assert!(Context::decode(&changed).is_err());
    changed[149..181].fill(0);
    assert_eq!(
        Context::decode(&changed).unwrap().generation,
        Generation::Initial
    );
    changed[148] = 1;
    assert!(Context::decode(&changed).is_err());
    changed = bytes.clone();
    changed[245] = 4;
    assert!(Context::decode(&changed).is_err());
    changed = bytes.clone();
    changed[246..278].fill(0);
    assert!(Context::decode(&changed).is_err());
    changed = bytes.clone();
    changed[0] ^= 1;
    assert!(Context::decode(&changed).is_err());
}

#[test]
fn live_scope_changes_only_its_frozen_byte_and_cannot_replay_bootstrap_proof() {
    let bootstrap = context();
    let mut live = bootstrap.clone();
    live.scope = Scope::Live;
    let mut expected = bootstrap.message().unwrap();
    expected[245] = 2;
    assert_eq!(live.message().unwrap(), expected);
    assert!(Context::decode(&expected).unwrap() == live);
    let bootstrap_signature = sign(&bootstrap.message().unwrap());
    let live_signature = sign(&live.message().unwrap());
    live.verify(&public(), &live_signature).unwrap();
    assert!(live.verify(&public(), &bootstrap_signature).is_err());
    assert!(bootstrap.verify(&public(), &live_signature).is_err());
    assert_ne!(bootstrap_signature, live_signature);
}

#[test]
fn the_membership_scope_is_its_own_byte_and_no_other_scopes_proof_passes_for_it() {
    let live = {
        let mut context = context();
        context.scope = Scope::Live;
        context
    };
    let mut membership = live.clone();
    membership.scope = Scope::Membership;
    let mut expected = live.message().unwrap();
    expected[245] = 3;
    assert_eq!(membership.message().unwrap(), expected);
    assert!(Context::decode(&expected).unwrap() == membership);
    let live_signature = sign(&live.message().unwrap());
    let bootstrap_signature = sign(&context().message().unwrap());
    let membership_signature = sign(&membership.message().unwrap());
    membership.verify(&public(), &membership_signature).unwrap();
    assert!(membership.verify(&public(), &live_signature).is_err());
    assert!(membership.verify(&public(), &bootstrap_signature).is_err());
    assert!(live.verify(&public(), &membership_signature).is_err());
}
