// SPDX-License-Identifier: MPL-2.0

//! Real journal, bridge pumps, private host composition, HTTP handlers and SQL.
//! No listener, Store process, filesystem root or telemetry worker is opened.
use super::super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Request as HttpRequest, StatusCode},
};
use koru_account_runtime::identity::SqliteTrustRepository;
use koru_device::{
    DeviceDescriptorV1, DeviceId, DeviceSigningKey, ReplicationEndpointSecret, TrustRepository,
};
use koru_network_bridge::wire::{
    Side,
    creation::{Issuer, IssuerHandle},
};
use koru_store_api::{AppState, auth::Caller};
use koru_store_core::{
    Locale, ProfileId, Timestamp, WorkspaceId,
    creation::{Retry, Seal},
    model::{Scope, Workspace},
    ports::Catalog,
    root_catalog::{CatalogUnitRef, WorkspaceCatalogUnit},
};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use koru_store_wire::CreationAttempt;
use serde_json::{Value, json};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tower::ServiceExt;

mod mcp;

async fn within<T>(future: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(10), future)
        .await
        .expect("joint creation watchdog")
}
struct Pause {
    entered: tokio::sync::oneshot::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
}
struct Release(std::sync::mpsc::Sender<()>);
impl Drop for Release {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}
struct Journal {
    repository: Mutex<SqliteTrustRepository>,
    key: DeviceSigningKey,
    device: DeviceId,
    pause: Mutex<Option<Pause>>,
    last: Mutex<Option<Seal>>,
}
impl Journal {
    fn new() -> Arc<Self> {
        let key = DeviceSigningKey::from_secret_bytes([61; 32]);
        let endpoint = ReplicationEndpointSecret::from_secret_bytes([62; 32]);
        let device = DeviceId::new();
        let mut repository = SqliteTrustRepository::in_memory().unwrap();
        repository
            .initialize(&DeviceDescriptorV1::new(
                device,
                "Joint fixture".into(),
                &key,
                endpoint.endpoint_id(),
                1,
            ))
            .unwrap();
        Arc::new(Self {
            repository: Mutex::new(repository),
            key,
            device,
            pause: Mutex::new(None),
            last: Mutex::new(None),
        })
    }
}
impl Issuer for Journal {
    fn context(&self) -> Result<DeviceIdentity> {
        self.repository
            .lock()
            .unwrap()
            .creation_issuer()
            .map_err(|_| Error::bare(Code::CreationUnavailable))
    }
    fn issue(&self, request: &Request) -> Result<Seal> {
        if let Some(pause) = self.pause.lock().unwrap().take() {
            let _ = pause.entered.send(());
            let _ = pause.release.recv();
        }
        let seal = self
            .repository
            .lock()
            .unwrap()
            .issue_workspace_creation(request, &self.key, 1234)
            .map_err(|error| {
                Error::bare(match error.code {
                    "creation_conflict" => Code::IdempotencyConflict,
                    "creation_too_large" => Code::PayloadTooLarge,
                    _ => Code::CreationUnavailable,
                })
            })?;
        *self.last.lock().unwrap() = Some(seal.clone());
        Ok(seal)
    }
}
fn links(issuer: &Arc<IssuerHandle>) -> (Link, Link) {
    let (a, b) = tokio::io::duplex(1024);
    (
        Link::attach_with_creation(a, Side::Agent, None, Some(issuer.clone())).unwrap(),
        Link::attach(b, Side::Gateway, None).unwrap(),
    )
}
#[derive(Default)]
struct Events(AtomicUsize);
impl koru_store_api::CatalogEventSink for Events {
    fn publish(&self, _: koru_events::Draft) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}
