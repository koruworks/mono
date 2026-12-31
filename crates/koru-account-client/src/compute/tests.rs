// SPDX-License-Identifier: MPL-2.0
use super::*;

struct Fixture(String);

#[test]
fn old_inventory_keeps_the_picker_without_guessing_assignments() {
    struct Legacy;
    impl Transport for Legacy {
        fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            let new = body.get("assignments").is_some();
            Ok(HttpResponse {
                status: if new { 400 } else { 200 },
                document_removal: false,
                body: if new {
                    vec![]
                } else {
                    serde_json::to_vec(&serde_json::json!([{
                        "id":uuid::Uuid::from_u128(7), "name":"Studio",
                        "region":"us","desktop":true,"status":"online"
                    }]))
                    .unwrap()
                },
            })
        }
    }
    let auth = AccountAuthorization::Bearer(&AccessToken("test-token".into()));
    let client = AccountClient::with_transport(Arc::new(Legacy));
    assert!(client.bot_pods(&auth, None).unwrap()[0].bots.is_empty());
}

#[test]
fn pages_are_bound_to_the_active_account_and_move_forward() {
    let id = ReadUuid(uuid::Uuid::from_u128(7));
    struct Pods;
    impl Transport for Pods {
        fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
            assert_eq!(
                request.path_and_query,
                "/v1/account/compute/pods?capacity=1&power=1"
            );
            assert!(
                request
                    .headers
                    .iter()
                    .any(|(key, value)| key == "authorization" && value == "Bearer test-token")
            );
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(body.as_object().unwrap().len(), 3);
            assert_eq!(body["assignments"], true);
            assert_eq!(body["inventory"], true);
            assert!(body.get("after").is_some());
            Ok(HttpResponse {
                status: 200,
                document_removal: false,
                body: serde_json::to_vec(&serde_json::json!([{
                    "id":uuid::Uuid::from_u128(7),"name":"Studio","region":"us","desktop":false,"status":"offline",
                    "bots":[uuid::Uuid::from_u128(8)]
                }]))
                .unwrap(),
            })
        }
    }
    let auth = AccountAuthorization::Bearer(&AccessToken("test-token".into()));
    let client = AccountClient::with_transport(Arc::new(Pods));
    let pods = client.bot_pods(&auth, None).unwrap();
    assert_eq!(pods[0].id, id);
    assert_eq!(pods[0].bots[0].0, uuid::Uuid::from_u128(8));
    assert_eq!(pods[0].status, "offline");
    assert_eq!(pods[0].hosted_count, None);
    assert!(matches!(
        client.bot_pods(&auth, Some(id)),
        Err(ClientError::ContractMismatch)
    ));
}

#[test]
fn capacity_query_parses_extended_fields_and_falls_back_on_400() {
    use std::sync::Mutex;

    struct Extended;
    impl Transport for Extended {
        fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
            assert_eq!(
                request.path_and_query,
                "/v1/account/compute/pods?capacity=1&power=1"
            );
            let bots: Vec<_> = (10u128..18).map(uuid::Uuid::from_u128).collect();
            Ok(HttpResponse {
                status: 200,
                document_removal: false,
                body: serde_json::to_vec(&serde_json::json!([{
                    "id": uuid::Uuid::from_u128(1),
                    "name": "Pod A",
                    "region": "us",
                    "desktop": true,
                    "status": "online",
                    "bots": bots,
                    "hosted_count": 8,
                    "hosted_limit": 30,
                    "active_limit": 3,
                    "active_now": 2,
                    "queued_now": 1,
                    "desktop_count": 1,
                    "desktop_limit": 3,
                    "disk_gb": 6,
                    "disk_free_mb": 3584
                }]))
                .unwrap(),
            })
        }
    }
    let auth = AccountAuthorization::Bearer(&AccessToken("test-token".into()));
    let extended = AccountClient::with_transport(Arc::new(Extended))
        .bot_pods(&auth, None)
        .unwrap();
    assert_eq!(extended.len(), 1);
    assert_eq!(extended[0].bots.len(), 8);
    assert_eq!(extended[0].hosted_count, Some(8));
    assert_eq!(extended[0].hosted_limit, Some(30));
    assert_eq!(extended[0].active_limit, Some(3));
    assert_eq!(extended[0].active_now, Some(2));
    assert_eq!(extended[0].queued_now, Some(1));
    assert_eq!(extended[0].desktop_count, Some(1));
    assert_eq!(extended[0].desktop_limit, Some(3));
    assert_eq!(extended[0].disk_gb, Some(6));
    assert_eq!(extended[0].disk_free_mb, Some(3584));

    // Rolling upgrade: an older server rejects any query with 400 and
    // serves legacy 6-field JSON on plain `/v1/account/compute/pods`.
    struct RejectsQuery(Mutex<Vec<String>>);
    impl Transport for RejectsQuery {
        fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
            self.0.lock().unwrap().push(request.path_and_query.clone());
            if request.path_and_query.contains('?') {
                return Ok(HttpResponse {
                    status: 400,
                    document_removal: false,
                    body: vec![],
                });
            }
            Ok(HttpResponse {
                status: 200,
                document_removal: false,
                body: serde_json::to_vec(&serde_json::json!([{
                    "id": uuid::Uuid::from_u128(2),
                    "name": "Pod Legacy",
                    "region": "eu",
                    "desktop": true,
                    "status": "online",
                    "bots": [uuid::Uuid::from_u128(9)]
                }]))
                .unwrap(),
            })
        }
    }
    let seen = Arc::new(RejectsQuery(Mutex::new(Vec::new())));
    let legacy = AccountClient::with_transport(seen.clone())
        .bot_pods(&auth, None)
        .unwrap();
    assert_eq!(
        *seen.0.lock().unwrap(),
        vec![
            "/v1/account/compute/pods?capacity=1&power=1".to_owned(),
            "/v1/account/compute/pods?capacity=1".to_owned(),
            "/v1/account/compute/pods".to_owned(),
        ]
    );
    assert_eq!(legacy[0].name, "Pod Legacy");
    assert_eq!(legacy[0].bots.len(), 1);
    assert_eq!(legacy[0].hosted_count, None);
    assert_eq!(legacy[0].disk_free_mb, None);
}

