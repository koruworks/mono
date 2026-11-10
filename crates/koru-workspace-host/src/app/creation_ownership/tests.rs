// SPDX-License-Identifier: MPL-2.0
use super::*;

fn request(
    creation: Option<koru_api_client::CreationAttempt>,
) -> koru_api_client::CreateProfileWithWorkspace {
    koru_api_client::CreateProfileWithWorkspace {
        creation,
        id: koru_store_core::ProfileId::new(),
        name: "Profile".into(),
        collaboration_display_name: Some("Ana".into()),
        locale: None,
        purpose: None,
        avatar: None,
        icon: None,
        color: None,
        workspace: koru_api_client::FirstWorkspace {
            name: "Work".into(),
            icon: None,
            color: None,
        },
    }
}

fn legacy() -> koru_api_client::CreateProfileWithWorkspace {
    request(Some(koru_api_client::CreationAttempt::LegacyUnsealed))
}

fn required() -> koru_api_client::CreateProfileWithWorkspace {
    request(Some(koru_api_client::CreationAttempt::RequiredIssuer {
        retry: koru_store_core::creation::Retry::fresh(
            koru_store_core::profile_units::binding::DeviceIdentity {
                device: [1; 16],
                public_key: [2; 32],
                endpoint: [3; 32],
            },
        ),
    }))
}

/// The wire body has no `PartialEq`; its debug form names every field.
fn body(request: &koru_api_client::CreateProfileWithWorkspace) -> String {
    format!("{request:?}")
}

fn proposed(request: &koru_api_client::CreateProfileWithWorkspace) -> koru_core::ProfileId {
    koru_core::ProfileId::from_uuid(request.id.as_uuid())
}

#[test]
fn unrelated_form_cannot_consume_an_uncertain_request_and_stale_retry_never_becomes_fresh() {
    let a = WindowId::from(1u64);
    let b = WindowId::from(2u64);
    let request = legacy();
    let profile = proposed(&request);
    let mut retries = ProfileRetries::from([(a, (4, request.clone()))]);
    // Another window's fresh form leaves A's request alone.
    assert!(
        retained_profile(&mut retries, b, 4, koru_core::ProfileId::new(), false)
            .unwrap()
            .is_none()
    );
    assert!(retries.contains_key(&a));
    assert_eq!(
        body(
            &retained_profile(&mut retries, a, 4, profile, true)
                .unwrap()
                .unwrap()
        ),
        body(&request),
        "a retry publishes the complete retained body"
    );
    assert!(retries.contains_key(&a), "retained through a failed start");
    assert!(
        retained_profile(&mut retries, a, 5, profile, true).is_err(),
        "stale generation"
    );
    assert!(retained_profile(&mut retries, a, 4, koru_core::ProfileId::new(), true).is_err());
    assert!(
        retained_profile(&mut retries, b, 4, profile, true).is_err(),
        "another window's token"
    );
    assert!(
        retained_profile(&mut retries, a, 4, profile, false).is_err(),
        "a fresh submission cannot reuse an unresolved proposed Profile"
    );
    assert!(retries.contains_key(&a));
    // Start over: the replacement form proposes another Profile.
    assert!(
        retained_profile(&mut retries, a, 4, koru_core::ProfileId::new(), false)
            .unwrap()
            .is_none()
    );
    assert!(!retries.contains_key(&a));
}

#[test]
fn unconfirmed_results_choose_exact_limited_lost_or_editable_and_never_guess_legacy() {
    assert_eq!(Unresolved::of(Some(&required()), true), Unresolved::Exact);
    assert_eq!(Unresolved::of(Some(&legacy()), true), Unresolved::Limited);
    // Submitted, but the worker's prepared attempt never came back.
    assert_eq!(Unresolved::of(Some(&request(None)), true), Unresolved::Lost);
    assert_eq!(Unresolved::of(None, true), Unresolved::Lost);
    for request in [required(), legacy(), request(None)] {
        assert_eq!(Unresolved::of(Some(&request), false), Unresolved::Editable);
    }
}

#[test]
fn recording_retains_only_what_can_be_retried_and_only_for_its_own_window() {
    let a = WindowId::from(1u64);
    let b = WindowId::from(2u64);
    let mut retries = ProfileRetries::new();
    let exact = required();
    assert_eq!(
        record_unconfirmed(&mut retries, a, 4, exact.clone(), true),
        Unresolved::Exact
    );
    assert_eq!(retries[&a].0, 4);
    assert_eq!(body(&retries[&a].1), body(&exact));
    let lost = request(None);
    assert_eq!(
        record_unconfirmed(&mut retries, b, 4, lost, true),
        Unresolved::Lost
    );
    assert!(
        !retries.contains_key(&b),
        "nothing to retry is not retained"
    );
    assert_eq!(
        body(&retries[&a].1),
        body(&exact),
        "another window's request is untouched"
    );
    assert_eq!(
        record_unconfirmed(&mut retries, b, 4, legacy(), false),
        Unresolved::Editable
    );
    assert!(!retries.contains_key(&b));
}

#[test]
fn a_busy_refusal_restores_the_submitting_form_only() {
    let a = WindowId::from(1u64);
    let b = WindowId::from(2u64);
    let exact = required();
    let profile = proposed(&exact);
    let retries = ProfileRetries::from([(a, (4, exact))]);
    assert_eq!(busy_state(&retries, a, 4, profile, true), Unresolved::Exact);
    assert_eq!(busy_state(&retries, a, 5, profile, true), Unresolved::Lost);
    assert_eq!(
        busy_state(&retries, b, 4, koru_core::ProfileId::new(), false),
        Unresolved::Editable,
        "an unrelated fresh form is editable again, never left Finishing"
    );
    assert_eq!(busy_state(&retries, b, 4, profile, true), Unresolved::Lost);
}

#[test]
fn pruning_drops_closed_windows_and_old_generations() {
    let a = WindowId::from(1u64);
    let b = WindowId::from(2u64);
    let mut retries = ProfileRetries::from([(a, (4, legacy())), (b, (4, required()))]);
    prune_profile_retries(&mut retries, 4, |window| window == b);
    assert!(!retries.contains_key(&a) && retries.contains_key(&b));
    prune_profile_retries(&mut retries, 5, |_| true);
    assert!(retries.is_empty());
}

#[test]
fn hosted_finish_can_only_target_its_original_live_window_generation_and_form() {
    let source = WindowId::from(1u64);
    let profile = koru_core::ProfileId::new();
    let origin = Some((source, 4, profile));
    assert_eq!(
        connected_target(origin, source, 4, profile, true, true),
        Some(source)
    );
    assert_eq!(
        connected_target(origin, source, 5, profile, true, true),
        None
    );
    assert_eq!(
        connected_target(origin, source, 4, profile, false, true),
        None
    );
    assert_eq!(
        connected_target(origin, source, 4, profile, true, false),
        None,
        "a closed and replaced form in the same window"
    );
    assert_eq!(
        connected_target(origin, source, 4, koru_core::ProfileId::new(), true, true),
        None
    );
    assert_eq!(
        connected_target(origin, WindowId::from(2u64), 4, profile, true, true),
        None
    );
    assert_eq!(connected_target(None, source, 4, profile, true, true), None);
}