fn state(composition: koru_store_api::creation::Composition) -> (Arc<AppState>, SqliteCatalog) {
    let name = koru_sqlite::MemoryName::fresh("bridge-joint");
    let catalog = SqliteCatalog::in_named_memory(&name).unwrap();
    let store = koru_store_core::service::Store::open(catalog, SqliteBackend::in_memory()).unwrap();
    (
        Arc::new(
            AppState::new(store, "<memory>".into(), "joint".into(), 100).with_creation(composition),
        ),
        SqliteCatalog::in_named_memory(&name).unwrap(),
    )
}
fn seal(catalog: &SqliteCatalog, workspace: WorkspaceId) -> Seal {
    let unit = CatalogUnitRef::Workspace { workspace };
    let row = catalog
        .root_catalog_unit(catalog.local_user_scope().unwrap(), unit)
        .unwrap()
        .unwrap();
    WorkspaceCatalogUnit::from_snapshot(&row.snapshot, workspace, 999)
        .unwrap()
        .creation_seal()
        .unwrap()
        .unwrap()
}
async fn response(
    state: &Arc<AppState>,
    method: &str,
    path: &str,
    body: Value,
) -> (StatusCode, Value) {
    let mut request = HttpRequest::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    request.extensions_mut().insert(Caller {
        scopes: vec![Scope::ManageWorkspaces],
        label: "joint".into(),
    });
    within(async {
        let reply = koru_store_api::router_for_trusted_requests(state.clone())
            .oneshot(request)
            .await
            .unwrap();
        let status = reply.status();
        let bytes = to_bytes(reply.into_body(), 1024 * 1024).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    })
    .await
}
async fn attempt(state: &Arc<AppState>) -> CreationAttempt {
    let (status, context) =
        response(state, "GET", "/v1/workspace-creation-context", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{context}");
    let context: koru_store_wire::WorkspaceCreationContext =
        serde_json::from_value(context).unwrap();
    assert_eq!(
        context.mode,
        koru_store_core::creation::Mode::RequiredIssuer
    );
    CreationAttempt::RequiredIssuer {
        retry: Retry::fresh(context.issuer.unwrap()),
    }
}
fn owner(state: &AppState) -> ProfileId {
    state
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
        .id
}

#[tokio::test]
async fn welcome_real_bridge_replays_after_rename_without_duplicate_publication() {
    let journal = Journal::new();
    let issuer = Arc::new(IssuerHandle::new(journal.clone()));
    let (_agent, gateway) = links(&issuer);
    let (state, catalog) = state(composition(true, Some(gateway)));
    let events = Arc::new(Events::default());
    assert!(state.set_catalog_event_sink(events.clone()));
    let body = json!({"creation":attempt(&state).await,"id":ProfileId::new(),"name":" Owner ","collaboration_display_name":" Person ","purpose":" Notes ","avatar":"color:blue","workspace":{"name":" First ","icon":"house","color":"blue"}});
    let (status, created) = response(
        &state,
        "POST",
        "/v1/issued-profile-workspaces",
        body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let created: koru_store_wire::CreatedProfile = serde_json::from_value(created).unwrap();
    let original = seal(&catalog, created.workspace.id);
    assert_eq!(Some(&original), journal.last.lock().unwrap().as_ref());
    assert_eq!(events.0.load(Ordering::SeqCst), 2);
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
    let (status, replay) = response(&state, "POST", "/v1/issued-profile-workspaces", body).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    let replay: koru_store_wire::CreatedProfile = serde_json::from_value(replay).unwrap();
    assert_eq!(replay.workspace.id, created.workspace.id);
    assert_eq!(replay.workspace.name, "Later workspace");
    assert_eq!(replay.profile.name, "Later Profile");
    assert_eq!(seal(&catalog, created.workspace.id), original);
    assert_eq!(events.0.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn ordinary_real_bridge_replays_and_mcp_seed_and_edit_preserve_seal() {
    let journal = Journal::new();
    let issuer = Arc::new(IssuerHandle::new(journal.clone()));
    let (_agent, gateway) = links(&issuer);
    let (state, catalog) = state(composition(true, Some(gateway)));
    let profile = owner(&state);
    let events = Arc::new(Events::default());
    assert!(state.set_catalog_event_sink(events.clone()));
    let body = json!({"creation":attempt(&state).await,"owner":profile,"name":"Work"});
    let (status, created) = response(&state, "POST", "/v1/issued-workspaces", body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let created: Workspace = serde_json::from_value(created).unwrap();
    let original = seal(&catalog, created.id);
    mcp::seed_and_edit(&state, created.id).await;
    assert_eq!(seal(&catalog, created.id), original);
    state
        .store
        .lock()
        .unwrap()
        .rename_workspace(created.id, "Later", Timestamp::from_millis(2000))
        .unwrap();
    let (status, replay) = response(&state, "POST", "/v1/issued-workspaces", body).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    let replay: Workspace = serde_json::from_value(replay).unwrap();
    assert_eq!(replay.id, created.id);
    assert_eq!(replay.name, "Later");
    assert_eq!(replay.created_at, created.created_at);
    assert_eq!(events.0.load(Ordering::SeqCst), 1);
    assert_eq!(seal(&catalog, created.id), original);
}

#[tokio::test]
async fn held_real_journal_issuance_leaves_unrelated_store_work_available() {
    let journal = Journal::new();
    let issuer = Arc::new(IssuerHandle::new(journal.clone()));
    let (_agent, gateway) = links(&issuer);
    let (state, _) = state(composition(true, Some(gateway)));
    let profile = owner(&state);
    let body = json!({"creation":attempt(&state).await,"owner":profile,"name":"Held"});
    let (entered, waiting) = tokio::sync::oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    let release = Release(release);
    *journal.pause.lock().unwrap() = Some(Pause {
        entered,
        release: blocked,
    });
    let pending_state = state.clone();
    let pending = tokio::spawn(async move {
        response(&pending_state, "POST", "/v1/issued-workspaces", body).await
    });
    within(waiting).await.unwrap();
    {
        let mut store = state
            .store
            .try_lock()
            .expect("issuance must not hold Store mutex");
        store.rename_profile(profile, "Unrelated edit").unwrap();
        assert_eq!(store.profiles().unwrap()[0].name, "Unrelated edit");
        assert!(store.workspaces().unwrap().is_empty());
    }
    drop(release);
    assert_eq!(within(pending).await.unwrap().0, StatusCode::OK);
}

struct CloseBeforeCurrent {
    inner: Arc<dyn PublicationAuthority>,
    link: Link,
    reached: Arc<AtomicBool>,
}
impl PublicationAuthority for CloseBeforeCurrent {
    fn with_current(
        &self,
        allocation: &Allocation,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.reached.store(true, Ordering::SeqCst);
        self.link.close();
        self.inner.with_current(allocation, effect)
    }
}
struct RetiringIssuer {
    inner: BridgeIssuer,
    reached: Arc<AtomicBool>,
}
impl CreationIssuer for RetiringIssuer {
    fn context(&self) -> IssuerFuture<'_, DeviceIdentity> {
        self.inner.context()
    }
    fn issue(&self, request: Request) -> IssuerFuture<'_, Issued> {
        Box::pin(async move {
            let mut issued = self.inner.issue(request).await?;
            issued.publication = Arc::new(CloseBeforeCurrent {
                inner: issued.publication,
                link: self.inner.0.clone(),
                reached: self.reached.clone(),
            });
            Ok(issued)
        })
    }
}
#[tokio::test]
async fn actual_link_retirement_after_preparation_refuses_then_fresh_link_finishes_exact_retry() {
    let journal = Journal::new();
    let issuer = Arc::new(IssuerHandle::new(journal.clone()));
    let (agent, gateway) = links(&issuer);
    let reached = Arc::new(AtomicBool::new(false));
    let decorated = RetiringIssuer {
        inner: BridgeIssuer(gateway),
        reached: reached.clone(),
    };
    let (state, catalog) = state(koru_store_api::creation::Composition::required(Some(
        Arc::new(decorated),
    )));
    let profile = owner(&state);
    let events = Arc::new(Events::default());
    assert!(state.set_catalog_event_sink(events.clone()));
    let body = json!({"creation":attempt(&state).await,"owner":profile,"name":"Retained"});
    let (_, error) = response(&state, "POST", "/v1/issued-workspaces", body.clone()).await;
    assert_eq!(error["code"], "creation_unavailable");
    assert!(
        reached.load(Ordering::SeqCst),
        "the real Store must reach its post-preparation fence"
    );
    let original = journal.last.lock().unwrap().clone().unwrap();
    assert!(state.store.lock().unwrap().workspaces().unwrap().is_empty());
    assert_eq!(events.0.load(Ordering::SeqCst), 0);
    agent.close();
    let (_replacement, gateway) = links(&issuer);
    let state = Arc::new(
        Arc::try_unwrap(state)
            .ok()
            .expect("HTTP request owns no retained state")
            .with_creation(composition(true, Some(gateway))),
    );
    let (status, created) = response(&state, "POST", "/v1/issued-workspaces", body).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let created: Workspace = serde_json::from_value(created).unwrap();
    assert_eq!(created.id, original.allocation.workspace);
    assert_eq!(
        created.created_at.millis(),
        original.allocation.created_at_ms
    );
    assert_eq!(
        state.store.lock().unwrap().manifest_id(created.id).unwrap(),
        original.allocation.manifest
    );
    assert_eq!(seal(&catalog, created.id), original);
    assert_eq!(events.0.load(Ordering::SeqCst), 1);
}

/// The Store's local collaboration fence over the real bridge and the real
/// trust journal (collaboration local-authority brief, Slice A test 5): the
/// identity it installs for a session naming this device is exactly the
/// journal's `creation_issuer()`; with the production verdict, signatures by
/// the journal's own key verify, and the actor is current, only once the
/// journal's identity is published as the Profile's origin (collaboration
/// W1); and once the `Link` is closed the next session gets no identity at
/// all.
#[tokio::test]
async fn local_fence_installs_the_bridge_issuer_and_none_after_the_link_closes() {
    use koru_device::collaboration::{TrustedBindings, Verified};
    use koru_store_core::collaboration::{Actor, Authority, BindingEvidenceId};
    use koru_store_core::profile_units::binding::BindingReference;
    use koru_store_server::local_authority::{LocalAuthority, Published};
    use koru_sync_control::{
        AuthorizationSnapshot, ControlSessionId, LocalBinding, LocalBindingsSnapshot,
    };
    let journal = Journal::new();
    let issuer = Arc::new(IssuerHandle::new(journal.clone()));
    let (_agent, gateway) = links(&issuer);
    let creation = composition(true, Some(gateway.clone()));
    let local = Arc::new(LocalAuthority::new(Arc::new(Published)));
    let snapshot = |session| AuthorizationSnapshot {
        evidence_fingerprint: [1; 32],
        session_id: session,
        sequence: 1,
        local_device: journal.device,
        peers: vec![],
        local_build: None,
    };
    let first = ControlSessionId::new();
    local.begin(first);
    local.authorized(&snapshot(first));
    within(local.refresh_identity(&creation)).await;
    let expected = journal
        .repository
        .lock()
        .unwrap()
        .creation_issuer()
        .unwrap();
    assert_eq!(local.identity(), Some(expected));

    let profile = ProfileId::new();
    let origin = BindingReference::device_chain(profile, expected, expected, vec![]).unwrap();
    let actor = Actor {
        profile,
        device: *journal.device.as_uuid().as_bytes(),
        binding: origin.id().unwrap(),
    };
    let workspace = WorkspaceId::new();
    let message = b"signed by this device's own key".to_vec();
    let signature = journal.key.sign_message(&message).as_bytes().to_vec();
    let authority = Verified(local.clone());
    // An installed identity is not a bound actor: nothing is published.
    assert!(
        authority
            .verify_history(workspace, &actor, &message, &signature)
            .is_err()
    );
    assert!(local.check_current(workspace, &actor).is_err());
    local.bindings_replaced(&LocalBindingsSnapshot {
        session_id: first,
        sequence: 2,
        local_device: journal.device,
        bindings: vec![LocalBinding {
            profile,
            reference: origin.encode().unwrap(),
        }],
    });
    authority
        .verify_history(workspace, &actor, &message, &signature)
        .unwrap();
    local.check_current(workspace, &actor).unwrap();
    let other = Actor {
        binding: BindingEvidenceId([3; 32]),
        ..actor.clone()
    };
    assert!(local.check_current(workspace, &other).is_err());

    gateway.close();
    local.end(first);
    assert!(local.identity().is_none());
    let second = ControlSessionId::new();
    local.begin(second);
    local.authorized(&snapshot(second));
    within(local.refresh_identity(&creation)).await;
    assert!(local.identity().is_none());
    assert!(
        authority
            .verify_history(workspace, &actor, &message, &signature)
            .is_err()
    );
}