/// A service that answers the Pod list only in the forms `takes` names, and
/// records every path it was asked.
struct TakesForms {
    takes: std::sync::Mutex<&'static [&'static str]>,
    asked: std::sync::Mutex<Vec<String>>,
}

impl TakesForms {
    fn new(takes: &'static [&'static str]) -> Arc<Self> {
        Arc::new(Self {
            takes: std::sync::Mutex::new(takes),
            asked: std::sync::Mutex::new(Vec::new()),
        })
    }
    /// What was asked since the last look.
    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }
}

impl Transport for TakesForms {
    fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
        self.asked
            .lock()
            .unwrap()
            .push(request.path_and_query.clone());
        let taken = self
            .takes
            .lock()
            .unwrap()
            .contains(&request.path_and_query.as_str());
        Ok(HttpResponse {
            status: if taken { 200 } else { 400 },
            document_removal: false,
            body: if taken { b"[]".to_vec() } else { vec![] },
        })
    }
}

const NEWEST: &str = "/v1/account/compute/pods?capacity=1&power=1";
const CAPACITY: &str = "/v1/account/compute/pods?capacity=1";
const PLAIN: &str = "/v1/account/compute/pods";

/// **A service one protocol behind is refused once, not on every read.** The
/// first hands-on test of the dedicated VM work (2026-12-31) read the Pod
/// list 33 times and was refused the newest form 33 times.
#[test]
fn a_form_the_service_refused_is_not_asked_again_on_the_next_read() {
    let auth = AccountAuthorization::Bearer(&AccessToken("test-token".into()));
    let service = TakesForms::new(&[CAPACITY, PLAIN]);
    let client = AccountClient::with_transport(service.clone());
    client.bot_pods(&auth, None).unwrap();
    assert_eq!(service.asked(), [NEWEST, CAPACITY]);
    // A clone is the same client: the account worker hands clones around.
    for client in [client.clone(), client.clone(), client] {
        client.bot_pods(&auth, None).unwrap();
        assert_eq!(service.asked(), [CAPACITY]);
    }
    // A service that takes the newest form is asked nothing else, ever.
    let current = TakesForms::new(&[NEWEST, CAPACITY, PLAIN]);
    let client = AccountClient::with_transport(current.clone());
    for _ in 0..3 {
        client.bot_pods(&auth, None).unwrap();
        assert_eq!(current.asked(), [NEWEST]);
    }
}

#[test]
fn the_newest_form_is_asked_again_after_a_while_and_when_the_service_changes() {
    let auth = AccountAuthorization::Bearer(&AccessToken("test-token".into()));
    // Kept for no time at all: every read begins with the newest form, which
    // is what a read does once the ten minutes are over.
    let service = TakesForms::new(&[PLAIN]);
    let client =
        AccountClient::with_transport(service.clone()).keeping_pod_list_form_for(Duration::ZERO);
    for _ in 0..2 {
        client.bot_pods(&auth, None).unwrap();
        assert_eq!(service.asked(), [NEWEST, CAPACITY, PLAIN]);
    }
    // The service is upgraded while the app runs. The form it took still
    // works, so the upgrade is noticed when the kept form is old: here, at
    // the next read.
    *service.takes.lock().unwrap() = &[NEWEST, CAPACITY, PLAIN];
    client.bot_pods(&auth, None).unwrap();
    assert_eq!(service.asked(), [NEWEST]);

    // A service that stops taking the form it took is asked from the newest
    // form again at once, and what it takes now is what is kept.
    let service = TakesForms::new(&[PLAIN]);
    let client = AccountClient::with_transport(service.clone());
    client.bot_pods(&auth, None).unwrap();
    assert_eq!(service.asked(), [NEWEST, CAPACITY, PLAIN]);
    *service.takes.lock().unwrap() = &[NEWEST];
    client.bot_pods(&auth, None).unwrap();
    assert_eq!(service.asked(), [PLAIN, NEWEST]);
    client.bot_pods(&auth, None).unwrap();
    assert_eq!(service.asked(), [NEWEST]);
}

/// A failure that is not a refusal of the form says nothing about the form.
#[test]
fn a_failed_read_keeps_what_was_known_about_the_service() {
    struct Down(Arc<TakesForms>, std::sync::atomic::AtomicBool);
    impl Transport for Down {
        fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
            if self.1.load(std::sync::atomic::Ordering::Relaxed) {
                self.0
                    .asked
                    .lock()
                    .unwrap()
                    .push(request.path_and_query.clone());
                return Ok(HttpResponse {
                    status: 503,
                    document_removal: false,
                    body: vec![],
                });
            }
            self.0.send(request)
        }
    }
    let auth = AccountAuthorization::Bearer(&AccessToken("test-token".into()));
    let service = TakesForms::new(&[CAPACITY]);
    let down = Arc::new(Down(service.clone(), false.into()));
    let client = AccountClient::with_transport(down.clone());
    client.bot_pods(&auth, None).unwrap();
    assert_eq!(service.asked(), [NEWEST, CAPACITY]);
    down.1.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(client.bot_pods(&auth, None).is_err());
    assert_eq!(service.asked(), [CAPACITY]);
    down.1.store(false, std::sync::atomic::Ordering::Relaxed);
    client.bot_pods(&auth, None).unwrap();
    assert_eq!(service.asked(), [CAPACITY]);
}
impl Transport for Fixture {
    fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
        assert_eq!(request.method, HttpMethod::Post);
        assert_eq!(
            request.path_and_query,
            format!("/v1/account/compute/sessions/{}", uuid::Uuid::from_u128(7))
        );
        assert!(
            request
                .headers
                .iter()
                .any(|(key, value)| key == "authorization" && value == "Bearer test-token")
        );
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body.as_object().unwrap().len(), 6);
        assert_eq!(body["intent"], "rejoin");
        assert!(body.get("owner_id").is_none());
        Ok(HttpResponse {
            status: 200,
            document_removal: false,
            body: serde_json::to_vec(&serde_json::json!({"peer":self.0})).unwrap(),
        })
    }
}

