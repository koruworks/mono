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
fn new_room_owns_keyboard_ime_and_accessibility_until_dismissed() {
    let _theme = crate::tests::lock_theme();
    let (_, mut w, mut view, row) = launch();
    let slot = ViewSlot::from_raw(2);
    view.seat_accessibility(WindowSlot::from_raw(7), slot);
    view.set_viewport(720., 440.);
    view.roster.offer_room_for_test(row.home);
    render(&mut view, &w);
    view.focus_on(Focus::List);
    assert!(view.roster.focus_chat_control(roster::inbox::NEW_ROOM));
    let before = view.accessibility_focus(slot).unwrap();
    let key = |view: &mut Chats, w: &mut Workspace, k| {
        view.key(&mut w.ws, &Key::Named(k), None, ModifiersState::empty())
    };
    assert!(key(&mut view, &mut w, NamedKey::Enter));
    render(&mut view, &w);
    let field = view.accessibility_focus(slot).unwrap();
    assert_ne!(field, before);
    assert!(view.ime_target().is_some());
    assert_eq!(view.semantics(slot, Publication::Whole).len(), 1);
    assert!(!view.accessibility_action(&mut w.ws, before, accesskit::Action::Click, None));
    type_words(&mut view, &mut w, "Topic");
    render(&mut view, &w);
    // Edits retire the old publication. Neither a Focus nor a delayed
    // submit can reach the new text through the previous occurrence.
    assert!(!view.accessibility_action(&mut w.ws, field, accesskit::Action::Focus, None));
    let current = view.accessibility_focus(slot).unwrap();
    assert_ne!(field, current);
    assert!(view.accessibility_action(&mut w.ws, current, accesskit::Action::Focus, None));
    assert!(key(&mut view, &mut w, NamedKey::Escape));
    render(&mut view, &w);
    assert!(view.roster.room_form().is_none());
    assert_eq!(view.accessibility_focus(slot), Some(before));
    assert!(!view.accessibility_action(&mut w.ws, field, accesskit::Action::Click, None));
}

