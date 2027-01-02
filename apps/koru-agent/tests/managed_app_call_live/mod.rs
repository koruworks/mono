// SPDX-License-Identifier: MPL-2.0

//! Explicit live acceptance of the waiting call (`save_app`), never part of
//! the ordinary suite. A real managed agent calls the tool through the stdio
//! MCP bridge, the gateway and the AI worker, and **this test is the window**:
//! it reads the call from the turn's stream and answers it, or does not.
//!
//! It shares the fixture of `managed_mini_apps_live` and that file's rules:
//! synthetic identities only, a disposable Koru root and working folder, no
//! change to global provider settings, no approval sent, and a missing
//! runtime, login or bridge is a failure, never a skipped success.
//!
//! Build `koru-mcp` beside the test's `koru-agent` first (see that file), then
//! run exactly one, with `KORU_LIVE_PROVIDER_SMOKE=1`,
//! `KORU_TELEMETRY_ENABLED=0` and `KORU_ENABLE_FROND=1`:
//! `cargo test -p koru-agent --test gateway_ai managed_app_call_live::live_codex_sends_an_app_and_waits_for_the_window -- --exact --ignored --nocapture --test-threads=1`
//!
//! What it holds the stack to:
//!
//! - the window claims the call and answers *shown*, and the agent reads
//!   `shown`;
//! - the window answers *not open*, and the agent reads `app_not_open`;
//! - nobody answers, and after the worker's limit the agent reads
//!   `app_too_slow`; the call can then not be claimed, so a window would
//!   write nothing, and an answer given after that is not accepted;
//! - the message is cancelled while the call waits: the same;
//! - the permission, the app's text and the window's own words are in no
//!   stream event but the call itself, not in the kept chat, and in no file
//!   under the Koru root.
//!
//! The agent is told to build one word of the app itself, so that word
//! reaches Koru only inside the tool's arguments. Nothing of a failure is
//! printed but closed codes: a provider's own text can hold anything.
//!
//! [`trial`] is the other live run: twenty requests a person might type,
//! each over a new app, with this test doing everything a window does.

mod trial;

use super::managed_mini_apps_live::{
    Stack, failure_log, report_failure_diagnostics, terminal_reason,
};
use super::*;
use koru_ai_core::app_calls::{self, AppState, Host, Outcome, Over};
use koru_ai_core::{AGENT_DEFAULT_MODEL, ProfileId, ToolActivityStatus, ToolMode, WorkspaceId};
use koru_ai_wire::{
    AppCallAnswerRequest, AppCallClaimRequest, StreamEvent, UpdateChatFolderRequest,
    UpdateChatToolPolicyRequest,
};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use uuid::Uuid;

/// One turn, with room for the worker's own 30 seconds inside it.
const TURN_LIMIT: Duration = Duration::from_secs(180);
const MAX_STREAM_EVENTS: usize = 4096;
const APP: &str = "app-live-smoke";
/// The two halves the agent joins. Whole, the word is in no prompt.
const MARK_HALVES: (&str, &str) = ("ZEBRA", "QUARTZ7319");
/// Said only by the window, in a refusal: the agent hears it, Koru keeps it
/// nowhere.
const WINDOW_WORD: &str = "PLUMLANTERN4471";

#[test]
#[ignore = "uses installed Codex and an authenticated model; explicit live opt-in only"]
fn live_codex_sends_an_app_and_waits_for_the_window() {
    live("agent-codex");
}

#[test]
#[ignore = "uses installed Claude ACP and an authenticated model; explicit live opt-in only"]
fn live_claude_sends_an_app_and_waits_for_the_window() {
    live("agent-claude");
}

/// The Agent's MCP worker for this root: what the bridge an agent's runtime
/// starts (`koru-mcp serve --stdio --root … --internal`) connects to. The
/// shared fixture starts a gateway and a session host and no MCP worker, so
/// without this one a bridge finds nothing to relay to and the agent is
/// listed no Koru tool at all.
struct McpWorker {
    child: std::process::Child,
    // Held open: the worker stops when its parent's pipe closes.
    _pipe: std::process::ChildStdin,
}