#[test]
fn only_pinned_peers_and_the_active_session() {
    let auth = AccountAuthorization::Bearer(&AccessToken("test-token".into()));
    let id = |n| ReadUuid(uuid::Uuid::from_u128(n));
    let client_key = "a".repeat(64);
    let request = Session {
        pod_id: None,
        workspace_id: id(1),
        bot_id: id(2),
        client: &client_key,
        desktop: true,
        intent: Intent::Rejoin,
        selector: "m1.fixture",
        protocol: None,
        wake: false,
        wake_reason: None,
        chat_claim_id: None,
    };
    let send = |peer: String| {
        AccountClient::with_transport(Arc::new(Fixture(peer))).bot_session(&auth, id(7), &request)
    };
    assert_eq!(
        send("b".repeat(64)).unwrap(),
        SessionOutcome::Admitted {
            peer: "b".repeat(64)
        }
    );
    for bad in [
        "0".repeat(64),
        client_key.clone(),
        "https://example.invalid".into(),
    ] {
        assert!(matches!(send(bad), Err(ClientError::ContractMismatch)));
    }
}

#[test]
fn validate_pod_name_enforces_trimmed_length_and_forbids_control_chars() {
    assert_eq!(validate_pod_name("  Pod Studio  ").unwrap(), "Pod Studio");
    assert_eq!(validate_pod_name(&"a".repeat(48)).unwrap().len(), 48);
    assert!(matches!(
        validate_pod_name(""),
        Err(ClientError::InvalidRequest)
    ));
    assert!(matches!(
        validate_pod_name("   \t  "),
        Err(ClientError::InvalidRequest)
    ));
    assert!(matches!(
        validate_pod_name(&"a".repeat(49)),
        Err(ClientError::InvalidRequest)
    ));
    assert!(matches!(
        validate_pod_name("Pod\nA"),
        Err(ClientError::InvalidRequest)
    ));
    assert!(matches!(
        validate_pod_name("Pod\u{0007}A"),
        Err(ClientError::InvalidRequest)
    ));
}

#[test]
fn rename_compute_pod_sends_trimmed_name_and_maps_server_statuses() {
    let pod_id = ReadUuid(uuid::Uuid::from_u128(42));
    let auth = AccountAuthorization::Bearer(&AccessToken("test-token".into()));

    struct RenameFixture {
        status: u16,
        reply_id: ReadUuid,
        reply_name: String,
    }
    impl Transport for RenameFixture {
        fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
            assert_eq!(request.method, HttpMethod::Post);
            assert_eq!(
                request.path_and_query,
                format!(
                    "/v1/account/compute/pods/{}/rename",
                    uuid::Uuid::from_u128(42)
                )
            );
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(body, serde_json::json!({ "name": "Studio Pod" }));
            Ok(HttpResponse {
                status: self.status,
                document_removal: false,
                body: if self.status == 200 {
                    serde_json::to_vec(&serde_json::json!({
                        "id": self.reply_id,
                        "name": self.reply_name,
                    }))
                    .unwrap()
                } else {
                    vec![]
                },
            })
        }
    }

    let ok = AccountClient::with_transport(Arc::new(RenameFixture {
        status: 200,
        reply_id: pod_id,
        reply_name: "Studio Pod".into(),
    }))
    .rename_compute_pod(&auth, pod_id, "  Studio Pod  ")
    .unwrap();
    assert_eq!(ok.id, pod_id);
    assert_eq!(ok.name, "Studio Pod");

    // 400 / 404 / 503 surface cleanly with status preserved.
    for status in [400, 404, 503] {
        let err = AccountClient::with_transport(Arc::new(RenameFixture {
            status,
            reply_id: pod_id,
            reply_name: "Studio Pod".into(),
        }))
        .rename_compute_pod(&auth, pod_id, "Studio Pod")
        .unwrap_err();
        assert_eq!(err, ClientError::ApiWithoutCode { status });
    }

    // Mismatched id in 200 response fails contract validation.
    let mismatch = AccountClient::with_transport(Arc::new(RenameFixture {
        status: 200,
        reply_id: ReadUuid(uuid::Uuid::from_u128(99)),
        reply_name: "Studio Pod".into(),
    }))
    .rename_compute_pod(&auth, pod_id, "Studio Pod")
    .unwrap_err();
    assert_eq!(mismatch, ClientError::ContractMismatch);

    // Invalid local requests fail before hitting transport.
    assert_eq!(
        AccountClient::with_transport(Arc::new(RenameFixture {
            status: 200,
            reply_id: pod_id,
            reply_name: "Studio Pod".into(),
        }))
        .rename_compute_pod(&auth, ReadUuid(uuid::Uuid::nil()), "Studio Pod")
        .unwrap_err(),
        ClientError::InvalidRequest
    );
    assert_eq!(
        AccountClient::with_transport(Arc::new(RenameFixture {
            status: 200,
            reply_id: pod_id,
            reply_name: "Studio Pod".into(),
        }))
        .rename_compute_pod(&auth, pod_id, "   ")
        .unwrap_err(),
        ClientError::InvalidRequest
    );
}

