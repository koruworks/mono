// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_api_client::SharingEligibility;

mod absent_files;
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
            PublicIdentity::default()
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
        icon: Some("🦊".into()),
        color: Some("red".into()),
    });
    assert_eq!(
        public_identity(&shared, profile, || panic!(
            "shared identity read a private Profile"
        ))
        .unwrap(),
        PublicIdentity {
            name: Some("Signed public person".into()),
            icon: Some("🦊".into()),
            color: Some("red".into()),
        }
    );
    let ready = observation(profile).status;
    assert_eq!(
        public_identity(&ready, profile, || Ok(PublicIdentity {
            name: Some("Confirmed person".into()),
            icon: Some("🦉".into()),
            color: None,
        }))
        .unwrap(),
        PublicIdentity {
            name: Some("Confirmed person".into()),
            icon: Some("🦉".into()),
            color: None,
        }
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
        icon: None,
        color: Some("blue".into()),
        capable: true,
        change: None,
        absent: None,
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

/// A member who joined holds none of the activation's admission steps, so
/// the Store never calls their copy complete; that is not an unfinished
/// share of theirs. Only the sharer, whose attempt the Store names, is
/// finishing one.
#[test]
fn only_the_sharer_is_finishing_a_share_and_a_joined_member_is_settled() {
    let mut model = Sharing::default();
    let workspace = WorkspaceId::new();
    let profile = ProfileId::new();
    let read = |model: &mut Sharing, status: Observation| {
        let Some(Command::Read { ticket, .. }) = model.open(workspace, profile) else {
            panic!()
        };
        model.receive(Reply {
            ticket,
            workspace,
            result: Ok(status),
        });
        model.active().unwrap().clone()
    };
    let shared = |role, complete, pending: Option<ShareWorkspace>| {
        let mut status = observation(profile);
        status.status.shared = true;
        status.status.eligibility = SharingEligibility::Shared;
        status.status.local_role = Some(role);
        status.status.may_manage = role == koru_api_client::MemberRole::Owner;
        status.status.complete = complete;
        status.status.pending_attempt = pending;
        status
    };
    // A joined Editor: incomplete on this device, no attempt of theirs.
    let joined = read(
        &mut model,
        shared(koru_api_client::MemberRole::Editor, false, None),
    );
    assert!(!joined.finishing_own_share());
    assert!(joined.shared_settled());
    assert!(model.accept("").is_none(), "a member has nothing to resume");
    // The sharer whose activation is not finished: the Store names the attempt.
    let mut model = Sharing::default();
    let sharer = read(
        &mut model,
        shared(
            koru_api_client::MemberRole::Owner,
            false,
            Some(ShareWorkspace::fresh(profile)),
        ),
    );
    assert!(sharer.finishing_own_share());
    assert!(!sharer.shared_settled());
    // The sharer once complete is settled like everyone else.
    let mut model = Sharing::default();
    let done = read(
        &mut model,
        shared(koru_api_client::MemberRole::Owner, true, None),
    );
    assert!(!done.finishing_own_share());
    assert!(done.shared_settled());
    // A former member is not settled: the panel says why instead.
    let mut model = Sharing::default();
    let mut former = shared(koru_api_client::MemberRole::Editor, false, None);
    former.status.eligibility = SharingEligibility::NotMember;
    former.status.local_role = None;
    assert!(!read(&mut model, former).shared_settled());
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

/// A joined member's device never reads the activation complete; their
/// member actions open on their own standing all the same. Only the sharer
/// whose activation is still finishing here, a member no longer, and a
/// workspace not shared keep them closed.
#[test]
fn member_actions_open_on_the_members_own_standing_not_on_complete() {
    let profile = ProfileId::new();
    let mut joined = observation(profile).status;
    joined.shared = true;
    joined.eligibility = SharingEligibility::Shared;
    joined.local_role = Some(koru_api_client::MemberRole::Editor);
    joined.complete = false;
    assert!(member_actions_open(&joined));
    let mut finishing = joined.clone();
    finishing.local_role = Some(koru_api_client::MemberRole::Owner);
    finishing.pending_attempt = Some(ShareWorkspace::fresh(profile));
    assert!(!member_actions_open(&finishing));
    finishing.complete = true;
    assert!(member_actions_open(&finishing));
    let mut former = joined.clone();
    former.eligibility = SharingEligibility::NotMember;
    former.local_role = None;
    assert!(!member_actions_open(&former));
    let mut private = joined.clone();
    private.shared = false;
    assert!(!member_actions_open(&private));
}
