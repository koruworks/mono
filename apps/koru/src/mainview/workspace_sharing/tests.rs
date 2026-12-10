// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::mainview::harness::container;

fn share_preview(shared: bool) -> (MainView, koru_workspaces_ui::links::WorkspaceFixture) {
    use koru_api_client::{MemberRole, SharingEligibility, WorkspaceMember, WorkspaceSharing};
    use koru_workspaces_ui::{WorkspaceLinks, WorkspacesController};
    let (mut view, _) = container();
    let (links, fixture) = WorkspaceLinks::fixture(std::sync::Arc::new(|| {}));
    let mut controller = WorkspacesController::with_links(links);
    let workspace = koru_store_core::WorkspaceId::new();
    let profile = koru_store_core::ProfileId::new();
    let members = if shared {
        (0..10)
            .map(|index| WorkspaceMember {
                profile: if index == 0 {
                    profile
                } else {
                    koru_store_core::ProfileId::new()
                },
                role: if index == 0 {
                    MemberRole::Owner
                } else {
                    MemberRole::Editor
                },
                display_name: Some(format!("Confirmed public member {index}")),
                icon: None,
                color: Some("blue".into()),
            })
            .collect()
    } else {
        Vec::new()
    };
    controller.open_sharing(workspace, profile);
    fixture.settle_sharing(
        Ok(WorkspaceSharing {
            eligibility: if shared {
                SharingEligibility::Shared
            } else {
                SharingEligibility::NeedsName
            },
            shared,
            local_profile: Some(profile),
            local_role: shared.then_some(MemberRole::Owner),
            may_manage: shared,
            complete: shared,
            pending_attempt: None,
            members,
        }),
        None,
        None,
        true,
    );
    controller.poll();
    *view.workspace_controller.borrow_mut() = controller;
    view.workspace_share = Some(SharePanel::new(
        &mut view.engine,
        "A workspace with a long public title for the sharing confirmation".into(),
    ));
    (view, fixture)
}

fn paint_share(view: &mut MainView) {
    let draft = view
        .workspace_controller
        .borrow()
        .sharing
        .active()
        .unwrap()
        .clone();
    let panel = view.workspace_share.as_mut().unwrap();
    panel.draw(
        &mut Scene::new(),
        Affine::IDENTITY,
        &mut view.engine,
        (480., 300.),
        &draft,
    );
}

#[test]
fn ten_shared_members_scroll_without_displacing_the_confirmation_actions() {
    let (mut view, _fixture) = share_preview(true);
    paint_share(&mut view);
    let panel = view.workspace_share.as_ref().unwrap();
    let frame = panel.frame.as_ref().unwrap();
    assert!(
        frame
            .scrollbar(el::Key::surface(SURFACE, "share-scroll"))
            .is_some()
    );
    for action in [CLOSE, ACCEPT] {
        let rect = frame.rect_of(action).unwrap();
        assert!(
            rect.y >= 0. && rect.y + rect.h <= 300.,
            "{action} is clipped: {rect:?}"
        );
    }
    let last = view
        .workspace_controller
        .borrow()
        .sharing
        .active()
        .unwrap()
        .status
        .as_ref()
        .unwrap()
        .members
        .last()
        .unwrap()
        .profile;
    assert!(
        frame
            .node(el::Key::model(last.as_uuid().as_u128(), "member"))
            .is_some(),
        "all signed member rows remain in the content tree"
    );
    let mut before = koru_workspace_host::accessibility::Revision::new();
    view.revise_sharing(&mut before);
    view.sharing_key(
        &Key::Named(NamedKey::PageDown),
        None,
        ModifiersState::empty(),
    );
    assert!(view.workspace_share.as_ref().unwrap().share_scroll > 0.);
    let mut after = koru_workspace_host::accessibility::Revision::new();
    view.revise_sharing(&mut after);
    assert_ne!(
        before.finish(),
        after.finish(),
        "scrolling must update accessible bounds"
    );
    paint_share(&mut view);
    for action in [CLOSE, ACCEPT] {
        let rect = view
            .workspace_share
            .as_ref()
            .unwrap()
            .frame
            .as_ref()
            .unwrap()
            .rect_of(action)
            .unwrap();
        assert!(rect.y + rect.h <= 300.);
    }
}