#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    method: String,
    path: String,
    request: serde_json::Value,
    status: u16,
    response: serde_json::Value,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Contract {
    #[allow(dead_code)]
    contract: String,
    #[allow(dead_code)]
    notes: Vec<String>,
    error_codes: Vec<String>,
    provider_ids: Vec<String>,
    provider_capabilities: Vec<PodProviderCapability>,
    pod_statuses: Vec<String>,
    power_states: Vec<PodPowerState>,
    plans: Vec<PodPlan>,
    resize_states: Vec<PodResizeState>,
    resize_blocker_codes: Vec<PodResizeBlockerCode>,
    wake_reasons: Vec<String>,
    cases: Vec<Case>,
}

fn contract() -> Contract {
    serde_json::from_str(CONTRACT_FIXTURES).expect("compute contract fixtures")
}

/// Answers each request with the fixture case for its path, in the order
/// given, and refuses to answer one whose method or body is not the case's.
struct Replay(std::sync::Mutex<Vec<Case>>);

impl Transport for Replay {
    fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
        let mut cases = self.0.lock().unwrap();
        assert!(
            !cases.is_empty(),
            "an exchange no case covers: {}",
            request.path_and_query
        );
        let case = cases.remove(0);
        assert_eq!(request.path_and_query, case.path, "{}", case.name);
        let method = match request.method {
            HttpMethod::Get => "GET",
            HttpMethod::Post => "POST",
            _ => "other",
        };
        assert_eq!(method, case.method, "{}", case.name);
        let sent = if request.body.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_slice(&request.body).unwrap()
        };
        assert_eq!(sent, case.request, "{}", case.name);
        assert_eq!(
            request
                .headers
                .iter()
                .any(|(key, value)| key == "content-type" && value == "application/json"),
            method == "POST",
            "{}",
            case.name
        );
        Ok(HttpResponse {
            status: case.status,
            document_removal: false,
            body: if case.response.is_null() {
                vec![]
            } else {
                serde_json::to_vec(&case.response).unwrap()
            },
        })
    }
}

fn fixture_id(text: &str) -> ReadUuid {
    ReadUuid(uuid::Uuid::parse_str(text).unwrap())
}

#[test]
fn the_contract_lists_are_the_ones_the_types_spell() {
    let contract = contract();
    assert_eq!(
        contract.error_codes,
        ComputeCode::ALL.map(ComputeCode::as_str)
    );
    for code in ComputeCode::ALL {
        assert_eq!(
            serde_json::to_value(code).unwrap(),
            serde_json::json!(code.as_str())
        );
        assert_eq!(ComputeCode::parse(code.as_str()), Some(code));
    }
    assert_eq!(ComputeCode::parse("bot_session_unavailable"), None);
    assert_eq!(contract.provider_ids, PROVIDER_IDS);
    assert_eq!(
        contract.provider_capabilities,
        [
            PodProviderCapability::DirectChat,
            PodProviderCapability::Room,
            PodProviderCapability::Routine
        ]
    );
    assert_eq!(
        contract.power_states,
        [
            PodPowerState::Running,
            PodPowerState::Quiescing,
            PodPowerState::Sleeping,
            PodPowerState::Waking
        ]
    );
    assert_eq!(
        contract.plans,
        [PodPlan::Starter, PodPlan::Plus, PodPlan::Pro]
    );
    assert_eq!(
        contract.resize_states,
        [
            PodResizeState::Idle,
            PodResizeState::Pending,
            PodResizeState::InProgress,
            PodResizeState::BlockedOverQuota,
            PodResizeState::Failed
        ]
    );
    assert_eq!(
        contract.resize_blocker_codes,
        [
            PodResizeBlockerCode::OverBots,
            PodResizeBlockerCode::OverBrowsers,
            PodResizeBlockerCode::OverStorage,
            PodResizeBlockerCode::UsageUnavailable
        ]
    );
    assert_eq!(
        contract.wake_reasons,
        [WakeReason::Chat, WakeReason::Move, WakeReason::Viewer]
            .map(|reason| serde_json::to_value(reason).unwrap())
    );
    // Every status the contract names decodes, with and without a desktop
    // where the contract allows one.
    for status in &contract.pod_statuses {
        let row = |desktop: bool| -> Pod {
            serde_json::from_value(serde_json::json!({
                "id": uuid::Uuid::from_u128(1), "name": "Pod", "region": "us",
                "desktop": desktop, "status": status
            }))
            .unwrap()
        };
        assert!(row(false).keeps_contract(), "{status}");
        assert_eq!(
            row(true).keeps_contract(),
            matches!(status.as_str(), "online" | "sleeping" | "waking"),
            "{status}"
        );
    }
}

