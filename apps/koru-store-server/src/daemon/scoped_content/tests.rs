// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_api::AppState;
use koru_store_core::collaboration::*;
use koru_store_core::ports::UpdateOrigin;
use koru_store_core::scoped_content::*;
use koru_store_core::{Code, DocumentId, Error, Locale, WorkspaceId};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

struct Evidence {
    workspace: WorkspaceId,
    actor: Actor,
    key: koru_device::DevicePublicKey,
    current: AtomicBool,
}
impl koru_device::collaboration::TrustedBindings for Evidence {
    fn historical_key(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
    ) -> Result<koru_device::DevicePublicKey> {
        if workspace == self.workspace && actor == &self.actor {
            Ok(self.key)
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> Result<()> {
        if !self.current.load(Ordering::SeqCst) {
            return Err(Error::bare(Code::Forbidden));
        }
        self.historical_key(workspace, actor).map(|_| ())
    }
    fn check_activation(&self, basis: &ActivationBasis) -> Result<()> {
        koru_device::collaboration::TrustedBindings::check_current(
            self,
            basis.workspace,
            &basis.actor,
        )
    }
    fn with_current(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        koru_device::collaboration::TrustedBindings::check_current(self, workspace, actor)?;
        effect()
    }
}
impl Authority for Evidence {
    fn verify_history(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        message: &[u8],
        signature: &[u8],
    ) -> Result<()> {
        koru_device::collaboration::Verifier { bindings: self }
            .verify_history(workspace, actor, message, signature)
    }
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> Result<()> {
        koru_device::collaboration::TrustedBindings::check_current(self, workspace, actor)
    }
    fn check_activation(&self, basis: &ActivationBasis) -> Result<()> {
        koru_device::collaboration::TrustedBindings::check_activation(self, basis)
    }
    fn with_current(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        koru_device::collaboration::TrustedBindings::with_current(self, workspace, actor, effect)
    }
}
struct Fixture {
    state: Arc<AppState>,
    authority: Arc<Evidence>,
    context: Context,
    private: (WorkspaceId, DocumentId),
    client: StoreWorkerClient,
    worker: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.worker.abort();
    }
}
fn at() -> Timestamp {
    Timestamp::from_millis(1000)
}
fn fixture(install: bool) -> Fixture {
    let mut store = koru_store_core::service::Store::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let profile = store
        .create_profile("Owner", None, None, Locale::default(), at())
        .unwrap();
    let workspace = store
        .create_workspace(profile.id, "Shared", at())
        .unwrap()
        .id;
    let document = store
        .create_document(workspace, "Page", "page", None, None, at())
        .unwrap()
        .0;
    let private = store
        .create_workspace(profile.id, "Private", at())
        .unwrap()
        .id;
    let private_document = store
        .create_document(private, "Private page", "page", None, None, at())
        .unwrap()
        .0;
    let key = koru_device::DeviceSigningKey::from_secret_bytes([7; 32]);
    let actor = Actor {
        profile: profile.id,
        device: [2; 16],
        binding: BindingEvidenceId([3; 32]),
    };
    let authority = Arc::new(Evidence {
        workspace,
        actor: actor.clone(),
        key: key.public_key(),
        current: AtomicBool::new(true),
    });
    let basis = ActivationBasis {
        workspace,
        actor: actor.clone(),
        authority_id: [4; 32],
    };
    let body = store
        .prepare_shared_activation(basis, [5; 16], DocumentId::new(), authority.as_ref(), at())
        .unwrap();
    let genesis = koru_device::collaboration::sign_genesis(body, &key, authority.as_ref()).unwrap();
    store
        .activate_shared_workspace(&genesis, authority.as_ref(), at())
        .unwrap();
    let target = Target {
        workspace,
        resource: document,
        genesis: genesis.id().unwrap(),
    };
    let context = Context {
        target,
        actor,
        generation: Generation::Initial,
        ceiling: Ceiling::Write,
        carrier: Carrier::Store {},
        fence: AccessFence::default(),
    };
    let state = Arc::new(AppState::new(
        store,
        "<memory>".into(),
        "test".into(),
        at().millis(),
    ));
    if install {
        assert!(state.set_collaboration_authority(authority.clone()));
    }
    let (requests, receiver) = tokio::sync::mpsc::channel(16);
    let client = StoreWorkerClient { requests };
    let worker = tokio::spawn(crate::daemon::dispatch::serve(receiver, state.clone()));
    Fixture {
        state,
        authority,
        context,
        private: (private, private_document),
        client,
        worker,
    }
}
fn batch() -> ContentBatch {
    let source = loro::LoroDoc::new();
    source.get_text("text").insert(0, "scoped content").unwrap();
    source.commit();
    ContentBatch {
        frames: vec![source.export(loro::ExportMode::all_updates()).unwrap()],
        reported_author: None,
    }
}

#[tokio::test]
async fn worker_resolves_host_authority_and_publishes_only_inside_scoped_callback() {
    let f = fixture(true);
    f.client
        .commit_shared_content(f.context.target, f.context.clone(), batch(), at())
        .await
        .unwrap()
        .unwrap();
    let seen = Arc::new(AtomicBool::new(false));
    let callback_seen = seen.clone();
    f.client
        .publish_shared_content(f.context.target, f.context.clone(), move |snapshot| {
            let doc = loro::LoroDoc::new();
            doc.import(&snapshot.bytes).unwrap();
            assert_eq!(doc.get_text("text").to_string(), "scoped content");
            callback_seen.store(true, Ordering::SeqCst);
            Ok(())
        })
        .await
        .unwrap()
        .unwrap();
    assert!(seen.load(Ordering::SeqCst));
    f.authority.current.store(false, Ordering::SeqCst);
    assert_eq!(
        f.client
            .publish_shared_content(f.context.target, f.context.clone(), |_| panic!(
                "revoked publication"
            ))
            .await
            .unwrap()
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
    assert_eq!(
        f.client
            .commit_shared_content(f.context.target, f.context.clone(), batch(), at())
            .await
            .unwrap()
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
    let unconfigured = fixture(false);
    assert_eq!(
        unconfigured
            .client
            .commit_shared_content(
                unconfigured.context.target,
                unconfigured.context.clone(),
                batch(),
                at()
            )
            .await
            .unwrap()
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
}

#[tokio::test]
async fn queued_context_is_rechecked_after_adapter_invalidation() {
    let f = fixture(true);
    // Queue the real typed command without polling dispatch, then invalidate.
    let (reply, response) = tokio::sync::oneshot::channel();
    f.client
        .requests
        .try_send(WorkerCommand::CommitSharedContent {
            target: f.context.target,
            context: f.context.clone(),
            batch: batch(),
            at: at(),
            reply,
        })
        .unwrap();
    f.context.fence.invalidate().unwrap();
    assert_eq!(response.await.unwrap().unwrap_err().code(), Code::Forbidden);
}

#[tokio::test]
async fn legacy_http_ws_and_semantic_worker_paths_refuse_shared_and_keep_private_working() {
    use loro_protocol::{CrdtType, ProtocolMessage};
    use tower::ServiceExt;
    let f = fixture(true);
    let caller = koru_store_api::auth::Caller {
        scopes: koru_store_core::model::Scope::ALL.to_vec(),
        label: "fixture".into(),
    };
    {
        let mut store = f.state.store.lock().unwrap();
        for (workspace, document) in [
            (f.context.target.workspace, f.context.target.resource),
            f.private,
        ] {
            let outcome = koru_store_api::protocol::handle(
                &mut store,
                &caller,
                ProtocolMessage::JoinRequest {
                    crdt: CrdtType::Loro,
                    room_id: format!("document:{document}"),
                    auth: vec![],
                    version: vec![],
                },
                at(),
            );
            if workspace == f.context.target.workspace {
                assert!(outcome.joined.is_none());
                assert!(outcome.broadcast.is_none());
                assert!(matches!(
                    outcome.reply,
                    Some(ProtocolMessage::JoinError { .. })
                ));
            } else {
                assert!(outcome.joined.is_some());
            }
        }
    }
    let router = koru_store_api::router_for_trusted_requests(f.state.clone());
    for (workspace, document) in [
        (f.context.target.workspace, f.context.target.resource),
        f.private,
    ] {
        let mut request = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/v1/workspaces/{workspace}/snapshot/{document}"))
            .body(axum::body::Body::empty())
            .unwrap();
        request.extensions_mut().insert(caller.clone());
        let response = router.clone().oneshot(request).await.unwrap();
        if workspace == f.context.target.workspace {
            assert!(!response.status().is_success());
            assert_ne!(response.status(), axum::http::StatusCode::NOT_FOUND);
        } else {
            assert!(
                response.status().is_success(),
                "private snapshot status {}",
                response.status()
            );
        }
    }
    for (workspace, document) in [
        (f.context.target.workspace, f.context.target.resource),
        f.private,
    ] {
        let (reply, response) = std::sync::mpsc::sync_channel(1);
        f.client
            .requests
            .try_send(WorkerCommand::ApplyDocumentUpdate {
                workspace,
                document,
                update: batch().frames.remove(0),
                at: at(),
                reply,
            })
            .unwrap();
        let result = tokio::task::spawn_blocking(move || response.recv().unwrap())
            .await
            .unwrap();
        if workspace == f.context.target.workspace {
            assert_eq!(result.unwrap_err().code(), Code::ReadOnly);
        } else {
            result.unwrap();
        }
    }
    let mut store = f.state.store.lock().unwrap();
    assert_eq!(
        store
            .apply_update(
                f.context.target.workspace,
                f.context.target.resource,
                batch().frames.remove(0),
                at(),
                UpdateOrigin::Cloud {
                    logical_replica_id: [9; 16]
                }
            )
            .unwrap_err()
            .code(),
        Code::ReadOnly
    );
}

#[tokio::test]
async fn legacy_blob_history_and_export_endpoints_refuse_shared_with_private_controls() {
    use tower::ServiceExt;
    let f = fixture(true);
    let router = koru_store_api::router_for_trusted_requests(f.state.clone());
    let caller = koru_store_api::auth::Caller {
        scopes: koru_store_core::model::Scope::ALL.to_vec(),
        label: "fixture".into(),
    };
    for (workspace, document) in [
        (f.context.target.workspace, f.context.target.resource),
        f.private,
    ] {
        for (method, uri) in [
            ("GET", format!("/v1/workspaces/{workspace}/blobs")),
            (
                "GET",
                format!("/v1/workspaces/{workspace}/documents/{document}/history"),
            ),
            ("POST", format!("/v1/workspaces/{workspace}/export")),
        ] {
            let mut request = axum::http::Request::builder()
                .method(method)
                .uri(&uri)
                .body(axum::body::Body::empty())
                .unwrap();
            request.extensions_mut().insert(caller.clone());
            let response = router.clone().oneshot(request).await.unwrap();
            if workspace == f.context.target.workspace {
                assert!(!response.status().is_success(), "{uri}");
                let bytes = axum::body::to_bytes(response.into_body(), 4096)
                    .await
                    .unwrap();
                let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                // Closed features answer their own typed refusal (W4), not
                // the generic `read_only` they shared before.
                assert_eq!(
                    body["code"],
                    Code::SharedWorkspaceUnsupported.as_str(),
                    "{uri}: {body}"
                );
            } else {
                assert!(
                    response.status().is_success(),
                    "{uri}: {}",
                    response.status()
                );
            }
        }
    }
}
