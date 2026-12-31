// SPDX-License-Identifier: MPL-2.0

//! The compute commands through the worker: what it asks the account service
//! and what it reports, answered with the contract's own fixture exchanges.

use super::*;
use koru_agent_wire::{BotSessionIntent, BotSessionOutcome, BotWakeReason, PodWakeStatus};
use serde_json::{Value, json};

const OWNER: &str = "30000000-0000-4000-8000-000000000003";
const POD: &str = "00000000-0000-4000-8000-000000000002";
const BOT: &str = "00000000-0000-4000-8000-0000000000b1";
const CLAIM: &str = "00000000-0000-4000-8000-0000000000c1";
const PROVIDER_ACCOUNT: &str = "00000000-0000-4000-8000-0000000000d1";

fn contract() -> Value {
    serde_json::from_str(koru_account_client::compute::CONTRACT_FIXTURES).unwrap()
}

/// One exchange of the contract's fixtures, by name.
fn case(name: &str) -> Value {
    contract()["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["name"] == name)
        .unwrap_or_else(|| panic!("no fixture case {name}"))
        .clone()
}

/// Answers each request with the next fixture case's status and body, and
/// keeps what was asked.
struct Scripted {
    answers: Mutex<Vec<(u16, Vec<u8>)>>,
    asked: Mutex<Vec<(&'static str, String, Value)>>,
}

impl Scripted {
    fn of(names: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(
                names
                    .iter()
                    .map(|name| {
                        let case = case(name);
                        let body = if case["response"].is_null() {
                            Vec::new()
                        } else {
                            serde_json::to_vec(&case["response"]).unwrap()
                        };
                        (case["status"].as_u64().unwrap() as u16, body)
                    })
                    .collect(),
            ),
            asked: Mutex::default(),
        })
    }

    fn asked(&self) -> Vec<(&'static str, String, Value)> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }
}

impl Transport for Scripted {
    fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
        assert!(
            request
                .headers
                .iter()
                .any(|(name, value)| name == "authorization" && value == "Bearer memory-only")
        );
        let body = if request.body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&request.body).unwrap()
        };
        let method = match request.method {
            HttpMethod::Get => "GET",
            HttpMethod::Post => "POST",
            _ => "other",
        };
        self.asked
            .lock()
            .unwrap()
            .push((method, request.path_and_query, body));
        let mut answers = self.answers.lock().unwrap();
        assert!(!answers.is_empty(), "a request no fixture case answers");
        let (status, body) = answers.remove(0);
        Ok(HttpResponse {
            document_removal: false,
            status,
            body,
        })
    }
}

fn signed_in(transport: Arc<Scripted>) -> ProductionAccountService {
    let mut service = ProductionAccountService::with_client(
        AccountClient::with_transport(transport),
        signed_descriptor(),
        "test".into(),
    );
    service.access = Some(AccessToken("memory-only".into()));
    service.access_expires_at_millis = Some(2_000_000_000_000);
    service.durable_owner = Some(crate::identity::AccountOwner {
        account: OWNER.parse().unwrap(),
        auth_identity: "40000000-0000-4000-8000-000000000004".parse().unwrap(),
    });
    service
}

fn run(
    service: &mut ProductionAccountService,
    command: AccountCommand,
) -> Result<ServiceOutcome, ServiceError> {
    let restored = SessionCredential::new(
        "20000000-0000-4000-8000-000000000002".into(),
        "refresh-vault-only".into(),
    )
    .unwrap();
    let cancel = Cancel(Arc::new(AtomicBool::new(false)));
    service.execute(7, command, Some(&restored), &cancel, &mut |_| {})
}

/// What a command reports when it is served, with the account left signed in
/// and its credential untouched.
fn served(
    service: &mut ProductionAccountService,
    command: AccountCommand,
) -> AccountOperationResult {
    let outcome = run(service, command).unwrap();
    assert_eq!(outcome.state.stage, AccountStage::SignedIn);
    assert!(matches!(outcome.credential, CredentialChange::Keep));
    assert!(outcome.follow_up.is_none());
    outcome.result
}

/// The code a refused command fails with: terminal, and never one that takes
/// the credential with it.
fn refused(service: &mut ProductionAccountService, command: AccountCommand) -> &'static str {
    let error = run(service, command).err().expect("the command was served");
    assert!(!error.retryable);
    assert!(!error.clear_credential);
    error.code
}