#[test]
fn every_contract_fixture_is_what_the_client_sends_and_reads() {
    let contract = contract();
    let auth = AccountAuthorization::Bearer(&AccessToken("test-token".into()));
    let mut played = std::collections::BTreeSet::new();
    let mut play = |names: &[&str]| {
        let cases = names
            .iter()
            .map(|name| {
                assert!(played.insert((*name).to_owned()), "{name} played twice");
                contract
                    .cases
                    .iter()
                    .find(|case| case.name == *name)
                    .unwrap_or_else(|| panic!("no case {name}"))
                    .clone()
            })
            .collect();
        AccountClient::with_transport(Arc::new(Replay(std::sync::Mutex::new(cases))))
    };
    let refused = |error: ClientError, status: u16, code: ComputeCode| {
        assert_eq!(ComputeCode::of(&error), Some(code), "{error:?}");
        assert!(
            matches!(error, ClientError::Api { status: found, .. } if found == status),
            "{error:?}"
        );
    };

    // The listing, with every protocol 4 field.
    let pods = play(&["pods_power"]).bot_pods(&auth, None).unwrap();
    assert_eq!(
        pods.iter().map(|pod| pod.name.as_str()).collect::<Vec<_>>(),
        [
            "Studio",
            "Night desk",
            "Full sleeper",
            "Morning desk",
            "Shrinking",
            "Unread usage",
            "Always on"
        ]
    );
    let studio = &pods[0];
    assert_eq!(studio.status, "online");
    assert_eq!(studio.protocol_version, Some(4));
    assert_eq!(studio.power_state, Some(PodPowerState::Running));
    assert_eq!(studio.can_admit_bot, Some(true));
    assert_eq!(studio.can_admit_desktop, Some(true));
    assert_eq!(studio.disk_used_mb, Some(2560));
    assert_eq!(studio.disk_free_mb, Some(3584));
    assert_eq!(studio.verified_provider_capabilities.len(), 5);
    assert_eq!(
        studio.verified_provider_capabilities["codex"],
        [PodProviderCapability::DirectChat]
    );
    assert!(studio.verified_provider_capabilities["opencode"].is_empty());
    assert_eq!(studio.effective_plan, Some(PodPlan::Plus));
    assert_eq!(studio.requested_plan, Some(PodPlan::Plus));
    assert_eq!(studio.resize_state, Some(PodResizeState::Idle));
    assert!(studio.resize_blockers.is_empty());
    // A sleeping Pod keeps its desktop and can still be chosen.
    let sleeping = &pods[1];
    assert_eq!(sleeping.status, "sleeping");
    assert!(sleeping.desktop);
    assert_eq!(sleeping.power_state, Some(PodPowerState::Sleeping));
    assert_eq!(sleeping.can_admit_bot, Some(true));
    // A full Pod that is asleep says so without being woken.
    let full = &pods[2];
    assert_eq!(full.power_state, Some(PodPowerState::Sleeping));
    assert_eq!(full.can_admit_bot, Some(false));
    assert_eq!(full.can_admit_desktop, Some(false));
    assert_eq!((full.hosted_count, full.hosted_limit), (Some(10), Some(10)));
    let waking = &pods[3];
    assert_eq!(waking.status, "waking");
    assert_eq!(waking.power_state, Some(PodPowerState::Waking));
    assert_eq!(waking.disk_used_mb, None);
    assert_eq!(waking.effective_plan, Some(PodPlan::Pro));
    let shrinking = &pods[4];
    assert_eq!(shrinking.effective_plan, Some(PodPlan::Plus));
    assert_eq!(shrinking.requested_plan, Some(PodPlan::Starter));
    assert_eq!(
        shrinking.resize_state,
        Some(PodResizeState::BlockedOverQuota)
    );
    assert_eq!(
        shrinking.resize_blockers,
        [
            PodResizeBlocker {
                code: PodResizeBlockerCode::OverBots,
                current: Some(12),
                target: Some(10)
            },
            PodResizeBlocker {
                code: PodResizeBlockerCode::OverBrowsers,
                current: Some(2),
                target: Some(1)
            },
            PodResizeBlocker {
                code: PodResizeBlockerCode::OverStorage,
                current: Some(5120),
                target: Some(4096)
            },
        ]
    );
    let unread = &pods[5];
    assert_eq!(unread.power_state, Some(PodPowerState::Quiescing));
    assert_eq!(unread.resize_state, Some(PodResizeState::Failed));
    assert_eq!(
        unread.resize_blockers,
        [PodResizeBlocker {
            code: PodResizeBlockerCode::UsageUnavailable,
            current: None,
            target: None
        }]
    );
    // A Pod that cannot sleep reports protocol 3 and no restriction.
    let always_on = &pods[6];
    assert_eq!(always_on.protocol_version, Some(3));
    assert!(always_on.verified_provider_capabilities.is_empty());
    assert_eq!(always_on.effective_plan, None);
    assert_eq!(always_on.requested_plan, None);
    // What was read survives being written and read again.
    let again: Vec<Pod> = serde_json::from_value(serde_json::to_value(&pods).unwrap()).unwrap();
    assert_eq!(again, pods);

    // A service that does not know `power=1` is asked the older question,
    // and its rows carry nothing from protocol 4.
    let older = play(&["pods_power_not_known", "pods_capacity"])
        .bot_pods(&auth, None)
        .unwrap();
    assert_eq!(older.len(), 1);
    assert_eq!(older[0].hosted_limit, Some(30));
    assert_eq!(older[0].protocol_version, None);
    assert_eq!(older[0].power_state, None);
    assert_eq!(older[0].can_admit_bot, None);
    assert_eq!(older[0].disk_used_mb, None);
    assert!(older[0].verified_provider_capabilities.is_empty());
    assert_eq!(older[0].resize_state, None);
    assert!(older[0].resize_blockers.is_empty());

    // Session open.
    let client_key = "a".repeat(64);
    let peer = "b".repeat(64);
    let chat = fixture_id("00000000-0000-5000-8000-0000000000e1");
    let desktop = fixture_id("00000000-0000-5000-8000-0000000000e2");
    let claim = fixture_id("00000000-0000-4000-8000-0000000000c1");
    let pod = fixture_id("00000000-0000-4000-8000-000000000002");
    let session = |protocol_4: bool, reason: Option<WakeReason>, claim: Option<ReadUuid>| Session {
        pod_id: None,
        workspace_id: fixture_id("00000000-0000-4000-8000-0000000000a1"),
        bot_id: fixture_id("00000000-0000-4000-8000-0000000000b1"),
        desktop: false,
        intent: Intent::Rejoin,
        client: &client_key,
        selector: "m1.fixture",
        protocol: protocol_4.then_some(4),
        wake: reason.is_some(),
        wake_reason: reason,
        chat_claim_id: claim,
    };
    assert_eq!(
        play(&["session_open_protocol_3"])
            .bot_session(&auth, chat, &session(false, None, None))
            .unwrap(),
        SessionOutcome::Admitted { peer: peer.clone() }
    );
    refused(
        play(&["session_open_protocol_3_held"])
            .bot_session(&auth, chat, &session(false, None, None))
            .unwrap_err(),
        409,
        ComputeCode::Held,
    );
    refused(
        play(&["session_open_passive_sleeping"])
            .bot_session(&auth, chat, &session(true, None, None))
            .unwrap_err(),
        409,
        ComputeCode::Sleeping,
    );
    assert_eq!(
        play(&["session_open_wake_for_chat"])
            .bot_session(
                &auth,
                chat,
                &session(true, Some(WakeReason::Chat), Some(claim))
            )
            .unwrap(),
        SessionOutcome::Waking
    );
    assert_eq!(
        play(&["session_open_claim_admitted"])
            .bot_session(
                &auth,
                chat,
                &session(true, Some(WakeReason::Chat), Some(claim))
            )
            .unwrap(),
        SessionOutcome::Admitted { peer: peer.clone() }
    );
    assert_eq!(
        play(&["session_open_wake_for_move"])
            .bot_session(
                &auth,
                desktop,
                &Session {
                    pod_id: Some(pod),
                    desktop: true,
                    intent: Intent::Login,
                    ..session(true, Some(WakeReason::Move), None)
                }
            )
            .unwrap(),
        SessionOutcome::Waking
    );
    refused(
        play(&["session_open_wake_for_viewer"])
            .bot_session(
                &auth,
                desktop,
                &Session {
                    desktop: true,
                    ..session(true, Some(WakeReason::Viewer), None)
                },
            )
            .unwrap_err(),
        503,
        ComputeCode::WakeFailed,
    );
    refused(
        play(&["session_open_in_use"])
            .bot_session(&auth, chat, &session(true, None, Some(claim)))
            .unwrap_err(),
        409,
        ComputeCode::InUse,
    );
    for (name, code) in [
        ("session_open_held", ComputeCode::Held),
        ("session_open_capacity", ComputeCode::Capacity),
        ("session_open_conflict", ComputeCode::Conflict),
        (
            "session_open_capability_unverified",
            ComputeCode::CapabilityUnverified,
        ),
        (
            "session_open_executable_unverified",
            ComputeCode::ExecutableUnverified,
        ),
        ("session_open_binding_changed", ComputeCode::BindingChanged),
    ] {
        refused(
            play(&[name])
                .bot_session(&auth, chat, &session(true, None, None))
                .unwrap_err(),
            409,
            code,
        );
    }

    // The chat claim, and a wake that opens nothing.
    assert!(
        play(&["cancel_claim_cancelled"])
            .cancel_bot_session_claim(&auth, chat, claim)
            .unwrap()
    );
    assert!(
        !play(&["cancel_claim_already_settled"])
            .cancel_bot_session_claim(&auth, chat, claim)
            .unwrap()
    );
    assert_eq!(
        play(&["wake_waking"]).wake_compute_pod(&auth, pod).unwrap(),
        PodWake::Waking
    );
    assert_eq!(
        play(&["wake_already_running"])
            .wake_compute_pod(&auth, pod)
            .unwrap(),
        PodWake::Running
    );
    refused(
        play(&["wake_failed"])
            .wake_compute_pod(&auth, pod)
            .unwrap_err(),
        503,
        ComputeCode::WakeFailed,
    );
    refused(
        play(&["wake_held"])
            .wake_compute_pod(&auth, pod)
            .unwrap_err(),
        409,
        ComputeCode::Held,
    );

    // Provider accounts.
    let accounts = play(&["providers_list"]).pod_providers(&auth, pod).unwrap();
    assert_eq!(accounts.len(), 3);
    let shared = &accounts[0];
    assert_eq!(
        shared.account_id,
        fixture_id("00000000-0000-4000-8000-0000000000d1")
    );
    assert_eq!(shared.provider, "claude");
    assert_eq!(shared.account_alias, "Account 1");
    assert_eq!(shared.binding_generation, 7);
    assert!(shared.shared);
    assert_eq!(shared.bots.len(), 2);
    assert!(shared.bots.iter().all(|bot| !bot.is_override));
    assert!(!accounts[1].shared);
    assert_eq!(
        accounts[1].bots,
        [ProviderBot {
            bot_id: fixture_id("00000000-0000-4000-8000-0000000000b3"),
            is_override: true
        }]
    );
    assert_eq!(accounts[2].provider, "codex");
    assert!(accounts[2].bots.is_empty());
    let again: Vec<ProviderAccount> =
        serde_json::from_value(serde_json::to_value(&accounts).unwrap()).unwrap();
    assert_eq!(again, accounts);
    refused(
        play(&["providers_list_authorization_unavailable"])
            .pod_providers(&auth, pod)
            .unwrap_err(),
        503,
        ComputeCode::AuthorizationUnavailable,
    );
    assert_eq!(
        play(&["provider_disconnect"])
            .disconnect_bot_provider(
                &auth,
                pod,
                fixture_id("00000000-0000-4000-8000-0000000000b1"),
                "claude"
            )
            .unwrap(),
        12
    );
    let account = fixture_id("00000000-0000-4000-8000-0000000000d1");
    assert_eq!(
        play(&["provider_revoke"])
            .revoke_shared_pod_provider(&auth, pod, account, 7)
            .unwrap(),
        ProviderRevocation {
            revocation_seq: 13,
            affected_bots: vec![
                fixture_id("00000000-0000-4000-8000-0000000000b1"),
                fixture_id("00000000-0000-4000-8000-0000000000b2")
            ],
        }
    );
    refused(
        play(&["provider_revoke_binding_changed"])
            .revoke_shared_pod_provider(&auth, pod, account, 7)
            .unwrap_err(),
        409,
        ComputeCode::BindingChanged,
    );

    // Nothing in the file is left unplayed.
    let named: std::collections::BTreeSet<_> = contract
        .cases
        .iter()
        .map(|case| case.name.clone())
        .collect();
    assert_eq!(named.len(), contract.cases.len(), "a case name is repeated");
    assert_eq!(played, named);
}

