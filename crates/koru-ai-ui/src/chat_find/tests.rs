// SPDX-License-Identifier: MPL-2.0

//! Find in the chat (2026-11-26).

use super::*;
use koru_ai_core::{
    AiProviderId, Chat, ChatId, ChatRole, MessageBlockId, MessageId, MessageState, ModelSelection,
    ReasoningChoice,
};
use koru_ai_wire::ChatTranscript;

const REPLY: &str = "Koru keeps every workspace in one store, so workspaces stay together.";

fn transcript() -> ChatTranscript {
    let now = koru_ai_core::Timestamp::from_millis(1);
    let chat_id = ChatId::new();
    ChatTranscript {
        active_attempt: None,
        sources: Vec::new(),
        chat: Chat {
            id: chat_id,
            title: "Test chat".into(),
            private: false,
            current_model: ModelSelection {
                provider: AiProviderId::parse(AiProviderId::OPENAI).unwrap(),
                requested_model: "gpt-test".into(),
                default_reasoning: ReasoningChoice::Default,
            },
            branched_from: None,
            agent_working_folder: None,
            agent_mode: None,
            agent_fast: None,
            pinned_at: None,
            profile_id: None,
            bot: None,
            created_at: now,
            updated_at: now,
        },
        tool_policy: koru_ai_core::ChatToolPolicy {
            chat_id,
            mode: koru_ai_core::ToolMode::Manual,
            workspace_ids: Vec::new(),
        },
        tool_activities: Vec::new(),
        notices: Vec::new(),
        messages: Vec::new(),
        blocks: Vec::new(),
        pinned_documents: Vec::new(),
        feedback: Vec::new(),
        usage: Vec::new(),
        reasoning_control: None,
        agent_commands: None,
        attachments: Vec::new(),
    }
}

fn draw(surface: &mut ChatSurface) {
    surface.draw(&mut Scene::new(), Affine::IDENTITY);
}

/// A chat on screen with one reply of `paragraphs` paragraphs, at its top.
fn long_reply_surface(paragraphs: usize) -> ChatSurface {
    let mut surface = ChatSurface::new();
    surface.lang = koru_i18n::Lang::En;
    surface.set_viewport(Rect::new(0.0, 0.0, 700.0, 520.0));
    let mut transcript = transcript();
    let message_id = MessageId::new();
    transcript.messages.push(koru_ai_core::Message {
        id: message_id,
        chat_id: transcript.chat.id,
        ordinal: 0,
        role: ChatRole::Assistant,
        state: MessageState::Complete,
        markdown: REPLY.into(),
        origin_message_id: None,
        provider: None,
        requested_model: None,
        resolved_model: None,
        error_class: None,
        created_at: koru_ai_core::Timestamp::from_millis(1),
        completed_at: Some(koru_ai_core::Timestamp::from_millis(2)),
    });
    for ordinal in 0..paragraphs {
        transcript.blocks.push(koru_ai_core::MessageBlock {
            id: MessageBlockId::new(),
            message_id,
            ordinal: ordinal as u32,
            kind: koru_ai_core::MessageBlockKind::Paragraph,
            markdown: REPLY.into(),
            plain_text: REPLY.into(),
        });
    }
    surface.transcript = Some(transcript);
    surface.validated_ready = true;
    surface.messages_dirty = true;
    draw(&mut surface);
    surface.follow_tail = false;
    surface.conversation_scroll = 0.0;
    draw(&mut surface);
    surface
}

fn primary() -> ModifiersState {
    if cfg!(target_os = "macos") {
        ModifiersState::SUPER
    } else {
        ModifiersState::CONTROL
    }
}

fn type_text(surface: &mut ChatSurface, text: &str) {
    for ch in text.chars() {
        let s = ch.to_string();
        surface.key(
            &Key::Character(s.clone().into()),
            Some(&s),
            ModifiersState::empty(),
        );
    }
}

/// Case aside, as the words are written, and through a character whose
/// lower case is longer than itself.
#[test]
fn find_all_matches_case_aside_and_maps_back_to_the_words() {
    let hay = "Workspace, workspaces, WORKSPACE.";
    let found = find_all(hay, "workSPACE");
    assert_eq!(found.len(), 3);
    assert_eq!(&hay[found[0].clone()], "Workspace");
    assert_eq!(&hay[found[2].clone()], "WORKSPACE");
    assert!(find_all(hay, "").is_empty());
    // U+0130 lower-cases to two characters; the match still maps back.
    let turkish = "\u{130}stanbul and istanbul";
    let found = find_all(turkish, "stanbul");
    assert_eq!(found.len(), 2);
    assert_eq!(&turkish[found[0].clone()], "stanbul");
}

/// **Ctrl+F finds in the chat, as in a document** (Steven, 2026-11-26):
/// every match counted, Enter and Shift+Enter step and wrap, the current
/// match is brought into view, and Esc closes the bar.
#[test]
fn ctrl_f_finds_in_the_chat_steps_and_closes() {
    let mut surface = long_reply_surface(40);
    let f = Key::Character("f".into());
    assert!(surface.key(&f, Some("f"), primary()));
    assert!(surface.find.open && surface.find.focused);
    type_text(&mut surface, "WORKSPACE");
    assert_eq!(surface.find.matches.len(), 80, "two a paragraph");
    assert_eq!(surface.find.current, Some(0));
    draw(&mut surface);
    let top = surface.conversation_scroll;

    assert!(surface.key(&Key::Named(NamedKey::Enter), None, ModifiersState::empty()));
    assert_eq!(surface.find.current, Some(1));
    for _ in 0..2 {
        surface.key(&Key::Named(NamedKey::Enter), None, ModifiersState::SHIFT);
    }
    assert_eq!(surface.find.current, Some(79), "wrapped to the last");
    assert!(
        surface.conversation_scroll > top,
        "the last match is brought into view"
    );
    assert_eq!(surface.find_count_words(), "80 of 80");

    // A query found nowhere says so.
    type_text(&mut surface, "zzz");
    assert!(surface.find.matches.is_empty());
    assert_eq!(surface.find_count_words(), "No results");

    assert!(surface.key(&Key::Named(NamedKey::Escape), None, ModifiersState::empty()));
    assert!(!surface.find.open);
    assert!(surface.find.matches.is_empty());
}
