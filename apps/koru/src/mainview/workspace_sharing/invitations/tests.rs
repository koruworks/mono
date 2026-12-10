// SPDX-License-Identifier: MPL-2.0
use super::*;
use crate::mainview::harness::container;
use koru_store_core::{ProfileId, WorkspaceId};
use koru_workspaces_ui::{WorkspaceLinks, WorkspacesController};
use std::sync::Arc;

fn preview(
    role: MemberRole,
) -> (
    MainView,
    ShareDraft,
    InviteDraft,
    koru_workspaces_ui::links::WorkspaceFixture,
) {
    let (mut view, _) = container();
    let workspace = WorkspaceId::new();
    let profile = ProfileId::new();
    let (links, fixture) = WorkspaceLinks::fixture(Arc::new(|| {}));
    let mut controller = WorkspacesController::with_links(links);
    controller.adopt_rows(&[koru_workspaces_ui::Row {
        id: workspace,
        owner: profile,
        name: "Workspace".into(),
        icon: None,
        color: None,
        pinned: false,
        archived: false,
        deleted: false,
        position: 0,
        last_opened_at: None,
        authority: koru_workspaces_ui::Authority::Verified,
        listing_differs: false,
        invited: false,
    }]);
    controller.open_sharing(workspace, profile);
    fixture.settle_sharing(
        Ok(koru_api_client::WorkspaceSharing {
            eligibility: koru_api_client::SharingEligibility::Shared,
            shared: true,
            local_profile: Some(profile),
            local_role: Some(role),
            may_manage: true,
            complete: true,
            pending_attempt: None,
            members: vec![koru_api_client::WorkspaceMember {
                profile,
                role,
                display_name: Some("Public name".into()),
                icon: None,
                color: Some("blue".into()),
            }],
        }),
        None,
        None,
        true,
    );
    controller.poll();
    controller.invitations.open(workspace, profile);
    let share = controller.sharing.active().unwrap().clone();
    let invite = controller.invitations.active().unwrap().clone();
    *view.workspace_controller.borrow_mut() = controller;
    let mut panel = SharePanel::new(&mut view.engine, "Workspace".into());
    panel.inviting = true;
    view.workspace_share = Some(panel);
    (view, share, invite, fixture)
}

#[test]
fn admin_invites_use_their_real_role_ceiling_and_mode_defaults() {
    let (mut view, share, invite, _fixture) = preview(MemberRole::Admin);
    assert!(may_invite(&share));
    assert!(
        !choices(&invite, &share)
            .iter()
            .any(|control| control.part == "invite-admin")
    );
    view.invitation_action("invite-open");
    let options = view
        .workspace_controller
        .borrow()
        .invitations
        .active()
        .unwrap()
        .options;
    assert_eq!(options.mode, InvitationMode::Open);
    assert_eq!(options.lifetime, Lifetime::Week);
    view.invitation_action("invite-month");
    view.invitation_action("invite-one");
    assert_eq!(
        view.workspace_controller
            .borrow()
            .invitations
            .active()
            .unwrap()
            .options
            .lifetime,
        Lifetime::Day
    );
    let (_, viewer, _, _viewer_fixture) = preview(MemberRole::Viewer);
    assert!(!may_invite(&viewer));
}

#[test]
fn a_short_invitation_viewport_keeps_actions_reachable_and_scrolls_disclosures() {
    let (mut view, share, invite, _fixture) = preview(MemberRole::Owner);
    let mut scene = Scene::new();
    let panel = view.workspace_share.as_mut().unwrap();
    panel.draw_invitation(
        &mut scene,
        Affine::IDENTITY,
        &mut view.engine,
        (480., 360.),
        &invite,
        &share,
    );
    let frame = panel.frame.as_ref().unwrap();
    for part in ["invite-back", "invite-create"] {
        let rect = frame.rect_of(part).unwrap();
        assert!(
            rect.y >= 0. && rect.y + rect.h <= 360.,
            "{part} is clipped: {rect:?}"
        );
    }
    assert!(
        frame
            .scrollbar(el::Key::surface(SURFACE, "invite-scroll"))
            .is_some()
    );
    assert!(
        frame
            .hit_at(
                frame.rect_of("invite-create").unwrap().x + 1.,
                frame.rect_of("invite-create").unwrap().y + 1.
            )
            .is_some()
    );
    view.updates_modal = true;
    assert!(!view.sharing_mouse_down(10., 10.));
    assert!(!view.sharing_paste_text("not an invitation input"));
}