#[test]
fn rows_outside_the_contract_are_refused_whole() {
    let auth = AccountAuthorization::Bearer(&AccessToken("test-token".into()));
    struct Rows(serde_json::Value);
    impl Transport for Rows {
        fn send(&self, _: HttpRequest) -> Result<HttpResponse, TransportError> {
            Ok(HttpResponse {
                status: 200,
                document_removal: false,
                body: serde_json::to_vec(&self.0).unwrap(),
            })
        }
    }
    let list = |change: serde_json::Value| {
        let mut row = serde_json::json!({
            "id": uuid::Uuid::from_u128(1), "name": "Pod", "region": "us",
            "desktop": false, "status": "sleeping", "protocol_version": 4,
            "power_state": "sleeping", "can_admit_bot": false
        });
        for (key, value) in change.as_object().unwrap() {
            row[key] = value.clone();
        }
        AccountClient::with_transport(Arc::new(Rows(serde_json::json!([row]))))
            .bot_pods(&auth, None)
    };
    assert_eq!(list(serde_json::json!({})).unwrap().len(), 1);
    assert_eq!(list(serde_json::json!({"desktop": true})).unwrap().len(), 1);
    // Every agent the contract names is read, the newest one included, and
    // a Pod that says nothing of it has verified nothing for it.
    let verified = |reported: serde_json::Value| {
        list(serde_json::json!({ "verified_provider_capabilities": reported }))
            .unwrap()
            .remove(0)
            .verified_provider_capabilities
    };
    let muse = verified(serde_json::json!({"muse": ["direct_chat", "routine"]}));
    assert_eq!(
        muse["muse"],
        [
            PodProviderCapability::DirectChat,
            PodProviderCapability::Routine
        ]
    );
    assert!(!verified(serde_json::json!({"claude": ["direct_chat"]})).contains_key("muse"));
    assert!(verified(serde_json::json!({})).is_empty());
    for (change, error) in [
        // Only a Pod that is online, sleeping or waking has a desktop.
        (
            serde_json::json!({"status": "offline", "desktop": true}),
            ClientError::ContractMismatch,
        ),
        (
            serde_json::json!({"status": "hibernating"}),
            ClientError::ContractMismatch,
        ),
        (
            serde_json::json!({"protocol_version": 5}),
            ClientError::ContractMismatch,
        ),
        (
            serde_json::json!({"verified_provider_capabilities": {"other": ["room"]}}),
            ClientError::ContractMismatch,
        ),
        (
            serde_json::json!({"verified_provider_capabilities": {"claude": ["room", "room"]}}),
            ClientError::ContractMismatch,
        ),
        (
            serde_json::json!({"resize_blockers": [{"code": "over_bots"}, {"code": "over_bots"}]}),
            ClientError::ContractMismatch,
        ),
        // A word the contract does not have is not read at all.
        (
            serde_json::json!({"power_state": "hibernating"}),
            ClientError::InvalidResponse,
        ),
        (
            serde_json::json!({"verified_provider_capabilities": {"claude": ["voice"]}}),
            ClientError::InvalidResponse,
        ),
        (
            serde_json::json!({"effective_plan": "enterprise"}),
            ClientError::InvalidResponse,
        ),
        (
            serde_json::json!({"wake_at": 1}),
            ClientError::InvalidResponse,
        ),
    ] {
        assert_eq!(list(change.clone()).unwrap_err(), error, "{change}");
    }
}

