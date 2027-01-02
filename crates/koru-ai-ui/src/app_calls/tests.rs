// SPDX-License-Identifier: MPL-2.0
use super::*;
use std::sync::mpsc::Receiver;

const APP: &str = "app-0f33f558";

/// A surface with a chat on `provider`, connected to a reader whose commands
/// the test reads. `settings` lists `provider` as a managed agent when asked.
fn surface(provider: &str, managed: bool) -> (ChatSurface, Receiver<Command>) {
    let mut surface = ChatSurface::new();
    let provider = AiProviderId::parse(provider).expect("a provider id");
    let mut transcript = unmade_transcript(ModelSelection {
        provider: provider.clone(),
        requested_model: "default".into(),
        default_reasoning: ReasoningChoice::Default,
    });
    transcript.chat.id = ChatId::new();
    surface.transcript = Some(transcript);
    surface.unmade_chat = None;
    surface.settings = Some(koru_ai_wire::ProviderSettingsResponse {
        selected_provider: None,
        openai: koru_ai_wire::OpenAiSettingsView {
            model: None,
            reasoning: ReasoningChoice::Default,
            credential_configured: false,
        },
        ollama: koru_ai_wire::OllamaSettingsView {
            endpoint: "http://localhost:11434".into(),
            model: None,
            reasoning: ReasoningChoice::Default,
        },
        agents: if managed {
            vec![koru_ai_wire::AgentProviderView {
                id: provider,
                label: "An agent".into(),
                steers: false,
            }]
        } else {
            Vec::new()
        },
    });
    let (reader, commands, _updates) = Reader::test_pair();
    // The updates' sender is dropped: nothing in these tests reads them.
    surface.reader = Some(reader);
    (surface, commands)
}

fn target(workspace: WorkspaceId) -> AppTarget {
    AppTarget {
        app: APP.into(),
        workspace,
    }
}

fn stream(surface: &mut ChatSurface, event: PublicAiEvent) {
    surface.apply_update(Update::Event(koru_ai_wire::StreamEvent {
        version: koru_ai_wire::AI_STREAM_VERSION,
        sequence: 1,
        event,
    }));
}

fn call_event(attempt: InferenceAttemptId, call: uuid::Uuid, host: Host) -> PublicAiEvent {
    PublicAiEvent::AppCall {
        attempt_id: attempt,
        call,
        host,
        app: Private(serde_json::json!({
            "files": {"app.js": "// The Budget 2027 page is named here."},
        })),
        at: koru_ai_core::Timestamp::now(),
    }
}

fn answers(commands: &Receiver<Command>) -> Vec<koru_ai_wire::AppCallAnswerRequest> {
    commands
        .try_iter()
        .filter_map(|command| match command {
            Command::AnswerAppCall(request) => Some(request),
            _ => None,
        })
        .collect()
}

#[test]
fn a_message_names_the_app_only_while_the_window_offers_one() {
    let (mut surface, _commands) = surface("agent-codex", true);
    let workspace = WorkspaceId::new();
    assert_eq!(surface.app_call_host(), None, "no app offered");

    surface.offer_app(Some(target(workspace)));
    assert_eq!(surface.offered_app(), Some(&target(workspace)));
    let first = surface.app_call_host().expect("an app is offered");
    assert_eq!(first.app, APP);
    assert_eq!(first.workspace_id, workspace);
    assert!(first.valid());
    // Each message is a request of its own, from the same surface.
    let second = surface.app_call_host().expect("still offered");
    assert_eq!(second.renderer_id, first.renderer_id);
    assert_ne!(second.request_id, first.request_id);

    surface.offer_app(None);
    assert_eq!(surface.app_call_host(), None, "the tab was left");
}

#[test]
fn only_a_chat_on_a_managed_agent_names_the_app() {
    let workspace = WorkspaceId::new();
    // The service's catalog decides, not the look of the provider's name.
    for (provider, managed, offered) in [
        ("agent-codex", true, true),
        ("agent-claude", true, true),
        ("agent-codex", false, false),
        (AiProviderId::OPENAI, false, false),
        (AiProviderId::OLLAMA, false, false),
        (AiProviderId::KORU, false, false),
    ] {
        let (mut surface, _commands) = surface(provider, managed);
        surface.offer_app(Some(target(workspace)));
        assert_eq!(
            surface.app_call_host().is_some(),
            offered,
            "{provider}, managed: {managed}"
        );
    }
}

#[test]
fn an_app_id_that_is_no_folder_name_is_not_sent() {
    let (mut surface, _commands) = surface("agent-codex", true);
    for app in ["", "A", "../other", "app with spaces", "app\nname"] {
        surface.offer_app(Some(AppTarget {
            app: app.into(),
            workspace: WorkspaceId::new(),
        }));
        assert_eq!(surface.app_call_host(), None, "{app:?}");
    }
}