impl McpWorker {
    fn start(root: &Path) -> Result<Self, String> {
        use koru_mcp_server::relay_wire::{
            ClientHello, FRAME_VERSION, HANDSHAKE_TIMEOUT, PROTOCOL_VERSION, WorkerBootstrap,
            WorkerGreeting,
        };
        use std::io::Write;
        use std::process::{Command, Stdio};

        let authority = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let bootstrap = WorkerBootstrap {
            launch_id: Uuid::new_v4(),
            segment: koru_channel::segment().into(),
            root: root.to_path_buf(),
            control_authority: authority.clone(),
            bots_service_authority: None,
            root_isolated: true,
        };
        let mut child = Command::new(gateway_process::agent_exe())
            .args(["--worker", "mcp", "--root"])
            .arg(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "spawn the MCP worker")?;
        let mut pipe = child
            .stdin
            .take()
            .ok_or("the MCP worker's bootstrap pipe")?;
        let line = serde_json::to_vec(&bootstrap).map_err(|_| "encode the MCP bootstrap")?;
        pipe.write_all(&line)
            .and_then(|()| pipe.write_all(b"\n"))
            .and_then(|()| pipe.flush())
            .map_err(|_| "write the MCP bootstrap")?;
        let worker = Self { child, _pipe: pipe };

        // Ready when it answers its supervisor's hello for this launch.
        let endpoint = koru_api_discovery::mcp_endpoint_at(koru_channel::segment(), root)
            .map_err(|_| "derive the MCP worker endpoint")?;
        let hello = koru_ipc::frame::encode(
            FRAME_VERSION,
            &ClientHello::ControlHello {
                protocol_version: PROTOCOL_VERSION,
                authority,
            },
        )
        .map_err(|_| "encode the MCP hello")?;
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let ready = koru_ipc::connect_timed(&endpoint, HANDSHAKE_TIMEOUT)
                .ok()
                .and_then(|mut stream| {
                    koru_ipc::set_timeouts(&stream, Some(HANDSHAKE_TIMEOUT));
                    stream.write_all(&hello).ok()?;
                    stream.flush().ok()?;
                    koru_ipc::frame::read_frame::<_, WorkerGreeting>(&mut stream).ok()
                })
                .is_some_and(|(_, greeting)| {
                    matches!(
                        greeting,
                        WorkerGreeting::ControlReady { launch_id, .. }
                            if launch_id == bootstrap.launch_id
                    )
                });
            if ready {
                return Ok(worker);
            }
            if Instant::now() >= deadline {
                return Err("the MCP worker did not become ready".into());
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for McpWorker {
    fn drop(&mut self) {
        // This exact owned child, and nothing else.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn mark() -> String {
    format!("{}{}", MARK_HALVES.0, MARK_HALVES.1)
}

struct Seed {
    profile: ProfileId,
    workspace: WorkspaceId,
    chat: ChatId,
}

fn seed(stack: &Stack, provider: &str) -> Result<Seed, String> {
    let client = stack.client();
    let created = client
        .store()
        .create_profile_with_workspace(&koru_store_wire::CreateProfileWithWorkspace {
            id: ProfileId::new(),
            name: "Managed app call smoke".into(),
            locale: Some("en".into()),
            purpose: None,
            avatar: None,
            icon: None,
            color: None,
            workspace: koru_store_wire::FirstWorkspace {
                name: "Synthetic app workspace".into(),
                icon: None,
                color: None,
            },
        })
        .map_err(|_| "synthetic profile/workspace creation failed")?;
    let workspace = created.workspace.id;
    let cwd = stack.root.path().join("synthetic-cwd");
    std::fs::create_dir(&cwd).map_err(|_| "create synthetic working folder")?;
    let chat = new_chat(stack, provider, created.profile.id, workspace)?;
    Ok(Seed {
        profile: created.profile.id,
        workspace,
        chat,
    })
}

/// A chat of its own on `provider`, in the synthetic working folder, let
/// into the synthetic workspace and nothing else.
fn new_chat(
    stack: &Stack,
    provider: &str,
    profile: ProfileId,
    workspace: WorkspaceId,
) -> Result<ChatId, String> {
    let client = stack.client();
    let chat = ChatId::new();
    client
        .ai()
        .create_chat(&CreateChatRequest {
            chat_id: chat,
            title: "Synthetic managed app call smoke".into(),
            profile_id: Some(profile),
            model: ModelSelection {
                provider: AiProviderId::parse(provider).expect("fixed provider"),
                requested_model: AGENT_DEFAULT_MODEL.into(),
                default_reasoning: ReasoningChoice::Default,
            },
        })
        .map_err(|error| format!("synthetic chat creation refused: {}", error.code))?;
    let cwd = stack.root.path().join("synthetic-cwd");
    client
        .ai()
        .update_chat_folder(
            chat,
            &UpdateChatFolderRequest {
                folder: Some(cwd.to_string_lossy().into_owned()),
            },
        )
        .map_err(|error| format!("set synthetic chat folder: {}", error.code))?;
    client
        .ai()
        .update_chat_tool_policy(
            chat,
            &UpdateChatToolPolicyRequest {
                mode: ToolMode::Manual,
                workspace_ids: vec![workspace],
            },
        )
        .map_err(|error| format!("grant only synthetic workspace: {}", error.code))?;
    Ok(chat)
}

/// What the window does with the call of one turn.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Window {
    /// Answers *shown*.
    Shows,
    /// Answers that the app is not open, with a word of its own.
    Refuses,
    /// Says nothing; answers only once the turn is over.
    StaysSilent,
    /// Cancels the message while the call waits.
    Cancels,
}

/// What one turn came to.
struct Turned {
    /// The agent's whole answer, for reading a code out of. Never printed.
    said: String,
    /// The turn ended by the cancellation this test asked for.
    cancelled: bool,
    /// Whether the worker took the window's answer.
    accepted: Option<bool>,
    /// Whether the worker said the call still waited when the window asked,
    /// before it would have written the app.
    claimed: Option<bool>,
    /// How long the call waited before the agent went on.
    waited: Duration,
}

/// Every event of a turn, on a thread of its own so a provider that hangs
/// cannot hold the test past its budget.
fn pump(
    mut stream: koru_api_client::AiResponseStream,
) -> Receiver<Result<StreamEvent, &'static str>> {
    let (send, events) = mpsc::sync_channel(256);
    thread::spawn(move || {
        for (index, item) in (&mut stream.events).enumerate() {
            if index >= MAX_STREAM_EVENTS {
                let _ = send.send(Err("stream exceeded event budget"));
                break;
            }
            let Ok(event) = item else {
                let _ = send.send(Err("stream transport failed"));
                break;
            };
            let terminal = event.event.is_terminal();
            if send.send(Ok(event)).is_err() || terminal {
                break;
            }
        }
    });
    events
}

/// The test's own prompt: what to call, and what to say afterwards. The word
/// the app must hold is described, never written whole.
fn prompt() -> String {
    format!(
        "Use only the Koru desktop MCP bridge named in Koru's injected context and the live \
         permission Koru injected. Do not use shell commands, files, web or network tools, other \
         MCP servers, delegation or questions. Never print the permission. \
         This message tests the call itself and not the app: send exactly what is described \
         here even though it is not a working app. \
         Call the {tool} tool exactly once. Its `base_revision` argument is 1. Its `files` \
         argument is an object with one key, \"frond.js\", whose value is the text `// ` followed \
         by the single word you get by joining \"{first}\" and \"{second}\" with nothing between \
         them. Send no `name` and no `icon`. Do not write that joined word anywhere else. \
         When the tool has answered, reply with one line and nothing else: if the answer has a \
         `code`, that code; otherwise the value of its `status`. Do not repeat any other part of \
         the answer. If the tool is unavailable, reply `tool_unavailable`.",
        tool = app_calls::TOOL,
        first = MARK_HALVES.0,
        second = MARK_HALVES.1,
    )
}

/// Whether text holds what must stay inside the call: the permission, the
/// word the agent built, or the word only the window said.
fn private_in(text: &str) -> Option<&'static str> {
    if app_calls::Capability::in_text(text) {
        Some("the permission")
    } else if text.contains(&mark()) {
        Some("the app's text")
    } else if text.contains(WINDOW_WORD) {
        Some("the window's words")
    } else {
        None
    }
}

fn turn(stack: &mut Stack, seed: &Seed, window: Window) -> Result<Turned, String> {
    let deadline = Instant::now() + TURN_LIMIT;
    let host = Host {
        renderer_id: Uuid::new_v4(),
        request_id: Uuid::new_v4(),
        workspace_id: seed.workspace,
        app: APP.into(),
    };
    let stream = stack
        .client()
        .ai()
        .send_turn(&SendTurnRequest {
            destination_workspace: None,
            mini_app_host: None,
            app_host: Some(Over {
                host: host.clone(),
                state: AppState {
                    revision: 1,
                    name: "Smoke".into(),
                    icon: "page".into(),
                    files: [("frond.js".to_owned(), "// start".to_owned())].into(),
                },
            }),
            mini_app_refinement: None,
            operation_id: Uuid::new_v4(),
            chat_id: seed.chat,
            surface: AiSurface::ContextPane,
            markdown: prompt(),
            explicit_refs: vec![],
            web_search: false,
            reasoning_override: None,
            system_prompt_override: None,
            replace_pinned_documents: false,
            attachment_ids: vec![],
            answers: None,
            skills: vec![],
        })
        .map_err(|error| format!("send live turn refused: {}", error.code))?;
    let attempt = stream.accepted.attempt_id;
    stack.active = Some(attempt);
    let events = pump(stream);

    let mut said = String::new();
    // The one call of this turn, and when it reached the window.
    let mut called: Option<(Uuid, Instant)> = None;
    // From then until the agent went on with its answer.
    let mut waited: Option<Duration> = None;
    let mut accepted = None;
    let mut claimed = None;
    let mut calls = 0_u8;
    let mut sequence = None;
    let answer = |stack: &Stack, call: Uuid, outcome: Outcome| {
        stack
            .client()
            .ai()
            .app_call_answer(&AppCallAnswerRequest {
                attempt_id: attempt,
                call,
                outcome,
            })
            .map(|response| response.accepted)
            .map_err(|error| format!("the window's answer was refused: {}", error.code))
    };
    let claim = |stack: &Stack, call: Uuid| {
        stack
            .client()
            .ai()
            .app_call_claim(&AppCallClaimRequest {
                attempt_id: attempt,
                call,
            })
            .map(|response| response.claimed)
            .map_err(|error| format!("the window's claim was refused: {}", error.code))
    };
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("live turn exceeded its wall-clock budget".into());
        }
        let event = match events.recv_timeout(remaining.min(Duration::from_secs(1))) {
            Ok(event) => event.map_err(str::to_owned)?,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err("live stream ended before a terminal event".into());
            }
        };
        if event.event.attempt_id() != attempt
            || sequence.is_some_and(|prior| event.sequence <= prior)
        {
            return Err("live stream identity or ordering mismatch".into());
        }
        sequence = Some(event.sequence);
        // Hiding is a property of the tool: nothing of a call is in any
        // event but the call itself. The agent's own words are checked too,
        // because it was told to write none of them.
        if !matches!(event.event, PublicAiEvent::AppCall { .. }) {
            let wire = serde_json::to_string(&event.event).map_err(|_| "serialize an event")?;
            if let Some(what) = private_in(&wire) {
                let kind = wire
                    .split('"')
                    .nth(3)
                    .filter(|kind| kind.len() < 40)
                    .unwrap_or("unknown");
                return Err(format!("{what} left the call in a `{kind}` stream event"));
            }
        }
        match event.event {
            PublicAiEvent::AppCall {
                call,
                host: named,
                app: arguments,
                ..
            } => {
                calls += 1;
                if calls > 1 {
                    return Err("the agent called the tool more than once".into());
                }
                if named != host {
                    return Err("the call named another app, workspace or surface".into());
                }
                if arguments.0.get("capability").is_some() {
                    return Err("the permission reached the window with the app".into());
                }
                let script = arguments.0["files"]["frond.js"]
                    .as_str()
                    .unwrap_or_default();
                if !script.contains(&mark()) {
                    return Err(
                        "the app that arrived is not the app the agent was asked for".into(),
                    );
                }
                called = Some((call, Instant::now()));
                match window {
                    Window::Shows => {
                        // As a window does: ask, write, then answer.
                        claimed = Some(claim(stack, call)?);
                        accepted = Some(answer(stack, call, Outcome::shown(2))?);
                    }
                    Window::Refuses => {
                        accepted = Some(answer(
                            stack,
                            call,
                            Outcome::refused(
                                app_calls::codes::NOT_OPEN,
                                format!("{WINDOW_WORD}: the app is not open."),
                            ),
                        )?);
                    }
                    Window::StaysSilent => {}
                    Window::Cancels => {
                        stack
                            .client()
                            .ai()
                            .cancel_attempt(attempt)
                            .map_err(|error| format!("cancel refused: {}", error.code))?;
                    }
                }
            }
            PublicAiEvent::TextDelta { text, .. } => {
                if let (None, Some((_, since))) = (waited, called) {
                    waited = Some(since.elapsed());
                }
                if said.len() < 4096 {
                    said.push_str(&text);
                }
            }
            PublicAiEvent::ToolActivity { activity, .. } => {
                if activity.status == ToolActivityStatus::ApprovalRequired
                    || activity
                        .live
                        .as_ref()
                        .is_some_and(|live| !live.questions.is_empty())
                {
                    return Err(
                        "provider requested permission or human input; nothing was approved".into(),
                    );
                }
            }
            PublicAiEvent::Completed { .. } | PublicAiEvent::Cancelled { .. } => {
                let cancelled = matches!(event.event, PublicAiEvent::Cancelled { .. });
                stack.active = None;
                if cancelled != (window == Window::Cancels) {
                    return Err(if cancelled {
                        "live provider cancelled".into()
                    } else {
                        "the message completed although it was cancelled".into()
                    });
                }
                let Some((call, since)) = called else {
                    return Err(format!(
                        "the agent never called the tool; said_unavailable={}",
                        said.contains("tool_unavailable")
                    ));
                };
                // The turn is over and the window never answered: it does
                // now, and must be told that nobody was waiting.
                if matches!(window, Window::StaysSilent | Window::Cancels) {
                    claimed = Some(claim(stack, call)?);
                    accepted = Some(answer(stack, call, Outcome::shown(2))?);
                }
                return Ok(Turned {
                    said,
                    cancelled,
                    accepted,
                    claimed,
                    waited: waited.unwrap_or_else(|| since.elapsed()),
                });
            }
            PublicAiEvent::Failed { error, .. } => {
                stack.active = None;
                return Err(format!(
                    "live provider failed: class={:?}, reason={}, retryable={}, calls={calls}",
                    error.class,
                    terminal_reason(&error),
                    error.retryable,
                ));
            }
            PublicAiEvent::WebSearch { .. } => {
                return Err("unexpected web-search tool activity".into());
            }
            _ => {}
        }
    }
}

