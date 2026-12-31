// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_account_client::TransportError;
use serde_json::json;

fn refusal(status: u16, code: &str) -> ClientError {
    ClientError::Api {
        status,
        code: serde_json::from_value(json!(code)).unwrap(),
    }
}

/// The wire's Pod and provider account print nothing of themselves, so a
/// difference is reported as one.
#[track_caller]
fn same<T: PartialEq>(mapped: T, expected: T) {
    assert!(mapped == expected, "not the value the service reported");
}

/// Failures that carry no code of the compute contract.
fn unnamed() -> Vec<ClientError> {
    vec![
        ClientError::InvalidRequest,
        ClientError::Transport(TransportError::Timeout),
        ClientError::RateLimited {
            retry_after_millis: 1_000,
        },
        ClientError::ApiWithoutCode { status: 409 },
        ClientError::InvalidResponse,
        ClientError::ContractMismatch,
        refusal(409, "not_found"),
        refusal(409, "sleeping_soon"),
    ]
}

#[test]
fn every_code_of_the_contract_is_the_failure_a_command_reports() {
    // The wire's list and the client's are one list, in one order.
    assert_eq!(
        ComputeCode::ALL.map(ComputeCode::as_str),
        wire::COMPUTE_FAILURE_CODES
    );
    for code in ComputeCode::ALL {
        // The status is not what tells refusals apart.
        for status in [400, 409, 503] {
            let error = failure(&refusal(status, code.as_str()));
            assert_eq!(error.code, code.as_str());
            assert!(!error.retryable);
            assert!(!error.clear_credential);
        }
    }
    for error in unnamed() {
        let error = failure(&error);
        assert_eq!(error.code, "bot_session_unavailable");
        assert!(!error.retryable);
        assert!(!error.clear_credential);
    }
}

#[test]
fn a_session_open_names_every_answer_it_can_act_on() {
    use wire::BotSessionOutcome as Outcome;
    assert_eq!(
        session_outcome(Ok(SessionOutcome::Admitted {
            peer: "peer".into()
        })),
        Outcome::Admitted {
            peer: "peer".into()
        }
    );
    assert_eq!(session_outcome(Ok(SessionOutcome::Waking)), Outcome::Waking);

    let mut named = Vec::new();
    for code in ComputeCode::ALL {
        let outcome = session_outcome(Err(refusal(409, code.as_str())));
        match code {
            // Reasons about provider accounts and usage, which a session
            // open has no answer for.
            ComputeCode::AuthorizationUnavailable | ComputeCode::UsageUnavailable => {
                assert_eq!(outcome, Outcome::Unavailable)
            }
            // The rest keep their name across the wire.
            _ => {
                assert_eq!(outcome.code(), code.as_str());
                named.push(outcome);
            }
        }
    }
    assert_eq!(named.len(), 10);
    for error in unnamed() {
        assert_eq!(session_outcome(Err(error)), Outcome::Unavailable);
    }
}

#[test]
fn an_id_is_canonical_and_never_nil() {
    assert!(read_id("00000000-0000-4000-8000-0000000000b1").is_ok());
    for bad in [
        "00000000-0000-0000-0000-000000000000",
        "00000000-0000-4000-8000-0000000000B1",
        "000000000000400080000000000000b1",
        "",
    ] {
        assert_eq!(
            read_id(bad).err().map(|error| error.code),
            Some("invalid_request"),
            "{bad}"
        );
    }
}

