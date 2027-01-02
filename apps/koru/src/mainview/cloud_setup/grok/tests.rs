// SPDX-License-Identifier: MPL-2.0
use super::*;
use koru_ai_core::{
    AiProviderId, Chat, ProfileId, Timestamp,
    bots::{BotChatLabel, BotConversation, BotId},
};
use koru_store_core::ids::WorkspaceId;

#[test]
fn bulk_cloud_move_keeps_the_selected_pod_and_mode_as_capacity_changes() {
    let id = Uuid::new_v4();
    let mut pod = koru_agent_wire::BotPod {
        bots: Vec::new(),
        id: id.to_string(),
        name: "Pod B".into(),
        status: "online".into(),
        region: "us".into(),
        desktop: true,
        ..Default::default()
    };
    let select = |pod: &_, target, light| {
        batch_selection(
            r#"s1.current.catalog:[{"id":"koru","label":"Koru"}]"#,
            std::slice::from_ref(pod),
            target,
            light,
            MoveModes::Both,
            None,
        )
    };
    assert_eq!(select(&pod, id, false), Ok("s1.current".into()));
    assert!(select(&pod, Uuid::new_v4(), false).is_err());
    pod.desktop = false;
    assert!(select(&pod, id, false).is_err());
    assert_eq!(select(&pod, id, true), Ok("s1.current.light".into()));
    pod.status = "full".into();
    assert!(select(&pod, id, true).is_err());
}

#[test]
fn pod_choice_binds_the_visible_identity_without_granting_tools() {
    use koru_ui::confirm::Outcome;
    use winit::keyboard::{Key, NamedKey};
    let item = |n: u128| koru_agent_wire::BotPod {
        bots: Vec::new(),
        id: Uuid::from_u128(n).to_string(),
        name: format!("Test {n}"),
        status: "online".into(),
        region: "us".into(),
        desktop: n != 2,
        ..Default::default()
    };
    let offer = r#"s1.test.catalog:[{"id":"koru","label":"Koru"}]"#;
    let modes = MoveModes::Both;
    let dialog = || review_move("Dos", offer, modes, Some(("Offline", "owner@example.com")));
    assert!(destinations(dialog(), vec![], modes, None).is_err());
    assert!(destinations(dialog(), vec![item(2), item(2)], modes, None).is_err());
    let (single, ids) = destinations(dialog(), vec![item(1)], modes, None).unwrap();
    let offline = |n| koru_agent_wire::BotPod {
        status: "offline".into(),
        desktop: false,
        ..item(n)
    };
    let (held, _) = destinations(dialog(), vec![offline(1)], modes, None).unwrap();
    assert!(held.description().contains("Offline"));
    assert!(!held.confirm_enabled() && held.review_destination().is_none());
    let mut page: Vec<_> = (1..=6).map(offline).collect();
    page.push(item(7));
    let (mut paged, page_ids) = destinations(dialog(), page, modes, None).unwrap();
    assert!(paged.activate_option(3));
    assert!(!paged.activate_option(0) && !paged.confirm_enabled());
    assert!(paged.activate_option(6));
    assert_eq!(paged.picker_page(), Some(1));
    assert!(paged.activate_option(1) && paged.confirm_enabled());
    assert_eq!(
        page_ids[paged.review_destination().unwrap()],
        Uuid::from_u128(7)
    );
    let desktop = MoveModes::Desktop;
    let desktop_dialog = || {
        review_move(
            "Dos",
            offer,
            desktop,
            Some(("Offline", "owner@example.com")),
        )
    };
    let (mut full, _) = destinations(desktop_dialog(), vec![item(2)], desktop, None).unwrap();
    assert!(full.description().contains("Desktop full"));
    assert!(!full.confirm_enabled() && full.review_destination().is_none());
    assert!(!full.activate_option(0));
    let (mut mixed, _) =
        destinations(desktop_dialog(), vec![item(2), item(3)], desktop, None).unwrap();
    assert!(mixed.activate_option(2));
    assert!(!mixed.option_enabled(0) && !mixed.activate_option(0));
    mixed.key(&Key::Named(NamedKey::Enter));
    assert_eq!(mixed.review_destination(), None);
    assert!(mixed.activate_option(1) && mixed.confirm_enabled());
    assert_eq!(mixed.review_destination(), Some(1));
    assert!(single.confirm_enabled());
    assert_eq!(
        ids[single.review_destination().unwrap()],
        Uuid::from_u128(1)
    );
    assert!(single.description().contains("Test 1"));
    let (mut d, ids) = destinations(dialog(), (1..=9).map(item).collect(), modes, None).unwrap();
    let mut engine = koru_draw::text::TextEngine::new();
    let viewport = (1120., 704.);
    let press = |d: &mut koru_ui::Confirm, engine: &mut koru_draw::text::TextEngine, i: usize| {
        let rect = d.option_controls(engine, viewport)[i].2;
        assert_eq!(
            d.mouse_down(engine, viewport, rect.x + 6., rect.y + 6.),
            Outcome::Keep
        );
    };
    assert!(!d.confirm_enabled());
    let confirm = d.answers(&mut engine, viewport).pop().unwrap().2;
    assert_eq!(
        d.mouse_down(&mut engine, viewport, confirm.x + 5., confirm.y + 5.),
        Outcome::Keep
    );
    press(&mut d, &mut engine, 3);
    assert_eq!(d.picker_page(), Some(0));
    let mut scene = vello::Scene::new();
    d.draw(
        &mut scene,
        vello::kurbo::Affine::IDENTITY,
        &mut engine,
        viewport,
    );
    assert_eq!(d.key(&Key::Named(NamedKey::Escape)), Outcome::Keep);
    assert_eq!(d.review_destination(), None);
    d.key(&Key::Named(NamedKey::Enter));
    d.key(&Key::Named(NamedKey::ArrowDown));
    d.key(&Key::Named(NamedKey::Enter));
    assert!(d.confirm_enabled());
    assert_eq!(ids[d.review_destination().unwrap()], Uuid::from_u128(2));
    assert!(!d.activate_option(1));
    assert_eq!(modes.choose(offer, &d, false).unwrap(), "s1.test.light");
    press(&mut d, &mut engine, 3);
    press(&mut d, &mut engine, 6);
    assert_eq!(d.picker_page(), Some(1));
    press(&mut d, &mut engine, 2);
    assert_eq!(ids[d.review_destination().unwrap()], Uuid::from_u128(8));
    assert!(d.activate_option(1));
    assert_eq!(modes.choose(offer, &d, false).unwrap(), "s1.test");
    assert!(d.description().contains("owner@example.com"));
    assert!(d.description().contains("Test 8"));
    assert_eq!(
        d.mouse_down(&mut engine, viewport, confirm.x + 5., confirm.y + 5.),
        Outcome::Confirm
    );
}