/// A Pod row as the wire spells it: a key the service sends as null, and the
/// two lists that are empty, are left out.
fn wire_spelling(mut row: Value) -> Value {
    fn drop_nulls(value: &mut Value) {
        match value {
            Value::Object(map) => {
                map.retain(|_, value| !value.is_null());
                map.values_mut().for_each(drop_nulls);
            }
            Value::Array(items) => items.iter_mut().for_each(drop_nulls),
            _ => {}
        }
    }
    drop_nulls(&mut row);
    let map = row.as_object_mut().unwrap();
    if map
        .get("verified_provider_capabilities")
        .is_some_and(|value| value.as_object().is_some_and(|map| map.is_empty()))
    {
        map.remove("verified_provider_capabilities");
    }
    if map
        .get("resize_blockers")
        .is_some_and(|value| value.as_array().is_some_and(Vec::is_empty))
    {
        map.remove("resize_blockers");
    }
    row
}

fn list() -> AccountCommand {
    AccountCommand::ListBotPods {
        account: OWNER.into(),
        after: None,
    }
}

#[test]
fn a_pod_list_carries_every_protocol_4_value_to_the_wire() {
    let transport = Scripted::of(&["pods_power"]);
    let mut service = signed_in(transport.clone());
    let AccountOperationResult::BotPods { pods } = served(&mut service, list()) else {
        panic!("not a Pod list");
    };
    let asked = transport.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].1, "/v1/account/compute/pods?capacity=1&power=1");

    let rows = case("pods_power")["response"].as_array().unwrap().clone();
    assert_eq!(pods.len(), rows.len());
    // Every row, value for value, under the same names.
    for (pod, row) in pods.iter().zip(rows) {
        assert_eq!(
            serde_json::to_value(pod).unwrap(),
            wire_spelling(row),
            "{}",
            pod.id
        );
    }
    // And the rows are the ones the contract is about.
    let by_state = |status: &str| pods.iter().filter(|pod| pod.status == status).count();
    assert_eq!(by_state("sleeping"), 2);
    assert_eq!(by_state("waking"), 1);
    assert!(pods.iter().any(|pod| {
        pod.power_state == Some(koru_agent_wire::PodPowerState::Sleeping)
            && pod.can_admit_bot == Some(false)
    }));
    assert!(pods.iter().any(|pod| {
        pod.resize_state == Some(koru_agent_wire::PodResizeState::BlockedOverQuota)
            && pod.resize_blockers.len() == 3
    }));
    assert!(pods.iter().any(|pod| {
        pod.protocol_version == Some(3) && pod.verified_provider_capabilities.is_empty()
    }));
}

#[test]
fn a_service_that_does_not_know_power_is_asked_the_older_way() {
    let transport = Scripted::of(&["pods_power_not_known", "pods_capacity"]);
    let mut service = signed_in(transport.clone());
    let AccountOperationResult::BotPods { pods } = served(&mut service, list()) else {
        panic!("not a Pod list");
    };
    assert_eq!(
        transport
            .asked()
            .into_iter()
            .map(|(_, path, _)| path)
            .collect::<Vec<_>>(),
        [
            "/v1/account/compute/pods?capacity=1&power=1",
            "/v1/account/compute/pods?capacity=1"
        ]
    );
    assert!(!pods.is_empty());
    for pod in pods {
        // Not reported is not zero, false or asleep.
        assert_eq!(pod.protocol_version, None);
        assert_eq!(pod.power_state, None);
        assert_eq!(pod.can_admit_bot, None);
        assert_eq!(pod.can_admit_desktop, None);
        assert_eq!(pod.disk_used_mb, None);
        assert!(pod.verified_provider_capabilities.is_empty());
        assert_eq!(pod.effective_plan, None);
        assert_eq!(pod.requested_plan, None);
        assert_eq!(pod.resize_state, None);
        assert!(pod.resize_blockers.is_empty());
        assert!(pod.hosted_limit.is_some());
    }
}

fn selector() -> String {
    let ids = (1..=5)
        .map(|id| uuid::Uuid::from_u128(id).simple().to_string())
        .collect::<String>();
    format!("m1.{}.{ids}.grok.61.{}.2.0", "a".repeat(32), "b".repeat(64))
}

/// The session open of protocol 57: nothing of protocol 4 set.
fn open() -> AccountCommand {
    AccountCommand::OpenBotSession {
        account: OWNER.into(),
        pod_id: None,
        intent: BotSessionIntent::Rejoin,
        desktop: false,
        client: "a".repeat(64),
        selector: selector(),
        protocol: None,
        wake: false,
        wake_reason: None,
        chat_claim_id: None,
    }
}

