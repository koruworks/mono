// SPDX-License-Identifier: MPL-2.0
use super::*;
use koru_agent_wire::{AccountState, AgentWelcome};
use serde_json::{Value, json};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::sync::Arc;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

// ---------------------------------------------------------------------------
// 1. Existing Agent IPC exchange + Root/Endpoint resolution tests
// ---------------------------------------------------------------------------

#[test]
fn reply_must_match_the_request_and_the_account_must_still_be_active() {
    for (scope, generation, after, ok) in [
        (3, 7, 3, true),
        (2, 7, 3, false),
        (3, 9, 3, false),
        (3, 7, 4, false),
    ] {
        let input = frame::encode(
            FRAME_VERSION,
            &AgentGreeting::Welcome(Box::new(AgentWelcome {
                agent_version: "fixture".into(),
                protocol_version: PROTOCOL_VERSION,
                device_id: "device".into(),
                instance_id: "boot".into(),
                sync: Default::default(),
            })),
        )
        .unwrap();
        let status = |id, active_scope| FromAgent::Response {
            id,
            body: Response::Account {
                state: AccountState {
                    active_scope,
                    active_account_id: Some("account".into()),
                    stage: AccountStage::SignedIn,
                    ..Default::default()
                },
            },
        };
        let reply = |result| {
            let mut stream = input.clone();
            for msg in [
                status(1, 3),
                FromAgent::Response {
                    id: 2,
                    body: Response::AccountQueued {
                        owner_scope: 3,
                        generation: 7,
                    },
                },
                FromAgent::Push {
                    body: Push::AccountResult {
                        owner_scope: scope,
                        generation,
                        result,
                    },
                },
                status(3, after),
            ] {
                stream.extend(frame::encode(FRAME_VERSION, &msg).unwrap());
            }
            stream
        };
        let session = reply(AccountOperationResult::BotSession {
            request: "request".into(),
            outcome: BotSessionOutcome::Admitted {
                peer: "peer".into(),
            },
        });
        let result = exchange(
            &session[..],
            Vec::new(),
            Operation::Connect {
                intent: BotSessionIntent::Rejoin,
                desktop: false,
                selector: "m1.fixture".into(),
                client: "a".repeat(64),
                pod_id: None,
            },
        );
        assert_eq!(result.is_ok(), ok);

        let list = |account: &str| Operation::List {
            expected: (3, account.into()),
            after: None,
        };
        let empty = reply(AccountOperationResult::BotPods { pods: Vec::new() });
        let result = exchange(&empty[..], Vec::new(), list("account"));
        assert_eq!(
            matches!(result, Ok(AccountOperationResult::BotPods { pods }) if pods.is_empty()),
            ok
        );
        assert!(exchange(&empty[..], Vec::new(), list("other")).is_err());
        assert!(exchange(&session[..], Vec::new(), list("account")).is_err());
        let cancelled = reply(AccountOperationResult::Cancelled);
        assert!(exchange(&cancelled[..], Vec::new(), list("account")).is_err());
    }
}

#[test]
fn root_and_agent_endpoint_resolve_for_both_explicit_and_default_installs() {
    let dir = TempDir::new().unwrap();
    let abs = dir.path().to_string_lossy().into_owned();
    let channel = dir.path().join("channel-default");

    assert_eq!(
        resolve_root_from(Some(abs.clone()), Some(channel.clone())).unwrap(),
        dir.path()
    );
    assert_eq!(
        resolve_root_from(None, Some(channel.clone())).unwrap(),
        channel
    );
    assert!(resolve_root_from(Some("relative/path".into()), Some(channel)).is_err());
    assert!(resolve_root_from(None, None).is_err());

    let seg = koru_channel::segment();
    let default_ep = agent_endpoint_from(None, seg).unwrap();
    let expected_default = Endpoint::for_service(koru_ipc::AGENT, seg).unwrap();
    assert_eq!(default_ep, expected_default);

    let rooted_ep = agent_endpoint_from(Some(abs.clone()), seg).unwrap();
    let expected_rooted =
        Endpoint::for_service_channel_root(koru_ipc::AGENT, seg, dir.path()).unwrap();
    assert_eq!(rooted_ep, expected_rooted);
    assert_ne!(default_ep.name(), rooted_ep.name());
    assert!(agent_endpoint_from(Some("not-absolute".into()), seg).is_err());
}

// ---------------------------------------------------------------------------
// 1b. A helper and an Agent of different protocols
// ---------------------------------------------------------------------------

fn rejoin() -> Operation {
    Operation::Connect {
        intent: BotSessionIntent::Rejoin,
        desktop: false,
        selector: "m1.fixture".into(),
        client: "a".repeat(64),
        pod_id: None,
    }
}

/// What an Agent that speaks `agent` answers this helper's hello with.
fn turned_away_by(agent: u32) -> Vec<u8> {
    frame::encode(
        FRAME_VERSION,
        &AgentGreeting::Refused {
            what: "protocol".into(),
            ours: agent,
            theirs: PROTOCOL_VERSION,
            message: "one of them has to be updated".into(),
        },
    )
    .unwrap()
}

