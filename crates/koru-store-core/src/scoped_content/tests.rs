// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::collaboration::BindingEvidenceId;
use crate::ports::UpdateOrigin;

fn delivery() -> Delivery {
    Delivery {
        content_origin: ContentOrigin::Opaque,
        actor: Actor {
            profile: ProfileId::new(),
            device: [255; 16],
            binding: BindingEvidenceId([255; 32]),
        },
        generation: Generation::Granted(FactId([255; 32])),
        carrier: Carrier::RemoteDevice {
            relationship_id: [255; 16],
            device_id: [255; 16],
            endpoint_id: [255; 32],
        },
        reported_author: Some(ReportedAuthor {
            profile: ProfileId::new(),
            device: Some([255; 16]),
        }),
    }
}

#[test]
fn collaborator_delivery_round_trips_without_changing_legacy_carriers() {
    let carriers = [
        Carrier::Store {},
        Carrier::LocalClient {
            client_id: crate::ClientId::new(),
        },
        delivery().carrier,
        Carrier::Cloud {
            logical_replica_id: [3; 16],
        },
        Carrier::Collaborator {
            endpoint_id: [255; 32],
        },
    ];
    for carrier in carriers {
        let mut delivery = delivery();
        delivery.carrier = carrier;
        delivery.validate().unwrap();
        let origin = UpdateOrigin::SharedContentV1 { delivery };
        let encoded = serde_json::to_vec(&origin).unwrap();
        assert!(encoded.len() <= MAX_PROVENANCE_BYTES);
        assert_eq!(
            serde_json::from_slice::<UpdateOrigin>(&encoded).unwrap(),
            origin
        );
    }
    let mut encoded = serde_json::to_value(Carrier::Collaborator {
        endpoint_id: [7; 32],
    })
    .unwrap();
    assert_eq!(encoded["kind"], "collaborator");
    assert_eq!(encoded["endpoint_id"], serde_json::json!(vec![7; 32]));
    encoded["actor"] = "not authority".into();
    assert!(serde_json::from_value::<Carrier>(encoded).is_err());
    assert!(
        serde_json::from_str::<Carrier>(r#"{"kind":"future_collaborator","endpoint_id":[]}"#)
            .is_err()
    );
}

#[test]
fn strict_versioned_provenance_has_a_bounded_maximum_and_keeps_legacy_bytes() {
    let origin = UpdateOrigin::SharedContentV1 {
        delivery: delivery(),
    };
    let encoded = serde_json::to_vec(&origin).unwrap();
    assert!(encoded.len() <= MAX_PROVENANCE_BYTES);
    assert_eq!(
        serde_json::from_slice::<UpdateOrigin>(&encoded).unwrap(),
        origin
    );
    assert_eq!(
        serde_json::to_string(&UpdateOrigin::Store).unwrap(),
        r#"{"kind":"store"}"#
    );
    for legacy in [
        r#"{"kind":"store"}"#,
        r#"{"kind":"cloud","logical_replica_id":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0]}"#,
    ] {
        let decoded: UpdateOrigin = serde_json::from_str(legacy).unwrap();
        assert_eq!(serde_json::to_string(&decoded).unwrap(), legacy);
    }
    let mut value = serde_json::to_value(&origin).unwrap();
    value["delivery"]["carrier"]["verified"] = true.into();
    assert!(serde_json::from_value::<UpdateOrigin>(value).is_err());
    let mut value = serde_json::to_value(&origin).unwrap();
    value["kind"] = "shared_content_v2".into();
    assert!(serde_json::from_value::<UpdateOrigin>(value).is_err());
    let mut value = serde_json::to_value(&origin).unwrap();
    value["delivery"]["content_origin"] = "direct".into();
    assert!(serde_json::from_value::<UpdateOrigin>(value).is_err());
    let mut value = serde_json::to_value(&origin).unwrap();
    value["delivery"]["reported_author"]["name"] = "unbounded names are not stored".into();
    assert!(serde_json::from_value::<UpdateOrigin>(value).is_err());
}

#[test]
fn batch_limits_are_aggregate_and_inclusive() {
    let mut batch = ContentBatch {
        frames: vec![vec![0; MAX_BATCH_BYTES]],
        reported_author: None,
    };
    batch.validate().unwrap();
    batch.frames[0].push(0);
    assert_eq!(batch.validate().unwrap_err().code(), Code::PayloadTooLarge);
    batch.frames = vec![vec![]; MAX_BATCH_FRAMES];
    batch.validate().unwrap();
    batch.frames.push(vec![]);
    assert_eq!(batch.validate().unwrap_err().code(), Code::PayloadTooLarge);
    batch.frames.clear();
    assert_eq!(batch.validate().unwrap_err().code(), Code::InvalidRequest);
}

#[test]
fn shared_content_v1_has_a_literal_storage_vector() {
    let literal = r#"{"kind":"shared_content_v1","delivery":{"content_origin":"opaque","actor":{"profile":"11111111-1111-4111-8111-111111111111","device":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0],"binding":[1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1,1]},"generation":"Initial","carrier":{"kind":"store"},"reported_author":null}}"#;
    let decoded: UpdateOrigin = serde_json::from_str(literal).unwrap();
    assert_eq!(serde_json::to_string(&decoded).unwrap(), literal);
    let UpdateOrigin::SharedContentV1 { delivery } = decoded else {
        panic!("shared provenance")
    };
    assert_eq!(
        delivery.actor.profile,
        ProfileId::parse("11111111-1111-4111-8111-111111111111").unwrap()
    );
    assert_eq!(delivery.content_origin, ContentOrigin::Opaque);
    assert_eq!(delivery.generation, Generation::Initial);
    assert_eq!(delivery.reported_author, None);
}

#[test]
fn invalidation_and_exact_scope_are_not_queue_admission() {
    let target = Target {
        workspace: WorkspaceId::new(),
        resource: DocumentId::new(),
        genesis: FactId([1; 32]),
    };
    let context = Context {
        target,
        actor: delivery().actor,
        generation: Generation::Initial,
        ceiling: Ceiling::Read,
        carrier: Carrier::Store {},
        fence: AccessFence::default(),
    };
    context.check_target(target).unwrap();
    for changed in [
        Target {
            workspace: WorkspaceId::new(),
            ..target
        },
        Target {
            resource: DocumentId::new(),
            ..target
        },
        Target {
            genesis: FactId([2; 32]),
            ..target
        },
    ] {
        assert_eq!(
            context.check_target(changed).unwrap_err().code(),
            Code::Forbidden
        );
    }
    context.fence.invalidate().unwrap();
    assert_eq!(
        context
            .fence
            .with_current::<()>(|| panic!("invalidated effect"))
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
}
