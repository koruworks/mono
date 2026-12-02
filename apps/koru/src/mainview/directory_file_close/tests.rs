// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::notepad_view::{NotepadRequest, NotepadView};
use koru_api_client::directory_roots::{DirectoryFile, DirectoryPath, DirectoryTarget};

fn dirty_file(view: &mut MainView) -> u64 {
    let mut file = NotepadView::new(
        DirectoryTarget {
            root: DirectoryRootId::new(),
            relative: DirectoryPath::from_path(std::path::Path::new("note.txt")),
        },
        DirectoryFile {
            bytes: b"original".to_vec(),
            fingerprint: "initial".into(),
        },
        "note.txt".into(),
    )
    .unwrap();
    assert!(file.paste_text("edit"));
    let tab = Tab::notepad(file);
    let id = tab.id;
    view.tabs_mut().push(tab);
    id
}

#[test]
fn root_removal_reuses_each_windows_guard_and_ignores_unrelated_dirty_files() {
    let (mut first, _) = super::super::harness::container();
    let (mut second, _) = super::super::harness::container();
    let affected = dirty_file(&mut first);
    let unrelated = dirty_file(&mut second);
    let root = first.file_view_mut(affected).unwrap().target().root;
    let transition = RuntimeTransition::RemoveDirectoryRoot {
        operation: 18,
        root,
    };
    assert!(first.file_runtime_transition_veto(transition));
    assert!(!second.file_runtime_transition_veto(transition));
    first.file_close_answer(koru_ui::ChoiceOutcome::Chosen(2));
    assert!(first.file_view_mut(affected).unwrap().is_dirty());
    assert!(first.file_runtime_transition_veto(transition));
    first.file_close_answer(koru_ui::ChoiceOutcome::Chosen(1));
    assert!(!first.file_runtime_transition_veto(transition));
    assert!(second.file_view_mut(unrelated).unwrap().is_dirty());
    first.file_view_mut(affected).unwrap().paste_text("later");
    assert!(first.file_runtime_transition_veto(transition));
}

#[test]
fn tab_cancel_keeps_every_buffer_and_discard_cannot_accept_a_later_revision() {
    let (mut view, _) = super::super::harness::container();
    let id = dirty_file(&mut view);
    assert!(view.file_close_tabs_veto(|_| true, false));
    view.file_view_mut(id).unwrap().paste_text("late input");
    view.file_close_answer(koru_ui::ChoiceOutcome::Chosen(1));
    assert!(view.file_close_open(), "new revision needs its own choice");
    assert!(view.file_view_mut(id).unwrap().is_dirty());
    view.file_close_answer(koru_ui::ChoiceOutcome::Chosen(2));
    assert!(!view.file_close_open());
    assert!(view.file_view_mut(id).is_some());
    assert!(view.file_close_tabs_veto(|_| true, false));
    view.file_view_mut(id)
        .unwrap()
        .paste_text("another late edit");
    view.file_close_answer(koru_ui::ChoiceOutcome::Chosen(2));
    assert!(!view.file_close_open(), "Cancel needs no revision consent");
}

#[test]
fn bulk_close_does_not_drop_the_first_file_until_every_file_is_approved() {
    let (mut view, _) = super::super::harness::container();
    let first = dirty_file(&mut view);
    let second = dirty_file(&mut view);
    assert!(view.file_close_tabs_veto(|_| true, false));
    view.file_close_answer(koru_ui::ChoiceOutcome::Chosen(1));
    assert!(view.file_view_mut(first).is_some());
    assert!(view.file_view_mut(second).is_some());
    view.file_close_answer(koru_ui::ChoiceOutcome::Chosen(2));
    assert!(view.file_view_mut(first).unwrap().is_dirty());
    assert!(view.file_view_mut(second).unwrap().is_dirty());
}

#[test]
fn save_before_close_waits_for_the_exact_ack_and_later_typing_reprompts() {
    let (mut view, _) = super::super::harness::container();
    let id = dirty_file(&mut view);
    assert!(view.file_window_close_veto());
    view.file_close_answer(koru_ui::ChoiceOutcome::Chosen(0));
    let file = view.file_view_mut(id).unwrap();
    let request = file
        .take_requests()
        .into_iter()
        .find_map(|r| match r {
            NotepadRequest::Save { request_id, .. } => Some(request_id),
            _ => None,
        })
        .unwrap();
    file.paste_text("after submission");
    assert!(file.apply_saved(request, "saved".into(), vec![]));
    view.maintain_directory_file_close();
    assert!(
        matches!(view.directory_file_close.flow.as_ref().unwrap().shown, Some((Next::Prompt(found), _, _)) if found == id)
    );
    assert!(view.file_view_mut(id).unwrap().is_dirty());
}