#[test]
fn a_helper_an_agent_on_57_turns_away_says_so_in_one_fixed_line() {
    // 58 is where the helper learned to say this; the Agent it was written
    // against is the one before.
    assert!(PROTOCOL_VERSION >= 58);
    let mut sent = Vec::new();
    let error = exchange(&turned_away_by(57)[..], &mut sent, rejoin()).unwrap_err();
    // Key for key and in this order: `expected` is the Agent's protocol and
    // `actual` this helper's.
    assert_eq!(
        incompatible_helper_line(&error).unwrap(),
        format!(r#"{{"error":"incompatible_helper","expected":57,"actual":{PROTOCOL_VERSION}}}"#)
    );
    // The hello is all that Agent was sent: nothing was asked of it.
    assert_eq!(
        sent,
        frame::encode(
            FRAME_VERSION,
            &ShellHello {
                product: "koru-bot-session".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                protocol_version: PROTOCOL_VERSION,
            },
        )
        .unwrap()
    );
}

#[test]
fn any_agent_of_another_protocol_is_named_and_no_other_failure_is() {
    for agent in [0, PROTOCOL_VERSION - 1, PROTOCOL_VERSION + 1] {
        for operation in [
            rejoin(),
            Operation::List {
                expected: (3, "account".into()),
                after: None,
            },
        ] {
            let error = exchange(&turned_away_by(agent)[..], Vec::new(), operation).unwrap_err();
            let line = incompatible_helper_line(&error).unwrap();
            let read: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(
                read,
                json!({ "error": "incompatible_helper", "expected": agent, "actual": PROTOCOL_VERSION })
            );
            assert!(!line.contains('\n'));
        }
    }

    // An Agent that welcomes the helper while speaking another protocol is
    // the same mismatch.
    let welcome = |protocol_version| {
        frame::encode(
            FRAME_VERSION,
            &AgentGreeting::Welcome(Box::new(AgentWelcome {
                agent_version: "fixture".into(),
                protocol_version,
                device_id: "device".into(),
                instance_id: "boot".into(),
                sync: Default::default(),
            })),
        )
        .unwrap()
    };
    let error = exchange(&welcome(PROTOCOL_VERSION - 1)[..], Vec::new(), rejoin()).unwrap_err();
    assert!(incompatible_helper_line(&error).is_some());

    // Everything else stays the bare refusal it was: a greeting refused for
    // another reason, an Agent that hangs up, an account that is not signed
    // in, and a refusal that names this helper's own protocol.
    let other_reason = frame::encode(
        FRAME_VERSION,
        &AgentGreeting::Refused {
            what: "product".into(),
            ours: PROTOCOL_VERSION - 1,
            theirs: PROTOCOL_VERSION,
            message: String::new(),
        },
    )
    .unwrap();
    let mut signed_out = welcome(PROTOCOL_VERSION);
    signed_out.extend(
        frame::encode(
            FRAME_VERSION,
            &FromAgent::Response {
                id: 1,
                body: Response::Account {
                    state: AccountState::default(),
                },
            },
        )
        .unwrap(),
    );
    for stream in [
        other_reason,
        Vec::new(),
        signed_out,
        turned_away_by(PROTOCOL_VERSION),
    ] {
        let error = exchange(&stream[..], Vec::new(), rejoin()).unwrap_err();
        assert_eq!(incompatible_helper_line(&error), None);
    }
    assert_eq!(incompatible_helper_line(&denied()), None);
}

#[test]
fn prepare_passes_on_the_turned_away_line_and_only_that_line() {
    for (agent, helper) in [(57, 58), (0, 0), (u32::MAX, u32::MAX)] {
        let line =
            format!(r#"{{"error":"incompatible_helper","expected":{agent},"actual":{helper}}}"#);
        assert!(is_incompatible_helper_line(&line), "{line}");
        // The whole line and its end fit in what `prepare` reads of a host.
        assert!(line.len() as u64 + 1 <= route::HOST_FIRST_LINE_BYTES);
    }
    // What this helper says is that line.
    let said = incompatible_helper_line(&incompatible(57)).unwrap();
    assert!(is_incompatible_helper_line(&said));
    for other in [
        "",
        "ready",
        r#"{"error":"incompatible_helper"}"#,
        r#"{"error":"incompatible_helper","expected":57,"actual":58"#,
        r#"{"error":"incompatible_helper","expected":57,"actual":58} "#,
        r#"{"error":"incompatible_helper","expected":057,"actual":58}"#,
        r#"{"error":"incompatible_helper","expected":-1,"actual":58}"#,
        r#"{"error":"incompatible_helper","expected":57,"actual":4294967296}"#,
        r#"{"error":"incompatible_helper","expected":57,"actual":58,"more":1}"#,
        r#"{"error":"incompatible_helper","actual":58,"expected":57}"#,
        r#"{"error":"other","expected":57,"actual":58}"#,
    ] {
        assert!(!is_incompatible_helper_line(other), "{other}");
    }
    // None of it is a status the host reports, so its exit stays a failure.
    assert_eq!(route::map_host_status_event(&said), None);
}

#[test]
fn the_helper_answers_which_protocol_it_speaks_and_nothing_else_is_that_question() {
    let args = |words: &[&str]| {
        words
            .iter()
            .map(|word| (*word).to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        protocol_version_answer(&args(&["--protocol-version"])),
        Some(PROTOCOL_VERSION.to_string())
    );
    for other in [
        &[][..],
        &["--protocol-version", "58"],
        &["--Protocol-Version"],
        &["protocol-version"],
        &["pods", "--protocol-version"],
    ] {
        assert_eq!(protocol_version_answer(&args(other)), None);
    }
}

/// A helper from before the question takes it for a subcommand it does not
/// have: it fails before it opens anything, and its caller sees a non-zero
/// exit and no output. That is still what this helper does with a word it
/// does not know.
#[tokio::test]
async fn a_word_the_helper_does_not_know_fails_having_done_nothing() {
    for words in [&["--version"][..], &["--protocol"], &["wake"]] {
        let args = words
            .iter()
            .map(|word| (*word).to_owned())
            .collect::<Vec<_>>();
        assert_eq!(protocol_version_answer(&args), None);
        let error = run_carrier_subcommand(&args).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }
}

#[test]
fn a_listed_pod_is_printed_with_every_value_the_agent_reported() {
    use koru_agent_wire::{
        BotPod, PodPlan, PodPowerState, PodProviderCapability, PodResizeBlocker,
        PodResizeBlockerCode, PodResizeState,
    };
    let pod = BotPod {
        id: "00000000-0000-4000-8000-000000000001".into(),
        bots: vec!["00000000-0000-4000-8000-0000000000b1".into()],
        status: "sleeping".into(),
        name: "Studio".into(),
        region: "eu".into(),
        desktop: true,
        hosted_count: Some(30),
        hosted_limit: Some(30),
        active_limit: Some(3),
        active_now: Some(0),
        queued_now: Some(0),
        desktop_count: Some(1),
        desktop_limit: Some(2),
        disk_gb: Some(20),
        disk_free_mb: Some(1_024),
        protocol_version: Some(4),
        power_state: Some(PodPowerState::Sleeping),
        can_admit_bot: Some(false),
        can_admit_desktop: Some(true),
        disk_used_mb: Some(19_456),
        verified_provider_capabilities: [(
            "claude".to_owned(),
            vec![
                PodProviderCapability::DirectChat,
                PodProviderCapability::Room,
                PodProviderCapability::Routine,
            ],
        )]
        .into(),
        effective_plan: Some(PodPlan::Starter),
        requested_plan: Some(PodPlan::Pro),
        resize_state: Some(PodResizeState::BlockedOverQuota),
        resize_blockers: vec![PodResizeBlocker {
            code: PodResizeBlockerCode::OverBots,
            current: Some(30),
            target: Some(12),
        }],
    };
    let line = pod_line(&pod).unwrap();
    assert!(!line.contains('\n'));
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap(),
        json!({
            "id": "00000000-0000-4000-8000-000000000001",
            "bots": ["00000000-0000-4000-8000-0000000000b1"],
            "status": "sleeping",
            "name": "Studio",
            "region": "eu",
            "desktop": true,
            "hosted_count": 30,
            "hosted_limit": 30,
            "active_limit": 3,
            "active_now": 0,
            "queued_now": 0,
            "desktop_count": 1,
            "desktop_limit": 2,
            "disk_gb": 20,
            "disk_free_mb": 1_024,
            "protocol_version": 4,
            "power_state": "sleeping",
            "can_admit_bot": false,
            "can_admit_desktop": true,
            "disk_used_mb": 19_456,
            "verified_provider_capabilities": { "claude": ["direct_chat", "room", "routine"] },
            "effective_plan": "starter",
            "requested_plan": "pro",
            "resize_state": "blocked_over_quota",
            "resize_blockers": [{ "code": "over_bots", "current": 30, "target": 12 }],
        })
    );
    // The reader beside Koru reads the line back as the same Pod.
    assert!(serde_json::from_str::<BotPod>(&line).unwrap() == pod);

    // A Pod whose service reports none of it prints as it did at protocol 57.
    let before = BotPod {
        id: "00000000-0000-4000-8000-000000000001".into(),
        status: "online".into(),
        name: "Studio".into(),
        region: "eu".into(),
        ..Default::default()
    };
    assert_eq!(
        serde_json::from_str::<Value>(&pod_line(&before).unwrap()).unwrap(),
        json!({
            "id": "00000000-0000-4000-8000-000000000001",
            "bots": [],
            "status": "online",
            "name": "Studio",
            "region": "eu",
            "desktop": false,
        })
    );
}

#[test]
fn only_an_admitted_session_is_a_peer_to_dial() {
    // Every other answer to a session open is a reason, and the helper has
    // nothing to connect to.
    use koru_agent_wire::BotSessionOutcome as Outcome;
    for outcome in [
        Outcome::Waking,
        Outcome::Sleeping,
        Outcome::InUse,
        Outcome::Held,
        Outcome::Capacity,
        Outcome::Conflict,
        Outcome::WakeFailed,
        Outcome::CapabilityUnverified,
        Outcome::ExecutableUnverified,
        Outcome::BindingChanged,
        Outcome::Unavailable,
    ] {
        let code = outcome.code();
        let result = AccountOperationResult::BotSession {
            request: "request".into(),
            outcome,
        };
        // The reason is not lost on the way: the error names it.
        let error = admitted(result).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(error.to_string().ends_with(&format!(": {code}")), "{error}");
    }
    let (request, peer) = admitted(AccountOperationResult::BotSession {
        request: "request".into(),
        outcome: Outcome::Admitted {
            peer: "peer".into(),
        },
    })
    .unwrap();
    assert_eq!((request.as_str(), peer.as_str()), ("request", "peer"));
    assert!(admitted(AccountOperationResult::Cancelled).is_err());
}

// ---------------------------------------------------------------------------
// 1c. Which protocol a session open names, and a Pod that is not running
// ---------------------------------------------------------------------------

/// One request of this helper, as the Agent receives it.
fn asked(id: u64, command: AccountCommand) -> Vec<u8> {
    frame::encode(
        FRAME_VERSION,
        &FromShell::Request {
            id,
            body: Request::Account {
                command,
                expected_owner_scope: (id == 2 || id == 4).then_some(3),
            },
        },
    )
    .unwrap()
}

/// Everything this helper writes for a session open that asked the listing
/// `pages` times first, with the open naming `protocol`.
fn open_written(operation: &Operation, after: &[Option<&str>], protocol: Option<u32>) -> Vec<u8> {
    let Operation::Connect {
        intent,
        desktop,
        selector,
        client,
        pod_id,
    } = operation
    else {
        panic!("a session open");
    };
    let mut written = frame::encode(
        FRAME_VERSION,
        &ShellHello {
            product: "koru-bot-session".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            protocol_version: PROTOCOL_VERSION,
        },
    )
    .unwrap();
    written.extend(asked(1, AccountCommand::Status));
    for after in after {
        written.extend(asked(
            4,
            AccountCommand::ListBotPods {
                account: "account".into(),
                after: after.map(str::to_owned),
            },
        ));
    }
    written.extend(asked(
        2,
        AccountCommand::OpenBotSession {
            account: "account".into(),
            intent: *intent,
            desktop: *desktop,
            selector: selector.clone(),
            client: client.clone(),
            pod_id: pod_id.clone(),
            protocol,
            wake: false,
            wake_reason: None,
            chat_claim_id: None,
        },
    ));
    written.extend(asked(3, AccountCommand::Status));
    written
}

/// What an Agent answers a session open with, having first answered each
/// listing in `listings`.
fn agent_answers(listings: Vec<AccountOperationResult>) -> Vec<u8> {
    let status = |id| FromAgent::Response {
        id,
        body: Response::Account {
            state: AccountState {
                active_scope: 3,
                active_account_id: Some("account".into()),
                stage: AccountStage::SignedIn,
                ..Default::default()
            },
        },
    };
    let mut frames = vec![status(1)];
    for (index, result) in listings.into_iter().enumerate() {
        let generation = 20 + index as u64;
        frames.push(FromAgent::Response {
            id: 4,
            body: Response::AccountQueued {
                owner_scope: 3,
                generation,
            },
        });
        frames.push(FromAgent::Push {
            body: Push::AccountResult {
                owner_scope: 3,
                generation,
                result,
            },
        });
    }
    frames.push(FromAgent::Response {
        id: 2,
        body: Response::AccountQueued {
            owner_scope: 3,
            generation: 7,
        },
    });
    frames.push(FromAgent::Push {
        body: Push::AccountResult {
            owner_scope: 3,
            generation: 7,
            result: AccountOperationResult::BotSession {
                request: "request".into(),
                outcome: BotSessionOutcome::Admitted {
                    peer: "peer".into(),
                },
            },
        },
    });
    frames.push(status(3));
    let mut stream = frame::encode(
        FRAME_VERSION,
        &AgentGreeting::Welcome(Box::new(AgentWelcome {
            agent_version: "fixture".into(),
            protocol_version: PROTOCOL_VERSION,
            device_id: "device".into(),
            instance_id: "boot".into(),
            sync: Default::default(),
        })),
    )
    .unwrap();
    for message in frames {
        stream.extend(frame::encode(FRAME_VERSION, &message).unwrap());
    }
    stream
}

const POD: &str = "00000000-0000-4000-8000-000000000001";

fn listed(id: &str, bots: &[String], protocol_version: Option<u32>) -> koru_agent_wire::BotPod {
    koru_agent_wire::BotPod {
        id: id.into(),
        bots: bots.to_vec(),
        status: "online".into(),
        protocol_version,
        ..Default::default()
    }
}

#[test]
fn a_session_open_names_protocol_4_only_for_a_pod_the_listing_says_speaks_it() {
    let named = Operation::Connect {
        intent: BotSessionIntent::Login,
        desktop: false,
        selector: "m1.fixture".into(),
        client: "a".repeat(64),
        pod_id: Some(POD.into()),
    };
    for (reported, sent) in [
        (Some(4), Some(4)),
        // A protocol 3 Pod and a Pod whose service reports no version get
        // the request they always got.
        (Some(3), None),
        (None, None),
        // A number this helper does not know is not protocol 4 either.
        (Some(5), None),
    ] {
        let mut written = Vec::new();
        let pods = vec![listed(POD, &[], reported)];
        let answer = agent_answers(vec![AccountOperationResult::BotPods { pods }]);
        assert!(exchange(&answer[..], &mut written, clone_of(&named)).is_ok());
        assert_eq!(written, open_written(&named, &[None], sent), "{reported:?}");
    }

    // A listing that does not hold the Pod, and one that could not be read,
    // say nothing about it: the open is the one every service answers.
    for listing in [
        AccountOperationResult::BotPods {
            pods: vec![listed("00000000-0000-4000-8000-000000000002", &[], Some(4))],
        },
        AccountOperationResult::Cancelled,
    ] {
        let mut written = Vec::new();
        let answer = agent_answers(vec![listing]);
        assert!(exchange(&answer[..], &mut written, clone_of(&named)).is_ok());
        assert_eq!(written, open_written(&named, &[None], None));
    }
}

#[test]
fn an_open_that_names_no_pod_asks_about_the_pod_that_hosts_the_bot() {
    use protocol::{ParsedRequest, parse_request};
    let selector = sample_selector("m1", "claude", "default", "");
    let ParsedRequest::Move(parsed) = parse_request(&selector).unwrap() else {
        panic!("a move selector");
    };
    let bot = Uuid::parse_str(&parsed.info.bot).unwrap().to_string();
    let rejoining = Operation::Connect {
        intent: BotSessionIntent::Rejoin,
        desktop: false,
        selector,
        client: "a".repeat(64),
        pod_id: None,
    };

    // The Bot lives on a protocol 4 Pod: the open says so.
    let mut written = Vec::new();
    let pods = vec![
        listed("00000000-0000-4000-8000-000000000002", &[], Some(3)),
        listed(POD, std::slice::from_ref(&bot), Some(4)),
    ];
    let answer = agent_answers(vec![AccountOperationResult::BotPods { pods }]);
    assert!(exchange(&answer[..], &mut written, clone_of(&rejoining)).is_ok());
    assert_eq!(written, open_written(&rejoining, &[None], Some(4)));

    // It lives on a protocol 3 Pod, or the account has no Pod: today's
    // request, byte for byte.
    for pods in [
        vec![listed(POD, std::slice::from_ref(&bot), Some(3))],
        Vec::new(),
    ] {
        let mut written = Vec::new();
        let answer = agent_answers(vec![AccountOperationResult::BotPods { pods }]);
        assert!(exchange(&answer[..], &mut written, clone_of(&rejoining)).is_ok());
        assert_eq!(written, open_written(&rejoining, &[None], None));
    }

    // A full page that does not hold the Bot is followed by the next one.
    let page: Vec<_> = (0..64)
        .map(|n| {
            listed(
                &format!("00000000-0000-4000-8000-0000000001{n:02x}"),
                &[],
                Some(3),
            )
        })
        .collect();
    let last = page.last().unwrap().id.clone();
    let mut written = Vec::new();
    let answer = agent_answers(vec![
        AccountOperationResult::BotPods { pods: page },
        AccountOperationResult::BotPods {
            pods: vec![listed(POD, std::slice::from_ref(&bot), Some(4))],
        },
    ]);
    assert!(exchange(&answer[..], &mut written, clone_of(&rejoining)).is_ok());
    assert_eq!(
        written,
        open_written(&rejoining, &[None, Some(&last)], Some(4))
    );

    // A selector that names no Bot asks nothing first, as before.
    let mut written = Vec::new();
    let answer = agent_answers(Vec::new());
    assert!(exchange(&answer[..], &mut written, rejoin()).is_ok());
    assert_eq!(written, open_written(&rejoin(), &[], None));
}

/// A Bot's first move names no Pod and no Pod hosts the Bot yet: the service
/// picks the Pod. The older request cannot name Muse at all, so a first move
/// that sent it could never start a Muse Bot.
#[test]
fn a_first_move_speaks_protocol_4_when_every_pod_of_the_account_does() {
    const OTHER: &str = "00000000-0000-4000-8000-000000000002";
    let first_move = |provider: &str| Operation::Connect {
        intent: BotSessionIntent::Offer,
        desktop: false,
        selector: sample_selector("m1", provider, "default", ""),
        client: "a".repeat(64),
        pod_id: None,
    };
    let sent = |operation: &Operation, listings: Vec<AccountOperationResult>| {
        let mut written = Vec::new();
        let answer = agent_answers(listings);
        assert!(exchange(&answer[..], &mut written, clone_of(operation)).is_ok());
        written
    };
    let pods = |pods| AccountOperationResult::BotPods { pods };

    // One protocol 4 Pod, or several: whichever the service picks speaks it.
    // The rule is about the Pods, not the agent.
    for provider in ["muse", "claude"] {
        let moving = first_move(provider);
        for listing in [
            vec![listed(POD, &[], Some(4))],
            vec![listed(POD, &[], Some(4)), listed(OTHER, &[], Some(4))],
        ] {
            assert_eq!(
                sent(&moving, vec![pods(listing)]),
                open_written(&moving, &[None], Some(4)),
                "{provider}"
            );
        }
    }

    // Any Pod that does not speak it, or does not say: the service may pick
    // that one, so the request is the one every service answers.
    let moving = first_move("muse");
    for other in [Some(3), None, Some(5)] {
        let listing = vec![listed(POD, &[], Some(4)), listed(OTHER, &[], other)];
        assert_eq!(
            sent(&moving, vec![pods(listing)]),
            open_written(&moving, &[None], None),
            "{other:?}"
        );
    }

    // No Pod at all, and a listing that could not be read, say nothing.
    for listing in [pods(Vec::new()), AccountOperationResult::Cancelled] {
        assert_eq!(
            sent(&moving, vec![listing]),
            open_written(&moving, &[None], None)
        );
    }

    // Every page counts: a later page with an older Pod decides it, and so
    // does a later page that could not be read.
    let page: Vec<_> = (0..64)
        .map(|n| {
            listed(
                &format!("00000000-0000-4000-8000-0000000001{n:02x}"),
                &[],
                Some(4),
            )
        })
        .collect();
    let last = page.last().unwrap().id.clone();
    for (second, protocol) in [
        (pods(vec![listed(POD, &[], Some(4))]), Some(4)),
        (pods(Vec::new()), Some(4)),
        (pods(vec![listed(POD, &[], Some(3))]), None),
        (AccountOperationResult::Cancelled, None),
    ] {
        assert_eq!(
            sent(&moving, vec![pods(page.clone()), second]),
            open_written(&moving, &[None, Some(&last)], protocol),
            "{protocol:?}"
        );
    }
}

fn clone_of(operation: &Operation) -> Operation {
    match operation {
        Operation::Connect {
            intent,
            desktop,
            selector,
            client,
            pod_id,
        } => Operation::Connect {
            intent: *intent,
            desktop: *desktop,
            selector: selector.clone(),
            client: client.clone(),
            pod_id: pod_id.clone(),
        },
        Operation::List { expected, after } => Operation::List {
            expected: expected.clone(),
            after: after.clone(),
        },
    }
}

#[test]
fn a_pod_that_sleeps_or_is_waking_is_told_apart_from_every_other_refusal() {
    let refused = |outcome| {
        admitted(AccountOperationResult::BotSession {
            request: "request".into(),
            outcome,
        })
        .unwrap_err()
    };
    assert_eq!(
        pod_resting(&refused(BotSessionOutcome::Sleeping)),
        Some("sleeping")
    );
    assert_eq!(
        pod_resting(&refused(BotSessionOutcome::Waking)),
        Some("waking")
    );
    // Every other answer keeps the host's reconnect schedule as it was. An
    // account asked too often reads `unavailable`, which is one of them.
    for outcome in [
        BotSessionOutcome::InUse,
        BotSessionOutcome::Held,
        BotSessionOutcome::Capacity,
        BotSessionOutcome::Conflict,
        BotSessionOutcome::WakeFailed,
        BotSessionOutcome::CapabilityUnverified,
        BotSessionOutcome::ExecutableUnverified,
        BotSessionOutcome::BindingChanged,
        BotSessionOutcome::Unavailable,
    ] {
        assert_eq!(pod_resting(&refused(outcome)), None);
    }
    assert_eq!(pod_resting(&denied()), None);
    assert_eq!(pod_resting(&io::Error::from(io::ErrorKind::TimedOut)), None);

    // A Pod that has not verified the Bot's agent says so before anything
    // is sent, and that is neither of the two above nor a lost connection.
    assert_eq!(
        agent_unverified(&refused(BotSessionOutcome::CapabilityUnverified)),
        Some("capability_unverified")
    );
    assert_eq!(
        agent_unverified(&refused(BotSessionOutcome::ExecutableUnverified)),
        Some("executable_unverified")
    );
    for outcome in [
        BotSessionOutcome::Sleeping,
        BotSessionOutcome::Waking,
        BotSessionOutcome::InUse,
        BotSessionOutcome::Held,
        BotSessionOutcome::Capacity,
        BotSessionOutcome::Conflict,
        BotSessionOutcome::WakeFailed,
        BotSessionOutcome::BindingChanged,
        BotSessionOutcome::Unavailable,
    ] {
        assert_eq!(agent_unverified(&refused(outcome)), None);
    }
    assert_eq!(agent_unverified(&denied()), None);
    assert_eq!(
        route::map_host_status_event("capability_unverified"),
        Some(10)
    );
    assert_eq!(
        route::map_host_status_event("executable_unverified"),
        Some(11)
    );

    // The host says which answer it got, in its line and in its exit code,
    // and neither collides with a code that already means something else.
    assert_eq!(route::map_host_status_event("sleeping"), Some(8));
    assert_eq!(route::map_host_status_event("waking"), Some(9));
    assert_eq!(route::resting_exit("sleeping"), 8);
    assert_eq!(route::resting_exit("waking"), 9);
    for event in [
        "ready",
        "busy",
        "held",
        "unavailable",
        "integration",
        "provider-start",
        "model-failed",
        "model-timeout",
    ] {
        let code = route::map_host_status_event(event).unwrap();
        assert!(!(8..=11).contains(&code), "{event}");
    }
}

// ---------------------------------------------------------------------------
// 2. Protocol: selector parsing, HMAC proofs, tickets, siblings, file locks
// ---------------------------------------------------------------------------

fn sample_selector(prefix: &str, provider: &str, model: &str, suffix: &str) -> String {
    let thread = "6".repeat(32);
    let scope = format!(
        "{}{}{}{}{}",
        "1".repeat(32),
        "2".repeat(32),
        "3".repeat(32),
        "4".repeat(32),
        "5".repeat(32)
    );
    let model_hex = protocol::hex_encode(model.as_bytes());
    let digest = "a".repeat(64);
    format!("{prefix}.{thread}.{scope}.{provider}.{model_hex}.{digest}.2.0{suffix}")
}

#[test]
fn selector_parsing_accepts_pool_variants_and_rejects_malformed() {
    use protocol::{ControlKind, MovePrefix, ParsedRequest, parse_request};

    let s = sample_selector(
        "s1",
        "claude",
        "claude-sonnet-4-5[1m]",
        ".light.tools-koru-treg",
    );
    let ParsedRequest::Move(m) = parse_request(&s).unwrap() else {
        panic!("expected move");
    };
    assert_eq!(m.prefix, MovePrefix::Shared);
    assert!(m.light);
    assert_eq!(m.selected_tools, vec!["koru", "treg"]);
    assert_eq!(m.info.provider, "claude");
    assert_eq!(m.info.model, "claude-sonnet-4-5[1m]");
    assert_eq!(m.info.bot, "4".repeat(32));
    assert_eq!(m.info.owner, "1".repeat(32));
    assert_eq!(m.info.thread, "6".repeat(32));
    assert!(m.canonical.starts_with("m1."));
    assert!(!m.canonical.contains(".light"));
    assert!(!m.canonical.contains(".tools-"));

    // `.light` is forbidden for m1/a1.
    assert!(parse_request(&sample_selector("m1", "grok", "default", ".light")).is_err());
    assert!(parse_request(&sample_selector("a1", "grok", "default", ".light")).is_err());
    // `[1m]` suffix is only allowed for Claude.
    assert!(parse_request(&sample_selector("s1", "grok", "grok-4[1m]", "")).is_err());
    // Duplicate or unknown tool tokens rejected.
    assert!(parse_request(&sample_selector("s1", "codex", "gpt-5", ".tools-treg-treg")).is_err());
    assert!(parse_request(&sample_selector("s1", "codex", "gpt-5", ".tools-evil")).is_err());
    // Dynamic tool id x<32hex> accepted.
    let dyn_tool = format!(".tools-x{}", "b".repeat(32));
    assert!(parse_request(&sample_selector("s1", "codex", "gpt-5", &dyn_tool)).is_ok());

    // Control selectors.
    for (prefix, kind) in [
        ("r1", ControlKind::Return),
        ("c1", ControlKind::View),
        ("l1", ControlKind::Light),
        ("d1", ControlKind::Desktop),
    ] {
        let req = format!("{prefix}.{}", "4".repeat(32));
        assert_eq!(
            parse_request(&req).unwrap(),
            ParsedRequest::Control {
                kind,
                bot: "4".repeat(32)
            }
        );
        assert!(parse_request(&format!("{prefix}.{}", "0".repeat(32))).is_err());
        assert!(parse_request(&format!("{req}.tools-koru")).is_err());
    }
}

#[test]
fn remote_hmac_proof_matches_preview_rs_and_route_py_byte_for_byte() {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;

    let owner = "1".repeat(32);
    let bot = "4".repeat(32);
    let thread = "6".repeat(32);
    let key = format!("{}{}", protocol::REMOTE_PREFIX, "a".repeat(56));
    let challenge = [0x63u8; 16]; // b'c' * 16
    let nonce = [0x6eu8; 32]; // b'n' * 32

    let got =
        protocol::proof_for(&key, &owner, &bot, &thread, b"worker", &challenge, &nonce).unwrap();

    // Independent reference matching preview.rs:Ticket::proof & pilot_test.py.
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).unwrap();
    mac.update(b"koru/resident-remote/v1\0");
    mac.update(b"worker");
    mac.update(&challenge);
    mac.update(&nonce);
    mac.update(Uuid::parse_str(&owner).unwrap().as_bytes());
    mac.update(Uuid::parse_str(&bot).unwrap().as_bytes());
    mac.update(Uuid::parse_str(&thread).unwrap().as_bytes());
    let expected: [u8; 32] = mac.finalize().into_bytes().into();

    assert_eq!(got, expected);
    assert!(protocol::verify_proof(
        &key, &owner, &bot, &thread, b"worker", &challenge, &nonce, &expected
    ));
    assert!(!protocol::verify_proof(
        &key, &owner, &bot, &thread, b"routine", &challenge, &nonce, &expected
    ));
    assert!(!protocol::verify_proof(
        &key,
        &"8".repeat(32),
        &bot,
        &thread,
        b"worker",
        &challenge,
        &nonce,
        &expected
    ));
}

#[test]
fn tickets_and_pool_sibling_validation_match_cloud_routes() {
    use protocol::{ActiveTicket, RouteInfo, StartingTicket, validate_siblings};

    let info = RouteInfo {
        bot: "4".repeat(32),
        thread: "6".repeat(32),
        owner: "1".repeat(32),
        model: "default".into(),
        provider: "codex".into(),
    };
    let starting = StartingTicket::for_info(&info);
    let starting_bytes = protocol::canonical_json_bytes(&starting.to_value()).unwrap();
    let bot_uuid = Uuid::parse_str(&info.bot).unwrap();
    let parsed_route =
        koru_agent_accounts::cloud_routes::Route::starting(bot_uuid, &starting_bytes).unwrap();
    assert_eq!(parsed_route.bot, bot_uuid);
    assert!(parsed_route.remote);

    // 6+ Pool remote siblings are allowed when pool = true.
    let mut siblings = Vec::new();
    for i in 1u8..=6 {
        let sib_info = RouteInfo {
            bot: format!("{i:02x}").repeat(16),
            thread: format!("{:02x}", i + 0x20).repeat(16),
            owner: info.owner.clone(),
            model: "default".into(),
            provider: "codex".into(),
        };
        let bytes = protocol::canonical_json_bytes(&StartingTicket::for_info(&sib_info).to_value())
            .unwrap();
        siblings.push((format!("vm-{}.json", sib_info.bot), bytes));
    }
    assert!(validate_siblings(Some(&info), true, &siblings, true, true).is_ok());
    // Non-pool shared caps at 5.
    assert!(validate_siblings(Some(&info), true, &siblings, true, false).is_err());

    // Duplicate bot rejected even in pool mode.
    let mut dup = siblings.clone();
    dup.push((format!("vm-{}.json", info.bot), starting_bytes));
    assert!(validate_siblings(Some(&info), true, &dup, true, true).is_err());

    // ActiveTicket round-trip and validation.
    let ticket = ActiveTicket {
        bot: info.bot.clone(),
        owner: info.owner.clone(),
        thread: info.thread.clone(),
        model: "default".into(),
        provider: "codex".into(),
        port: 41234,
        key: protocol::mint_remote_key(),
        remote: true,
        chat_models: true,
        chat_threads: false,
        light: true,
        treg: false,
    };
    let raw = protocol::canonical_json_bytes(&ticket.to_value()).unwrap();
    let decoded = ActiveTicket::decode(&raw, Some(&info.bot)).unwrap();
    assert_eq!(decoded, ticket);
}

#[test]
fn a_muse_move_starts_only_on_a_pod_of_the_signed_in_account() {
    use protocol::{ACCOUNT_POD_ONLY, MovePrefix, PROVIDERS, ParsedRequest, parse_request};

    let read = |prefix: &str, provider: &str, suffix: &str| match parse_request(&sample_selector(
        prefix, provider, "model-a", suffix,
    )) {
        Ok(ParsedRequest::Move(selector)) => selector,
        other => panic!("{prefix} {provider}{suffix}: {other:?}"),
    };

    // Muse is one of the agents a move may name, on the signed-in account's
    // route, in either mode.
    assert!(PROVIDERS.contains(&"muse") && ACCOUNT_POD_ONLY.contains(&"muse"));
    for suffix in ["", ".light"] {
        let muse = read("s1", "muse", suffix);
        assert_eq!(muse.prefix, MovePrefix::Shared);
        assert_eq!(muse.info.provider, "muse");
        assert_eq!(muse.info.model, "model-a");
        assert_eq!(muse.light, !suffix.is_empty());
        assert!(muse.canonical.starts_with("m1.") && muse.canonical.contains(".muse."));
        assert!(muse.starts_on_its_route());
    }

    // Anywhere else the selector is still read, which sign-in and the
    // carrier rely on, and no move is started from it.
    for prefix in ["m1", "a1"] {
        for provider in ACCOUNT_POD_ONLY {
            assert!(
                !read(prefix, provider, "").starts_on_its_route(),
                "{prefix} {provider}"
            );
        }
        // The three agents of the older preview start where they did.
        for provider in ["grok", "claude", "codex"] {
            assert!(
                read(prefix, provider, "").starts_on_its_route(),
                "{prefix} {provider}"
            );
        }
    }
    for provider in PROVIDERS {
        assert!(read("s1", provider, "").starts_on_its_route(), "{provider}");
    }

    // `prepare` says nothing and starts nothing for a Muse move that names
    // another route: the first thing a move it accepts says is "starting".
    let dir = TempDir::new().unwrap();
    let state = koru_agent_accounts::cloud_routes::state_dir(dir.path());
    for prefix in ["m1", "a1"] {
        let mut events = Vec::new();
        let code = route::run_prepare(
            dir.path(),
            &state,
            Path::new("unused"),
            &sample_selector(prefix, "muse", "model-a", ""),
            |event| events.push(event.to_owned()),
        );
        assert_eq!(code, 2, "{prefix}");
        assert!(events.is_empty(), "{prefix}: {events:?}");
    }
    assert!(!state.exists());
}

#[test]
fn a_muse_ticket_is_read_and_an_agent_this_build_does_not_know_is_refused() {
    use protocol::{ActiveTicket, ParsedRequest, parse_request};

    let ticket = |provider: &str| ActiveTicket {
        bot: "4".repeat(32),
        owner: "1".repeat(32),
        thread: "6".repeat(32),
        model: "model-a".into(),
        provider: provider.into(),
        port: 41234,
        key: protocol::mint_remote_key(),
        remote: true,
        chat_models: true,
        chat_threads: false,
        light: true,
        treg: false,
    };
    let decode = |ticket: &ActiveTicket| {
        let raw = protocol::canonical_json_bytes(&ticket.to_value()).unwrap();
        ActiveTicket::decode(&raw, Some(&ticket.bot))
    };

    let muse = ticket("muse");
    assert_eq!(decode(&muse).unwrap(), muse);
    // Muse keeps one conversation on a Pod: a ticket that says otherwise is
    // not one this helper wrote.
    assert!(
        decode(&ActiveTicket {
            chat_threads: true,
            ..ticket("muse")
        })
        .is_err()
    );

    // This is what a helper built before an agent was added makes of it: the
    // selector and the ticket are each refused with a reason, and nothing
    // is started. Muse was that agent for every helper before this one.
    for unknown in ["other", "kimi", "devin", "Muse", "muse2", ""] {
        assert_eq!(
            parse_request(&sample_selector("s1", unknown, "model-a", "")),
            Err("invalid move selector fields".into()),
            "{unknown}"
        );
        assert_eq!(
            decode(&ticket(unknown)),
            Err("invalid active ticket".into()),
            "{unknown}"
        );
        let mut events = Vec::new();
        let dir = TempDir::new().unwrap();
        let code = route::run_prepare(
            dir.path(),
            &koru_agent_accounts::cloud_routes::state_dir(dir.path()),
            Path::new("unused"),
            &sample_selector("s1", unknown, "model-a", ""),
            |event| events.push(event.to_owned()),
        );
        assert_eq!(code, 2, "{unknown}");
        assert!(events.is_empty(), "{unknown}: {events:?}");
    }
    assert!(matches!(
        parse_request(&sample_selector("s1", "muse", "model-a", "")),
        Ok(ParsedRequest::Move(_))
    ));
}

#[test]
fn exclusive_lock_coordinates_with_std_shared_lock() {
    let dir = TempDir::new().unwrap();
    let lock_path = dir.path().join("vm-test.lock");
    let guard = protocol::ExclusiveLock::acquire(&lock_path, Duration::ZERO).unwrap();

    // A second exclusive acquire fails immediately.
    assert!(protocol::ExclusiveLock::acquire(&lock_path, Duration::ZERO).is_err());

    // A shared lock (like preview.rs) is blocked while held.
    let reader = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    assert!(reader.try_lock_shared().is_err());

    drop(guard);
    reader.try_lock_shared().unwrap();
    let _ = reader.unlock();
}

// ---------------------------------------------------------------------------
// 3. Routines: real engine.db v10 snapshot/restore + Handoff + idempotent replay
// ---------------------------------------------------------------------------

fn create_engine_v10_schema(conn: &rusqlite::Connection) {
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
        CREATE TABLE bots (
            id TEXT PRIMARY KEY,
            owner TEXT NOT NULL,
            name TEXT NOT NULL,
            avatar INTEGER,
            revision INTEGER NOT NULL DEFAULT 1,
            policy_revision INTEGER NOT NULL DEFAULT 1,
            settings BLOB NOT NULL,
            access BLOB NOT NULL,
            knowledge_pages BLOB NOT NULL DEFAULT X'5b5d',
            visibility TEXT NOT NULL DEFAULT 'private',
            paused INTEGER NOT NULL DEFAULT 0,
            lifecycle TEXT NOT NULL DEFAULT 'active'
        );
        CREATE TABLE threads (
            id TEXT PRIMARY KEY,
            bot TEXT NOT NULL REFERENCES bots(id),
            kind TEXT NOT NULL,
            title TEXT NOT NULL,
            revision INTEGER NOT NULL DEFAULT 1,
            created_at_ms INTEGER NOT NULL DEFAULT 0,
            updated_at_ms INTEGER NOT NULL DEFAULT 0,
            lifecycle TEXT NOT NULL DEFAULT 'active'
        );
        CREATE TABLE participants (
            thread TEXT NOT NULL REFERENCES threads(id),
            participant TEXT NOT NULL,
            kind TEXT NOT NULL,
            read_sequence INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (thread, participant)
        );
        CREATE TABLE conversation_settings (
            thread TEXT NOT NULL,
            bot TEXT NOT NULL REFERENCES bots(id),
            revision INTEGER NOT NULL DEFAULT 1,
            settings BLOB NOT NULL,
            PRIMARY KEY (thread, bot),
            FOREIGN KEY (thread, bot) REFERENCES participants(thread, participant)
        );
        CREATE TABLE messages (
            id TEXT PRIMARY KEY,
            thread TEXT NOT NULL REFERENCES threads(id),
            sequence INTEGER NOT NULL,
            sender TEXT NOT NULL,
            kind TEXT NOT NULL,
            payload BLOB NOT NULL,
            state TEXT NOT NULL,
            accepted_at_ms INTEGER NOT NULL,
            UNIQUE (thread, sequence)
        );
        CREATE TABLE obligations (
            id TEXT PRIMARY KEY,
            thread TEXT NOT NULL REFERENCES threads(id),
            message TEXT NOT NULL REFERENCES messages(id),
            bot TEXT NOT NULL REFERENCES bots(id),
            state TEXT NOT NULL,
            accepted_at_ms INTEGER NOT NULL
        );
        CREATE TABLE turns (
            id TEXT PRIMARY KEY,
            reply_message TEXT UNIQUE,
            thread TEXT NOT NULL REFERENCES threads(id),
            bot TEXT NOT NULL REFERENCES bots(id),
            grant BLOB NOT NULL,
            state TEXT NOT NULL,
            generation INTEGER NOT NULL,
            stopped INTEGER NOT NULL DEFAULT 0,
            details BLOB NOT NULL,
            created_at_ms INTEGER NOT NULL
        );
        CREATE TABLE routines (
            id TEXT PRIMARY KEY,
            bot TEXT NOT NULL REFERENCES bots(id),
            thread TEXT NOT NULL UNIQUE REFERENCES threads(id),
            created_by TEXT NOT NULL,
            revision INTEGER NOT NULL,
            grant_revision INTEGER NOT NULL,
            source_policy_revision INTEGER NOT NULL,
            name TEXT NOT NULL,
            objective TEXT NOT NULL,
            recurrence BLOB NOT NULL,
            access BLOB NOT NULL,
            initial_access BLOB NOT NULL,
            enabled INTEGER NOT NULL DEFAULT 0,
            first_enabled_at_ms INTEGER,
            effective_at_ms INTEGER NOT NULL,
            observed_through_ms INTEGER,
            next_due_ms INTEGER,
            created_at_ms INTEGER NOT NULL,
            updated_at_ms INTEGER NOT NULL,
            deleted_at_ms INTEGER,
            importance TEXT NOT NULL DEFAULT 'normal'
        );
        CREATE TABLE routine_occurrences (
            id TEXT PRIMARY KEY,
            routine TEXT NOT NULL REFERENCES routines(id),
            definition_revision INTEGER NOT NULL,
            occurrence_ms INTEGER NOT NULL,
            manual INTEGER NOT NULL,
            state TEXT NOT NULL,
            reason TEXT,
            message TEXT UNIQUE REFERENCES messages(id),
            reply TEXT REFERENCES messages(id),
            card TEXT UNIQUE REFERENCES messages(id),
            deadline_ms INTEGER,
            recorded_at_ms INTEGER NOT NULL,
            updated_at_ms INTEGER NOT NULL,
            review TEXT,
            reviewed_at_ms INTEGER
        );
        CREATE TABLE receipts (
            sender TEXT NOT NULL,
            id TEXT NOT NULL,
            digest BLOB NOT NULL,
            answer BLOB,
            accepted_at_ms INTEGER NOT NULL,
            PRIMARY KEY (sender, id)
        );",
    )
    .unwrap();
}

