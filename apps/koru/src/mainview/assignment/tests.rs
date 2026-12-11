// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_ai_core::{ChatId, bots::BotId};
use koru_api_client::bot_threads::Command;

fn draft() -> Draft {
    let workspace_id = Uuid::new_v4();
    let document_id = Uuid::new_v4();
    Draft {
        id: Uuid::new_v4(),
        thread: None,
        files: Vec::new(),
        bot: Some(Bot {
            id: BotId::mint(),
            name: "Research".into(),
            avatar: 1,
            role: Uuid::new_v4(),
        }),
        entity: EntityOrigin {
            workspace_id,
            document_id,
            node_id: Some(Uuid::new_v4()),
            entity_kind: "paragraph".into(),
            title_snapshot: "Seed investors".into(),
            excerpt_snapshot: "Research this".into(),
        },
        context: vec![SuppliedContextRef {
            workspace_id,
            document_id,
            title: "Seed investors".into(),
        }],
    }
}

#[test]
fn assignment_chips_are_removable_and_blank_instructions_keep_the_origin() {
    let mut draft = draft();
    let parent = draft.context[0].clone();
    draft.toggle(parent.clone());
    assert!(draft.context.is_empty());
    draft.toggle(parent.clone());
    draft.toggle(SuppliedContextRef {
        document_id: Uuid::new_v4(),
        ..parent.clone()
    });
    let Command::Assign {
        thread,
        instructions,
        entity,
        supplied_context,
        ..
    } = draft.submit(String::new()).unwrap()
    else {
        panic!()
    };
    assert!(thread.is_none() && instructions.is_empty());
    assert!(entity == draft.entity);
    assert_eq!(supplied_context.len(), 2);
    assert!(supplied_context[0] == parent);
    assert!(draft.cancel().is_none());
}

#[test]
fn assignment_forbidden_and_offline_keep_staged_ids_for_retry_or_cancel() {
    let mut draft = draft();
    let thread = ChatId::new();
    let request = draft.id;
    let mut uploads = Vec::new();
    for name in ["brief.png", "budget.pdf"] {
        draft.files.push(work::File {
            id: koru_ai_core::ChatAttachmentId::new(),
            name: name.into(),
            pending: Some(name.into()),
        });
    }
    let result = draft.stage_with(
        |command| {
            assert!(matches!(command,Command::PrepareAssignment{id,..} if id==request));
            Ok(thread)
        },
        |chat, file, _| {
            assert_eq!(chat, thread);
            uploads.push(file.id);
            if uploads.len() == 2 {
                Err(Key::AssignOffline)
            } else {
                Ok(())
            }
        },
    );
    assert_eq!(result, Err(Key::AssignOffline));
    assert!(draft.submit(String::new()).is_err());
    draft
        .stage_with(
            |_| panic!("duplicate prepare"),
            |chat, file, _| {
                assert_eq!(chat, thread);
                assert_eq!(file.id, uploads[1]);
                Ok(())
            },
        )
        .unwrap();
    for (code, key) in [
        ("forbidden", Key::AssignDenied),
        ("unauthenticated", Key::AssignDenied),
        ("wrong_owner", Key::AssignDenied),
        ("gateway_unavailable", Key::AssignOffline),
        ("busy", Key::AssignUnavailable),
    ] {
        assert_eq!(work::failure(code), key);
        let Command::Assign {
            id,
            thread: held,
            attachments,
            ..
        } = draft.submit(String::new()).unwrap()
        else {
            panic!()
        };
        assert_eq!(held, Some(thread));
        assert_eq!(id, draft.id);
        assert_eq!(
            attachments,
            uploads.iter().map(|id| id.as_uuid()).collect::<Vec<_>>()
        );
    }
    assert!(
        matches!(draft.cancel(),Some(Command::CancelPreparedAssignment{thread:held}) if held==thread)
    );
}

