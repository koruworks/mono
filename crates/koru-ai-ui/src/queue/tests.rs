// SPDX-License-Identifier: MPL-2.0

use std::sync::mpsc::Receiver;
use std::time::Duration;

use koru_ai_core::{
    AiProviderId, ChatRole, MessageState, ModelSelection, ReasoningChoice, Timestamp,
};
use koru_ai_wire::{
    AgentProviderView, ChatTranscript, Failure, ProviderSettingsResponse, PublicAiEvent,
    SendTurnAccepted, StreamEvent,
};
use winit::keyboard::{Key as WinitKey, ModifiersState, NamedKey};

use super::*;
use crate::attachments;
use crate::reader::{Reader, Update};

#[test]
fn mini_app_queued_send_retains_the_captured_declaration_in_the_wire_request() {
    let (mut surface, transcript, commands) = agent_surface(AiProviderId::OPENAI, &[]);
    surface.context_workspace = Some(koru_ai_core::WorkspaceId::new());
    surface.profile = Some(koru_ai_core::ProfileId::new());
    surface.offer_mini_apps(true);
    let target = koru_ai_core::mini_apps::RefinementTarget {
        tab_id: 9,
        surface_id: uuid::Uuid::new_v4(),
        base_revision: 1,
    };
    let mut declaration = koru_ai_core::mini_apps::Declaration::parse(
        koru_ai_core::mini_apps::composition::FIXTURE.as_bytes(),
    )
    .unwrap()
    .envelope;
    declaration.surface.surface_id = target.surface_name();
    let context = koru_ai_core::mini_apps::RefinementContext {
        target,
        declaration,
    };
    surface.set_mini_app_refinement_context(Some(context.clone()));
    let attempt = send_and_accept(&mut surface, &commands, "First request");
    type_into(&mut surface, "Change the heading");
    assert!(press(&mut surface, NamedKey::Enter));
    end_reply(&mut surface, &transcript, completed(attempt));
    let requests: Vec<_> = drain(&commands)
        .into_iter()
        .filter_map(|command| match command {
            Command::Send(request) => Some(request),
            _ => None,
        })
        .collect();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].mini_app_refinement, Some(context));
    assert_eq!(requests[0].mini_app_host.unwrap().refinement, Some(target));
}

#[test]
fn mini_app_queued_prompt_cannot_recapture_another_surface_at_dispatch() {
    let (mut surface, transcript, commands) = agent_surface(AiProviderId::OPENAI, &[]);
    let first = koru_ai_core::mini_apps::RefinementTarget {
        tab_id: 1,
        surface_id: uuid::Uuid::new_v4(),
        base_revision: 3,
    };
    surface.set_mini_app_refinement_target(Some(first));
    let attempt = send_and_accept(&mut surface, &commands, "First request");
    let prompt = "Put the document on the left and tasks on the right";
    type_into(&mut surface, prompt);
    assert!(press(&mut surface, NamedKey::Enter));
    assert_eq!(queued_texts(&surface), [prompt]);
    surface.set_mini_app_refinement_target(Some(koru_ai_core::mini_apps::RefinementTarget {
        tab_id: 2,
        surface_id: uuid::Uuid::new_v4(),
        base_revision: 0,
    }));
    end_reply(&mut surface, &transcript, completed(attempt));
    assert!(sends(&drain(&commands)).is_empty());
    assert_eq!(queued_texts(&surface), [prompt]);
    assert!(surface.queues.is_paused(transcript.chat.id));
    assert_eq!(
        surface.status.as_deref(),
        Some(t(surface.lang, Key::MiniAppRefinementRefused))
    );
    // Returning to the exact captured target permits an explicit Send next.
    surface.set_mini_app_refinement_target(Some(first));
    assert!(surface.send_queue_head());
    assert_eq!(sends(&drain(&commands)), [prompt]);
}

/// A surface on a new agent chat, with the agents the settings list:
/// `(id, steers)`.
fn agent_surface(
    provider: &str,
    agents: &[(&str, bool)],
) -> (ChatSurface, ChatTranscript, Receiver<Command>) {
    let mut surface = ChatSurface::new();
    let (reader, commands, _updates) = Reader::test_pair();
    surface.reader = Some(reader);
    let mut transcript = crate::unmade_transcript(ModelSelection {
        provider: AiProviderId::parse(provider).unwrap(),
        requested_model: koru_ai_core::AGENT_DEFAULT_MODEL.into(),
        default_reasoning: ReasoningChoice::Default,
    });
    transcript.chat.id = ChatId::new();
    transcript.chat.title = "Agent chat".into();
    transcript.tool_policy.chat_id = transcript.chat.id;
    surface.transcript = Some(transcript.clone());
    surface.validated_ready = true;
    surface.settings = Some(ProviderSettingsResponse {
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
        agents: agents
            .iter()
            .map(|(id, steers)| AgentProviderView {
                id: AiProviderId::parse(*id).unwrap(),
                label: (*id).into(),
                steers: *steers,
            })
            .collect(),
    });
    // No reader thread answers here: the test applies each update itself,
    // and the sender is kept so the surface never reads a hung-up reader.
    std::mem::forget(_updates);
    (surface, transcript, commands)
}

fn type_into(surface: &mut ChatSurface, text: &str) {
    for ch in text.chars() {
        let s = ch.to_string();
        surface.key(
            &WinitKey::Character(s.as_str().into()),
            Some(&s),
            ModifiersState::empty(),
        );
    }
}

fn press(surface: &mut ChatSurface, key: NamedKey) -> bool {
    surface.key(&WinitKey::Named(key), None, ModifiersState::empty())
}

/// Every command the surface queued since the last look.
fn drain(commands: &Receiver<Command>) -> Vec<Command> {
    let mut out = Vec::new();
    while let Ok(command) = commands.recv_timeout(Duration::from_millis(20)) {
        out.push(command);
    }
    out
}

fn sends(commands: &[Command]) -> Vec<String> {
    commands
        .iter()
        .filter_map(|command| match command {
            Command::Send(request) => Some(request.markdown.clone()),
            _ => None,
        })
        .collect()
}