#[test]
fn signed_out_move_offers_each_browser_method_without_leaving_the_bot() {
    use crate::mainview::{MenuAction, trash::ConfirmSubject};
    use koru_agent_wire::AccountCommand;
    for index in 0..3 {
        let (mut view, _) = crate::mainview::harness::on_document();
        let bot = BotId::mint();
        view.account_state.stage = koru_agent_wire::AccountStage::SignedOut;
        let before = view.tabs().active_tab().id;
        assert!(view.choose_bot_roster_action(Some(bot), MenuAction::RouteGrokChat));
        let (dialog, ConfirmSubject::SignInForCloudMove) = view.confirm.as_mut().unwrap() else {
            panic!()
        };
        let controls = dialog.option_controls(&mut view.engine, view.viewport);
        assert_eq!(controls.len(), 3);
        assert_eq!(controls[0].2.y, controls[1].2.y);
        assert_eq!(controls[2].2.y, controls[0].2.y);
        assert_eq!(
            controls.iter().map(|c| c.0).collect::<Vec<_>>(),
            ["Google", "Apple", "Email"]
        );
        assert!(dialog.activate_option(index));
        assert!(view.settle_confirm_outcome(koru_ui::confirm::Outcome::Keep));
        assert!(view.pane_requests.iter().any(|req| matches!(
            (index, req),
            (
                0,
                koru_workspace_host::PaneRequest::AccountTracked {
                    command: AccountCommand::StartGoogle { .. },
                    ..
                }
            ) | (
                1,
                koru_workspace_host::PaneRequest::AccountTracked {
                    command: AccountCommand::StartApple { .. },
                    ..
                }
            ) | (
                2,
                koru_workspace_host::PaneRequest::AccountTracked {
                    command: AccountCommand::StartEmailBrowser { .. },
                    ..
                }
            )
        )));
        assert_eq!(view.tabs().active_tab().id, before);
        assert!(view.bot_roster_action.is_none());
        assert!(view.cloud_check.is_none() && view.cloud_watch.moves.is_empty());
    }
}

#[test]
fn cloud_review_keeps_identity_and_mode_out_of_the_tool_grant() {
    let offer = r#"s1.test.catalog:[{"id":"koru","label":"Koru"},{"id":"","label":"Unavailable"}]"#;
    let modes = MoveModes::Both;
    let mut dialog = review_move(
        "Claudio",
        offer,
        modes,
        Some(("Offline", "owner@example.com")),
    );
    let mut engine = koru_draw::text::TextEngine::new();
    let viewport = (1120., 704.);
    assert!(dialog.description().contains("Offline"));
    assert!(dialog.description().contains("owner@example.com"));
    assert!(dialog.description().contains("Destination Pod"));
    assert_eq!(dialog.default_action(), None);
    let controls = dialog.option_controls(&mut engine, viewport);
    assert_eq!(controls.len(), 3);
    assert_eq!(controls[1].1, Some(true));
    let light = controls[0].2;
    assert_eq!(modes.choose(offer, &dialog, false).unwrap(), "s1.test");
    dialog.mouse_down(&mut engine, viewport, light.x + 5., light.y + 5.);
    assert_eq!(
        modes.choose(offer, &dialog, false).unwrap(),
        "s1.test.light"
    );
    assert!(!dialog.activate_option(3));
    assert!(dialog.activate_option(2));
    assert!(dialog.activate_option(3));
    assert!(!dialog.activate_option(6));
    assert!(dialog.activate_option(2));
    assert_eq!(
        modes.choose(offer, &dialog, false).unwrap(),
        "s1.test.light.tools-koru"
    );
    assert!(dialog.activate_option(1));
    assert_eq!(
        modes.choose(offer, &dialog, false).unwrap(),
        "s1.test.tools-koru"
    );
    let light = review_move(
        "Claudio",
        offer,
        MoveModes::Light,
        Some(("Offline", "owner@example.com")),
    );
    assert_eq!(
        MoveModes::Light.choose(offer, &light, false).unwrap(),
        "s1.test.light"
    );
}