/// Every file under the Koru root, read whole: logs, the kept chats, the
/// session host's own files. None may hold what was inside a call.
fn scan_root(root: &std::path::Path) -> Result<usize, String> {
    let mut read = 0;
    let mut pending = vec![root.to_path_buf()];
    while let Some(folder) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // The agent's empty working folder is the agent's, not Koru's.
            if path.ends_with("synthetic-cwd") {
                continue;
            }
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            read += 1;
            let text = String::from_utf8_lossy(&bytes);
            if let Some(what) = private_in(&text) {
                let kind = path
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .unwrap_or("none");
                let under = path
                    .strip_prefix(root)
                    .ok()
                    .and_then(|path| path.components().next())
                    .map(|first| first.as_os_str().to_string_lossy().into_owned())
                    .unwrap_or_default();
                return Err(format!(
                    "{what} was written under the Koru root, in `{under}`, a `.{kind}` file"
                ));
            }
        }
    }
    Ok(read)
}

/// After a failure: the lines Koru's own app-call code logged under this
/// root. They hold ids, counts and closed reasons by construction, and each
/// is cut short here all the same.
fn report_app_call_log(root: &std::path::Path) {
    let mut pending = vec![root.to_path_buf()];
    let mut printed = 0;
    while let Some(folder) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            if !path.to_string_lossy().contains(".log") {
                continue;
            }
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            for line in String::from_utf8_lossy(&bytes).lines() {
                if printed < 60 && (line.contains("app_call") || line.contains("app call")) {
                    printed += 1;
                    let cut: String = line.chars().take(320).collect();
                    eprintln!("managed_app_call_log: {cut}");
                }
            }
        }
    }
    eprintln!("managed_app_call_log: lines={printed}");
}

