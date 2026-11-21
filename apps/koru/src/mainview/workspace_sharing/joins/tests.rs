// SPDX-License-Identifier: MPL-2.0
use super::*;
use crate::mainview::harness::container;
use koru_store_core::{ProfileId, ids::WorkspaceAdoptionId};
use koru_workspaces_ui::{ProfileRow, WorkspaceLinks, WorkspacesController};

const CODE: &str = "koru-invite:v1:bxwtPkpbTG2OfwobLD1OX5qLfG1eT0o7nC0eDyo7TF1af6TJ7hM4XYKnzPEWO2CFqs_0GT5jiK3S9xxBZouw1epKbGPinFIKvvVQexMuxfmVR3auvr57kkIe6mkURtIsAAAAIvLbpw";
fn panel() -> (
    MainView,
    koru_workspaces_ui::links::WorkspaceFixture,
    ProfileId,
) {
    let (mut view, _) = container();
    let (links, fixture) = WorkspaceLinks::fixture(std::sync::Arc::new(|| {}));
    let mut controller = WorkspacesController::with_links(links);
    let profile = ProfileId::new();
    controller.adopt_profiles(&[ProfileRow {
        id: profile,
        name: "Private organizational label".into(),
    }]);
    *view.workspace_controller.borrow_mut() = controller;
    view.start_workspace_join();
    view.viewport = (800., 600.);
    (view, fixture, profile)
}

fn ready(name_required: bool) -> Preview {
    let code = koru_store_core::admission::code::InvitationCode::parse(CODE).unwrap();
    Preview::Ready {
        consent: koru_api_client::WorkspaceJoinConsent {
            workspace: code.workspace(),
            genesis: koru_store_core::collaboration::FactId([1; 32]),
            instance: code.instance(),
            policy: koru_store_core::collaboration::FactId([2; 32]),
            policy_digest: koru_store_core::admission::Digest([3; 32]),
            inviter: ProfileId::new(),
            role: koru_api_client::MemberRole::Viewer,
            mode: koru_api_client::InvitationMode::OneOff,
            history: true,
            trash: true,
            expires_at_ms: 100,
        },
        workspace_name: "Shared workspace".into(),
        inviter_name: Some("Public inviter".into()),
        inviter_color: None,
        member: (!name_required).then(|| koru_store_core::collaboration::MemberProfile {
            icon: None,
            name: "Confirmed public person".into(),
            color: None,
        }),
        blocker: name_required.then_some(Problem::NameRequired),
        rejoin: None,
    }
}
fn settle_preview(
    view: &mut MainView,
    fixture: &koru_workspaces_ui::links::WorkspaceFixture,
    preview: Preview,
) {
    view.sharing_paste_text(CODE);
    view.join_action("join-check");
    fixture.settle_join_preview(
        preview,
        koru_api_client::WorkspaceJoinPage {
            joins: vec![],
            next: None,
        },
    );
    view.workspace_controller.borrow_mut().poll();
}
#[test]
fn one_paste_consumed_preview_can_explicitly_resume_saved_operation() {
    let (mut view, fixture, profile) = panel();
    assert!(view.sharing_paste_text(CODE));
    view.join_action("join-check");
    assert_eq!(view.workspace_share.as_ref().unwrap().input.raw_text(), "");
    let code = koru_store_core::admission::code::InvitationCode::parse(CODE).unwrap();
    let operation = WorkspaceAdoptionId::new();
    fixture.settle_join_preview(
        Preview::Refused {
            reason: Problem::Consumed,
        },
        koru_api_client::WorkspaceJoinPage {
            joins: vec![koru_api_client::WorkspaceJoinStatus {
                operation,
                expected_profile: profile,
                target_workspace: code.workspace(),
                invitation_instance: code.instance(),
                may_resume_locally: false,
                captured_workspace_name: None,
                state: State::NeedsCode {
                    step: koru_api_client::WorkspaceJoinStep::Bootstrap,
                    progress: Default::default(),
                },
            }],
            next: None,
        },
    );
    view.workspace_controller.borrow_mut().poll();
    let mut scene = Scene::new();
    view.draw_join(&mut scene, Affine::IDENTITY);
    assert!(
        view.workspace_share
            .as_ref()
            .unwrap()
            .frame
            .as_ref()
            .unwrap()
            .rect_of("join-resume")
            .is_some()
    );
    view.join_action("join-resume");
    let controller = view.workspace_controller.borrow();
    let attempt = controller.joins.active().unwrap();
    assert_eq!(attempt.operation, operation);
    assert!(attempt.sent());
    assert!(attempt.busy);
    assert_eq!(view.workspace_share.as_ref().unwrap().input.raw_text(), "");
}
#[test]
fn join_is_profile_scoped_even_from_a_read_only_shared_document_and_respects_higher_modal() {
    let (mut view, _, _) = panel();
    view.shared_document_current = true;
    view.shared_workspace_current = true;
    assert!(view.sharing_accepts_text());
    assert!(view.sharing_paste_text(CODE));
    view.updates_modal = true;
    assert!(!view.sharing_paste_text("must not enter code"));
    assert!(!view.sharing_mouse_down(10., 10.));
    assert_eq!(
        view.workspace_share.as_ref().unwrap().input.raw_text(),
        CODE
    );
}
#[test]
fn paste_surface_pins_actions_in_a_short_viewport_and_keyboard_reveals_input() {
    let (mut view, _, _) = panel();
    view.viewport = (480., 300.);
    let mut scene = Scene::new();
    view.draw_join(&mut scene, Affine::IDENTITY);
    let panel = view.workspace_share.as_ref().unwrap();
    let frame = panel.frame.as_ref().unwrap();
    for action in ["join-close", "join-check"] {
        let r = frame.rect_of(action).unwrap();
        assert!(r.y >= 0. && r.y + r.h <= 300.);
    }
    view.join_key(&Key::Named(NamedKey::Tab), None, ModifiersState::empty());
    view.join_key(&Key::Named(NamedKey::Tab), None, ModifiersState::empty());
    assert!(view.workspace_share.as_ref().unwrap().share_scroll >= 0.);
}