#[test]
fn reload_confirmation_cannot_discard_text_added_after_the_prompt() {
    let (mut view, _) = super::super::harness::container();
    let id = dirty_file(&mut view);
    view.confirm_directory_reload(id);
    view.file_view_mut(id).unwrap().paste_text("later");
    view.file_close_answer(koru_ui::ChoiceOutcome::Chosen(0));
    assert!(view.file_close_open());
    assert!(view.file_view_mut(id).unwrap().take_requests().is_empty());
    view.file_close_answer(koru_ui::ChoiceOutcome::Chosen(0));
    assert!(matches!(
        view.file_view_mut(id).unwrap().take_requests().as_slice(),
        [NotepadRequest::Read { .. }]
    ));
}

#[test]
fn workspace_approval_is_bound_to_target_and_revision_and_cancel_revokes_it() {
    let (mut view, _) = super::super::harness::container();
    let id = dirty_file(&mut view);
    let destination = RuntimeTransition::Workspace(koru_core::WorkspaceId::new());
    assert!(view.file_runtime_transition_veto(destination));
    view.file_close_answer(koru_ui::ChoiceOutcome::Chosen(1));
    assert!(!view.file_runtime_transition_veto(destination));
    view.file_view_mut(id).unwrap().paste_text("new revision");
    assert!(view.file_runtime_transition_veto(destination));
    view.cancel_file_runtime_transition();
    assert!(view.file_runtime_transition_veto(destination));
}

#[test]
fn file_accessibility_returns_after_close_modal_and_focus_leaves_chrome() {
    use accesskit::{Action, Role};
    use koru_workspace_host::accessibility::{Occurrence, Scope, SemanticNode, Slots};
    fn editor(nodes: &[SemanticNode]) -> Option<Occurrence> {
        nodes.iter().find_map(|node| {
            (node.role == Role::MultilineTextInput)
                .then_some(node.occurrence)
                .or_else(|| editor(&node.children))
        })
    }
    let (mut view, mut workspace) = super::super::harness::container();
    let id = dirty_file(&mut view);
    let slot = Slots::default().view();
    let target = editor(&view.semantics(slot, Scope::Whole)).unwrap();
    view.chrome_focus = Some(super::super::chrome_focus::ChromeStop::Lane(
        super::super::chrome_focus::LaneControl::Toggle,
    ));
    assert!(view.accessibility_action(&mut workspace.ws, target, Action::Focus, None));
    assert!(view.chrome_focus.is_none());
    assert!(view.file_view_mut(id).unwrap().editor_input_active());
    view.confirm_directory_reload(id);
    assert!(editor(&view.semantics(slot, Scope::Delta)).is_none());
    assert!(!view.accessibility_action(&mut workspace.ws, target, Action::Focus, None));
    view.file_close_answer(koru_ui::ChoiceOutcome::Chosen(1));
    assert_eq!(editor(&view.semantics(slot, Scope::Delta)), Some(target));
}

#[test]
fn f6_returns_from_chrome_to_file_editor() {
    koru_features::testing::with(koru_features::Features::ALL_OFF, || {
        let (mut view, _) = super::super::harness::container();
        dirty_file(&mut view);
        assert!(view.focus_chrome());
        assert!(view.chrome_focus.is_some());
        assert!(view.focus_chrome());
        assert!(view.chrome_focus.is_none());
        assert!(
            view.tabs()
                .active_tab()
                .notepad_view()
                .unwrap()
                .editor_input_active()
        );
    });
}

