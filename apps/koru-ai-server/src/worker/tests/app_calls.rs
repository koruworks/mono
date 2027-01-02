// SPDX-License-Identifier: MPL-2.0

//! The call that waits for the app's answer, through the whole worker: an
//! agent that is a stand-in, the turn's live stream as the window reads it,
//! and the two operations as the gateway calls them.

use super::*;
use koru_ai_core::app_calls::{self, AppState, Capability, Host, Outcome, Over, Private, codes};
use koru_ai_wire::{AppCallAnswerRequest, AppCallClaimRequest, AppToolRequest, AppToolResponse};
use std::sync::mpsc::{Receiver, SyncSender};

const MARKED: &str = "MARKED-WORD-7731";
/// In the app as the window sent it with the message.
const SENT: &str = "SENT-WORD-5512";

struct Desk {
    _directory: tempfile::TempDir,
    _worker: WorkerHandle,
    client: AiWorkerClient,
    chat: ChatId,
    requests: Receiver<AiRequest>,
    release: SyncSender<()>,
}

/// A worker with one agent whose reply runs until the test lets it end.
fn desk() -> Desk {
    let directory = tempfile::tempdir().unwrap();
    let (captured, requests) = sync_channel(8);
    let (release, released) = sync_channel(8);
    let mut providers = ProviderRegistry::default();
    providers.insert(
        AiProviderId::parse("mock").unwrap(),
        Arc::new(DeterministicMockProvider::new("Answer.")),
    );
    providers.insert(
        AiProviderId::parse("agent-claude").unwrap(),
        Arc::new(HeldProvider {
            requests: captured,
            release: Arc::new(std::sync::Mutex::new(released)),
        }),
    );
    let worker = AiWorker::new(WorkerConfig::new(
        directory.path().to_owned(),
        "internal-debug",
        providers,
    ))
    .spawn()
    .unwrap();
    let client = worker.client();
    let chat = agent_chat(&client, "agent-claude");
    Desk {
        _directory: directory,
        _worker: worker,
        client,
        chat,
        requests,
        release,
    }
}

fn host() -> Host {
    Host {
        renderer_id: Uuid::new_v4(),
        request_id: Uuid::new_v4(),
        workspace_id: WorkspaceId::new(),
        app: "app-0f33f55823194df68a8f84e06d144aad".into(),
    }
}

/// The app as it was when the message was sent.
fn state() -> AppState {
    AppState {
        revision: 4,
        name: "Reading desk".into(),
        icon: "star".into(),
        files: [("frond.js".to_owned(), format!("// {SENT}"))].into(),
    }
}

fn over(chat_id: ChatId, app_host: Option<Host>) -> SendTurnRequest {
    SendTurnRequest {
        destination_workspace: None,
        mini_app_host: None,
        app_host: app_host.map(|host| Over {
            host,
            state: state(),
        }),
        mini_app_refinement: None,
        operation_id: Uuid::new_v4(),
        chat_id,
        surface: AiSurface::Standalone,
        markdown: "Make the list wider".into(),
        explicit_refs: Vec::new(),
        web_search: false,
        reasoning_override: None,
        system_prompt_override: None,
        replace_pinned_documents: false,
        attachment_ids: Vec::new(),
        answers: None,
        skills: Vec::new(),
    }
}

impl Desk {
    /// A message sent over `host`'s app. Returns the turn's stream and the
    /// permission the agent was told.
    fn send_over(&self, host: &Host) -> (AiResponseStream, Capability) {
        let stream = self
            .client
            .send_turn(context(), over(self.chat, Some(host.clone())))
            .unwrap();
        let request = self.requests.recv_timeout(Duration::from_secs(5)).unwrap();
        let told = request.options.app.expect("the agent is told");
        assert_eq!(told.app, host.app);
        assert_eq!(told.workspace_id, host.workspace_id);
        assert_eq!(told.state, state(), "and the app as it was sent");
        (stream, told.capability)
    }

    /// The agent calls the tool, on a thread of its own: the call waits.
    fn call(&self, capability: &Capability) -> std::thread::JoinHandle<AppToolResponse> {
        self.call_with(capability, json!({"files": {"main.js": MARKED}}))
    }

    fn call_with(
        &self,
        capability: &Capability,
        arguments: serde_json::Value,
    ) -> std::thread::JoinHandle<AppToolResponse> {
        let client = self.client.clone();
        let request = AppToolRequest {
            capability: capability.clone(),
            call_id: Uuid::new_v4().to_string(),
            arguments: Private(arguments),
        };
        std::thread::spawn(move || client.app_tool(context(), request).unwrap())
    }

