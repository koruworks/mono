// SPDX-License-Identifier: MPL-2.0
use super::*;
#[test]
fn peer_is_not_a_second_container() {
    let view = Chats::new(Open {
        scope: Scope {
            owner: 1,
            profile: uuid::Uuid::new_v4(),
            workspace: koru_store_core::ids::WorkspaceId::new(),
        },
        selected: None,
    });
    assert_eq!(view.window_family(), Some("chats"));
    assert_eq!(view.preferred_window_size().unwrap().0, (1280., 760.));
    assert!(!view.is_container());
}

use crate::mainview::{harness::container, tab::TabView};
use crate::manager_view::ManagerView;
use koru_ai_core::bots::references::{ReferenceParticipant, RoomInfo, RoomThread};
use koru_dictation::DictationAction;
use koru_workspace::Workspace;
use koru_workspace_host::accessibility::{Scope as Publication, ViewSlot, WindowSlot};
use winit::keyboard::{Key, ModifiersState, NamedKey};

fn launch() -> (MainView, Workspace, Chats, RosterBot) {
    let (mut main, workspace) = container();
    let id = workspace.ws.id().unwrap();
    let home = koru_store_core::ids::WorkspaceId::from_uuid(id.as_uuid());
    let bot = crate::bots::tests::bot(BotId::mint(), home, "Atlas", false);
    let row = RosterBot::from(bot.clone());
    main.explore.bots_mut().listed_for_test(vec![row.clone()]);
    assert!(main.choose_bot_roster_action(None, MenuAction::ChatsWindow));
    let open = *main
        .take_wants_new_window()
        .unwrap()
        .downcast::<Open>()
        .ok()
        .unwrap();
    assert!(main.take_wants_new_window().is_none());
    let mut view = Chats::new(open);
    view.set_window_focused(true);
    view.roster
        .inbox_fixture(home, vec![], vec![], vec![bot], 4);
    (main, workspace, view, row)
}
fn type_words(view: &mut impl View, w: &mut Workspace, words: &str) {
    for c in words.chars() {
        let s = c.to_string();
        assert!(view.key(
            &mut w.ws,
            &Key::Character(s.clone().into()),
            Some(&s),
            ModifiersState::empty()
        ));
    }
}
fn text(view: &mut Chats) -> String {
    view.active_bot()
        .unwrap()
        .conversation_mut()
        .unwrap()
        .composer_text()
}
fn render(view: &mut Chats, w: &Workspace) {
    view.draw(
        &mut vello::Scene::new(),
        w,
        &koru_draw::ImageCache::new(),
        vello::kurbo::Affine::IDENTITY,
        true,
        (-1., -1.),
    );
}

#[test]
fn peer_thread_list_opens_here_or_passes_the_exact_conversation_to_main() {
    let _theme = crate::tests::lock_theme();
    let (mut main, w, mut view, row) = launch();
    let mut bot = crate::bots::tests::bot(row.id, row.home, &row.name, false);
    let assigned = ChatId::new();
    bot.main_chat = row.main_chat;
    assert!(view.open(row.clone(), row.main_chat));
    let Visit::Bot(active) = view.visits.get_mut(&row.main_chat).unwrap() else {
        panic!()
    };
    view.roster.thread_fixture(active, &bot, assigned);
    view.set_section(Some(Section::Threads));
    assert_eq!(view.section, Some(Section::Routines));
    view.set_section(None);
    view.layout();
    render(&mut view, &w);
    let key = |v: &Chats, name: &str| {
        v.roster
            .thread_keys()
            .into_iter()
            .filter(|key| key.part == name)
            .last()
            .unwrap()
    };
    let press = |v: &mut Chats, name: &str| assert!(v.roster.press_key(key(v, name)));
    press(&mut view, "thread-menu");
    press(&mut view, "thread-tab");
    assert!(view.requests());
    assert_eq!(view.active, Some(row.main_chat));
    assert!(main.receive_chat_window(view.take_container_request().unwrap()));
    assert_eq!(main.tabs().active_tab().view.chat_id(), Some(assigned));
    press(&mut view, "thread-open");
    assert!(view.requests());
    assert_eq!(view.active, Some(assigned));
}