#[test]
fn keyboard_menu_can_route_exact_room_and_stale_actions_cannot_move_a_new_window() {
    let _theme = crate::tests::lock_theme();
    let (_, mut w, mut view, row) = launch();
    let id = ChatId::new();
    // A successful creation may arrive before its directory row.
    view.opening_room = Some(id);
    assert!(!view.requests());
    assert_eq!(view.opening_room, Some(id));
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
    assert!(view.requests());
    assert_eq!(view.opening_room, None);
    assert_eq!(view.active, Some(id));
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

fn compact_fixture() -> (Workspace, Chats, RosterBot) {
    let (_, w, peer, row) = launch();
    let mut view = Chats::compact(peer.scope.unwrap());
    view.roster = peer.roster;
    view.set_window_focused(true);
    view.seat_accessibility(WindowSlot::from_raw(17), ViewSlot::from_raw(8));
    (w, view, row)
}

#[test]
fn compact_new_room_owns_focus_waits_for_its_row_and_keeps_drafts_separate() {
    use accesskit::Action;
    use roster::inbox::NEW_ROOM;

    let _theme = crate::tests::lock_theme();
    let (mut w, mut v, row) = compact_fixture();
    v.set_viewport(320., 360.);
    v.roster.offer_room_for_test(row.home);
    v.focus_on(Focus::List);
    render(&mut v, &w);
    let press = |v: &mut Chats, w: &mut Workspace, k| {
        assert!(v.key(&mut w.ws, &Key::Named(k), None, ModifiersState::empty()));
        render(v, w);
    };
    press(&mut v, &mut w, NamedKey::F6);
    let toolbar = v.accessibility_focus(v.slot).unwrap();
    press(&mut v, &mut w, NamedKey::Escape);
    assert!(v.roster.focus_chat_control(NEW_ROOM));
    let new_room = v.accessibility_focus(v.slot).unwrap();
    press(&mut v, &mut w, NamedKey::Enter);
    assert!(v.ime_target().is_some());
    assert_eq!(v.nodes(v.slot).len(), 1);
    assert!(!v.perform(toolbar, Action::Click, None));
    type_words(&mut v, &mut w, "discard");
    render(&mut v, &w);
    let discarded = v.accessibility_focus(v.slot).unwrap();
    press(&mut v, &mut w, NamedKey::Escape);
    assert!(v.on_list() && v.roster.room_form().is_none());
    assert_eq!(v.accessibility_focus(v.slot), Some(new_room));
    assert!(v.take_float_command().is_none());
    assert!(v.perform(new_room, Action::Click, None));
    render(&mut v, &w);
    assert!(!v.perform(discarded, Action::Focus, None));
    type_words(&mut v, &mut w, "Planning");
    // Enter the filter and first choice, select both, then pick the second lead.
    for k in [
        NamedKey::Enter,
        NamedKey::Enter,
        NamedKey::Space,
        NamedKey::Tab,
        NamedKey::Space,
        NamedKey::Tab,
        NamedKey::Enter,
        NamedKey::Tab,
        NamedKey::Enter,
    ] {
        press(&mut v, &mut w, k);
    }
    let dialog = v.nodes(v.slot).pop().unwrap();
    let create = dialog
        .children
        .iter()
        .find(|n| n.label.as_deref() == Some(t(crate::format::lang(), Words::RoomCreate)))
        .unwrap();
    let (x, y) = create.bounds.unwrap().centre();
    assert!(x > 0. && y > 0. && x < 320. && y < 360.);
    assert!(v.perform(create.occurrence, Action::Click, None));
    let id = ChatId::new();
    let room = v.roster.accept_room_for_test(id);
    assert_eq!(room.title, "Planning");
    assert!(!v.requests());
    assert_eq!(v.opening_room, Some(id));
    let lead = &room.room.participants[1];
    let expected = format!(
        "{} ({})",
        lead.name,
        t(crate::format::lang(), Words::RoomPaneLead)
    );
    let bots = room
        .room
        .participants
        .iter()
        .map(|p| crate::bots::tests::bot(BotId::from_uuid(p.bot_id), row.home, &p.name, false))
        .collect();
    v.roster
        .inbox_fixture(row.home, vec![room], vec![], bots, 0);
    assert!(v.requests());
    render(&mut v, &w);
    assert_eq!(v.opening_room, None);
    assert_eq!(v.active, Some(id));
    assert!(v.small().unwrap().room);
    assert!(
        v.nodes(v.slot)
            .iter()
            .any(|n| n.label.as_deref().is_some_and(|s| s.contains(&expected)))
    );
    assert!(!v.perform(create.occurrence, Action::Click, None));
    type_words(&mut v, &mut w, "private draft");
    assert!(v.back_to_list());
    let bot = v.roster.bots()[0].clone();
    assert!(v.open(bot.clone(), bot.main_chat));
    render(&mut v, &w);
    assert!(!v.active_chat().unwrap().has_unsent_draft());
    type_words(&mut v, &mut w, "other draft");
    assert!(v.back_to_list());
    assert!(v.roster.press_key(roster::inbox::room_key(id.as_uuid())));
    assert!(v.requests());
    assert_eq!(
        v.active_chat().unwrap().composer_text_for_host_test(),
        "private draft"
    );
    assert!(v.back_to_list());
    assert!(v.open(bot.clone(), bot.main_chat));
    assert_eq!(
        v.active_chat().unwrap().composer_text_for_host_test(),
        "other draft"
    );
}

#[test]
fn compact_list_stays_pinned_opens_needs_you_and_retires_the_toolbar() {
    let _theme = crate::tests::lock_theme();
    use compact::Button;
    use koru_workspace_host::FloatCommand;
    let (mut w, mut v, _) = compact_fixture();
    assert!(v.floating_companion());
    assert!(v.on_list());
    assert_eq!(v.window_family(), None);
    for (width, height) in [(320., 360.), (400., 614.)] {
        v.set_viewport(width, height);
        render(&mut v, &w);
        assert_eq!(v.list.w, width);
        assert!(v.body_view().is_none());
        assert_eq!(v.body.w, 0.);
        assert!(v.chrome.as_ref().unwrap().1.diagnostics.is_empty());
        for &b in v.buttons() {
            let rect = v.button_bounds(b).unwrap();
            assert!(rect.x >= 0. && rect.x + rect.w <= width && rect.y + rect.h <= v.list.y);
        }
    }
    assert_eq!(v.roster.waiting_count(), Some(4));
    assert!(v.roster.press_key(roster::inbox::UNREAD));
    render(&mut v, &w);
    assert!(v.roster.keyboard_stops().contains(&roster::ALL_THREADS));
    assert!(v.key(
        &mut w.ws,
        &Key::Named(NamedKey::F6),
        None,
        ModifiersState::empty()
    ));
    assert_eq!(v.compact_focus, Some(Button::Create));
    let former = v.accessibility_focus(v.slot).unwrap();
    assert!(v.nodes(v.slot).iter().any(|n| n.occurrence == former));
    assert!(v.roster.press_key(roster::ALL_THREADS));
    assert!(v.requests());
    render(&mut v, &w);
    assert!(v.in_queue && v.active.is_none() && v.body_view().is_some());
    assert_eq!(v.list.w, 0.);
    assert!(!v.perform(former, accesskit::Action::Click, None));
    assert!(v.key(
        &mut w.ws,
        &Key::Named(NamedKey::Escape),
        None,
        ModifiersState::empty()
    ));
    assert!(v.on_list());
    assert!(!v.perform(former, accesskit::Action::Click, None));
    assert!(v.compact_action(Button::Open));
    assert!(v.take_wants_new_window().unwrap().is::<Open>());
    assert!(v.compact_action(Button::Dock));
    assert_eq!(v.take_float_command(), Some(FloatCommand::Dock));
    assert!(v.compact_action(Button::Close));
    assert_eq!(v.take_float_command(), Some(FloatCommand::CloseCompanion));
}

#[test]
fn compact_back_expands_main_and_three_and_surfaces_a_reply_beyond_the_three() {
    let _theme = crate::tests::lock_theme();
    let (mut w, mut v, row) = compact_fixture();
    let mut bot = crate::bots::tests::bot(row.id, row.home, &row.name, false);
    bot.main_chat = row.main_chat;
    assert!(v.open(row.clone(), row.main_chat));
    render(&mut v, &w);
    type_words(&mut v, &mut w, "retained");
    let back = v
        .small()
        .unwrap()
        .view
        .controls()
        .into_iter()
        .find(|(_, label, _, _)| label == t(crate::format::lang(), Words::Back))
        .unwrap()
        .0;
    assert!(
        v.small_mut()
            .unwrap()
            .view
            .accessible_action(back, accesskit::Action::Click)
    );
    assert!(v.requests() && v.on_list());
    let ids = [
        row.main_chat,
        ChatId::new(),
        ChatId::new(),
        ChatId::new(),
        ChatId::new(),
    ];
    let assigned = ids[4];
    let rows = |v: &Chats| {
        v.roster
            .thread_keys()
            .into_iter()
            .filter(|k| k.part == "thread-open")
            .collect::<Vec<_>>()
    };
    let action = |v: &mut Chats, part: &str| {
        let k = v
            .roster
            .thread_keys()
            .into_iter()
            .find(|k| k.part == part)
            .unwrap();
        assert!(v.roster.press_key(k));
    };
    for position in [1, 2] {
        let lane = v.lane.as_mut().unwrap();
        v.roster.compact_threads_fixture(lane, &bot, &ids, position);
        assert_eq!(
            crate::mainview::thread_unread(&lane.thread_list().activity[&assigned], false),
            position == 2
        );
        render(&mut v, &w);
        assert_eq!(rows(&v).len(), 4);
    }
    action(&mut v, "thread-all");
    assert_eq!(rows(&v).len(), 5);
    for part in [
        "thread-search",
        "thread-filter-all",
        "thread-assigned",
        "thread-routines",
        "thread-back",
    ] {
        assert!(
            v.roster.thread_keys().iter().any(|k| k.part == part),
            "{part}"
        );
    }
    let last = rows(&v)[4];
    assert!(v.roster.press_key(last));
    assert!(v.requests());
    assert_eq!(v.active, Some(assigned));
    render(&mut v, &w);
    assert!(
        v.small()
            .unwrap()
            .view
            .controls()
            .iter()
            .any(|(_, s, _, _)| s.contains("Current page title"))
    );
    assert!(v.back_to_list());
    action(&mut v, "thread-back");
    assert_eq!(rows(&v).len(), 4);
    assert!(v.open(row.clone(), row.main_chat));
    assert_eq!(
        v.small()
            .unwrap()
            .view
            .surface()
            .composer_text_for_host_test(),
        "retained"
    );
    assert!(v.bind(Some(Scope {
        workspace: koru_store_core::ids::WorkspaceId::new(),
        ..v.scope.unwrap()
    })));
    assert!(v.on_list() && v.lane.is_none() && v.roster.thread_keys().is_empty());
}

#[test]
fn compact_all_threads_finds_the_same_assignment_after_it_leaves_in_progress() {
    use accesskit::{Action, ActionData};
    use koru_ai_core::bots::threads::State;
    let _theme = crate::tests::lock_theme();
    let (w, mut v, row) = compact_fixture();
    v.set_viewport(380., 614.);
    let mut bot = crate::bots::tests::bot(row.id, row.home, &row.name, false);
    bot.main_chat = row.main_chat;
    v.roster
        .inbox_fixture(row.home, vec![], vec![], vec![bot.clone()], 0);
    assert!(v.open(row.clone(), row.main_chat));
    assert!(v.back_to_list());
    let assigned = ChatId::new();
    let ids = [
        row.main_chat,
        ChatId::new(),
        ChatId::new(),
        ChatId::new(),
        assigned,
    ];
    let lane = v.lane.as_mut().unwrap();
    v.roster.compact_threads_fixture(lane, &bot, &ids, 2);
    let mut thread = lane.thread_list().activity[&assigned].clone();
    render(&mut v, &w);
    assert_eq!(
        v.roster
            .thread_keys()
            .iter()
            .filter(|k| k.part == "thread-open")
            .count(),
        4
    );
    assert_eq!(v.roster.waiting_count(), Some(0));
    assert!(v.roster.press_key(roster::ALL_THREADS));
    assert!(v.requests() && v.in_queue);
    thread.state = State::Working;
    v.queue
        .as_mut()
        .unwrap()
        .compact_progress_fixture(&bot, &thread);
    render(&mut v, &w);
    let lang = crate::format::lang();
    let named = |v: &Chats, text: &str| {
        v.nodes(v.slot)
            .into_iter()
            .filter(|n| n.label.as_deref().is_some_and(|s| s.contains(text)))
            .map(|n| n.occurrence)
            .collect::<Vec<_>>()
    };
    let tab = |v: &Chats, word| {
        let label = t(lang, word);
        v.nodes(v.slot)
            .into_iter()
            .find(|n| {
                n.label
                    .as_deref()
                    .is_some_and(|s| s == label || s.starts_with(&format!("{label} · ")))
            })
            .unwrap()
            .occurrence
    };
    let needs = tab(&v, Words::AssignmentNeedsYou);
    let busy = tab(&v, Words::ThreadProgress);
    let all = tab(&v, Words::QueueAll);
    let order = v
        .nodes(v.slot)
        .into_iter()
        .map(|n| n.occurrence)
        .filter(|n| [needs, busy, all].contains(n))
        .collect::<Vec<_>>();
    assert_eq!(order, [needs, busy, all]);
    assert!(named(&v, &thread.title).is_empty());
    assert!(v.perform(busy, Action::Click, None));
    render(&mut v, &w);
    let old = named(&v, &thread.title);
    assert_eq!(old.len(), 1);
    thread.state = State::Quiet;
    v.queue
        .as_mut()
        .unwrap()
        .compact_progress_fixture(&bot, &thread);
    render(&mut v, &w);
    assert!(named(&v, &thread.title).is_empty());
    assert!(!v.perform(old[0], Action::Click, None));
    assert!(v.perform(tab(&v, Words::QueueAll), Action::Click, None));
    v.queue.as_mut().unwrap().compact_all_fixture(&thread, "");
    render(&mut v, &w);
    assert_eq!(named(&v, "Planning room").len(), 1, "one Room");
    let room = named(&v, "Planning room")[0];
    let search = tab(&v, Words::ThreadSearch);
    assert!(v.perform(
        search,
        Action::SetValue,
        Some(&ActionData::Value("research".into()))
    ));
    v.queue
        .as_mut()
        .unwrap()
        .compact_all_fixture(&thread, "research");
    render(&mut v, &w);
    let hits = named(&v, "Weekly research");
    assert!(named(&v, "Planning room").is_empty());
    assert_eq!(hits.len(), 1);
    assert!(v.perform(hits[0], Action::Click, None));
    assert!(v.requests());
    assert_eq!(v.active, Some(assigned));
    render(&mut v, &w);
    assert!(
        v.small()
            .unwrap()
            .view
            .controls()
            .iter()
            .any(|(_, label, _, _)| label.contains("Current page title"))
    );
    assert!(!v.perform(room, Action::Click, None));
}

#[test]
fn compact_card_and_chat_escape_separately_with_a_draft_and_old_controls_retire() {
    let _theme = crate::tests::lock_theme();
    let (mut w, mut v, row) = compact_fixture();
    assert!(v.open(row.clone(), row.main_chat));
    render(&mut v, &w);
    type_words(&mut v, &mut w, "remain");
    let id = koru_ai_core::bots::queue::CardId::Question(uuid::Uuid::new_v4());
    let s = v.small_mut().unwrap();
    assert_eq!(s.view.surface().shown_chat_id(), Some(row.main_chat));
    assert!(s.view.attach(row.main_chat, id));
    render(&mut v, &w);
    assert!(v.active_chat().is_none());
    let retired = v
        .nodes(v.slot)
        .into_iter()
        .find(|n| n.label.as_deref() == Some(t(crate::format::lang(), Words::Back)))
        .unwrap()
        .occurrence;
    assert!(v.key(
        &mut w.ws,
        &Key::Named(NamedKey::Escape),
        None,
        ModifiersState::empty()
    ));
    render(&mut v, &w);
    assert!(!v.perform(retired, accesskit::Action::Click, None));
    assert_eq!(
        v.active_chat().unwrap().composer_text_for_host_test(),
        "remain"
    );
    assert!(v.take_float_command().is_none());
    assert!(v.key(
        &mut w.ws,
        &Key::Named(NamedKey::Escape),
        None,
        ModifiersState::empty()
    ));
    assert_eq!(
        v.take_float_command(),
        Some(koru_workspace_host::FloatCommand::CloseCompanion)
    );
}

#[test]
fn rail_exposes_float_only_on_passive_hosts_and_refuses_stale_actions() {
    let (mut main, _) = container();
    use koru_workspace_host::FloatCommand;
    let open = MenuAction::FloatChat(Words::FloatChatOpen);
    let focus = MenuAction::FloatChat(Words::FloatChatFocus);
    let dock = MenuAction::FloatChat(Words::FloatChatOn);
    let supported = koru_window::non_activating::is_supported();
    assert_eq!(main.window_commands().contains(&open), supported);
    assert_eq!(main.choose_bot_roster_action(None, open), supported);
    assert_eq!(
        main.take_float_command(),
        supported.then_some(FloatCommand::Show)
    );
    assert!(main.sync_workspace_float(true, false, false));
    assert!(!main.choose_bot_roster_action(None, open));
    assert_eq!(main.choose_bot_roster_action(None, focus), supported);
    assert_eq!(
        main.take_float_command(),
        supported.then_some(FloatCommand::Focus)
    );
    assert_eq!(main.choose_bot_roster_action(None, dock), supported);
    assert_eq!(
        main.take_float_command(),
        supported.then_some(FloatCommand::Dock)
    );
    assert!(main.sync_workspace_float(false, false, false));
    assert!(!main.choose_bot_roster_action(None, dock));
}

#[test]
fn personal_window_keeps_drafts_independent_and_its_close_addresses_one_bot() {
    use koru_workspace_host::{FloatCommand, ItemAction};
    let _theme = crate::tests::lock_theme();
    let (mut w, mut shared, row) = compact_fixture();
    let home = shared.scope.unwrap();
    let mut own = Chats::compact(home);
    own.attach_item(row.id.as_uuid());
    own.set_window_focused(true);
    assert_eq!(own.selected, Some(row.id));
    assert_ne!(own.companion_item(), shared.companion_item());
    own.roster.listed_for_test(vec![row.clone()]);
    for (chat, text) in [(&mut own, "single"), (&mut shared, "shared")] {
        assert!(chat.open(row.clone(), row.main_chat));
        render(chat, &w);
        type_words(chat, &mut w, text);
    }
    assert!(!own.is_auxiliary());
    assert!(own.bind(None));
    assert!(own.is_auxiliary());
    assert!(!own.visible_after_restore());
    assert!(own.active.is_none() && own.small().is_none());
    assert!(!own.sync_workspace_float(true, true, false));
    assert!(own.bind(Some(home)));
    // Even an immediate tray restore waits for the icon's fresh roster.
    assert!(own.is_auxiliary());
    assert!(!own.visible_after_restore());
    assert!(own.sync_workspace_float(true, true, false));
    assert!(own.visible_after_restore());
    assert!(!own.is_auxiliary());
    assert!(own.sync_workspace_float(false, true, false));
    assert!(!own.visible_after_restore());
    assert!(own.is_auxiliary());
    assert!(own.sync_workspace_float(true, true, false));
    own.roster.listed_for_test(vec![row.clone()]);
    assert_eq!(own.selected, Some(row.id));
    assert!(own.open(row.clone(), row.main_chat));
    render(&mut own, &w);
    for (chat, text) in [(&own, "single"), (&shared, "shared")] {
        assert_eq!(
            chat.small()
                .unwrap()
                .view
                .surface()
                .composer_text_for_host_test(),
            text
        );
    }
    assert!(own.close_compact());
    assert!(
        matches!(own.take_float_command(),Some(FloatCommand::Item{id,action:ItemAction::Close,..}) if id==row.id.as_uuid())
    );
    assert_eq!(shared.active, Some(row.main_chat));
}

#[test]
fn personal_menu_from_the_current_chat_and_list_revalidates_a_dock() {
    use koru_workspace_host::{FloatCommand, ItemAction};
    let _theme = crate::tests::lock_theme();
    let (w, mut v, row) = compact_fixture();
    assert!(v.open(row.clone(), row.main_chat));
    render(&mut v, &w);
    assert!(v.current_menu((24., 45.)));
    let action = |v: &Chats, word| {
        v.menu
            .as_ref()
            .unwrap()
            .popup
            .items()
            .iter()
            .position(|item| *item == MenuAction::FloatChat(word))
    };
    let pin = action(&v, Words::SmallChatFloat);
    if !koru_window::non_activating::is_supported() {
        assert!(pin.is_none());
        return;
    }
    assert!(pin.is_some());
    assert!(v.choose(pin));
    assert!(
        matches!(v.take_float_command(),Some(FloatCommand::Item{id,action:ItemAction::Pin(None),..}) if id==row.id.as_uuid())
    );
    assert!(v.sync_floating_items(&[row.id.as_uuid()]));
    assert!(v.back_to_list());
    render(&mut v, &w);
    assert!(v.roster.press_key(roster::more_key(row.id)));
    assert!(v.requests());
    let back = action(&v, Words::FloatBotBack);
    assert!(back.is_some());
    assert!(v.sync_floating_items(&[]));
    assert!(v.choose(back));
    assert!(v.take_float_command().is_none());
}

#[test]
fn profile_companion_rechecks_access_returns_to_list_and_keeps_drafts_in_their_visit() {
    let _theme = crate::tests::lock_theme();
    let (mut w, mut own, row) = compact_fixture();
    let home = own.scope.unwrap();
    let profile = koru_core::ProfileId::from_uuid(home.profile);
    let a = koru_core::WorkspaceId::from_uuid(home.workspace.as_uuid());
    let b = koru_core::WorkspaceId::new();
    own.attach_item(row.id.as_uuid());
    own.set_profile_item(Some(a));
    let key = own.companion_item();
    assert!(matches!(
        key,
        Some(koru_workspace_host::FloatingWindow::Item {
            workspace: None,
            ..
        })
    ));
    assert!(own.open(row.clone(), row.main_chat));
    render(&mut own, &w);
    type_words(&mut own, &mut w, "in A");
    let old = own.accessibility_focus(own.slot).unwrap();
    assert!(own.set_pane_context(vec![], profile, vec![], Some(b)));
    assert!(own.is_auxiliary() && own.scope.is_none() && !own.visible_after_restore());
    assert!(!own.perform(old, accesskit::Action::Focus, None));
    assert!(own.sync_workspace_float(true, true, false));
    assert!(own.on_list() && own.selected.is_none());
    assert_eq!(own.scope.unwrap().workspace.as_uuid(), b.as_uuid());
    assert_eq!(own.companion_item(), key);
    assert!(own.open(row.clone(), row.main_chat));
    render(&mut own, &w);
    assert!(!own.active_chat().unwrap().has_unsent_draft());
    type_words(&mut own, &mut w, "in B");
    // Revoking in B must retire the old editor before tray restore.
    assert!(own.sync_workspace_float(false, true, false));
    assert!(own.scope.is_none() && own.is_auxiliary() && own.active.is_none());
    own.set_pane_context(vec![], koru_core::ProfileId::new(), vec![], Some(b));
    assert!(!own.sync_workspace_float(true, true, false));
    assert!(!own.visible_after_restore());
    own.set_pane_context(vec![], profile, vec![], Some(a));
    assert!(own.sync_workspace_float(true, true, false));
    assert!(own.on_list() && own.selected.is_none());
    assert!(own.open(row.clone(), row.main_chat));
    render(&mut own, &w);
    assert_eq!(
        own.active_chat().unwrap().composer_text_for_host_test(),
        "in A"
    );
    own.set_profile_item(None);
    assert!(own.set_pane_context(vec![], profile, vec![], Some(b)));
    assert!(!own.sync_workspace_float(true, true, false));
    assert!(!own.visible_after_restore());
}