fn seed_bot_db(path: &Path, scope: &routines::Scope) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let conn = rusqlite::Connection::open(path).unwrap();
    create_engine_v10_schema(&conn);
    let main_thread = Uuid::new_v4().to_string();
    let settings = serde_json::to_vec(&json!({ "provider": scope.provider })).unwrap();
    let access = serde_json::to_vec(&json!({
        "workspace": scope.workspace,
        "destination": scope.workspace,
        "access": "default",
        "selected_pages": [],
    }))
    .unwrap();
    conn.execute(
        "INSERT INTO bots(id, owner, name, avatar, revision, policy_revision, settings, access) \
         VALUES(?1, ?2, 'TestBot', 7, 3, 2, ?3, ?4)",
        rusqlite::params![scope.bot, scope.owner, settings, access],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO threads(id, bot, kind, title) VALUES(?1, ?2, 'main', 'Main')",
        rusqlite::params![main_thread, scope.bot],
    )
    .unwrap();
}

#[test]
fn routines_pack_unpack_snapshot_restore_and_handoff_round_trip() {
    let dir_a = TempDir::new().unwrap();
    let dir_b = TempDir::new().unwrap();
    let scope = routines::Scope::from_parts(
        &Uuid::new_v4().to_string(),
        &Uuid::new_v4().to_string(),
        &Uuid::new_v4().to_string(),
        "codex",
    )
    .unwrap();

    let db_a = dir_a.path().join("bots").join("engine.db");
    let db_b = dir_b.path().join("bots").join("engine.db");
    seed_bot_db(&db_a, &scope);
    seed_bot_db(&db_b, &scope);

    // Build a full routine package (definition + importance + message + turn + occurrence + card).
    let routine_id = Uuid::new_v4().to_string();
    let r_thread = Uuid::new_v4().to_string();
    let created_by = Uuid::new_v4().to_string();
    // Order message IDs lexicographically to match `snapshot`'s `ORDER BY id`.
    let (msg_id, reply_id) = {
        let mut ids = [Uuid::new_v4().to_string(), Uuid::new_v4().to_string()];
        ids.sort();
        (ids[0].clone(), ids[1].clone())
    };
    let turn_id = Uuid::new_v4().to_string();
    let run_id = Uuid::new_v4().to_string();
    let card_id = Uuid::new_v4().to_string();

    let package = json!({
        "version": 1,
        "scope": scope.to_json(),
        "items": [{
            "definition": {
                "id": routine_id,
                "thread": r_thread,
                "created_by": created_by,
                "revision": 2,
                "grant_revision": 1,
                "name": "Headlines",
                "objective": "Fetch US headlines",
                "recurrence": { "type": "zoned", "cron": "*/15 * * * *", "zone": "UTC" },
                "enabled": 1,
                "first_enabled_at_ms": 1000,
                "effective_at_ms": 1000,
                "observed_through_ms": 2000,
                "next_due_ms": 3000,
                "created_at_ms": 1000,
                "updated_at_ms": 2000,
                "deleted_at_ms": Value::Null,
                "importance": "high",
            },
            "selection": { "model": "gpt-5", "reasoning": "medium", "fast": false },
            "messages": [
                {
                    "id": msg_id,
                    "sequence": 1,
                    "sender": "routine",
                    "kind": "words",
                    "payload": { "body": "Run now", "attachments": [] },
                    "state": "published",
                    "accepted_at_ms": 1500,
                },
                {
                    "id": reply_id,
                    "sequence": 2,
                    "sender": scope.bot,
                    "kind": "words",
                    "payload": { "body": "Top stories", "attachments": [] },
                    "state": "published",
                    "accepted_at_ms": 1600,
                }
            ],
            "turns": [{
                "id": turn_id,
                "reply_message": reply_id,
                "state": "answered",
                "generation": 1,
                "stopped": 0,
                "details": { "duration_ms": 100 },
                "created_at_ms": 1550,
            }],
            "runs": [{
                "id": run_id,
                "definition_revision": 2,
                "occurrence_ms": 1500,
                "manual": 0,
                "state": "answered",
                "reason": Value::Null,
                "message": msg_id,
                "reply": reply_id,
                "card": card_id,
                "deadline_ms": 1800,
                "recorded_at_ms": 1500,
                "updated_at_ms": 1600,
                "review": "pending",
                "reviewed_at_ms": Value::Null,
            }],
        }],
    });

    // Pack & unpack reject trailing garbage bytes.
    let mut packed = routines::pack(&package).unwrap();
    assert_eq!(routines::unpack(&packed).unwrap(), package);
    packed.push(0x00);
    assert!(routines::unpack(&packed).is_err());

    // Restore into db_a, snapshot back out, verify exact equality & main-thread card.
    routines::with_immediate_tx(&db_a, |tx| {
        routines::restore(tx, &scope, &package)?;
        assert_eq!(routines::snapshot(tx, &scope)?, package);
        let card_count: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE id = ?1 AND kind = 'thread_reference'",
                [&card_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(card_count, 1);
        Ok(())
    })
    .unwrap();

    // Test Handoff save/closed/finish idempotency + offline closed recovery in db_b!
    let state_b = koru_agent_accounts::cloud_routes::state_dir(dir_b.path());
    let bot_hex = Uuid::parse_str(&scope.bot).unwrap().simple().to_string();
    let owner_hex = Uuid::parse_str(&scope.owner).unwrap().simple().to_string();
    let thread_hex = Uuid::new_v4().simple().to_string();
    let ticket = protocol::ActiveTicket {
        bot: bot_hex.clone(),
        owner: owner_hex,
        thread: thread_hex,
        model: "default".into(),
        provider: "codex".into(),
        port: 44444,
        key: protocol::mint_remote_key(),
        remote: true,
        chat_models: true,
        chat_threads: false,
        light: true,
        treg: false,
    };
    let ticket_bytes = protocol::canonical_json_bytes(&ticket.to_value()).unwrap();
    protocol::atomic_write(&state_b.join(format!("vm-{bot_hex}.json")), &ticket_bytes).unwrap();

    let handoff = routines::Handoff::new(dir_b.path(), scope.clone()).unwrap();
    let blob = routines::pack(&package).unwrap();
    handoff.save("incoming", &ticket.to_value(), &blob).unwrap();
    handoff.mark_closed(&ticket.to_value()).unwrap();

    // First offline recovery succeeds, restores routines, removes ticket & handoff files.
    let mut events = Vec::new();
    let code = route::run_prepare(
        dir_b.path(),
        &state_b,
        Path::new("unused"),
        &format!("r1.{bot_hex}"),
        |ev| events.push(ev.to_owned()),
    );
    assert_eq!(code, 0);
    assert_eq!(events, vec!["local"]);
    assert!(!state_b.join(format!("vm-{bot_hex}.json")).exists());
    assert!(!handoff.record.exists());
    assert!(!handoff.package.exists());

    // Confirm routines actually landed in db_b!
    let conn_b = routines::open_ro(&db_b).unwrap();
    assert_eq!(routines::snapshot(&conn_b, &scope).unwrap(), package);
}

#[test]
fn handoff_binding_save_and_restore_accepts_pool_and_rejects_mismatches() {
    let dir = TempDir::new().unwrap();
    let scope = routines::Scope::from_parts(
        &"1".repeat(32).parse::<Uuid>().unwrap().to_string(),
        &"3".repeat(32).parse::<Uuid>().unwrap().to_string(),
        &"4".repeat(32).parse::<Uuid>().unwrap().to_string(),
        "codex",
    )
    .unwrap();
    let handoff = routines::Handoff::new(dir.path(), scope.clone()).unwrap();
    let selector = sample_selector("m1", "codex", "default", "");
    let ticket = protocol::ActiveTicket {
        bot: "4".repeat(32),
        owner: "1".repeat(32),
        thread: "6".repeat(32),
        model: "default".into(),
        provider: "codex".into(),
        port: 12345,
        key: protocol::mint_remote_key(),
        remote: true,
        chat_models: true,
        chat_threads: false,
        light: false,
        treg: false,
    };
    let cloud_rec = json!({
        "phase": "cloud",
        "scope": scope.to_json(),
        "ticket": protocol::json_fingerprint(&ticket.to_value()).unwrap(),
        "sha256": "a".repeat(64),
    });
    protocol::atomic_write(
        &handoff.record,
        &protocol::canonical_json_bytes(&cloud_rec).unwrap(),
    )
    .unwrap();

    let placement = "e".repeat(64);
    handoff
        .save_binding(&placement, 7, &selector, false, &ticket, None)
        .unwrap();

    let loaded = handoff.load_binding(&selector, false, &ticket).unwrap();
    assert_eq!(loaded.placement, placement);
    assert_eq!(loaded.revision, 7);
    assert!(!loaded.light);

    // Wrong mode or mutated ticket must be refused.
    assert!(handoff.load_binding(&selector, true, &ticket).is_err());
    let mut altered = ticket.clone();
    altered.port = 9999;
    assert!(handoff.load_binding(&selector, false, &altered).is_err());
}

// ---------------------------------------------------------------------------
// 4. Tools: dynamic Cloud MCP origin, SSRF IP checks, discovery, OAuth, Pencil
// ---------------------------------------------------------------------------

#[test]
fn cloud_mcp_config_derives_dynamically_from_env_without_hardcoding() {
    use tools::CloudMcpConfig;

    assert_eq!(CloudMcpConfig::resolve(None, None, None), None);
    assert_eq!(
        CloudMcpConfig::resolve(Some("http://127.0.0.1:8080"), None, None),
        None
    );

    let cfg = CloudMcpConfig::resolve(
        Some("https://api.example.test"),
        Some("https://us.api.example.test"),
        None,
    )
    .unwrap();
    assert_eq!(cfg.mcp_host, "mcp.example.test");
    assert_eq!(cfg.resource, "https://mcp.example.test/mcp");
    assert_eq!(cfg.issuer_host, "us.api.example.test");
    assert_eq!(cfg.issuer_origin, "https://us.api.example.test");

    // Regional API origin without explicit issuer derives both cleanly.
    let regional =
        CloudMcpConfig::resolve(Some("https://us.api.example.test"), None, None).unwrap();
    assert_eq!(regional.mcp_host, "mcp.example.test");
    assert_eq!(regional.issuer_host, "us.api.example.test");
}

#[test]
fn ssrf_public_ip_and_remote_url_validation() {
    for private in [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(172, 16, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)),
        IpAddr::V4(Ipv4Addr::new(169, 254, 169, 254)),
        IpAddr::V4(Ipv4Addr::new(100, 64, 0, 1)),
        IpAddr::V4(Ipv4Addr::new(224, 0, 0, 1)),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        IpAddr::V6("fc00::1".parse().unwrap()),
        IpAddr::V6("fe80::1".parse().unwrap()),
        IpAddr::V6("2001:db8::1".parse().unwrap()),
        IpAddr::V6("::ffff:127.0.0.1".parse().unwrap()),
    ] {
        assert!(!tools::is_public_ip(private), "should reject {private}");
    }
    for public in [
        IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
        IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)),
        IpAddr::V6("2606:4700:4700::1111".parse().unwrap()),
    ] {
        assert!(tools::is_public_ip(public), "should accept {public}");
    }

    for bad in [
        "http://example.org",
        "https://127.0.0.1/mcp",
        "https://10.0.0.1/mcp",
        "https://user@example.org/mcp",
        "https://mcp.example.test/mcp",
        "https://[::1]/",
        "https://example.org:3000/mcp",
        "https://example.org/mcp?key=hidden",
    ] {
        assert!(
            tools::validate_remote_url(bad, Some("mcp.example.test")).is_err(),
            "should reject {bad}"
        );
    }
    assert_eq!(
        tools::validate_remote_url("https://docs.example.org/mcp", Some("mcp.example.test"))
            .unwrap(),
        ("docs.example.org".into(), "/mcp".into())
    );
}

