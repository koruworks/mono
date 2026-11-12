// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::{
    DeviceId, DeviceSigningKey, ProfileGrantV1, RecordId, RelationshipId, ReplicationEndpointId,
    RevocationV1, TrustRelationshipV1,
};
use ed25519_dalek::{Signer as _, SigningKey};
use std::collections::BTreeMap;

/// The three binding reference v2 vectors, from fixed seeds: Profile sixteen
/// `0x03`; origin device A = device sixteen `0x04`, the signing key of seed
/// `[0x22; 32]`, endpoint `[0x33; 32]` (the device of the vouch brief's
/// vectors); device B = sixteen `0x05`, seed `[0x44; 32]`, endpoint
/// `[0x55; 32]`; the edge A to B = relationship sixteen `0x06`, forward
/// (A to B) Profile grant sixteen `0x07`, reverse Profile grant sixteen
/// `0x08`; the statement = the vouch brief's (service seed `[0x11; 32]`,
/// statement id sixteen `0x01`, issued at 1,700,000,000,000), so its 237
/// bytes are `koru-device`'s frozen `VOUCH_HEX`.
///
/// **Produced independently** with Python 3.13 and `cryptography` 42.0.8, by
/// concatenating the fields from the layout table in `binding.rs` and signing
/// the statement's 173-byte prefix, not with this codec. They are frozen: a
/// change here is a change of the stored format.
///
/// Kind 1, zero edges: A is the origin device and the actor.
const ORIGIN_HEX: &str = "6b6f72753a6f776e2d70726f66696c652d62696e64696e673a763200010303030303030303030303030303030304040404040404040404040404040404a09aa5f47a6759802ff955f8dc2d2a14a5c99d23be97f864127ff9383455a4f0333333333333333333333333333333333333333333333333333333333333333304040404040404040404040404040404a09aa5f47a6759802ff955f8dc2d2a14a5c99d23be97f864127ff9383455a4f0333333333333333333333333333333333333333333333333333333333333333300";
/// Kind 1, one edge: B linked from origin device A.
const CHAIN_HEX: &str = "6b6f72753a6f776e2d70726f66696c652d62696e64696e673a763200010303030303030303030303030303030305050505050505050505050505050505d759793bbc13a2819a827c76adb6fba8a49aee007f49f2d0992d99b825ad2c48555555555555555555555555555555555555555555555555555555555555555504040404040404040404040404040404a09aa5f47a6759802ff955f8dc2d2a14a5c99d23be97f864127ff9383455a4f03333333333333333333333333333333333333333333333333333333333333333010101060606060606060606060606060606060707070707070707070707070707070708080808080808080808080808080808";
/// Kind 2: A vouched for by the account.
const VOUCHED_HEX: &str = "6b6f72753a6f776e2d70726f66696c652d62696e64696e673a763200020303030303030303030303030303030304040404040404040404040404040404a09aa5f47a6759802ff955f8dc2d2a14a5c99d23be97f864127ff9383455a4f033333333333333333333333333333333333333333333333333333333333333336b6f72753a6465766963652d766f7563683a763100010101010101010101010101010101010303030303030303030303030303030304040404040404040404040404040404a09aa5f47a6759802ff955f8dc2d2a14a5c99d23be97f864127ff9383455a4f033333333333333333333333333333333333333333333333333333333333333330000018bcfe56800d04ab232742bb4ab3a1368bd4615e4e6d0224ab71a016baf8520a332c97787371f3a5c844dd4f11c797dc90cf3f7e547680c75fd984eafbdac73d5d6c58126633bf304509f3174d7ac0c4b88050adcbfc1832ddfd230e2baa2153f5073bb7702";
/// Public key of seed `[0x11; 32]`, the service.
const SERVICE_PUBLIC_HEX: &str = "d04ab232742bb4ab3a1368bd4615e4e6d0224ab71a016baf8520a332c9778737";
const AT: i64 = 1_700_000_000_000;

struct Fixture {
    anchor: OwnProfileAnchor,
    /// Kind 1 with one edge, A to B.
    reference: BindingReference,
    view: TrustView,
    key: DeviceSigningKey,
    b_key: DeviceSigningKey,
}

impl Fixture {
    fn root(&self) -> BindingRoot<'static> {
        BindingRoot::Device(self.anchor)
    }
}

struct Ids {
    profile: ProfileId,
    a: DeviceId,
    b: DeviceId,
    relationship: RelationshipId,
    forward: RecordId,
    reverse: RecordId,
}

fn id(byte: u8) -> uuid::Uuid {
    uuid::Uuid::from_bytes([byte; 16])
}

