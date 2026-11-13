// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::mainview::harness::container;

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
    view.shared_workspaces.insert(workspace);
    for action in [
        MenuAction::Rename,
        MenuAction::Export,
        MenuAction::ChangeIconAndColor,
    ] {
        assert!(view.shared_action_closed(&MenuSubject::Workspace(workspace), action));
    }
}
