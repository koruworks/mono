// SPDX-License-Identifier: MPL-2.0

use koru_ai_core::{
    AiProviderId, Chat, ChatId, ChatRole, InferenceAttemptId, Message, MessageState,
    ModelSelection, ReasoningChoice, Timestamp, ToolActivity, ToolActivityStatus, ToolApproval,
};
use koru_ai_wire::{
    AI_STREAM_VERSION, ChatTranscript, PublicAiEvent, SendTurnAccepted, StreamEvent,
};
use winit::keyboard::{Key, ModifiersState, NamedKey};

use super::*;
use crate::reader::Update;
use crate::{ChatSurface, Focus};

const COMMENTARY: &str = "I'll look at the file.";
const ANSWER: &str = "Done: it works.";

fn transcript() -> ChatTranscript {
    let now = Timestamp::from_millis(1);
    let chat_id = ChatId::new();
    ChatTranscript {
        active_attempt: None,
        sources: Vec::new(),
        chat: Chat {
            id: chat_id,
            title: "Work".into(),
            private: false,
            current_model: ModelSelection {
                provider: AiProviderId::parse("agent-codex").unwrap(),
                requested_model: "default".into(),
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

fn message(chat: ChatId, role: ChatRole, state: MessageState, markdown: &str) -> Message {
    Message {
        id: MessageId::new(),
        chat_id: chat,
        ordinal: 0,
        role,
        state,
        markdown: markdown.into(),
        origin_message_id: None,
        provider: None,
        requested_model: None,
        resolved_model: None,
        error_class: None,
        created_at: Timestamp::from_millis(1_000),
        completed_at: (state != MessageState::Pending).then(|| Timestamp::from_millis(95_000)),
    }
}

fn row(
    chat: ChatId,
    reply: MessageId,
    tool_name: &str,
    label: Option<&str>,
    status: ToolActivityStatus,
    offset: Option<u32>,
) -> ToolActivity {
    ToolActivity {
        id: ToolInvocationId::new(),
        attempt_id: InferenceAttemptId::new(),
        chat_id: chat,
        assistant_message_id: reply,
        tool_name: tool_name.into(),
        read_only: false,
        status,
        approval: ToolApproval::NotRequired,
        proposed_at: Timestamp::from_millis(2_000),
        started_at: Some(Timestamp::from_millis(2_000)),
        completed_at: status.is_terminal().then(|| Timestamp::from_millis(3_000)),
        result_bytes: None,
        error_code: None,
        target_workspace_id: None,
        target_document_id: None,
        error_message: None,
        agent_label: label.map(str::to_owned),
        agent_summary: None,
        agent_input: None,
        agent_output: None,
        text_offset: offset,
        display_target: None,
        live: None,
        parent: None,
    }
}

/// A finished reply that read two files after saying what it would do,
/// with the commentary and the answer run together as an agent stores them.
pub(crate) fn finished(surface: &mut ChatSurface) -> (MessageId, [ToolInvocationId; 2]) {
    let mut transcript = transcript();
    let chat = transcript.chat.id;
    let question = message(
        chat,
        ChatRole::User,
        MessageState::Complete,
        "Does it work?",
    );
    let markdown = format!("{COMMENTARY}{ANSWER}");
    let reply = message(chat, ChatRole::Assistant, MessageState::Complete, &markdown);
    let offset = Some(COMMENTARY.len() as u32);
    let reads = [
        row(
            chat,
            reply.id,
            "agent.read",
            Some("Read a.rs"),
            ToolActivityStatus::Complete,
            offset,
        ),
        row(
            chat,
            reply.id,
            "agent.other",
            Some("Read b.rs"),
            ToolActivityStatus::Complete,
            offset,
        ),
    ];
    let ids = [reads[0].id, reads[1].id];
    transcript.blocks = koru_ai_core::finalize_markdown(reply.id, &markdown);
    transcript.tool_activities.extend(reads);
    let id = reply.id;
    transcript.messages = vec![question, reply];
    surface.transcript = Some(transcript);
    (id, ids)
}

fn rebuild(surface: &mut ChatSurface) {
    let width = surface.conversation_rect().w;
    surface.rebuild_messages(width);
}

fn layout_of(surface: &ChatSurface, id: MessageId) -> &crate::MessageLayout {
    surface
        .message_layouts
        .iter()
        .find(|message| message.id == Some(id))
        .unwrap()
}

#[test]
fn a_finished_reply_folds_its_work_and_keeps_its_answer() {
    let mut surface = ChatSurface::new();
    let (reply, _) = finished(&mut surface);
    rebuild(&mut surface);

    assert_eq!(surface.work_layouts.len(), 1);
    let work = &surface.work_layouts[0];
    assert!(!work.live);
    assert!(!work.open, "folded by default");
    assert!(work.lines.is_empty());
    let answer = layout_of(&surface, reply);
    assert!(work.top < answer.top);
    // The answer is what followed the last call; the commentary is folded.
    assert_eq!(
        answer
            .blocks
            .iter()
            .map(|block| block.markdown.as_str())
            .collect::<Vec<_>>(),
        [ANSWER]
    );
    assert_eq!(
        tool_groups::header(false, 94_000, Lang::En),
        "Worked for 1m 34s"
    );
}

#[test]
fn the_header_opens_the_commentary_and_the_steps_by_click_and_by_key() {
    let mut surface = ChatSurface::new();
    let (reply, [first, _]) = finished(&mut surface);
    rebuild(&mut surface);
    let area = surface.conversation_rect();
    let top = surface.work_layouts[0].top;

    assert!(surface.mouse_down(area.x + 20.0, area.y + top + 8.0));
    assert!(surface.opened_work.contains(&reply));
    assert_eq!(surface.focus, Focus::Work(reply));
    rebuild(&mut surface);
    let work = &surface.work_layouts[0];
    assert!(work.open);
    // What the agent said, in the text color, then one line for both reads.
    assert_eq!(work.lines.len(), 2);
    assert!(work.lines[0].said);
    assert_eq!(work.lines[1].hit, Some(WorkHit::Group(reply, 0)));

    // The group opens to a line per call, and a call to its detail.
    surface.toggle_work(WorkHit::Group(reply, 0));
    rebuild(&mut surface);
    assert_eq!(surface.work_layouts[0].lines.len(), 4);
    assert_eq!(
        surface.work_layouts[0].lines[2].hit,
        Some(WorkHit::Call(first))
    );
    surface.toggle_work(WorkHit::Call(first));
    rebuild(&mut surface);
    // Its detail: the file it read, and its status line.
    assert_eq!(surface.work_layouts[0].lines.len(), 6);
    assert!(
        surface.work_layouts[0].lines[3..5]
            .iter()
            .all(|line| line.ink.is_some())
    );

    // Enter on the focused header folds it again.
    assert!(surface.key(&Key::Named(NamedKey::Enter), None, ModifiersState::empty()));
    assert!(!surface.opened_work.contains(&reply));
    rebuild(&mut surface);
    assert!(surface.work_layouts[0].lines.is_empty());
}

fn output_surface(output: &str) -> (ChatSurface, MessageId, ToolInvocationId) {
    let mut surface = ChatSurface::new();
    let (reply, [call, _]) = finished(&mut surface);
    let rows = &mut surface.transcript.as_mut().unwrap().tool_activities;
    rows.truncate(1);
    rows[0].tool_name = "agent.other".into();
    rows[0].agent_label = Some("search_tool".into());
    rows[0].agent_output = Some(output.into());
    surface.opened_work.insert(reply);
    surface.opened_step_groups.insert((reply, 0));
    surface.opened_calls.insert(call);
    rebuild(&mut surface);
    (surface, reply, call)
}

#[test]
fn the_copy_button_shares_the_open_call_row_and_copies_its_whole_folded_value() {
    let output = serde_json::to_string(&(0..40).collect::<Vec<_>>()).unwrap();
    let (mut surface, _, call) = output_surface(&output);
    for width in [180.0, 640.0] {
        surface.rebuild_messages(width);
        let work = &surface.work_layouts[0];
        let line = work
            .lines
            .iter()
            .find(|line| line.hit == Some(WorkHit::Call(call)))
            .unwrap();
        let origin = (40.0, 60.0);
        let row = line.rect(origin.0, origin.1, width);
        let copy = line.copy_button(origin.0, origin.1, width).unwrap().rect();
        assert!(copy.x >= row.x && copy.x + copy.w <= row.x + row.w);
        assert!(copy.y >= row.y && copy.y + copy.h <= row.y + row.h);
        assert!(line.layout.width() + CARET + COPY_GAP + copy.w <= row.w + 1.0);
        assert!(
            work.lines
                .iter()
                .any(|line| line.hit == Some(WorkHit::Toggle(call)))
        );
        assert_eq!(
            hit(
                work,
                origin.0,
                origin.1,
                width,
                copy.x + copy.w / 2.0,
                copy.y + copy.h / 2.0
            ),
            Some(WorkHit::CopyOutput(call))
        );
        assert_eq!(
            hit(
                work,
                origin.0,
                origin.1,
                width,
                row.x + 1.0,
                row.y + row.h / 2.0
            ),
            Some(WorkHit::Call(call))
        );
    }
    crate::tests::COPIED.with(|copied| copied.borrow_mut().clear());
    surface.messages_dirty = false;
    assert!(surface.toggle_work(WorkHit::CopyOutput(call)));
    crate::tests::COPIED.with(|copied| assert_eq!(*copied.borrow(), [output.clone()]));
    assert!(
        !surface.messages_dirty,
        "copy does not reflow the transcript"
    );
    assert!(surface.opened_calls.contains(&call));
    assert!(!surface.expanded_outputs.contains(&call));

    surface.toggle_work(WorkHit::Call(call));
    rebuild(&mut surface);
    assert!(
        surface.work_layouts[0]
            .lines
            .iter()
            .all(|line| line.copy_output.is_none())
    );
    assert!(!surface.copy_tool_output(ToolInvocationId::new()));
}

#[test]
fn keyboard_reaches_copy_after_the_call_and_activates_the_same_value() {
    let output = r#"{"tools":["first","second"]}"#;
    let (mut surface, reply, call) = output_surface(output);
    surface.opened_work.clear();
    surface.opened_calls.clear();
    surface.opened_step_groups.clear();
    surface.messages_dirty = true;
    surface.focus = Focus::Composer;
    let tab = Key::Named(NamedKey::Tab);
    let enter = Key::Named(NamedKey::Enter);
    assert!(surface.key(&tab, None, ModifiersState::SHIFT));
    assert_eq!(surface.work_focus(), Some(WorkHit::Header(reply)));
    assert!(surface.key(&enter, None, ModifiersState::empty()));
    assert!(surface.key(&tab, None, ModifiersState::empty()));
    assert_eq!(surface.work_focus(), Some(WorkHit::Group(reply, 0)));
    assert!(surface.key(&enter, None, ModifiersState::empty()));
    assert!(surface.key(&tab, None, ModifiersState::empty()));
    assert_eq!(surface.work_focus(), Some(WorkHit::Call(call)));
    assert!(surface.key(&enter, None, ModifiersState::empty()));
    assert!(surface.key(&tab, None, ModifiersState::empty()));
    assert_eq!(surface.work_focus(), Some(WorkHit::CopyOutput(call)));
    crate::tests::COPIED.with(|copied| copied.borrow_mut().clear());
    assert!(surface.key(&enter, None, ModifiersState::empty()));
    crate::tests::COPIED.with(|copied| assert_eq!(*copied.borrow(), [output]));
    assert!(surface.key(&tab, None, ModifiersState::SHIFT));
    assert_eq!(surface.work_focus(), Some(WorkHit::Call(call)));
    assert!(surface.key(&Key::Named(NamedKey::Escape), None, ModifiersState::empty()));
    assert_eq!(surface.focus, Focus::Composer);
}

#[test]
fn calls_without_output_have_no_copy_action() {
    for output in ["", "  \n"] {
        let (surface, _, _) = output_surface(output);
        assert!(
            surface.work_layouts[0]
                .lines
                .iter()
                .all(|line| line.copy_output.is_none())
        );
    }
}

#[test]
fn the_shared_copy_button_is_recorded_inside_its_call_row() {
    let (mut surface, _, call) = output_surface(r#"{"tools":["one"]}"#);
    let work = &surface.work_layouts[0];
    let at = Rect::new(40.0, 60.0, 320.0, work.height);
    let frame =
        koru_draw::inspect::Frame::begin(1, Affine::IDENTITY, scene::rect(0.0, 0.0, 500.0, 1000.0));
    draw(
        &mut Scene::new(),
        Affine::IDENTITY,
        &mut surface.engine,
        Lang::En,
        work,
        at,
        None,
        Some(WorkHit::CopyOutput(call)),
        100_000,
        "",
        None,
        None,
        &mut |_, _, _, _| {},
    );
    let recorded = frame.finish();
    let (copy_index, copy) = recorded
        .records
        .iter()
        .enumerate()
        .find(|(_, record)| record.name == "Copy tool output")
        .unwrap();
    let row = &recorded.records[copy.parent.expect("copy belongs to its row")];
    assert_eq!(row.name, "Tool call row");
    assert!(copy.bounds[0] >= row.bounds[0] && copy.bounds[2] <= row.bounds[2]);
    assert!(copy.bounds[1] >= row.bounds[1] && copy.bounds[3] <= row.bounds[3]);
    assert!(
        copy.properties
            .iter()
            .any(|property| property.name == "slot" && property.value == "S7")
    );
    assert!(
        recorded
            .records
            .iter()
            .any(|record| record.parent == Some(copy_index) && record.name == "KoruIconButton")
    );
}

#[test]
fn a_running_reply_shows_what_it_said_and_the_call_it_is_making() {
    let mut surface = ChatSurface::new();
    let transcript = transcript();
    let chat = transcript.chat.id;
    surface.transcript = Some(transcript);
    let reply = MessageId::new();
    surface.pending_user = Some("Does it work?".into());
    surface.pending_assistant_message_id = Some(reply);
    surface.live_turn_started_ms = Some(Timestamp::now().millis());
    surface.draft = "Let me check.".into();
    // The row arrives without a stored offset: the surface notes the draft.
    surface.upsert_tool_activity(row(
        chat,
        reply,
        "agent.tool",
        Some("Read big.log"),
        ToolActivityStatus::Running,
        None,
    ));
    surface.draft.push_str("Still reading.");
    rebuild(&mut surface);

    assert_eq!(surface.work_layouts.len(), 1);
    let work = &surface.work_layouts[0];
    assert!(work.live && work.open, "a running reply is always shown");
    assert_eq!(work.lines.len(), 2);
    assert!(work.lines[0].said);
    assert_eq!(work.lines[1].hit, Some(WorkHit::Group(reply, 0)));
    assert_eq!(layout_of(&surface, reply).display, "Still reading.");
    // The header ticks on the surface's own maintenance deadline.
    assert!(surface.work_tick_deadline().is_some());
    let group = tool_groups::group_steps(
        &[&surface.transcript.as_ref().unwrap().tool_activities[0]],
        |_| None,
    );
    assert_eq!(
        tool_groups::group_line(&group[0], Lang::En),
        "Reading… big.log"
    );
}

/// D17: while a reply runs, every step is one line — what it did or is
/// doing — and nothing opens on its own, however many calls come; a call
/// the person opens shows its detail, live, and the rest stay shut.
#[test]
fn live_steps_stay_one_line_until_opened() {
    let mut surface = ChatSurface::new();
    let transcript = transcript();
    let chat = transcript.chat.id;
    surface.transcript = Some(transcript);
    let reply = MessageId::new();
    surface.pending_user = Some("Does it build?".into());
    surface.pending_assistant_message_id = Some(reply);
    surface.live_turn_started_ms = Some(Timestamp::now().millis());
    surface.draft = "Checking.".into();
    let mut calls = Vec::new();
    for (status, label) in [
        (ToolActivityStatus::Complete, "cargo build"),
        (ToolActivityStatus::Complete, "cargo clippy"),
        (ToolActivityStatus::Running, "cargo test"),
    ] {
        let mut call = row(chat, reply, "agent.command", Some(label), status, None);
        call.agent_output = Some("```console\nok\n```".into());
        calls.push(call.id);
        surface.upsert_tool_activity(call);
    }
    rebuild(&mut surface);
    let work = &surface.work_layouts[0];
    assert!(work.live);
    assert_eq!(work.lines.len(), 2, "what it said, then one step line");
    assert_eq!(work.lines[1].hit, Some(WorkHit::Group(reply, 0)));
    assert_eq!(work.lines[1].caret, Some(false));
    assert!(
        work.lines.iter().all(|line| line.ink.is_none()),
        "no detail"
    );

    // Opening is the person's: the group, then one call.
    surface.toggle_work(WorkHit::Group(reply, 0));
    surface.toggle_work(WorkHit::Call(calls[2]));
    rebuild(&mut surface);
    let work = &surface.work_layouts[0];
    let call_lines = work
        .lines
        .iter()
        .filter(|line| matches!(line.hit, Some(WorkHit::Call(_))))
        .count();
    assert_eq!(call_lines, 3);
    let details = work.lines.iter().filter(|line| line.ink.is_some()).count();
    assert!(details > 0, "the opened call shows its detail");
    // Laid out once: the same rebuild reuses the same layout.
    let first = Rc::clone(&work.lines.iter().find(|line| line.panel).unwrap().layout);
    surface.draft.push_str(" Still checking.");
    rebuild(&mut surface);
    let again = &surface.work_layouts[0]
        .lines
        .iter()
        .find(|line| line.panel)
        .unwrap()
        .layout;
    assert!(
        Rc::ptr_eq(&first, again),
        "the detail is not laid out again"
    );
}

fn event(event: PublicAiEvent) -> Update {
    Update::Event(StreamEvent {
        version: AI_STREAM_VERSION,
        sequence: 1,
        event,
    })
}

const SAID: &str = "I'll search for today's top US news.";
const BETWEEN: &str = "Three wires have it. Reading them.";
const NEWS: &str = "# Top US News\n\n**1. Election eve**";

/// A reply streamed as the service sends it: words, a search, more words,
/// a read, then the answer — every call over before the answer starts.
/// With `side_failure`, a command alongside the turn fails halfway through,
/// and the stream runs on: the failure is not the reply's end.
fn stream_news(surface: &mut ChatSurface, side_failure: bool) -> MessageId {
    let transcript = transcript();
    let chat = transcript.chat.id;
    surface.transcript = Some(transcript);
    surface.pending_user = Some("Today's top US news?".into());
    let reply = MessageId::new();
    let attempt_id = InferenceAttemptId::new();
    surface.apply_update(Update::Accepted(SendTurnAccepted {
        attempt_id,
        user_message_id: MessageId::new(),
        assistant_message_id: reply,
        replayed: false,
    }));
    let say = |surface: &mut ChatSurface, text: &str| {
        surface.apply_update(event(PublicAiEvent::TextDelta {
            attempt_id,
            text: text.into(),
            at: Timestamp::from_millis(2_000),
        }));
    };
    let call = |surface: &mut ChatSurface, tool: &str, label: &str| {
        let running = row(
            chat,
            reply,
            tool,
            Some(label),
            ToolActivityStatus::Running,
            None,
        );
        let mut done = running.clone();
        done.status = ToolActivityStatus::Complete;
        done.completed_at = Some(Timestamp::from_millis(3_000));
        for activity in [running, done] {
            surface.apply_update(event(PublicAiEvent::ToolActivity {
                attempt_id,
                activity,
            }));
        }
    };
    say(surface, SAID);
    call(surface, "agent.search", "Search the web");
    if side_failure {
        surface.apply_update(Update::Failure("Could not rename the chat.".into()));
    }
    say(surface, BETWEEN);
    call(surface, "agent.read", "Read the wire");
    say(surface, NEWS);
    rebuild(surface);
    reply
}

#[test]
fn a_running_reply_with_its_calls_done_is_still_working_above_its_answer() {
    for side_failure in [false, true] {
        let mut surface = ChatSurface::new();
        let reply = stream_news(&mut surface, side_failure);

        assert_eq!(
            surface.work_layouts.len(),
            1,
            "side_failure: {side_failure}"
        );
        let work = &surface.work_layouts[0];
        assert_eq!(work.message, reply);
        // Every call has ended, the reply has not: still *Working for …*.
        assert!(work.live, "side_failure: {side_failure}");
        assert!(tool_groups::header(work.live, 27_000, Lang::En).starts_with("Working for"));
        let answer = layout_of(&surface, reply);
        assert!(
            work.top + work.height <= answer.top,
            "side_failure: {side_failure}"
        );
        // What it said before and between its calls is the work's; what
        // followed the last call is the answer.
        let said = work.lines.iter().filter(|line| line.said).count();
        assert_eq!(said, 2, "side_failure: {side_failure}");
        assert_eq!(answer.display, NEWS, "side_failure: {side_failure}");
    }
}

#[test]
fn a_pending_permission_request_is_never_folded() {
    let mut surface = ChatSurface::new();
    let (reply, _) = finished(&mut surface);
    let transcript = surface.transcript.as_mut().unwrap();
    let chat = transcript.chat.id;
    let mut ask = row(
        chat,
        reply,
        "agent.approval",
        None,
        ToolActivityStatus::ApprovalRequired,
        Some(0),
    );
    ask.approval = ToolApproval::Pending;
    ask.completed_at = None;
    ask.started_at = None;
    ask.agent_summary = Some("Run `cargo test`?".into());
    transcript.tool_activities.push(ask);
    rebuild(&mut surface);

    assert!(!surface.work_layouts[0].open);
    assert_eq!(surface.tool_activity_layouts.len(), 1, "the card stays");
    let card = &surface.tool_activity_layouts[0];
    assert!(surface.work_layouts[0].top < card.top);
    assert!(card.top < layout_of(&surface, reply).top);
}

#[test]
fn a_reply_without_tools_reads_as_before() {
    let mut surface = ChatSurface::new();
    let mut transcript = transcript();
    let chat = transcript.chat.id;
    let reply = message(chat, ChatRole::Assistant, MessageState::Complete, ANSWER);
    let id = reply.id;
    transcript.blocks = koru_ai_core::finalize_markdown(id, ANSWER);
    transcript.messages = vec![reply];
    surface.transcript = Some(transcript);
    rebuild(&mut surface);

    assert!(surface.work_layouts.is_empty());
    assert!(surface.tool_activity_layouts.is_empty());
    let answer = layout_of(&surface, id);
    assert_eq!(answer.display, ANSWER);
    assert_eq!(answer.blocks.len(), 1);
    assert!(surface.work_tick_deadline().is_none());
}

#[test]
fn a_reply_from_before_offsets_folds_only_its_steps() {
    let mut surface = ChatSurface::new();
    let mut transcript = transcript();
    let chat = transcript.chat.id;
    let markdown = format!("{COMMENTARY}{ANSWER}");
    let reply = message(chat, ChatRole::Assistant, MessageState::Complete, &markdown);
    let id = reply.id;
    transcript.tool_activities.push(row(
        chat,
        id,
        "agent.command",
        None,
        ToolActivityStatus::Complete,
        None,
    ));
    transcript.messages = vec![reply];
    surface.transcript = Some(transcript);
    rebuild(&mut surface);

    assert_eq!(surface.work_layouts.len(), 1);
    assert_eq!(layout_of(&surface, id).display, markdown);
}

/// **A picture a call read, in its opened detail** (D38): asked of the
/// image cache only once the call is opened — a running one too — by its
/// path read against the chat's working folder; drawn once it has loaded,
/// fitted to the column and no taller than a reply's picture; and, when the
/// file cannot be read (as under test, where nothing is), not drawn at all.
#[test]
fn a_read_picture_is_drawn_in_its_opened_detail_and_a_missing_one_is_not() {
    let mut surface = ChatSurface::new();
    let mut transcript = transcript();
    let folder = std::env::temp_dir().join("koru-d38");
    transcript.chat.agent_working_folder = Some(folder.to_string_lossy().into_owned());
    let chat = transcript.chat.id;
    surface.transcript = Some(transcript);
    let reply = MessageId::new();
    surface.pending_user = Some("What is in the picture?".into());
    surface.pending_assistant_message_id = Some(reply);
    surface.live_turn_started_ms = Some(Timestamp::now().millis());
    surface.draft = "Looking.".into();
    let mut claude = row(
        chat,
        reply,
        "agent.read",
        Some("Read shots/apple.png"),
        ToolActivityStatus::Running,
        None,
    );
    claude.agent_input = Some(r#"{"file_path":"shots/apple.png"}"#.into());
    let call = claude.id;
    surface.upsert_tool_activity(claude);
    rebuild(&mut surface);
    assert!(
        surface.images.is_empty(),
        "nothing is read for a closed step"
    );

    surface.toggle_work(WorkHit::Group(reply, 0));
    surface.toggle_work(WorkHit::Call(call));
    rebuild(&mut surface);
    let key = folder
        .join("shots/apple.png")
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        surface.images.get(&key).map(crate::ImageLoad::progress),
        Some(crate::tool_output::picture::Loaded::Failed),
        "asked for once opened, against the working folder; not read under test"
    );
    let work = &surface.work_layouts[0];
    assert!(
        work.lines.iter().any(|line| line.ink.is_some()),
        "the detail"
    );
    assert!(work.lines.iter().all(|line| line.picture.is_none()));

    // The same picture, loaded: it takes its place in the detail.
    let mut png = Vec::new();
    image::RgbaImage::from_pixel(800, 400, image::Rgba([200, 30, 30, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let loaded = crate::decode_image(&png).expect("a PNG decodes");
    assert!(crate::decode_image(b"not a picture").is_err());
    surface.images.get_mut(&key).unwrap().ready = Some(loaded);
    rebuild(&mut surface);
    let work = &surface.work_layouts[0];
    let shown = work
        .lines
        .iter()
        .filter_map(|line| line.picture.as_ref())
        .collect::<Vec<_>>();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].key, key);
    assert!(shown[0].width <= 800.0 && shown[0].height <= crate::layout_cache::IMAGE_BOX_H);
    assert!(
        (shown[0].height - shown[0].width / 2.0).abs() < 0.01,
        "its shape kept"
    );
}