#[test]
fn assignment_uses_the_pinned_tab_home_and_the_task_rows_own_home() {
    use crate::panes::explore::rail::{Bucket, RailTarget};
    let (mut view, _) = super::super::harness::on_document();
    let index = view.tabs().active();
    let other = WorkspaceId::new();
    let document = DocumentId::new();
    let tab = view.tabs_mut().get_mut(index).unwrap();
    tab.document = Some(document);
    tab.home = Some(other);
    assert_ne!(view.current_workspace(), Some(other));
    assert_eq!(view.assignment_home(), Some(other));
    assert!(view.begin_assignment(document, NodeId::new(), "Research".into(), None, false));
    let modal = view.assignments.modal.take().unwrap();
    assert_eq!(modal.workspace, other);
    assert_eq!(modal.draft.entity.workspace_id, other.as_uuid());
    assert_eq!(modal.draft.context[0].workspace_id, other.as_uuid());
    assert!(modal.pages.is_empty());

    assert!(view.open_tasks_tab(RailTarget::Bucket(Bucket::Today), false));
    let today = chrono::NaiveDate::from_ymd_opt(2026, 1, 1).unwrap();
    let node = NodeId::new();
    let row = crate::tasks_view::TaskEntry::of(
        &koru_store_wire::tasks::TaskRow {
            workspace: koru_store_core::ids::WorkspaceId::new(),
            document: koru_store_core::ids::DocumentId::new(),
            node: node.to_storage(),
            task: "task".into(),
            node_kind: "paragraph".into(),
            lifecycle: "open".into(),
            document_trashed: false,
            in_trash: false,
            breadcrumb: String::new(),
            title: "Research".into(),
            attributes: Vec::new(),
            bucket: None,
        },
        today,
        0,
    )
    .unwrap();
    let (document, home) = (row.document, row.workspace);
    let super::super::TabView::Tasks(page) = view.active_view() else {
        panic!()
    };
    page.seed_for_test(vec![row], today);
    assert_ne!(view.current_workspace(), Some(home));
    assert!(view.begin_assignment(document, node, "Research".into(), None, true));
    let modal = view.assignments.modal.take().unwrap();
    assert_eq!(modal.workspace, home);
    assert_eq!(modal.draft.entity.workspace_id, home.as_uuid());
    assert_eq!(modal.draft.context[0].workspace_id, home.as_uuid());
    assert!(modal.pages.is_empty());
}

#[test]
fn assignment_box_keeps_instructions_on_refusal_and_escape_does_not_write() {
    use winit::keyboard::{Key as Input, ModifiersState, NamedKey};
    let (mut view, _) = super::super::harness::container();
    assert!(view.begin_assignment(
        DocumentId::new(),
        NodeId::new(),
        "Research this".into(),
        None,
        true
    ));
    view.assignments.bots = vec![draft().bot.unwrap()];
    view.assignment_action(Action::Choose(0));
    assert!(view.delegation_open());
    let id = view.assignments.modal.as_ref().unwrap().draft.id;
    view.assignment_key(
        &Input::Character("Check".into()),
        Some("Check"),
        ModifiersState::empty(),
    );
    view.draw_assignment(&mut vello::Scene::new(), vello::kurbo::Affine::IDENTITY);
    assert!(view.assignments.modal.as_ref().unwrap().bounds.is_some());
    assert!(view.pending_assignment_pills.is_empty());
    view.assignment_key(
        &Input::Named(NamedKey::Enter),
        None,
        ModifiersState::CONTROL,
    );
    assert!(view.assignments.modal.as_ref().unwrap().job.is_some());
    if koru_features::bots() {
        view.maintain_assignments();
        let m = view.assignments.modal.as_ref().unwrap();
        assert_eq!(m.input.value(), "Check");
        assert_eq!(m.draft.entity.entity_kind, "task");
        assert_eq!(m.error, Some(Key::AssignOffline));
        assert_eq!(m.draft.id, id);
        view.assignment_key(
            &Input::Named(NamedKey::Escape),
            None,
            ModifiersState::empty(),
        );
        assert!(!view.delegation_open());
    }
    assert!(view.pending_assignment_pills.is_empty());
}

