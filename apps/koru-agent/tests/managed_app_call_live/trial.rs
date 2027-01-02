// SPDX-License-Identifier: MPL-2.0

//! The twenty requests of `docs/features/koru-apps/TRIAL.md`, each typed
//! once over a new app, to a real managed agent. Explicit and live, like the
//! rest of this folder, and run the same way:
//! `cargo test -p koru-agent --test gateway_ai managed_app_call_live::trial::live_codex_writes_the_twenty_trial_apps -- --exact --ignored --nocapture --test-threads=1`
//!
//! **This test is the window.** For every `save_app` call it does what
//! `apps/koru/src/apps/review.rs` does, in the same order and with the same
//! library calls (that file is part of the app's binary and cannot be linked
//! here): read what was sent, hold it to the revision, try it over the
//! made-up workspace in every language and then over a workspace of this
//! test's own, claim the call, write the app, answer.
//!
//! What it counts, as the first trial did:
//!
//! - how many requests ended with an app that passed and was kept;
//! - how many of those passed on the first call, and how many calls the
//!   others took;
//! - what was said of each kept app (a list that is empty over the
//!   workspace).
//!
//! The apps, the agent's replies and what each refusal said are left under
//! the build's temporary folder (`target/tmp/koru-app-trial`) for a person to
//! read and to open in a window. Everything in them is synthetic.

use super::*;
use koru_ai_core::InferenceAttemptId;
use koru_ai_core::app_calls::{CHECK_LIMIT, codes, refusal};
use koru_apps::{AppId, AppStore, Draft, Files, MANIFEST_FILE, Sent, StoreError};
use koru_frond_runtime::check::{self, Tongue};
use koru_frond_runtime::{
    DocumentKind, DocumentRow, FrondWorkspaceSnapshot, MemoryFrondSource, WorkspaceInfo,
};
use std::path::PathBuf;

/// Long enough to write an app, be refused twice and write it again.
const REQUEST_LIMIT: Duration = Duration::from_secs(480);

/// Word for word from the trial.
const REQUESTS: [&str; 20] = [
    "Two columns. Tasks due today on the left, my pages on the right.",
    "I want to write without distractions. Just one page at a time and a small list to switch.",
    "A planner: buttons on top for today, next, upcoming and later, and the tasks below.",
    "I need 2 columns, left column show all tasks due today and middle content a kanban board with todo / in progress / done that I can drag tasks between.",
    "Show me a column for each of my top folders with the pages inside, and open the page when I click it.",
    "A dashboard with how many pages and folders I have, and my 10 first pages.",
    "A search box that finds pages by name as I type, and shows the page next to it.",
    "Reading list: everything in the folder called Reading, with a check when I have opened it.",
    "Something for my weekly review. Show finished tasks on one side and a page to write in on the other.",
    "A CRM. Contacts with name, company, stage and last contact, and I can add new ones.",
    "Make it look like Notion: sidebar with my page tree, tabs on top, page in the middle, tasks on the right.",
    "A button that creates a new meeting note from a template and opens it.",
    "A habit tracker with 7 days across the top and my habits down the side, I click to check them.",
    "A pomodoro timer, 25 minutes, next to my tasks for today.",
    "Show the top posts from r/productivity with a box to write a reply.",
    "Een startscherm in het Nederlands: links mijn taken voor vandaag, rechts mijn mappen. Als ik op een map klik zie ik de pagina's.",
    "I have a lot of pages. Let me pick a folder on the left, then see its pages in the middle, then the page itself on the right. Keep the folder list narrow.",
    "A quiz app that takes the titles of my pages in the folder Spanish and asks me to type them from memory.",
    "A chart of how many tasks I finished each day this month.",
    "Clean and simple home screen. Good morning, my three most important things, and a way to get to my pages.",
];

/// What *New app* makes, without its words in eight languages.
const BLANK: &str = "export function init() {
  return {};
}

export function onEvent(state) {
  return state;
}