#[test]
fn same_thread_two_composers_then_main_disappears_and_returns() {
    let _theme = crate::tests::lock_theme();
    let (mut main, mut w, mut view, row) = launch();
    let chat = row.main_chat;
    assert!(main.open_bot_tab(row.clone()));
    assert!(view.open(row.clone(), chat));
    let TabView::Bot(bot) = main.active_view() else {
        panic!()
    };
    type_words(bot, &mut w, "main draft");
    type_words(&mut view, &mut w, "peer draft");
    assert_eq!(text(&mut view), "peer draft");
    assert!(view.current_menu((24., 45.)));
    assert!(view.choose(Some(1)));
    let ask = view.take_container_request().unwrap();
    assert!(main.receive_chat_window(ask));
    let TabView::Bot(bot) = main.active_view() else {
        panic!()
    };
    let original = bot.conversation_mut().unwrap();
    assert_eq!(original.owned_conversation().unwrap().chat, chat);
    assert_eq!(original.composer_text(), "main draft");
    assert_eq!(
        view.active_bot()
            .unwrap()
            .conversation()
            .unwrap()
            .owned_conversation()
            .unwrap()
            .chat,
        chat
    );
    drop(main);
    type_words(&mut view, &mut w, " continues");
    assert_eq!(text(&mut view), "peer draft continues");
    view.active_bot().unwrap().shown_pass(None);
    assert!(view.active_bot().unwrap().conversation_started());
    assert!(view.show_queue(Default::default()));
    let Visit::Bot(parked) = &view.visits[&chat] else {
        panic!()
    };
    assert!(!parked.conversation_started());
    assert!(view.open(row, chat));
    view.active_bot().unwrap().shown_pass(None);
    assert!(view.active_bot().unwrap().conversation_started());
    assert_eq!(text(&mut view), "peer draft continues");
    assert_eq!(view.visits.len(), 1);
    assert!(view.handle_chat_request(ChatRequest::AgentSettings));
    let (mut another, _) = container();
    assert!(
        !another.receive_chat_window(view.take_container_request().unwrap()),
        "a new scope cannot receive earlier requests"
    );
}

#[test]
fn reselecting_a_workspace_restores_only_its_own_drafts_and_sign_out_retires_them() {
    let _theme = crate::tests::lock_theme();
    let (_, mut w, mut view, row) = launch();
    let scope = view.scope.unwrap();
    assert!(view.open(row.clone(), row.main_chat));
    type_words(&mut view, &mut w, "a");
    view.current_menu((40., 50.));
    view.handle_chat_request(ChatRequest::AgentSettings);
    assert!(view.roster.press_key(roster::inbox::UNREAD));
    let other = Scope {
        workspace: koru_store_core::ids::WorkspaceId::new(),
        ..scope
    };
    assert!(view.bind(Some(other)));
    assert!(view.menu.is_none() && view.active.is_none() && view.active_chat().is_none());
    assert!(!view.roster.is_filtered());
    assert!(view.take_container_request().is_none());
    assert!(view.visits.is_empty());
    assert!(view.bind(Some(scope)));
    assert!(view.open(row.clone(), row.main_chat));
    assert_eq!(text(&mut view), "a");
    assert!(view.set_account_state(koru_agent_wire::AccountState {
        active_scope: scope.owner + 1,
        ..Default::default()
    }));
    assert!(view.active.is_none() && view.visits.is_empty() && view.parked.is_empty());
}

#[test]
fn dictation_belongs_to_the_origin_even_after_switching_and_rejects_old_generations() {
    let _theme = crate::tests::lock_theme();
    let (_, mut w, mut view, row) = launch();
    let first = row.main_chat;
    let next = ChatId::new();
    view.open(row.clone(), first);
    let mut manager = ManagerView::Chats(Box::new(view));
    assert!(manager.dictate(&mut w.ws, &DictationAction::Begin { generation: 8 }));
    assert!(manager.dictation_records());
    let ManagerView::Chats(view) = &mut manager else {
        unreachable!()
    };
    assert!(view.open(row.clone(), next));
    assert!(!manager.dictate(
        &mut w.ws,
        &DictationAction::Commit {
            generation: 7,
            text: "stale".into()
        }
    ));
    assert!(manager.dictate(
        &mut w.ws,
        &DictationAction::Commit {
            generation: 8,
            text: "original".into()
        }
    ));
    assert!(!manager.dictation_records());
    let ManagerView::Chats(view) = &mut manager else {
        unreachable!()
    };
    assert_eq!(text(view), "");
    assert!(view.open(row, first));
    assert_eq!(text(view), "original");
}