fn open_with(wake_reason: Option<BotWakeReason>, chat_claim_id: Option<&str>) -> AccountCommand {
    let AccountCommand::OpenBotSession {
        account,
        pod_id,
        intent,
        desktop,
        client,
        selector,
        ..
    } = open()
    else {
        unreachable!()
    };
    AccountCommand::OpenBotSession {
        account,
        pod_id,
        intent,
        desktop,
        client,
        selector,
        protocol: Some(4),
        wake: wake_reason.is_some(),
        wake_reason,
        chat_claim_id: chat_claim_id.map(str::to_owned),
    }
}

/// The request id a session open is sent under and reports.
fn session(result: AccountOperationResult) -> (String, BotSessionOutcome) {
    let AccountOperationResult::BotSession { request, outcome } = result else {
        panic!("not a session");
    };
    (request, outcome)
}

#[test]
fn a_session_open_without_protocol_4_is_the_request_it_always_was() {
    let transport = Scripted::of(&["session_open_protocol_3"]);
    let mut service = signed_in(transport.clone());
    let (request, outcome) = session(served(&mut service, open()));
    assert_eq!(
        outcome,
        BotSessionOutcome::Admitted {
            peer: "b".repeat(64)
        }
    );
    let asked = transport.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].0, "POST");
    assert_eq!(
        asked[0].1,
        format!("/v1/account/compute/sessions/{request}")
    );
    assert_eq!(
        asked[0].2,
        json!({
            "workspace_id": uuid::Uuid::from_u128(3).to_string(),
            "bot_id": uuid::Uuid::from_u128(4).to_string(),
            "desktop": false,
            "intent": "rejoin",
            "client": "a".repeat(64),
            "selector": selector(),
        })
    );
}

#[test]
fn a_wake_and_a_chat_claim_reach_the_service_and_waking_comes_back() {
    let transport = Scripted::of(&["session_open_wake_for_chat", "session_open_claim_admitted"]);
    let mut service = signed_in(transport.clone());
    let command = || open_with(Some(BotWakeReason::Chat), Some(CLAIM));
    let (first, outcome) = session(served(&mut service, command()));
    assert_eq!(outcome, BotSessionOutcome::Waking);
    // The same attempt asked again, once the Pod is up.
    let (second, outcome) = session(served(&mut service, command()));
    assert_eq!(
        outcome,
        BotSessionOutcome::Admitted {
            peer: "b".repeat(64)
        }
    );
    assert_eq!(first, second);
    for (_, path, body) in transport.asked() {
        assert_eq!(path, format!("/v1/account/compute/sessions/{first}"));
        assert_eq!(body["protocol"], 4);
        assert_eq!(body["wake"], true);
        assert_eq!(body["wake_reason"], "chat");
        assert_eq!(body["chat_claim_id"], CLAIM);
    }

    for (reason, word) in [
        (BotWakeReason::Move, "move"),
        (BotWakeReason::Viewer, "viewer"),
    ] {
        let transport = Scripted::of(&["session_open_wake_for_move"]);
        let mut service = signed_in(transport.clone());
        let (_, outcome) = session(served(&mut service, open_with(Some(reason), None)));
        assert_eq!(outcome, BotSessionOutcome::Waking);
        let asked = transport.asked();
        assert_eq!(asked[0].2["wake_reason"], word);
        assert!(asked[0].2.get("chat_claim_id").is_none());
    }
}

