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

static NO_KEYS: VouchKeys = VouchKeys::unconfigured();

struct Fixture {
    anchor: OwnProfileAnchor,
    /// Kind 1 with one edge, A to B.
    reference: BindingReference,
    view: TrustView,
    key: DeviceSigningKey,
    b_key: DeviceSigningKey,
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
    let reference = BindingReference {
        profile,
        actor: signed_identity(&b),
        basis: BindingBasis::DeviceChain {
            anchor: anchor.identity,
            path: vec![EdgeReference {
                forward_kind: GrantKind::Profile,
                reverse_kind: GrantKind::Profile,
                relationship: *relationship.relationship_id.as_uuid().as_bytes(),
                forward_grant: *forward.record_id.as_uuid().as_bytes(),
                reverse_grant: *reverse.record_id.as_uuid().as_bytes(),
            }],
        },
    };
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

fn path_mut(reference: &mut BindingReference) -> &mut Vec<EdgeReference> {
    match &mut reference.basis {
        BindingBasis::DeviceChain { path, .. } => path,
        BindingBasis::AccountVouched { .. } => panic!("not a device chain"),
    }
}

fn chain_roots(anchor: OwnProfileAnchor) -> BindingRoots<'static> {
    BindingRoots {
        anchor: Some(anchor),
        vouch_keys: &NO_KEYS,
    }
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

fn key_hex(key: &[u8; 32]) -> String {
    to_hex(key)
}

fn service() -> SigningKey {
    SigningKey::from_bytes(&[0x11; 32])
}

fn trusting(trusted: &[[u8; 32]], distrusted: &[[u8; 32]]) -> VouchKeys {
    let list = |keys: &[[u8; 32]]| {
        keys.iter()
            .map(|key| format!("\"{}\"", key_hex(key)))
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

fn vouched(
    profile: ProfileId,
    actor: DeviceIdentity,
    statement: DeviceVouchV1,
) -> BindingReference {
    BindingReference {
        profile,
        actor,
        basis: BindingBasis::AccountVouched { statement },
    }
}

fn origin(profile: ProfileId, actor: DeviceIdentity, anchor: DeviceIdentity) -> BindingReference {
    BindingReference {
        profile,
        actor,
        basis: BindingBasis::DeviceChain {
            anchor,
            path: vec![],
        },
    }
}

/// The three frozen references, built from the seeds, with the fixture whose
/// view authenticates the chain.
fn frozen() -> (Fixture, [(BindingReference, &'static str); 3]) {
    let fixture = fixture_with(frozen_ids());
    let a = fixture.anchor.identity;
    let profile = fixture.reference.profile;
    let references = [
        (origin(profile, a, a), ORIGIN_HEX),
        (fixture.reference.clone(), CHAIN_HEX),
        (
            vouched(profile, a, statement(profile, a, &service())),
            VOUCHED_HEX,
        ),
    ];
    (fixture, references)
}

#[test]
fn frozen_vectors_are_reproduced_from_the_fixed_seeds() {
    assert_eq!(
        key_hex(&service().verifying_key().to_bytes()),
        SERVICE_PUBLIC_HEX
    );
    let (_, references) = frozen();
    for (reference, expected) in references {
        assert_eq!(to_hex(&reference.encode().unwrap()), expected);
        assert_eq!(BindingReference::decode(&hex(expected)).unwrap(), reference);
    }
}

#[test]
fn frozen_vectors_verify_and_say_which_kind_verified() {
    let (fixture, references) = frozen();
    let keys = service_keys();
    let roots = BindingRoots {
        anchor: Some(fixture.anchor),
        vouch_keys: &keys,
    };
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
        let verified = verify_historical(&roots, &decoded, &fixture.view).unwrap();
        assert_eq!(verified.anchor(), anchor);
        assert_eq!(verified.profile(), reference.profile);
        assert_eq!(verified.actor(), reference.actor);
        assert_eq!(
            verified.public_key().as_bytes(),
            &reference.actor.public_key
        );
        assert_eq!(verified.evidence(), reference.id().unwrap());
        assert_eq!(
            verify_current(&roots, &decoded, &fixture.view).unwrap(),
            verified
        );
    }
}

#[test]
fn every_single_byte_change_of_a_vector_is_refused() {
    let (fixture, references) = frozen();
    let keys = service_keys();
    // Both roots at once, so no refusal below comes from a missing root.
    let roots = BindingRoots {
        anchor: Some(fixture.anchor),
        vouch_keys: &keys,
    };
    for (_, text) in references {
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
                        verify_historical(&roots, &changed, &fixture.view).is_err(),
                        "byte {index} = {value:#04x} accepted"
                    );
                }
            }
        }
    }
}

