// SPDX-License-Identifier: MPL-2.0

//! Actual HTTP handlers -> real Agent identity journal -> real SQLite Store.
//! Only the transport, protected key, clock and current host fence are local
//! fixtures. No socket, filesystem root, event worker or remote sink is opened.
use super::*;
use crate::creation::{Composition, CreationIssuer, Issued, IssuerFuture};
use axum::{
    body::{Body, to_bytes},
    http::{Request as HttpRequest, StatusCode},
};
use koru_account_runtime::identity::SqliteTrustRepository;
use koru_device::{
    DeviceDescriptorV1, DeviceId, DeviceSigningKey, ReplicationEndpointSecret, TrustRepository,
};
use koru_store_core::{
    creation::{Allocation, PublicationAuthority, Seal},
    profile_units::binding::DeviceIdentity,
};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tower::ServiceExt;

#[derive(Default)]
struct Gate {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
struct JournalIssuer {
    repository: Mutex<SqliteTrustRepository>,
    key: DeviceSigningKey,
    current: Arc<AtomicBool>,
    issued: AtomicUsize,
    gate: Mutex<Option<Arc<Gate>>>,
    last: Mutex<Option<Seal>>,
}
impl JournalIssuer {
    fn new() -> Arc<Self> {
        let mut repository = SqliteTrustRepository::in_memory().unwrap();
        let key = DeviceSigningKey::from_secret_bytes([49; 32]);
        let endpoint = ReplicationEndpointSecret::from_secret_bytes([50; 32]);
        repository
            .initialize(&DeviceDescriptorV1::new(
                DeviceId::new(),
                "Creation fixture".into(),
                &key,
                endpoint.endpoint_id(),
                100,
            ))
            .unwrap();
        Arc::new(Self {
            repository: Mutex::new(repository),
            key,
            current: Arc::new(AtomicBool::new(true)),
            issued: AtomicUsize::new(0),
            gate: Mutex::new(None),
            last: Mutex::new(None),
        })
    }
    fn attempt(&self) -> CreationAttempt {
        CreationAttempt::RequiredIssuer {
            retry: Retry::fresh(self.repository.lock().unwrap().creation_issuer().unwrap()),
        }
    }
}
struct Permit {
    allocation: Allocation,
    current: Arc<AtomicBool>,
}
impl PublicationAuthority for Permit {
    fn with_current(
        &self,
        allocation: &Allocation,
        effect: &mut dyn FnMut() -> koru_store_core::Result<()>,
    ) -> koru_store_core::Result<()> {
        if !self.current.load(Ordering::SeqCst) || allocation != &self.allocation {
            return Err(Error::bare(Code::CreationUnavailable));
        }
        effect()
    }
}
impl CreationIssuer for JournalIssuer {
    fn context(&self) -> IssuerFuture<'_, DeviceIdentity> {
        Box::pin(async move {
            if !self.current.load(Ordering::SeqCst) {
                return Err(Error::bare(Code::CreationUnavailable));
            }
            self.repository
                .lock()
                .unwrap()
                .creation_issuer()
                .map_err(|_| Error::bare(Code::CreationUnavailable))
        })
    }
    fn issue(&self, request: Request) -> IssuerFuture<'_, Issued> {
        Box::pin(async move {
            self.issued.fetch_add(1, Ordering::SeqCst);
            let gate = self.gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                gate.entered.notify_one();
                gate.release.notified().await;
            }
            if !self.current.load(Ordering::SeqCst) {
                return Err(Error::bare(Code::CreationUnavailable));
            }
            let seal = self
                .repository
                .lock()
                .unwrap()
                .issue_workspace_creation(&request, &self.key, 1234)
                .map_err(|error| {
                    Error::bare(match error.code {
                        "creation_conflict" => Code::IdempotencyConflict,
                        "creation_too_large" => Code::PayloadTooLarge,
                        _ => Code::CreationUnavailable,
                    })
                })?;
            *self.last.lock().unwrap() = Some(seal.clone());
            Ok(Issued {
                publication: Arc::new(Permit {
                    allocation: seal.allocation.clone(),
                    current: self.current.clone(),
                }),
                seal,
            })
        })
    }
}
#[derive(Default)]
struct Events(AtomicUsize);
impl crate::CatalogEventSink for Events {
    fn publish(&self, _: koru_events::Draft) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
fn state(composition: Composition) -> Arc<AppState> {
    Arc::new(
        AppState::new(
            koru_store_core::service::Store::open(
                SqliteCatalog::in_memory().unwrap(),
                SqliteBackend::in_memory(),
            )
            .unwrap(),
            "<memory>".into(),
            "custody".into(),
            100,
        )
        .with_creation(composition),
    )
}
fn request(method: &str, path: &str, body: serde_json::Value, scope: Scope) -> HttpRequest<Body> {
    let mut request = HttpRequest::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    request.extensions_mut().insert(Caller {
        scopes: vec![scope],
        label: "custody test".into(),
    });
    request
}
async fn response(
    app: axum::Router,
    request: HttpRequest<Body>,
) -> (StatusCode, serde_json::Value) {
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}
fn welcome(issuer: &JournalIssuer) -> serde_json::Value {
    serde_json::json!({ "creation": issuer.attempt(), "id": ProfileId::new(), "name": " Owner ",
        "collaboration_display_name": " Person ", "purpose": " Notes ", "avatar": "color:blue",
        "workspace": { "name": " First ", "icon": "house", "color": "blue" } })
}

#[tokio::test]
async fn protected_paths_refuse_replaced_host_missing_context_and_denied_scope_without_effects() {
    let issuer = JournalIssuer::new();
    let required = state(Composition::required(Some(issuer.clone())));
    let legacy = state(Composition::legacy_unsealed());
    let required_app = crate::router_for_trusted_requests(required.clone());
    let legacy_app = crate::router_for_trusted_requests(legacy.clone());
    let (status, context) = response(
        required_app.clone(),
        request(
            "GET",
            "/v1/workspace-creation-context",
            serde_json::Value::Null,
            Scope::ManageWorkspaces,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let context: koru_store_wire::WorkspaceCreationContext =
        serde_json::from_value(context).unwrap();
    assert_eq!(context.mode, Mode::RequiredIssuer);
    assert_eq!(
        context.issuer,
        Some(issuer.repository.lock().unwrap().creation_issuer().unwrap())
    );
    for (path, body) in [
        ("/v1/issued-profile-workspaces", welcome(&issuer)),
        (
            "/v1/issued-workspaces",
            serde_json::json!({
                "creation": issuer.attempt(), "owner": ProfileId::new(), "name": "Work"
            }),
        ),
    ] {
        // Context was obtained from the required issuer, then discovery changed
        // to a legacy host. The protected endpoint must preserve the mode pin.
        let (_, error) = response(
            legacy_app.clone(),
            request("POST", path, body.clone(), Scope::ManageWorkspaces),
        )
        .await;
        assert_eq!(error["code"], "creation_unavailable");
        let (status, _) = response(
            required_app.clone(),
            request("POST", path, body.clone(), Scope::ReadDocuments),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let mut absent = body.clone();
        absent.as_object_mut().unwrap().remove("creation");
        let (_, error) = response(
            required_app.clone(),
            request("POST", path, absent, Scope::ManageWorkspaces),
        )
        .await;
        assert_eq!(error["code"], "creation_unavailable");
        let mut wrong = body;
        wrong["creation"] = serde_json::to_value(CreationAttempt::LegacyUnsealed).unwrap();
        let (_, error) = response(
            required_app.clone(),
            request("POST", path, wrong, Scope::ManageWorkspaces),
        )
        .await;
        assert_eq!(error["code"], "creation_unavailable");
    }
    assert_eq!(issuer.issued.load(Ordering::SeqCst), 0);
    assert!(
        required
            .store
            .lock()
            .unwrap()
            .profiles()
            .unwrap()
            .is_empty()
    );
    assert!(legacy.store.lock().unwrap().profiles().unwrap().is_empty());
}

#[tokio::test]
async fn old_permissive_router_cannot_accept_protected_required_request() {
    // This is the old wire shape: serde accepts and discards unknown creation
    // context on its ordinary route. A distinct top-level path fences that host.
    #[derive(serde::Deserialize)]
    struct OldWorkspace {
        owner: ProfileId,
        name: String,
    }
    #[derive(serde::Deserialize)]
    struct OldWelcome {
        id: ProfileId,
        name: String,
        workspace: koru_store_wire::FirstWorkspace,
    }
    let effects = Arc::new(AtomicUsize::new(0));
    let counter = effects.clone();
    let welcome_counter = effects.clone();
    let app = axum::Router::new()
        .route(
            "/v1/workspaces",
            axum::routing::post(move |Json(body): Json<OldWorkspace>| async move {
                let _ = (body.owner, body.name);
                counter.fetch_add(1, Ordering::SeqCst);
                StatusCode::OK
            }),
        )
        .route(
            "/v1/profiles/with-workspace",
            axum::routing::post(move |Json(body): Json<OldWelcome>| async move {
                let _ = (body.id, body.name, body.workspace);
                welcome_counter.fetch_add(1, Ordering::SeqCst);
                StatusCode::OK
            }),
        );
    let issuer = JournalIssuer::new();
    let body = serde_json::json!({ "creation": issuer.attempt(), "owner": ProfileId::new(), "name": "Work" });
    // Prove the old decoder's permissiveness, rather than assuming it rejects.
    let decoded: OldWorkspace = serde_json::from_value(body.clone()).unwrap();
    assert_eq!(decoded.name, "Work");
    let welcome_body = welcome(&issuer);
    let decoded: OldWelcome = serde_json::from_value(welcome_body.clone()).unwrap();
    assert_eq!(decoded.workspace.name, " First ");
    for (path, body) in [
        ("/v1/issued-workspaces", body),
        ("/v1/issued-profile-workspaces", welcome_body),
    ] {
        let result = app
            .clone()
            .oneshot(request("POST", path, body.clone(), Scope::ManageWorkspaces))
            .await
            .unwrap();
        assert_eq!(result.status(), StatusCode::NOT_FOUND);
    }
    assert_eq!(effects.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn real_journal_welcome_exact_retry_after_rename_keeps_ids_and_emits_no_duplicate_events() {
    let issuer = JournalIssuer::new();
    let state = state(Composition::required(Some(issuer.clone())));
    let events = Arc::new(Events::default());
    assert!(state.set_catalog_event_sink(events.clone()));
    let changes = state.subscribe_catalog_changes();
    let app = crate::router_for_trusted_requests(state.clone());
    let body = welcome(&issuer);
    let (status, created) = response(
        app.clone(),
        request(
            "POST",
            "/v1/issued-profile-workspaces",
            body.clone(),
            Scope::ManageWorkspaces,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let created: koru_store_wire::CreatedProfile = serde_json::from_value(created).unwrap();
    let seal = issuer.last.lock().unwrap().clone().unwrap();
    assert_eq!(created.workspace.id, seal.allocation.workspace);
    assert_eq!(created.workspace.created_at.millis(), 1234);
    assert_eq!(created.profile.name, "Owner");
    assert_eq!(events.0.load(Ordering::SeqCst), 2);
    let generation = *changes.borrow();
    {
        let mut store = state.store.lock().unwrap();
        store
            .rename_workspace(
                created.workspace.id,
                "Later workspace",
                Timestamp::from_millis(2000),
            )
            .unwrap();
        store
            .rename_profile(created.profile.id, "Later Profile")
            .unwrap();
    }
    let (status, replay) = response(
        app.clone(),
        request(
            "POST",
            "/v1/issued-profile-workspaces",
            body.clone(),
            Scope::ManageWorkspaces,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    let replay: koru_store_wire::CreatedProfile = serde_json::from_value(replay).unwrap();
    assert_eq!(replay.workspace.id, created.workspace.id);
    assert_eq!(replay.workspace.name, "Later workspace");
    assert_eq!(replay.profile.name, "Later Profile");
    assert_eq!(events.0.load(Ordering::SeqCst), 2);
    assert_eq!(*changes.borrow(), generation);
    assert_eq!(issuer.last.lock().unwrap().as_ref(), Some(&seal));
    for (path, value) in [
        ("/id", serde_json::to_value(ProfileId::new()).unwrap()),
        ("/name", "Another owner".into()),
        ("/collaboration_display_name", "Another person".into()),
        ("/locale", "fr".into()),
        ("/purpose", "Another purpose".into()),
        ("/avatar", "color:red".into()),
        ("/icon", "star".into()),
        ("/color", "red".into()),
        ("/workspace/name", "Another workspace".into()),
        ("/workspace/icon", "star".into()),
        ("/workspace/color", "red".into()),
    ] {
        let mut changed = body.clone();
        // Missing optional fields must be inserted too: None versus Some is
        // part of the normalized request pinned by the winning journal row.
        let (parent, key) = path.rsplit_once('/').unwrap();
        let object = if parent.is_empty() {
            &mut changed
        } else {
            changed.pointer_mut(parent).unwrap()
        };
        object.as_object_mut().unwrap().insert(key.into(), value);
        let (status, error) = response(
            app.clone(),
            request(
                "POST",
                "/v1/issued-profile-workspaces",
                changed,
                Scope::ManageWorkspaces,
            ),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{path}: {error}");
        assert_eq!(error["code"], "idempotency_conflict", "{path}");
    }
    assert_eq!(events.0.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn context_and_both_mode_mismatches_refuse_without_allocation_or_fallback() {
    let issuer = JournalIssuer::new();
    let required = state(Composition::required(Some(issuer.clone())));
    let app = crate::router_for_trusted_requests(required.clone());
    let (status, _) = response(
        app.clone(),
        request(
            "GET",
            "/v1/workspace-creation-context",
            serde_json::Value::Null,
            Scope::ReadDocuments,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, context) = response(
        app.clone(),
        request(
            "GET",
            "/v1/workspace-creation-context",
            serde_json::Value::Null,
            Scope::ManageWorkspaces,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let context: koru_store_wire::WorkspaceCreationContext =
        serde_json::from_value(context).unwrap();
    assert_eq!(context.mode, Mode::RequiredIssuer);
    assert_eq!(issuer.issued.load(Ordering::SeqCst), 0);
    let mut body = welcome(&issuer);
    body["creation"] = serde_json::to_value(CreationAttempt::LegacyUnsealed).unwrap();
    let (_, error) = response(
        app,
        request(
            "POST",
            "/v1/profiles/with-workspace",
            body,
            Scope::ManageWorkspaces,
        ),
    )
    .await;
    assert_eq!(error["code"], "creation_unavailable");
    let legacy = state(Composition::legacy_unsealed());
    let (_, error) = response(
        crate::router_for_trusted_requests(legacy.clone()),
        request(
            "POST",
            "/v1/profiles/with-workspace",
            welcome(&issuer),
            Scope::ManageWorkspaces,
        ),
    )
    .await;
    assert_eq!(error["code"], "creation_unavailable");
    assert_eq!(issuer.issued.load(Ordering::SeqCst), 0);
    assert!(
        required
            .store
            .lock()
            .unwrap()
            .profiles()
            .unwrap()
            .is_empty()
    );
    assert!(legacy.store.lock().unwrap().profiles().unwrap().is_empty());
    issuer.current.store(false, Ordering::SeqCst);
    let mut body = welcome(&issuer);
    body.as_object_mut().unwrap().remove("creation");
    let (_, error) = response(
        crate::router_for_trusted_requests(required),
        request(
            "POST",
            "/v1/profiles/with-workspace",
            body,
            Scope::ManageWorkspaces,
        ),
    )
    .await;
    assert_eq!(error["code"], "creation_unavailable");
}

#[tokio::test]
async fn protected_subsequent_workspace_replays_real_journal_without_duplicate_events() {
    let issuer = JournalIssuer::new();
    let state = state(Composition::required(Some(issuer.clone())));
    let owner = state
        .store
        .lock()
        .unwrap()
        .create_profile(
            "Owner",
            None,
            None,
            Locale::default(),
            Timestamp::from_millis(1),
        )
        .unwrap()
        .id;
    let events = Arc::new(Events::default());
    assert!(state.set_catalog_event_sink(events.clone()));
    let app = crate::router_for_trusted_requests(state.clone());
    let body = serde_json::json!({ "creation": issuer.attempt(), "owner": owner, "name": "Work" });
    let (status, first) = response(
        app.clone(),
        request(
            "POST",
            "/v1/issued-workspaces",
            body.clone(),
            Scope::ManageWorkspaces,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let first: Workspace = serde_json::from_value(first).unwrap();
    assert_eq!(events.0.load(Ordering::SeqCst), 1);
    let seal = issuer.last.lock().unwrap().clone().unwrap();
    assert_eq!(first.id, seal.allocation.workspace);
    state
        .store
        .lock()
        .unwrap()
        .rename_workspace(first.id, "Later", Timestamp::from_millis(2000))
        .unwrap();
    let (status, replay) = response(
        app,
        request(
            "POST",
            "/v1/issued-workspaces",
            body,
            Scope::ManageWorkspaces,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    let replay: Workspace = serde_json::from_value(replay).unwrap();
    assert_eq!(replay.id, first.id);
    assert_eq!(replay.name, "Later");
    assert_eq!(events.0.load(Ordering::SeqCst), 1);
    assert_eq!(issuer.last.lock().unwrap().as_ref(), Some(&seal));
}

#[tokio::test]
async fn held_issuer_leaves_store_available_and_profile_removal_wins_before_publication() {
    let issuer = JournalIssuer::new();
    let state = state(Composition::required(Some(issuer.clone())));
    let owner = state
        .store
        .lock()
        .unwrap()
        .create_profile(
            "Owner",
            None,
            None,
            Locale::default(),
            Timestamp::from_millis(1),
        )
        .unwrap()
        .id;
    let gate = Arc::new(Gate::default());
    *issuer.gate.lock().unwrap() = Some(gate.clone());
    let body = serde_json::json!({ "creation": issuer.attempt(), "owner": owner, "name": "New workspace" });
    let app = crate::router_for_trusted_requests(state.clone());
    let pending = tokio::spawn(response(
        app,
        request(
            "POST",
            "/v1/issued-workspaces",
            body,
            Scope::ManageWorkspaces,
        ),
    ));
    gate.entered.notified().await;
    {
        let mut store = state
            .store
            .try_lock()
            .expect("Agent wait must not hold the Store mutex");
        store
            .rename_profile(owner, "Unrelated edit succeeds")
            .unwrap();
        let preview = store.profile_deletion_preview(owner).unwrap();
        store
            .delete_profile(owner, &preview, Timestamp::from_millis(2))
            .unwrap();
    }
    gate.release.notify_one();
    let (status, _) = pending.await.unwrap();
    assert_ne!(status, StatusCode::OK);
    assert!(
        state
            .store
            .lock()
            .unwrap()
            .workspaces_including_deleted()
            .unwrap()
            .is_empty()
    );
    assert!(
        issuer.last.lock().unwrap().is_some(),
        "issuance happened, but was not publication authority"
    );
}

#[tokio::test]
async fn oversized_semantic_body_never_calls_agent_and_omitted_context_still_uses_required_issuer()
{
    let issuer = JournalIssuer::new();
    let state = state(Composition::required(Some(issuer.clone())));
    let app = crate::router_for_trusted_requests(state.clone());
    let mut body = welcome(&issuer);
    body["avatar"] = "x"
        .repeat(koru_store_core::creation::MAX_REQUEST_BYTES + 1)
        .into();
    let (_, error) = response(
        app.clone(),
        request(
            "POST",
            "/v1/profiles/with-workspace",
            body,
            Scope::ManageWorkspaces,
        ),
    )
    .await;
    assert_eq!(error["code"], "payload_too_large");
    assert_eq!(issuer.issued.load(Ordering::SeqCst), 0);
    let mut body = welcome(&issuer);
    body.as_object_mut().unwrap().remove("creation");
    let (status, created) = response(
        app,
        request(
            "POST",
            "/v1/profiles/with-workspace",
            body,
            Scope::ManageWorkspaces,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    assert_eq!(issuer.issued.load(Ordering::SeqCst), 1);
    let created: koru_store_wire::CreatedProfile = serde_json::from_value(created).unwrap();
    assert_eq!(
        created.workspace.id,
        issuer
            .last
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .allocation
            .workspace
    );
}