#[test]
fn a_catalog_profile_move_hides_actions_without_replacing_the_pinned_attempt() {
    let (mut view, _, original, _fixture) = preview(MemberRole::Owner);
    let mut row = view
        .workspace_controller
        .borrow()
        .row(original.workspace)
        .unwrap()
        .clone();
    row.owner = ProfileId::new();
    view.workspace_controller
        .borrow_mut()
        .adopt_rows(&[row.clone()]);
    view.refresh_invitation_context();
    let pinned = view
        .workspace_controller
        .borrow()
        .invitations
        .active()
        .unwrap()
        .clone();
    assert!(pinned.context_mismatch);
    assert_eq!(pinned.id, original.id);
    view.invitation_action("invite-create");
    assert!(
        !view
            .workspace_controller
            .borrow()
            .invitations
            .active()
            .unwrap()
            .busy
    );
    row.owner = original.profile;
    view.workspace_controller.borrow_mut().adopt_rows(&[row]);
    view.refresh_invitation_context();
    let restored = view
        .workspace_controller
        .borrow()
        .invitations
        .active()
        .unwrap()
        .clone();
    assert!(!restored.context_mismatch);
    assert_eq!(restored.id, original.id);
}

#[test]
fn ready_retained_and_busy_pending_actions_fit_the_short_viewport() {
    let (mut view, share, _, fixture) = preview(MemberRole::Owner);
    // Feed typed inbox results only for layout. This fixture has no SDK bearer
    // and deliberately cannot prove that Copy would release a valid code.
    view.workspace_controller.borrow_mut().issue_invitation();
    fixture.settle_invitation(Ok(Phase::Ready), Some(false));
    view.workspace_controller.borrow_mut().poll();
    view.workspace_controller
        .borrow_mut()
        .invitations
        .new_invitation();
    view.workspace_controller.borrow_mut().issue_invitation();
    fixture.settle_invitation(Ok(Phase::Ready), Some(false));
    view.workspace_controller.borrow_mut().poll();
    let mut scene = Scene::new();
    for pending in [false, true] {
        if pending {
            view.workspace_controller
                .borrow_mut()
                .invitations
                .new_invitation();
            view.workspace_controller.borrow_mut().issue_invitation();
        }
        let controller = view.workspace_controller.borrow();
        let draft = controller.invitations.active().unwrap().clone();
        let retained = controller.invitations.retained_count();
        drop(controller);
        assert!(retained > 0);
        let panel = view.workspace_share.as_mut().unwrap();
        panel.invite_retained = retained;
        panel.draw_invitation(
            &mut scene,
            Affine::IDENTITY,
            &mut view.engine,
            (480., 360.),
            &draft,
            &share,
        );
        let frame = panel.frame.as_ref().unwrap();
        assert_eq!(actions(&draft, retained).len(), if pending { 4 } else { 5 });
        for control in actions(&draft, retained) {
            let rect = frame.rect_of(control.part).unwrap();
            assert!(
                rect.y >= 0. && rect.y + rect.h <= 360.,
                "{} is clipped: {rect:?}",
                control.part
            );
        }
        if pending {
            assert!(draft.busy);
            assert!(
                actions(&draft, retained)
                    .iter()
                    .find(|control| control.part == "invite-retry")
                    .unwrap()
                    .disabled
            );
            assert!(
                !actions(&draft, retained)
                    .iter()
                    .find(|control| control.part == "invite-new")
                    .unwrap()
                    .disabled
            );
        }
    }
}

/// The Invite panel tells a missing sharing scope apart the same way: only a
/// `forbidden` in a window whose probe said no.
#[test]
fn an_invitation_refused_for_a_missing_scope_says_so() {
    let (_view, _share, mut invite, _fixture) = preview(MemberRole::Admin);
    invite.error = Some(koru_store_core::Code::Forbidden);
    assert_eq!(status(&invite, false, true), Words::SharingNotAllowedHere);
    assert_eq!(
        status(&invite, false, false),
        Words::SharingAuthorityPending
    );
    invite.error = Some(koru_store_core::Code::CreationUnavailable);
    assert_eq!(status(&invite, false, true), Words::SharingAuthorityPending);
}