#[test]
fn a_zero_edge_chain_verifies_only_for_the_origin_device_itself() {
    let fixture = fixture();
    let roots = chain_roots(fixture.anchor);
    let a = fixture.anchor.identity;
    let b = fixture.reference.actor;
    let profile = fixture.reference.profile;
    let own = origin(profile, a, a);
    assert_eq!(
        verify_historical(&roots, &own, &fixture.view)
            .unwrap()
            .anchor(),
        BindingAnchor::Device { origin: a }
    );
    // Another device claiming to be the origin with no edges.
    assert_eq!(
        verify_historical(&roots, &origin(profile, b, a), &fixture.view),
        Err(BindingError::Path)
    );
    // The origin's device id with another key or endpoint is another device.
    for other in [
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
            verify_historical(&roots, &origin(profile, other, a), &fixture.view),
            Err(BindingError::Path)
        );
    }
    // A device naming itself the origin is not the host's origin device.
    assert_eq!(
        verify_historical(&roots, &origin(profile, b, b), &fixture.view),
        Err(BindingError::Anchor)
    );
    // No trusted origin device refuses every chain, an empty one included.
    let unanchored = BindingRoots {
        anchor: None,
        vouch_keys: &NO_KEYS,
    };
    assert_eq!(
        verify_historical(&unanchored, &own, &fixture.view),
        Err(BindingError::NoAnchor)
    );
    assert_eq!(
        verify_historical(&unanchored, &fixture.reference, &fixture.view),
        Err(BindingError::NoAnchor)
    );
}

#[test]
fn a_chain_of_sixty_five_edges_is_refused_before_any_record_is_read() {
    let fixture = fixture();
    let mut reference = fixture.reference.clone();
    let edge = path_mut(&mut reference)[0];
    *path_mut(&mut reference) = vec![edge; 65];
    assert_eq!(
        verify_historical(&chain_roots(fixture.anchor), &reference, &fixture.view),
        Err(BindingError::Codec(BindingCodecError::PathTooLong))
    );
}

#[test]
fn an_account_vouched_binding_verifies_under_the_service_key_alone() {
    let fixture = fixture();
    let a = fixture.anchor.identity;
    let profile = fixture.reference.profile;
    let keys = service_keys();
    let roots = BindingRoots {
        anchor: None,
        vouch_keys: &keys,
    };
    let reference = vouched(profile, a, statement(profile, a, &service()));
    let verified = verify_current(&roots, &reference, &fixture.view).unwrap();
    assert_eq!(
        verified.anchor(),
        BindingAnchor::Account {
            statement: DeviceVouchId([0x01; 16]),
            signer: service().verifying_key().to_bytes(),
        }
    );
    // The trusted origin device is never consulted for this kind: an anchor
    // with no service key still gives the no-service-key answer.
    let chain_only = chain_roots(fixture.anchor);
    assert_eq!(
        verify_historical(&chain_only, &reference, &fixture.view),
        Err(BindingError::Vouch(VouchError::NoServiceKey))
    );
    // And the service key is never consulted for a chain.
    assert_eq!(
        verify_historical(&roots, &fixture.reference, &fixture.view),
        Err(BindingError::NoAnchor)
    );
}

