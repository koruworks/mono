// SPDX-License-Identifier: MPL-2.0
use super::*;
use koru_store_core::{
    Code, Error, ProfileId, creation::Retry, profile_units::binding::DeviceIdentity,
};

fn attempt() -> CreationAttempt {
    CreationAttempt::RequiredIssuer {
        retry: Retry::fresh(DeviceIdentity {
            device: [1; 16],
            public_key: [2; 32],
            endpoint: [3; 32],
        }),
    }
}

fn body(request: &Request) -> serde_json::Value {
    match request {
        Request::Workspace(body) => serde_json::to_value(body).unwrap(),
        Request::Profile(body) => serde_json::to_value(body).unwrap(),
    }
}

#[test]
fn ordinary_and_welcome_lost_responses_keep_every_field_and_never_refresh_context() {
    let requests = [
        Request::Workspace(NewWorkspace {
            creation: None,
            owner: ProfileId::new(),
            name: "Research".into(),
        }),
        Request::Profile(CreateProfileWithWorkspace {
            creation: None,
            id: ProfileId::new(),
            name: "Work".into(),
            collaboration_display_name: Some("Ana".into()),
            locale: Some("fr-CH".into()),
            purpose: Some("work".into()),
            avatar: Some("blue".into()),
            icon: Some("A".into()),
            color: Some("blue".into()),
            workspace: crate::FirstWorkspace {
                name: "Research".into(),
                icon: Some("R".into()),
                color: Some("green".into()),
            },
        }),
    ];
    for request in requests {
        let first =
            request.execute_with(|| Ok(attempt()), |_| Err(Error::bare(Code::StorageFailed)));
        assert!(first.submitted);
        assert!(first.request.exact_retry());
        let retained = body(&first.request);
        let second = first.request.execute_with(
            || panic!("retry refreshed context"),
            |request| {
                assert_eq!(body(request), retained);
                // A protected 404/unavailable result is returned, never downgraded.
                Err(Error::bare(Code::CreationUnavailable))
            },
        );
        assert!(second.submitted);
        assert_eq!(body(&second.request), retained);
        assert!(second.result.is_err());
    }
}

#[test]
fn failed_context_never_submits_or_selects_legacy_and_legacy_is_not_exact() {
    let request = Request::Workspace(NewWorkspace {
        creation: None,
        owner: ProfileId::new(),
        name: "Notes".into(),
    });
    let failed = request.clone().execute_with(
        || Err(Error::bare(Code::CreationUnavailable)),
        |_| panic!("POST after context failure"),
    );
    assert!(!failed.submitted);
    assert!(failed.request.attempt().is_none());
    let legacy = request.execute_with(
        || Ok(CreationAttempt::LegacyUnsealed),
        |_| Err(Error::bare(Code::StorageFailed)),
    );
    assert!(legacy.submitted);
    assert!(!legacy.request.exact_retry());
}