export function render() {
  return {
    root: {
      type: \"Column\",
      pad: \"xl\",
      gap: \"s\",
      children: [
        { type: \"Text\", text: \"New app\", role: \"title\" },
        { type: \"Text\", text: \"Ask for what you want this app to be.\", ink: \"secondary\", wrap: true },
      ],
    },
  };
}
";

#[test]
#[ignore = "uses installed Codex and an authenticated model for about half an hour; explicit live opt-in only"]
fn live_codex_writes_the_twenty_trial_apps() {
    live("agent-codex");
}

#[test]
#[ignore = "uses installed Claude ACP and an authenticated model for about half an hour; explicit live opt-in only"]
fn live_claude_writes_the_twenty_trial_apps() {
    live("agent-claude");
}

/// A workspace of this test's own, with the folders two of the requests
/// name, a page inside a page, a page without a title and an empty folder.
fn here() -> FrondWorkspaceSnapshot {
    let mut documents = Vec::new();
    let mut add = |id: &str, parent: Option<&str>, title: &str, kind: DocumentKind| {
        let ordinal = documents.len() as u32;
        documents.push(DocumentRow {
            id: id.into(),
            parent_id: parent.map(str::to_owned),
            ordinal,
            title: title.into(),
            kind,
        });
    };
    add("f-reading", None, "Reading", DocumentKind::Folder);
    add("f-spanish", None, "Spanish", DocumentKind::Folder);
    add("f-projects", None, "Projects", DocumentKind::Folder);
    add("f-meetings", None, "Meetings", DocumentKind::Folder);
    for (id, title) in [
        ("r1", "Deep Work"),
        ("r2", "The Pragmatic Programmer"),
        ("r3", "Thinking in Systems"),
    ] {
        add(id, Some("f-reading"), title, DocumentKind::Page);
    }
    for (id, title) in [
        ("s1", "la casa"),
        ("s2", "el perro"),
        ("s3", "buenos días"),
        ("s4", "la biblioteca"),
    ] {
        add(id, Some("f-spanish"), title, DocumentKind::Page);
    }
    add(
        "p1",
        Some("f-projects"),
        "Website relaunch",
        DocumentKind::Page,
    );
    add("p2", Some("f-projects"), "Q1 budget", DocumentKind::Page);
    add("l1", None, "Ideas", DocumentKind::Page);
    add("l2", None, "Journal", DocumentKind::Page);
    add("l3", None, "", DocumentKind::Page);
    add("l4", None, "Handbook", DocumentKind::Page);
    add("l5", Some("l4"), "Onboarding", DocumentKind::Page);
    FrondWorkspaceSnapshot {
        workspace: WorkspaceInfo {
            id: "trial".into(),
            name: "Trial".into(),
        },
        documents,
        locale: "en".into(),
        ..FrondWorkspaceSnapshot::default()
    }
}

/// What one request came to.
#[derive(Default)]
struct Row {
    /// What each call was answered, in order: `shown`, or a refusal's code.
    calls: Vec<String>,
    /// Whether an app the agent sent is what the store holds at the end.
    kept: bool,
    /// How many things were said of the kept app.
    notes: usize,
    seconds: u64,
    /// Why the message did not end as a message ends, as a closed reason.
    trouble: Option<String>,
}

struct Trial<'a> {
    stack: &'a mut Stack,
    provider: &'a str,
    seed: Seed,
    store: AppStore,
    out: PathBuf,
    here: FrondWorkspaceSnapshot,
}

fn no_recycle(_: &Path) -> std::io::Result<()> {
    Err(std::io::Error::other("a trial deletes nothing"))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// The app as a message carries it.
fn state(store: &AppStore, id: &AppId) -> Result<AppState, String> {
    let entry = store.read(id).map_err(|_| "read the trial app")?;
    let files = store
        .files(id, entry.record.version)
        .map_err(|_| "read the trial app's files")?;
    Ok(AppState {
        revision: entry.record.revision,
        name: entry.record.name,
        icon: entry.record.icon,
        files: files
            .into_iter()
            .map(|(path, bytes)| (path, String::from_utf8_lossy(&bytes).into_owned()))
            .collect(),
    })
}

impl Trial<'_> {
    /// One `save_app` call, as a window takes it. What it was answered, and
    /// how many things were said of an app that was kept.
    fn window(
        &self,
        attempt: InferenceAttemptId,
        call: Uuid,
        id: &AppId,
        arguments: &serde_json::Value,
        log: &Path,
    ) -> Result<(String, usize), String> {
        let ai = self.stack.client().ai();
        let answer = |outcome: Outcome| {
            if let Outcome::Refused { message, .. } = &outcome {
                // What the agent was told, for whoever reads the trial.
                let _ = std::fs::write(log, message);
            }
            let code = match &outcome {
                Outcome::Shown { .. } => "shown".to_owned(),
                Outcome::Refused { code, .. } => code.clone(),
            };
            let notes = match &outcome {
                Outcome::Shown { notes, .. } => notes.len(),
                Outcome::Refused { .. } => 0,
            };
            ai.app_call_answer(&AppCallAnswerRequest {
                attempt_id: attempt,
                call,
                outcome,
            })
            .map(|_| (code, notes))
            .map_err(|error| format!("the window's answer was refused: {}", error.code))
        };

        let sent = match Sent::parse(arguments) {
            Ok(sent) => sent,
            Err(words) => {
                return answer(Outcome::refused(
                    codes::INVALID,
                    format!("{words} Nothing was saved."),
                ));
            }
        };
        let entry = self.store.read(id).map_err(|_| "read the trial app")?;
        if entry.record.revision != sent.base_revision {
            return answer(refusal(codes::STALE));
        }
        let source = MemoryFrondSource::default();
        for (path, bytes) in &sent.files {
            source.write(path, &String::from_utf8_lossy(bytes));
        }
        let name = sent.name.as_deref().unwrap_or(&entry.record.name);
        let manifest = koru_apps::manifest(id, name, entry.record.version + 1);
        source.write(MANIFEST_FILE, &String::from_utf8_lossy(&manifest));
        let tongues = koru_i18n::Lang::ALL.map(|lang| Tongue {
            tag: lang.tag(),
            rtl: lang.is_rtl(),
        });
        let review = check::review(&source, &tongues, &self.here, Instant::now() + CHECK_LIMIT);
        if review.slow {
            return answer(Outcome::refused(
                codes::TOO_SLOW,
                "Koru tried the app and it did not finish in time: drawing it and pressing \
                 what it shows took too long. Nothing was saved. Make it do less each time \
                 it draws.",
            ));
        }
        if !review.passed() {
            let words = review
                .problems()
                .unwrap_or_else(|| "The app did not pass Koru's checks.".into());
            return answer(Outcome::refused(
                codes::INVALID,
                format!("{words}Nothing was saved. Fix it and send the whole app again."),
            ));
        }
        let claimed = ai
            .app_call_claim(&AppCallClaimRequest {
                attempt_id: attempt,
                call,
            })
            .map_err(|error| format!("the window's claim was refused: {}", error.code))?
            .claimed;
        if !claimed {
            return Ok(("left".into(), 0));
        }
        let notes = review.notes();
        match self
            .store
            .save(id, sent.base_revision, sent.change(), now_ms())
        {
            Ok(entry) => answer(Outcome::Shown {
                revision: entry.record.revision,
                notes,
            }),
            Err(StoreError::Stale { .. }) => answer(refusal(codes::STALE)),
            Err(_) => answer(refusal(codes::NOT_SAVED)),
        }
    }

    /// One request, as the only message of a chat over a new app.
    fn request(&mut self, number: usize) -> Row {
        let began = Instant::now();
        let mut row = Row::default();
        let id = AppId::fresh(Uuid::new_v4().as_u128());
        let folder = self.out.join(format!("{number:02}"));
        let _ = std::fs::create_dir_all(&folder);
        let _ = std::fs::write(folder.join("app-id.txt"), id.as_str());
        let mut said = String::new();
        if let Err(trouble) = self.turn(number, &id, &folder, &mut row, &mut said) {
            // Whatever still runs is this test's own turn.
            let _ = self.stack.cancel_active();
            row.trouble = Some(trouble);
        }
        let _ = std::fs::write(folder.join("REPLY.md"), &said);
        // Kept means the store holds what the agent sent, not the blank app.
        row.kept = state(&self.store, &id).is_ok_and(|now| {
            now.revision > 1
                && now
                    .files
                    .get("frond.js")
                    .is_some_and(|script| script != BLANK)
        });
        row.seconds = began.elapsed().as_secs();
        row
    }

    fn turn(
        &mut self,
        number: usize,
        id: &AppId,
        folder: &Path,
        row: &mut Row,
        said: &mut String,
    ) -> Result<(), String> {
        self.store
            .create(
                id,
                Draft {
                    name: "New app".into(),
                    icon: "page".into(),
                    color: "#5B6B7F".into(),
                    files: Files::from([("frond.js".to_owned(), BLANK.as_bytes().to_vec())]),
                },
                now_ms(),
            )
            .map_err(|_| "make the trial app")?;
        let chat = new_chat(
            self.stack,
            self.provider,
            self.seed.profile,
            self.seed.workspace,
        )?;
        let host = Host {
            renderer_id: Uuid::new_v4(),
            request_id: Uuid::new_v4(),
            workspace_id: self.seed.workspace,
            app: id.as_str().to_owned(),
        };
        let deadline = Instant::now() + REQUEST_LIMIT;
        let stream = self
            .stack
            .client()
            .ai()
            .send_turn(&SendTurnRequest {
                destination_workspace: None,
                mini_app_host: None,
                app_host: Some(Over {
                    host: host.clone(),
                    state: state(&self.store, id)?,
                }),
                mini_app_refinement: None,
                operation_id: Uuid::new_v4(),
                chat_id: chat,
                surface: AiSurface::ContextPane,
                markdown: REQUESTS[number - 1].into(),
                explicit_refs: vec![],
                web_search: false,
                reasoning_override: None,
                system_prompt_override: None,
                replace_pinned_documents: false,
                attachment_ids: vec![],
                answers: None,
                skills: vec![],
            })
            .map_err(|error| format!("send refused: {}", error.code))?;
        let attempt = stream.accepted.attempt_id;
        self.stack.active = Some(attempt);
        let events = pump(stream);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("the message took longer than its budget".into());
            }
            let event = match events.recv_timeout(remaining.min(Duration::from_secs(1))) {
                Ok(event) => event.map_err(str::to_owned)?,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("the stream ended before a terminal event".into());
                }
            };
            match event.event {
                PublicAiEvent::AppCall {
                    call,
                    host: named,
                    app: arguments,
                    ..
                } => {
                    if named != host {
                        return Err("a call named another app, workspace or surface".into());
                    }
                    let log = folder.join(format!("refused-{}.txt", row.calls.len() + 1));
                    let (code, notes) = self.window(attempt, call, id, &arguments.0, &log)?;
                    eprintln!(
                        "app_trial: request={number:02}, call={}, answer={code}",
                        row.calls.len() + 1
                    );
                    row.notes = notes;
                    row.calls.push(code);
                }
                PublicAiEvent::TextDelta { text, .. } => {
                    if said.len() < 16 * 1024 {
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
                        return Err("the agent asked for permission or for an answer".into());
                    }
                }
                PublicAiEvent::Completed { .. } => {
                    self.stack.active = None;
                    return Ok(());
                }
                PublicAiEvent::Cancelled { .. } => {
                    self.stack.active = None;
                    return Err("the provider cancelled".into());
                }
                PublicAiEvent::Failed { error, .. } => {
                    self.stack.active = None;
                    return Err(format!(
                        "the provider failed: class={:?}, reason={}",
                        error.class,
                        terminal_reason(&error)
                    ));
                }
                _ => {}
            }
        }
    }
}