#[test]
fn a_statement_for_another_profile_or_device_is_refused() {
    let fixture = fixture();
    let a = fixture.anchor.identity;
    let b = fixture.reference.actor;
    let profile = fixture.reference.profile;
    let other_profile = ProfileId::new();
    let keys = service_keys();
    let roots = BindingRoots {
        anchor: Some(fixture.anchor),
        vouch_keys: &keys,
    };
    let refused = [
        // A correctly signed statement for another Profile.
        vouched(profile, a, statement(other_profile, a, &service())),
        vouched(other_profile, a, statement(profile, a, &service())),
        // For another device.
        vouched(profile, a, statement(profile, b, &service())),
        vouched(profile, b, statement(profile, a, &service())),
        // For the same device id under another key or endpoint.
        vouched(
            profile,
            a,
            statement(
                profile,
                DeviceIdentity {
                    public_key: b.public_key,
                    ..a
                },
                &service(),
            ),
        ),
        vouched(
            profile,
            a,
            statement(
                profile,
                DeviceIdentity {
                    endpoint: [0x99; 32],
                    ..a
                },
                &service(),
            ),
        ),
    ];
    for reference in refused {
        assert_eq!(
            verify_historical(&roots, &reference, &fixture.view),
            Err(BindingError::StatementMismatch)
        );
    }
}

#[test]
fn a_statement_under_a_distrusted_unknown_or_missing_key_is_refused() {
    let fixture = fixture();
    let a = fixture.anchor.identity;
    let profile = fixture.reference.profile;
    let reference = vouched(profile, a, statement(profile, a, &service()));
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
        let roots = BindingRoots {
            anchor: Some(fixture.anchor),
            vouch_keys: &keys,
        };
        assert_eq!(
            verify_historical(&roots, &reference, &fixture.view),
            Err(BindingError::Vouch(error))
        );
        assert_eq!(
            verify_current(&roots, &reference, &fixture.view),
            Err(BindingError::Vouch(error))
        );
    }
    // Signed by a key the build does not trust, though it names the right
    // Profile and device.
    let forged = vouched(
        profile,
        a,
        statement(profile, a, &SigningKey::from_bytes(&[0x66; 32])),
    );
    let keys = service_keys();
    let roots = BindingRoots {
        anchor: None,
        vouch_keys: &keys,
    };
    assert_eq!(
        verify_historical(&roots, &forged, &fixture.view),
        Err(BindingError::Vouch(VouchError::UnknownKey))
    );
    // The no-service-key meaning survives into the Store's error detail.
    let error: Error = BindingError::Vouch(VouchError::NoServiceKey).into();
    assert_eq!(error.code(), Code::VersionUnavailable);
    assert!(error.message().contains("no device vouch key"));
}

#[test]
fn the_kinds_have_different_evidence_for_the_same_actor() {
    let (fixture, references) = frozen();
    let [(origin, _), (_, _), (vouched, _)] = references;
    assert_eq!(origin.actor, vouched.actor);
    assert_eq!(origin.profile, vouched.profile);
    assert_ne!(origin.id().unwrap(), vouched.id().unwrap());
    let keys = service_keys();
    let roots = BindingRoots {
        anchor: Some(fixture.anchor),
        vouch_keys: &keys,
    };
    let device = verify_historical(&roots, &origin, &fixture.view).unwrap();
    let account = verify_historical(&roots, &vouched, &fixture.view).unwrap();
    assert_ne!(device.evidence(), account.evidence());
    assert_ne!(device.anchor(), account.anchor());
    // An actor naming one kind's evidence does not resolve through the other.
    let actor = Actor {
        profile: origin.profile,
        device: origin.actor.device,
        binding: origin.id().unwrap(),
    };
    assert!(resolve_actor_history(&roots, &actor, &origin, &fixture.view).is_ok());
    assert_eq!(
        resolve_actor_history(&roots, &actor, &vouched, &fixture.view),
        Err(BindingError::Actor)
    );
}

