// SPDX-License-Identifier: MPL-2.0
use super::super::{Check, MainView};
use super::*;

#[test]
fn device_connection_requires_one_active_deepseek_key() {
    use serde_json::json;
    let key = |provider: &str, active: bool, value: &str| json!({"integrationID":provider, "active":active, "value":{"type":"key", "key":value}});
    let selected = key("deepseek", true, "selected-fixture");
    let inactive = key("deepseek", false, "unused-fixture");
    let read = |rows: serde_json::Value| active_deepseek_key(&serde_json::to_vec(&rows).unwrap());
    assert_eq!(
        read(json!([inactive, selected])).as_deref(),
        Some("selected-fixture")
    );
    for rows in [
        json!([]),
        json!([inactive]),
        json!([selected, selected]),
        json!([selected, key("other", false, "unrelated-fixture")]),
        json!([key("deepseek", true, "short")]),
        json!([{"integrationID":"deepseek","active":true,"value":{"type":"oauth"}}]),
    ] {
        assert!(read(rows).is_none());
    }
}

#[test]
fn concurrent_cloud_moves_offer_independent_cards_and_cancel_only_the_selected_bot() {
    use crate::mainview::{MenuAction, cloud_setup::SharedMove};
    use uuid::Uuid;
    let mut view = MainView::new();
    let live = Uuid::new_v4();
    let a = Uuid::from_u128(1);
    let b = Uuid::from_u128(2);
    let third = Uuid::from_u128(3);
    view.cloud_watch.routes = crate::cloud_desktop::routes::Routes::shared_fixture(
        Uuid::new_v4(),
        &[live, Uuid::new_v4(), Uuid::new_v4()],
    );
    let mut launch = |id, name: &str| {
        let (send, receiver) = mpsc::channel();
        let (answers, input) = mpsc::channel();
        assert!(view.chat_move_enabled(id, MenuAction::RouteGrokChat));
        view.cloud_watch.timeline.bots.entry(id).or_default().begin(
            false,
            Some(Uuid::new_v4()),
            0,
            name,
        );
        view.cloud_watch.moves.insert(
            id,
            SharedMove {
                approved: Box::new(crate::bots::tests::bot(
                    koru_ai_core::bots::BotId::from_uuid(id),
                    koru_store_core::ids::WorkspaceId::new(),
                    name,
                    false,
                )),
                tab: 4,
                selector: String::new(),
                stage: Stage::Allocate,
                receiver,
                signin: None,
            },
        );
        assert!(!view.chat_move_enabled(id, MenuAction::RouteGrokChat));
        send.send(Progress::Stage(Stage::SigningIn)).unwrap();
        send.send(Progress::Challenge(SignIn {
            provider: "claude".into(),
            url: format!("https://claude.ai/oauth/authorize?bot={name}"),
            device: None,
            key_for: None,
            device_key_failed: false,
            answers,
            opened: false,
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(60),
        }))
        .unwrap();
        (send, input)
    };
    let (one, first) = launch(a, "One");
    let (two, second) = launch(b, "Two");
    assert!(!view.chat_move_enabled(third, MenuAction::RouteGrokChat));
    assert!(view.chat_move_enabled(live, MenuAction::ControlCloud));
    assert!(view.maintain_cloud_check());
    assert!(view.confirm.is_none());
    let gen_a = view.cloud_watch.timeline.bots[&a].ui.generation;
    let gen_b = view.cloud_watch.timeline.bots[&b].ui.generation;
    assert!(view.move_action(a, gen_a, koru_ai_ui::bot_move::Action::Cancel));
    assert!(!view.move_action(a, gen_a, koru_ai_ui::bot_move::Action::Browser));
    assert!(matches!(
        first.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    assert!(matches!(second.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert!(!view.maintain_cloud_check());
    assert!(view.cloud_watch.moves[&b].signin.is_some());
    one.send(Progress::Stage(Stage::Cancelled)).unwrap();
    assert!(view.maintain_cloud_check());
    assert!(view.chat_move_enabled(third, MenuAction::RouteGrokChat));
    assert!(view.confirm.is_none());
    assert_eq!(view.cloud_watch.timeline.bots[&b].ui.generation, gen_b);
    two.send(Progress::Stage(Stage::ChatReady)).unwrap();
    assert!(view.maintain_cloud_check());
    assert!(view.confirm.is_none() && view.cloud_watch.moves.is_empty());
    assert!(view.chat_connected(live) && view.chat_connected(b) && !view.chat_connected(a));
}

#[test]
fn challenge_opens_only_on_click_and_cancel_never_marks_the_bot_connected() {
    let mut view = MainView::new();
    let bot = uuid::Uuid::new_v4();
    let (send, receiver) = mpsc::channel();
    let (answers, input) = mpsc::channel();
    view.cloud_watch
        .timeline
        .bots
        .entry(bot)
        .or_default()
        .begin(false, Some(uuid::Uuid::new_v4()), 0, "Grok");
    view.cloud_check = Some(Check::Startup {
        receiver,
        bot: Some(bot),
        signin: None,
        resume: None,
    });
    let url = "https://cursor.com/api/auth/login?state=fixture";
    koru_editor::browser::clear_last_launch();
    send.send(Progress::Challenge(SignIn {
        provider: "grok".into(),
        url: url.into(),
        device: None,
        key_for: None,
        device_key_failed: false,
        answers,
        opened: false,
        deadline: std::time::Instant::now() + std::time::Duration::from_secs(60),
    }))
    .unwrap();
    assert!(view.maintain_cloud_check());
    assert_eq!(koru_editor::browser::last_launch(), None);
    let generation = view.cloud_watch.timeline.bots[&bot].ui.generation;
    assert!(view.move_action(bot, generation, koru_ai_ui::bot_move::Action::Browser));
    assert_eq!(
        koru_editor::browser::last_launch(),
        Some((url.into(), true))
    );
    koru_editor::browser::clear_last_launch();
    let generation = view.cloud_watch.timeline.bots[&bot].ui.generation;
    assert!(view.move_action(bot, generation, koru_ai_ui::bot_move::Action::Cancel));
    assert!(matches!(
        input.try_recv(),
        Err(mpsc::TryRecvError::Disconnected)
    ));
    send.send(Progress::Stage(Stage::Cancelled)).unwrap();
    assert!(view.maintain_cloud_check());
    assert!(view.confirm.is_none() && view.cloud_check.is_none());
    assert!(!view.chat_connected(bot));
}

#[test]
fn browser_challenges_are_bound_to_the_selected_provider() {
    let url = "https://cursor.com/api/auth/login?state=example";
    assert!(allowed("grok", url));
    assert!(!allowed("claude", url));
    assert!(allowed(
        "claude",
        "https://claude.ai/cai/oauth/authorize?state=test"
    ));
    assert!(allowed(
        "claude",
        "https://claude.ai/oauth/authorize?state=test"
    ));
    for bad in [
        "https://cursor.com.evil.test/api/auth/login?x",
        "https://cursor.com@evil.test/api/auth/login?x",
        "http://cursor.com/api/auth/login?x",
        "https://cursor.com:8123/api/auth/login?x",
        "https://cursor.com/api/auth/login?x\n",
    ] {
        assert!(!allowed("grok", bad));
    }
    assert!(device("XY12-ABCD"));
    assert!(!device("abcd-1234"));
    assert!(!valid_code("claude", "do not paste a password here"));
    assert!(valid_code("antigravity", "4/abcdefghijklmnopqr"));
    assert!(!valid_code("claude", "4/abcdefghijklmnopqr"));
}

#[test]
fn a_device_code_is_shown_only_beside_a_page_this_build_names() {
    assert_eq!(
        device_page("codex", None),
        Some("https://auth.openai.com/codex/device")
    );
    assert_eq!(
        device_page("codex", Some("anything")),
        device_page("codex", None)
    );
    assert_eq!(
        device_page("opencode", Some("openai")),
        device_page("codex", None)
    );
    assert_eq!(
        device_page("opencode", Some("opencode")),
        Some("https://opencode.ai/console/device")
    );
    // An integration with no page, and the agents that sign in by a link.
    assert_eq!(device_page("opencode", Some("deepseek")), None);
    assert_eq!(device_page("opencode", None), None);
    for by_link in ["grok", "claude", "antigravity"] {
        assert_eq!(device_page(by_link, None), None, "{by_link}");
    }
}

#[test]
fn a_line_from_a_pod_is_shown_only_as_what_this_build_allows_that_agent() {
    type Shown = Option<(String, Option<String>, Option<String>)>;
    let code = |page: &str, code: &str| -> Shown { Some((page.into(), Some(code.into()), None)) };
    assert_eq!(
        challenge("codex", None, "KORU_DEVICE XY12-ABCDE"),
        code("https://auth.openai.com/codex/device", "XY12-ABCDE")
    );
    assert_eq!(
        challenge("opencode", Some("opencode"), "KORU_DEVICE XY12-ABCD"),
        code("https://opencode.ai/console/device", "XY12-ABCD")
    );
    assert_eq!(
        challenge("opencode", Some("deepseek"), "KORU_KEY_REQUIRED"),
        Some((String::new(), None, Some("deepseek".into())))
    );
    let link = "https://cursor.com/api/auth/login?state=example";
    let opened: Shown = Some((link.into(), None, None));
    assert_eq!(
        challenge("grok", None, &format!("KORU_LINK {link}")),
        opened
    );
    assert_eq!(challenge("grok", None, link), opened);
    for (provider, integration, line) in [
        // No key is asked for an integration that signs in with a code, or
        // for any other agent.
        ("opencode", Some("openai"), "KORU_KEY_REQUIRED"),
        ("opencode", Some("opencode"), "KORU_KEY_REQUIRED"),
        ("opencode", None, "KORU_KEY_REQUIRED"),
        ("codex", None, "KORU_KEY_REQUIRED"),
        // A code for an agent or an integration with no page.
        ("opencode", Some("deepseek"), "KORU_DEVICE XY12-ABCD"),
        ("grok", None, "KORU_DEVICE XY12-ABCD"),
        ("claude", None, "KORU_DEVICE XY12-ABCD"),
        // A code that is not one, and a page sent in place of this build's.
        ("codex", None, "KORU_DEVICE xy12-abcd"),
        ("codex", None, "KORU_DEVICE XY12-ABCD extra"),
        (
            "codex",
            None,
            "KORU_LINK https://auth.openai.com/codex/device",
        ),
        // Another agent's link, and the lines that are nobody's.
        (
            "grok",
            None,
            "KORU_LINK https://claude.ai/oauth/authorize?state=test",
        ),
        ("grok", None, "KORU_SIGNED_IN"),
        ("grok", None, ""),
    ] {
        assert_eq!(
            challenge(provider, integration, line),
            None,
            "{provider} {line}"
        );
    }
}

/// Muse signs in on a Pod with a short code. `muse login`, run on a Pod's
/// image on 2027-01-01, printed the page with the code in its address and
/// the code alone on the next line but one. The app shows the code beside
/// that page, and builds the address itself from the code.
#[test]
fn muse_signs_in_with_a_code_at_the_page_this_build_names() {
    assert_eq!(
        device_page("muse", None),
        Some("https://auth.meta.com/oauth/device/")
    );
    assert_eq!(device_page("muse", Some("meta")), device_page("muse", None));
    assert_eq!(
        challenge("muse", None, "KORU_DEVICE ABCD-EFGH"),
        Some((
            "https://auth.meta.com/oauth/device/?code=ABCD-EFGH".into(),
            Some("ABCD-EFGH".into()),
            None
        ))
    );
    // The address is never a Pod's: the page itself, sent as a link, is
    // dropped, and so is every other link.
    for link in [
        "https://auth.meta.com/oauth/device/?code=ABCD-EFGH",
        "https://auth.meta.com/oauth/device/?code=ABCD-EFGH&next=https://evil.test",
        "https://auth.meta.com/oidc/device/authorization/?user_code=ABCD-EFGH",
        "https://auth.meta.com/?x",
        "https://www.meta.ai/device?code=ABCD-EFGH",
        "https://www.facebook.com/device?user_code=ABCD-EFGH",
        // What the other agents' sign-ins are allowed is not Muse's.
        "https://cursor.com/api/auth/login?state=example",
        "https://claude.ai/oauth/authorize?state=test",
        "https://accounts.google.com/o/oauth2/v2/auth?state=test",
        "https://auth.openai.com/codex/device",
    ] {
        assert!(!allowed("muse", link), "{link}");
        assert_eq!(
            challenge("muse", None, &format!("KORU_LINK {link}")),
            None,
            "{link}"
        );
    }
    // Only a code of the one shape reaches the address.
    for code in [
        "abcd-efgh",
        "ABCDEFGH",
        "ABCD-EFGH-IJKL",
        "ABCD-EFGH&next=https://evil.test",
        "ABCD-EF/H",
        "",
    ] {
        assert_eq!(
            challenge("muse", None, &format!("KORU_DEVICE {code}")),
            None,
            "{code}"
        );
    }
    // Nothing is pasted back to a Pod for Muse.
    let long = "a".repeat(40);
    for pasted in ["ABCD-EFGH", "4/abcdefghijklmnopqr", long.as_str()] {
        assert!(!valid_code("muse", pasted), "{pasted}");
    }

    // It is named and wears its own mark wherever a sign-in is shown.
    let (answers, _) = mpsc::channel();
    let muse = SignIn {
        provider: "muse".into(),
        url: String::new(),
        device: None,
        key_for: None,
        device_key_failed: false,
        answers,
        opened: false,
        deadline: std::time::Instant::now(),
    };
    assert_eq!(muse.provider_name(), "Muse");
    assert_eq!(muse.profile_key(), "muse");
    assert!(koru_draw::brand::for_profile(muse.profile_key()).is_some());
}