#[test]
fn keyboard_menu_can_route_exact_room_and_stale_actions_cannot_move_a_new_window() {
    let _theme = crate::tests::lock_theme();
    let (_, mut w, mut view, row) = launch();
    let id = ChatId::new();
    let mut room = RoomThread {
        thread: id.as_uuid(),
        bot: Some(row.id.as_uuid()),
        settings_revision: Some(1),
        title: "Launch planning".into(),
        revision: 7,
        lifecycle: "active".into(),
        held_by: None,
        updated_at_ms: 1,
        room: RoomInfo {
            workspace_id: row.home.as_uuid(),
            lead_bot: None,
            last_active_bot: None,
            hop_count: 1,
            hop_limit: 4,
            paused_reason: None,
            pause_target: None,
            queue_target: None,
            participants: vec![ReferenceParticipant {
                bot_id: row.id.as_uuid(),
                name: row.name.clone(),
                avatar: Some(2),
                active: true,
                deleted: false,
            }],
        },
    };
    view.roster.inbox_fixture(
        row.home,
        vec![room.clone()],
        vec![(id, 1)],
        vec![crate::bots::tests::bot(row.id, row.home, &row.name, false)],
        4,
    );
    let window = WindowSlot::from_raw(9);
    let slot = ViewSlot::from_raw(3);
    view.seat_accessibility(window, slot);
    view.set_viewport(720., 440.);
    render(&mut view, &w);
    assert!(view.list.w >= 224. && view.body.w > 400.);
    let nodes = view.semantics(slot, Publication::Whole);
    let target = nodes
        .iter()
        .flat_map(|list| &list.children)
        .find(|n| {
            n.label
                .as_deref()
                .is_some_and(|s| s.contains("Launch planning"))
        })
        .unwrap()
        .occurrence;
    let before = view.semantics_revision();
    assert!(view.accessibility_action(&mut w.ws, target, accesskit::Action::Click, None));
    assert_eq!(view.active, Some(id));
    assert_ne!(view.semantics_revision(), before);
    assert_eq!(view.roster.waiting_count(), Some(4));
    assert!(
        view.active_bot().is_none(),
        "Rooms have no Bot settings pane"
    );
    let next = BotId::mint().as_uuid();
    room.room.lead_bot = Some(next);
    room.room.last_active_bot = Some(row.id.as_uuid());
    room.room.participants.push(ReferenceParticipant {
        bot_id: next,
        name: "Beacon".into(),
        avatar: Some(3),
        active: true,
        deleted: false,
    });
    room.revision += 1;
    view.roster.inbox_fixture(
        row.home,
        vec![room],
        vec![(id, 1)],
        vec![crate::bots::tests::bot(row.id, row.home, &row.name, false)],
        4,
    );
    assert!(view.refresh_room());
    view.sync_selection();
    assert!(view.roster.press_key(roster::inbox::UNREAD));
    assert!(view.roster.visible_room(id), "the open Room stays pinned");
    assert_eq!(view.roster.selected(), None);
    let (_, members) = view.room_label().unwrap();
    assert!(members.contains("Atlas") && members.contains("Beacon ("));
    assert_eq!(view.active, Some(id));
    render(&mut view, &w);
    assert!(view.key(
        &mut w.ws,
        &Key::Named(NamedKey::ContextMenu),
        None,
        ModifiersState::empty()
    ));
    let menu = view.semantics(slot, Publication::Delta);
    assert_eq!(menu.len(), 2);
    assert!(view.key(
        &mut w.ws,
        &Key::Named(NamedKey::Escape),
        None,
        ModifiersState::empty()
    ));
    assert!(view.current_menu((22., 32.)));
    assert!(!view.accessibility_action(
        &mut w.ws,
        menu[1].occurrence,
        accesskit::Action::Click,
        None
    ));
    assert!(view.choose(Some(1)));
    let (_, forward) = *view
        .take_container_request()
        .unwrap()
        .downcast::<(Scope, Forward)>()
        .ok()
        .unwrap();
    assert!(matches!(forward,Forward::Room(chat) if chat==id));
    assert!(view.key(
        &mut w.ws,
        &Key::Named(NamedKey::F6),
        None,
        ModifiersState::empty()
    ));
    assert_eq!(view.focus, Focus::List);
    assert!(view.roster.press_key(roster::ALL_THREADS));
    assert!(view.requests());
    assert!(view.active.is_none());
    assert!(
        !view.roster.visible_room(id),
        "a read Room is hidden upon leaving"
    );
    assert!(view.open_room(id));
    assert_eq!(view.active, Some(id));
}