#[test]
fn invalid_code_stays_editable_and_unavailable_preview_rechecks_the_same_sdk_attempt() {
    let (mut view, fixture, _) = panel();
    view.sharing_paste_text("incomplete code");
    view.join_action("join-check");
    let panel = view.workspace_share.as_ref().unwrap();
    assert!(panel.joining.as_ref().unwrap().input_error);
    assert_eq!(panel.input.raw_text(), "incomplete code");
    let input = &mut view.workspace_share.as_mut().unwrap().input;
    input.set_text(&mut view.engine, &"x".repeat(2048));
    input.select_all(&mut view.engine);
    view.sharing_paste_text(CODE);
    assert_eq!(
        view.workspace_share.as_ref().unwrap().input.raw_text(),
        CODE,
        "paste replaces the existing selection"
    );
    view.sharing_paste_text(&"x".repeat(2049));
    assert_eq!(
        view.workspace_share.as_ref().unwrap().input.raw_text(),
        "",
        "an oversized paste must not leave an older code eligible"
    );
    assert!(
        view.workspace_share
            .as_ref()
            .unwrap()
            .joining
            .as_ref()
            .unwrap()
            .input_error
    );
    view.sharing_paste_text(CODE);
    view.join_action("join-check");
    let operation = view
        .workspace_controller
        .borrow()
        .joins
        .active()
        .unwrap()
        .operation;
    fixture.settle_join_preview(
        Preview::Refused {
            reason: Problem::LocalUnavailable,
        },
        koru_api_client::WorkspaceJoinPage {
            joins: vec![],
            next: None,
        },
    );
    view.workspace_controller.borrow_mut().poll();
    let mut scene = Scene::new();
    view.draw_join(&mut scene, Affine::IDENTITY);
    assert!(
        view.workspace_share
            .as_ref()
            .unwrap()
            .frame
            .as_ref()
            .unwrap()
            .rect_of("join-recheck")
            .is_some()
    );
    view.join_action("join-recheck");
    let controller = view.workspace_controller.borrow();
    let attempt = controller.joins.active().unwrap();
    assert_eq!(attempt.operation, operation);
    assert!(attempt.busy);
    assert!(!attempt.sent());
    assert_eq!(view.workspace_share.as_ref().unwrap().input.raw_text(), "");
}

#[test]
fn another_code_retains_the_original_attempt_and_review_restores_it() {
    let (mut view, fixture, profile) = panel();
    settle_preview(
        &mut view,
        &fixture,
        Preview::Refused {
            reason: Problem::LocalUnavailable,
        },
    );
    let original = view
        .workspace_controller
        .borrow()
        .joins
        .active()
        .unwrap()
        .operation;
    view.join_action("join-new");
    assert!(view.workspace_controller.borrow().joins.active().is_none());
    let mut scene = Scene::new();
    view.draw_join(&mut scene, Affine::IDENTITY);
    assert!(
        view.workspace_share
            .as_ref()
            .unwrap()
            .frame
            .as_ref()
            .unwrap()
            .rect_of("join-retained")
            .is_some()
    );
    view.join_action("join-retained");
    let controller = view.workspace_controller.borrow();
    let restored = controller.joins.active().unwrap();
    assert_eq!(restored.operation, original);
    assert_eq!(restored.profile, profile);
    assert!(controller.joins.profile_matches());
    assert_eq!(view.workspace_share.as_ref().unwrap().input.raw_text(), "");
}