#[test]
fn a_session_open_refuses_what_protocol_4_does_not_allow() {
    let auth = AccountAuthorization::Bearer(&AccessToken("test-token".into()));
    struct Reply(u16, serde_json::Value);
    impl Transport for Reply {
        fn send(&self, _: HttpRequest) -> Result<HttpResponse, TransportError> {
            Ok(HttpResponse {
                status: self.0,
                document_removal: false,
                body: serde_json::to_vec(&self.1).unwrap(),
            })
        }
    }
    let client_key = "a".repeat(64);
    let id = |n| ReadUuid(uuid::Uuid::from_u128(n));
    let base = || Session {
        pod_id: None,
        workspace_id: id(1),
        bot_id: id(2),
        desktop: false,
        intent: Intent::Rejoin,
        client: &client_key,
        selector: "m1.fixture",
        protocol: Some(4),
        wake: false,
        wake_reason: None,
        chat_claim_id: None,
    };
    let open = |status: u16, reply: serde_json::Value, session: Session<'_>| {
        AccountClient::with_transport(Arc::new(Reply(status, reply))).bot_session(
            &auth,
            id(7),
            &session,
        )
    };
    let waking = || serde_json::json!({"status": "waking"});

    // Requests that are not the contract never leave.
    for bad in [
        Session {
            protocol: Some(3),
            ..base()
        },
        Session {
            protocol: None,
            wake: true,
            wake_reason: Some(WakeReason::Chat),
            ..base()
        },
        Session {
            protocol: None,
            chat_claim_id: Some(id(9)),
            ..base()
        },
        Session {
            wake: true,
            ..base()
        },
        Session {
            wake_reason: Some(WakeReason::Chat),
            ..base()
        },
        Session {
            wake: true,
            wake_reason: Some(WakeReason::Move),
            chat_claim_id: Some(id(9)),
            ..base()
        },
        Session {
            wake: true,
            wake_reason: Some(WakeReason::Viewer),
            chat_claim_id: Some(id(9)),
            ..base()
        },
        Session {
            chat_claim_id: Some(id(0)),
            ..base()
        },
    ] {
        assert_eq!(
            open(202, waking(), bad).unwrap_err(),
            ClientError::InvalidRequest
        );
    }

    // `waking` answers only a request that sent protocol 4, and is the only
    // power word a session open may answer.
    assert_eq!(open(202, waking(), base()).unwrap(), SessionOutcome::Waking);
    assert_eq!(
        open(
            202,
            waking(),
            Session {
                protocol: None,
                ..base()
            }
        )
        .unwrap_err(),
        ClientError::ContractMismatch
    );
    assert_eq!(
        open(200, serde_json::json!({"status": "running"}), base()).unwrap_err(),
        ClientError::ContractMismatch
    );
    assert_eq!(
        open(
            200,
            serde_json::json!({"peer": "b".repeat(64), "status": "waking"}),
            base()
        )
        .unwrap_err(),
        ClientError::InvalidResponse
    );

    // The older refusal body is read on this route only, and only for the
    // three words it ever carried.
    assert_eq!(
        ComputeCode::of(&open(409, serde_json::json!({"status": "capacity"}), base()).unwrap_err()),
        Some(ComputeCode::Capacity)
    );
    for (status, reply) in [
        (409, serde_json::json!({"status": "sleeping"})),
        (409, serde_json::json!({"status": "held", "extra": 1})),
        (503, serde_json::json!({"status": "held"})),
    ] {
        assert_eq!(
            open(status, reply, base()).unwrap_err(),
            ClientError::ApiWithoutCode { status }
        );
    }
    assert_eq!(
        AccountClient::with_transport(Arc::new(Reply(409, serde_json::json!({"status": "held"}))))
            .wake_compute_pod(&auth, id(3))
            .unwrap_err(),
        ClientError::ApiWithoutCode { status: 409 }
    );
    // A code the contract does not define stays a refusal without a reason.
    let other = open(
        409,
        serde_json::json!({"code": "something_new", "message": ""}),
        base(),
    )
    .unwrap_err();
    assert_eq!(ComputeCode::of(&other), None);
}