#[test]
fn a_deleted_profile_ends_current_use_of_either_kind() {
    let mut fixture = fixture();
    let a = fixture.anchor.identity;
    let profile = fixture.reference.profile;
    let keys = service_keys();
    let roots = BindingRoots {
        anchor: Some(fixture.anchor),
        vouch_keys: &keys,
    };
    let references = [
        origin(profile, a, a),
        vouched(profile, a, statement(profile, a, &service())),
    ];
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
    for reference in &references {
        assert!(verify_historical(&roots, reference, &fixture.view).is_ok());
        assert_eq!(
            verify_current(&roots, reference, &fixture.view),
            Err(BindingError::NotCurrent)
        );
    }
}

#[test]
fn exact_actor_requires_profile_device_and_retained_evidence_digest() {
    let fixture = fixture();
    let roots = chain_roots(fixture.anchor);
    let actor = Actor {
        profile: fixture.reference.profile,
        device: fixture.reference.actor.device,
        binding: fixture.reference.id().unwrap(),
    };
    assert!(resolve_actor_history(&roots, &actor, &fixture.reference, &fixture.view).is_ok());
    assert!(check_actor_current(&roots, &actor, &fixture.reference, &fixture.view).is_ok());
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
            resolve_actor_history(&roots, &wrong, &fixture.reference, &fixture.view),
            Err(BindingError::Actor)
        );
        assert_eq!(
            check_actor_current(&roots, &wrong, &fixture.reference, &fixture.view),
            Err(BindingError::Actor)
        );
    }
}

#[test]
fn exact_path_resolves_but_claimed_profile_or_disconnected_anchor_does_not() {
    let foreign = fixture();
    let fixture = fixture();
    let roots = chain_roots(fixture.anchor);
    let verified = verify_historical(&roots, &fixture.reference, &fixture.view).unwrap();
    assert_eq!(
        verified.public_key().as_bytes(),
        &fixture.reference.actor.public_key
    );
    verify_current(&roots, &fixture.reference, &fixture.view).unwrap();
    assert_eq!(
        verify_historical(
            &chain_roots(foreign.anchor),
            &fixture.reference,
            &fixture.view
        ),
        Err(BindingError::Anchor)
    );
    let mut wrong = fixture.reference.clone();
    wrong.profile = ProfileId::new();
    let wrong_anchor = OwnProfileAnchor {
        profile: wrong.profile,
        ..fixture.anchor
    };
    assert!(verify_historical(&chain_roots(wrong_anchor), &wrong, &fixture.view).is_err());
    let mut missing = fixture.view.clone();
    missing.profile_grants.clear();
    assert_eq!(
        verify_historical(&roots, &fixture.reference, &missing),
        Err(BindingError::Path)
    );
    // Dropping the edge leaves B claiming to be the origin device.
    let mut zero = fixture.reference.clone();
    path_mut(&mut zero).clear();
    assert_eq!(
        verify_historical(&roots, &zero, &fixture.view),
        Err(BindingError::Path)
    );
}

#[test]
fn historical_key_survives_revocation_but_current_use_refuses() {
    let mut fixture = fixture();
    let roots = chain_roots(fixture.anchor);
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
    assert!(verify_historical(&roots, &fixture.reference, &fixture.view).is_ok());
    assert_eq!(
        verify_current(&roots, &fixture.reference, &fixture.view),
        Err(BindingError::NotCurrent)
    );
    // The origin device itself crosses no edge, so no edge revocation ends it.
    let a = fixture.anchor.identity;
    let own = origin(fixture.reference.profile, a, a);
    assert!(verify_current(&roots, &own, &fixture.view).is_ok());
}

#[test]
fn immutable_locator_ignores_unsigned_cosmetics_and_current_projection() {
    let mut fixture = fixture();
    let roots = chain_roots(fixture.anchor);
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
    assert!(verify_historical(&roots, &fixture.reference, &fixture.view).is_ok());
    fixture.view.relationships[0].joiner.signing_public_key = DevicePublicKey::from_bytes([99; 32]);
    assert!(verify_historical(&roots, &fixture.reference, &fixture.view).is_err());
    assert_ne!(authority_fingerprint(&fixture.view), fingerprint);
}