#[test]
fn changed_supersession_target_requires_a_new_confirmation_before_queueing() {
    let (mut view, fixture, profile) = panel();
    settle_preview(&mut view, &fixture, ready(false));
    view.join_action("join-accept");
    let operation = view
        .workspace_controller
        .borrow()
        .joins
        .active()
        .unwrap()
        .operation;
    let code = koru_store_core::admission::code::InvitationCode::parse(CODE).unwrap();
    let first = WorkspaceAdoptionId::new();
    let second = WorkspaceAdoptionId::new();
    let mut status = koru_api_client::WorkspaceJoinStatus {
        operation,
        expected_profile: profile,
        target_workspace: code.workspace(),
        invitation_instance: code.instance(),
        may_resume_locally: false,
        captured_workspace_name: None,
        state: State::NeedsSupersession {
            reason: Problem::StorageConflict,
            retained_operation: first,
        },
    };
    fixture.settle_join_status(status.clone());
    view.workspace_controller.borrow_mut().poll();
    view.join_action("join-supersede");
    assert_eq!(
        view.workspace_share
            .as_ref()
            .unwrap()
            .joining
            .as_ref()
            .unwrap()
            .confirm_supersede,
        Some(first)
    );
    view.workspace_controller.borrow_mut().observe_join();
    status.state = State::NeedsSupersession {
        reason: Problem::StorageConflict,
        retained_operation: second,
    };
    fixture.settle_join_status(status);
    view.workspace_controller.borrow_mut().poll();
    view.join_action("join-supersede");
    assert_eq!(
        view.workspace_share
            .as_ref()
            .unwrap()
            .joining
            .as_ref()
            .unwrap()
            .confirm_supersede,
        Some(second)
    );
    assert!(
        !view
            .workspace_controller
            .borrow()
            .joins
            .active()
            .unwrap()
            .busy
    );
    view.join_action("join-supersede");
    assert!(
        view.workspace_controller
            .borrow()
            .joins
            .active()
            .unwrap()
            .busy
    );
}

#[test]
fn ready_and_name_confirmation_keep_actions_reachable_in_short_viewport() {
    for name_required in [false, true] {
        let (mut view, fixture, _) = panel();
        settle_preview(&mut view, &fixture, ready(name_required));
        view.viewport = (480., 300.);
        let mut scene = Scene::new();
        view.draw_join(&mut scene, Affine::IDENTITY);
        let panel = view.workspace_share.as_ref().unwrap();
        let frame = panel.frame.as_ref().unwrap();
        for part in [
            "join-close",
            "join-new",
            if name_required {
                "join-name"
            } else {
                "join-accept"
            },
        ] {
            let rect = frame.rect_of(part).unwrap();
            assert!(rect.y >= 0. && rect.y + rect.h <= 300.);
        }
        if name_required {
            assert_eq!(panel.input.raw_text(), "");
            assert!(panel.joining.as_ref().unwrap().name_input);
        }
    }
}

/// The Join panel showed "not confirmed, retry" for every refusal, a 403
/// included. A `forbidden` in a window whose sharing probe said no now says
/// this window may not change sharing; elsewhere it is still unconfirmed.
#[test]
fn a_join_refused_for_a_missing_scope_says_so() {
    let (mut view, fixture, _profile) = panel();
    settle_preview(&mut view, &fixture, ready(false));
    let (attempt, _, _) = view.join_snapshot();
    let mut attempt = attempt.expect("a Join attempt");
    attempt.error = Some(koru_store_core::Code::Forbidden);
    assert_eq!(
        status(Some(&attempt), true, false),
        Words::SharingNotAllowedHere
    );
    assert_eq!(status(Some(&attempt), false, false), Words::JoinUnknown);
    attempt.error = Some(koru_store_core::Code::StorageFailed);
    assert_eq!(status(Some(&attempt), true, false), Words::JoinUnknown);
}