#[test]
fn quit_and_relaunch_consent_are_distinct_and_keep_buffers_until_host_exit() {
    let (mut view, _) = super::super::harness::container();
    let id = dirty_file(&mut view);
    assert!(view.file_runtime_transition_veto(RuntimeTransition::Quit));
    view.file_close_answer(koru_ui::ChoiceOutcome::Chosen(1));
    assert!(view.file_view_mut(id).unwrap().is_dirty());
    assert!(!view.file_runtime_transition_veto(RuntimeTransition::Quit));
    assert!(view.file_runtime_transition_veto(RuntimeTransition::Relaunch));
    view.file_close_answer(koru_ui::ChoiceOutcome::Chosen(2));
    assert!(view.file_view_mut(id).unwrap().is_dirty());
}

#[test]
fn pending_copy_keeps_original_buffer_until_ack_then_still_requires_a_choice() {
    let (mut view, _) = super::super::harness::container();
    let id = dirty_file(&mut view);
    let file = view.file_view_mut(id).unwrap();
    file.request_save_copy();
    let request = file
        .take_requests()
        .into_iter()
        .find_map(|r| match r {
            NotepadRequest::SaveCopy { request_id, .. } => Some(request_id),
            _ => None,
        })
        .unwrap();
    assert!(view.file_window_close_veto());
    assert!(
        matches!(view.directory_file_close.flow.as_ref().unwrap().shown, Some((Next::Wait(found), _, _)) if found == id)
    );
    view.file_view_mut(id)
        .unwrap()
        .apply_copy_result(request, Some(Ok(())), vec![]);
    view.maintain_directory_file_close();
    assert!(
        matches!(view.directory_file_close.flow.as_ref().unwrap().shown, Some((Next::Prompt(found), _, _)) if found == id)
    );
    assert!(view.file_view_mut(id).unwrap().is_dirty());
}

#[test]
fn archive_and_delete_resume_the_exact_operation_after_discard() {
    let workspace = koru_core::WorkspaceId::new();
    for target in [
        RuntimeTransition::ArchiveWorkspace {
            workspace,
            archived: true,
        },
        RuntimeTransition::DeleteWorkspace(workspace),
    ] {
        let (mut view, _) = super::super::harness::container();
        let id = dirty_file(&mut view);
        assert!(view.file_runtime_transition_veto(target));
        view.file_close_answer(koru_ui::ChoiceOutcome::Chosen(1));
        assert!(!view.file_runtime_transition_veto(target));
        assert!(
            matches!(View::take_pane_request(&mut view), Some(PaneRequest::ResumeRuntimeTransition(found)) if found == target)
        );
        assert!(
            view.file_view_mut(id).unwrap().is_dirty(),
            "host still owns executing the operation"
        );
        assert!(
            view.file_runtime_transition_veto(RuntimeTransition::Workspace(workspace)),
            "approval does not authorize a different continuation"
        );
    }
}

#[test]
fn a_new_transition_replaces_the_dialog_without_dropping_its_pending_save() {
    use koru_workspace_host::accessibility::{ControlPart, Occurrence, Slots};
    let (mut view, _) = super::super::harness::container();
    let id = dirty_file(&mut view);
    let old = RuntimeTransition::NativeNavigation(1);
    let new = RuntimeTransition::NativeNavigation(2);
    assert!(view.file_runtime_transition_veto(old));
    let old_instance = view.directory_file_close.flow.as_ref().unwrap().instance;
    view.file_close_answer(koru_ui::ChoiceOutcome::Chosen(0));
    let request = view
        .file_view_mut(id)
        .unwrap()
        .take_requests()
        .into_iter()
        .find_map(|r| match r {
            NotepadRequest::Save { request_id, .. } => Some(request_id),
            _ => None,
        })
        .unwrap();
    assert!(view.file_runtime_transition_veto(new));
    assert_ne!(
        view.directory_file_close.flow.as_ref().unwrap().instance,
        old_instance
    );
    let mut slots = Slots::default();
    let stale = Occurrence::instance(
        slots.window(),
        slots.view(),
        "directory-file-close",
        old_instance,
        ControlPart::new("answer-0"),
    );
    assert!(!view.file_close_accessibility_action(stale, accesskit::Action::Click));
    assert!(view.file_view_mut(id).unwrap().is_saving());
    view.file_view_mut(id)
        .unwrap()
        .apply_saved(request, "saved".into(), vec![]);
    view.maintain_directory_file_close();
    assert!(
        matches!(View::take_pane_request(&mut view), Some(PaneRequest::ResumeRuntimeTransition(found)) if found == new)
    );
}
