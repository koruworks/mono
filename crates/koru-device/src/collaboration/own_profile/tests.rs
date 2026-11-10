// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::{
    DeviceId, DeviceSigningKey, ProfileGrantV1, RecordId, RelationshipId, ReplicationEndpointId,
    RevocationV1, TrustRelationshipV1,
};
use koru_store_core::profile_units::binding::EdgeReference;
use std::collections::BTreeMap;

struct Fixture {
    anchor: OwnProfileAnchor,
    reference: BindingReference,
    view: TrustView,
    key: DeviceSigningKey,
}

#[test]
fn exact_actor_requires_profile_device_and_retained_evidence_digest() {
    use koru_store_core::collaboration::{Actor, BindingEvidenceId};
    let fixture = fixture();
    let actor = Actor {
        profile: fixture.reference.profile,
        device: fixture.reference.actor.device,
        binding: fixture.reference.id().unwrap(),
    };
    assert!(
        resolve_actor_history(&fixture.anchor, &actor, &fixture.reference, &fixture.view).is_ok()
    );
    assert!(
        check_actor_current(&fixture.anchor, &actor, &fixture.reference, &fixture.view).is_ok()
    );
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
        assert!(
            resolve_actor_history(&fixture.anchor, &wrong, &fixture.reference, &fixture.view)
                .is_err()
        );
        assert!(
            check_actor_current(&fixture.anchor, &wrong, &fixture.reference, &fixture.view)
                .is_err()
        );
    }
}

fn fixture() -> Fixture {
    let a_key = DeviceSigningKey::from_secret_bytes([1; 32]);
    let b_key = DeviceSigningKey::from_secret_bytes([2; 32]);
    let a = DeviceDescriptorV1::new(
        DeviceId::new(),
        "A".into(),
        &a_key,
        ReplicationEndpointId::from_bytes([3; 32]),
        1,
    );
    let b = DeviceDescriptorV1::new(
        DeviceId::new(),
        "B".into(),
        &b_key,
        ReplicationEndpointId::from_bytes([4; 32]),
        2,
    );
    let profile = ProfileId::new();
    let relationship = TrustRelationshipV1::sign(
        RelationshipId::new(),
        a.clone(),
        b.clone(),
        [5; 32],
        3,
        &a_key,
        &b_key,
    );
    let forward = ProfileGrantV1::sign(
        relationship.relationship_id,
        RecordId::new(),
        profile,
        b.device_id,
        a.device_id,
        4,
        &a_key,
    );
    let reverse = ProfileGrantV1::sign(
        relationship.relationship_id,
        RecordId::new(),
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
        anchor: anchor.identity,
        actor: signed_identity(&b),
        path: vec![EdgeReference {
            forward_kind: GrantKind::Profile,
            reverse_kind: GrantKind::Profile,
            relationship: *relationship.relationship_id.as_uuid().as_bytes(),
            forward_grant: *forward.record_id.as_uuid().as_bytes(),
            reverse_grant: *reverse.record_id.as_uuid().as_bytes(),
        }],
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
    }
}

#[test]
fn exact_path_resolves_but_claimed_profile_or_disconnected_anchor_does_not() {
    let foreign = fixture();
    let fixture = fixture();
    let key = resolve_historical(&fixture.anchor, &fixture.reference, &fixture.view).unwrap();
    assert_eq!(key.as_bytes(), &fixture.reference.actor.public_key);
    check_current(&fixture.anchor, &fixture.reference, &fixture.view).unwrap();
    assert!(resolve_historical(&foreign.anchor, &fixture.reference, &fixture.view).is_err());
    let mut wrong = fixture.reference.clone();
    wrong.profile = ProfileId::new();
    let wrong_anchor = OwnProfileAnchor {
        profile: wrong.profile,
        ..fixture.anchor
    };
    assert!(resolve_historical(&wrong_anchor, &wrong, &fixture.view).is_err());
    let mut missing = fixture.view.clone();
    missing.profile_grants.clear();
    assert!(resolve_historical(&fixture.anchor, &fixture.reference, &missing).is_err());
    let mut zero = fixture.reference.clone();
    zero.path.clear();
    assert!(resolve_historical(&fixture.anchor, &zero, &fixture.view).is_err());
}