#[test]
fn a_pod_keeps_every_value_and_what_was_not_reported_stays_unreported() {
    let reported: Pod = serde_json::from_value(json!({
        "id": "00000000-0000-4000-8000-000000000001",
        "bots": ["00000000-0000-4000-8000-0000000000b1"],
        "name": "Studio",
        "region": "eu",
        "desktop": true,
        "status": "sleeping",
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
        "verified_provider_capabilities": {
            "claude": ["direct_chat", "room", "routine"],
            "codex": ["direct_chat"],
            "grok": [],
        },
        "effective_plan": "starter",
        "requested_plan": "pro",
        "resize_state": "blocked_over_quota",
        "resize_blockers": [
            { "code": "over_bots", "current": 30, "target": 12 },
            { "code": "over_browsers", "current": 2, "target": 1 },
            { "code": "over_storage", "current": 19_456, "target": 10_240 },
            { "code": "usage_unavailable", "current": null, "target": null },
        ],
    }))
    .unwrap();
    let pod = wire_pod(reported);
    same(
        pod,
        wire::BotPod {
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
            power_state: Some(wire::PodPowerState::Sleeping),
            can_admit_bot: Some(false),
            can_admit_desktop: Some(true),
            disk_used_mb: Some(19_456),
            verified_provider_capabilities: [
                (
                    "claude".to_owned(),
                    vec![
                        wire::PodProviderCapability::DirectChat,
                        wire::PodProviderCapability::Room,
                        wire::PodProviderCapability::Routine,
                    ],
                ),
                (
                    "codex".to_owned(),
                    vec![wire::PodProviderCapability::DirectChat],
                ),
                ("grok".to_owned(), Vec::new()),
            ]
            .into(),
            effective_plan: Some(wire::PodPlan::Starter),
            requested_plan: Some(wire::PodPlan::Pro),
            resize_state: Some(wire::PodResizeState::BlockedOverQuota),
            resize_blockers: vec![
                wire::PodResizeBlocker {
                    code: wire::PodResizeBlockerCode::OverBots,
                    current: Some(30),
                    target: Some(12),
                },
                wire::PodResizeBlocker {
                    code: wire::PodResizeBlockerCode::OverBrowsers,
                    current: Some(2),
                    target: Some(1),
                },
                wire::PodResizeBlocker {
                    code: wire::PodResizeBlockerCode::OverStorage,
                    current: Some(19_456),
                    target: Some(10_240),
                },
                wire::PodResizeBlocker {
                    code: wire::PodResizeBlockerCode::UsageUnavailable,
                    current: None,
                    target: None,
                },
            ],
        },
    );

    // Every word of every list, under the same spelling on both sides.
    for (state, word) in [
        (wire::PodPowerState::Running, "running"),
        (wire::PodPowerState::Quiescing, "quiescing"),
        (wire::PodPowerState::Sleeping, "sleeping"),
        (wire::PodPowerState::Waking, "waking"),
    ] {
        let pod: Pod = serde_json::from_value(json!({
            "id": "00000000-0000-4000-8000-000000000001",
            "name": "Studio",
            "region": "eu",
            "desktop": false,
            "status": "online",
            "power_state": word,
        }))
        .unwrap();
        assert_eq!(wire_pod(pod).power_state, Some(state));
    }
    for (plan, word) in [
        (wire::PodPlan::Starter, "starter"),
        (wire::PodPlan::Plus, "plus"),
        (wire::PodPlan::Pro, "pro"),
    ] {
        let pod: Pod = serde_json::from_value(json!({
            "id": "00000000-0000-4000-8000-000000000001",
            "name": "Studio",
            "region": "eu",
            "desktop": false,
            "status": "online",
            "effective_plan": word,
            "requested_plan": word,
        }))
        .unwrap();
        let pod = wire_pod(pod);
        assert_eq!(pod.effective_plan, Some(plan));
        assert_eq!(pod.requested_plan, Some(plan));
    }
    for (state, word) in [
        (wire::PodResizeState::Idle, "idle"),
        (wire::PodResizeState::Pending, "pending"),
        (wire::PodResizeState::InProgress, "in_progress"),
        (wire::PodResizeState::BlockedOverQuota, "blocked_over_quota"),
        (wire::PodResizeState::Failed, "failed"),
    ] {
        let pod: Pod = serde_json::from_value(json!({
            "id": "00000000-0000-4000-8000-000000000001",
            "name": "Studio",
            "region": "eu",
            "desktop": false,
            "status": "online",
            "resize_state": word,
        }))
        .unwrap();
        assert_eq!(wire_pod(pod).resize_state, Some(state));
    }

    // A row from a service that reports none of it.
    let bare: Pod = serde_json::from_value(json!({
        "id": "00000000-0000-4000-8000-000000000001",
        "name": "Studio",
        "region": "eu",
        "desktop": false,
        "status": "online",
    }))
    .unwrap();
    same(
        wire_pod(bare),
        wire::BotPod {
            id: "00000000-0000-4000-8000-000000000001".into(),
            status: "online".into(),
            name: "Studio".into(),
            region: "eu".into(),
            ..Default::default()
        },
    );
}

#[test]
fn a_provider_account_keeps_its_alias_generation_and_overrides() {
    let account: ProviderAccount = serde_json::from_value(json!({
        "account_id": "00000000-0000-4000-8000-0000000000d1",
        "provider": "claude",
        "account_alias": "Account 1",
        "binding_generation": 7,
        "shared": true,
        "bots": [
            { "bot_id": "00000000-0000-4000-8000-0000000000b1", "override": false },
            { "bot_id": "00000000-0000-4000-8000-0000000000b2", "override": true },
        ],
    }))
    .unwrap();
    same(
        wire_provider_account(account),
        wire::PodProviderAccount {
            account_id: "00000000-0000-4000-8000-0000000000d1".into(),
            provider: "claude".into(),
            account_alias: "Account 1".into(),
            binding_generation: 7,
            shared: true,
            bots: vec![
                wire::PodProviderBot {
                    bot_id: "00000000-0000-4000-8000-0000000000b1".into(),
                    is_override: false,
                },
                wire::PodProviderBot {
                    bot_id: "00000000-0000-4000-8000-0000000000b2".into(),
                    is_override: true,
                },
            ],
        },
    );
}