fn frozen_ids() -> Ids {
    Ids {
        profile: ProfileId::from_uuid(id(0x03)),
        a: DeviceId::from_uuid(id(0x04)),
        b: DeviceId::from_uuid(id(0x05)),
        relationship: RelationshipId::from_uuid(id(0x06)),
        forward: RecordId::from_uuid(id(0x07)),
        reverse: RecordId::from_uuid(id(0x08)),
    }
}

fn random_ids() -> Ids {
    Ids {
        profile: ProfileId::new(),
        a: DeviceId::new(),
        b: DeviceId::new(),
        relationship: RelationshipId::new(),
        forward: RecordId::new(),
        reverse: RecordId::new(),
    }
}

fn fixture() -> Fixture {
    fixture_with(random_ids())
}

fn fixture_with(ids: Ids) -> Fixture {
    let a_key = DeviceSigningKey::from_secret_bytes([0x22; 32]);
    let b_key = DeviceSigningKey::from_secret_bytes([0x44; 32]);
    let a = DeviceDescriptorV1::new(
        ids.a,
        "A".into(),
        &a_key,
        ReplicationEndpointId::from_bytes([0x33; 32]),
        1,
    );
    let b = DeviceDescriptorV1::new(
        ids.b,
        "B".into(),
        &b_key,
        ReplicationEndpointId::from_bytes([0x55; 32]),
        2,
    );
    let profile = ids.profile;
    let relationship = TrustRelationshipV1::sign(
        ids.relationship,
        a.clone(),
        b.clone(),
        [5; 32],
        3,
        &a_key,
        &b_key,
    );
    let forward = ProfileGrantV1::sign(
        relationship.relationship_id,
        ids.forward,
        profile,
        b.device_id,
        a.device_id,
        4,
        &a_key,
    );
    let reverse = ProfileGrantV1::sign(
        relationship.relationship_id,
        ids.reverse,
        profile,
        a.device_id,
        b.device_id,
        4,
        &b_key,
    );
    let anchor = OwnProfileAnchor {
        profile,
        identity: signed_identity(&a),
    };
    let reference = chain(
        profile,
        signed_identity(&b),
        anchor.identity,
        vec![EdgeReference {
            forward_kind: GrantKind::Profile,
            reverse_kind: GrantKind::Profile,
            relationship: *relationship.relationship_id.as_uuid().as_bytes(),
            forward_grant: *forward.record_id.as_uuid().as_bytes(),
            reverse_grant: *reverse.record_id.as_uuid().as_bytes(),
        }],
    );
    let view = TrustView {
        local_device: a,
        devices: vec![b],
        relationships: vec![relationship],
        profile_grants: vec![forward, reverse],
        grants: vec![],
        revocations: vec![],
        names: vec![],
        builds: vec![],
        lifecycles: BTreeMap::new(),
        effective_revision: 1,
    };
    Fixture {
        anchor,
        reference,
        view,
        key: a_key,
        b_key,
    }
}

fn chain(
    profile: ProfileId,
    actor: DeviceIdentity,
    anchor: DeviceIdentity,
    path: Vec<EdgeReference>,
) -> BindingReference {
    BindingReference::device_chain(profile, actor, anchor, path).unwrap()
}

/// The origin device itself: kind 1 with zero edges.
fn origin(profile: ProfileId, device: DeviceIdentity) -> BindingReference {
    chain(profile, device, device, vec![])
}

fn path_of(reference: &BindingReference) -> Vec<EdgeReference> {
    match reference.basis() {
        BindingBasis::DeviceChain { path, .. } => path.clone(),
        BindingBasis::AccountVouched { .. } => panic!("not a device chain"),
    }
}

/// The same reference with another path and actor, from the same anchor.
fn rechained(
    reference: &BindingReference,
    actor: DeviceIdentity,
    path: Vec<EdgeReference>,
) -> BindingReference {
    let BindingBasis::DeviceChain { anchor, .. } = reference.basis() else {
        panic!("not a device chain");
    };
    chain(reference.profile(), actor, *anchor, path)
}

