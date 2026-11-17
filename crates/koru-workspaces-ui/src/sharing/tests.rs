// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_api_client::SharingEligibility;

mod delivery;
mod delivery_mark;

#[test]
fn blocked_status_and_shared_members_never_read_optional_private_identity() {
    let profile = ProfileId::new();
    for eligibility in [
        SharingEligibility::PendingAuthority,
        SharingEligibility::CreationSealMissing,
        SharingEligibility::NotLocalOrigin,
        SharingEligibility::UnsupportedContent,
        SharingEligibility::NotMember,
        SharingEligibility::AdmissionRecoveryRequired,
    ] {
        let mut observation = observation(profile);
        observation.status.eligibility = eligibility;
        assert_eq!(
            public_identity(&observation.status, profile, || panic!(
                "blocked status read private identity/profile endpoints"
            ))
            .unwrap(),
            (None, None)
        );
        let mut model = Sharing::default();
        let workspace = WorkspaceId::new();
        let Some(Command::Read { ticket, .. }) = model.open(workspace, profile) else {
            panic!()
        };
        observation.name = None;
        model.receive(Reply {
            ticket,
            workspace,
            result: Ok(observation),
        });
        assert!(!model.active().unwrap().needs_public_name());
        assert_eq!(
            model.active().unwrap().status.as_ref().unwrap().eligibility,
            eligibility
        );
    }
    let mut shared = observation(profile).status;
    shared.shared = true;
    shared.members.push(koru_api_client::WorkspaceMember {
        profile,
        role: koru_api_client::MemberRole::Owner,
        display_name: Some("Signed public person".into()),
        color: Some("red".into()),
    });
    assert_eq!(
        public_identity(&shared, profile, || panic!(
            "shared identity read a private Profile"
        ))
        .unwrap(),
        (Some("Signed public person".into()), Some("red".into()))
    );
    let ready = observation(profile).status;
    assert_eq!(
        public_identity(&ready, profile, || Ok((
            Some("Confirmed person".into()),
            None
        )))
        .unwrap(),
        (Some("Confirmed person".into()), None)
    );
}

#[test]
fn disconnect_clears_busy_without_discarding_an_uncertain_attempt() {
    let mut model = Sharing::default();
    let workspace = WorkspaceId::new();
    let profile = ProfileId::new();
    let Some(Command::Read { ticket, .. }) = model.open(workspace, profile) else {
        panic!()
    };
    model.receive(Reply {
        ticket,
        workspace,
        result: Ok(observation(profile)),
    });
    let Some(Command::Publish { attempt, .. }) = model.accept("") else {
        panic!()
    };
    assert!(model.disconnected());
    assert!(!model.active().unwrap().busy);
    assert_eq!(model.active().unwrap().attempt.as_ref(), Some(&attempt));
    assert!(
        !model.disconnected(),
        "unchanged unavailable state does not redraw forever"
    );
}

fn observation(profile: ProfileId) -> Observation {
    Observation {
        status: WorkspaceSharing {
            eligibility: SharingEligibility::Ready,
            shared: false,
            local_profile: Some(profile),
            local_role: None,
            may_manage: false,
            complete: false,
            pending_attempt: None,
            members: vec![],
        },
        name: Some("Public person".into()),
        color: Some("blue".into()),
        capable: true,
        change: None,
    }
}

#[test]
fn uncertainty_close_reopen_and_profile_switch_keep_exact_explicit_attempt() {
    let mut model = Sharing::default();
    let workspace = WorkspaceId::new();
    let profile = ProfileId::new();
    let Some(Command::Read { ticket, .. }) = model.open(workspace, profile) else {
        panic!()
    };
    model.receive(Reply {
        ticket,
        workspace,
        result: Ok(observation(profile)),
    });
    assert!(
        model.active().unwrap().attempt.is_none(),
        "GET minted a mutation"
    );
    let Some(Command::Publish {
        ticket,
        attempt,
        name,
        ..
    }) = model.accept("")
    else {
        panic!()
    };
    assert!(name.is_none(), "existing name must not be republished");
    assert!(model.accept("").is_none(), "duplicate POST while busy");
    model.close();
    model.receive(Reply {
        ticket,
        workspace,
        result: Err(Error::bare(Code::StorageFailed)),
    });
    assert!(model.open(workspace, ProfileId::new()).is_none());
    assert_eq!(model.active().unwrap().attempt.as_ref(), Some(&attempt));
    let Some(Command::Read { ticket, .. }) = model.open(workspace, profile) else {
        panic!()
    };
    model.receive(Reply {
        ticket,
        workspace,
        result: Ok(observation(profile)),
    });
    let Some(Command::Publish { attempt: retry, .. }) = model.accept("") else {
        panic!()
    };
    assert_eq!(retry, attempt);
}