#[test]
fn tab_reveals_the_public_name_field_inside_the_scrolled_confirmation() {
    let (mut view, _fixture) = share_preview(false);
    view.workspace_share.as_mut().unwrap().share_scroll = f32::MAX;
    paint_share(&mut view);
    view.sharing_key(&Key::Named(NamedKey::Tab), None, ModifiersState::empty());
    assert!(view.sharing_accepts_text());
    paint_share(&mut view);
    let frame = view
        .workspace_share
        .as_ref()
        .unwrap()
        .frame
        .as_ref()
        .unwrap();
    let input = frame.rect_of(INPUT).unwrap();
    let body = frame.rect_of("Sharing details").unwrap();
    assert!(
        input.y >= body.y && input.y + input.h <= body.y + body.h,
        "focused field not revealed: {input:?} in {body:?}"
    );
    assert!(frame.rect_of(ACCEPT).unwrap().y + frame.rect_of(ACCEPT).unwrap().h <= 300.);
}

#[test]
fn a_higher_modal_keeps_pointer_and_paste_ownership() {
    let (mut view, _) = container();
    view.workspace_share = Some(SharePanel::new(&mut view.engine, "Workspace".into()));
    assert!(view.sharing_is_top());
    view.updates_modal = true;
    assert!(!view.sharing_is_top());
    assert!(!view.sharing_mouse_down(10.0, 10.0));
    assert!(!view.sharing_mouse_move(10.0, 10.0));
    assert!(!view.sharing_mouse_up());
    assert!(!view.sharing_double_click(10.0, 10.0));
    assert!(!view.sharing_paste_text("hidden input"));
    assert!(!view.sharing_accepts_text());
    assert!(!view.sharing_key(
        &Key::Named(NamedKey::PageDown),
        None,
        ModifiersState::empty()
    ));
    assert_eq!(view.workspace_share.as_ref().unwrap().input.value(), "");
}

#[test]
fn closed_actions_follow_the_menu_document_and_workspace_not_the_active_tab() {
    let (mut view, _) = container();
    let shared = koru_core::DocumentId::new();
    let private = koru_core::DocumentId::new();
    view.shared_document_current = true;
    view.shared_documents.insert(shared);
    view.known_documents.insert(private);
    let subject = |document| MenuSubject::Document {
        document,
        title: String::new(),
    };
    assert!(!view.shared_action_closed(&subject(private), MenuAction::ExportAs));
    view.shared_document_current = false;
    assert!(view.shared_action_closed(&subject(shared), MenuAction::ExportAs));
    view.shared_workspace_current = true;
    assert!(
        view.shared_action_closed(&subject(koru_core::DocumentId::new()), MenuAction::ExportAs),
        "an unopened sidebar document still belongs to the current shared library"
    );
    assert!(!view.shared_action_closed(&subject(private), MenuAction::ExportAs));
    let workspace = WorkspaceId::new();
    view.shared_workspaces
        .insert(workspace, koru_api_client::MemberRole::Editor);
    for action in [
        MenuAction::Rename,
        MenuAction::Export,
        MenuAction::ChangeIconAndColor,
        // A former copy is removed from the Share panel, under the Remove
        // copy confirmation, never through the generic Delete one.
        MenuAction::Delete,
    ] {
        assert!(
            view.shared_action_closed(&MenuSubject::Workspace(workspace), action),
            "{action:?} is open on a shared workspace"
        );
    }
    assert!(
        !view.shared_action_closed(
            &MenuSubject::Workspace(WorkspaceId::new()),
            MenuAction::Delete
        ),
        "Delete closed on a private workspace"
    );
}

/// The name, icon and color of a shared workspace are its Owner's to change:
/// open to the Owner, and to nobody else, who is not offered them and cannot
/// start either from another way in. Everything else closed in a shared
/// workspace stays closed for the Owner too.
#[test]
fn only_the_owner_renames_and_restyles_a_shared_workspace() {
    let (mut view, _) = container();
    let workspace = WorkspaceId::new();
    view.shared_workspaces
        .insert(workspace, koru_api_client::MemberRole::Admin);
    let appearance = [MenuAction::Rename, MenuAction::ChangeIconAndColor];
    for action in appearance {
        assert!(
            view.shared_action_closed(&MenuSubject::Workspace(workspace), action),
            "{action:?} is open to a member who is not the Owner"
        );
    }
    assert!(view.appearance_not_ours(workspace));
    assert!(!view.start_workspace_rename(workspace));
    assert!(!view.start_workspace_icon(workspace));

    view.shared_workspaces
        .insert(workspace, koru_api_client::MemberRole::Owner);
    assert!(!view.appearance_not_ours(workspace));
    for action in appearance {
        assert!(
            !view.shared_action_closed(&MenuSubject::Workspace(workspace), action),
            "{action:?} is closed to the Owner"
        );
    }
    for action in [MenuAction::Export, MenuAction::Delete] {
        assert!(
            view.shared_action_closed(&MenuSubject::Workspace(workspace), action),
            "{action:?} is open on a shared workspace"
        );
    }
    // Demoted, or the standing says another role: closed again.
    view.shared_workspaces
        .insert(workspace, koru_api_client::MemberRole::Viewer);
    assert!(view.appearance_not_ours(workspace));
    // A private workspace was never anyone's but its own.
    assert!(!view.appearance_not_ours(WorkspaceId::new()));
}