    fn answer(&self, stream: &AiResponseStream, call: Uuid, outcome: Outcome) -> bool {
        self.client
            .app_call_answer(
                context(),
                AppCallAnswerRequest {
                    attempt_id: stream.accepted.attempt_id,
                    call,
                    outcome,
                },
            )
            .unwrap()
            .accepted
    }

    fn claim(&self, stream: &AiResponseStream, call: Uuid) -> bool {
        self.client
            .app_call_claim(
                context(),
                AppCallClaimRequest {
                    attempt_id: stream.accepted.attempt_id,
                    call,
                },
            )
            .unwrap()
            .claimed
    }
}

/// What the window reads next about an app call: which call, and what came.
fn told(stream: &AiResponseStream) -> (Uuid, Host, Private) {
    loop {
        let event = stream.events.recv_timeout(Duration::from_secs(5)).unwrap();
        if let PublicAiEvent::AppCall {
            call, host, app, ..
        } = event.event
        {
            return (call, host, app);
        }
    }
}

fn heard(response: &AppToolResponse) -> (&str, Option<&str>) {
    (
        response.content.0["status"].as_str().unwrap(),
        response.content.0["code"].as_str(),
    )
}

#[test]
fn a_call_waits_for_the_window_and_the_agent_hears_its_answer() {
    let desk = desk();
    let app = host();
    let (stream, capability) = desk.send_over(&app);

    let calling = desk.call(&capability);
    let (call, named, arguments) = told(&stream);
    assert_eq!(named, app, "the window is told which app and workspace");
    assert_eq!(
        arguments.0["files"]["main.js"], MARKED,
        "and is sent the app whole"
    );
    assert!(!calling.is_finished(), "the agent waits");

    assert!(desk.answer(&stream, call, Outcome::shown(1)));
    let response = calling.join().unwrap();
    assert_eq!(heard(&response), ("shown", None));
    assert!(!response.is_error);

    // The same turn may call again, and a refusal is passed on as it is.
    let calling = desk.call(&capability);
    let (call, ..) = told(&stream);
    assert!(desk.answer(
        &stream,
        call,
        Outcome::refused("frond_syntax", "main.js:3 unexpected token")
    ));
    let response = calling.join().unwrap();
    assert_eq!(heard(&response), ("refused", Some("frond_syntax")));
    assert!(response.is_error);
    assert_eq!(response.content.0["message"], "main.js:3 unexpected token");

    desk.release.send(()).unwrap();
    assert_eq!(
        wait_for_terminal(&desk.client, stream.accepted.attempt_id),
        AttemptStatus::Complete
    );
}

#[test]
fn cancelling_the_message_tells_the_agent_that_nothing_was_saved() {
    let desk = desk();
    let (stream, capability) = desk.send_over(&host());
    let calling = desk.call(&capability);
    let (call, ..) = told(&stream);

    desk.client
        .cancel_attempt(context(), stream.accepted.attempt_id)
        .unwrap();
    let response = calling.join().unwrap();
    assert_eq!(heard(&response), ("refused", Some(codes::ENDED)));

    // The window's answer comes too late, and is told so: nothing is to be
    // written once the call has ended.
    assert!(!desk.answer(&stream, call, Outcome::shown(1)));
    // The permission ended with the message.
    let again = desk.call(&capability).join().unwrap();
    assert_eq!(heard(&again), ("refused", Some(codes::UNAVAILABLE)));
    desk.release.send(()).unwrap();
}

#[test]
fn a_message_that_ends_while_the_call_waits_ends_the_call() {
    let desk = desk();
    let (stream, capability) = desk.send_over(&host());
    let calling = desk.call(&capability);
    let _ = told(&stream);

    desk.release.send(()).unwrap();
    let response = calling.join().unwrap();
    assert_eq!(heard(&response), ("refused", Some(codes::ENDED)));
    wait_for_terminal(&desk.client, stream.accepted.attempt_id);
    let later = desk.call(&capability).join().unwrap();
    assert_eq!(heard(&later), ("refused", Some(codes::UNAVAILABLE)));
}

#[test]
fn a_window_that_stopped_listening_has_no_permission_left() {
    let desk = desk();
    let (stream, capability) = desk.send_over(&host());
    let attempt = stream.accepted.attempt_id;
    // The window closed: nobody reads the turn's stream any more.
    drop(stream);

    // The agent hears at once that nothing was saved, and is not kept
    // waiting for a window that cannot answer.
    let started = Instant::now();
    let response = desk.call(&capability).join().unwrap();
    assert_eq!(heard(&response).0, "refused");
    assert!(started.elapsed() < Duration::from_secs(5));
    desk.release.send(()).unwrap();
    wait_for_terminal(&desk.client, attempt);
}