#[test]
fn a_refused_session_open_reports_its_reason_and_leaves_the_account_alone() {
    for (name, outcome) in [
        ("session_open_passive_sleeping", BotSessionOutcome::Sleeping),
        ("session_open_in_use", BotSessionOutcome::InUse),
        ("session_open_held", BotSessionOutcome::Held),
        ("session_open_capacity", BotSessionOutcome::Capacity),
        ("session_open_conflict", BotSessionOutcome::Conflict),
        (
            "session_open_wake_for_viewer",
            BotSessionOutcome::WakeFailed,
        ),
        (
            "session_open_capability_unverified",
            BotSessionOutcome::CapabilityUnverified,
        ),
        (
            "session_open_executable_unverified",
            BotSessionOutcome::ExecutableUnverified,
        ),
        (
            "session_open_binding_changed",
            BotSessionOutcome::BindingChanged,
        ),
    ] {
        let mut service = signed_in(Scripted::of(&[name]));
        let (request, reported) = session(served(&mut service, open_with(None, None)));
        assert_eq!(reported, outcome, "{name}");
        assert_eq!(
            case(name)["response"]["code"].as_str().unwrap(),
            reported.code(),
            "{name}"
        );
        assert!(!request.is_empty());
        assert_eq!(service.access.as_ref().unwrap().0, "memory-only");
    }

    // A service that answers the older way is read as the same reasons.
    let mut service = signed_in(Scripted::of(&["session_open_protocol_3_held"]));
    assert_eq!(
        session(served(&mut service, open())).1,
        BotSessionOutcome::Held
    );

    // Anything else is the one outcome that names no reason.
    for name in [
        "pods_power_not_known",
        "providers_list_authorization_unavailable",
    ] {
        let mut service = signed_in(Scripted::of(&[name]));
        assert_eq!(
            session(served(&mut service, open())).1,
            BotSessionOutcome::Unavailable,
            "{name}"
        );
    }
}

#[test]
fn a_claim_is_cancelled_on_the_session_that_reserved_it() {
    let transport = Scripted::of(&[
        "session_open_wake_for_chat",
        "cancel_claim_cancelled",
        "cancel_claim_already_settled",
    ]);
    let mut service = signed_in(transport.clone());
    let (request, _) = session(served(
        &mut service,
        open_with(Some(BotWakeReason::Chat), Some(CLAIM)),
    ));
    let cancel = || AccountCommand::CancelBotSessionClaim {
        account: OWNER.into(),
        desktop: false,
        selector: selector(),
        chat_claim_id: CLAIM.into(),
    };
    for cancelled in [true, false] {
        assert_eq!(
            served(&mut service, cancel()),
            AccountOperationResult::BotSessionClaimCancelled {
                chat_claim_id: CLAIM.into(),
                cancelled,
            }
        );
    }
    let asked = transport.asked();
    assert_eq!(asked.len(), 3);
    for (method, path, body) in &asked[1..] {
        assert_eq!(*method, "POST");
        // Whatever transport key the open used, the claim is on its request.
        assert_eq!(
            *path,
            format!("/v1/account/compute/sessions/{request}/cancel-claim")
        );
        assert_eq!(*body, json!({ "chat_claim_id": CLAIM }));
    }
}

#[test]
fn a_pod_is_woken_and_says_whether_it_was_already_up() {
    let wake = || AccountCommand::WakeComputePod {
        account: OWNER.into(),
        pod_id: POD.into(),
    };
    let transport = Scripted::of(&["wake_waking", "wake_already_running"]);
    let mut service = signed_in(transport.clone());
    for status in [PodWakeStatus::Waking, PodWakeStatus::Running] {
        assert_eq!(
            served(&mut service, wake()),
            AccountOperationResult::ComputePodWake {
                pod_id: POD.into(),
                status,
            }
        );
    }
    for (method, path, body) in transport.asked() {
        assert_eq!(method, "POST");
        assert_eq!(path, format!("/v1/account/compute/pods/{POD}/wake"));
        assert_eq!(body, json!({}));
    }

    for (name, code) in [("wake_failed", "wake_failed"), ("wake_held", "held")] {
        let mut service = signed_in(Scripted::of(&[name]));
        assert_eq!(refused(&mut service, wake()), code, "{name}");
    }
    let mut service = signed_in(Scripted::of(&["pods_power_not_known"]));
    assert_eq!(refused(&mut service, wake()), "bot_session_unavailable");
}