#[test]
fn assignment_modal_publishes_controls_focus_and_errors_and_rejects_stale_actions() {
    use crate::mainview::accessibility::Shell;
    use accesskit::{Action as Request, ActionData, Role};
    use koru_workspace_host::accessibility::{ViewSlot, WindowSlot};
    let (mut view, mut workspace) = super::super::harness::container();
    view.viewport = (280., 460.);
    view.pointer = (260., 400.);
    let cx = Shell {
        window: WindowSlot::from_raw(9),
        view: ViewSlot::from_raw(3),
        viewport: view.viewport,
        lang: koru_i18n::Lang::En,
    };
    view.seat_accessibility(cx.window);
    let open = |view: &mut MainView| {
        assert!(view.begin_assignment(
            DocumentId::new(),
            NodeId::new(),
            "Research this".into(),
            None,
            false
        ));
        view.assignments.bots = vec![draft().bot.unwrap()];
        view.assignments.listing = None;
    };
    open(&mut view);
    let menu = view.assignment_semantics(&cx).unwrap();
    let choice = menu
        .children
        .iter()
        .find(|n| n.label.as_deref() == Some("Research"))
        .unwrap()
        .occurrence;
    assert!(view.accessibility_action(&mut workspace.ws, choice, Request::Click, None));
    let dialog = view.assignment_semantics(&cx).unwrap();
    assert!(dialog.modal && dialog.role == Role::Dialog);
    let input = dialog
        .children
        .iter()
        .find(|n| n.role == Role::TextInput)
        .unwrap()
        .occurrence;
    let cancel = dialog
        .children
        .iter()
        .find(|n| n.label.as_deref() == Some(t(cx.lang, Key::DelegateCancel)))
        .unwrap()
        .occurrence;
    assert_eq!(view.accessibility_focus(cx.view), Some(input));
    let before = view.semantics_revision();
    assert!(view.accessibility_action(
        &mut workspace.ws,
        input,
        Request::SetValue,
        Some(&ActionData::Value("Check".into()))
    ));
    assert_ne!(before, view.semantics_revision());
    let before = view.semantics_revision();
    view.assignments.modal.as_mut().unwrap().error = Some(Key::AssignDenied);
    assert_ne!(before, view.semantics_revision());
    for lang in koru_i18n::Lang::ALL {
        let node = view.assignment_semantics(&Shell { lang, ..cx }).unwrap();
        assert!(node.label.unwrap().contains(t(lang, Key::AssignDenied)));
        assert!(
            node.children
                .iter()
                .any(|c| c.occurrence == input && c.value.as_deref() == Some("Check"))
        );
        for bounds in node.children.iter().filter_map(|c| c.bounds) {
            assert!(bounds.x >= 0. && bounds.x + bounds.w <= view.viewport.0);
        }
    }
    let root = vello::kurbo::Affine::IDENTITY;
    let frame =
        koru_draw::inspect::Frame::begin(1, root, koru_draw::scene::rect(0., 0., 280., 460.));
    view.draw_assignment(&mut vello::Scene::new(), root);
    let records = frame.finish().records;
    let column = records
        .iter()
        .position(|entry| entry.name == "Assignment composer")
        .unwrap();
    assert!(records[column].parent.is_some());
    assert!(
        records
            .iter()
            .any(|entry| entry.name == "Assignment control" && entry.parent == Some(column))
    );
    assert!(view.accessibility_action(&mut workspace.ws, cancel, Request::Focus, None));
    assert_eq!(view.accessibility_focus(cx.view), Some(cancel));
    assert!(view.accessibility_action(&mut workspace.ws, cancel, Request::Click, None));
    assert!(!view.delegation_open());
    open(&mut view);
    assert!(!view.accessibility_action(&mut workspace.ws, choice, Request::Click, None));
    assert!(view.pending_assignment_pills.is_empty());
}