#[test]
fn durable_incomplete_status_waits_for_explicit_resume_and_stale_answers_are_ignored() {
    let mut model = Sharing::default();
    let workspace = WorkspaceId::new();
    let profile = ProfileId::new();
    let Some(Command::Read { ticket, .. }) = model.open(workspace, profile) else {
        panic!()
    };
    let mut status = observation(profile);
    let attempt = ShareWorkspace::fresh(profile);
    status.status.shared = true;
    status.status.eligibility = SharingEligibility::Shared;
    status.status.may_manage = true;
    status.status.pending_attempt = Some(attempt.clone());
    model.receive(Reply {
        ticket,
        workspace,
        result: Ok(status),
    });
    assert!(!model.active().unwrap().busy, "GET resumed initialization");
    let Some(Command::Publish {
        ticket: publishing,
        attempt: actual,
        name,
        ..
    }) = model.accept("later name")
    else {
        panic!()
    };
    assert_eq!(actual, attempt);
    assert!(name.is_none());
    assert!(!model.receive(Reply {
        ticket,
        workspace,
        result: Ok(observation(profile))
    }));
    assert_eq!(model.active().unwrap().ticket, publishing);
}

#[test]
fn absent_store_capability_cannot_activate_and_missing_name_is_never_profile_label() {
    let mut model = Sharing::default();
    let workspace = WorkspaceId::new();
    let profile = ProfileId::new();
    let Some(Command::Read { ticket, .. }) = model.open(workspace, profile) else {
        panic!()
    };
    let mut status = observation(profile);
    status.capable = false;
    status.name = None;
    model.receive(Reply {
        ticket,
        workspace,
        result: Ok(status),
    });
    assert!(model.accept("Person").is_none());
    model.drafts.get_mut(&workspace).unwrap().capable = true;
    assert!(model.accept("  ").is_none());
    assert_eq!(model.active().unwrap().error, Some(Code::InvalidRequest));
    assert!(model.active().unwrap().attempt.is_none());
}

/// A member change is asked once, only in a shared workspace and only as
/// the pinned Profile; its answer, refusal included, reaches the draft with
/// the sharing that follows it.
#[test]
fn a_member_change_is_asked_once_and_its_answer_reaches_the_draft() {
    use koru_api_client::{MemberAction, MemberChangeOutcome, MemberRefusal};
    let mut model = Sharing::default();
    let workspace = WorkspaceId::new();
    let profile = ProfileId::new();
    let target = ProfileId::new();
    let action = MemberAction::Remove { target, tell: true };
    let Some(Command::Read { ticket, .. }) = model.open(workspace, profile) else {
        panic!("first read");
    };
    // Not shared yet: nothing to change.
    assert!(model.receive(Reply {
        ticket,
        workspace,
        result: Ok(observation(profile)),
    }));
    assert!(model.change(action).is_none());

    let mut shared = observation(profile);
    shared.status.shared = true;
    shared.status.eligibility = SharingEligibility::Shared;
    shared.status.complete = true;
    let Some(Command::Read { ticket, .. }) = model.open(workspace, profile) else {
        panic!("second read");
    };
    assert!(model.receive(Reply {
        ticket,
        workspace,
        result: Ok(shared),
    }));
    let Some(Command::Change {
        ticket,
        workspace: asked,
        change,
    }) = model.change(action)
    else {
        panic!("a shared draft could not ask");
    };
    assert_eq!(
        (asked, change.expected_profile, change.action),
        (workspace, profile, action)
    );
    assert!(
        model.change(action).is_none(),
        "asked twice while in flight"
    );
    let mut after = observation(profile);
    after.status.shared = true;
    after.change = Some((
        action,
        MemberChangeOutcome::Refused {
            reason: MemberRefusal::NotPermitted,
        },
    ));
    assert!(model.receive(Reply {
        ticket,
        workspace,
        result: Ok(after),
    }));
    let draft = model.active().unwrap();
    assert!(!draft.busy);
    assert_eq!(
        draft.change,
        Some((
            action,
            MemberChangeOutcome::Refused {
                reason: MemberRefusal::NotPermitted
            }
        ))
    );
}