#[test]
fn provider_accounts_are_listed_disconnected_and_revoked() {
    let transport = Scripted::of(&["providers_list", "provider_disconnect", "provider_revoke"]);
    let mut service = signed_in(transport.clone());

    let listed = served(
        &mut service,
        AccountCommand::ListPodProviders {
            account: OWNER.into(),
            pod_id: POD.into(),
        },
    );
    // The same accounts, value for value, under the same names.
    assert_eq!(
        serde_json::to_value(&listed).unwrap(),
        json!({
            "kind": "pod_providers",
            "pod_id": POD,
            "providers": case("providers_list")["response"]["providers"],
        })
    );

    assert_eq!(
        served(
            &mut service,
            AccountCommand::DisconnectBotProvider {
                account: OWNER.into(),
                pod_id: POD.into(),
                bot_id: BOT.into(),
                provider: "claude".into(),
            },
        ),
        AccountOperationResult::BotProviderDisconnected {
            pod_id: POD.into(),
            bot_id: BOT.into(),
            provider: "claude".into(),
            revocation_seq: 12,
        }
    );

    let revoke = || AccountCommand::RevokeSharedPodProvider {
        account: OWNER.into(),
        pod_id: POD.into(),
        provider_account_id: PROVIDER_ACCOUNT.into(),
        expected_generation: 7,
    };
    assert_eq!(
        served(&mut service, revoke()),
        AccountOperationResult::SharedPodProviderRevoked {
            pod_id: POD.into(),
            provider_account_id: PROVIDER_ACCOUNT.into(),
            revocation_seq: 13,
            affected_bots: vec![BOT.into(), "00000000-0000-4000-8000-0000000000b2".into()],
        }
    );

    let asked = transport.asked();
    assert_eq!(
        asked,
        [
            (
                "GET",
                format!("/v1/account/compute/pods/{POD}/providers"),
                Value::Null
            ),
            (
                "POST",
                format!("/v1/account/compute/pods/{POD}/providers/disconnect"),
                json!({ "bot_id": BOT, "provider": "claude" })
            ),
            (
                "POST",
                format!("/v1/account/compute/pods/{POD}/providers/revoke"),
                json!({ "account_id": PROVIDER_ACCOUNT, "expected_generation": 7 })
            ),
        ]
    );

    // Each refusal keeps the contract's code.
    let mut service = signed_in(Scripted::of(&["provider_revoke_binding_changed"]));
    assert_eq!(refused(&mut service, revoke()), "binding_changed");
    let mut service = signed_in(Scripted::of(&["providers_list_authorization_unavailable"]));
    assert_eq!(
        refused(
            &mut service,
            AccountCommand::ListPodProviders {
                account: OWNER.into(),
                pod_id: POD.into(),
            },
        ),
        "authorization_unavailable"
    );
}

#[test]
fn a_compute_command_is_served_only_for_the_signed_in_account() {
    let other = "30000000-0000-4000-8000-000000000009";
    let commands = |account: &str| {
        let account = account.to_owned();
        vec![
            AccountCommand::ListBotPods {
                account: account.clone(),
                after: None,
            },
            AccountCommand::WakeComputePod {
                account: account.clone(),
                pod_id: POD.into(),
            },
            AccountCommand::ListPodProviders {
                account: account.clone(),
                pod_id: POD.into(),
            },
            AccountCommand::DisconnectBotProvider {
                account: account.clone(),
                pod_id: POD.into(),
                bot_id: BOT.into(),
                provider: "codex".into(),
            },
            AccountCommand::RevokeSharedPodProvider {
                account: account.clone(),
                pod_id: POD.into(),
                provider_account_id: PROVIDER_ACCOUNT.into(),
                expected_generation: 1,
            },
            AccountCommand::CancelBotSessionClaim {
                account,
                desktop: true,
                selector: selector(),
                chat_claim_id: CLAIM.into(),
            },
        ]
    };
    // Another account's id, and a session this device has not acknowledged:
    // refused before anything is asked.
    for command in commands(other) {
        let transport = Scripted::of(&[]);
        let mut service = signed_in(transport.clone());
        assert_eq!(refused(&mut service, command), "bot_session_unavailable");
        assert!(transport.asked().is_empty());
    }
    for command in commands(OWNER) {
        let transport = Scripted::of(&[]);
        let mut service = signed_in(transport.clone());
        service.unacknowledged_session_id = Some("pending".into());
        assert_eq!(refused(&mut service, command), "bot_session_unavailable");
        assert!(transport.asked().is_empty());
    }
    // Signed out, every one of them needs a session first.
    for command in commands(OWNER) {
        let transport = Scripted::of(&[]);
        let mut service = signed_in(transport.clone());
        service.access = None;
        let cancel = Cancel(Arc::new(AtomicBool::new(false)));
        let error = service
            .execute(7, command, None, &cancel, &mut |_| {})
            .err()
            .unwrap();
        assert_eq!(error.code, "authentication_required");
        assert!(transport.asked().is_empty());
    }
}