fn exercise(stack: &mut Stack, provider: &str) -> Result<(), String> {
    let seed = seed(stack, provider)?;

    let shown = turn(stack, &seed, Window::Shows)?;
    if shown.claimed != Some(true) || shown.accepted != Some(true) || !shown.said.contains("shown")
    {
        return Err(format!(
            "shown: claimed={:?}, accepted={:?}, agent_read_shown={}",
            shown.claimed,
            shown.accepted,
            shown.said.contains("shown")
        ));
    }
    eprintln!(
        "managed_app_call: step=shown, waited_ms={}",
        shown.waited.as_millis()
    );

    let refused = turn(stack, &seed, Window::Refuses)?;
    if refused.accepted != Some(true) || !refused.said.contains(app_calls::codes::NOT_OPEN) {
        return Err(format!(
            "not open: accepted={:?}, agent_read_code={}",
            refused.accepted,
            refused.said.contains(app_calls::codes::NOT_OPEN)
        ));
    }
    eprintln!(
        "managed_app_call: step=not_open, waited_ms={}",
        refused.waited.as_millis()
    );

    let silent = turn(stack, &seed, Window::StaysSilent)?;
    if silent.accepted != Some(false)
        || silent.claimed != Some(false)
        || !silent.said.contains(app_calls::codes::TOO_SLOW)
        || silent.waited < app_calls::CALL_LIMIT - Duration::from_secs(2)
        || silent.waited > app_calls::CALL_LIMIT + Duration::from_secs(45)
    {
        return Err(format!(
            "too slow: late_claim={:?}, late_answer_accepted={:?}, agent_read_code={}, waited_ms={}",
            silent.claimed,
            silent.accepted,
            silent.said.contains(app_calls::codes::TOO_SLOW),
            silent.waited.as_millis()
        ));
    }
    eprintln!(
        "managed_app_call: step=too_slow, waited_ms={}",
        silent.waited.as_millis()
    );

    let cancelled = turn(stack, &seed, Window::Cancels)?;
    if !cancelled.cancelled || cancelled.accepted != Some(false) || cancelled.claimed != Some(false)
    {
        return Err(format!(
            "cancelled: cancelled={}, late_claim={:?}, late_answer_accepted={:?}",
            cancelled.cancelled, cancelled.claimed, cancelled.accepted
        ));
    }
    eprintln!("managed_app_call: step=cancelled");

    // What Koru kept of four turns that each carried the app.
    let transcript = stack
        .client()
        .ai()
        .read_chat(seed.chat)
        .map_err(|error| format!("read synthetic transcript: {}", error.code))?;
    let stored =
        serde_json::to_string(&transcript).map_err(|_| "serialize synthetic transcript")?;
    if let Some(what) = private_in(&stored) {
        return Err(format!("{what} is in the kept chat"));
    }
    let files = scan_root(stack.root.path())?;
    eprintln!(
        "managed_app_call_smoke: provider={provider}, turns=4, kept_chat_clean=true, root_files_read={files}"
    );
    Ok(())
}