#[test]
fn three_refusals_in_a_row_end_the_messages_permission() {
    let desk = desk();
    let (stream, capability) = desk.send_over(&host());
    for _ in 0..app_calls::FAILURE_LIMIT {
        let calling = desk.call(&capability);
        let (call, ..) = told(&stream);
        assert!(desk.answer(&stream, call, Outcome::refused("frond_syntax", "x")));
        assert_eq!(
            heard(&calling.join().unwrap()),
            ("refused", Some("frond_syntax"))
        );
    }
    let fourth = desk.call(&capability).join().unwrap();
    assert_eq!(heard(&fourth), ("refused", Some(codes::UNAVAILABLE)));
    desk.release.send(()).unwrap();
}

#[test]
fn only_the_permission_of_a_running_message_sent_over_an_app_is_honoured() {
    let desk = desk();

    // A permission nobody was given.
    let stranger = desk.call(&Capability::mint()).join().unwrap();
    assert_eq!(heard(&stranger), ("refused", Some(codes::UNAVAILABLE)));
    let not_one = desk
        .call(&Capability("koru-app-nothing".into()))
        .join()
        .unwrap();
    assert_eq!(heard(&not_one), ("refused", Some(codes::UNAVAILABLE)));

    // A message that was not sent over an app gets none.
    let plain = desk
        .client
        .send_turn(context(), over(desk.chat, None))
        .unwrap();
    let request = desk.requests.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(request.options.app.is_none());
    desk.release.send(()).unwrap();
    wait_for_terminal(&desk.client, plain.accepted.attempt_id);

    // Nor does one whose window names something that is not an app.
    let mut wrong = host();
    wrong.app = "../elsewhere".into();
    let refused = desk
        .client
        .send_turn(context(), over(desk.chat, Some(wrong)))
        .unwrap();
    let request = desk.requests.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(request.options.app.is_none());
    desk.release.send(()).unwrap();
    wait_for_terminal(&desk.client, refused.accepted.attempt_id);
}

#[test]
fn a_provider_that_is_not_a_managed_agent_is_given_no_permission() {
    let directory = tempfile::tempdir().unwrap();
    let (captured, requests) = sync_channel(8);
    let mut providers = ProviderRegistry::default();
    providers.insert(
        AiProviderId::parse("mock").unwrap(),
        Arc::new(CapturingProvider { requests: captured }),
    );
    let worker = AiWorker::new(WorkerConfig::new(
        directory.path().to_owned(),
        "internal-debug",
        providers,
    ))
    .spawn()
    .unwrap();
    let client = worker.client();
    let chat = create_chat(&client);
    let stream = client
        .send_turn(context(), over(chat, Some(host())))
        .unwrap();
    let request = requests.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(request.options.app.is_none());
    assert!(
        request
            .tools
            .iter()
            .all(|tool| tool.name != app_calls::TOOL)
    );
    wait_for_terminal(&client, stream.accepted.attempt_id);
}

#[test]
fn an_app_over_the_limit_is_refused_before_the_window_is_told() {
    let desk = desk();
    let (stream, capability) = desk.send_over(&host());
    let large = json!({"files": {"main.js": "x".repeat(app_calls::MAX_BYTES)}});
    let response = desk.call_with(&capability, large).join().unwrap();
    assert_eq!(heard(&response), ("refused", Some(codes::TOO_LARGE)));
    desk.release.send(()).unwrap();
    wait_for_terminal(&desk.client, stream.accepted.attempt_id);
    // Nothing about an app call was ever put on the stream.
    assert!(
        stream
            .events
            .try_iter()
            .all(|event| !matches!(event.event, PublicAiEvent::AppCall { .. }))
    );
}

#[test]
fn only_a_chat_principal_may_call_or_answer() {
    let desk = desk();
    let (stream, capability) = desk.send_over(&host());
    let request = AppToolRequest {
        capability,
        call_id: "1".into(),
        arguments: Private(json!({})),
    };
    assert!(desk.client.app_tool(usage_context(), request).is_err());
    assert!(
        desk.client
            .app_call_answer(
                usage_context(),
                AppCallAnswerRequest {
                    attempt_id: stream.accepted.attempt_id,
                    call: Uuid::new_v4(),
                    outcome: Outcome::shown(1),
                },
            )
            .is_err()
    );
    assert!(
        desk.client
            .app_call_claim(
                usage_context(),
                AppCallClaimRequest {
                    attempt_id: stream.accepted.attempt_id,
                    call: Uuid::new_v4(),
                },
            )
            .is_err()
    );
    desk.release.send(()).unwrap();
}