/// Q55: in a shared workspace the workspace bin's Empty Trash and Delete
/// permanently are dimmed (with the shared-workspace reason), not offered
/// and then refused; a private workspace's bin, and an open document's own
/// bin of deleted rows, keep both.
#[test]
fn a_shared_workspaces_bin_does_not_offer_deleting_for_good() {
    let (mut view, _) = container();
    let actions = [
        (MenuSubject::Trash, MenuAction::EmptyTrash),
        (
            MenuSubject::Trashed(Vec::new()),
            MenuAction::DeletePermanently,
        ),
    ];
    view.trashed_documents = Some(Vec::new());
    for (subject, action) in &actions {
        assert!(
            !view.shared_action_closed(subject, *action),
            "{action:?} closed in a private workspace's bin"
        );
    }
    view.shared_workspace_current = true;
    for (subject, action) in &actions {
        assert!(
            view.shared_action_closed(subject, *action),
            "{action:?} offered in a shared workspace's bin"
        );
    }
    view.trashed_documents = None;
    for (subject, action) in &actions {
        assert!(
            !view.shared_action_closed(subject, *action),
            "{action:?} closed in an open document's own bin"
        );
    }
}

/// Selecting a member shows exactly the actions this person may take on
/// them, each asks for confirmation, confirming sends one change, and a
/// refusal is told in its own words. The Owner's own row is not selectable.
#[test]
fn a_member_change_is_offered_confirmed_sent_and_its_refusal_told() {
    use koru_api_client::{MemberAction, MemberChangeOutcome, MemberRefusal, MemberRole};
    let (mut view, fixture) = share_preview(true);
    paint_share(&mut view);
    let status = view
        .workspace_controller
        .borrow()
        .sharing
        .active()
        .unwrap()
        .status
        .clone()
        .unwrap();
    let owner = status.members[0].profile;
    let editor = status.members[1].profile;
    assert!(
        !view.member_control("member", Some(owner.as_uuid().as_u128())),
        "the Owner's own row offers nothing"
    );
    assert!(view.member_control("member", Some(editor.as_uuid().as_u128())));
    paint_share(&mut view);
    let frame = view
        .workspace_share
        .as_ref()
        .unwrap()
        .frame
        .as_ref()
        .unwrap();
    let shown: Vec<_> = [
        "member-make-admin",
        "member-make-editor",
        "member-make-viewer",
        "member-remove",
        "member-leave",
    ]
    .into_iter()
    .filter(|part| frame.contains(el::Key::surface(SURFACE, part)))
    .collect();
    assert_eq!(
        shown,
        ["member-make-admin", "member-make-viewer", "member-remove"]
    );

    // Nothing is sent until the person confirms.
    assert!(view.member_control("member-remove", None));
    paint_share(&mut view);
    assert!(
        view.workspace_share
            .as_ref()
            .unwrap()
            .frame
            .as_ref()
            .unwrap()
            .contains(el::Key::surface(SURFACE, "member-confirm"))
    );
    assert!(view.member_control("member-cancel", None));
    assert!(view.workspace_share.as_ref().unwrap().confirming.is_none());
    assert!(view.member_control("member-remove", None));
    // Told by default; the person may choose not to tell them.
    paint_share(&mut view);
    assert!(
        view.workspace_share
            .as_ref()
            .unwrap()
            .frame
            .as_ref()
            .unwrap()
            .contains(el::Key::surface(SURFACE, "member-tell"))
    );
    assert!(view.member_control("member-tell", None));
    assert!(view.member_control("member-confirm", None));
    let asked = fixture.settle_member_change(
        MemberChangeOutcome::Refused {
            reason: MemberRefusal::NotPermitted,
        },
        status.clone(),
    );
    assert_eq!(
        asked,
        MemberAction::Remove {
            target: editor,
            tell: false
        }
    );
    view.workspace_controller.borrow_mut().poll();
    paint_share(&mut view);
    let draft = view
        .workspace_controller
        .borrow()
        .sharing
        .active()
        .unwrap()
        .clone();
    assert_eq!(
        draft
            .change
            .and_then(|(_, outcome)| members::answer(outcome)),
        Some(Words::MembersRefusedNotPermitted)
    );
    assert!(
        view.workspace_share
            .as_ref()
            .unwrap()
            .frame
            .as_ref()
            .unwrap()
            .contains(el::Key::surface(SURFACE, "member-answer")),
        "the refusal is not shown"
    );
    let _ = MemberRole::Editor;
}