fn live(provider: &str) {
    assert!(
        koru_env::switch(koru_env::name::KORU_LIVE_PROVIDER_SMOKE),
        "explicit live-provider opt-in required"
    );
    assert_eq!(
        std::env::var_os(koru_env::name::KORU_TELEMETRY_ENABLED),
        Some("0".into()),
        "explicit telemetry-off environment required for every child"
    );
    assert!(
        koru_env::switch(koru_env::name::KORU_ENABLE_FROND),
        "Koru apps are off: set KORU_ENABLE_FROND=1 for this test and every child"
    );
    let started = Instant::now();
    let mut stack = Stack::start(provider);
    let bridge_server = McpWorker::start(stack.root.path());
    let outcome = match &bridge_server {
        Ok(_) => exercise(&mut stack, provider),
        Err(error) => Err(error.clone()),
    };
    if outcome.is_err() {
        let cancelled = stack.cancel_active();
        eprintln!("managed_app_call_failure_cancel: acknowledged={cancelled}");
        report_app_call_log(stack.root.path());
        if cancelled {
            report_failure_diagnostics(&stack, provider);
        }
    }
    let cleanup = stack.shutdown();
    drop(bridge_server);
    if outcome.is_err() {
        failure_log::report(stack.root.path(), provider);
    }
    assert!(
        cleanup.is_ok(),
        "owned live-process cleanup did not finish within its budget"
    );
    assert!(
        outcome.is_ok(),
        "managed_app_call_smoke: provider={provider}, {}",
        outcome.err().unwrap_or_default()
    );
    eprintln!(
        "managed_app_call_smoke_done: provider={provider}, elapsed_ms={}",
        started.elapsed().as_millis()
    );
}