#[test]
fn path_cycles_and_wrong_record_references_fail_closed() {
    let fixture = fixture();
    let roots = chain_roots(fixture.anchor);
    let mut reference = fixture.reference.clone();
    let mut back = path_mut(&mut reference)[0];
    std::mem::swap(&mut back.forward_grant, &mut back.reverse_grant);
    path_mut(&mut reference).push(back);
    reference.actor = fixture.anchor.identity;
    assert_eq!(
        verify_historical(&roots, &reference, &fixture.view),
        Err(BindingError::Path)
    );
    reference = fixture.reference.clone();
    let edge = &mut path_mut(&mut reference)[0];
    edge.reverse_grant = edge.forward_grant;
    assert_eq!(
        verify_historical(&roots, &reference, &fixture.view),
        Err(BindingError::Path)
    );
}

#[test]
fn revoking_an_unchosen_path_changes_freshness_even_with_identical_reachability() {
    let mut fixture = fixture();
    let roots = chain_roots(fixture.anchor);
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
        fixture.reference.profile,
        b.device_id,
        a.device_id,
        6,
        &fixture.key,
    );
    let reverse = ProfileGrantV1::sign(
        relation.relationship_id,
        RecordId::new(),
        fixture.reference.profile,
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
    let mut alternative = fixture.reference.clone();
    let edge = &mut path_mut(&mut alternative)[0];
    edge.relationship = *relation.relationship_id.as_uuid().as_bytes();
    edge.forward_grant = *forward.record_id.as_uuid().as_bytes();
    edge.reverse_grant = *reverse.record_id.as_uuid().as_bytes();
    assert_ne!(alternative.id().unwrap(), fixture.reference.id().unwrap());
    verify_current(&roots, &alternative, &fixture.view).unwrap();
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
    assert!(verify_current(&roots, &alternative, &fixture.view).is_err());
    assert!(verify_historical(&roots, &alternative, &fixture.view).is_ok());
    verify_current(&roots, &fixture.reference, &fixture.view).unwrap();
}

#[test]
fn cosmetic_builds_do_not_change_freshness_but_local_incarnation_and_lifecycle_do() {
    let mut fixture = fixture();
    let roots = chain_roots(fixture.anchor);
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
        fixture.reference.profile,
        crate::ProfileLifecycleStateV1::Deleted,
        1,
        uuid::Uuid::new_v4(),
        7,
        &fixture.key,
    );
    fixture
        .view
        .lifecycles
        .insert(fixture.reference.profile, lifecycle);
    assert_ne!(authority_fingerprint(&fixture.view), fingerprint);
    assert!(verify_current(&roots, &fixture.reference, &fixture.view).is_err());
    assert!(verify_historical(&roots, &fixture.reference, &fixture.view).is_ok());
    fixture.view.lifecycles.clear();
    fixture.view.local_device.endpoint_id = ReplicationEndpointId::from_bytes([55; 32]);
    assert_ne!(authority_fingerprint(&fixture.view), fingerprint);
}

#[test]
fn individually_valid_relationships_cannot_splice_inconsistent_device_incarnations() {
    let mut fixture = fixture();
    let roots = chain_roots(fixture.anchor);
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
        fixture.reference.profile,
        c.device_id,
        b.device_id,
        11,
        &other_key,
    );
    let reverse = ProfileGrantV1::sign(
        relation.relationship_id,
        RecordId::new(),
        fixture.reference.profile,
        b.device_id,
        c.device_id,
        11,
        &c_key,
    );
    path_mut(&mut fixture.reference).push(EdgeReference {
        forward_kind: GrantKind::Profile,
        reverse_kind: GrantKind::Profile,
        relationship: *relation.relationship_id.as_uuid().as_bytes(),
        forward_grant: *forward.record_id.as_uuid().as_bytes(),
        reverse_grant: *reverse.record_id.as_uuid().as_bytes(),
    });
    fixture.reference.actor = signed_identity(&c);
    fixture.view.relationships.push(relation);
    fixture.view.profile_grants.extend([forward, reverse]);
    assert_eq!(
        verify_historical(&roots, &fixture.reference, &fixture.view),
        Err(BindingError::Path)
    );
}