/// Send `text` with nothing running, and have the service accept it.
fn send_and_accept(
    surface: &mut ChatSurface,
    commands: &Receiver<Command>,
    text: &str,
) -> InferenceAttemptId {
    type_into(surface, text);
    assert!(press(surface, NamedKey::Enter));
    assert_eq!(sends(&drain(commands)), [text]);
    let attempt = InferenceAttemptId::new();
    surface.apply_update(Update::Accepted(SendTurnAccepted {
        attempt_id: attempt,
        user_message_id: koru_ai_core::MessageId::new(),
        assistant_message_id: koru_ai_core::MessageId::new(),
        replayed: false,
    }));
    attempt
}

/// The reply's terminal event, then the transcript read it asks for.
fn end_reply(surface: &mut ChatSurface, transcript: &ChatTranscript, event: PublicAiEvent) {
    surface.apply_update(Update::Event(StreamEvent {
        version: 1,
        sequence: 9,
        event,
    }));
    surface.apply_update(Update::Transcript(transcript.clone()));
}

fn completed(attempt: InferenceAttemptId) -> PublicAiEvent {
    PublicAiEvent::Completed {
        attempt_id: attempt,
        stop_reason: None,
        at: Timestamp::from_millis(5),
    }
}

fn cancelled(attempt: InferenceAttemptId) -> PublicAiEvent {
    PublicAiEvent::Cancelled {
        attempt_id: attempt,
        at: Timestamp::from_millis(5),
    }
}

fn failed(attempt: InferenceAttemptId) -> PublicAiEvent {
    PublicAiEvent::Failed {
        attempt_id: attempt,
        error: koru_ai_core::AiError::new(koru_ai_core::AiErrorClass::Provider, "no", true),
        at: Timestamp::from_millis(5),
    }
}