#[test]
fn peer_caption_buttons_and_own_size_survive_manager_dispatch() {
    let _theme = crate::tests::lock_theme();
    let (_, mut w, view, _) = launch();
    let mut manager = ManagerView::Chats(Box::new(view));
    assert_eq!(manager.window_family(), Some("chats"));
    assert!(!manager.is_auxiliary() && !manager.is_container() && !manager.is_global_search());
    assert_eq!(manager.preferred_window_size().unwrap().0, (1280., 760.));
    manager.set_viewport(1090., 680.);
    let close = manager.window_command_bounds().close.unwrap();
    let (x, y) = close.centre();
    assert!(manager.mouse_down(&mut w.ws, x, y, false));
    assert_eq!(manager.take_window_request(), Some(WindowRequest::Close));
    assert!(manager.take_window_request().is_none());
    assert!(manager.key(
        &mut w.ws,
        &Key::Character("\u{17}".into()),
        Some("\u{17}"),
        koru_keys::PRIMARY,
    ));
    assert_eq!(manager.take_window_request(), Some(WindowRequest::Close));
}

#[test]
fn voice_consent_blocks_input_and_rejects_a_click_from_an_earlier_offer() {
    let _theme = crate::tests::lock_theme();
    let (_, mut w, mut view, row) = launch();
    let id = row.main_chat;
    view.open(row, id);
    let slot = ViewSlot::from_raw(3);
    view.seat_accessibility(WindowSlot::from_raw(9), slot);
    let offer = || koru_workspace_host::voice_install::VoiceOffer { terms: vec![] };
    assert!(view.show_voice_consent(offer()));
    let nodes = view.semantics(slot, Publication::Whole);
    assert_eq!(nodes.len(), 1);
    let old = nodes[0]
        .children
        .iter()
        .find(|n| {
            n.occurrence.part == accessibility::consent_part(koru_ui::confirm::Outcome::Confirm)
        })
        .unwrap()
        .occurrence;
    assert!(view.key(
        &mut w.ws,
        &Key::Named(NamedKey::Escape),
        None,
        ModifiersState::empty()
    ));
    assert!(matches!(
        view.take_pane_request(),
        Some(koru_workspace_host::PaneRequest::VoiceConsent(false))
    ));
    assert!(view.show_voice_consent(offer()));
    assert!(!view.accessibility_action(&mut w.ws, old, accesskit::Action::Click, None));
    assert!(view.voice.consent.is_some());
    assert!(view.take_pane_request().is_none());
    assert!(view.ime_target().is_none());
    assert_eq!(view.active, Some(id));
}

#[test]
fn a_picker_and_the_import_receipt_stay_with_the_original_composer() {
    use koru_ai_ui::ComputerPickerKind;
    use koru_workspace_host::PaneRequest;
    let _theme = crate::tests::lock_theme();
    let (_, _, mut view, row) = launch();
    let scope = view.scope.unwrap();
    let first = row.main_chat;
    let second = ChatId::new();
    let path = std::path::PathBuf::from(if cfg!(windows) {
        "C:/sample.txt"
    } else {
        "/sample.txt"
    });
    assert!(view.open(row.clone(), first));
    view.picker = Some((first, ComputerPickerKind::WorkspaceFile));
    assert!(view.ai_computer_path_chosen(path.clone()));
    let Some(PaneRequest::ImportAiWorkspaceFile {
        op,
        workspace,
        path: asked,
    }) = view.take_pane_request()
    else {
        panic!("a request only, no file opened")
    };
    assert_eq!(workspace.as_uuid(), scope.workspace.as_uuid());
    assert_eq!(asked, path);
    assert!(!view.ai_computer_path_chosen(path.clone()));
    assert!(view.open(row, second));
    assert!(view.ai_workspace_file_imported(op, Err("fixture".into())));
    assert!(!view.ai_workspace_file_imported(op, Ok(koru_core::DocumentId::new())));
    assert_eq!(view.active, Some(second));
    assert!(!view.active_chat().unwrap().has_unsent_draft());
    view.picker = Some((second, ComputerPickerKind::WorkspaceFile));
    assert!(view.ai_computer_path_chosen(path.clone()));
    let Some(PaneRequest::ImportAiWorkspaceFile { op, .. }) = view.take_pane_request() else {
        panic!()
    };
    view.picker = Some((second, ComputerPickerKind::File));
    view.bind(Some(Scope {
        workspace: koru_store_core::ids::WorkspaceId::new(),
        ..scope
    }));
    assert!(!view.ai_computer_path_chosen(path));
    assert!(!view.ai_workspace_file_imported(op, Ok(koru_core::DocumentId::new())));
}
