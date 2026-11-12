// SPDX-License-Identifier: MPL-2.0

//! The real identity database in memory, the real issuance path and device
//! key, and the real own-Profile verifier. The Store's live Profile list is
//! the only input a test writes by hand: `(id, created_at)` exactly as
//! `client.store().profiles()` answers it, where a completed Welcome
//! creation's `created_at` is its seal's time (pinned on the Store side by
//! `koru-store-sqlite`'s custody test).

use super::*;
use koru_account_runtime::identity::SqliteTrustRepository;
use koru_device::collaboration::own_profile::verify_origin;
use koru_device::{
    DeviceDescriptorV1, DeviceId, DeviceSigningKey, ProfileLifecycleStateV1, ProfileLifecycleV1,
    RecordId, ReplicationEndpointSecret, TrustRepository,
};
use koru_store_core::creation::{Intent, ProfileFields, Request, Retry, Seal, WorkspaceFields};

struct Device {
    repository: SqliteTrustRepository,
    key: DeviceSigningKey,
}

fn device() -> Device {
    let mut repository = SqliteTrustRepository::in_memory().unwrap();
    let key = DeviceSigningKey::generate();
    let endpoint = ReplicationEndpointSecret::from_secret_bytes([18; 32]);
    repository
        .initialize(&DeviceDescriptorV1::new(
            DeviceId::new(),
            "Here".into(),
            &key,
            endpoint.endpoint_id(),
            1,
        ))
        .unwrap();
    Device { repository, key }
}

impl Device {
    /// One issuance through the real journal; `welcome` selects a new Profile.
    fn issue(&mut self, profile: ProfileId, welcome: bool, at: i64) -> Seal {
        let request = Request {
            retry: Retry {
                operation: uuid::Uuid::new_v4(),
                issuer: self.repository.creation_issuer().unwrap(),
            },
            intent: Intent {
                profile,
                welcome: welcome.then(|| ProfileFields {
                    name: "Personal".into(),
                    collaboration_display_name: Some("Person".into()),
                    locale: "en".into(),
                    purpose: None,
                    avatar: None,
                    icon: None,
                    color: None,
                }),
                workspace: WorkspaceFields {
                    name: "First".into(),
                    icon: None,
                    color: None,
                },
            },
        };
        self.repository
            .issue_workspace_creation(&request, &self.key, at)
            .unwrap()
    }

    fn bindings(&self, live: &[(ProfileId, i64)]) -> Vec<LocalBinding> {
        let view = self.repository.trust_view().unwrap();
        local_bindings(&view, &self.repository.profile_creations().unwrap(), live)
    }
}

fn profiles(bindings: &[LocalBinding]) -> Vec<ProfileId> {
    bindings.iter().map(|binding| binding.profile).collect()
}

/// Decisive test 5: a Profile created and completed here is anchored with a
/// zero-edge reference naming exactly this device; one that arrived by sync,
/// one whose creation never completed, a workspace creation inside an
/// existing Profile, a deleted Profile and one completed for another
/// creation's Profile are not; two created here are both anchored and stay
/// distinct.
#[test]
fn only_profiles_created_and_completed_here_are_anchored() {
    let mut here = device();
    let identity = signed_identity(&here.repository.trust_view().unwrap().local_device);
    assert!(here.bindings(&[]).is_empty());

    let (first, second) = (ProfileId::new(), ProfileId::new());
    here.issue(first, true, 1_000);
    here.issue(second, true, 2_000);
    // A workspace in an existing Profile is not a Profile creation.
    let existing = ProfileId::new();
    here.issue(existing, false, 3_000);
    // A Welcome creation that was signed and never completed.
    let incomplete = ProfileId::new();
    here.issue(incomplete, true, 4_000);
    // A Profile created on another device and synced here: live, never
    // issued here.
    let synced = ProfileId::new();
    // A Welcome request for a Profile that already existed here (synced): the
    // Store refuses it, and the row keeps the other device's creation time.
    let reused = ProfileId::new();
    here.issue(reused, true, 5_000);

    let live = [
        (first, 1_000),
        (second, 2_000),
        (existing, 3_000),
        (synced, 1_500),
        (reused, 900),
    ];
    let bindings = here.bindings(&live);
    assert_eq!(profiles(&bindings), {
        let mut both = vec![first, second];
        both.sort();
        both
    });
    // Each is the zero-edge origin claim of exactly this device for its own
    // Profile, and the two are distinct evidence.
    let mut evidence = Vec::new();
    for binding in &bindings {
        let reference = BindingReference::decode(&binding.reference).unwrap();
        assert_eq!(reference.profile(), binding.profile);
        assert_eq!(reference.actor(), identity);
        let verified = verify_origin(
            &BindingRoot::Device(OwnProfileAnchor {
                profile: binding.profile,
                identity,
            }),
            &reference,
        )
        .unwrap();
        evidence.push(verified.evidence());
    }
    assert_ne!(evidence[0], evidence[1]);
    // The same evidence publishes the same bytes in the same order: nothing
    // would drain on the next pass.
    assert_eq!(here.bindings(&live), bindings);

    // Deleted (or removed) on this device: it leaves the live list and its
    // binding goes; restored, it comes back.
    assert_eq!(profiles(&here.bindings(&live[1..])), vec![second]);
    assert_eq!(here.bindings(&live), bindings);
}

/// The trust view's hosted lifecycle saying "deleted" ends the binding even
/// while the Store still lists the Profile.
#[test]
fn a_profile_the_trust_view_records_deleted_is_not_published() {
    let mut here = device();
    let profile = ProfileId::new();
    here.issue(profile, true, 1_000);
    let mut view = here.repository.trust_view().unwrap();
    let creations = here.repository.profile_creations().unwrap();
    assert_eq!(
        profiles(&local_bindings(&view, &creations, &[(profile, 1_000)])),
        vec![profile]
    );
    view.lifecycles.insert(
        profile,
        ProfileLifecycleV1::sign(
            RecordId::new(),
            view.local_device.device_id,
            profile,
            ProfileLifecycleStateV1::Deleted,
            2,
            uuid::Uuid::new_v4(),
            2_000,
            &here.key,
        ),
    );
    assert!(local_bindings(&view, &creations, &[(profile, 1_000)]).is_empty());
}

/// Another device's issuance journal, even for the same Profile and time,
/// anchors nothing on this device: the seal names the other identity.
#[test]
fn an_issuance_signed_by_another_identity_anchors_nothing() {
    let mut there = device();
    let here = device();
    let profile = ProfileId::new();
    there.issue(profile, true, 1_000);
    let theirs = there.repository.profile_creations().unwrap();
    assert_eq!(theirs.len(), 1);
    let view = here.repository.trust_view().unwrap();
    assert!(local_bindings(&view, &theirs, &[(profile, 1_000)]).is_empty());
}

/// Over the bound the earliest-created Profiles are published, never a later
/// one in place of an earlier one.
#[test]
fn the_published_list_is_bounded_and_keeps_the_earliest() {
    let mut here = device();
    let mut live = Vec::new();
    for index in 0..(MAX_LOCAL_BINDINGS as i64 + 3) {
        let profile = ProfileId::new();
        here.issue(profile, true, 1_000 + index);
        live.push((profile, 1_000 + index));
    }
    let bindings = here.bindings(&live);
    assert_eq!(bindings.len(), MAX_LOCAL_BINDINGS);
    let mut earliest: Vec<ProfileId> = live[..MAX_LOCAL_BINDINGS]
        .iter()
        .map(|(profile, _)| *profile)
        .collect();
    earliest.sort();
    assert_eq!(profiles(&bindings), earliest);
}