#[test]
fn tool_inventory_merges_grok_configs_and_omits_koru_when_unconfigured() {
    let dir = TempDir::new().unwrap();
    let home = dir.path();
    std::fs::create_dir_all(home.join(".cursor")).unwrap();
    std::fs::create_dir_all(home.join(".grok")).unwrap();
    std::fs::write(
        home.join(".cursor").join("mcp.json"),
        serde_json::to_vec(&json!({
            "mcpServers": {
                "treg": { "url": "https://treg.to/mcp/", "headers": { "Authorization": "Bearer sample-secret-value" } },
                "muted": { "url": "https://docs.example.org/mcp" },
            }
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        home.join(".grok").join("config.toml"),
        "disabled_mcp_servers = [\"muted\"]\n\
         [mcp_servers.bridge]\n\
         url = \"https://bridge.example.org/mcp\"\n\
         http_headers = { Authorization = \"Bearer sample-bridge-token\" }\n",
    )
    .unwrap();

    // Without Cloud MCP config, "koru" is omitted cleanly.
    let without_cloud = tools::inventory_in("grok", home, None);
    let names: Vec<&str> = without_cloud
        .iter()
        .filter(|e| !e.id.is_empty())
        .map(|e| e.name.as_str())
        .collect();
    assert_eq!(names, vec!["bridge", "treg"]);
    let treg_entry = without_cloud.iter().find(|e| e.name == "treg").unwrap();
    assert_eq!(
        treg_entry.data.get("known").and_then(|v| v.as_str()),
        Some("treg")
    );
    assert!(without_cloud.iter().all(|e| !e.label.contains("sample-")));

    // With Cloud MCP config, "koru" is offered first.
    let cfg = tools::CloudMcpConfig::resolve(
        Some("https://api.example.test"),
        Some("https://us.api.example.test"),
        None,
    )
    .unwrap();
    let with_cloud = tools::inventory_in("grok", home, Some(&cfg));
    let names_with: Vec<&str> = with_cloud
        .iter()
        .filter(|e| !e.id.is_empty())
        .map(|e| e.name.as_str())
        .collect();
    assert_eq!(names_with, vec!["koru", "bridge", "treg"]);
}

#[test]
fn oauth_callback_and_cloud_scope_and_sse_and_pencil_rollback() {
    let iss = "https://us.api.example.test";
    let ok_query = format!("state=test&code=one&iss={iss}");
    assert_eq!(
        tools::accept_code(&ok_query, "test", iss).as_deref(),
        Some("one")
    );
    assert_eq!(
        tools::accept_code(
            &format!("state=test&error=access_denied&iss={iss}"),
            "test",
            iss
        )
        .as_deref(),
        Some("")
    );
    for bad in [
        format!("{ok_query}&state=test"),
        format!("{ok_query}&code=two"),
        format!("state=wrong&code=one&iss={iss}"),
        "state=test&code=one".into(),
        "state=test&code=one&iss=https://other.example.test".into(),
    ] {
        assert_eq!(tools::accept_code(&bad, "test", iss), None);
    }

    // Exercise loopback HTTP handler including stray /favicon.ico 404.
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = listener.local_addr().unwrap();
    let authority = format!("127.0.0.1:{}", addr.port());
    let auth_clone = authority.clone();
    let client = std::thread::spawn(move || {
        let mut s1 = TcpStream::connect(addr).unwrap();
        write!(
            s1,
            "GET /favicon.ico HTTP/1.1\r\nHost: {auth_clone}\r\n\r\n"
        )
        .unwrap();
        let mut r1 = String::new();
        s1.read_to_string(&mut r1).unwrap();
        assert!(r1.starts_with("HTTP/1.1 404"));

        let mut s2 = TcpStream::connect(addr).unwrap();
        write!(
            s2,
            "GET /callback?state=st1&code=abc123&iss=https%3A%2F%2Fus.api.example.test HTTP/1.1\r\nHost: {auth_clone}\r\n\r\n"
        )
        .unwrap();
        let mut r2 = String::new();
        s2.read_to_string(&mut r2).unwrap();
        assert!(r2.contains("200 OK"));
        assert!(r2.contains("Cache-Control: no-store"));
        assert!(r2.contains("Return to Koru"));
    });
    {
        let (mut c1, _) = listener.accept().unwrap();
        assert_eq!(
            tools::handle_oauth_callback_connection(&mut c1, &authority, "st1", iss),
            None
        );
    }
    {
        let (mut c2, _) = listener.accept().unwrap();
        assert_eq!(
            tools::handle_oauth_callback_connection(&mut c2, &authority, "st1", iss).as_deref(),
            Some("abc123")
        );
    }
    client.join().unwrap();

    // Cloud scope + args enforcement.
    let page = "11111111-1111-1111-1111-111111111111";
    let limited = json!({ "workspace": "home", "access": "default", "selected_pages": [] });
    let allowed = json!({ "workspace": "home", "access": "default", "selected_pages": [page] });
    assert!(tools::cloud_args(&limited, "read_document", &json!({ "document_id": page })).is_err());
    assert_eq!(
        tools::cloud_args(&allowed, "read_document", &json!({ "document_id": page })).unwrap(),
        json!({ "workspace_id": "home", "document_id": page })
    );
    assert!(tools::cloud_args(&allowed, "list_documents", &json!({})).is_err());
    assert!(tools::cloud_args(&allowed, "write_document", &json!({})).is_err());

    let ws_resp = json!({
        "structuredContent": {
            "workspaces": [
                { "id": "w", "profile_id": "p", "name": "private" },
                { "id": "other", "profile_id": "p" }
            ]
        }
    });
    let scoped = tools::cloud_scope(&ws_resp, "w", "p").unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(scoped["content"][0]["text"].as_str().unwrap()).unwrap(),
        json!({ "workspaces": [{ "id": "w" }] })
    );
    assert!(tools::cloud_scope(&ws_resp, "w", "wrong").is_err());

    // SSE response parsing skips unrelated notifications and rejects leaked secrets.
    let sse = b"data: {\"method\":\"progress\"}\n\ndata: {\"jsonrpc\":\"2.0\",\"id\":\"req1\",\"result\":{\"ok\":true}}\n\n";
    let res = tools::parse_mcp_http_response(
        "text/event-stream",
        &sse[..],
        "req1",
        b"super-secret-token",
        std::time::Instant::now() + Duration::from_secs(5),
    )
    .unwrap();
    assert_eq!(res, json!({ "ok": true }));
    let leaked =
        b"{\"jsonrpc\":\"2.0\",\"id\":\"req1\",\"result\":{\"leak\":\"super-secret-token\"}}";
    assert!(
        tools::parse_mcp_http_response(
            "application/json",
            &leaked[..],
            "req1",
            b"super-secret-token",
            std::time::Instant::now() + Duration::from_secs(5),
        )
        .is_err()
    );

    // Pencil RolledBack detection.
    let req = json!({ "method": "tools/call", "id": "one", "params": { "name": "execute" } });
    let msg = "### Failure during operation execution\nFailed\n- All operations in this block have been rolled back.\n- `editId`: \"code42\"";
    let reply =
        json!({ "jsonrpc": "2.0", "id": "one", "error": { "code": -32603, "message": msg } });
    assert!(matches!(
        tools::desktop_result(&req, &reply),
        Err(tools::ToolCallError::RolledBack(ref t)) if t.contains("code42")
    ));
    let non_execute = json!({ "method": "tools/call", "id": "one", "params": { "name": "save" } });
    assert!(matches!(
        tools::desktop_result(&non_execute, &reply),
        Err(tools::ToolCallError::Failed)
    ));
}

// ---------------------------------------------------------------------------
// 5. Carrier: viewer_identity, rpc_timeout, tagged framing, clean shutdown
// ---------------------------------------------------------------------------

#[test]
fn viewer_identity_and_rpc_timeouts_match_computer_py() {
    let title = format!(" {}", protocol::hex_encode("Grok Test".as_bytes()));
    assert_eq!(
        carrier::viewer_identity("Grok Test", Some(3)),
        format!("{title} 3")
    );
    assert_eq!(carrier::viewer_identity("Grok Test", None), title);
    assert_eq!(carrier::viewer_identity("   \n\t ", Some(3)), "");

    assert_eq!(
        carrier::rpc_timeout(1, b"begin1 1", Some(Duration::from_secs(37))),
        Duration::from_secs(37)
    );
    assert_eq!(
        carrier::rpc_timeout(1, b"begin1 1", None),
        Duration::from_secs(8)
    );
    assert_eq!(
        carrier::rpc_timeout(2, b"stop?", None),
        Duration::from_secs(20)
    );
    assert_eq!(
        carrier::rpc_timeout(2, b"read1 0", None),
        Duration::from_secs(20)
    );
    // The four requests of the receipt export wait as long as the Routine
    // transfer they run beside.
    for request in [
        "receipts1",
        "receipt-read1 00000000-0000-4000-8000-0000000000d7 64",
        "receipt-ack1 00000000-0000-4000-8000-0000000000d7 68",
        "receipt-done1 00000000-0000-4000-8000-0000000000d7 57e676357a7e27b944e1e0073b562a9654becda47fa40febe3fdbad1af6311b4",
    ] {
        assert_eq!(
            carrier::rpc_timeout(2, request.as_bytes(), None),
            Duration::from_secs(20),
            "{request}"
        );
    }
    assert_eq!(
        carrier::rpc_timeout(2, b"fixture-recycle", None),
        Duration::from_secs(12)
    );
    assert_eq!(
        carrier::rpc_timeout(2, b"route1", None),
        Duration::from_secs(2)
    );
}

#[tokio::test]
async fn carrier_finish_drains_frames_and_rejects_unrequested_eof() {
    // 1. Clean finish_stream drains pending D frames, waits for C, half-closes, accepts trailing P + EOF.
    let (client_w, mut guest_r) = tokio::io::duplex(262_144);
    let (mut guest_w, client_r) = tokio::io::duplex(262_144);

    let comp = carrier::Computer::new(
        client_w,
        Some("12345678".into()),
        String::new(),
        PathBuf::from("."),
        None,
    );
    let pump = tokio::spawn(Arc::clone(&comp).pump(client_r));
    let hb = tokio::spawn(async {
        tokio::time::sleep(Duration::from_secs(60)).await;
        Ok(())
    });

    let guest = tokio::spawn(async move {
        // Answer RPC serial 1
        let mut hdr = [0u8; 5];
        guest_r.read_exact(&mut hdr).await.unwrap();
        assert_eq!(hdr[0], b'R');
        let size = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
        let mut payload = vec![0u8; size];
        guest_r.read_exact(&mut payload).await.unwrap();
        let mut reply = payload[..8].to_vec();
        reply.extend_from_slice(b"ready");
        carrier::write_frame(&mut guest_w, b'R', &reply)
            .await
            .unwrap();

        // Wait for client FIN (EOF on guest_r)
        let mut tail = Vec::new();
        guest_r.read_to_end(&mut tail).await.unwrap();
        assert!(tail.is_empty());

        // Emit a trailing heartbeat P and clean EOF.
        carrier::write_frame(&mut guest_w, b'P', b"").await.unwrap();
        guest_w.shutdown().await.unwrap();
    });

    assert_eq!(comp.rpc(b"ping").await.unwrap(), b"ready");
    comp.finish_stream(pump, hb).await.unwrap();
    guest.await.unwrap();

    // 2. Unrequested EOF (without sent_fin) must error.
    let (cw2, _gr2) = tokio::io::duplex(1024);
    let (mut gw2, cr2) = tokio::io::duplex(1024);
    let comp2 = carrier::Computer::new(cw2, None, String::new(), PathBuf::from("."), None);
    gw2.shutdown().await.unwrap();
    assert!(comp2.pump(cr2).await.is_err());

    // 3. Truncated frame must error even after shutdown.
    let (cw3, _gr3) = tokio::io::duplex(1024);
    let (mut gw3, cr3) = tokio::io::duplex(1024);
    let comp3 = carrier::Computer::new(cw3, None, String::new(), PathBuf::from("."), None);
    gw3.write_all(b"D\x00\x00\x00\x04hi").await.unwrap();
    gw3.shutdown().await.unwrap();
    assert!(comp3.pump(cr3).await.is_err());
}

// ---------------------------------------------------------------------------
// 6. Route: routine_intent, status codes, full loopback HMAC turn & return
// ---------------------------------------------------------------------------

#[test]
fn routine_intent_and_status_mapping_match_route_py() {
    use route::{RoutineIntent, map_host_status_event, routine_intent};

    let news = vec![
        json!(["user", "what are the top news in the us today?"]),
        json!(["assistant", "Create a routine every minute to send mail"]),
    ];
    for cmd in [
        "creatine a routine and run every 15 minutes",
        "Create a routine and run it every 15 minutes.",
        "set up a routine every 15 min",
    ] {
        assert_eq!(
            routine_intent(cmd, &news),
            RoutineIntent::Schedule {
                goal:
                    "Fetch the latest US headlines and summarize them with verified source links."
                        .into(),
                minutes: 15,
                recurrence: json!({ "type": "zoned", "cron": "*/15 * * * *", "zone": "UTC" }),
            },
            "cmd={cmd}"
        );
    }

    assert_eq!(
        routine_intent(
            "Set up a routine to look for 10 funny jokes every 5 minutes",
            &[]
        ),
        RoutineIntent::Schedule {
            goal: "look for 10 funny jokes".into(),
            minutes: 5,
            recurrence: json!({ "type": "zoned", "cron": "*/5 * * * *", "zone": "UTC" }),
        }
    );
    assert_eq!(
        routine_intent("Run the routine now", &[]),
        RoutineIntent::NotRoutine
    );
    assert_eq!(
        routine_intent("create a routine every 7 minutes to read", &[]),
        RoutineIntent::Invalid
    );
    assert_eq!(
        routine_intent("create a routine every minute to read for 10 minutes", &[]),
        RoutineIntent::Invalid
    );
    assert_eq!(
        routine_intent("create a routine every minute to read until Monday", &[]),
        RoutineIntent::Invalid
    );

    assert_eq!(map_host_status_event("ready"), Some(0));
    assert_eq!(map_host_status_event("busy"), Some(75));
    assert_eq!(map_host_status_event("held"), Some(2));
    assert_eq!(map_host_status_event("unavailable"), Some(3));
    assert_eq!(map_host_status_event("integration"), Some(6));
    assert_eq!(map_host_status_event("provider-start"), Some(7));
    assert_eq!(map_host_status_event("model-failed"), Some(7));
    assert_eq!(map_host_status_event("model-timeout"), Some(7));
    assert_eq!(map_host_status_event("model-failed leaked"), None);
}

#[tokio::test]
async fn loopback_hmac_server_handles_turn_approval_routine_rpc_and_return() {
    let dir = TempDir::new().unwrap();
    let scope = routines::Scope::from_parts(
        &"1".repeat(32).parse::<Uuid>().unwrap().to_string(),
        &"3".repeat(32).parse::<Uuid>().unwrap().to_string(),
        &"4".repeat(32).parse::<Uuid>().unwrap().to_string(),
        "grok",
    )
    .unwrap();
    let db = dir.path().join("bots").join("engine.db");
    seed_bot_db(&db, &scope);

    let info = protocol::RouteInfo {
        bot: "4".repeat(32),
        owner: "1".repeat(32),
        thread: "6".repeat(32),
        model: "default".into(),
        provider: "grok".into(),
    };
    let key = protocol::mint_remote_key();
    let state_dir = koru_agent_accounts::cloud_routes::state_dir(dir.path());
    let ticket_path = state_dir.join(format!("vm-{}.json", info.bot));

    let (disp_w, mut guest_disp_r) = tokio::io::duplex(65_536);
    let (mut guest_disp_w, disp_r) = tokio::io::duplex(65_536);
    let (chat_w, guest_chat_r) = tokio::io::duplex(65_536);
    let (mut guest_chat_w, chat_r) = tokio::io::duplex(65_536);

    let comp = carrier::Computer::new(disp_w, None, String::new(), PathBuf::from("."), None);
    let pump = tokio::spawn(Arc::clone(&comp).pump(disp_r));
    let handoff = routines::Handoff::new(dir.path(), scope.clone()).unwrap();

    let (ticket, server_handle) = route::spawn_test_session(
        info.clone(),
        true,
        key.clone(),
        3,
        Arc::clone(&comp),
        chat_w,
        chat_r,
        handoff,
        ticket_path.clone(),
    )
    .await;

    // Mock guest RPC handler (answers `stop?` -> `idle`, `export1`, `read1`).
    let empty_export = routines::pack(&json!({
        "version": 1,
        "scope": scope.to_json(),
        "items": [],
    }))
    .unwrap();
    let export_clone = empty_export.clone();
    let guest_rpc = tokio::spawn(async move {
        loop {
            let mut hdr = [0u8; 5];
            if guest_disp_r.read_exact(&mut hdr).await.is_err() {
                break;
            }
            if hdr[0] != b'R' {
                continue;
            }
            let sz = u32::from_be_bytes([hdr[1], hdr[2], hdr[3], hdr[4]]) as usize;
            let mut buf = vec![0u8; sz];
            guest_disp_r.read_exact(&mut buf).await.unwrap();
            let serial = &buf[..8];
            let cmd = &buf[8..];
            let answer: Vec<u8> = if cmd == b"stop?" {
                b"idle".to_vec()
            } else if cmd == b"export1" {
                format!(
                    "{} {}",
                    export_clone.len(),
                    protocol::sha256_hex(&export_clone)
                )
                .into_bytes()
            } else if cmd == b"read1 0" {
                use base64::Engine as _;
                base64::engine::general_purpose::STANDARD
                    .encode(&export_clone)
                    .into_bytes()
            } else {
                b"{\"Ok\":true}".to_vec()
            };
            let mut payload = serial.to_vec();
            payload.extend_from_slice(&answer);
            carrier::write_frame(&mut guest_disp_w, b'R', &payload)
                .await
                .unwrap();
        }
    });

    // Mock guest chat responder: emits queued -> approval -> delta -> reply.
    let turn_id = Uuid::new_v4().to_string();
    let approval_nonce = Uuid::new_v4().to_string();
    let turn_clone = turn_id.clone();
    let nonce_clone = approval_nonce.clone();
    let guest_chat = tokio::spawn(async move {
        let mut r = tokio::io::BufReader::new(guest_chat_r);
        let mut line = String::new();
        r.read_line(&mut line).await.unwrap();
        let req: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(req["n"], 1);
        assert_eq!(req["turn"], turn_clone);

        for frame in [
            json!({ "n": 1, "turn": turn_clone, "queued": 1 }),
            json!({ "n": 1, "turn": turn_clone, "approval": { "nonce": nonce_clone, "tool": "Grok.search" } }),
        ] {
            guest_chat_w
                .write_all(format!("{frame}\n").as_bytes())
                .await
                .unwrap();
        }
        line.clear();
        r.read_line(&mut line).await.unwrap();
        let decision: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(decision["allow"], true);

        for frame in [
            json!({ "n": 1, "turn": turn_clone, "delta": "Hello " }),
            json!({ "n": 1, "turn": turn_clone, "delta": "cloud!" }),
            json!({ "n": 1, "turn": turn_clone, "reply": "Hello cloud!", "file": Value::Null }),
        ] {
            guest_chat_w
                .write_all(format!("{frame}\n").as_bytes())
                .await
                .unwrap();
        }
    });

    // Act as `koru-bots-engine` `preview.rs` worker connecting with HMAC `b"worker"`.
    let mut sock = tokio::net::TcpStream::connect((Ipv4Addr::LOCALHOST, ticket.port))
        .await
        .unwrap();
    let challenge = protocol::random_bytes::<16>();
    sock.write_all(&challenge).await.unwrap();
    let mut nonce = [0u8; 32];
    let mut op_proof = [0u8; 32];
    sock.read_exact(&mut nonce).await.unwrap();
    sock.read_exact(&mut op_proof).await.unwrap();
    assert!(protocol::verify_proof(
        &key,
        &info.owner,
        &info.bot,
        &info.thread,
        b"operator",
        &challenge,
        &nonce,
        &op_proof,
    ));
    let worker_proof = protocol::proof_for(
        &key,
        &info.owner,
        &info.bot,
        &info.thread,
        b"worker",
        &challenge,
        &nonce,
    )
    .unwrap();
    sock.write_all(&worker_proof).await.unwrap();
    let mut ready = [0u8; 1];
    sock.read_exact(&mut ready).await.unwrap();
    assert_eq!(ready, [1]);

    let turn_req = json!({ "turn": turn_id, "history": [], "text": "Hi" });
    sock.write_all(format!("{turn_req}\n").as_bytes())
        .await
        .unwrap();

    let (sr, mut sw) = sock.into_split();
    let mut lines = tokio::io::BufReader::new(sr).lines();
    assert_eq!(
        serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap(),
        json!({ "queued": 1 })
    );
    assert_eq!(
        serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap(),
        json!({ "approval": { "nonce": approval_nonce, "tool": "Grok.search" } })
    );
    sw.write_all(
        format!(
            "{}\n",
            json!({ "turn": turn_id, "nonce": approval_nonce, "allow": true })
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap(),
        json!({ "delta": "Hello " })
    );
    assert_eq!(
        serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap(),
        json!({ "delta": "cloud!" })
    );
    assert_eq!(
        serde_json::from_str::<Value>(&lines.next_line().await.unwrap().unwrap()).unwrap(),
        json!({ "complete": "Hello cloud!" })
    );
    guest_chat.await.unwrap();

    // Now test `request_operator(b"return")` against the live server!
    let tpath = ticket_path.clone();
    let bhex = info.bot.clone();
    let reply =
        tokio::task::spawn_blocking(move || route::request_operator(&tpath, &bhex, b"return"))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(reply, route::OperatorReply::Accepted);
    assert!(server_handle.await.unwrap());

    guest_rpc.abort();
    pump.abort();
}

#[tokio::test]
async fn iroh_send_stream_shutdown_sends_clean_quic_fin() {
    let server_ep = carrier::bind_inner_endpoint().await.unwrap();
    let client_ep = carrier::bind_inner_endpoint().await.unwrap();
    let server_addr =
        iroh::EndpointAddr::new(server_ep.id()).with_ip_addr(server_ep.bound_sockets()[0]);

    let server = tokio::spawn(async move {
        let incoming = server_ep.accept().await.unwrap();
        let conn = incoming.await.unwrap();
        let (mut tx, mut rx) = conn.accept_bi().await.unwrap();
        // Reply to one RPC frame, then expect a clean QUIC FIN (None, not Reset).
        let mut head = [0u8; 5];
        loop {
            match rx.read(&mut head[..1]).await {
                Ok(None) => {
                    // Clean QUIC FIN received from client's AsyncWriteExt::shutdown()!
                    tx.finish().unwrap();
                    break;
                }
                Ok(Some(0)) => continue,
                Ok(Some(_)) => {}
                Err(e) => panic!("expected clean QUIC FIN, got {e:?}"),
            }
            rx.read_exact(&mut head[1..5]).await.unwrap();
            let size = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
            let mut body = vec![0u8; size];
            if size > 0 {
                rx.read_exact(&mut body).await.unwrap();
            }
            if head[0] == b'R' {
                let mut reply = body[..8].to_vec();
                reply.extend_from_slice(b"idle");
                carrier::write_frame(&mut tx, b'R', &reply).await.unwrap();
            }
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
        server_ep.close().await;
    });

    let conn = client_ep
        .connect(server_addr, carrier::INNER_ALPN)
        .await
        .unwrap();
    let (disp_tx, disp_rx) = conn.open_bi().await.unwrap();
    let comp = carrier::Computer::new(
        disp_tx,
        None,
        String::new(),
        PathBuf::from("."),
        Some(std::time::Instant::now() + Duration::from_secs(5)),
    );
    let pump = tokio::spawn(Arc::clone(&comp).pump(disp_rx));
    let hb = tokio::spawn(Arc::clone(&comp).heartbeat());

    let reply = comp.rpc(b"stop?").await.unwrap();
    assert_eq!(reply, b"idle");

    // finish_stream calls AsyncWriteExt::shutdown() on iroh::endpoint::SendStream
    // and awaits peer EOF on RecvStream. Must succeed without Reset/UnexpectedEof.
    comp.finish_stream(pump, hb).await.unwrap();
    conn.close(0u32.into(), b"done");
    client_ep.close().await;
    server.await.unwrap();
}

#[cfg(windows)]
#[test]
fn detached_child_does_not_hold_parent_stdout_pipe_open() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;

    const ROLE_VAR: &str = "BOT_SESSION_TEST_PIPE_ROLE";
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

    match std::env::var(ROLE_VAR).as_deref() {
        Ok("host") => {
            // Emit one ready line with our PID, then stay alive well past the
            // parent's EOF deadline to mirror a resident `koru-bot-session host`.
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "ready {}", std::process::id());
            let _ = out.flush();
            std::thread::sleep(Duration::from_secs(15));
            return;
        }
        Ok("prepare") => {
            clear_std_handle_inheritance();
            let exe = std::env::current_exe().unwrap();
            let mut child = Command::new(exe)
                .args([
                    "--exact",
                    "tests::detached_child_does_not_hold_parent_stdout_pipe_open",
                    "--nocapture",
                ])
                .env(ROLE_VAR, "host")
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
                .spawn()
                .unwrap();
            let stdout = child.stdout.take().unwrap();
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let ready_line = loop {
                line.clear();
                let n = reader.read_line(&mut line).unwrap();
                assert!(n > 0, "host exited before emitting ready");
                if line.starts_with("ready ") {
                    break line;
                }
            };
            drop(reader);
            let mut out = std::io::stdout().lock();
            let _ = write!(out, "{ready_line}");
            let _ = out.flush();
            return;
        }
        _ => {}
    }

    let exe = std::env::current_exe().unwrap();
    let mut prepare = Command::new(exe)
        .args([
            "--exact",
            "tests::detached_child_does_not_hold_parent_stdout_pipe_open",
            "--nocapture",
        ])
        .env(ROLE_VAR, "prepare")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdout = prepare.stdout.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut buf = String::new();
        let res = stdout.read_to_string(&mut buf).map(|_| buf);
        let _ = tx.send(res);
    });

    // Without `clear_std_handle_inheritance()`, EOF blocks for the detached
    // child's full 15s sleep. With the fix, EOF arrives immediately when
    // `prepare` exits even though the detached `host` is still running.
    let output = rx
        .recv_timeout(Duration::from_secs(4))
        .expect("parent stdout pipe should reach EOF immediately after prepare exits")
        .unwrap();
    let status = prepare.wait().unwrap();
    assert!(status.success());
    let _ = reader.join();

    let host_pid: u32 = output
        .lines()
        .find_map(|line| line.trim().strip_prefix("ready "))
        .and_then(|pid| pid.trim().parse().ok())
        .unwrap_or_else(|| panic!("expected `ready <pid>` line in output, got: {output:?}"));

    // Clean up the still-sleeping detached helper process immediately.
    let _ = Command::new("taskkill")
        .args(["/PID", &host_pid.to_string(), "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

// ---------------------------------------------------------------------------
// 7. The seat carrier against a guest that replays the contract's fixtures
// ---------------------------------------------------------------------------

#[path = "seat_tests.rs"]
mod seat_carrier;