/// **A copy of the workspace on this device says what happens, and why a
/// Join it refuses is refused** (Q66). A rejoin says what it does before
/// Accept, for a writer and for a viewer; a copy the Join cannot use names the
/// reason the preview gives (another Profile, named; shared again; removed);
/// an Accept the Store refused because a copy is here reads as the copy being
/// in the way, not as an unconfirmed result. Without such a row nothing
/// changes.
#[test]
fn a_copy_of_the_workspace_says_rejoin_or_why_it_is_refused() {
    let (mut view, fixture, _profile) = panel();
    settle_preview(&mut view, &fixture, ready(false));
    let (attempt, _, _) = view.join_snapshot();
    let mut attempt = attempt.expect("a Join attempt");
    let code = koru_store_core::admission::code::InvitationCode::parse(CODE).unwrap();
    // No such row: an ordinary Join, and an Accept refused for a copy reads
    // as before.
    assert!(!view.join_copy_present(Some(&attempt)));
    attempt.error = Some(koru_store_core::Code::WorkspaceExists);
    assert_eq!(status(Some(&attempt), false, false), Words::JoinUnknown);
    attempt.error = None;
    assert_eq!(status(Some(&attempt), false, false), Words::JoinAccept);
    let other = ProfileId::new();
    view.workspace_controller
        .borrow_mut()
        .adopt_rows(&[koru_workspaces_ui::Row {
            id: code.workspace(),
            owner: other,
            name: "Former copy".into(),
            icon: None,
            color: None,
            pinned: false,
            archived: false,
            deleted: true,
            position: 0,
            last_opened_at: None,
            authority: koru_workspaces_ui::Authority::Verified,
            listing_differs: false,
            invited: false,
        }]);
    assert!(view.join_copy_present(Some(&attempt)));
    // The Store refused an Accept because the copy is here.
    attempt.error = Some(koru_store_core::Code::WorkspaceExists);
    assert_eq!(status(Some(&attempt), false, true), Words::JoinCopyPresent);
    attempt.error = None;
    // A rejoin, as a viewer and as a writer.
    let with = |preview: &Preview, rejoin, blocker, role| match preview.clone() {
        Preview::Ready {
            mut consent,
            workspace_name,
            inviter_name,
            inviter_color,
            member,
            ..
        } => {
            consent.role = role;
            Preview::Ready {
                consent,
                workspace_name,
                inviter_name,
                inviter_color,
                member,
                blocker,
                rejoin,
            }
        }
        other => other,
    };
    let base = attempt.preview.clone().expect("a ready preview");
    let rejoin = Some(koru_api_client::WorkspaceRejoin {
        trashed: true,
        member: false,
        set_aside: true,
    });
    attempt.preview = Some(with(
        &base,
        rejoin,
        None,
        koru_api_client::MemberRole::Viewer,
    ));
    assert_eq!(status(Some(&attempt), false, true), Words::JoinRejoinViewer);
    attempt.preview = Some(with(
        &base,
        rejoin,
        None,
        koru_api_client::MemberRole::Editor,
    ));
    assert_eq!(status(Some(&attempt), false, true), Words::JoinRejoin);
    // A copy that still counts the person a member: already a member, not
    // the rejoin message.
    let member = Some(koru_api_client::WorkspaceRejoin {
        trashed: false,
        member: true,
        set_aside: false,
    });
    attempt.preview = Some(with(
        &base,
        member,
        None,
        koru_api_client::MemberRole::Editor,
    ));
    assert_eq!(
        status(Some(&attempt), false, true),
        Words::JoinAlreadyMember
    );
    attempt.preview = Some(with(
        &base,
        member,
        None,
        koru_api_client::MemberRole::Viewer,
    ));
    assert_eq!(
        status(Some(&attempt), false, true),
        Words::JoinAlreadyMemberViewer
    );
    assert!(
        attempt.may_accept(),
        "Accept stays offered: it may be a rejoin"
    );
    // A current member who accepts: the sharer closes the Join as already a
    // member. A plain outcome, with nothing to retry.
    let code = koru_store_core::admission::code::InvitationCode::parse(CODE).unwrap();
    attempt.status = Some(koru_api_client::WorkspaceJoinStatus {
        operation: WorkspaceAdoptionId::new(),
        expected_profile: attempt.profile,
        target_workspace: code.workspace(),
        invitation_instance: code.instance(),
        may_resume_locally: false,
        captured_workspace_name: None,
        state: State::Refused {
            reason: Problem::MembershipChanged,
        },
    });
    assert_eq!(
        status(Some(&attempt), false, true),
        Words::JoinAlreadyMemberOutcome
    );
    assert!(
        !attempt.may_accept(),
        "an already-member outcome offers no retry"
    );
    attempt.status = None;
    // A copy this Join cannot use: the preview's reason, and no Accept.
    for (problem, word) in [
        (Problem::CopyInOtherProfile, Words::JoinCopyOtherProfile),
        (Problem::CopySharedAgain, Words::JoinCopySharedAgain),
        (Problem::CopyRemoved, Words::JoinCopyRemoved),
        (Problem::CopyPresent, Words::JoinCopyPresent),
    ] {
        attempt.preview = Some(with(
            &base,
            None,
            Some(problem),
            koru_api_client::MemberRole::Editor,
        ));
        assert_eq!(status(Some(&attempt), false, true), word);
        assert!(!attempt.may_accept(), "{problem:?} must not offer Accept");
    }
    // The other Profile is named.
    assert_eq!(
        said(Words::JoinCopyOtherProfile, Some("Work")),
        words(Words::JoinCopyOtherProfile).replace("{}", &public_text("Work"))
    );
}
