// SPDX-License-Identifier: MPL-2.0
use super::*;
use koru_store_core::collaboration::{Actor, BindingEvidenceId, Generation, MemberProfile};
use koru_store_core::presence::PresenceV1;
use koru_store_core::{DocumentId, ProfileId, WorkspaceId};
use std::time::Duration;

fn id(n: u128) -> PresenceId {
    PresenceId::from_u128(n)
}
fn scope() -> PresenceScope {
    PresenceScope {
        workspace: id(1),
        document: id(2),
    }
}
fn meta() -> SourceMeta {
    SourceMeta {
        workspace: WorkspaceId::from_uuid(id(1)),
        document: DocumentId::from_uuid(id(2)),
        window: id(3),
        actor: Actor {
            profile: ProfileId::from_uuid(id(4)),
            device: [5; 16],
            binding: BindingEvidenceId([6; 32]),
        },
        generation: Generation::Initial,
        endpoint: [7; 32],
        member: Some(MemberProfile {
            icon: None,
            name: "Public person".into(),
            color: Some("blue".into()),
        }),
    }
}
fn admit() -> ServerObservation {
    ServerObservation::Admitted {
        owner: id(8),
        subscription: id(9),
        metadata: meta(),
    }
}
fn update(sequence: u64, privacy: u64) -> ServerObservation {
    ServerObservation::Update {
        owner: id(8),
        subscription: id(9),
        sequence,
        privacy,
        state: PresenceV1::Blocks {
            nodes: vec![id(10)],
            focus: Some(id(10)),
        }
        .into(),
    }
}

#[test]
fn heartbeat_reuses_presentation_state_and_expiry_can_refresh_without_readmission() {
    let now = Instant::now();
    let mut document = ReceivedDocument::new(scope());
    assert!(document.apply(admit(), now).unwrap());
    assert!(document.apply(update(1, 0), now).unwrap());
    let initial = document.snapshot();
    assert!(
        !document
            .apply(update(2, 0), now + Duration::from_secs(5))
            .unwrap()
    );
    let unchanged = document.snapshot();
    assert!(Arc::ptr_eq(
        &initial.peers[0].state,
        &unchanged.peers[0].state
    ));
    assert!(Arc::ptr_eq(
        &initial.peers[0].metadata,
        &unchanged.peers[0].metadata
    ));
    let deadline = document.deadline().unwrap();
    assert_eq!(deadline, now + Duration::from_secs(20));
    assert!(document.maintain(deadline));
    assert!(document.snapshot().peers().is_empty());
    assert!(!document.apply(update(2, 0), deadline).unwrap());
    assert!(document.snapshot().peers().is_empty());
    assert!(document.apply(update(3, 0), deadline).unwrap());
    assert_eq!(document.snapshot().peers().len(), 1);
}

#[test]
fn clear_replaces_location_and_terminal_retirement_cannot_be_revived_by_updates() {
    let now = Instant::now();
    let mut document = ReceivedDocument::new(scope());
    document.apply(admit(), now).unwrap();
    document.apply(update(1, 0), now).unwrap();
    let previous = document.snapshot();
    assert!(
        document
            .apply(
                ServerObservation::Clear {
                    owner: id(8),
                    subscription: id(9),
                    sequence: 2,
                    privacy: 1
                },
                now
            )
            .unwrap()
    );
    assert!(!document.apply(update(100, 0), now).unwrap());
    assert_eq!(document.snapshot().peers()[0].state(), &Presence::online());
    assert!(matches!(
        previous.peers()[0].state().selection,
        PresenceV1::Blocks { .. }
    ));
    assert!(document.apply(update(3, 1), now).unwrap());
    assert!(
        document
            .apply(
                ServerObservation::Retired {
                    owner: id(8),
                    subscription: id(9)
                },
                now
            )
            .unwrap()
    );
    assert!(!document.apply(update(4, 1), now).unwrap());
    assert!(document.snapshot().peers().is_empty());
}

#[test]
fn only_scoped_admission_supplies_immutable_appearance_and_unknown_updates_never_admit() {
    let now = Instant::now();
    let mut document = ReceivedDocument::new(scope());
    assert!(!document.apply(update(1, 0), now).unwrap());
    let mut wrong = meta();
    wrong.document = DocumentId::from_uuid(id(90));
    assert_eq!(
        document.apply(
            ServerObservation::Admitted {
                owner: id(8),
                subscription: id(9),
                metadata: wrong
            },
            now
        ),
        Err(Refused::Scope)
    );
    assert!(document.snapshot().peers().is_empty());
    document.apply(admit(), now).unwrap();
    let mut replacement = meta();
    replacement.member.as_mut().unwrap().name = "Other label".into();
    assert_eq!(
        document.apply(
            ServerObservation::Admitted {
                owner: id(8),
                subscription: id(9),
                metadata: replacement
            },
            now
        ),
        Err(Refused::Stale)
    );
    assert_eq!(
        document.snapshot().peers()[0]
            .metadata()
            .member
            .as_ref()
            .unwrap()
            .name,
        "Public person"
    );
}