#[test]
fn historical_key_survives_revocation_but_current_use_refuses() {
    let mut fixture = fixture();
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
    assert!(resolve_historical(&fixture.anchor, &fixture.reference, &fixture.view).is_ok());
    assert!(check_current(&fixture.anchor, &fixture.reference, &fixture.view).is_err());
}

#[test]
fn immutable_locator_ignores_unsigned_cosmetics_and_current_projection() {
    let mut fixture = fixture();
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
    assert!(resolve_historical(&fixture.anchor, &fixture.reference, &fixture.view).is_ok());
    fixture.view.relationships[0].joiner.signing_public_key = DevicePublicKey::from_bytes([99; 32]);
    assert!(resolve_historical(&fixture.anchor, &fixture.reference, &fixture.view).is_err());
    assert_ne!(authority_fingerprint(&fixture.view), fingerprint);
}

#[test]
fn path_cycles_and_wrong_record_references_fail_closed() {
    let fixture = fixture();
    let mut reference = fixture.reference.clone();
    let mut back = reference.path[0];
    std::mem::swap(&mut back.forward_grant, &mut back.reverse_grant);
    reference.path.push(back);
    reference.actor = reference.anchor;
    assert!(resolve_historical(&fixture.anchor, &reference, &fixture.view).is_err());
    reference = fixture.reference.clone();
    reference.path[0].reverse_grant = reference.path[0].forward_grant;
    assert!(resolve_historical(&fixture.anchor, &reference, &fixture.view).is_err());
}

#[test]
fn revoking_an_unchosen_path_changes_freshness_even_with_identical_reachability() {
    let mut fixture = fixture();
    let a = fixture.view.local_device.clone();
    let b = fixture.view.devices[0].clone();
    let b_key = DeviceSigningKey::from_secret_bytes([2; 32]);
    // The all-ones relationship sorts after the random v4 original, so the
    // existing graph projection keeps the original path before and after.
    let relation = TrustRelationshipV1::sign(
        RelationshipId::from_uuid(uuid::Uuid::from_bytes([255; 16])),
        a.clone(),
        b.clone(),
        [6; 32],
        5,
        &fixture.key,
        &b_key,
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
        &b_key,
    );
    fixture.view.relationships.push(relation.clone());
    fixture
        .view
        .profile_grants
        .extend([forward.clone(), reverse.clone()]);
    let mut alternative = fixture.reference.clone();
    alternative.path[0].relationship = *relation.relationship_id.as_uuid().as_bytes();
    alternative.path[0].forward_grant = *forward.record_id.as_uuid().as_bytes();
    alternative.path[0].reverse_grant = *reverse.record_id.as_uuid().as_bytes();
    assert_ne!(alternative.id().unwrap(), fixture.reference.id().unwrap());
    check_current(&fixture.anchor, &alternative, &fixture.view).unwrap();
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
    assert!(check_current(&fixture.anchor, &alternative, &fixture.view).is_err());
    assert!(resolve_historical(&fixture.anchor, &alternative, &fixture.view).is_ok());
    check_current(&fixture.anchor, &fixture.reference, &fixture.view).unwrap();
}

#[test]
fn cosmetic_builds_do_not_change_freshness_but_local_incarnation_and_lifecycle_do() {
    let mut fixture = fixture();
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
    assert!(check_current(&fixture.anchor, &fixture.reference, &fixture.view).is_err());
    assert!(resolve_historical(&fixture.anchor, &fixture.reference, &fixture.view).is_ok());
    fixture.view.lifecycles.clear();
    fixture.view.local_device.endpoint_id = ReplicationEndpointId::from_bytes([55; 32]);
    assert_ne!(authority_fingerprint(&fixture.view), fingerprint);
}

#[test]
fn individually_valid_relationships_cannot_splice_inconsistent_device_incarnations() {
    let mut fixture = fixture();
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
    fixture.reference.path.push(EdgeReference {
        forward_kind: GrantKind::Profile,
        reverse_kind: GrantKind::Profile,
        relationship: *relation.relationship_id.as_uuid().as_bytes(),
        forward_grant: *forward.record_id.as_uuid().as_bytes(),
        reverse_grant: *reverse.record_id.as_uuid().as_bytes(),
    });
    fixture.reference.actor = signed_identity(&c);
    fixture.view.relationships.push(relation);
    fixture.view.profile_grants.extend([forward, reverse]);
    assert!(resolve_historical(&fixture.anchor, &fixture.reference, &fixture.view).is_err());
}