/// **A missing sharing scope is told as one, and only then.** In a window
/// whose sharing probe said no, a `forbidden` reads as this window not being
/// allowed to change sharing, with restarting Koru as the remedy; anywhere
/// else, and for every other refusal, the authority is still being confirmed.
#[test]
fn a_missing_sharing_scope_is_told_apart_from_a_pending_authority() {
    let (view, _fixture) = share_preview(false);
    let mut draft = view
        .workspace_controller
        .borrow()
        .sharing
        .active()
        .cloned()
        .expect("an open Share panel");
    draft.error = Some(koru_store_core::Code::Forbidden);
    assert_eq!(
        status_key(&draft, true, false),
        Words::SharingNotAllowedHere
    );
    assert_eq!(
        status_key(&draft, false, false),
        Words::SharingAuthorityPending
    );
    draft.error = Some(koru_store_core::Code::ReadOnly);
    assert_eq!(
        status_key(&draft, true, false),
        Words::SharingAuthorityPending
    );
    // The view reads the controller's probe answer.
    assert!(!view.sharing_scope_refused());
    view.workspace_controller
        .borrow_mut()
        .set_sharing_authorization(koru_workspaces_ui::Authorization::Refused);
    assert!(view.sharing_scope_refused());
    assert_ne!(
        words(Words::SharingNotAllowedHere),
        words(Words::SharingAuthorityPending)
    );
}

/// **The Share panel says the membership ended.** For a workspace in this
/// device's catalog, not a member any more means the membership on this
/// device ended: the panel says it is no longer shared with you, and offers
/// no member action.
#[test]
fn a_former_members_share_panel_says_no_longer_shared_and_offers_nothing() {
    let (view, _fixture) = share_preview(true);
    let mut draft = view
        .workspace_controller
        .borrow()
        .sharing
        .active()
        .cloned()
        .expect("an open Share panel");
    let status = draft.status.as_mut().expect("a sharing status");
    status.eligibility = koru_api_client::SharingEligibility::NotMember;
    status.local_role = None;
    let status = status.clone();
    assert_eq!(
        status_key(&draft, false, true),
        Words::SharingNoLongerShared
    );
    // Without the Store stating an ending (a device the membership is not
    // pinned to), the panel says only that this device has no access.
    assert_eq!(status_key(&draft, false, false), Words::SharingNotMember);
    for member in &status.members {
        assert!(members::offered(&status, member).is_empty());
    }
}

/// **A former member is offered Export copy and Remove copy, and nobody
/// else is.** The panel that says "No longer shared with you" shows both
/// actions with the note that attachments are not included, in the drawing
/// and in the accessibility tree; a current member's panel, and a panel on
/// a device the membership is not pinned to, show neither. Remove copy
/// closes the panel and hands the supervised removal to the workspace
/// controller, which words its confirmation as removing a copy.
#[test]
fn only_a_former_members_panel_offers_export_and_remove_copy() {
    use koru_api_client::SharingEligibility;
    let (mut view, fixture) = share_preview(true);
    paint_share(&mut view);
    let shown = |view: &MainView| {
        let frame = view
            .workspace_share
            .as_ref()
            .unwrap()
            .frame
            .as_ref()
            .unwrap();
        FORMER_COPY_PARTS
            .iter()
            .filter(|(part, _)| frame.contains(el::Key::surface(SURFACE, part)))
            .count()
    };
    assert_eq!(shown(&view), 0, "a current Owner was offered Remove copy");
    assert!(!view.former_copy_action("remove-copy"));

    let mut status = view
        .workspace_controller
        .borrow()
        .sharing
        .active()
        .unwrap()
        .status
        .clone()
        .unwrap();
    status.eligibility = SharingEligibility::NotMember;
    status.local_role = None;
    status.may_manage = false;
    view.workspace_controller.borrow_mut().refresh_sharing();
    fixture.settle_sharing(Ok(status), None, None, true);
    view.workspace_controller.borrow_mut().poll();
    paint_share(&mut view);
    assert_eq!(
        shown(&view),
        0,
        "a device the membership is not pinned to was offered Remove copy"
    );

    view.workspace_share.as_mut().unwrap().membership_ended = true;
    paint_share(&mut view);
    assert_eq!(shown(&view), 2);
    assert!(
        view.workspace_share
            .as_ref()
            .unwrap()
            .frame
            .as_ref()
            .unwrap()
            .contains(el::Key::surface(SURFACE, "export-copy-note")),
        "attachments not included is not said"
    );
    let mut revision = koru_workspace_host::accessibility::Revision::new();
    view.revise_sharing(&mut revision);
    assert!(view.former_copy_action("remove-copy"));
    assert!(view.workspace_share.is_none(), "the panel stayed open");
    assert_ne!(
        words(Words::WorkspacesRemoveCopy),
        words(Words::WorkspacesDelete)
    );
}