#[test]
fn a_compute_command_outside_the_contract_never_leaves_the_device() {
    let nil = "00000000-0000-0000-0000-000000000000";
    let pod = |pod_id: &str| AccountCommand::WakeComputePod {
        account: OWNER.into(),
        pod_id: pod_id.into(),
    };
    let disconnect = |bot_id: &str, provider: &str| AccountCommand::DisconnectBotProvider {
        account: OWNER.into(),
        pod_id: POD.into(),
        bot_id: bot_id.into(),
        provider: provider.into(),
    };
    let revoke = |provider_account_id: &str| AccountCommand::RevokeSharedPodProvider {
        account: OWNER.into(),
        pod_id: POD.into(),
        provider_account_id: provider_account_id.into(),
        expected_generation: 0,
    };
    let cancel = |selector: String, claim: &str| AccountCommand::CancelBotSessionClaim {
        account: OWNER.into(),
        desktop: false,
        selector,
        chat_claim_id: claim.into(),
    };
    let open_as = |protocol, wake, wake_reason, claim: Option<&str>| {
        let AccountCommand::OpenBotSession {
            account,
            pod_id,
            intent,
            desktop,
            client,
            selector,
            ..
        } = open()
        else {
            unreachable!()
        };
        AccountCommand::OpenBotSession {
            account,
            pod_id,
            intent,
            desktop,
            client,
            selector,
            protocol,
            wake,
            wake_reason,
            chat_claim_id: claim.map(str::to_owned),
        }
    };
    let chat = Some(BotWakeReason::Chat);

    for (command, why) in [
        (pod(nil), "a nil Pod"),
        (pod("not-an-id"), "a Pod that is no id"),
        (pod(&BOT.to_uppercase()), "a Pod id that is not canonical"),
        (
            AccountCommand::ListPodProviders {
                account: OWNER.into(),
                pod_id: nil.into(),
            },
            "a nil Pod",
        ),
        (
            AccountCommand::ListPodProviders {
                account: "someone".into(),
                pod_id: POD.into(),
            },
            "an account that is no id",
        ),
        (disconnect(nil, "claude"), "a nil Bot"),
        (disconnect(BOT, "Claude"), "a provider spelled another way"),
        (disconnect(BOT, "gemini"), "a provider the contract has not"),
        (disconnect(BOT, ""), "no provider"),
        (revoke(nil), "a nil provider account"),
        (revoke("d1"), "a provider account that is no id"),
        (cancel(selector(), nil), "a nil claim"),
        (cancel(selector(), "claim"), "a claim that is no id"),
        (
            cancel("m1.invalid".into(), CLAIM),
            "a selector that names no Bot",
        ),
        (open_as(Some(3), false, None, None), "protocol 3 by name"),
        (
            open_as(Some(5), false, None, None),
            "a protocol nobody speaks",
        ),
        (open_as(None, true, chat, None), "a wake without protocol 4"),
        (
            open_as(None, false, None, Some(CLAIM)),
            "a claim without protocol 4",
        ),
        (
            open_as(Some(4), true, None, None),
            "a wake that gives no reason",
        ),
        (
            open_as(Some(4), false, chat, None),
            "a reason without a wake",
        ),
        (
            open_as(Some(4), true, Some(BotWakeReason::Move), Some(CLAIM)),
            "a move that claims the chat",
        ),
        (
            open_as(Some(4), true, Some(BotWakeReason::Viewer), Some(CLAIM)),
            "a viewer that claims the chat",
        ),
        (open_as(Some(4), true, chat, Some(nil)), "a nil claim"),
        (
            open_as(Some(4), true, chat, Some("claim")),
            "a claim that is no id",
        ),
    ] {
        assert_eq!(
            validate_command(&command).err().map(|error| error.code),
            Some("invalid_request"),
            "{why}"
        );
        // And the worker stops there.
        let transport = Scripted::of(&[]);
        let mut service = signed_in(transport.clone());
        assert_eq!(refused(&mut service, command), "invalid_request", "{why}");
        assert!(transport.asked().is_empty(), "{why}");
    }

    for command in [
        open(),
        open_as(Some(4), false, None, None),
        open_as(Some(4), false, None, Some(CLAIM)),
        open_as(Some(4), true, chat, None),
        open_as(Some(4), true, chat, Some(CLAIM)),
        open_as(Some(4), true, Some(BotWakeReason::Move), None),
        open_as(Some(4), true, Some(BotWakeReason::Viewer), None),
        pod(POD),
        revoke(PROVIDER_ACCOUNT),
        cancel(selector(), CLAIM),
    ] {
        assert!(validate_command(&command).is_ok(), "{command:?}");
    }
    for provider in koru_agent_wire::POD_PROVIDER_IDS {
        assert!(validate_command(&disconnect(BOT, provider)).is_ok());
    }
}
