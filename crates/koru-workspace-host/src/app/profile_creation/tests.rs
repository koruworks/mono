// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_api_client::creation::{Outcome, Request};

fn create(
    retained: Option<koru_api_client::CreateProfileWithWorkspace>,
    publish: impl FnOnce(koru_api_client::CreateProfileWithWorkspace) -> Outcome,
) -> OnboardingCreation {
    create_onboarding_profile(
        None,
        koru_core::ProfileId::new(),
        Some("Ana"),
        "Personal",
        "Notes",
        None,
        None,
        None,
        None,
        retained,
        publish,
    )
}

fn retained(
    creation: koru_api_client::CreationAttempt,
) -> koru_api_client::CreateProfileWithWorkspace {
    koru_api_client::CreateProfileWithWorkspace {
        creation: Some(creation),
        id: koru_store_core::ProfileId::new(),
        name: "Submitted Profile".into(),
        collaboration_display_name: Some("Submitted owner".into()),
        locale: Some("fr-CH".into()),
        purpose: Some("work".into()),
        avatar: None,
        icon: Some("A".into()),
        color: Some("blue".into()),
        workspace: koru_api_client::FirstWorkspace {
            name: "Submitted workspace".into(),
            icon: Some("R".into()),
            color: Some("green".into()),
        },
    }
}

fn required() -> koru_api_client::CreationAttempt {
    koru_api_client::CreationAttempt::RequiredIssuer {
        retry: koru_store_core::creation::Retry::fresh(
            koru_store_core::profile_units::binding::DeviceIdentity {
                device: [1; 16],
                public_key: [2; 32],
                endpoint: [3; 32],
            },
        ),
    }
}

#[test]
fn publication_conflict_is_distinct_from_a_retryable_transport_failure() {
    let result = create(None, |request| {
        assert_eq!(request.collaboration_display_name.as_deref(), Some("Ana"));
        assert_eq!(request.name, "Personal");
        Request::Profile(request).failed(
            true,
            koru_store_core::Error::bare(koru_store_core::Code::ProfileExists),
        )
    });
    assert!(matches!(result, OnboardingCreation::Conflict));
}

#[test]
fn a_retry_publishes_the_retained_body_and_attempt_not_the_form_values() {
    for attempt in [required(), koru_api_client::CreationAttempt::LegacyUnsealed] {
        let submitted = retained(attempt);
        let expected = format!("{submitted:?}");
        let result = create(Some(submitted), |request| {
            assert_eq!(
                format!("{request:?}"),
                expected,
                "every submitted field and the prepared attempt are unchanged"
            );
            Request::Profile(request).failed(
                true,
                koru_store_core::Error::bare(koru_store_core::Code::StorageFailed),
            )
        });
        let OnboardingCreation::Unconfirmed {
            request, submitted, ..
        } = result
        else {
            panic!("an unanswered POST is unconfirmed");
        };
        assert!(submitted);
        assert_eq!(format!("{request:?}"), expected);
    }
}

#[test]
fn an_uncertain_post_stays_submitted_through_a_later_pre_post_failure() {
    let submitted = retained(required());
    let expected = format!("{submitted:?}");
    // The retry could not even reach the worker (busy, closed, no client).
    let result = create(Some(submitted), |request| {
        Request::Profile(request).failed(
            false,
            koru_store_core::Error::bare(koru_store_core::Code::CreationUnavailable),
        )
    });
    let OnboardingCreation::Unconfirmed {
        request, submitted, ..
    } = result
    else {
        panic!("a retained request never becomes editable");
    };
    assert!(submitted, "the earlier POST may still have been saved");
    assert_eq!(format!("{request:?}"), expected);
}

#[test]
fn a_first_failure_before_any_post_is_editable() {
    let result = create(None, |request| {
        Request::Profile(request).failed(
            false,
            koru_store_core::Error::bare(koru_store_core::Code::CreationUnavailable),
        )
    });
    let OnboardingCreation::Unconfirmed {
        request, submitted, ..
    } = result
    else {
        panic!("the request is still returned for the form");
    };
    assert!(!submitted);
    assert!(
        request.creation.is_none(),
        "a failed lookup selected no mode"
    );
}

/// **A broken installation says it needs repair, in the reader's language**
/// (welcome Q-D): the retryable message is the `SetupInstallationNeedsRepair`
/// row, with no template name and no technical cause in it — there is no
/// other template to choose, and the cause goes to the log.
#[test]
fn installation_needs_repair_is_localized_and_names_no_template() {
    for lang in koru_i18n::Lang::ALL {
        let result = koru_i18n::with_current(lang, || {
            installation_needs_repair("packaged Workspace template empty is missing")
        });
        let OnboardingCreation::Retryable { message } = result else {
            panic!("{}: a missing packaged file is retryable", lang.tag());
        };
        assert_eq!(
            message,
            koru_i18n::t(lang, koru_i18n::Key::SetupInstallationNeedsRepair),
            "{}",
            lang.tag()
        );
        for word in ["empty", "template", "Template", "packaged"] {
            assert!(
                !message.contains(word),
                "{}: the repair sentence names {word:?}: {message}",
                lang.tag()
            );
        }
    }
}