fn hex(text: &str) -> Vec<u8> {
    text.as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn service() -> SigningKey {
    SigningKey::from_bytes(&[0x11; 32])
}

fn trusting(trusted: &[[u8; 32]], distrusted: &[[u8; 32]]) -> VouchKeys {
    let list = |keys: &[[u8; 32]]| {
        keys.iter()
            .map(|key| format!("\"{}\"", to_hex(key)))
            .collect::<Vec<_>>()
            .join(",")
    };
    VouchKeys::parse(&format!(
        "{{\"trusted\":[{}],\"distrusted\":[{}]}}",
        list(trusted),
        list(distrusted)
    ))
    .unwrap()
}

fn service_keys() -> VouchKeys {
    trusting(&[service().verifying_key().to_bytes()], &[])
}

/// The account's statement for `device` and `profile`, signed by `key`.
fn statement(profile: ProfileId, device: DeviceIdentity, key: &SigningKey) -> DeviceVouchV1 {
    let mut record = DeviceVouchV1 {
        statement_id: DeviceVouchId([0x01; 16]),
        profile,
        device: VouchedDevice {
            device: device.device,
            public_key: device.public_key,
            endpoint: device.endpoint,
        },
        issued_at_millis: AT,
        signer: key.verifying_key().to_bytes(),
        signature: [0; 64],
    };
    record.signature = key.sign(&record.signing_bytes().unwrap()).to_bytes();
    record
}

/// `device` vouched for by the account under `key`.
fn vouched(profile: ProfileId, device: DeviceIdentity, key: &SigningKey) -> BindingReference {
    BindingReference::account_vouched(profile, device, statement(profile, device, key)).unwrap()
}

/// The three frozen references, built from the seeds, with the fixture whose
/// view authenticates the chain.
fn frozen() -> (Fixture, [(BindingReference, &'static str); 3]) {
    let fixture = fixture_with(frozen_ids());
    let a = fixture.anchor.identity;
    let profile = fixture.reference.profile();
    let references = [
        (origin(profile, a), ORIGIN_HEX),
        (fixture.reference.clone(), CHAIN_HEX),
        (vouched(profile, a, &service()), VOUCHED_HEX),
    ];
    (fixture, references)
}

/// The vector's own root, then the other one.
fn own_and_other<'a>(
    fixture: &Fixture,
    keys: &'a VouchKeys,
    reference: &BindingReference,
) -> (BindingRoot<'a>, BindingRoot<'a>) {
    match reference.kind() {
        BindingKind::DeviceChain => (
            BindingRoot::Device(fixture.anchor),
            BindingRoot::Account(keys),
        ),
        BindingKind::AccountVouched => (
            BindingRoot::Account(keys),
            BindingRoot::Device(fixture.anchor),
        ),
    }
}

#[test]
fn frozen_vectors_are_reproduced_from_the_fixed_seeds() {
    assert_eq!(
        to_hex(&service().verifying_key().to_bytes()),
        SERVICE_PUBLIC_HEX
    );
    let (_, references) = frozen();
    for (reference, expected) in references {
        assert_eq!(to_hex(&reference.encode().unwrap()), expected);
        assert_eq!(BindingReference::decode(&hex(expected)).unwrap(), reference);
    }
}

#[test]
fn frozen_vectors_verify_under_their_own_root_and_say_which_kind_verified() {
    let (fixture, references) = frozen();
    let keys = service_keys();
    let a = fixture.anchor.identity;
    let expected = [
        BindingAnchor::Device { origin: a },
        BindingAnchor::Device { origin: a },
        BindingAnchor::Account {
            statement: DeviceVouchId([0x01; 16]),
            signer: service().verifying_key().to_bytes(),
        },
    ];
    for ((reference, text), anchor) in references.into_iter().zip(expected) {
        let decoded = BindingReference::decode(&hex(text)).unwrap();
        let (own, other) = own_and_other(&fixture, &keys, &decoded);
        let verified = verify_historical(&own, &decoded, &fixture.view).unwrap();
        assert_eq!(verified.anchor(), anchor);
        assert_eq!(verified.profile(), reference.profile());
        assert_eq!(verified.actor(), reference.actor());
        assert_eq!(
            verified.public_key().as_bytes(),
            &reference.actor().public_key
        );
        assert_eq!(verified.evidence(), reference.id().unwrap());
        assert_eq!(
            verify_current(&own, &decoded, &fixture.view).unwrap(),
            verified
        );
        assert_eq!(
            verify_historical(&other, &decoded, &fixture.view),
            Err(BindingError::MissingRoot(decoded.kind()))
        );
    }
}

#[test]
fn every_single_byte_change_of_a_vector_is_refused_under_its_own_root() {
    let (fixture, references) = frozen();
    let keys = service_keys();
    for (reference, text) in references {
        let (own, _) = own_and_other(&fixture, &keys, &reference);
        let original = hex(text);
        for index in 0..original.len() {
            for value in 0..=u8::MAX {
                if value == original[index] {
                    continue;
                }
                let mut bytes = original.clone();
                bytes[index] = value;
                if let Ok(changed) = BindingReference::decode(&bytes) {
                    assert!(
                        verify_historical(&own, &changed, &fixture.view).is_err(),
                        "byte {index} = {value:#04x} accepted"
                    );
                }
            }
        }
    }
}

#[test]
fn every_vector_refuses_under_the_other_root() {
    let (fixture, references) = frozen();
    for keys in [service_keys(), VouchKeys::unconfigured()] {
        for (reference, _) in &references {
            let (_, other) = own_and_other(&fixture, &keys, reference);
            assert_eq!(
                verify_historical(&other, reference, &fixture.view),
                Err(BindingError::MissingRoot(reference.kind()))
            );
            assert_eq!(
                verify_current(&other, reference, &fixture.view),
                Err(BindingError::MissingRoot(reference.kind()))
            );
        }
    }
}

#[test]
fn multi_byte_mutations_of_a_vector_never_verify_under_either_root() {
    let (fixture, references) = frozen();
    let keys = service_keys();
    let originals: Vec<Vec<u8>> = references.iter().map(|(_, text)| hex(text)).collect();
    // xorshift64, fixed seed: the same mutations on every run.
    let mut state = 0x1234_5678_9abc_def1u64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for round in 0..6_000usize {
        let mut bytes = originals[round % 3].clone();
        for _ in 0..(2 + next() % 4) {
            let at = (next() as usize) % bytes.len();
            bytes[at] = next() as u8;
        }
        if originals.contains(&bytes) {
            continue;
        }
        if let Ok(changed) = BindingReference::decode(&bytes) {
            let (own, other) = own_and_other(&fixture, &keys, &changed);
            for root in [own, other] {
                assert!(
                    verify_historical(&root, &changed, &fixture.view).is_err(),
                    "round {round} accepted {}",
                    to_hex(&bytes)
                );
            }
        }
    }
}

#[test]
fn a_zero_edge_chain_verifies_only_for_the_origin_device_itself() {
    let fixture = fixture();
    let root = fixture.root();
    let a = fixture.anchor.identity;
    let b = fixture.reference.actor();
    let profile = fixture.reference.profile();
    let own = origin(profile, a);
    assert_eq!(
        verify_historical(&root, &own, &fixture.view)
            .unwrap()
            .anchor(),
        BindingAnchor::Device { origin: a }
    );
    // Another device claiming to be the origin with no edges cannot even be
    // written: the codec refuses a zero-edge anchor that is not the actor.
    for other in [
        b,
        DeviceIdentity {
            public_key: b.public_key,
            ..a
        },
        DeviceIdentity {
            endpoint: [0x99; 32],
            ..a
        },
    ] {
        assert_eq!(
            BindingReference::device_chain(profile, other, a, vec![]),
            Err(BindingCodecError::OriginIsNotActor)
        );
    }
    // A device naming itself the origin, as anchor and actor both, is not the
    // host's origin device: neither another device, nor one that reuses the
    // origin's device id under another key or endpoint.
    for impostor in [
        b,
        DeviceIdentity {
            public_key: [0x77; 32],
            ..a
        },
        DeviceIdentity {
            endpoint: [0x78; 32],
            ..a
        },
    ] {
        assert_eq!(
            verify_historical(&root, &origin(profile, impostor), &fixture.view),
            Err(BindingError::Anchor)
        );
    }
    // Under the account root a chain, an empty one included, refuses for the
    // missing root.
    let keys = service_keys();
    for reference in [&own, &fixture.reference] {
        assert_eq!(
            verify_historical(&BindingRoot::Account(&keys), reference, &fixture.view),
            Err(BindingError::MissingRoot(BindingKind::DeviceChain))
        );
    }
}

/// `verify_origin` needs no trust view and accepts exactly the zero-edge
/// claim of the trusted origin itself: it agrees with `verify_historical` on
/// that one reference and refuses every other kind, path, Profile, device and
/// root.
#[test]
fn origin_verification_without_a_view_accepts_only_the_trusted_origin() {
    let fixture = fixture();
    let root = fixture.root();
    let a = fixture.anchor.identity;
    let profile = fixture.reference.profile();
    let own = origin(profile, a);
    let verified = verify_origin(&root, &own).unwrap();
    assert_eq!(
        verified,
        verify_historical(&root, &own, &fixture.view).unwrap()
    );
    assert_eq!(verified.evidence(), own.id().unwrap());
    // A chain with edges, though it verifies with the view, does not here.
    assert!(verify_historical(&root, &fixture.reference, &fixture.view).is_ok());
    assert_eq!(
        verify_origin(&root, &fixture.reference),
        Err(BindingError::Path)
    );
    // Another Profile, another device, a reused device id under another key.
    assert_eq!(
        verify_origin(&root, &origin(ProfileId::new(), a)),
        Err(BindingError::Anchor)
    );
    for impostor in [
        fixture.reference.actor(),
        DeviceIdentity {
            public_key: [0x77; 32],
            ..a
        },
    ] {
        assert_eq!(
            verify_origin(&root, &origin(profile, impostor)),
            Err(BindingError::Anchor)
        );
    }
    // The account's statement for the origin device, and any account root.
    let keys = service_keys();
    assert_eq!(
        verify_origin(&root, &vouched(profile, a, &service())),
        Err(BindingError::MissingRoot(BindingKind::AccountVouched))
    );
    assert_eq!(
        verify_origin(&BindingRoot::Account(&keys), &own),
        Err(BindingError::MissingRoot(BindingKind::DeviceChain))
    );
}

#[test]
fn a_chain_of_sixty_five_edges_cannot_be_written() {
    let fixture = fixture();
    let edge = path_of(&fixture.reference)[0];
    assert_eq!(
        BindingReference::device_chain(
            fixture.reference.profile(),
            fixture.reference.actor(),
            fixture.anchor.identity,
            vec![edge; 65],
        ),
        Err(BindingCodecError::PathTooLong)
    );
}

#[test]
fn an_account_vouched_binding_verifies_under_the_service_keys_alone() {
    let fixture = fixture();
    let a = fixture.anchor.identity;
    let profile = fixture.reference.profile();
    let keys = service_keys();
    let root = BindingRoot::Account(&keys);
    let reference = vouched(profile, a, &service());
    let verified = verify_current(&root, &reference, &fixture.view).unwrap();
    assert_eq!(
        verified.anchor(),
        BindingAnchor::Account {
            statement: DeviceVouchId([0x01; 16]),
            signer: service().verifying_key().to_bytes(),
        }
    );
    // Under the origin device's root it refuses for the missing root, never by
    // consulting the anchor.
    assert_eq!(
        verify_historical(&fixture.root(), &reference, &fixture.view),
        Err(BindingError::MissingRoot(BindingKind::AccountVouched))
    );
}

#[test]
fn a_statement_for_another_profile_or_device_cannot_be_written() {
    let fixture = fixture();
    let a = fixture.anchor.identity;
    let b = fixture.reference.actor();
    let profile = fixture.reference.profile();
    let other_profile = ProfileId::new();
    // Each pair: the binding's Profile and actor, then the statement's.
    let refused = [
        (profile, a, other_profile, a),
        (other_profile, a, profile, a),
        (profile, a, profile, b),
        (profile, b, profile, a),
        (
            profile,
            a,
            profile,
            DeviceIdentity {
                public_key: b.public_key,
                ..a
            },
        ),
        (
            profile,
            a,
            profile,
            DeviceIdentity {
                endpoint: [0x99; 32],
                ..a
            },
        ),
    ];
    for (outer_profile, actor, named_profile, named) in refused {
        assert_eq!(
            BindingReference::account_vouched(
                outer_profile,
                actor,
                statement(named_profile, named, &service()),
            ),
            Err(BindingCodecError::StatementNamesAnother)
        );
    }
    // Nor read: the frozen vector with its outer actor's device id changed.
    let mut bytes = hex(VOUCHED_HEX);
    bytes[45] ^= 1;
    assert_eq!(
        BindingReference::decode(&bytes),
        Err(BindingCodecError::StatementNamesAnother)
    );
}

#[test]
fn a_statement_under_a_distrusted_unknown_or_missing_key_is_refused() {
    let fixture = fixture();
    let a = fixture.anchor.identity;
    let profile = fixture.reference.profile();
    let reference = vouched(profile, a, &service());
    let service_key = service().verifying_key().to_bytes();
    let other_key = SigningKey::from_bytes(&[0x66; 32])
        .verifying_key()
        .to_bytes();
    for (keys, error) in [
        (
            trusting(&[other_key], &[service_key]),
            VouchError::DistrustedKey,
        ),
        (trusting(&[other_key], &[]), VouchError::UnknownKey),
        (VouchKeys::unconfigured(), VouchError::NoServiceKey),
    ] {
        let root = BindingRoot::Account(&keys);
        assert_eq!(
            verify_historical(&root, &reference, &fixture.view),
            Err(BindingError::Vouch(error))
        );
        assert_eq!(
            verify_current(&root, &reference, &fixture.view),
            Err(BindingError::Vouch(error))
        );
    }
    // Signed by a key the build does not trust, though it names the right
    // Profile and device.
    let forged = vouched(profile, a, &SigningKey::from_bytes(&[0x66; 32]));
    let keys = service_keys();
    assert_eq!(
        verify_historical(&BindingRoot::Account(&keys), &forged, &fixture.view),
        Err(BindingError::Vouch(VouchError::UnknownKey))
    );
    // The no-service-key meaning survives into the Store's error detail.
    let error: Error = BindingError::Vouch(VouchError::NoServiceKey).into();
    assert_eq!(error.code(), Code::VersionUnavailable);
    assert!(error.message().contains("no device vouch key"));
    // And a missing root names the root that was missing.
    let error: Error = BindingError::MissingRoot(BindingKind::AccountVouched).into();
    assert!(error.message().contains("no service keys"));
}

#[test]
fn the_kinds_have_different_evidence_for_the_same_actor() {
    let (fixture, references) = frozen();
    let [(origin, _), (_, _), (vouched, _)] = references;
    assert_eq!(origin.actor(), vouched.actor());
    assert_eq!(origin.profile(), vouched.profile());
    assert_ne!(origin.id().unwrap(), vouched.id().unwrap());
    let keys = service_keys();
    let device = verify_historical(&fixture.root(), &origin, &fixture.view).unwrap();
    let account = verify_historical(&BindingRoot::Account(&keys), &vouched, &fixture.view).unwrap();
    assert_ne!(device.evidence(), account.evidence());
    assert_ne!(device.anchor(), account.anchor());
    // An actor naming one kind's evidence does not resolve through the other.
    let actor = Actor {
        profile: origin.profile(),
        device: origin.actor().device,
        binding: origin.id().unwrap(),
    };
    assert!(resolve_actor_history(&fixture.root(), &actor, &origin, &fixture.view).is_ok());
    assert_eq!(
        resolve_actor_history(
            &BindingRoot::Account(&keys),
            &actor,
            &vouched,
            &fixture.view
        ),
        Err(BindingError::Actor)
    );
}

#[test]
fn a_deleted_profile_ends_current_use_of_either_kind() {
    let mut fixture = fixture();
    let a = fixture.anchor.identity;
    let profile = fixture.reference.profile();
    let keys = service_keys();
    let lifecycle = crate::ProfileLifecycleV1::sign(
        RecordId::new(),
        fixture.view.local_device.device_id,
        profile,
        crate::ProfileLifecycleStateV1::Deleted,
        1,
        uuid::Uuid::new_v4(),
        7,
        &fixture.key,
    );
    fixture.view.lifecycles.insert(profile, lifecycle);
    for (root, reference) in [
        (fixture.root(), origin(profile, a)),
        (BindingRoot::Account(&keys), vouched(profile, a, &service())),
    ] {
        assert!(verify_historical(&root, &reference, &fixture.view).is_ok());
        assert_eq!(
            verify_current(&root, &reference, &fixture.view),
            Err(BindingError::NotCurrent)
        );
    }
}

/// What the doc comment on `verify_current` states: the linked device B
/// revokes its relationship with origin device A, meaning to remove A. A
/// stays current, because no edge revocation reaches the origin, and B's own
/// chain ends, because revocations are matched by relationship id whoever
/// signed them. Ending A is the host's, by no longer supplying it.
#[test]
fn revoking_the_origins_link_ends_the_linked_device_and_leaves_the_origin_current() {
    let mut fixture = fixture();
    let a = fixture.anchor.identity;
    let profile = fixture.reference.profile();
    fixture.view.revocations.push(RevocationV1::sign(
        fixture.view.relationships[0].relationship_id,
        fixture.view.local_device.device_id,
        fixture.view.devices[0].device_id,
        RecordId::new(),
        9,
        &fixture.b_key,
    ));
    assert!(verify_current(&fixture.root(), &origin(profile, a), &fixture.view).is_ok());
    assert_eq!(
        verify_current(&fixture.root(), &fixture.reference, &fixture.view),
        Err(BindingError::NotCurrent)
    );
}

#[test]
fn exact_actor_requires_profile_device_and_retained_evidence_digest() {
    let fixture = fixture();
    let root = fixture.root();
    let actor = Actor {
        profile: fixture.reference.profile(),
        device: fixture.reference.actor().device,
        binding: fixture.reference.id().unwrap(),
    };
    assert!(resolve_actor_history(&root, &actor, &fixture.reference, &fixture.view).is_ok());
    assert!(check_actor_current(&root, &actor, &fixture.reference, &fixture.view).is_ok());
    for wrong in [
        Actor {
            binding: BindingEvidenceId([0; 32]),
            ..actor.clone()
        },
        Actor {
            profile: ProfileId::new(),
            ..actor.clone()
        },
        Actor {
            device: [0; 16],
            ..actor.clone()
        },
    ] {
        assert_eq!(
            resolve_actor_history(&root, &wrong, &fixture.reference, &fixture.view),
            Err(BindingError::Actor)
        );
        assert_eq!(
            check_actor_current(&root, &wrong, &fixture.reference, &fixture.view),
            Err(BindingError::Actor)
        );
    }
}

#[test]
fn exact_path_resolves_but_claimed_profile_or_disconnected_anchor_does_not() {
    let foreign = fixture();
    let fixture = fixture();
    let root = fixture.root();
    let verified = verify_historical(&root, &fixture.reference, &fixture.view).unwrap();
    assert_eq!(
        verified.public_key().as_bytes(),
        &fixture.reference.actor().public_key
    );
    verify_current(&root, &fixture.reference, &fixture.view).unwrap();
    assert_eq!(
        verify_historical(&foreign.root(), &fixture.reference, &fixture.view),
        Err(BindingError::Anchor)
    );
    let wrong = chain(
        ProfileId::new(),
        fixture.reference.actor(),
        fixture.anchor.identity,
        path_of(&fixture.reference),
    );
    let wrong_anchor = OwnProfileAnchor {
        profile: wrong.profile(),
        ..fixture.anchor
    };
    assert!(verify_historical(&BindingRoot::Device(wrong_anchor), &wrong, &fixture.view).is_err());
    let mut missing = fixture.view.clone();
    missing.profile_grants.clear();
    assert_eq!(
        verify_historical(&root, &fixture.reference, &missing),
        Err(BindingError::Path)
    );
}

#[test]
fn historical_key_survives_revocation_but_current_use_refuses() {
    let mut fixture = fixture();
    let root = fixture.root();
    let old = authority_fingerprint(&fixture.view);
    fixture.view.revocations.push(RevocationV1::sign(
        fixture.view.relationships[0].relationship_id,
        fixture.view.devices[0].device_id,
        fixture.view.local_device.device_id,
        RecordId::new(),
        9,
        &fixture.key,
    ));
    assert_ne!(old, authority_fingerprint(&fixture.view));
    assert!(verify_historical(&root, &fixture.reference, &fixture.view).is_ok());
    assert_eq!(
        verify_current(&root, &fixture.reference, &fixture.view),
        Err(BindingError::NotCurrent)
    );
    // The origin device itself crosses no edge, so no edge revocation ends it.
    let own = origin(fixture.reference.profile(), fixture.anchor.identity);
    assert!(verify_current(&root, &own, &fixture.view).is_ok());
}

#[test]
fn immutable_locator_ignores_unsigned_cosmetics_and_current_projection() {
    let mut fixture = fixture();
    let root = fixture.root();
    let id = fixture.reference.id().unwrap();
    let fingerprint = authority_fingerprint(&fixture.view);
    fixture.view.relationships[0].inviter.display_name = "Renamed".into();
    fixture.view.relationships[0].inviter.created_at_millis = 999;
    fixture.view.local_device.display_name = "Local rename".into();
    fixture.view.effective_revision += 1;
    fixture.view.devices[0].signing_public_key = DevicePublicKey::from_bytes([99; 32]);
    fixture.view.profile_grants.reverse();
    assert_eq!(authority_fingerprint(&fixture.view), fingerprint);
    assert_eq!(fixture.reference.id().unwrap(), id);
    assert!(verify_historical(&root, &fixture.reference, &fixture.view).is_ok());
    fixture.view.relationships[0].joiner.signing_public_key = DevicePublicKey::from_bytes([99; 32]);
    assert!(verify_historical(&root, &fixture.reference, &fixture.view).is_err());
    assert_ne!(authority_fingerprint(&fixture.view), fingerprint);
}

#[test]
fn path_cycles_and_wrong_record_references_fail_closed() {
    let fixture = fixture();
    let root = fixture.root();
    let mut path = path_of(&fixture.reference);
    let mut back = path[0];
    std::mem::swap(&mut back.forward_grant, &mut back.reverse_grant);
    path.push(back);
    let cycle = rechained(&fixture.reference, fixture.anchor.identity, path);
    assert_eq!(
        verify_historical(&root, &cycle, &fixture.view),
        Err(BindingError::Path)
    );
    let mut path = path_of(&fixture.reference);
    path[0].reverse_grant = path[0].forward_grant;
    let wrong = rechained(&fixture.reference, fixture.reference.actor(), path);
    assert_eq!(
        verify_historical(&root, &wrong, &fixture.view),
        Err(BindingError::Path)
    );
}

#[test]
fn revoking_an_unchosen_path_changes_freshness_even_with_identical_reachability() {
    let mut fixture = fixture();
    let root = fixture.root();
    let a = fixture.view.local_device.clone();
    let b = fixture.view.devices[0].clone();
    // The all-ones relationship sorts after the random v4 original, so the
    // existing graph projection keeps the original path before and after.
    let relation = TrustRelationshipV1::sign(
        RelationshipId::from_uuid(uuid::Uuid::from_bytes([255; 16])),
        a.clone(),
        b.clone(),
        [6; 32],
        5,
        &fixture.key,
        &fixture.b_key,
    );
    let forward = ProfileGrantV1::sign(
        relation.relationship_id,
        RecordId::new(),
        fixture.reference.profile(),
        b.device_id,
        a.device_id,
        6,
        &fixture.key,
    );
    let reverse = ProfileGrantV1::sign(
        relation.relationship_id,
        RecordId::new(),
        fixture.reference.profile(),
        a.device_id,
        b.device_id,
        6,
        &fixture.b_key,
    );
    fixture.view.relationships.push(relation.clone());
    fixture
        .view
        .profile_grants
        .extend([forward.clone(), reverse.clone()]);
    let mut path = path_of(&fixture.reference);
    path[0].relationship = *relation.relationship_id.as_uuid().as_bytes();
    path[0].forward_grant = *forward.record_id.as_uuid().as_bytes();
    path[0].reverse_grant = *reverse.record_id.as_uuid().as_bytes();
    let alternative = rechained(&fixture.reference, fixture.reference.actor(), path);
    assert_ne!(alternative.id().unwrap(), fixture.reference.id().unwrap());
    verify_current(&root, &alternative, &fixture.view).unwrap();
    let before = crate::Authorization::devices(&fixture.view);
    let fingerprint = authority_fingerprint(&fixture.view);
    fixture.view.revocations.push(RevocationV1::sign(
        relation.relationship_id,
        b.device_id,
        a.device_id,
        RecordId::new(),
        7,
        &fixture.key,
    ));
    assert_eq!(crate::Authorization::devices(&fixture.view), before);
    assert_ne!(authority_fingerprint(&fixture.view), fingerprint);
    assert!(verify_current(&root, &alternative, &fixture.view).is_err());
    assert!(verify_historical(&root, &alternative, &fixture.view).is_ok());
    verify_current(&root, &fixture.reference, &fixture.view).unwrap();
}

#[test]
fn cosmetic_builds_do_not_change_freshness_but_local_incarnation_and_lifecycle_do() {
    let mut fixture = fixture();
    let root = fixture.root();
    let fingerprint = authority_fingerprint(&fixture.view);
    fixture.view.builds.push(crate::DeviceBuildV1::sign(
        RecordId::new(),
        fixture.view.local_device.device_id,
        &crate::BuildPayload::default(),
        5,
        &fixture.key,
    ));
    fixture.view.names.push(crate::DeviceNameV1::sign(
        RecordId::new(),
        fixture.view.local_device.device_id,
        "New name".into(),
        6,
        &fixture.key,
    ));
    assert_eq!(authority_fingerprint(&fixture.view), fingerprint);
    let lifecycle = crate::ProfileLifecycleV1::sign(
        RecordId::new(),
        fixture.view.local_device.device_id,
        fixture.reference.profile(),
        crate::ProfileLifecycleStateV1::Deleted,
        1,
        uuid::Uuid::new_v4(),
        7,
        &fixture.key,
    );
    fixture
        .view
        .lifecycles
        .insert(fixture.reference.profile(), lifecycle);
    assert_ne!(authority_fingerprint(&fixture.view), fingerprint);
    assert!(verify_current(&root, &fixture.reference, &fixture.view).is_err());
    assert!(verify_historical(&root, &fixture.reference, &fixture.view).is_ok());
    fixture.view.lifecycles.clear();
    fixture.view.local_device.endpoint_id = ReplicationEndpointId::from_bytes([55; 32]);
    assert_ne!(authority_fingerprint(&fixture.view), fingerprint);
}

#[test]
fn individually_valid_relationships_cannot_splice_inconsistent_device_incarnations() {
    let mut fixture = fixture();
    let root = fixture.root();
    let other_key = DeviceSigningKey::from_secret_bytes([8; 32]);
    let c_key = DeviceSigningKey::from_secret_bytes([9; 32]);
    let b = DeviceDescriptorV1::new(
        fixture.view.devices[0].device_id,
        "B impostor incarnation".into(),
        &other_key,
        ReplicationEndpointId::from_bytes([8; 32]),
        8,
    );
    let c = DeviceDescriptorV1::new(
        DeviceId::new(),
        "C".into(),
        &c_key,
        ReplicationEndpointId::from_bytes([9; 32]),
        9,
    );
    let relation = TrustRelationshipV1::sign(
        RelationshipId::new(),
        b.clone(),
        c.clone(),
        [7; 32],
        10,
        &other_key,
        &c_key,
    );
    assert!(relation.clone().verify().is_ok());
    let forward = ProfileGrantV1::sign(
        relation.relationship_id,
        RecordId::new(),
        fixture.reference.profile(),
        c.device_id,
        b.device_id,
        11,
        &other_key,
    );
    let reverse = ProfileGrantV1::sign(
        relation.relationship_id,
        RecordId::new(),
        fixture.reference.profile(),
        b.device_id,
        c.device_id,
        11,
        &c_key,
    );
    let mut path = path_of(&fixture.reference);
    path.push(EdgeReference {
        forward_kind: GrantKind::Profile,
        reverse_kind: GrantKind::Profile,
        relationship: *relation.relationship_id.as_uuid().as_bytes(),
        forward_grant: *forward.record_id.as_uuid().as_bytes(),
        reverse_grant: *reverse.record_id.as_uuid().as_bytes(),
    });
    let spliced = rechained(&fixture.reference, signed_identity(&c), path);
    fixture.view.relationships.push(relation);
    fixture.view.profile_grants.extend([forward, reverse]);
    assert_eq!(
        verify_historical(&root, &spliced, &fixture.view),
        Err(BindingError::Path)
    );
}