#[test]
fn cloud_review_tools_fit_above_the_commit_button() {
    let entries = (0..9)
        .map(|i| format!(r#"{{"id":"x{i:032x}","label":"Tool {i}"}}"#))
        .collect::<Vec<_>>()
        .join(",");
    let mut dialog = review_move(
        "Claudio",
        &format!("s1.test.catalog:[{entries}]"),
        MoveModes::Both,
        Some(("Offline", "owner@example.com")),
    );
    let mut engine = koru_draw::text::TextEngine::new();
    assert!(dialog.activate_option(2));
    let viewport = (1120., 704.);
    let controls = dialog.option_controls(&mut engine, viewport);
    let last = controls.last().unwrap().2;
    let button = dialog.answers(&mut engine, viewport)[0].2;
    let mut scene = vello::Scene::new();
    dialog.draw(
        &mut scene,
        vello::kurbo::Affine::IDENTITY,
        &mut engine,
        viewport,
    );
    assert!(last.y + last.h + 60. <= button.y, "{last:?} {button:?}");
    assert!(dialog.activate_option(6));
    assert_eq!(dialog.option_page(), 1);
    assert!(dialog.activate_option(7));
    assert_eq!(dialog.selected_options().collect::<Vec<_>>(), [3]);
}

#[test]
fn cloud_review_never_shows_another_sync_accounts_email() {
    let (mut view, _) = crate::mainview::harness::on_document();
    view.account_state.stage = koru_agent_wire::AccountStage::SignedIn;
    view.account_state.active_account_id = Some("account".into());
    view.account_state.active_scope = 7;
    view.note_move_identity(9, "other@example.com");
    assert_eq!(view.sync_email(), None);
    view.note_move_identity(7, "owner@example.com");
    assert_eq!(view.sync_email(), Some("owner@example.com"));
    view.account_state.active_account_id = Some("unrelated".into());
    assert_eq!(view.sync_email(), None);
}

#[test]
fn cloud_move_cannot_cross_accounts_between_confirmation_and_launch() {
    let (mut view, _) = crate::mainview::harness::on_document();
    view.cloud_watch.billing = None; // Exercise the hosted placement guard.
    let (bot, _, _) = fixture();
    let selector = format!(
        "s1.{}.{}{}.grok.64656661756c74.{}.0.0",
        bot.main_chat.as_uuid().simple(),
        request(&bot).unwrap().split('.').nth(1).unwrap(),
        Uuid::new_v4().simple(),
        "f".repeat(64)
    );
    view.account_state.stage = koru_agent_wire::AccountStage::SignedIn;
    view.account_state.active_account_id = Some("first".into());
    assert!(
        view.authorize_cloud_move(bot.id.as_uuid(), crate::mainview::MenuAction::RouteGrokChat)
    );
    view.account_state.active_account_id = Some("second".into());
    view.start_check(Ok(selector), Some((1, Box::new(bot))), false, None);
    assert!(view.cloud_check.is_none() && view.cloud_watch.moves.is_empty());
}

#[test]
fn shared_cloud_signin_rechecks_the_approved_bot_after_switching_tabs() {
    use crate::mainview::cloud_setup::{Progress, SharedMove, Stage};
    let (mut view, _workspace) = crate::mainview::harness::on_document();
    view.cloud_watch.billing = None; // Resume a hosted sign-in fixture.
    let (mut bot, _, _) = fixture();
    let (_, profile, _, Some(workspace)) = view.pane_context.as_ref().unwrap() else {
        panic!()
    };
    bot.home_workspace = WorkspaceId::from_uuid(workspace.as_uuid());
    let profile = profile.as_uuid();
    let id = bot.id.as_uuid();
    view.account_state.stage = koru_agent_wire::AccountStage::SignedIn;
    view.account_state.active_account_id = Some("original".into());
    assert!(view.authorize_cloud_move(id, crate::mainview::MenuAction::RouteGrokChat));
    assert!(view.open_bot_tab(bot.clone().into()));
    let tab = view.tabs().active_tab().id;
    let original = view.asking_bot_tab_mut(tab, bot.id).unwrap();
    original.know_bot_for_test(bot.clone());
    original.hidden();
    let other = crate::bots::tests::bot(BotId::mint(), bot.home_workspace, "Second", false);
    assert!(view.open_bot_tab(other.into()));
    let second = view.tabs().active_tab().id;
    assert_ne!(tab, second);
    let selector = format!(
        "s1.{}.{}{}.grok.64656661756c74.{}.0.0",
        bot.main_chat.as_uuid().simple(),
        request(&bot).unwrap().split('.').nth(1).unwrap(),
        profile.simple(),
        "f".repeat(64)
    );
    let (tx, receiver) = mpsc::channel();
    view.cloud_watch.moves.insert(
        id,
        SharedMove {
            approved: Box::new(bot),
            receiver,
            stage: Stage::SigningIn,
            signin: None,
            tab,
            selector: selector.clone(),
        },
    );
    tx.send(Progress::Stage(Stage::SignedIn)).unwrap();
    assert!(view.maintain_cloud_check());
    let Some(Check::Grok(pending)) = &mut view.cloud_check else {
        panic!("expected revalidation")
    };
    let (send, result) = mpsc::sync_channel(1);
    pending.result = result;
    send.send(Ok((selector.replacen("s1.", "m1.", 1), Vec::new())))
        .unwrap();
    assert!(view.finish_grok_move());
    assert_eq!(view.cloud_watch.moves[&id].selector, selector);
    assert_eq!(view.tabs().active_tab().id, second);
}

#[test]
fn cancel_or_missing_tab_cannot_launch_the_reply_test() {
    let mut view = MainView::new();
    for yes in [false, true] {
        view.confirm = Some((
            koru_ui::Confirm::asking("Test?", "One prompt", "Send once", "Cancel"),
            crate::mainview::trash::ConfirmSubject::SendGrokTest {
                destinations: Vec::new(),
                tab: u64::MAX,
                bot: BotId::mint(),
                profile: Uuid::new_v4(),
                selection: "stale".into(),
                modes: MoveModes::Desktop,
            },
        ));
        assert!(view.settle_confirm(yes));
        assert!(view.confirm.is_none() && view.cloud_check.is_none());
        assert!(!view.settle_confirm(true));
    }
}

fn fixture() -> (Bot, Uuid, thread::Snapshot) {
    let mut bot = crate::bots::tests::bot(BotId::mint(), WorkspaceId::new(), "secret-name", false);
    bot.config.model.provider = AiProviderId::parse("agent-grok").unwrap();
    let profile = ProfileId::new();
    let mut current_model = bot.config.model.clone();
    current_model.requested_model = "default".into();
    let conversation = BotConversation {
        activity: None,
        label: BotChatLabel {
            bot_id: bot.id,
            bot_name: bot.config.name.clone(),
            purpose: BotChatPurpose::Main,
        },
        chat: Chat {
            id: bot.main_chat,
            title: "private title".into(),
            private: true,
            current_model,
            branched_from: None,
            agent_working_folder: Some("private path".into()),
            agent_mode: None,
            agent_fast: None,
            pinned_at: None,
            profile_id: Some(profile),
            bot: None,
            created_at: Timestamp::from_millis(1),
            updated_at: Timestamp::from_millis(2),
        },
    };
    (
        bot,
        profile.as_uuid(),
        thread::Snapshot {
            send_workspace: None,
            room: None,
            conversation,
            revision: 1,
            settings_revision: 2,
            paused: false,
            team_paused: false,
            waiting_messages: 0,
            head_sequence: 2,
            turns: vec![],
            joined: true,
            participants: vec![],
            origin: None,
            context_usage: None,
        },
    )
}

#[test]
fn move_never_adds_an_integration_without_consent_or_silently_drops_one() {
    let offered = r#"m1.test.catalog:[{"id":"koru","label":"Cloud"},{"id":"xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","label":"Desktop"},{"id":"","label":"Unavailable"}]"#;
    let mut dialog = move_dialog("Bot", offered, MoveModes::Desktop);
    assert!(dialog.body().contains("Cloud Desktop"));
    assert!(
        move_dialog("Bot", offered, MoveModes::LocalVm)
            .body()
            .contains("on this PC using WSL")
    );
    assert_eq!(select_tools(offered, &dialog), "m1.test");
    assert!(matches_consent("m1.test", offered));
    dialog.activate_option(0);
    assert_eq!(
        select_tools(offered, &dialog),
        "m1.test.tools-koru-xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
    );
    assert!(!dialog.activate_option(4));
    dialog.activate_option(2);
    let subset = select_tools(offered, &dialog);
    assert_eq!(subset, "m1.test.tools-xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
    assert!(matches_consent(&subset, offered));
    assert!(!matches_consent(&subset, &offered.replace("xaaa", "xbbc")));
    assert!(!matches_consent(
        &subset,
        &offered.replace("m1.test", "m1.other")
    ));
    assert!(!matches_consent("m1.test.tools-", offered));
    assert!(!matches_consent(
        &subset,
        &offered.replace("koru", "invalid-arg")
    ));
    dialog.activate_option(1);
    assert_eq!(select_tools(offered, &dialog), "m1.test");
    assert!(
        !move_dialog("Bot", "m1.test", MoveModes::Desktop)
            .body()
            .contains("Treg")
    );
}

#[test]
fn agent37_keeps_the_selection_through_revalidation_and_sign_in() {
    let original = r#"m1.test.catalog:[{"id":"koru","label":"Cloud"}]"#;
    let hosted = original.replacen("m1.", "a1.", 1);
    let shared = original.replacen("m1.", "s1.", 1);
    let modes = MoveModes::for_route(&shared, false, true, false);
    assert_eq!(modes, MoveModes::Both);
    let mut shared_dialog = move_dialog("Tres", &shared, modes);
    assert!(!shared_dialog.body().contains("Agent37") && !shared_dialog.body().contains("WSL"));
    let mut engine = koru_draw::text::TextEngine::new();
    let buttons = |d: &koru_ui::Confirm, e: &mut koru_draw::text::TextEngine| {
        d.answers(e, (1000., 800.))
            .into_iter()
            .map(|(_, label, _)| label)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        buttons(&shared_dialog, &mut engine),
        ["Cancel", "Cloud Light", "Cloud Desktop"]
    );
    assert_eq!(shared_dialog.default_action(), None);
    shared_dialog.activate_option(0);
    let shared_move = modes.choose(&shared, &shared_dialog, false).unwrap();
    assert_eq!(shared_move, "s1.test.tools-koru");
    let light = modes.choose(&shared, &shared_dialog, true).unwrap();
    assert_eq!(light, "s1.test.light.tools-koru");
    assert!(matches_consent(&light, original));
    assert!(!matches_consent(&light, "m1.test"));
    assert!(!matches_consent("a1.test.light.tools-koru", original));
    assert!(matches_consent(&shared_move, original));
    assert!(!matches_consent(&shared_move, &hosted));
    let full = MoveModes::for_route(&shared, false, true, true);
    let mut light_only = move_dialog("Tres", &shared, full);
    light_only.activate_option(0);
    assert_eq!(buttons(&light_only, &mut engine), ["Cancel", "Cloud Light"]);
    assert_eq!(full.choose(&shared, &light_only, false), Some(light));
    assert_eq!(full.choose(&shared, &light_only, true), None);
    let mut dialog = move_dialog("Tres", &hosted, MoveModes::Desktop);
    assert_eq!(buttons(&dialog, &mut engine), ["Cancel", "Cloud Desktop"]);
    assert!(dialog.default_action().is_none());
    dialog.activate_option(0);
    let chosen = select_tools(&hosted, &dialog);
    assert_eq!(chosen, "a1.test.tools-koru");
    assert_eq!(select_tools(original, &dialog), "m1.test.tools-koru");
    assert!(matches_consent(&chosen, original));
    assert!(!matches_consent(&chosen, "m1.test"));
    assert!(!matches_consent(
        &chosen,
        &original.replace("test", "changed")
    ));
    assert_eq!(dialog.title(), "Move Tres to the cloud?");
    assert_eq!(
        MoveModes::for_route(original, false, true, false),
        MoveModes::LocalVm
    );
}

#[test]
fn move_binds_the_main_chats_actual_provider() {
    let (mut bot, profile, mut snapshot) = fixture();
    for provider in ["agent-claude", "agent-codex", "agent-grok"] {
        bot.config.model.provider = AiProviderId::parse(provider).unwrap();
        assert!(selector(&bot, profile, &snapshot, 0).is_err());
        snapshot.conversation.chat.current_model.provider = bot.config.model.provider.clone();
        let request = route_request(&bot, &selector(&bot, profile, &snapshot, 0).unwrap()).unwrap();
        assert_eq!(request.split('.').nth(3), provider.strip_prefix("agent-"));
    }
}

#[test]
fn prepare_uses_the_effective_main_model_and_sends_no_free_text() {
    let (bot, profile, mut s) = fixture();
    let before = selector(&bot, profile, &s, 0).unwrap();
    assert!(
        before.starts_with("g1.")
            && before.contains(".grok.64656661756c74.")
            && before.ends_with(".2.0")
    );
    assert!(
        !before.contains("private") && !before.contains("secret") && !before.contains("fixture")
    );
    s.settings_revision += 1;
    assert_ne!(before, selector(&bot, profile, &s, 0).unwrap());
    s.conversation.chat.current_model.requested_model = "grok-4.7".into();
    assert!(
        selector(&bot, profile, &s, 1)
            .unwrap()
            .contains(".grok.67726f6b2d342e37.")
    );
}

#[test]
fn route_binds_the_main_chat_and_requires_shared_hosting_for_routines() {
    let (bot, profile, s) = fixture();
    let scoped = selector(&bot, profile, &s, 0).unwrap();
    let route = route_request(&bot, &scoped).unwrap();
    assert!(route.starts_with(&format!("m1.{}.", bot.main_chat.as_uuid().simple())));
    assert!(route.ends_with(".2.0") && !route.contains("secret"));
    let shared = route_request(&bot, &selector(&bot, profile, &s, 1).unwrap()).unwrap();
    assert!(shared.starts_with("s1.") && shared.ends_with(".2.0"));
    assert!(matches_consent(&format!("{shared}.light"), &shared));
    assert!(!matches_consent(&shared.replacen("s1.", "m1.", 1), &shared));
    assert!(!matches_consent(&shared, &route));
}

#[test]
fn refuse_unrelated_or_busy_conversations() {
    let (bot, profile, mut s) = fixture();
    assert!(selector(&bot, Uuid::new_v4(), &s, 0).is_err());
    assert!(selector(&bot, profile, &s, 17).is_err());
    s.waiting_messages = 1;
    assert!(selector(&bot, profile, &s, 0).is_err());
    s.waiting_messages = 0;
    s.conversation.label.bot_id = BotId::mint();
    assert!(selector(&bot, profile, &s, 0).is_err());
    s.conversation.label.bot_id = bot.id;
    s.conversation.chat.current_model.provider = AiProviderId::parse("agent-codex").unwrap();
    assert!(selector(&bot, profile, &s, 0).is_err());
}

#[test]
fn destinations_show_real_capacity_disable_desktop_when_full_and_offer_add_pod() {
    use koru_ui::confirm::Outcome;
    let offer = r#"s1.test.catalog:[{"id":"koru","label":"Koru"}]"#;
    let modes = MoveModes::Both;
    let dialog = || review_move("Claudio", offer, modes, Some(("Work", "owner@example.com")));
    let mut engine = koru_draw::text::TextEngine::new();
    let viewport = (1120., 704.);

    // 1. Extended capacity pod with Desktop slots full keeps Light selectable and disables Desktop.
    let desktop_full_pod = koru_agent_wire::BotPod {
        id: Uuid::from_u128(1).to_string(),
        name: "Pod A".into(),
        status: "online".into(),
        region: "us".into(),
        desktop: true,
        bots: Vec::new(),
        hosted_count: Some(5),
        hosted_limit: Some(30),
        active_limit: Some(3),
        active_now: Some(1),
        queued_now: Some(0),
        desktop_count: Some(1),
        desktop_limit: Some(1),
        disk_gb: Some(20),
        disk_free_mb: Some(3584),
        ..Default::default()
    };
    let (mut d, _) = destinations(dialog(), vec![desktop_full_pod], modes, None).unwrap();
    let desc = d.description();
    assert!(desc.contains("5 of 30 bots"), "desc={desc}");
    assert!(desc.contains("3 active at once"), "desc={desc}");
    assert!(desc.contains("3.5 GB free"), "desc={desc}");
    assert!(
        desc.contains("Pod A’s browser slots are full"),
        "desc={desc}"
    );
    assert!(d.confirm_enabled());
    assert_eq!(d.review_choice(), Some(0)); // Light selected
    assert!(d.option_enabled(0));
    assert!(!d.option_enabled(1)); // Desktop disabled
    assert!(!d.activate_option(1));
    assert_eq!(modes.choose(offer, &d, false).unwrap(), "s1.test.light");

    // Disabled Desktop card exposes an inline "Upgrade Pod" action that returns Outcome::Alternative.
    let upgrade_rect = d
        .disabled_choice_action_rect(&mut engine, viewport)
        .expect("Upgrade Pod action on disabled Desktop card");
    let (ux, uy) = upgrade_rect.centre();
    assert_eq!(
        d.mouse_down(&mut engine, viewport, ux, uy),
        Outcome::Alternative
    );

    // Clicking the dropdown opens "+ Add another Pod" which returns Outcome::Alternative.
    let controls = d.option_controls(&mut engine, viewport);
    let picker_rect = controls.last().unwrap().2;
    assert_eq!(
        d.mouse_down(
            &mut engine,
            viewport,
            picker_rect.x + 8.,
            picker_rect.y + 8.
        ),
        Outcome::Keep
    );
    let rows = d.option_controls(&mut engine, viewport);
    assert_eq!(rows.last().unwrap().0, "+ Add another Pod");
    let add_rect = rows.last().unwrap().2;
    assert_eq!(
        d.mouse_down(&mut engine, viewport, add_rect.x + 8., add_rect.y + 8.),
        Outcome::Alternative
    );

    // 2. When all Pods are full (hosted_count >= hosted_limit), confirm is disabled and "+ Add Pod" alternative is shown.
    let full_pod = koru_agent_wire::BotPod {
        id: Uuid::from_u128(2).to_string(),
        name: "Pod Full".into(),
        status: "online".into(),
        region: "eu".into(),
        desktop: true,
        bots: Vec::new(),
        hosted_count: Some(30),
        hosted_limit: Some(30),
        active_limit: Some(3),
        active_now: Some(2),
        queued_now: Some(0),
        desktop_count: Some(1),
        desktop_limit: Some(1),
        disk_gb: Some(20),
        disk_free_mb: Some(1200),
        ..Default::default()
    };
    let (d_full, _) = destinations(dialog(), vec![full_pod], modes, None).unwrap();
    assert!(!d_full.confirm_enabled());
    assert!(
        d_full
            .description()
            .contains("Not enough capacity on Pod Full")
    );
    assert!(d_full.description().contains("30 of 30 bots"));
    assert!(
        d_full
            .answers(&mut engine, viewport)
            .iter()
            .any(|(o, label, _)| *o == Outcome::Alternative && label == "+ Add Pod")
    );

    // 3. When a Pod is blocked by low disk (< 512 MiB) despite open bot slots, show low-disk copy instead of bot-count full copy.
    let low_disk_pod = koru_agent_wire::BotPod {
        id: Uuid::from_u128(3).to_string(),
        name: "Pod Disk".into(),
        status: "online".into(),
        region: "us".into(),
        desktop: true,
        bots: Vec::new(),
        hosted_count: Some(5),
        hosted_limit: Some(30),
        active_limit: Some(3),
        active_now: Some(0),
        queued_now: Some(0),
        desktop_count: Some(0),
        desktop_limit: Some(1),
        disk_gb: Some(20),
        disk_free_mb: Some(307),
        ..Default::default()
    };
    let (d_disk, _) = destinations(dialog(), vec![low_disk_pod], modes, None).unwrap();
    let disk_desc = d_disk.description();
    assert!(!d_disk.confirm_enabled());
    assert!(
        disk_desc.contains("Low disk space on Pod Disk"),
        "disk_desc={disk_desc}"
    );
    assert!(
        disk_desc.contains("Pod Disk only has 0.2 GB free"),
        "disk_desc={disk_desc}"
    );
    assert!(!disk_desc.contains("is hosting 5 of 30 bots"));
}

#[test]
fn upgrade_pod_inline_action_closes_confirm_and_opens_pod_plans_website() {
    use koru_ui::confirm::Outcome;
    use koru_workspace_host::{PaneRequest, View};

    let (mut view, _) = crate::mainview::harness::on_document();
    view.account_state.stage = koru_agent_wire::AccountStage::SignedIn;
    view.account_state.active_scope = 7;
    view.account_state.active_account_id = Some(Uuid::new_v4().to_string());
    while view.take_pane_request().is_some() {}

    let (bot, profile, _) = fixture();
    let modes = MoveModes::Both;
    let offer = "s1.test";
    let dialog = review_move(
        "Codex",
        offer,
        modes,
        Some(("Personal", "owner@example.com")),
    );
    let desktop_full_pod = koru_agent_wire::BotPod {
        id: Uuid::from_u128(1).to_string(),
        name: "Koru Pod".into(),
        status: "online".into(),
        region: "us".into(),
        desktop: false,
        bots: Vec::new(),
        hosted_count: Some(0),
        hosted_limit: Some(12),
        active_limit: Some(2),
        active_now: Some(0),
        queued_now: Some(0),
        desktop_count: Some(0),
        desktop_limit: Some(0),
        disk_gb: Some(4),
        disk_free_mb: Some(3600),
        ..Default::default()
    };
    let (dialog, ids) = destinations(dialog, vec![desktop_full_pod], modes, None).unwrap();
    let viewport = (1280.0, 800.0);
    let upgrade_rect = dialog
        .disabled_choice_action_rect(&mut view.engine, viewport)
        .expect("Upgrade Pod action on disabled Desktop card");
    let (ux, uy) = upgrade_rect.centre();

    view.confirm = Some((
        dialog,
        crate::mainview::trash::ConfirmSubject::SendGrokTest {
            destinations: ids,
            tab: 1,
            bot: bot.id,
            profile,
            selection: offer.into(),
            modes,
        },
    ));

    let out = view
        .confirm
        .as_mut()
        .unwrap()
        .0
        .mouse_down(&mut view.engine, viewport, ux, uy);
    assert_eq!(out, Outcome::Alternative);
    assert!(view.settle_confirm_outcome(out));
    assert!(view.confirm.is_none());
    assert!(view.toast.is_none());

    let opened = std::iter::from_fn(|| view.take_pane_request()).find(|r| {
        matches!(
            r,
            PaneRequest::OpenWebsite(url) if url.contains("/en/dashboard/cloud-bots/start?back=")
        )
    });
    assert!(
        opened.is_some(),
        "expected Upgrade Pod to open /en/dashboard/cloud-bots/start?back= via OpenWebsite"
    );
}

/// Where the list of Pods opens in a review that offers both modes: after
/// the two modes and the tools.
const PODS: usize = 3;

/// The rows of the open list of Pods, as they are drawn.
fn pod_rows(dialog: &koru_ui::Confirm) -> Vec<String> {
    let mut engine = koru_draw::text::TextEngine::new();
    dialog
        .option_controls(&mut engine, (1120., 704.))
        .into_iter()
        .map(|(label, ..)| label.to_owned())
        .collect()
}

/// A Pod as the helper prints one the Agent listed, every protocol 58 value
/// included.
fn listed_pod(
    n: u128,
    name: &str,
    status: &str,
    verified: serde_json::Value,
) -> koru_agent_wire::BotPod {
    serde_json::from_value(serde_json::json!({
        "id": Uuid::from_u128(n).to_string(),
        "bots": [],
        "status": status,
        "name": name,
        "region": "eu",
        "desktop": true,
        "protocol_version": 4,
        "power_state": match status {
            "sleeping" => "sleeping",
            "waking" => "waking",
            _ => "running",
        },
        "can_admit_bot": status == "online",
        "verified_provider_capabilities": verified,
    }))
    .unwrap()
}

#[test]
fn an_unverified_dependent_move_is_refused_in_the_picker_before_anything_is_sent() {
    use serde_json::json;
    let offer = r#"s1.test.catalog:[{"id":"koru","label":"Koru"}]"#;
    let modes = MoveModes::Both;
    let dialog = || review_move("Dos", offer, modes, Some(("Home", "owner@example.com")));
    let chat_only = || listed_pod(1, "Studio", "online", json!({ "codex": ["direct_chat"] }));
    let everything = || {
        listed_pod(
            2,
            "Annex",
            "online",
            json!({ "codex": ["direct_chat", "room", "routine"] }),
        )
    };
    let with_routines = Depends {
        agent: "codex",
        routines: true,
        rooms: false,
    };

    // The only Pod has not verified Routines for this Bot's agent: the row
    // is there, says so, cannot be chosen, and the move cannot be confirmed.
    let (mut blocked, ids) =
        destinations(dialog(), vec![chat_only()], modes, Some(with_routines)).unwrap();
    assert_eq!(ids, vec![Uuid::from_u128(1)]);
    let said = blocked.description();
    assert!(said.contains("Studio · Not verified"), "{said}");
    assert!(
        said.contains("This Bot has Routines, and its agent isn’t verified to run them on Studio."),
        "{said}"
    );
    assert!(!blocked.confirm_enabled() && blocked.review_destination().is_none());
    assert!(blocked.activate_option(PODS));
    assert!(!blocked.option_enabled(0) && !blocked.activate_option(0));
    assert!(!blocked.confirm_enabled() && blocked.review_destination().is_none());

    // Beside a Pod that has verified them, only that one can be chosen.
    let (mut mixed, ids) = destinations(
        dialog(),
        vec![chat_only(), everything()],
        modes,
        Some(with_routines),
    )
    .unwrap();
    assert!(mixed.activate_option(PODS));
    let rows = pod_rows(&mixed);
    assert!(rows[0].starts_with("Studio · Not verified"), "{rows:?}");
    assert!(rows[1].starts_with("Annex"), "{rows:?}");
    assert!(!rows[1].contains("Not verified"), "{rows:?}");
    assert!(!mixed.option_enabled(0) && !mixed.activate_option(0));
    assert!(mixed.activate_option(1) && mixed.confirm_enabled());
    assert_eq!(ids[mixed.review_destination().unwrap()], Uuid::from_u128(2));
    // The reason stays beside the list whichever Pod is chosen.
    assert!(
        mixed
            .description()
            .contains("its agent isn’t verified to run them on Studio"),
        "{}",
        mixed.description()
    );

    // The same Pod takes a Bot that only chats, and says nothing of it.
    let chats = Depends {
        routines: false,
        ..with_routines
    };
    let (free, _) = destinations(dialog(), vec![chat_only()], modes, Some(chats)).unwrap();
    assert!(free.confirm_enabled());
    assert!(!free.description().contains("Not verified"));

    // A Bot in a Room, and a Bot whose agent the Pod says nothing about.
    let in_room = Depends {
        rooms: true,
        ..chats
    };
    let (room, _) = destinations(dialog(), vec![chat_only()], modes, Some(in_room)).unwrap();
    assert!(
        room.description()
            .contains("its agent isn’t verified for Rooms on Studio"),
        "{}",
        room.description()
    );
    let other = Depends {
        agent: "grok",
        ..chats
    };
    let (unknown, _) = destinations(dialog(), vec![everything()], modes, Some(other)).unwrap();
    assert!(!unknown.confirm_enabled());
    assert!(
        unknown
            .description()
            .contains("This Bot’s agent isn’t verified for chat on Annex."),
        "{}",
        unknown.description()
    );

    // Moving several Bots to a chosen Pod stops at the one that depends on
    // what the Pod has not verified, with a sentence of its own.
    let chosen = |depends| {
        batch_selection(
            "s1.current",
            &[chat_only(), everything()],
            Uuid::from_u128(1),
            true,
            modes,
            Some(depends),
        )
    };
    assert_eq!(
        chosen(with_routines),
        Err(
            "This Bot’s agent isn’t verified on that Pod right now, so the move didn’t start. Nothing was sent, and your Bot stayed on this device."
        )
    );
    assert_eq!(chosen(chats), Ok("s1.current.light".into()));
}

#[test]
fn a_pod_that_sleeps_or_is_waking_is_listed_and_cannot_be_chosen() {
    use serde_json::json;
    let offer = r#"s1.test.catalog:[{"id":"koru","label":"Koru"}]"#;
    let modes = MoveModes::Both;
    let dialog = || review_move("Dos", offer, modes, Some(("Home", "owner@example.com")));
    let all = json!({ "codex": ["direct_chat", "room", "routine"] });
    let pods = vec![
        listed_pod(1, "Asleep", "sleeping", all.clone()),
        listed_pod(2, "Rising", "waking", all.clone()),
        listed_pod(3, "Awake", "online", all),
    ];
    let depends = Depends {
        agent: "codex",
        routines: true,
        rooms: true,
    };
    let (mut d, ids) = destinations(dialog(), pods.clone(), modes, Some(depends)).unwrap();
    assert_eq!(ids.len(), 3);
    assert!(d.activate_option(PODS));
    let rows = pod_rows(&d);
    assert!(
        rows[0].starts_with("Asleep · Unavailable for now"),
        "{rows:?}"
    );
    assert!(
        rows[1].starts_with("Rising · Unavailable for now"),
        "{rows:?}"
    );
    assert!(rows[2].starts_with("Awake"), "{rows:?}");
    assert!(!d.option_enabled(0) && !d.activate_option(0));
    assert!(!d.option_enabled(1) && !d.activate_option(1));
    assert!(d.activate_option(2) && d.confirm_enabled());
    assert_eq!(ids[d.review_destination().unwrap()], Uuid::from_u128(3));

    // Alone they leave nothing to choose, and are neither "no Pods" nor a
    // failed lookup: the list is shown with its rows.
    let (resting, _) = destinations(dialog(), pods[..2].to_vec(), modes, Some(depends)).unwrap();
    assert!(!resting.confirm_enabled());
    assert_eq!(
        destinations(dialog(), Vec::new(), modes, Some(depends)).err(),
        Some(word(&words::NO_PODS))
    );
    // Several Bots are never sent to one either.
    assert!(
        batch_selection(
            "s1.current",
            &pods,
            Uuid::from_u128(1),
            true,
            modes,
            Some(depends)
        )
        .is_err()
    );
}

#[test]
fn a_muse_bot_is_offered_a_pod_that_verified_muse_and_never_one_that_reports_nothing() {
    use serde_json::json;
    // A Muse move offers no tools from this PC, so the list of Pods opens
    // right after the two modes.
    const LIST: usize = PODS - 1;
    let offer = "s1.test";
    let modes = MoveModes::Both;
    let dialog = || review_move("Musa", offer, modes, Some(("Home", "owner@example.com")));
    let muse = Depends {
        agent: "muse",
        routines: false,
        rooms: false,
    };
    let verified = || {
        listed_pod(
            1,
            "Studio",
            "online",
            json!({ "muse": ["direct_chat"], "claude": ["direct_chat", "room", "routine"] }),
        )
    };
    // A Pod from before Pods reported what they had verified: it says
    // nothing, of Muse or of any other agent.
    let silent = || {
        let mut pod = listed_pod(2, "Annex", "online", json!({}));
        pod.protocol_version = Some(3);
        pod
    };

    // A Pod that has verified Muse can be chosen, and nothing is said of it.
    let (offered, ids) = destinations(dialog(), vec![verified()], modes, Some(muse)).unwrap();
    assert_eq!(ids, vec![Uuid::from_u128(1)]);
    assert!(offered.confirm_enabled());
    assert!(
        !offered.description().contains("Not verified"),
        "{}",
        offered.description()
    );

    // The Pod that reports nothing is listed, says why, and cannot be
    // chosen, so the move cannot be confirmed: the conversation and the
    // Routines are read for sending only after that answer.
    let (mut blocked, ids) = destinations(dialog(), vec![silent()], modes, Some(muse)).unwrap();
    assert_eq!(ids, vec![Uuid::from_u128(2)]);
    let said = blocked.description();
    assert!(said.contains("Annex · Not verified"), "{said}");
    assert!(
        said.contains("This Bot’s agent isn’t verified for chat on Annex."),
        "{said}"
    );
    assert!(!blocked.confirm_enabled() && blocked.review_destination().is_none());
    assert!(blocked.activate_option(LIST));
    assert!(!blocked.option_enabled(0) && !blocked.activate_option(0));
    assert!(!blocked.confirm_enabled() && blocked.review_destination().is_none());

    // Side by side, only the Pod that verified Muse can be chosen.
    let (mut mixed, ids) =
        destinations(dialog(), vec![verified(), silent()], modes, Some(muse)).unwrap();
    assert!(mixed.activate_option(LIST));
    let rows = pod_rows(&mixed);
    assert!(rows[0].starts_with("Studio"), "{rows:?}");
    assert!(!rows[0].contains("Not verified"), "{rows:?}");
    assert!(rows[1].starts_with("Annex · Not verified"), "{rows:?}");
    assert!(!mixed.option_enabled(1) && !mixed.activate_option(1));
    assert!(mixed.activate_option(0) && mixed.confirm_enabled());
    assert_eq!(ids[mixed.review_destination().unwrap()], Uuid::from_u128(1));

    // A Muse Bot with Routines, or in a Room, needs those verified too.
    let with_routines = Depends {
        routines: true,
        ..muse
    };
    let (routines, _) =
        destinations(dialog(), vec![verified()], modes, Some(with_routines)).unwrap();
    assert!(!routines.confirm_enabled());
    assert!(
        routines
            .description()
            .contains("its agent isn’t verified to run them on Studio"),
        "{}",
        routines.description()
    );

    // The same silent Pod is still offered to a Bot whose agent it could
    // have been built with: for those it is asked when the session opens.
    for agent in ["grok", "claude", "codex", "antigravity", "opencode"] {
        let older = Depends { agent, ..muse };
        let (asked, _) = destinations(dialog(), vec![silent()], modes, Some(older)).unwrap();
        assert!(asked.confirm_enabled(), "{agent}");
        assert!(!asked.description().contains("Not verified"), "{agent}");
    }

    // Moving several Bots to a chosen Pod stops at the Muse Bot the Pod
    // has verified nothing for, and goes on to one it has.
    let chosen = |pod: u128| {
        batch_selection(
            "s1.current",
            &[verified(), silent()],
            Uuid::from_u128(pod),
            true,
            modes,
            Some(muse),
        )
    };
    assert_eq!(
        chosen(2),
        Err(
            "This Bot’s agent isn’t verified on that Pod right now, so the move didn’t start. Nothing was sent, and your Bot stayed on this device."
        )
    );
    assert_eq!(chosen(1), Ok("s1.current.light".into()));
}

#[test]
fn a_muse_move_names_muse_and_its_model_and_an_agent_that_cannot_move_names_nothing() {
    let (mut bot, profile, mut snapshot) = fixture();
    let muse = AiProviderId::parse("agent-muse").unwrap();
    bot.config.model.provider = muse.clone();
    snapshot.conversation.chat.current_model.provider = muse;

    // A Muse Bot moves with the model its chat has. "Default" is one, as
    // for Claude, Codex and Grok: a Bot made for the cloud is not sent to
    // its chat's model picker before it can move.
    let unnamed = selector(&bot, profile, &snapshot, 0).unwrap();
    assert!(unnamed.contains(".muse.64656661756c74."), "{unnamed}");
    // Antigravity still names one.
    let antigravity = AiProviderId::parse("agent-antigravity").unwrap();
    bot.config.model.provider = antigravity.clone();
    snapshot.conversation.chat.current_model.provider = antigravity;
    assert_eq!(
        selector(&bot, profile, &snapshot, 0).err(),
        Some(CHOOSE_MODEL)
    );
    let muse = AiProviderId::parse("agent-muse").unwrap();
    bot.config.model.provider = muse.clone();
    snapshot.conversation.chat.current_model.provider = muse;
    snapshot.conversation.chat.current_model.requested_model = "model-a".into();
    let scoped = selector(&bot, profile, &snapshot, 0).unwrap();
    assert!(scoped.contains(".muse.6d6f64656c2d61."), "{scoped}");
    let route = route_request(&bot, &scoped).unwrap();
    assert_eq!(route.split('.').nth(3), Some("muse"));
    // With Routines the same Bot asks for a Pod of the signed-in account.
    let shared = route_request(&bot, &selector(&bot, profile, &snapshot, 2).unwrap()).unwrap();
    assert!(shared.starts_with("s1.") && shared.split('.').nth(3) == Some("muse"));

    // An agent that still cannot move never gets as far as a selection.
    for provider in ["agent-kimi", "agent-devin", "agent-copilot", "agent-qwen"] {
        let id = AiProviderId::parse(provider).unwrap();
        bot.config.model.provider = id.clone();
        snapshot.conversation.chat.current_model.provider = id;
        assert_eq!(
            selector(&bot, profile, &snapshot, 0).err(),
            Some(CHANGED),
            "{provider}"
        );
    }
}