#[test]
fn with_koru_apps_switched_off_no_message_names_an_app() {
    let off = koru_features::Features {
        frond: false,
        ..koru_features::Features::ALL_ON
    };
    koru_features::testing::with(off, || {
        let (mut surface, _commands) = surface("agent-codex", true);
        surface.offer_app(Some(target(WorkspaceId::new())));
        assert_eq!(surface.app_call_host(), None);
    });
}

#[test]
fn a_call_waits_for_the_window_and_its_answer_is_posted() {
    let (mut surface, commands) = surface("agent-codex", true);
    let workspace = WorkspaceId::new();
    surface.offer_app(Some(target(workspace)));
    let host = surface.app_call_host().expect("offered");
    let attempt = InferenceAttemptId::new();
    let call = uuid::Uuid::new_v4();

    stream(&mut surface, call_event(attempt, call, host.clone()));
    // The same call twice is one call.
    stream(&mut surface, call_event(attempt, call, host));
    assert!(answers(&commands).is_empty(), "the window has not answered");

    // The window moved on meanwhile: the call still names what it was sent over.
    surface.offer_app(None);
    let waiting = surface.take_app_call().expect("one call");
    assert_eq!(waiting.attempt, attempt);
    assert_eq!(waiting.call, call);
    assert_eq!(waiting.app, APP);
    assert_eq!(waiting.workspace, workspace);
    assert_eq!(
        waiting.arguments.0["files"]["app.js"],
        "// The Budget 2027 page is named here."
    );
    assert!(!format!("{waiting:?}").contains("Budget 2027"));
    assert!(surface.take_app_call().is_none());

    surface.answer_app_call(&waiting, Outcome::Shown);
    let posted = answers(&commands);
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].attempt_id, attempt);
    assert_eq!(posted[0].call, call);
    assert_eq!(posted[0].outcome, Outcome::Shown);
}

#[test]
fn a_call_that_names_another_surface_is_refused_and_not_kept() {
    let (mut surface, commands) = surface("agent-codex", true);
    let attempt = InferenceAttemptId::new();
    let call = uuid::Uuid::new_v4();
    let elsewhere = Host {
        renderer_id: uuid::Uuid::new_v4(),
        request_id: uuid::Uuid::new_v4(),
        workspace_id: WorkspaceId::new(),
        app: APP.into(),
    };
    stream(&mut surface, call_event(attempt, call, elsewhere));
    assert!(surface.take_app_call().is_none());
    let posted = answers(&commands);
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].call, call);
    assert_eq!(posted[0].outcome, refusal(codes::NOT_OPEN));
}

#[test]
fn a_turn_that_ends_takes_its_waiting_calls_with_it() {
    let (mut surface, commands) = surface("agent-codex", true);
    surface.offer_app(Some(target(WorkspaceId::new())));
    let host = surface.app_call_host().expect("offered");
    let ended = InferenceAttemptId::new();
    let other = InferenceAttemptId::new();
    let kept = uuid::Uuid::new_v4();
    stream(
        &mut surface,
        call_event(ended, uuid::Uuid::new_v4(), host.clone()),
    );
    stream(&mut surface, call_event(other, kept, host));

    stream(
        &mut surface,
        PublicAiEvent::Cancelled {
            attempt_id: ended,
            at: koru_ai_core::Timestamp::now(),
        },
    );
    // The worker answered the cancelled turn's call itself: the window is
    // not asked, and says nothing for it.
    let waiting = surface.take_app_call().expect("the other turn's call");
    assert_eq!(waiting.call, kept);
    assert!(surface.take_app_call().is_none());
    assert!(answers(&commands).is_empty());
}

#[test]
fn more_calls_than_the_worker_can_hold_are_answered_busy() {
    let (mut surface, commands) = surface("agent-codex", true);
    surface.offer_app(Some(target(WorkspaceId::new())));
    let host = surface.app_call_host().expect("offered");
    let attempt = InferenceAttemptId::new();
    for _ in 0..WAITING_LIMIT {
        stream(
            &mut surface,
            call_event(attempt, uuid::Uuid::new_v4(), host.clone()),
        );
    }
    assert!(answers(&commands).is_empty());
    let over = uuid::Uuid::new_v4();
    stream(&mut surface, call_event(attempt, over, host));
    let posted = answers(&commands);
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].call, over);
    assert_eq!(posted[0].outcome, refusal(codes::BUSY));
    assert_eq!(surface.app_calls.waiting.len(), WAITING_LIMIT);
}

#[test]
fn without_a_service_an_answer_is_dropped_quietly() {
    let (mut surface, _commands) = surface("agent-codex", true);
    surface.reader = None;
    surface.answer_app_call(
        &AppCall {
            attempt: InferenceAttemptId::new(),
            call: uuid::Uuid::new_v4(),
            app: APP.into(),
            workspace: WorkspaceId::new(),
            arguments: Private(serde_json::json!({})),
        },
        Outcome::Shown,
    );
}