#[test]
fn provider_accounts_outside_the_contract_are_refused_whole() {
    let auth = AccountAuthorization::Bearer(&AccessToken("test-token".into()));
    struct Accounts(serde_json::Value);
    impl Transport for Accounts {
        fn send(&self, _: HttpRequest) -> Result<HttpResponse, TransportError> {
            Ok(HttpResponse {
                status: 200,
                document_removal: false,
                body: serde_json::to_vec(&serde_json::json!({"providers": self.0})).unwrap(),
            })
        }
    }
    let id = uuid::Uuid::from_u128;
    let account = |account: u128, provider: &str, alias: &str, bots: &[u128]| {
        serde_json::json!({
            "account_id": id(account), "provider": provider, "account_alias": alias,
            "binding_generation": 1, "shared": true,
            "bots": bots.iter().map(|bot| serde_json::json!({"bot_id": id(*bot), "override": false})).collect::<Vec<_>>()
        })
    };
    let read = |accounts: serde_json::Value| {
        AccountClient::with_transport(Arc::new(Accounts(accounts)))
            .pod_providers(&auth, ReadUuid(id(1)))
    };
    assert_eq!(
        read(serde_json::json!([
            account(1, "claude", "Account 1", &[5]),
            account(2, "codex", "Account 1", &[5])
        ]))
        .unwrap()
        .len(),
        2
    );
    // Every agent the contract names may have an account on a Pod.
    for provider in PROVIDER_IDS {
        let listed = read(serde_json::json!([account(1, provider, "Account 1", &[5])])).unwrap();
        assert_eq!(listed[0].provider, provider);
    }
    assert!(PROVIDER_IDS.contains(&"muse"));
    for bad in [
        // The same account twice, or one Bot on two accounts of a provider.
        serde_json::json!([
            account(1, "claude", "Account 1", &[]),
            account(1, "claude", "Account 2", &[])
        ]),
        serde_json::json!([
            account(1, "claude", "Account 1", &[5]),
            account(2, "claude", "Account 2", &[5])
        ]),
        serde_json::json!([account(1, "other", "Account 1", &[])]),
        // The label is never an address.
        serde_json::json!([account(1, "claude", "someone@example.com", &[])]),
        serde_json::json!([account(1, "claude", " ", &[])]),
        serde_json::json!([account(1, "claude", &"a".repeat(65), &[])]),
        serde_json::json!([account(0, "claude", "Account 1", &[])]),
        serde_json::json!([account(1, "claude", "Account 1", &[0])]),
    ] {
        assert_eq!(
            read(bad.clone()).unwrap_err(),
            ClientError::ContractMismatch,
            "{bad}"
        );
    }
    assert_eq!(
        AccountClient::with_transport(Arc::new(Accounts(serde_json::json!([]))))
            .disconnect_bot_provider(&auth, ReadUuid(id(1)), ReadUuid(id(2)), "other")
            .unwrap_err(),
        ClientError::InvalidRequest
    );
    // A disconnect for an agent the contract names is sent, naming it.
    struct Disconnects;
    impl Transport for Disconnects {
        fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
            let sent: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            assert!(PROVIDER_IDS.contains(&sent["provider"].as_str().unwrap()));
            Ok(HttpResponse {
                status: 200,
                document_removal: false,
                body: serde_json::to_vec(&serde_json::json!({"revocation_seq": 9})).unwrap(),
            })
        }
    }
    for provider in PROVIDER_IDS {
        assert_eq!(
            AccountClient::with_transport(Arc::new(Disconnects))
                .disconnect_bot_provider(&auth, ReadUuid(id(1)), ReadUuid(id(2)), provider)
                .unwrap(),
            9,
            "{provider}"
        );
    }
}