#[test]
fn an_answer_the_worker_cannot_pass_on_is_refused_and_the_call_still_waits() {
    let desk = desk();
    let (stream, capability) = desk.send_over(&host());
    let calling = desk.call(&capability);
    let (call, ..) = told(&stream);
    let bad = desk.client.app_call_answer(
        context(),
        AppCallAnswerRequest {
            attempt_id: stream.accepted.attempt_id,
            call,
            outcome: Outcome::refused("Not A Code", "x"),
        },
    );
    assert_eq!(bad.unwrap_err().code, "invalid_request");
    assert!(!calling.is_finished());
    // An answer for another message's call is not this one's.
    assert!(
        !desk
            .client
            .app_call_answer(
                context(),
                AppCallAnswerRequest {
                    attempt_id: InferenceAttemptId::new(),
                    call,
                    outcome: Outcome::shown(1),
                },
            )
            .unwrap()
            .accepted
    );
    assert!(desk.answer(&stream, call, Outcome::shown(1)));
    assert_eq!(heard(&calling.join().unwrap()), ("shown", None));
    desk.release.send(()).unwrap();
}

#[test]
fn what_the_agent_sent_is_kept_nowhere() {
    let desk = desk();
    let (stream, capability) = desk.send_over(&host());
    let calling = desk.call(&capability);
    let (call, ..) = told(&stream);
    assert!(desk.answer(
        &stream,
        call,
        Outcome::refused("frond_error", format!("{MARKED} is not defined"))
    ));
    calling.join().unwrap();
    desk.release.send(()).unwrap();
    wait_for_terminal(&desk.client, stream.accepted.attempt_id);

    // Not in the chat as it is read back, with its activity.
    let chat = desk.client.read_chat(context(), desk.chat).unwrap();
    let kept = serde_json::to_string(&chat).unwrap();
    assert!(!kept.contains(MARKED));
    assert!(!kept.contains(&capability.0));
    // Not in the worker's files: the chat database and anything beside it.
    fn holds(dir: &std::path::Path, needle: &[u8]) -> bool {
        std::fs::read_dir(dir).unwrap().flatten().any(|entry| {
            let path = entry.path();
            if path.is_dir() {
                holds(&path, needle)
            } else {
                std::fs::read(&path)
                    .map(|bytes| bytes.windows(needle.len()).any(|found| found == needle))
                    .unwrap_or(false)
            }
        })
    }
    assert!(!holds(desk._directory.path(), MARKED.as_bytes()));
    assert!(!holds(desk._directory.path(), capability.0.as_bytes()));
    // Nor is the app as it was sent with the message.
    assert!(!kept.contains(SENT));
    assert!(!holds(desk._directory.path(), SENT.as_bytes()));
}

/// The design's rule, through the whole worker: the window asks before it
/// writes, and what it is told decides whether it may.
#[test]
fn the_window_claims_a_call_before_it_writes() {
    let desk = desk();
    let (stream, capability) = desk.send_over(&host());
    let calling = desk.call(&capability);
    let (call, ..) = told(&stream);

    assert!(desk.claim(&stream, call), "the call still waits");
    assert!(!desk.claim(&stream, call), "and is claimed once");
    // The person cancels while the window writes. The agent goes on
    // waiting for what the window says.
    desk.client
        .cancel_attempt(context(), stream.accepted.attempt_id)
        .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(!calling.is_finished(), "not told that nothing was saved");
    assert!(desk.answer(&stream, call, Outcome::shown(5)));
    let response = calling.join().unwrap();
    assert_eq!(heard(&response), ("shown", None));
    assert_eq!(response.content.0["revision"], 5);
    desk.release.send(()).unwrap();
}

#[test]
fn a_call_of_a_cancelled_message_is_not_claimed() {
    let desk = desk();
    let (stream, capability) = desk.send_over(&host());
    let calling = desk.call(&capability);
    let (call, ..) = told(&stream);
    desk.client
        .cancel_attempt(context(), stream.accepted.attempt_id)
        .unwrap();
    assert!(!desk.claim(&stream, call), "the window must write nothing");
    assert_eq!(
        heard(&calling.join().unwrap()),
        ("refused", Some(codes::ENDED))
    );
    // A call nobody made is not claimed either.
    assert!(!desk.claim(&stream, Uuid::new_v4()));
    desk.release.send(()).unwrap();
}