fn exercise(stack: &mut Stack, provider: &str, out: &Path) -> Result<(), String> {
    let seed = seed(stack, provider)?;
    let mut trial = Trial {
        stack,
        provider,
        seed,
        store: AppStore::on_disk(out.join("apps"), no_recycle),
        out: out.to_path_buf(),
        here: here(),
    };
    let mut table = String::from(
        "| Request | Calls | Answers | Kept | Said of it | Seconds | Trouble |\n| --- | --- | --- | --- | --- | --- | --- |\n",
    );
    let (mut kept, mut first) = (0, 0);
    for number in 1..=REQUESTS.len() {
        let row = trial.request(number);
        kept += usize::from(row.kept);
        first += usize::from(row.kept && row.calls.first().is_some_and(|code| code == "shown"));
        let line = format!(
            "| {number:02} | {} | {} | {} | {} | {} | {} |\n",
            row.calls.len(),
            row.calls.join(", "),
            if row.kept { "yes" } else { "no" },
            row.notes,
            row.seconds,
            row.trouble.as_deref().unwrap_or(""),
        );
        eprint!("app_trial_row: {line}");
        table.push_str(&line);
        let _ = std::fs::write(out.join("RESULTS.md"), &table);
    }
    eprintln!(
        "app_trial: provider={provider}, requests={}, kept={kept}, kept_on_first_call={first}",
        REQUESTS.len()
    );
    if kept == REQUESTS.len() {
        Ok(())
    } else {
        Err(format!(
            "{kept} of {} requests ended with an app that passed",
            REQUESTS.len()
        ))
    }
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
    // Only what this run wrote is in it afterwards.
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("koru-app-trial");
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).expect("a folder for the trial's apps");
    let started = Instant::now();
    let mut stack = Stack::start(provider);
    let bridge_server = McpWorker::start(stack.root.path());
    let outcome = match &bridge_server {
        Ok(_) => exercise(&mut stack, provider, &out),
        Err(error) => Err(error.clone()),
    };
    if outcome.is_err() {
        let _ = stack.cancel_active();
        report_app_call_log(stack.root.path());
    }
    let cleanup = stack.shutdown();
    drop(bridge_server);
    assert!(
        cleanup.is_ok(),
        "owned live-process cleanup did not finish within its budget"
    );
    eprintln!(
        "app_trial_done: provider={provider}, elapsed_ms={}, left_in={}",
        started.elapsed().as_millis(),
        out.display()
    );
    assert!(
        outcome.is_ok(),
        "app_trial: provider={provider}, {}",
        outcome.err().unwrap_or_default()
    );
}