fn queued_texts(surface: &ChatSurface) -> Vec<String> {
    surface
        .shown_queue()
        .map(|queue| {
            queue
                .items
                .iter()
                .map(|item| item.markdown.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// A stored attachment on the shown chat's strip.
fn stored_attachment(surface: &mut ChatSurface) {
    let chat = surface.shown_chat_id().unwrap();
    surface.strips.push(
        chat,
        attachments::Draft {
            id: koru_ai_core::ChatAttachmentId::new(),
            file_name: "a.png".into(),
            source: koru_ai_core::AttachmentSource::Clipboard,
            kind: koru_ai_core::AttachmentKind::Image,
            size: Some((4, 4)),
            byte_count: 64,
            state: attachments::DraftState::Stored,
            bytes: None,
            path: None,
            reference_path: None,
            origin: None,
        },
    );
}

// ----- queueing -----------------------------------------------------------

/// **Enter while a reply runs queues the message** and clears the
/// composer; nothing is sent, and the list shows it.
#[test]
fn sending_while_a_reply_runs_queues_the_message_and_clears_the_composer() {
    let (mut surface, _transcript, commands) = agent_surface("agent-claude", &[]);
    send_and_accept(&mut surface, &commands, "first");
    type_into(&mut surface, "second");
    assert!(press(&mut surface, NamedKey::Enter));
    assert!(surface.composer.is_blank(), "the composer is cleared");
    assert!(sends(&drain(&commands)).is_empty(), "nothing is sent");
    assert_eq!(queued_texts(&surface), ["second"]);
    assert!(surface.queue_band_h() > 0.0, "the pending list shows");
    type_into(&mut surface, "third");
    assert!(press(&mut surface, NamedKey::Enter));
    assert_eq!(
        queued_texts(&surface),
        ["second", "third"],
        "first in, first out"
    );
}

/// **A reply that completes sends the head of the queue.**
#[test]
fn a_completed_reply_sends_the_head_of_the_queue() {
    let (mut surface, transcript, commands) = agent_surface("agent-claude", &[]);
    let attempt = send_and_accept(&mut surface, &commands, "first");
    type_into(&mut surface, "second");
    press(&mut surface, NamedKey::Enter);
    type_into(&mut surface, "third");
    press(&mut surface, NamedKey::Enter);
    type_into(&mut surface, "being typed");
    end_reply(&mut surface, &transcript, completed(attempt));
    assert_eq!(sends(&drain(&commands)), ["second"]);
    assert_eq!(queued_texts(&surface), ["third"]);
    assert_eq!(
        surface.composer.text(),
        "being typed",
        "what is being typed stays where it is"
    );
}

/// **A queued message keeps its quotes** (D88): set aside with a quote chip
/// and the comment under it, it goes out with the blockquote when the reply
/// completes; *Edit* brings the chip back into the composer.
#[test]
fn a_queued_message_keeps_its_quotes() {
    let expected = "> a passage\n> of two lines\n\nwhy?";
    let (mut surface, transcript, commands) = agent_surface("agent-claude", &[]);
    let attempt = send_and_accept(&mut surface, &commands, "first");
    assert!(surface.composer.insert_quote("a passage\nof two lines"));
    type_into(&mut surface, "why?");
    assert!(press(&mut surface, NamedKey::Enter));
    assert!(surface.composer.is_blank());
    assert_eq!(queued_texts(&surface), [expected]);

    assert!(surface.queue_action(QueueHit::Edit(0)));
    assert_eq!(surface.composer.text(), expected, "the chip comes back");
    assert!(press(&mut surface, NamedKey::Enter));
    assert_eq!(queued_texts(&surface), [expected]);

    end_reply(&mut surface, &transcript, completed(attempt));
    assert_eq!(sends(&drain(&commands)), [expected]);
}

/// **A Stop pauses the queue**, and so does a failure; *Send next* sends
/// the head and resumes it.
#[test]
fn a_stop_or_a_failure_pauses_the_queue_and_send_next_resumes_it() {
    let ends: [fn(InferenceAttemptId) -> PublicAiEvent; 2] = [cancelled, failed];
    for end in ends {
        let (mut surface, transcript, commands) = agent_surface("agent-claude", &[]);
        let attempt = send_and_accept(&mut surface, &commands, "first");
        type_into(&mut surface, "second");
        press(&mut surface, NamedKey::Enter);
        end_reply(&mut surface, &transcript, end(attempt));
        assert!(
            sends(&drain(&commands)).is_empty(),
            "nothing sent by itself"
        );
        let chat = surface.shown_chat_id().unwrap();
        assert!(surface.queues.is_paused(chat), "Queue paused · Send next");
        assert!(surface.queue_action(QueueHit::SendNext));
        assert_eq!(sends(&drain(&commands)), ["second"]);
        assert!(!surface.queues.is_paused(chat));
    }
}

/// A message sent by hand while the queue is paused resumes it: what is
/// queued follows the reply to that message.
#[test]
fn a_send_by_hand_resumes_a_paused_queue() {
    let (mut surface, transcript, commands) = agent_surface("agent-claude", &[]);
    let attempt = send_and_accept(&mut surface, &commands, "first");
    type_into(&mut surface, "queued");
    press(&mut surface, NamedKey::Enter);
    end_reply(&mut surface, &transcript, cancelled(attempt));
    let chat = surface.shown_chat_id().unwrap();
    assert!(surface.queues.is_paused(chat));
    let attempt = send_and_accept(&mut surface, &commands, "by hand");
    assert!(!surface.queues.is_paused(chat));
    end_reply(&mut surface, &transcript, completed(attempt));
    assert_eq!(sends(&drain(&commands)), ["queued"]);
}

/// **Edit pulls the item back into the composer** and out of the queue;
/// **Remove** drops it.
#[test]
fn edit_and_remove() {
    let (mut surface, _transcript, commands) = agent_surface("agent-claude", &[]);
    send_and_accept(&mut surface, &commands, "first");
    for text in ["one", "two", "three"] {
        type_into(&mut surface, text);
        press(&mut surface, NamedKey::Enter);
    }
    assert!(surface.queue_action(QueueHit::Remove(1)));
    assert_eq!(queued_texts(&surface), ["one", "three"]);
    assert!(surface.queue_action(QueueHit::Edit(0)));
    assert_eq!(surface.composer.text(), "one");
    assert_eq!(queued_texts(&surface), ["three"]);
    // Edit with something already in the composer: it takes the place.
    assert!(surface.queue_action(QueueHit::Edit(0)));
    assert_eq!(surface.composer.text(), "three");
    assert_eq!(queued_texts(&surface), ["one"], "nothing typed is lost");
    assert!(sends(&drain(&commands)).is_empty());
}

/// **A queued send the service refused goes back to the head**, paused,
/// never into the composer over what is being typed.
#[test]
fn a_refused_queued_send_goes_back_to_the_head_of_the_queue() {
    let (mut surface, transcript, commands) = agent_surface("agent-claude", &[]);
    let attempt = send_and_accept(&mut surface, &commands, "first");
    for text in ["second", "third"] {
        type_into(&mut surface, text);
        press(&mut surface, NamedKey::Enter);
    }
    end_reply(&mut surface, &transcript, completed(attempt));
    assert_eq!(sends(&drain(&commands)), ["second"]);
    type_into(&mut surface, "mine");
    surface.apply_update(Update::SendFailed(Failure {
        code: "chat_busy".into(),
        message: "This chat already has a response in progress.".into(),
        retryable: true,
        details: Default::default(),
    }));
    assert_eq!(queued_texts(&surface), ["second", "third"]);
    assert_eq!(surface.composer.text(), "mine", "the composer is untouched");
    let chat = surface.shown_chat_id().unwrap();
    assert!(surface.queues.is_paused(chat), "it waits for Send next");
}

/// **The queue is per chat**: another chat shows its own, and coming back
/// shows the first again, paused for the person.
#[test]
fn each_chat_has_its_own_queue() {
    let (mut surface, first, commands) = agent_surface("agent-claude", &[]);
    send_and_accept(&mut surface, &commands, "hello");
    type_into(&mut surface, "for the first chat");
    press(&mut surface, NamedKey::Enter);
    let mut second = first.clone();
    second.chat.id = ChatId::new();
    surface.apply_update(Update::Transcript(second.clone()));
    assert!(surface.shown_queue().is_none(), "the other chat has none");
    assert_eq!(surface.queue_band_h(), 0.0);
    surface.apply_update(Update::Transcript(first.clone()));
    assert_eq!(queued_texts(&surface), ["for the first chat"]);
    assert!(surface.queues.is_paused(first.chat.id));
}

// ----- the button and Escape -------------------------------------------

/// **While a reply runs the button reads Queue with something in the
/// composer and Stop without**; Escape twice stops the reply whatever the
/// composer holds.
#[test]
fn the_button_reads_queue_or_stop_and_escape_twice_still_stops() {
    let (mut surface, _transcript, commands) = agent_surface("agent-claude", &[]);
    assert_eq!(surface.send_mode(), SendMode::Send);
    let attempt = send_and_accept(&mut surface, &commands, "first");
    assert_eq!(surface.send_mode(), SendMode::Stop);
    assert_eq!(surface.send_button_name(), "Stop");
    type_into(&mut surface, "more");
    assert_eq!(surface.send_mode(), SendMode::Queue);
    assert_eq!(surface.send_button_name(), "Queue");
    // A press on the button queues it.
    surface.composer_rect();
    let button = surface.send_button();
    surface.mouse_down(button.x + 2.0, button.y + 2.0);
    assert_eq!(queued_texts(&surface), ["more"]);
    assert_eq!(surface.send_mode(), SendMode::Stop);
    // Escape twice stops, with text in the composer too.
    type_into(&mut surface, "typed");
    drain(&commands);
    press(&mut surface, NamedKey::Escape);
    press(&mut surface, NamedKey::Escape);
    let stopped = drain(&commands)
        .into_iter()
        .any(|command| matches!(command, Command::Cancel(cancelled) if cancelled == attempt));
    assert!(stopped, "Esc Esc stops the reply");
    // And a press on Stop with an empty composer stops it.
    surface.composer.clear();
    surface.mouse_down(button.x + 2.0, button.y + 2.0);
    assert!(
        drain(&commands)
            .into_iter()
            .any(|command| matches!(command, Command::Cancel(_)))
    );
}

// ----- steer ------------------------------------------------------------

/// **Steer to an agent that takes text mid-turn is native**: the item's
/// text goes to the attempt's steer; taken, it shows under the question.
#[test]
fn steer_is_native_for_an_agent_that_steers() {
    let (mut surface, _transcript, commands) =
        agent_surface("agent-codex", &[("agent-codex", true)]);
    let attempt = send_and_accept(&mut surface, &commands, "first");
    type_into(&mut surface, "also this");
    press(&mut surface, NamedKey::Enter);
    assert!(surface.queue_action(QueueHit::Steer(0)));
    let steered = drain(&commands)
        .into_iter()
        .find_map(|command| match command {
            Command::Steer(to, request) => Some((to, request.markdown)),
            _ => None,
        });
    assert_eq!(steered, Some((attempt, "also this".to_owned())));
    assert!(
        surface.shown_queue().is_none(),
        "out of the queue while it goes"
    );
    surface.apply_update(Update::Steered(koru_ai_wire::SteerAttemptResponse {
        attempt_id: attempt,
        user_message_id: koru_ai_core::MessageId::new(),
        replayed: false,
    }));
    assert_eq!(surface.steered_shown(), ["also this"]);
}

#[test]
fn enter_in_an_empty_composer_steers_the_first_queued_message() {
    let (mut surface, _transcript, commands) =
        agent_surface("agent-codex", &[("agent-codex", true)]);
    let attempt = send_and_accept(&mut surface, &commands, "first");
    type_into(&mut surface, "steer first");
    assert!(press(&mut surface, NamedKey::Enter));
    type_into(&mut surface, "send later");
    assert!(press(&mut surface, NamedKey::Enter));
    assert_eq!(surface.shown_queue().unwrap().items.len(), 2);

    assert!(press(&mut surface, NamedKey::Enter));
    let steered = drain(&commands)
        .into_iter()
        .find_map(|command| match command {
            Command::Steer(to, request) => Some((to, request.markdown)),
            _ => None,
        });
    assert_eq!(steered, Some((attempt, "steer first".into())));
    assert_eq!(
        surface
            .shown_queue()
            .unwrap()
            .items
            .front()
            .unwrap()
            .markdown,
        "send later"
    );
}

#[test]
fn queued_card_header_folds_rows_without_losing_messages() {
    let (mut surface, _transcript, commands) =
        agent_surface("agent-codex", &[("agent-codex", true)]);
    send_and_accept(&mut surface, &commands, "first");
    type_into(&mut surface, "waiting");
    assert!(press(&mut surface, NamedKey::Enter));
    assert_eq!(surface.item_rows().len(), 1);
    let expanded_height = surface.queue_band_h();
    let band = surface.queue_band_rect().unwrap();
    assert_eq!(
        surface.queue_hit_at(band.x + 12.0, band.y + 12.0),
        Some(QueueHit::Toggle)
    );

    assert!(surface.queue_action(QueueHit::Toggle));
    assert!(surface.item_rows().is_empty());
    assert!(surface.queue_band_h() < expanded_height);
    assert_eq!(surface.shown_queue().unwrap().items.len(), 1);
    assert!(surface.queue_action(QueueHit::Toggle));
    assert_eq!(surface.item_rows().len(), 1);
}

/// The conversation as laid out: each card's role and what it says.
fn cards(surface: &mut ChatSurface) -> Vec<(ChatRole, String)> {
    surface.viewport = koru_draw::geometry::Rect::new(0.0, 0.0, 480.0, 640.0);
    surface.messages_dirty = true;
    surface.draw_messages(&mut vello::Scene::new(), vello::kurbo::Affine::IDENTITY);
    surface
        .message_layouts
        .iter()
        .map(|message| (message.role, message.markdown.clone()))
        .collect()
}

/// A row of `transcript`'s chat as the store writes it.
fn stored(
    transcript: &ChatTranscript,
    ordinal: u32,
    role: ChatRole,
    markdown: &str,
) -> koru_ai_core::Message {
    koru_ai_core::Message {
        id: koru_ai_core::MessageId::new(),
        chat_id: transcript.chat.id,
        ordinal,
        role,
        state: MessageState::Complete,
        markdown: markdown.into(),
        origin_message_id: None,
        provider: None,
        requested_model: None,
        resolved_model: None,
        error_class: None,
        created_at: Timestamp::from_millis(i64::from(ordinal) + 1),
        completed_at: Some(Timestamp::from_millis(i64::from(ordinal) + 1)),
    }
}

/// **A steer the agent took moves up under the question** (D99): at once,
/// while the reply runs — the question, the steers in the order sent, then
/// the reply — and the same once the transcript is read back, though the
/// store keeps the steers after the reply.
#[test]
fn a_taken_steer_reads_under_the_question_live_and_after_the_reply() {
    let (mut surface, mut transcript, commands) =
        agent_surface("agent-codex", &[("agent-codex", true)]);
    let attempt = send_and_accept(&mut surface, &commands, "Today's news?");
    for text in ["In the US", "Only politics"] {
        type_into(&mut surface, text);
        press(&mut surface, NamedKey::Enter);
        assert!(surface.queue_action(QueueHit::Steer(0)));
        drain(&commands);
        surface.apply_update(Update::Steered(koru_ai_wire::SteerAttemptResponse {
            attempt_id: attempt,
            user_message_id: koru_ai_core::MessageId::new(),
            replayed: false,
        }));
    }
    let live = cards(&mut surface);
    assert_eq!(
        live.iter()
            .map(|(role, text)| (*role, text.as_str()))
            .collect::<Vec<_>>()[..3],
        [
            (ChatRole::User, "Today's news?"),
            (ChatRole::User, "In the US"),
            (ChatRole::User, "Only politics"),
        ]
    );
    assert_eq!(live.len(), 4);
    assert_eq!(live[3].0, ChatRole::Assistant, "the reply follows them");

    // Read back: the store wrote the steers after the reply.
    transcript.messages = vec![
        stored(&transcript, 0, ChatRole::User, "Today's news?"),
        stored(&transcript, 1, ChatRole::Assistant, "The headlines"),
        stored(&transcript, 2, ChatRole::User, "In the US"),
        stored(&transcript, 3, ChatRole::User, "Only politics"),
    ];
    end_reply(&mut surface, &transcript, completed(attempt));
    assert!(surface.steered_shown().is_empty());
    let read = cards(&mut surface);
    assert_eq!(
        read.iter()
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>(),
        [
            "Today's news?",
            "In the US",
            "Only politics",
            "The headlines"
        ]
    );
}

/// **A steer the reply would not take stays a turn of its own** (D99): not
/// drawn above the reply while it waits in the queue, and sent after the
/// reply as a new question, it reads after it.
#[test]
fn a_refused_steer_stays_a_new_turn() {
    let (mut surface, mut transcript, commands) =
        agent_surface("agent-claude", &[("agent-claude", true)]);
    let attempt = send_and_accept(&mut surface, &commands, "first");
    type_into(&mut surface, "later");
    press(&mut surface, NamedKey::Enter);
    surface.queue_action(QueueHit::Steer(0));
    surface.apply_update(Update::SteerFailed(Failure {
        code: "steer_unavailable".into(),
        message: "This reply cannot take a message now.".into(),
        retryable: true,
        details: Default::default(),
    }));
    let live = cards(&mut surface);
    assert_eq!(live.len(), 2, "only the question and the reply");
    assert_eq!(queued_texts(&surface), ["later"]);

    // The reply ends; the waiting message is sent as a turn of its own.
    transcript.messages = vec![
        stored(&transcript, 0, ChatRole::User, "first"),
        stored(&transcript, 1, ChatRole::Assistant, "first reply"),
    ];
    end_reply(&mut surface, &transcript, completed(attempt));
    assert_eq!(sends(&drain(&commands)), ["later"]);
    // Its turn read back after its own reply.
    transcript.messages.extend([
        stored(&transcript, 2, ChatRole::User, "later"),
        stored(&transcript, 3, ChatRole::Assistant, "later reply"),
    ]);
    surface.apply_update(Update::Transcript(transcript.clone()));
    let read = cards(&mut surface);
    assert_eq!(
        read.iter()
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>(),
        ["first", "first reply", "later", "later reply"]
    );
}

#[test]
fn uncertain_steer_stays_paused_after_terminal_updates_until_deliberate_send() {
    let (mut surface, mut transcript, commands) =
        agent_surface("agent-codex", &[("agent-codex", true)]);
    let attempt = send_and_accept(&mut surface, &commands, "first");
    type_into(&mut surface, "possibly delivered");
    press(&mut surface, NamedKey::Enter);
    surface.queue_action(QueueHit::Steer(0));
    surface.apply_update(Update::SteerFailed(crate::reader::steer_failure(Failure {
        code: "ai_network".into(),
        message: "The HTTP acknowledgment was lost.".into(),
        retryable: true,
        details: Default::default(),
    })));
    let chat = surface.shown_chat_id().unwrap();
    assert_eq!(queued_texts(&surface), ["possibly delivered"]);
    assert!(surface.queues.is_paused(chat));
    assert!(
        surface
            .footer_line()
            .is_some_and(|value| value.contains("uncertain"))
    );
    transcript.messages = vec![
        stored(&transcript, 0, ChatRole::User, "first"),
        stored(&transcript, 1, ChatRole::Assistant, "first reply"),
    ];
    end_reply(&mut surface, &transcript, completed(attempt));
    surface.apply_update(Update::Transcript(transcript.clone()));
    assert!(
        surface
            .footer_line()
            .is_some_and(|value| value.contains("uncertain"))
    );
    assert!(
        sends(&drain(&commands)).is_empty(),
        "uncertainty must not become a fresh automatic send"
    );
    assert!(surface.queues.is_paused(chat));
    assert_eq!(queued_texts(&surface), ["possibly delivered"]);
    assert!(surface.queue_action(QueueHit::SendNext));
    assert_eq!(sends(&drain(&commands)), ["possibly delivered"]);
    assert!(!surface.queues.is_paused(chat));
    assert!(surface.queues.pause_reason(chat).is_none());
}

#[test]
fn paused_steer_footer_uses_each_surface_language_and_keeps_transport_detail() {
    for lang in koru_i18n::Lang::ALL {
        let (mut surface, _, commands) = agent_surface("agent-codex", &[("agent-codex", true)]);
        surface.lang = lang;
        send_and_accept(&mut surface, &commands, "first");
        type_into(&mut surface, "possibly delivered");
        press(&mut surface, NamedKey::Enter);
        surface.queue_action(QueueHit::Steer(0));
        let detail = "The HTTP acknowledgment was lost";
        surface.apply_update(Update::SteerFailed(crate::reader::steer_failure(Failure {
            code: "ai_network".into(),
            message: detail.into(),
            retryable: true,
            details: Default::default(),
        })));
        surface.status = None;
        let expected = fill(t(lang, Key::AiSteerDeliveryUncertain), &[detail]);
        assert_eq!(surface.footer_line().as_deref(), Some(expected.as_str()));
        assert!(!expected.contains("{}"));
        assert!(expected.contains(detail));
        if lang != koru_i18n::Lang::En {
            assert!(!expected.contains("Delivery is uncertain"));
        }
    }
}

#[test]
fn recovered_reply_keeps_paused_uncertainty_visible_until_its_item_is_removed() {
    let (mut surface, mut transcript, commands) =
        agent_surface("agent-codex", &[("agent-codex", true)]);
    let attempt = send_and_accept(&mut surface, &commands, "first");
    type_into(&mut surface, "possibly delivered");
    press(&mut surface, NamedKey::Enter);
    surface.queue_action(QueueHit::Steer(0));
    surface.apply_update(Update::SteerFailed(Failure {
        code: "steer_failed".into(),
        message: "Delivery is uncertain.".into(),
        retryable: false,
        details: Default::default(),
    }));
    transcript.messages = vec![
        stored(&transcript, 0, ChatRole::User, "first"),
        stored(&transcript, 1, ChatRole::Assistant, "reply"),
    ];
    surface.apply_update(Update::Recovered {
        attempt,
        status: koru_ai_core::AttemptStatus::Complete,
        transcript,
    });
    assert!(surface.status.is_none(), "recovery clears transient status");
    assert!(
        surface
            .footer_line()
            .is_some_and(|line| line.contains("uncertain"))
    );
    assert!(sends(&drain(&commands)).is_empty());
    let chat = surface.shown_chat_id().unwrap();
    assert!(surface.queues.is_paused(chat));
    surface.queue_action(QueueHit::Remove(0));
    assert!(surface.queues.pause_reason(chat).is_none());
    assert!(
        !surface
            .footer_line()
            .is_some_and(|line| line.contains("uncertain"))
    );
}

#[test]
fn pending_steer_keeps_second_item_and_late_cancel_cannot_send_uncertain_input() {
    let (mut surface, mut transcript, commands) =
        agent_surface("agent-codex", &[("agent-codex", true)]);
    let attempt = send_and_accept(&mut surface, &commands, "first");
    type_into(&mut surface, "A uncertain");
    press(&mut surface, NamedKey::Enter);
    surface.queue_action(QueueHit::Steer(0));
    type_into(&mut surface, "B next");
    press(&mut surface, NamedKey::Enter);
    drain(&commands);
    assert!(
        !surface.queue_action(QueueHit::Steer(0)),
        "one native steer owns the acknowledgment slot"
    );
    assert_eq!(queued_texts(&surface), ["B next"]);
    assert_eq!(surface.steering.as_ref().unwrap().1.markdown, "A uncertain");
    assert!(drain(&commands).is_empty());
    let chat = surface.shown_chat_id().unwrap();
    // Arm a cancel-send already in flight (for example a late callback from
    // before uncertainty arrived). Neither terminal spelling may bypass pause.
    surface.steer_after_cancel = Some(chat);
    surface.apply_update(Update::SteerFailed(Failure {
        code: "steer_failed".into(),
        message: "Delivery is uncertain.".into(),
        retryable: false,
        details: Default::default(),
    }));
    assert_eq!(surface.steer_after_cancel, None);
    assert_eq!(queued_texts(&surface), ["A uncertain", "B next"]);
    transcript.messages = vec![
        stored(&transcript, 0, ChatRole::User, "first"),
        stored(&transcript, 1, ChatRole::Assistant, "reply"),
    ];
    // A stale cancel-send flag arriving late is also fenced by the pause check.
    surface.steer_after_cancel = Some(chat);
    end_reply(&mut surface, &transcript, cancelled(attempt));
    end_reply(&mut surface, &transcript, completed(attempt));
    assert!(sends(&drain(&commands)).is_empty());
    assert!(surface.queues.is_paused(chat));
    assert_eq!(queued_texts(&surface), ["A uncertain", "B next"]);
    assert!(surface.queue_action(QueueHit::SendNext));
    assert_eq!(sends(&drain(&commands)), ["A uncertain"]);
    assert_eq!(queued_texts(&surface), ["B next"]);
}

/// **The NEW divider counts what was written, not where it reads** (D84,
/// D99): the newest message seen can be a steer, which reads above its
/// reply; the divider still goes above the turn that came after, not above
/// the reply that was seen.
#[test]
fn the_new_divider_goes_after_a_seen_steer_and_its_reply() {
    let (mut surface, mut transcript, _commands) =
        agent_surface("agent-codex", &[("agent-codex", true)]);
    transcript.messages = vec![
        stored(&transcript, 0, ChatRole::User, "Question"),
        stored(&transcript, 1, ChatRole::Assistant, "Reply"),
        stored(&transcript, 2, ChatRole::User, "steered"),
        stored(&transcript, 3, ChatRole::User, "Next"),
        stored(&transcript, 4, ChatRole::Assistant, "Next reply"),
    ];
    let seen = transcript.messages[2].id;
    let first_new = transcript.messages[3].id;
    let chat = transcript.chat.id;
    surface.transcript = Some(transcript);
    surface.show_new_from(chat, Some(seen));
    cards(&mut surface);
    let index = surface.new_divider_index().expect("a turn came after");
    assert_eq!(surface.message_layouts[index].id, Some(first_new));
}

/// A steer the reply would not take goes back to the head of the queue,
/// unpaused, and is sent when the reply ends.
#[test]
fn a_refused_native_steer_waits_first_in_line() {
    let (mut surface, transcript, commands) =
        agent_surface("agent-claude", &[("agent-claude", true)]);
    let attempt = send_and_accept(&mut surface, &commands, "first");
    for text in ["one", "two"] {
        type_into(&mut surface, text);
        press(&mut surface, NamedKey::Enter);
    }
    surface.queue_action(QueueHit::Steer(1));
    surface.apply_update(Update::SteerFailed(Failure {
        code: "steer_unavailable".into(),
        message: "This reply cannot take a message now.".into(),
        retryable: true,
        details: Default::default(),
    }));
    assert_eq!(queued_texts(&surface), ["two", "one"]);
    end_reply(&mut surface, &transcript, completed(attempt));
    assert!(sends(&drain(&commands)).contains(&"two".to_owned()));
}

/// **Every other agent is steered by stopping the reply**: Steer cancels
/// it, and when the cancel lands the item is sent first — the queue is not
/// paused, as a Stop would pause it.
#[test]
fn steer_stops_then_sends_for_an_agent_without_steering() {
    let (mut surface, transcript, commands) =
        agent_surface("agent-opencode", &[("agent-opencode", false)]);
    let attempt = send_and_accept(&mut surface, &commands, "first");
    for text in ["one", "two"] {
        type_into(&mut surface, text);
        press(&mut surface, NamedKey::Enter);
    }
    assert_eq!(
        surface.hit_name(QueueHit::Steer(1)),
        "Stops the reply, then sends"
    );
    surface.queue_action(QueueHit::Steer(1));
    let cancelled_it = drain(&commands)
        .into_iter()
        .any(|command| matches!(command, Command::Cancel(to) if to == attempt));
    assert!(cancelled_it);
    assert_eq!(
        queued_texts(&surface),
        ["two", "one"],
        "the steered item is first"
    );
    end_reply(&mut surface, &transcript, cancelled(attempt));
    assert_eq!(sends(&drain(&commands)), ["two"]);
    let chat = surface.shown_chat_id().unwrap();
    assert!(!surface.queues.is_paused(chat), "a steer is not a Stop");
}

/// A message with an attachment is never steered natively: it rides a
/// send, so it stops the reply first even for an agent that steers.
#[test]
fn a_steer_with_attachments_stops_then_sends() {
    let (mut surface, transcript, commands) =
        agent_surface("agent-codex", &[("agent-codex", true)]);
    let attempt = send_and_accept(&mut surface, &commands, "first");
    stored_attachment(&mut surface);
    type_into(&mut surface, "see this");
    press(&mut surface, NamedKey::Enter);
    assert!(!surface.has_strip(), "the attachment went with it");
    assert_eq!(
        surface.hit_name(QueueHit::Steer(0)),
        "Stops the reply, then sends"
    );
    surface.queue_action(QueueHit::Steer(0));
    let commands_now = drain(&commands);
    assert!(
        commands_now
            .iter()
            .any(|command| matches!(command, Command::Cancel(to) if *to == attempt))
    );
    assert!(
        !commands_now
            .iter()
            .any(|command| matches!(command, Command::Steer(..)))
    );
    end_reply(&mut surface, &transcript, cancelled(attempt));
    let sent = drain(&commands)
        .into_iter()
        .find_map(|command| match command {
            Command::Send(request) => Some(request),
            _ => None,
        })
        .expect("sent once the cancel landed");
    assert_eq!(sent.markdown, "see this");
    assert_eq!(sent.attachment_ids.len(), 1);
}

/// **A steered message is in the walk once the agent took it** (D100):
/// Up brings it back; while it waited in the queue it was not there.
#[test]
fn a_taken_steer_is_walked_back_to_and_a_queued_one_is_not() {
    let (mut surface, _transcript, commands) =
        agent_surface("agent-codex", &[("agent-codex", true)]);
    let attempt = send_and_accept(&mut surface, &commands, "first");
    type_into(&mut surface, "steered");
    press(&mut surface, NamedKey::Enter);
    type_into(&mut surface, "queued");
    press(&mut surface, NamedKey::Enter);
    assert!(surface.composer.is_blank());
    assert_eq!(
        surface
            .input_history()
            .iter()
            .map(|entry| entry.markdown.as_str())
            .collect::<Vec<_>>(),
        ["first"],
        "queued is not sent"
    );
    assert!(surface.queue_action(QueueHit::Steer(0)));
    drain(&commands);
    surface.apply_update(Update::Steered(koru_ai_wire::SteerAttemptResponse {
        attempt_id: attempt,
        user_message_id: koru_ai_core::MessageId::new(),
        replayed: false,
    }));
    assert_eq!(
        surface
            .input_history()
            .iter()
            .map(|entry| entry.markdown.as_str())
            .collect::<Vec<_>>(),
        ["first", "steered"]
    );
    assert_eq!(queued_texts(&surface), ["queued"]);
}

/// **A client stopped mid-reply leaves nothing running** — the host's
/// `deactivate`, as a Bot tab does when its Bot goes to the Trash. The
/// reply's stream was the client's and will never end here, so it is no
/// longer shown as running; the words the person had typed and not sent
/// stay. The next boot's transcript shows the reply as the service holds it.
#[test]
fn a_stopped_client_leaves_no_reply_running_and_keeps_the_draft() {
    let (mut surface, _, commands) = agent_surface("agent-codex", &[("agent-codex", false)]);
    send_and_accept(&mut surface, &commands, "first");
    assert!(surface.reply_streaming(), "the reply runs");
    type_into(&mut surface, "unsent");
    assert!(surface.deactivate(), "a client was running");
    assert!(!surface.reply_streaming(), "nothing left running");
    assert!(surface.attempt.is_none());
    assert!(surface.pulse.is_none(), "no dots with nothing behind them");
    assert!(surface.pending_user.is_none());
    assert_eq!(surface.composer.text(), "unsent", "the draft is kept");
}

/// **A message sent and not yet accepted when the client stops** is given
/// back to the composer, as a send that did not go is: its answer will
/// never come here.
#[test]
fn a_stopped_client_gives_back_a_message_not_yet_accepted() {
    let (mut surface, _, commands) = agent_surface("agent-codex", &[("agent-codex", false)]);
    type_into(&mut surface, "hello");
    assert!(press(&mut surface, NamedKey::Enter));
    assert_eq!(sends(&drain(&commands)), ["hello"]);
    assert!(surface.composer.text().is_empty(), "sent");
    surface.deactivate();
    assert_eq!(surface.composer.text(), "hello", "given back");
    assert!(surface.pending_user.is_none());
    assert!(!surface.waiting);
}

/// **An attachment the stopped client was copying** — a workspace file the
/// Files host imported, whose copy (`CopyWorkspaceFile`) went to the client
/// — is shown as not stored, so it can be tried again. One still with the
/// host's import is not the client's, and one already stored stays stored.
#[test]
fn a_stopped_client_leaves_no_copy_of_an_attachment_storing() {
    let (mut surface, transcript, commands) =
        agent_surface("agent-codex", &[("agent-codex", false)]);
    let chat = transcript.chat.id;
    let path = std::path::Path::new("notes.txt");
    let import = |surface: &mut ChatSurface| {
        let request = crate::composer_plus::WorkspaceImportRequest {
            op: uuid::Uuid::new_v4(),
            chat,
            workspace: koru_ai_core::WorkspaceId::new(),
            attachment: koru_ai_core::ChatAttachmentId::new(),
            path: path.to_path_buf(),
        };
        // As `begin_workspace_import` leaves it for the Files host.
        surface.add_draft(
            chat,
            attachments::Draft::workspace_pending(request.attachment, path),
        );
        surface
            .workspace_imports
            .insert(request.attachment, request.clone());
        request
    };
    let copying = import(&mut surface);
    let with_host = import(&mut surface);
    // The host's answer (`workspace_file_imported`) asks the client to copy.
    assert!(surface.workspace_file_imported(copying.op, Ok(koru_ai_core::DocumentId::new())));
    assert!(
        drain(&commands)
            .iter()
            .any(|command| matches!(command, Command::CopyWorkspaceFile(..))),
        "the copy is with the client"
    );
    let stored = koru_ai_core::ChatAttachmentId::new();
    let mut done = attachments::Draft::workspace_pending(stored, path);
    done.state = attachments::DraftState::Stored;
    surface.add_draft(chat, done);
    surface.deactivate();
    let state = |id| {
        surface
            .strips
            .get(chat)
            .iter()
            .find(|draft| draft.id == id)
            .map(|draft| draft.state.clone())
    };
    assert_eq!(
        state(copying.attachment),
        Some(attachments::DraftState::Failed { retryable: true }),
        "the client's copy will never answer"
    );
    assert_eq!(
        state(with_host.attachment),
        Some(attachments::DraftState::Storing),
        "still the host's"
    );
    assert_eq!(state(stored), Some(attachments::DraftState::Stored));
}

/// **A title lookup the stopped client never answered is asked again** by
/// the next client. The lookup (`Command::DocumentTitles`, which
/// `request_document_titles` sends once per document) went to the client
/// `deactivate` stopped, so its answer will never come; the documents it
/// named are not marked as asked, and the client `activate` starts next asks
/// for their titles once more. A document whose lookup was answered is not
/// asked again.
#[test]
fn a_stopped_client_leaves_no_title_lookup_marked_as_asked() {
    let (mut surface, mut transcript, commands) =
        agent_surface("agent-codex", &[("agent-codex", false)]);
    let (answered, unanswered) = (
        koru_ai_core::DocumentId::new(),
        koru_ai_core::DocumentId::new(),
    );
    let message = |transcript: &ChatTranscript, markdown: String| koru_ai_core::Message {
        id: koru_ai_core::MessageId::new(),
        chat_id: transcript.chat.id,
        ordinal: transcript.messages.len() as u32,
        role: ChatRole::User,
        state: MessageState::Complete,
        markdown,
        origin_message_id: None,
        provider: None,
        requested_model: None,
        resolved_model: None,
        error_class: None,
        created_at: Timestamp::from_millis(2),
        completed_at: None,
    };
    let titles_asked = |commands: &Receiver<Command>| -> Vec<Vec<koru_ai_core::DocumentId>> {
        drain(commands)
            .into_iter()
            .filter_map(|command| match command {
                Command::DocumentTitles(asked) => Some(asked),
                _ => None,
            })
            .collect()
    };
    // The first lookup is answered.
    let first = message(&transcript, format!("Read [[koru://doc/{answered}]]"));
    transcript.messages.push(first);
    surface.transcript = Some(transcript.clone());
    surface.request_document_titles();
    assert_eq!(titles_asked(&commands), [vec![answered]]);
    surface.apply_update(Update::DocumentTitles(vec![(answered, "Budget".into())]));
    // The second is with the client when it stops.
    let second = message(&transcript, format!("And [[koru://doc/{unanswered}]]"));
    transcript.messages.push(second);
    surface.transcript = Some(transcript);
    surface.request_document_titles();
    assert_eq!(titles_asked(&commands), [vec![unanswered]]);
    assert!(surface.deactivate(), "a client was running");
    // `activate`, as a host that may use the conversation again calls it
    // (a test starts no thread, so the next client is put in its place).
    let (reader, again, updates) = Reader::test_pair();
    std::mem::forget(updates);
    surface.reader = Some(reader);
    surface.request_document_titles();
    assert_eq!(
        titles_asked(&again),
        [vec![unanswered]],
        "only the lookup nobody answered is asked again"
    );
}

#[test]
fn assistant_linked_documents_request_their_titles_from_the_store() {
    let (mut surface, mut transcript, commands) =
        agent_surface("agent-codex", &[("agent-codex", true)]);
    let linked = koru_ai_core::DocumentId::new();
    transcript.messages.push(koru_ai_core::Message {
        id: koru_ai_core::MessageId::new(),
        chat_id: transcript.chat.id,
        ordinal: transcript.messages.len() as u32,
        role: ChatRole::Assistant,
        state: MessageState::Complete,
        markdown: format!("Your briefing is ready: [[koru://doc/{linked}]]"),
        origin_message_id: None,
        provider: None,
        requested_model: None,
        resolved_model: None,
        error_class: None,
        created_at: Timestamp::from_millis(2),
        completed_at: None,
    });
    surface.transcript = Some(transcript);
    surface.request_document_titles();
    let asked: Vec<Vec<koru_ai_core::DocumentId>> = drain(&commands)
        .into_iter()
        .filter_map(|command| match command {
            Command::DocumentTitles(ids) => Some(ids),
            _ => None,
        })
        .collect();
    assert_eq!(asked, [vec![linked]]);
}

/// **A steer with the stopped client** goes back to the front of its queue,
/// paused, as a steer whose delivery is uncertain does
/// (`steer_refused`): it may have reached the reply, so nothing sends it
/// again by itself.
#[test]
fn a_stopped_client_puts_a_steer_back_paused() {
    let (mut surface, _transcript, commands) =
        agent_surface("agent-codex", &[("agent-codex", true)]);
    send_and_accept(&mut surface, &commands, "first");
    type_into(&mut surface, "also this");
    press(&mut surface, NamedKey::Enter);
    assert!(surface.queue_action(QueueHit::Steer(0)));
    assert!(surface.steering.is_some(), "with the client");
    surface.deactivate();
    assert!(surface.steering.is_none());
    assert_eq!(queued_texts(&surface), ["also this"], "kept, first in line");
    let chat = surface.shown_chat_id().expect("a chat");
    assert!(surface.queues.is_paused(chat), "not sent again by itself");
}
