// SPDX-License-Identifier: MPL-2.0

//! **The app's workspace client against a shared workspace**, end to end: a
//! real Store on temporary SQLite behind the real HTTP routes and sync rooms,
//! served in-process with the gateway's rendezvous emulated the way the
//! standalone daemon does it, and `koru_workspace::Workspace` opening it
//! exactly as a window does. The local-member seam is installed under a test
//! authority, as the Store's own shared-local suites install it; production
//! composition is untouched.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use koru_api_client::{MemberRole, SharedStanding};
use koru_core::node::Node;
use koru_core::schema::{Parent, WorkspaceDoc};
use koru_store_api::AppState;
use koru_store_core::collaboration::*;
use koru_store_core::manifest::Manifest;
use koru_store_core::model::{Scope, Timestamp};
use koru_store_core::shared_local::{LocalMember, Refused};
use koru_store_core::{Code, DocumentId, Error, Locale, ProfileId, Result, WorkspaceId};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use koru_workspace::Workspace;
use koru_workspace::shared::{SharedState, adopt};
use tower::ServiceExt;

mod pending_memory;

fn at() -> Timestamp {
    Timestamp::from_millis(1_770_000_000_000)
}

/// The same deterministic device key as the Store's shared-local fixture.
/// Format 3 verifies facts directly against their pinned reference key.
fn test_key() -> koru_device::DeviceSigningKey {
    koru_device::DeviceSigningKey::from_secret_bytes([5; 32])
}

fn signature(message: &[u8]) -> Vec<u8> {
    test_key().sign_message(message).as_bytes().to_vec()
}

fn reference(
    profile: ProfileId,
    device: [u8; 16],
) -> koru_store_core::profile_units::binding::BindingReference {
    let identity = koru_store_core::profile_units::binding::DeviceIdentity {
        device,
        public_key: *test_key().public_key().as_bytes(),
        endpoint: [device[0]; 32],
    };
    koru_store_core::profile_units::binding::BindingReference::device_chain(
        profile,
        identity,
        identity,
        vec![],
    )
    .unwrap()
}

fn bound(profile: ProfileId, device: [u8; 16]) -> Actor {
    Actor {
        profile,
        device,
        binding: reference(profile, device).id().unwrap(),
    }
}

#[derive(Default)]
struct Keys(Mutex<Vec<Actor>>);

impl Authority for Keys {
    fn verify_history(&self, _: WorkspaceId, _: &Actor, message: &[u8], sig: &[u8]) -> Result<()> {
        if signature(message) == sig {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn check_current(&self, _: WorkspaceId, actor: &Actor) -> Result<()> {
        if self.0.lock().unwrap().contains(actor) {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn check_activation(&self, basis: &ActivationBasis) -> Result<()> {
        self.check_current(basis.workspace, &basis.actor)
    }
    fn with_current(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.check_current(workspace, actor)?;
        effect()
    }
}

struct NoReferences;
impl koru_store_core::shared_blobs::ReferenceExtractor for NoReferences {
    fn extract(&self, _: &str, _: loro::LoroDoc) -> Result<Vec<String>> {
        Ok(vec![])
    }
}

/// Who acts for local clients: the placement Profile's actor, unless a test
/// chose another member to act as.
#[derive(Default)]
struct Members(Mutex<HashMap<ProfileId, Actor>>, Mutex<Option<ProfileId>>);

impl LocalMember for Members {
    fn acting(&self, _: WorkspaceId, placement: ProfileId) -> Result<Actor> {
        let acting = self.1.lock().unwrap().unwrap_or(placement);
        self.0
            .lock()
            .unwrap()
            .get(&acting)
            .cloned()
            .ok_or_else(|| Error::bare(Code::Forbidden))
    }
}

/// The Store's routes and rooms on a loopback port, and a gateway rendezvous
/// at `root` that greets a client with that port and a fresh session — what
/// `koru_api_client::Client::open_at` and every `Workspace` session dial.
type ManifestResponsePause = (
    tokio::sync::oneshot::Sender<()>,
    tokio::sync::oneshot::Receiver<()>,
);

pub(crate) struct Server {
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
    manifest_response_pause: Arc<Mutex<Option<ManifestResponsePause>>>,
    #[cfg(feature = "test-support")]
    block_manifest: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(feature = "test-support")]
    manifest_blocked: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(feature = "test-support")]
    observed: Arc<Mutex<RequestLog>>,
    #[cfg(feature = "test-support")]
    refuse_seed: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(feature = "test-support")]
    lose_seed_reply: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(feature = "test-support")]
    seed_committed: Arc<std::sync::atomic::AtomicBool>,
}

#[derive(Default)]
struct RequestLog {
    paths: Vec<String>,
    blob_results: Vec<(String, DocumentId, u64, usize, u16)>,
    branches: BTreeSet<koru_store_core::local_pending::LocalPendingBranchId>,
    seeds: Vec<Vec<u8>>,
}

impl Server {
    pub(crate) fn start(state: Arc<AppState>, root: &Path) -> Self {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let block_manifest = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let manifest_gate = block_manifest.clone();
        let manifest_blocked = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let entered_manifest_gate = manifest_blocked.clone();
        let manifest_response_pause = Arc::new(Mutex::new(None::<ManifestResponsePause>));
        let pause_manifest_response = manifest_response_pause.clone();
        let observed = Arc::new(Mutex::new(RequestLog::default()));
        let request_log = observed.clone();
        let refuse_seed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seed_refusal = refuse_seed.clone();
        let lose_seed_reply = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seed_reply_gate = lose_seed_reply.clone();
        let seed_committed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let committed = seed_committed.clone();
        let root = root.to_path_buf();
        let thread = std::thread::Builder::new()
            .name("shared-client-test-store".into())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .unwrap();
                runtime.block_on(async move {
                    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                        .await
                        .unwrap();
                    let port = listener.local_addr().unwrap().port();
                    let segment = koru_channel::segment().to_owned();
                    let rendezvous =
                        koru_api_discovery::server::Rendezvous::bind_at(&segment, &root).unwrap();
                    let greeting = state.clone();
                    let policy = Arc::new(move |hello: &koru_api_discovery::ClientHello| {
                        if let Some(refusal) = koru_api_discovery::admission_refusal(
                            hello,
                            &segment,
                            koru_api_wire::API_VERSION,
                        ) {
                            return refusal;
                        }
                        let (token, expires) =
                            greeting.mint_session(&hello.product, Scope::ALL.to_vec());
                        koru_api_discovery::GatewayResponse::Welcome(Box::new(
                            koru_api_discovery::GatewayHello {
                                instance_id: "shared-client-test".into(),
                                supervisor_launch_id: None,
                                gateway_version: "test".into(),
                                segment: segment.clone(),
                                api_version: koru_api_wire::API_VERSION,
                                api_endpoint: format!("http://127.0.0.1:{port}"),
                                capabilities: vec!["store".into(), "ai-disabled".into()],
                                session: koru_api_discovery::SessionCredential::new(token, expires),
                            },
                        ))
                    });
                    let gateway = tokio::spawn(rendezvous.serve(policy));
                    ready_tx.send(()).unwrap();
                    // Rewrite before the inner real Store router selects its
                    // route; a layer on that router would run after routing.
                    let router = axum::Router::new()
                        .fallback_service(koru_store_api::router(state))
                        .layer(axum::middleware::from_fn(
                            move |mut request: axum::extract::Request,
                                  next: axum::middleware::Next| {
                                let gate = manifest_gate.clone();
                                let entered = entered_manifest_gate.clone();
                                let log = request_log.clone();
                                let refuse = seed_refusal.clone();
                                let lose_reply = seed_reply_gate.clone();
                                let committed = committed.clone();
                                let pause_manifest_response = pause_manifest_response.clone();
                                async move {
                                    log.lock()
                                        .unwrap()
                                        .paths
                                        .push(request.uri().path().to_owned());
                                    let blob_range = if request.uri().path().contains("/blobs/")
                                        && let Ok(axum::extract::Query(query)) =
                                            axum::extract::Query::<koru_store_wire::scoped_blobs::ScopedBlobQuery>::try_from_uri(request.uri())
                                        && query.mode == Some(koru_store_wire::scoped_blobs::ScopedBlobMode::Range)
                                        && let (Some(resource), Some(offset), Some(length)) =
                                            (query.resource, query.offset, query.length)
                                    {
                                        let range = (request.uri().path().to_owned(), resource, offset, length);
                                        Some(range)
                                    } else { None };
                                    let seed = request
                                        .uri()
                                        .path()
                                        .starts_with("/v2/internal/workspaces/")
                                        && request.uri().path().ends_with("/documents/seeded");
                                    let probe =
                                        request.uri().path().ends_with("/local-pending/probe");
                                    if probe || seed {
                                        let (parts, body) = request.into_parts();
                                        let bytes = axum::body::to_bytes(body, 64 * 1024 * 1024)
                                            .await
                                            .unwrap();
                                        if probe {
                                            let probe: koru_api_client::LocalPendingProbeRequest =
                                                serde_json::from_slice(&bytes).unwrap();
                                            log.lock().unwrap().branches.extend(
                                                probe
                                                    .branches
                                                    .into_iter()
                                                    .map(|branch| branch.branch_id),
                                            );
                                        } else {
                                            log.lock().unwrap().seeds.push(bytes.to_vec());
                                        }
                                        request = axum::extract::Request::from_parts(
                                            parts,
                                            axum::body::Body::from(bytes),
                                        );
                                    }
                                    if seed && refuse.load(std::sync::atomic::Ordering::SeqCst) {
                                        return axum::response::IntoResponse::into_response(
                                            axum::http::StatusCode::SERVICE_UNAVAILABLE,
                                        );
                                    }
                                    // The fixture emulates gateway rendezvous over
                                    // the real Store router. Negotiate its actual
                                    // Q48 handlers without advertising production
                                    // readiness before the combined proof passes.
                                    let status_alias = request.uri().path() == "/v1/store/status";
                                    if status_alias {
                                        *request.uri_mut() = "/v1/status".parse().unwrap();
                                    }
                                    if gate.load(std::sync::atomic::Ordering::SeqCst)
                                        && (request.uri().path().ends_with("/manifest")
                                            || request
                                                .uri()
                                                .path()
                                                .ends_with("/local-pending/probe"))
                                    {
                                        entered.store(true, std::sync::atomic::Ordering::SeqCst);
                                        while gate.load(std::sync::atomic::Ordering::SeqCst) {
                                            tokio::time::sleep(Duration::from_millis(10)).await;
                                        }
                                        return axum::response::IntoResponse::into_response(
                                            axum::http::StatusCode::SERVICE_UNAVAILABLE,
                                        );
                                    }
                                    let manifest = request.uri().path().ends_with("/manifest");
                                    let response = next.run(request).await;
                                    if manifest && response.status().is_success() {
                                        let pause = pause_manifest_response.lock().unwrap().take();
                                        if let Some((reached, proceed)) = pause {
                                            let _ = reached.send(());
                                            let _ = tokio::time::timeout(Duration::from_secs(10), proceed).await;
                                        }
                                    }
                                    if let Some((path, resource, offset, length)) = blob_range {
                                        log.lock().unwrap().blob_results.push((path, resource, offset, length, response.status().as_u16()));
                                    }
                                    if seed
                                        && response.status().is_success()
                                        && lose_reply.load(std::sync::atomic::Ordering::SeqCst)
                                    {
                                        committed.store(true, std::sync::atomic::Ordering::SeqCst);
                                        // The real handler has committed. Keep its reply out
                                        // of the client until the original Workspace drops.
                                        while lose_reply.load(std::sync::atomic::Ordering::SeqCst) {
                                            tokio::time::sleep(Duration::from_millis(5)).await;
                                        }
                                        return axum::response::IntoResponse::into_response(
                                            axum::http::StatusCode::SERVICE_UNAVAILABLE,
                                        );
                                    }
                                    if status_alias && response.status().is_success() {
                                        let bytes =
                                            axum::body::to_bytes(response.into_body(), 1024 * 1024)
                                                .await
                                                .unwrap();
                                        let mut status: koru_store_wire::Status =
                                            serde_json::from_slice(&bytes).unwrap();
                                        status.capabilities.push(
                                            koru_store_core::local_pending::CAPABILITY.into(),
                                        );
                                        return axum::response::IntoResponse::into_response(
                                            axum::Json(status),
                                        );
                                    }
                                    response
                                }
                            },
                        ));
                    let served = axum::serve(listener, router);
                    tokio::select! {
                        _ = served => {}
                        _ = stopped => {}
                    }
                    gateway.abort();
                });
                runtime.shutdown_timeout(Duration::from_secs(2));
            })
            .unwrap();
        ready_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("the test Store did not start");
        Self {
            stop: Some(stop),
            thread: Some(thread),
            manifest_response_pause,
            #[cfg(feature = "test-support")]
            block_manifest,
            #[cfg(feature = "test-support")]
            manifest_blocked,
            #[cfg(feature = "test-support")]
            observed,
            #[cfg(feature = "test-support")]
            refuse_seed,
            #[cfg(feature = "test-support")]
            lose_seed_reply,
            #[cfg(feature = "test-support")]
            seed_committed,
        }
    }
    pub(crate) fn pause_after_manifest(
        &self,
    ) -> (
        tokio::sync::oneshot::Receiver<()>,
        tokio::sync::oneshot::Sender<()>,
    ) {
        let (reached, wait) = tokio::sync::oneshot::channel();
        let (resume, proceed) = tokio::sync::oneshot::channel();
        let old = self
            .manifest_response_pause
            .lock()
            .unwrap()
            .replace((reached, proceed));
        assert!(old.is_none(), "only one fixture request may be paused");
        (wait, resume)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Fixture {
    pending_memory: Arc<Mutex<pending_memory::Memory>>,
    server: Option<Server>,
    #[cfg(feature = "test-support")]
    blob_worker: Option<crate::daemon::native_blob_fixture::Worker>,
    state: Arc<AppState>,
    keys: Arc<Keys>,
    members: Arc<Members>,
    genesis: SignedGenesis,
    owner: Actor,
    profile: ProfileId,
    shared: WorkspaceId,
    private: WorkspaceId,
    other_private: WorkspaceId,
    page: DocumentId,
    private_page: DocumentId,
    _derived: crate::derived::Derived,
    // All server/worker/Store owners drop before their isolated files.
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        Self::with_attachment(None)
    }

    fn with_attachment(attachment: Option<&[u8]>) -> Self {
        Self::with_task_port(attachment, true)
    }

    fn with_task_port(attachment: Option<&[u8]>, legacy_tasks: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("root")).unwrap();
        let mut store = Self::open_store(dir.path());
        let profile = store
            .create_profile("Owner", None, None, Locale::default(), at())
            .unwrap()
            .id;
        let shared = store.create_workspace(profile, "Shared", at()).unwrap().id;
        let private = store.create_workspace(profile, "Private", at()).unwrap().id;
        let other_private = store
            .create_workspace(profile, "Other private", at())
            .unwrap()
            .id;
        let page = store
            .create_document(shared, "Page", "page", None, None, at())
            .unwrap()
            .0;
        let private_page = store
            .create_document(private, "Private page", "page", None, None, at())
            .unwrap()
            .0;
        if let Some(bytes) = attachment {
            let ungranted = store
                .create_document(shared, "No attachment", "page", None, None, at())
                .unwrap()
                .0;
            let empty = WorkspaceDoc::create(
                koru_core::WorkspaceId::from_uuid(shared.as_uuid()),
                "No attachment",
            )
            .unwrap();
            store
                .apply_update(
                    shared,
                    ungranted,
                    empty.export_snapshot().unwrap(),
                    at(),
                    koru_store_core::ports::UpdateOrigin::Store,
                )
                .unwrap();
            store.flush(shared, ungranted, at()).unwrap();
            let blob = store
                .put_blob(
                    shared,
                    bytes,
                    "application/octet-stream",
                    Some("eligible.bin"),
                    at(),
                    None,
                )
                .unwrap();
            let mut page_doc =
                WorkspaceDoc::create(koru_core::WorkspaceId::from_uuid(shared.as_uuid()), "Page")
                    .unwrap();
            page_doc
                .insert(
                    Parent::Root,
                    Node::image(
                        koru_core::node::BlobHash(blob.hash.to_string()),
                        "image/png",
                        None,
                        None,
                    )
                    .unwrap(),
                )
                .unwrap();
            store
                .apply_update(
                    shared,
                    page,
                    page_doc.export_snapshot().unwrap(),
                    at(),
                    koru_store_core::ports::UpdateOrigin::Store,
                )
                .unwrap();
            store.flush(shared, page, at()).unwrap();
        }
        let owner = bound(profile, [2; 16]);
        let keys = Arc::new(Keys(Mutex::new(vec![owner.clone()])));
        // The sealed activation with invitations on, as the Store's own
        // shared-local route suite activates: governance format 3, which is
        // what admits an Admin.
        let basis = ActivationBasis {
            workspace: shared,
            actor: owner.clone(),
            authority_id: [4; 32],
        };
        let mut prep = store
            .begin_sealed_activation(
                basis.clone(),
                [5; 16],
                DocumentId::new(),
                keys.as_ref(),
                at(),
            )
            .unwrap()
            .decode()
            .unwrap();
        while let Some(id) = prep.next_resource() {
            let captured = store
                .capture_sealed_content(&basis, id, keys.as_ref())
                .unwrap();
            if attachment.is_some() {
                prep.extract(captured, &crate::daemon::shared_blobs::KoruReferences)
                    .unwrap();
            } else {
                prep.extract(captured, &NoReferences).unwrap();
            }
        }
        prep.enable_invitations(reference(profile, [2; 16]))
            .unwrap();
        let body = prep.signing_body().unwrap();
        let genesis = SignedGenesis {
            signature: signature(&SignedGenesis::signing_bytes(&body).unwrap()),
            body,
        };
        let sealed = prep.stage(genesis.clone(), keys.as_ref(), at()).unwrap();
        store
            .commit_sealed_activation(&sealed, keys.as_ref())
            .unwrap();
        let members = Arc::new(Members::default());
        members.0.lock().unwrap().insert(profile, owner.clone());
        let state = Self::state(store, &keys, &members);
        let derived = crate::derived::Derived::Memory(Arc::new(
            crate::derived::MemoryDerived::open().unwrap(),
        ));
        Self::install_ports(&state, &derived, legacy_tasks);
        let server = Server::start(state.clone(), &dir.path().join("root"));
        Self {
            pending_memory: Arc::new(Mutex::new(pending_memory::Memory::default())),
            dir,
            server: Some(server),
            #[cfg(feature = "test-support")]
            blob_worker: None,
            state,
            keys,
            members,
            genesis,
            owner,
            profile,
            shared,
            private,
            other_private,
            page,
            private_page,
            _derived: derived,
        }
    }

    fn open_store(dir: &Path) -> crate::WorkerStore {
        let catalog = SqliteCatalog::open(&dir.join("catalog.db")).unwrap();
        koru_store_core::service::Store::open(catalog, SqliteBackend::new(dir)).unwrap()
    }

    /// The served state with the seam installed, in the order a host would.
    fn state(store: crate::WorkerStore, keys: &Arc<Keys>, members: &Arc<Members>) -> Arc<AppState> {
        let state = Arc::new(AppState::new(
            store,
            "<root>".into(),
            koru_channel::segment().into(),
            at().millis(),
        ));
        assert!(state.set_collaboration_authority(keys.clone()));
        assert!(state.set_local_member(members.clone()));
        state
    }

    fn install_ports(state: &Arc<AppState>, derived: &crate::derived::Derived, legacy_tasks: bool) {
        crate::search::install_empty_for_test(state);
        let sweeps = koru_projection::worker::Sweeps::default();
        if legacy_tasks {
            state
                .set_task_service(crate::tasks::task_port(derived, sweeps.clone(), state).unwrap());
        }
        state.set_attribute_service(
            crate::attributes::attribute_port(derived, sweeps, state).unwrap(),
        );
    }

    /// Stop the Store and start a new one on the same databases.
    fn restart(&mut self) {
        #[cfg(feature = "test-support")]
        let scoped = self.blob_worker.is_some();
        self.close_store();
        let store = Self::open_store(self.dir.path());
        self.state = Self::state(store, &self.keys, &self.members);
        Self::install_ports(&self.state, &self._derived, true);
        #[cfg(feature = "test-support")]
        if scoped {
            self.enable_native_scoped_blobs();
        }
        self.server = Some(Server::start(self.state.clone(), &self.root()));
    }

    /// Stop serving and let go of the databases: the served state is the
    /// last owner of the Store once the server thread has ended.
    fn close_store(&mut self) {
        drop(self.server.take());
        #[cfg(feature = "test-support")]
        drop(self.blob_worker.take());
        let placeholder = koru_store_core::service::Store::open(
            SqliteCatalog::in_memory().unwrap(),
            SqliteBackend::in_memory(),
        )
        .unwrap();
        self.state = Arc::new(AppState::new(
            placeholder,
            "<none>".into(),
            koru_channel::segment().into(),
            at().millis(),
        ));
    }

    #[cfg(feature = "test-support")]
    fn enable_native_scoped_blobs(&mut self) {
        self.blob_worker = Some(crate::daemon::native_blob_fixture::install(
            self.state.clone(),
            self.dir.path(),
        ));
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("root")
    }

    fn client(&self) -> koru_api_client::Client {
        koru_api_client::Client::open_at(koru_channel::segment(), self.root()).unwrap()
    }

    /// A window's workspace, opened the way the app opens one.
    fn open(&self, workspace: WorkspaceId) -> std::result::Result<Workspace, Error> {
        self.open_with_pending_storage(workspace, false)
    }

    #[cfg(feature = "test-support")]
    fn open_native(&self, workspace: WorkspaceId) -> std::result::Result<Workspace, Error> {
        self.open_with_pending_storage(workspace, true)
    }

    fn open_with_pending_storage(
        &self,
        workspace: WorkspaceId,
        native: bool,
    ) -> std::result::Result<Workspace, Error> {
        let mut window =
            Workspace::new(WorkspaceDoc::create(koru_core::WorkspaceId::new(), "").unwrap());
        if !native {
            window.set_revision_fs_factory(pending_memory::factory(self.pending_memory.clone()))?;
        }
        window.open_from_store(
            koru_channel::segment(),
            Some(&self.root()),
            koru_core::WorkspaceId::from_uuid(workspace.as_uuid()),
        )?;
        Ok(window)
    }

    fn act_as(&self, profile: ProfileId) {
        *self.members.1.lock().unwrap() = Some(profile);
    }

    fn sign(&self, deps: &[FactId], action: Action) -> SignedFact {
        let body = FactBody {
            workspace: self.shared,
            governance: self.genesis.body.governance,
            genesis: self.genesis.id().unwrap(),
            actor: self.owner.clone(),
            issuer_generation: Generation::Initial,
            dependencies: deps.iter().copied().collect(),
            action,
        };
        SignedFact {
            signature: signature(&SignedFact::signing_bytes(&body).unwrap()),
            body,
        }
    }

    /// A new local Profile granted `role` in the shared workspace.
    fn member(&self, role: Role) -> (ProfileId, FactId) {
        let profile = self.local_profile(&format!("{role:?}"));
        let fact = self.sign(
            &[],
            Action::Grant {
                target: profile,
                expected: None,
                role,
                pin: Some(reference(profile, [2; 16]).id().unwrap()),
            },
        );
        self.state
            .store
            .lock()
            .unwrap()
            .apply_governance_grant(
                &fact,
                &reference(profile, [2; 16]),
                self.keys.as_ref(),
                at(),
            )
            .unwrap();
        (profile, fact.id().unwrap())
    }

    /// A live local Profile with a vouched actor and no membership.
    fn local_profile(&self, name: &str) -> ProfileId {
        let profile = self
            .state
            .store
            .lock()
            .unwrap()
            .create_profile(name, None, None, Locale::default(), at())
            .unwrap()
            .id;
        let actor = bound(profile, [2; 16]);
        self.keys.0.lock().unwrap().push(actor.clone());
        self.members.0.lock().unwrap().insert(profile, actor);
        profile
    }

    fn remove(&self, profile: ProfileId, grant: FactId) {
        let fact = self.sign(
            &[grant],
            Action::Remove {
                target: profile,
                expected: Expected {
                    generation: Generation::Granted(grant),
                    predecessor: Some(grant),
                },
            },
        );
        self.state
            .store
            .lock()
            .unwrap()
            .apply_governance_fact(&fact, self.keys.as_ref(), at())
            .unwrap();
    }

    /// The Store's own manifest for `workspace`, read as the Owner.
    fn store_manifest(&self, workspace: WorkspaceId) -> Manifest {
        let acting = self.members.1.lock().unwrap().take();
        let bytes = {
            let mut guard = self.state.store.lock().unwrap();
            let mut store = guard.local_client();
            let id = store.manifest_id(workspace).unwrap();
            store.snapshot(workspace, id).unwrap()
        };
        *self.members.1.lock().unwrap() = acting;
        Manifest::from_snapshot(&bytes).unwrap()
    }

    /// The Store's copy of a document's text rows, read as the Owner.
    fn store_texts(&self, workspace: WorkspaceId, document: DocumentId) -> Vec<String> {
        let acting = self.members.1.lock().unwrap().take();
        let bytes = self
            .state
            .store
            .lock()
            .unwrap()
            .local_client()
            .snapshot(workspace, document)
            .unwrap();
        *self.members.1.lock().unwrap() = acting;
        texts(&WorkspaceDoc::from_snapshot(&bytes).unwrap())
    }

    fn store_version(&self, workspace: WorkspaceId, document: DocumentId) -> loro::VersionVector {
        let acting = self.members.1.lock().unwrap().take();
        let version = self
            .state
            .store
            .lock()
            .unwrap()
            .local_client()
            .version(workspace, document)
            .unwrap();
        *self.members.1.lock().unwrap() = acting;
        version
    }

    fn store_system(&self) -> Option<(DocumentId, koru_core::system::SystemDoc)> {
        let id = self
            .store_manifest(self.shared)
            .entries()
            .into_iter()
            .find(|entry| entry.kind == koru_core::explore::KIND_SYSTEM)?
            .id;
        let acting = self.members.1.lock().unwrap().take();
        let bytes = self
            .state
            .store
            .lock()
            .unwrap()
            .local_client()
            .snapshot(self.shared, id)
            .unwrap();
        *self.members.1.lock().unwrap() = acting;
        Some((
            id,
            koru_core::system::SystemDoc::from_snapshot(&bytes).unwrap(),
        ))
    }

    fn manifest_id(&self, workspace: WorkspaceId) -> DocumentId {
        let acting = self.members.1.lock().unwrap().take();
        let id = self
            .state
            .store
            .lock()
            .unwrap()
            .local_client()
            .manifest_id(workspace)
            .unwrap();
        *self.members.1.lock().unwrap() = acting;
        id
    }
}

/// A request to the Store's routes as a trusted local caller, answered on a
/// runtime of its own: the blocking clients these tests also drive must not
/// run inside one.
fn route(
    state: &Arc<AppState>,
    method: &str,
    uri: String,
    body: Option<Vec<u8>>,
) -> (axum::http::StatusCode, Vec<u8>) {
    let mut request = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(body.map_or_else(axum::body::Body::empty, axum::body::Body::from))
        .unwrap();
    request
        .extensions_mut()
        .insert(koru_store_api::auth::Caller {
            scopes: Scope::ALL.to_vec(),
            label: "test".into(),
        });
    let router = koru_store_api::router_for_trusted_requests(state.clone());
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async move {
            let response = router.oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap()
                .to_vec();
            (status, bytes)
        })
}

/// A raw `GET` of the manifest route: the status and the exact body bytes.
fn manifest_route(
    state: &Arc<AppState>,
    workspace: WorkspaceId,
) -> (axum::http::StatusCode, Vec<u8>) {
    route(
        state,
        "GET",
        format!("/v1/workspaces/{}/manifest", workspace.to_storage()),
        None,
    )
}

fn texts(doc: &WorkspaceDoc) -> Vec<String> {
    doc.walk()
        .unwrap()
        .into_iter()
        .filter_map(|(id, _)| doc.read(id).ok())
        .filter_map(|node| node.content.as_text().map(str::to_owned))
        .collect()
}

/// Poll until `f` is true. A liveness deadline: nothing is claimed by it.
fn wait_for(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn settle(window: &mut Workspace) {
    wait_for("the store to acknowledge everything owed", || {
        window.tick();
        window.owed() == 0
    });
}

fn koru(id: DocumentId) -> koru_core::DocumentId {
    koru_workspace::explore::koru_document(id)
}

/// What a window lists, as the Store's own manifest would list it.
fn listing(
    window: &Workspace,
) -> BTreeSet<(koru_core::DocumentId, String, Option<koru_core::DocumentId>)> {
    window
        .entries()
        .into_iter()
        .map(|entry| (entry.id, entry.title, entry.parent))
        .collect()
}

fn store_listing(
    manifest: &Manifest,
) -> BTreeSet<(koru_core::DocumentId, String, Option<koru_core::DocumentId>)> {
    manifest
        .partitioned_entries()
        .0
        .into_iter()
        .filter(|entry| koru_core::explore::listed(&entry.kind))
        .map(|entry| (koru(entry.id), entry.title, entry.parent.map(koru)))
        .collect()
}

// ------------------------------------------------------------------ 1

//// A private workspace's manifest answer and room join are what they were,
/// and a stamp someone put on a private manifest keeps it too new in the
/// client, open or reopened.
#[test]
fn a_private_workspace_answers_as_before_and_a_stamp_keeps_it_too_new() {
    let f = Fixture::new();
    let manifest = f.manifest_id(f.private);
    let (status, body) = manifest_route(&f.state, f.private);
    assert!(status.is_success());
    assert_eq!(
        body,
        format!(
            "{{\"document\":{}}}",
            serde_json::to_string(&manifest).unwrap()
        )
        .into_bytes(),
        "the private answer changed: {}",
        String::from_utf8_lossy(&body)
    );
    // The room join, encoded, is the response it always was.
    let caller = koru_store_api::auth::Caller {
        scopes: Scope::ALL.to_vec(),
        label: "test".into(),
    };
    let room = koru_workspace::store::manifest_room(f.private);
    let outcome = koru_store_api::protocol::handle(
        &mut f.state.store.lock().unwrap().local_client(),
        &caller,
        loro_protocol::ProtocolMessage::JoinRequest {
            crdt: loro_protocol::CrdtType::Loro,
            room_id: room.clone(),
            auth: Vec::new(),
            version: Vec::new(),
        },
        at(),
    );
    let expected = loro_protocol::ProtocolMessage::JoinResponseOk {
        crdt: loro_protocol::CrdtType::Loro,
        room_id: room,
        permission: loro_protocol::Permission::Write,
        version: f.store_version(f.private, manifest).encode(),
        extra: None,
    };
    assert_eq!(
        loro_protocol::encode(outcome.reply.as_ref().unwrap()).unwrap(),
        loro_protocol::encode(&expected).unwrap()
    );

    // The window opens it as private, and writes.
    let mut window = f.open(f.private).unwrap();
    assert_eq!(window.shared(), None);
    assert!(window.may_write());
    window
        .rename_document(koru(f.private_page), "Renamed while private")
        .unwrap();
    settle(&mut window);

    // Someone stamps the private manifest through its room, renaming the page
    // in the same update so the window can be seen to have taken it.
    let (mut other, snapshot) = koru_workspace::store::StoreSession::join_manifest(
        koru_channel::segment(),
        Some(&f.root()),
        f.private,
    )
    .unwrap();
    assert!(
        other.stated_sharing().is_none(),
        "a private workspace states nothing"
    );
    let stamp = {
        let doc = loro::LoroDoc::new();
        doc.import(&snapshot).unwrap();
        let before = doc.oplog_vv();
        let meta = doc.get_map("meta");
        meta.insert("schema_version", SHARED_MANIFEST_FORMAT)
            .unwrap();
        meta.insert("shared_governance", f.genesis.body.governance.to_storage())
            .unwrap();
        meta.insert("shared_genesis", f.genesis.id().unwrap().key())
            .unwrap();
        let tree = doc.get_tree("documents");
        for node in tree.nodes() {
            if tree.is_node_deleted(&node).unwrap_or(true) {
                continue;
            }
            let meta = tree.get_meta(node).unwrap();
            let is_page = matches!(
                meta.get("doc_id"),
                Some(loro::ValueOrContainer::Value(loro::LoroValue::String(id)))
                    if id.to_string() == f.private_page.to_storage()
            );
            if is_page {
                meta.insert("title", "Stamped").unwrap();
            }
        }
        doc.commit();
        doc.export(loro::ExportMode::updates(&before)).unwrap()
    };
    let mut replica = Manifest::from_snapshot(&snapshot).unwrap();
    replica.import_frames(&[stamp]).unwrap();
    let batch = other
        .publish(&replica)
        .unwrap()
        .expect("the stamp went out");
    wait_for("the Store to take the stamp", || {
        let _ = other.drain(&mut replica);
        other.is_durable(batch)
    });
    assert!(!f.store_manifest(f.private).is_writable());
    // The open window takes it from its room and stops writing.
    wait_for("the window to take the stamp", || {
        window.tick();
        window
            .entries()
            .iter()
            .any(|entry| entry.title == "Stamped")
    });
    assert_eq!(
        window
            .rename_document(koru(f.private_page), "Under the stamp")
            .unwrap_err()
            .code(),
        Code::SchemaTooNew
    );
    assert_eq!(window.shared(), None, "a stamp is not a statement");
    // The manifest route still states nothing, and a reopened window agrees.
    let (status, body) = manifest_route(&f.state, f.private);
    assert!(status.is_success());
    assert!(!String::from_utf8_lossy(&body).contains("sharing"));
    drop(window);
    let mut window = f.open(f.private).unwrap();
    assert_eq!(window.shared(), None);
    assert_eq!(
        window
            .rename_document(koru(f.private_page), "After the stamp")
            .unwrap_err()
            .code(),
        Code::SchemaTooNew,
        "a stamped private manifest stays too new"
    );
    assert_eq!(
        f.store_manifest(f.private)
            .partitioned_entries()
            .0
            .into_iter()
            .find(|entry| entry.id == f.private_page)
            .unwrap()
            .title,
        "Stamped",
        "a refused write reached the Store"
    );
}

// ------------------------------------------------------------------ 2

/// An Owner, an Admin and an Editor each create, rename, move and trash
/// through the app's client, and are refused emptying the trash (Q55: not
/// offered in a shared workspace); closed and reopened, client and Store
/// agree.
#[test]
fn writers_change_a_shared_workspace_and_client_and_store_agree_after_reopening() {
    let mut f = Fixture::new();
    let (admin, _) = f.member(Role::Admin);
    let (editor, _) = f.member(Role::Editor);
    let mut kept = Vec::new();
    for (profile, role) in [
        (f.profile, MemberRole::Owner),
        (admin, MemberRole::Admin),
        (editor, MemberRole::Editor),
    ] {
        f.act_as(profile);
        let mut window = f.open(f.shared).unwrap();
        let shared = window.shared().cloned().expect("stated as shared");
        assert_eq!(shared.role, role);
        assert_eq!(shared.state, SharedState::Writable);

        // An edit inside a document.
        window.open_document(koru(f.page)).unwrap();
        let root = koru_workspace::document_root(&window.ws).unwrap();
        window
            .ws
            .insert(
                Parent::Node(root),
                Node::paragraph(&format!("{role:?} was here")).unwrap(),
            )
            .unwrap();
        settle(&mut window);

        let a = window.create_document(&format!("{role:?} A")).unwrap();
        let b = window.create_document(&format!("{role:?} B")).unwrap();
        // A move answers `false` until the manifest room has delivered both
        // entries (a provisional row is not an entry), then moves once.
        wait_for("both new documents to reach the manifest", || {
            window.tick();
            window.move_entry(b, Some(a), 0).unwrap()
        });
        window
            .rename_document(a, &format!("{role:?} A renamed"))
            .unwrap();
        window.trash_document(b).unwrap();
        let refused = window.empty_trashed_documents().unwrap_err();
        assert_eq!(
            koru_store_core::shared_local::Refused::of(&refused),
            Some(koru_store_core::shared_local::Refused::Purge),
            "{role:?}: {refused:?}"
        );
        settle(&mut window);
        assert_eq!(listing(&window), store_listing(&f.store_manifest(f.shared)));
        assert!(
            window.trashed_entries().iter().any(|entry| entry.id == b),
            "{role:?}: the refused purge emptied the trash"
        );
        kept.push((a, format!("{role:?} A renamed")));
        drop(window);

        let window = f.open(f.shared).unwrap();
        assert_eq!(listing(&window), store_listing(&f.store_manifest(f.shared)));
    }

    f.act_as(f.profile);
    f.restart();
    let manifest = f.store_manifest(f.shared);
    let mut window = f.open(f.shared).unwrap();
    assert_eq!(listing(&window), store_listing(&manifest));
    for (id, title) in &kept {
        assert!(
            listing(&window)
                .iter()
                .any(|(e, t, _)| e == id && t == title),
            "{title} did not survive the reopen"
        );
    }
    let page = f.store_texts(f.shared, f.page);
    for role in ["Owner", "Admin", "Editor"] {
        assert!(
            page.iter().any(|row| row == &format!("{role} was here")),
            "{role}'s edit is not in the Store: {page:?}"
        );
    }
    window.open_document(koru(f.page)).unwrap();
    assert_eq!(texts(&window.ws), page);
}

// ------------------------------------------------------------------ 3

/// A Viewer's window knows it reads only before it tries anything, shows the
/// documents, and every forced write is refused before it changes the replica.
#[test]
fn a_viewer_opens_read_only_and_a_forced_write_is_refused_at_the_source() {
    let f = Fixture::new();
    // The Owner writes something to read.
    let mut owner = f.open(f.shared).unwrap();
    owner.open_document(koru(f.page)).unwrap();
    let root = koru_workspace::document_root(&owner.ws).unwrap();
    owner
        .ws
        .insert(Parent::Node(root), Node::paragraph("for everyone").unwrap())
        .unwrap();
    settle(&mut owner);
    drop(owner);

    let (viewer, _) = f.member(Role::Viewer);
    f.act_as(viewer);
    let mut window = f.open(f.shared).unwrap();
    let shared = window.shared().cloned().unwrap();
    assert_eq!(shared.role, MemberRole::Viewer);
    assert_eq!(shared.state, SharedState::ReadOnly);
    assert!(!window.may_write());
    assert_eq!(listing(&window), store_listing(&f.store_manifest(f.shared)));
    window.open_document(koru(f.page)).unwrap();
    assert!(texts(&window.ws).iter().any(|row| row == "for everyone"));

    let manifest_id = f.manifest_id(f.shared);
    let manifest_before = f.store_version(f.shared, manifest_id);
    let page_before = f.store_version(f.shared, f.page);
    let listed = listing(&window);
    // Every write through the window is refused before it changes anything.
    for refused in [
        window.rename_document(koru(f.page), "Viewer rename"),
        window.trash_document(koru(f.page)),
        window.restore_document(koru(f.page)),
        window.move_entry(koru(f.page), None, 0).map(|_| ()),
        window.empty_trashed_documents().map(|_| ()),
        window.purge_document(koru(f.page)).map(|_| ()),
        window.create_document("Viewer page").map(|_| ()),
    ] {
        assert_eq!(refused.unwrap_err().code(), Code::Forbidden);
    }
    assert_eq!(
        listing(&window),
        listed,
        "a refused write changed the listing"
    );

    // A document edit is refused at the source: the replica never holds it,
    // so there is nothing to send, buffer or put back.
    assert!(!window.may_edit(koru(f.page)));
    assert!(window.ws.is_read_only());
    assert!(window.read_only().is_some(), "the window reports read-only");
    let before = window.ws.version();
    let root = koru_workspace::document_root(&window.ws).unwrap();
    assert!(
        window
            .ws
            .insert(Parent::Node(root), Node::paragraph("forced").unwrap())
            .is_err(),
        "a Viewer's keystroke reached the replica"
    );
    assert_eq!(window.ws.version(), before);
    assert_eq!(texts(&window.ws), f.store_texts(f.shared, f.page));
    for _ in 0..20 {
        window.tick();
        assert_eq!(window.owed(), 0, "a read-only window queued work");
        std::thread::sleep(Duration::from_millis(10));
    }
    let report = window.durability();
    let (_, page_report) = report
        .documents
        .iter()
        .find(|(id, _)| *id == koru(f.page))
        .expect("the page is reported");
    assert!(
        page_report.read_only.is_some(),
        "a Viewer's page is reported read-only, not merely saved"
    );
    assert_eq!(f.store_version(f.shared, f.page), page_before);
    assert_eq!(f.store_version(f.shared, manifest_id), manifest_before);
    assert_eq!(listing(&window), store_listing(&f.store_manifest(f.shared)));
    window.save();
    assert_no_outbox(&f.root(), f.shared);

    // A write sent anyway, past the window, is refused by the room with the
    // typed status, and the session stops at once instead of resending.
    let (mut session, snapshot) = koru_workspace::store::StoreSession::join(
        koru_channel::segment(),
        Some(&f.root()),
        f.shared,
        f.page,
    )
    .unwrap();
    let mut doc = WorkspaceDoc::from_snapshot(&snapshot).unwrap();
    let root = koru_workspace::document_root(&doc).unwrap();
    doc.insert(Parent::Node(root), Node::paragraph("sent anyway").unwrap())
        .unwrap();
    session.publish(&doc).unwrap().expect("a batch went out");
    wait_for("the room to refuse the viewer's update", || {
        let _ = session.drain(&mut doc);
        session.refused().is_some()
    });
    assert!(session.stopped().is_some());
    assert_eq!(session.unacknowledged(), 0);
    assert_eq!(
        session.publish(&doc).unwrap_err().code(),
        Code::Forbidden,
        "a refused session does not resend"
    );
    assert_eq!(f.store_version(f.shared, f.page), page_before);
}

fn assert_no_outbox(root: &Path, workspace: WorkspaceId) {
    let dir = root.join("outbox").join(workspace.to_storage());
    let mut found = Vec::new();
    let mut stack = vec![dir];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                stack.push(entry.path());
            } else {
                found.push(entry.path());
            }
        }
    }
    assert!(
        found.is_empty(),
        "work was buffered to push later: {found:?}"
    );
}

// ------------------------------------------------------------------ 4

/// A member removed while the window is open: the next edit and the next
/// manifest change are refused, the window ends in `Refused` without
/// retrying, waking or buffering, and nothing reaches the Store.
#[test]
fn a_member_removed_while_open_ends_refused_without_looping() {
    let f = Fixture::new();
    let (editor, grant) = f.member(Role::Editor);
    f.act_as(editor);
    // Two windows: one makes the next edit, the other the next manifest change.
    let mut editing = f.open(f.shared).unwrap();
    editing.open_document(koru(f.page)).unwrap();
    settle(&mut editing);
    let mut listing_window = f.open(f.shared).unwrap();
    settle(&mut listing_window);
    assert_eq!(
        editing.shared().unwrap().state,
        SharedState::Writable,
        "an Editor writes"
    );
    let manifest_id = f.manifest_id(f.shared);
    let page_before = f.store_version(f.shared, f.page);
    let manifest_before = f.store_version(f.shared, manifest_id);

    f.remove(editor, grant);

    // The next edit goes out, is refused, and the window stops.
    let root = koru_workspace::document_root(&editing.ws).unwrap();
    editing
        .ws
        .insert(
            Parent::Node(root),
            Node::paragraph("after removal").unwrap(),
        )
        .unwrap();
    wait_for("the edit to be refused", || {
        editing.tick();
        matches!(editing.shared().unwrap().state, SharedState::Refused { .. })
    });
    // The next manifest change goes out from the other window and is refused.
    listing_window
        .rename_document(koru(f.page), "Renamed after removal")
        .unwrap();
    wait_for("the manifest change to be refused", || {
        listing_window.tick();
        matches!(
            listing_window.shared().unwrap().state,
            SharedState::Refused { .. }
        )
    });
    for window in [&mut editing, &mut listing_window] {
        // The refused work is preserved on this computer first (Q48), and the
        // window asks the Store once more about the standing it then reports.
        // Both are finite, watched on a clock while they run; once they are
        // done the window comes to rest (asleep for a quarter of a second
        // running, with no probe answer still owed) and nothing schedules it
        // again.
        let mut quiet_since: Option<Instant> = None;
        wait_for("the refused window to come to rest", || {
            window.tick();
            if window.unconfirmed().not_buffered.is_none() && window.next_due().is_none() {
                quiet_since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(250)
            } else {
                quiet_since = None;
                false
            }
        });
        // Refused from here on before anything changes, and nothing is sent,
        // retried, buffered or scheduled on a clock.
        assert!(!window.may_write());
        assert!(!window.may_edit(koru(f.page)));
        assert_eq!(window.next_due(), None, "a refused window keeps waking");
        let started = Instant::now();
        for _ in 0..50 {
            window.tick();
            assert_eq!(window.owed(), 0);
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "a turn blocked"
        );
        assert_eq!(
            window
                .rename_document(koru(f.page), "Again")
                .unwrap_err()
                .code(),
            Code::Forbidden
        );
        assert_eq!(
            window.create_document("New").unwrap_err().code(),
            Code::Forbidden
        );
        // A write attempt asks the Store again — once, no sooner than ten
        // seconds after the last answer, on the clock the window sleeps on.
        let due = window.next_due().expect("one more probe is scheduled");
        assert!(due <= Instant::now() + Duration::from_secs(11));
        window.save();
    }
    // The edit the Store refused is still in the window and counted as not
    // sent: closing the window loses it, and the report says so.
    assert_eq!(editing.unconfirmed().documents, 1);

    assert_eq!(f.store_version(f.shared, f.page), page_before);
    assert_eq!(f.store_version(f.shared, manifest_id), manifest_before);
    assert_no_outbox(&f.root(), f.shared);
    // It opens again only as the former member's own copy: stated as ended,
    // so `Refused`, read-only, with nothing to send.
    let mut copy = f.open(f.shared).expect("the former member's copy opens");
    assert!(matches!(
        copy.shared().unwrap().state,
        SharedState::Refused { .. }
    ));
    assert!(!copy.may_write());
    copy.open_document(koru(f.page)).unwrap();
    assert!(!copy.may_edit(koru(f.page)));
    assert_eq!(copy.owed(), 0);
}

// ------------------------------------------------------------------ 5

/// The identity is accepted only as the Store stated it: a wrong governance
/// id or genesis leaves the replica unwritable, and so does a manifest that
/// carries a different stamp than the one stated.
#[test]
fn the_sharing_identity_comes_only_from_the_stores_statement() {
    let f = Fixture::new();
    let client = f.client();
    let reference = client.manifest_ref(f.shared).unwrap();
    let stated = reference.sharing.clone().expect("the Owner is told");
    assert!(
        stated.publication_basis.is_some(),
        "a writable Owner receives the original publication basis"
    );
    assert_eq!(
        stated,
        SharedStanding {
            governance: f.genesis.body.governance,
            genesis: f.genesis.id().unwrap().key(),
            role: MemberRole::Owner,
            may_write: true,
            unavailable_resources: Vec::new(),
            own_copy_basis: None,
            publication_basis: stated.publication_basis.clone(),
            ended: None,
        }
    );
    assert!(stated.publication_basis.is_some());
    let snapshot = client.snapshot(f.shared, reference.document).unwrap();

    let mut right = Manifest::from_snapshot(&snapshot).unwrap();
    assert_eq!(
        adopt(&mut right, Some(&stated)).unwrap().state,
        SharedState::Writable
    );
    right.rename_document(f.page, "Right").unwrap();

    for wrong in [
        SharedStanding {
            governance: DocumentId::new(),
            ..stated.clone()
        },
        SharedStanding {
            genesis: FactId([9; 32]).key(),
            ..stated.clone()
        },
    ] {
        let mut manifest = Manifest::from_snapshot(&snapshot).unwrap();
        assert_eq!(
            adopt(&mut manifest, Some(&wrong)).unwrap().state,
            SharedState::IdentityMismatch
        );
        assert_eq!(
            manifest
                .rename_document(f.page, "Wrong")
                .unwrap_err()
                .code(),
            Code::SchemaTooNew
        );
    }

    // A manifest stamped with another identity, given the true statement.
    let forged = {
        let doc = loro::LoroDoc::new();
        doc.import(&snapshot).unwrap();
        doc.get_map("meta")
            .insert("shared_genesis", FactId([8; 32]).key())
            .unwrap();
        doc.commit();
        doc.export(loro::ExportMode::Snapshot).unwrap()
    };
    let mut manifest = Manifest::from_snapshot(&forged).unwrap();
    assert_eq!(
        adopt(&mut manifest, Some(&stated)).unwrap().state,
        SharedState::IdentityMismatch
    );
    assert_eq!(
        manifest
            .rename_document(f.page, "Forged")
            .unwrap_err()
            .code(),
        Code::SchemaTooNew
    );
    // With no statement at all, the Store's own shared manifest stays too new.
    let mut unstated = Manifest::from_snapshot(&snapshot).unwrap();
    assert_eq!(adopt(&mut unstated, None), None);
    assert!(!unstated.is_writable());
}

// ------------------------------------------------------------------ 6

#[cfg(feature = "test-support")]
#[test]
#[ignore = "native paired fixture with disposable SQLite roots and an in-process loopback Store"]
fn shared_tasks_use_current_cohort_and_the_ordinary_parked_writer() {
    use koru_projection::worker::Source as _;
    use koru_store_api::routes::tasks::TaskService as _;
    use koru_store_wire::tasks::{TaskQuery, WatchTasks};

    let f = Fixture::with_task_port(None, false);
    let mut owner = f.open(f.shared).unwrap();
    let first = owner
        .create_native_task("First shared task", None, None, None)
        .unwrap();
    assert!(owner.document(first.document).is_some());
    assert!(
        owner
            .run_task_command(first.document, |doc| doc.undo())
            .unwrap()
            .0
    );
    assert!(koru_workspace::document_root(owner.document(first.document).unwrap()).is_some());
    assert!(
        owner
            .document(first.document)
            .unwrap()
            .read(first.node)
            .is_err()
    );
    let task = owner
        .create_native_task("Current shared task", None, None, None)
        .unwrap();
    let document = DocumentId::from_uuid(task.document.as_uuid());
    let client = f.client();
    wait_for("the shared native task was acknowledged", || {
        owner.tick();
        client
            .snapshot(f.shared, document)
            .ok()
            .and_then(|bytes| WorkspaceDoc::from_snapshot(&bytes).ok())
            .and_then(|doc| doc.read(task.node).ok())
            .is_some()
    });

    let list = owner
        .create_list_under(None, "Team list", None)
        .unwrap()
        .id();
    let child = owner.create_list_under(None, "Child", None).unwrap().id();
    wait_for("the named shared lists were published", || {
        owner.tick();
        f.store_manifest(f.shared)
            .entries()
            .iter()
            .any(|entry| entry.kind == koru_core::explore::KIND_SYSTEM)
    });
    assert!(owner.rename_list(list, "Shared work"));
    assert!(owner.set_list_color(list, Some("red")));
    assert!(owner.move_list(child, Some(list), None));
    owner
        .run_task_command(task.document, |doc| {
            doc.set_list(task.node, list).map(|_| ())
        })
        .unwrap();
    let system_id = f
        .store_manifest(f.shared)
        .entries()
        .into_iter()
        .find(|entry| entry.kind == koru_core::explore::KIND_SYSTEM)
        .unwrap()
        .id;
    wait_for(
        "the shared list metadata and task assignment are durable",
        || {
            owner.tick();
            let system = client
                .snapshot(f.shared, system_id)
                .ok()
                .and_then(|bytes| koru_core::system::SystemDoc::from_snapshot(&bytes).ok());
            let task_doc = client
                .snapshot(f.shared, document)
                .ok()
                .and_then(|bytes| WorkspaceDoc::from_snapshot(&bytes).ok());
            system.is_some_and(|system| {
                system.list_tree().nodes().iter().any(|node| {
                    node.entry.id == list
                        && node.entry.name == "Shared work"
                        && node.entry.color.as_deref() == Some("red")
                }) && system
                    .list_tree()
                    .nodes()
                    .iter()
                    .any(|node| node.entry.id == child && node.parent == Some(list))
            }) && task_doc
                .and_then(|doc| doc.read(task.node).ok())
                .is_some_and(|node| {
                    node.attr(koru_core::attributes::KEY_LIST)
                        .and_then(|attr| attr.as_text())
                        == Some(list.to_storage().as_str())
                })
        },
    );

    let mut private = f.open(f.private).unwrap();
    let private_task = private
        .create_native_task("Private task", None, None, None)
        .unwrap();
    let private_document = DocumentId::from_uuid(private_task.document.as_uuid());
    wait_for("the private native task was committed", || {
        private.tick();
        client
            .snapshot(f.private, private_document)
            .ok()
            .and_then(|bytes| WorkspaceDoc::from_snapshot(&bytes).ok())
            .and_then(|doc| doc.read(private_task.node).ok())
            .is_some()
    });

    let feed = crate::tasks::projection::Feed::default();
    let cohorts = Arc::new(crate::tasks::projection::Cohorts::default());
    let source = || {
        crate::tasks::projection::TaskSource::new(f.state.clone(), feed.clone(), cohorts.clone())
    };
    let mut projector = koru_projection::Projector::for_tasks(
        source(),
        f._derived.task_projections().unwrap(),
        cohorts.publication.clone(),
    );
    projector.add_consumer(Box::new(crate::tasks::projection::TaskWake::new(
        cohorts.clone(),
    )));
    let port =
        crate::tasks::partition_port(&f._derived, projector.sweeps(), &f.state, cohorts.clone())
            .unwrap();
    assert!(f.state.set_task_service(port.clone()));
    let shared = TaskQuery {
        workspaces: vec![f.shared],
        ..Default::default()
    };
    let mixed = TaskQuery {
        workspaces: vec![f.shared, f.private],
        ..Default::default()
    };
    let first_watch = client
        .store()
        .watch_tasks(&WatchTasks {
            workspace: f.shared,
            after: None,
        })
        .unwrap();
    let private_watch = client
        .store()
        .watch_tasks(&WatchTasks {
            workspace: f.private,
            after: None,
        })
        .unwrap();
    assert_eq!(first_watch.workspace, f.shared);
    assert_eq!(private_watch.workspace, f.private);
    let cold = client.query_tasks(&shared).unwrap();
    assert!(
        koru_store_api::routes::tasks::answer(&f.state, shared.clone()).is_err(),
        "embedded readers remain private-only"
    );
    assert!(cold.rows.is_empty() && cold.updating_workspaces.contains(&f.shared));
    let mut now = at().millis();
    let mut tick =
        |projector: &mut koru_projection::Projector<crate::tasks::projection::TaskSource>| {
            now += 500;
            projector.tick(now);
        };
    wait_for("one mixed private and shared task dataset", || {
        tick(&mut projector);
        client
            .query_tasks(&mixed)
            .is_ok_and(|answer| answer.rows.len() == 2 && answer.projected)
    });

    let (_, _, stamp) = f
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .fork_shared_task_document(f.shared, document)
        .unwrap();
    assert!(stamp.is_some());
    assert_eq!(
        projector.projections().modified_at(document).unwrap(),
        stamp.map(|at| at.millis())
    );

    let changed = client
        .store()
        .watch_tasks(&WatchTasks {
            workspace: f.shared,
            after: Some(first_watch.revision),
        })
        .unwrap();
    assert_ne!(changed.revision, first_watch.revision);
    let (viewer, grant) = f.member(Role::Viewer);
    f.act_as(viewer);
    let mut window = f.open(f.shared).unwrap();
    assert!(
        client
            .store()
            .watch_tasks(&WatchTasks {
                workspace: f.shared,
                after: None
            })
            .is_ok()
    );
    let system_before = client.snapshot(f.shared, system_id).unwrap();
    wait_for("Viewer gets the admitted named list tree", || {
        window.tick();
        window.list_tree_snapshot().nodes().iter().any(|node| {
            node.entry.id == list
                && node.entry.name == "Shared work"
                && node.entry.color.as_deref() == Some("red")
        })
    });
    assert!(!window.rename_list(list, "Viewer changed it"));
    assert!(
        window
            .create_list_under(None, "Viewer list", None)
            .is_none()
    );
    let system_after = client.snapshot(f.shared, system_id).unwrap();
    let version = |bytes: &[u8]| {
        loro::LoroDoc::decode_import_blob_meta(bytes, false)
            .unwrap()
            .partial_end_vv
    };
    assert_eq!(
        version(&system_before),
        version(&system_after),
        "reading the named tree must not publish a System update"
    );
    assert!(
        window
            .create_native_task("refused", None, None, None)
            .is_err()
    );
    assert!(
        window
            .run_task_command(task.document, |doc| doc.undo())
            .is_err()
    );
    wait_for("the Viewer can read the current task", || {
        tick(&mut projector);
        port.query_local(&shared)
            .is_ok_and(|answer| answer.rows.len() == 1 && answer.projected)
    });

    let captured = source();
    captured.fork(f.shared, document).unwrap();
    let removed = remove_editor(&f, viewer, grant);
    assert!(
        port.query_local(&shared).is_err(),
        "removed members cannot read the cached page"
    );
    assert!(
        client
            .store()
            .watch_tasks(&WatchTasks {
                workspace: f.shared,
                after: None
            })
            .is_err()
    );
    regrant_editor(&f, viewer, grant, removed);
    let new_cohort = port.query_local(&shared).unwrap();
    assert!(new_cohort.rows.is_empty() && new_cohort.updating_workspaces.contains(&f.shared));
    let _publication = cohorts.publication.lock().unwrap();
    assert!(
        captured.before_replace(f.shared, document).is_err(),
        "an old original fork cannot enter the replacement cohort"
    );
    drop(_publication);
    wait_for("the new grant can read after its own sweep", || {
        tick(&mut projector);
        port.query_local(&shared)
            .is_ok_and(|answer| answer.rows.len() == 1 && answer.projected)
    });
}

/// Every closed feature answers a typed error in a shared workspace.
#[test]
fn closed_features_answer_the_typed_client_error_and_private_ones_work() {
    let f = Fixture::new();
    let client = f.client();
    let expect_closed = |what: &str, result: std::result::Result<(), Error>, feature: Refused| {
        let error = result.expect_err(what);
        let typed = koru_api_client::shared_workspace_unsupported(&error)
            .unwrap_or_else(|| panic!("{what}: not the typed refusal: {error}"));
        assert_eq!(typed.feature, Some(feature), "{what}: {error}");
    };
    let not_closed = |what: &str, result: std::result::Result<(), Error>| {
        if let Err(error) = result {
            assert!(
                koru_api_client::shared_workspace_unsupported(&error).is_none(),
                "{what}: a private workspace answered the shared refusal: {error}"
            );
            panic!("{what} failed for a private workspace: {error}");
        }
    };
    let search = |workspace| {
        // The Store client itself: `store().search` would go through the
        // gateway's federated route, which this test does not serve.
        std::ops::Deref::deref(&client)
            .search(&koru_store_wire::search::SearchRequest {
                query: koru_store_wire::search::SearchQuery {
                    text: "page".into(),
                    workspaces: vec![workspace],
                    ..Default::default()
                },
                include_facets: false,
                recent_queries: None,
            })
            .map(drop)
    };
    let tasks = |workspace| {
        client
            .query_tasks(&koru_store_wire::tasks::TaskQuery {
                workspaces: vec![workspace],
                ..Default::default()
            })
            .map(drop)
    };
    let attributes = |workspace| {
        client
            .query_attributes(&koru_store_wire::attributes::AttributeQuery {
                workspaces: vec![workspace],
                ..Default::default()
            })
            .map(drop)
    };
    let history = |workspace, document| {
        client
            .history(
                workspace,
                document,
                &koru_store_wire::HistoryQuery {
                    before_at: None,
                    before_id: None,
                    limit: Some(5),
                },
            )
            .map(drop)
    };
    let capture = |workspace, document| {
        client
            .capture_history(
                workspace,
                document,
                &koru_store_wire::CaptureHistory {
                    reason: "manual".into(),
                    frontiers: None,
                    label: None,
                    message: None,
                    boundary: None,
                },
            )
            .map(drop)
    };
    let put_blob = |workspace| {
        client
            .put_blob(workspace, b"bytes".to_vec(), "text/plain", Some("a.txt"))
            .map(drop)
    };
    let list_blobs = |workspace| client.blobs(workspace).map(drop);
    let export = |workspace| client.export_workspace(workspace).map(drop);
    let import = |workspace| {
        let doc = loro::LoroDoc::new();
        doc.get_text("t").insert(0, "imported").unwrap();
        doc.commit();
        client
            .import_document(
                workspace,
                "Imported",
                "page",
                doc.export(loro::ExportMode::Snapshot).unwrap(),
            )
            .map(drop)
    };
    let appearance = |workspace| {
        client
            .set_workspace_appearance(workspace, Some("star"), Some("red"), false, false)
            .map(drop)
    };
    let rename = |workspace| client.rename_workspace(workspace, "Renamed").map(drop);

    expect_closed("search", search(f.shared), Refused::Search);
    expect_closed("tasks", tasks(f.shared), Refused::Tasks);
    expect_closed("attributes", attributes(f.shared), Refused::Attributes);
    expect_closed("history", history(f.shared, f.page), Refused::History);
    expect_closed("capture", capture(f.shared, f.page), Refused::History);
    expect_closed("put blob", put_blob(f.shared), Refused::Blobs);
    expect_closed("list blobs", list_blobs(f.shared), Refused::Blobs);
    expect_closed(
        "file note",
        client.ensure_file_note(f.shared, f.page).map(drop),
        Refused::Blobs,
    );
    expect_closed("export", export(f.shared), Refused::Export);
    expect_closed("import", import(f.shared), Refused::Import);
    expect_closed(
        "transfer out",
        client
            .transfer_documents(f.shared, f.private, f.page, None, 0)
            .map(drop),
        Refused::Transfer,
    );
    expect_closed(
        "transfer in",
        client
            .transfer_documents(f.private, f.shared, f.private_page, None, 0)
            .map(drop),
        Refused::Transfer,
    );
    // A shared workspace's name, icon and color are its Owner's signed
    // governance fact. This Store has no sharing service to sign one, so the
    // client still reads the refusal by name; the rule (the Owner changes
    // them, nobody else) is pinned with the real signer in
    // `daemon::first_share::tests::members`.
    expect_closed("appearance", appearance(f.shared), Refused::Appearance);
    expect_closed("rename", rename(f.shared), Refused::Appearance);

    not_closed("search", search(f.private));
    not_closed("tasks", tasks(f.private));
    not_closed("attributes", attributes(f.private));
    not_closed("history", history(f.private, f.private_page));
    not_closed("capture", capture(f.private, f.private_page));
    not_closed("put blob", put_blob(f.private));
    not_closed("list blobs", list_blobs(f.private));
    not_closed("export", export(f.private));
    not_closed("import", import(f.private));
    not_closed("appearance", appearance(f.private));
    not_closed("rename", rename(f.private));
    not_closed(
        "transfer",
        client
            .transfer_documents(f.private, f.other_private, f.private_page, None, 0)
            .map(drop),
    );
    // A file note on something that is not a file fails as it always did,
    // and not with the shared refusal.
    let note = client
        .ensure_file_note(f.private, f.private_page)
        .unwrap_err();
    assert!(koru_api_client::shared_workspace_unsupported(&note).is_none());

    // Usage is a per-Profile table: the shared workspace is left out, and the
    // Profile's private ones still answer.
    let usage = client.workspace_usage(f.profile).unwrap();
    assert!(usage.iter().all(|row| row.workspace != f.shared));
    assert!(usage.iter().any(|row| row.workspace == f.private));

    // Moving it to another Profile: no client method exists (the app moves
    // through the gateway's lifecycle route), so the route itself is asked.
    let other = f.local_profile("Elsewhere");
    for (workspace, closed) in [(f.shared, true), (f.private, false)] {
        let (status, body) = route(
            &f.state,
            "POST",
            format!("/v1/workspaces/{}/move", workspace.to_storage()),
            Some(serde_json::to_vec(&koru_store_wire::MoveWorkspace { owner: other }).unwrap()),
        );
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
        if closed {
            assert_eq!(
                body["code"],
                Code::SharedWorkspaceUnsupported.as_str(),
                "{body}"
            );
            assert_eq!(body["message"], Refused::Move.as_str(), "{body}");
        } else {
            assert!(status.is_success(), "private move: {status} {body}");
        }
    }
}

// ------------------------------------------------------------------ 7

/// Only a member admitted to read is told the identity or a standing: not a
/// local Profile that is not a member, not a Store with no local member
/// installed, and not an internal reader. A removed member on the device its
/// membership was pinned to is told the identity with the ending, so its own
/// copy opens read-only, and nothing that would let it write.
#[test]
fn only_an_admitted_member_is_told_the_sharing_identity() {
    let mut f = Fixture::new();
    let genesis = f.genesis.id().unwrap().key();
    let governance = f.genesis.body.governance.to_storage();
    let untold = |what: &str, (status, body): (axum::http::StatusCode, Vec<u8>)| {
        let text = String::from_utf8_lossy(&body).into_owned();
        assert!(!status.is_success(), "{what} was answered: {text}");
        assert!(
            !text.contains(&genesis) && !text.contains(&governance) && !text.contains("sharing"),
            "{what} was told: {text}"
        );
    };
    // The Owner is told, and a Viewer is told it reads only.
    let (status, body) = manifest_route(&f.state, f.shared);
    assert!(status.is_success());
    let told: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(told["sharing"]["genesis"], genesis.as_str());
    assert_eq!(told["sharing"]["governance"], governance.as_str());
    assert_eq!(told["sharing"]["role"], "owner");
    assert_eq!(told["sharing"]["may_write"], true);
    let (viewer, _) = f.member(Role::Viewer);
    f.act_as(viewer);
    let told: serde_json::Value =
        serde_json::from_slice(&manifest_route(&f.state, f.shared).1).unwrap();
    assert_eq!(told["sharing"]["role"], "viewer");
    assert_eq!(told["sharing"]["may_write"], false);

    let stranger = f.local_profile("Stranger");
    f.act_as(stranger);
    let refused = manifest_route(&f.state, f.shared);
    // The refusal states the standing as a token, beside unchanged text.
    let body: serde_json::Value = serde_json::from_slice(&refused.1).unwrap();
    assert_eq!(body["standing"], "not_a_member", "{body}");
    untold("a non-member", refused);

    let (removed, grant) = f.member(Role::Editor);
    f.act_as(removed);
    assert!(manifest_route(&f.state, f.shared).0.is_success());
    f.remove(removed, grant);
    let (status, body) = manifest_route(&f.state, f.shared);
    assert!(status.is_success());
    let told: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(told["sharing"]["genesis"], genesis.as_str());
    assert_eq!(told["sharing"]["ended"], "removed", "{told}");
    assert_eq!(told["sharing"]["role"], "editor");
    assert_eq!(told["sharing"]["may_write"], false);
    assert!(told["sharing"].get("publication_basis").is_none(), "{told}");
    // And through the client, as a typed field.
    let reference = f.client().manifest_ref(f.shared).unwrap();
    let stated = reference.sharing.expect("the ending is stated");
    assert_eq!(
        stated.ended,
        Some(koru_store_wire::MembershipEnded::Removed)
    );
    assert!(!stated.may_write);

    // An internal reader of the same Store never states a local client.
    f.act_as(f.profile);
    assert_eq!(
        f.state
            .store
            .lock()
            .unwrap()
            .local_sharing(f.shared)
            .unwrap_err()
            .code(),
        Code::ReadOnly
    );
    assert_eq!(
        f.state
            .store
            .lock()
            .unwrap()
            .local_sharing(f.private)
            .unwrap(),
        None
    );

    // The same databases under a Store with no local member installed.
    f.close_store();
    let unseamed = Arc::new(AppState::new(
        Fixture::open_store(f.dir.path()),
        "<root>".into(),
        koru_channel::segment().into(),
        at().millis(),
    ));
    f.state = unseamed.clone();
    untold(
        "a Store with no local member",
        manifest_route(&unseamed, f.shared),
    );
    assert!(manifest_route(&unseamed, f.private).0.is_success());
}

// ------------------------------------------- standing is per workspace (A, C)

fn private_ws(f: &Fixture) -> koru_core::WorkspaceId {
    koru_core::WorkspaceId::from_uuid(f.private.as_uuid())
}

fn shared_ws(f: &Fixture) -> koru_core::WorkspaceId {
    koru_core::WorkspaceId::from_uuid(f.shared.as_uuid())
}

/// The private page seeded at the Store by an ordinary private window, so a
/// later window opens a document with a root to write under.
fn seed_private_page(f: &Fixture) {
    let mut window = f.open(f.private).unwrap();
    window.open_document(koru(f.private_page)).unwrap();
    let root = koru_workspace::document_root(&window.ws).unwrap();
    window
        .ws
        .insert(Parent::Node(root), Node::paragraph("seed").unwrap())
        .unwrap();
    settle(&mut window);
}

/// The shared page seeded by its Owner, so a Viewer has something to read.
fn seed_shared_page(f: &Fixture) {
    let mut owner = f.open(f.shared).unwrap();
    owner.open_document(koru(f.page)).unwrap();
    let root = koru_workspace::document_root(&owner.ws).unwrap();
    owner
        .ws
        .insert(Parent::Node(root), Node::paragraph("for everyone").unwrap())
        .unwrap();
    // Registration may still be pending while the socket batch queue is empty.
    // Establish accepted content before changing the fixture's authority.
    assert!(
        reaches_store(f, &mut owner, f.shared, f.page, "for everyone"),
        "the Owner's initial content never reached Store"
    );
    settle(&mut owner);
    drop(owner);
    assert_no_outbox(&f.root(), f.shared);
}

/// Tick for a bounded time and answer whether `f` became true.
fn within(
    window: &mut Workspace,
    limit: Duration,
    mut f: impl FnMut(&mut Workspace) -> bool,
) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        window.tick();
        if f(window) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

fn reaches_store(
    f: &Fixture,
    window: &mut Workspace,
    workspace: WorkspaceId,
    document: DocumentId,
    row: &str,
) -> bool {
    within(window, Duration::from_secs(10), |_| {
        f.store_texts(workspace, document).iter().any(|r| r == row)
    })
}

/// A private document shown in place while a Viewer's shared workspace is
/// current is a private document: what is typed into it is kept and sent.
#[test]
fn a_private_tab_in_a_viewers_window_keeps_its_edits() {
    let f = Fixture::new();
    seed_private_page(&f);
    let (viewer, _) = f.member(Role::Viewer);
    f.act_as(viewer);
    let mut window = f.open(f.shared).unwrap();
    assert_eq!(window.shared().unwrap().state, SharedState::ReadOnly);
    window
        .open_document_in(private_ws(&f), koru(f.private_page))
        .unwrap();
    assert!(window.may_edit(koru(f.private_page)));
    let root = koru_workspace::document_root(&window.ws).unwrap();
    window
        .ws
        .insert(
            Parent::Node(root),
            Node::paragraph("typed in a private tab").unwrap(),
        )
        .unwrap();
    assert!(reaches_store(
        &f,
        &mut window,
        f.private,
        f.private_page,
        "typed in a private tab"
    ));
    assert!(
        texts(&window.ws)
            .iter()
            .any(|r| r == "typed in a private tab")
    );
}

/// The same for a tab kept across the switch the host makes with tabs open.
#[test]
fn a_private_tab_kept_across_a_switch_to_a_viewers_workspace_keeps_its_edits() {
    let f = Fixture::new();
    seed_private_page(&f);
    let (viewer, _) = f.member(Role::Viewer);
    f.act_as(viewer);
    let mut window = f.open(f.private).unwrap();
    window.open_document(koru(f.private_page)).unwrap();
    settle(&mut window);
    window
        .open_from_store_keeping(
            koru_channel::segment(),
            Some(&f.root()),
            shared_ws(&f),
            &[koru(f.private_page)],
        )
        .unwrap();
    assert_eq!(window.shared().unwrap().state, SharedState::ReadOnly);
    window
        .open_document_in(private_ws(&f), koru(f.private_page))
        .unwrap();
    let root = koru_workspace::document_root(&window.ws).unwrap();
    window
        .ws
        .insert(
            Parent::Node(root),
            Node::paragraph("typed after switching").unwrap(),
        )
        .unwrap();
    assert!(reaches_store(
        &f,
        &mut window,
        f.private,
        f.private_page,
        "typed after switching"
    ));
}

/// A shared workspace whose member is removed while a private document is
/// open in the same window: the private document keeps writing.
#[test]
fn a_refused_shared_workspace_does_not_hold_a_private_tab() {
    let f = Fixture::new();
    seed_private_page(&f);
    let (editor, grant) = f.member(Role::Editor);
    f.act_as(editor);
    let mut window = f.open(f.shared).unwrap();
    window
        .open_document_in(private_ws(&f), koru(f.private_page))
        .unwrap();
    window.open_document(koru(f.page)).unwrap();
    settle(&mut window);
    f.remove(editor, grant);
    let root = koru_workspace::document_root(&window.ws).unwrap();
    window
        .ws
        .insert(
            Parent::Node(root),
            Node::paragraph("after removal").unwrap(),
        )
        .unwrap();
    wait_for("the window to be refused", || {
        window.tick();
        matches!(window.shared().unwrap().state, SharedState::Refused { .. })
    });
    window
        .open_document_in(private_ws(&f), koru(f.private_page))
        .unwrap();
    assert!(window.may_edit(koru(f.private_page)));
    let root = koru_workspace::document_root(&window.ws).unwrap();
    window
        .ws
        .insert(
            Parent::Node(root),
            Node::paragraph("private, after the refusal").unwrap(),
        )
        .unwrap();
    assert!(reaches_store(
        &f,
        &mut window,
        f.private,
        f.private_page,
        "private, after the refusal"
    ));
}

/// A shared document shown in place in a private window, for a Viewer: held
/// like any of that workspace's documents — the edit is refused at the
/// source, and nothing is sent or buffered.
#[test]
fn a_shared_tab_in_a_private_window_is_held_for_a_viewer() {
    let f = Fixture::new();
    seed_shared_page(&f);
    let (viewer, _) = f.member(Role::Viewer);
    f.act_as(viewer);
    let mut window = f.open(f.private).unwrap();
    assert_eq!(window.shared(), None);
    window
        .open_document_in(shared_ws(&f), koru(f.page))
        .unwrap();
    // Asked off the event loop; the answer holds the document.
    wait_for("the shared workspace's standing to be known", || {
        window.tick();
        window
            .shared_in(shared_ws(&f))
            .is_some_and(|shared| shared.state == SharedState::ReadOnly)
    });
    wait_for("the document to be held", || {
        window.tick();
        window.ws.is_read_only()
    });
    assert!(!window.may_edit(koru(f.page)));
    assert!(texts(&window.ws).iter().any(|r| r == "for everyone"));
    let root = koru_workspace::document_root(&window.ws).unwrap();
    assert!(
        window
            .ws
            .insert(Parent::Node(root), Node::paragraph("viewer typed").unwrap())
            .is_err()
    );
    let _ = within(&mut window, Duration::from_secs(1), |_| false);
    window.save();
    assert_eq!(window.owed(), 0);
    assert_no_outbox(&f.root(), f.shared);
    // The window's own private workspace still writes.
    assert!(window.may_write());
}

// --------------------------------------------- the system document (B)

/// Every system-document write of a Viewer refuses before it changes
/// anything, and nothing is created or buffered.
#[test]
fn a_viewer_cannot_change_the_workspace_system_document() {
    let f = Fixture::new();
    let mut owner = f.open(f.shared).unwrap();
    let made = owner.create_list_under(None, "Owner list", None);
    assert!(made.is_some());
    wait_for("the owner's list to settle", || {
        owner.tick();
        owner.owed() == 0
            && owner.lists_snapshot().len() == 1
            && f.store_system()
                .is_some_and(|(_, doc)| doc.lists().iter().any(|list| list.name == "Owner list"))
    });
    drop(owner);
    assert_no_outbox(&f.root(), f.shared);

    let (viewer, _) = f.member(Role::Viewer);
    f.act_as(viewer);
    let mut window = f.open(f.shared).unwrap();
    assert_eq!(window.shared().unwrap().state, SharedState::ReadOnly);
    assert!(within(&mut window, Duration::from_secs(10), |w| w
        .lists_snapshot()
        .len()
        == 1));
    let list = window.lists_snapshot()[0].id;
    assert_eq!(window.create_list_under(None, "Viewer list", None), None);
    assert_eq!(window.create_tag("viewer-tag"), None);
    assert!(!window.rename_list(list, "Renamed by a viewer"));
    assert!(!window.set_list_color(list, Some("red")));
    assert!(!window.set_list_order(list, Some(3)));
    assert!(!window.delete_list(list));
    assert!(!window.add_workspace_dictionary_word("en", "viewerword"));
    let _ = within(&mut window, Duration::from_secs(1), |_| false);
    let lists = window.lists_snapshot();
    assert_eq!(lists.len(), 1);
    assert_eq!(lists[0].name, "Owner list");
    assert!(window.tags_snapshot().is_empty());
    assert!(window.workspace_dictionary().is_empty());
    window.save();
    assert_no_outbox(&f.root(), f.shared);
}

// ------------------------------------------------- retained startup coverage

#[cfg(feature = "test-support")]
#[test]
#[ignore = "native isolated retained-artifact startup coverage proof"]
fn an_already_covered_native_branch_is_observed_without_registration_or_redelivery() {
    use koru_store_core::local_pending::{
        LocalPendingBranchId, LocalPendingRegistration, LocalPendingResourceKind,
    };
    use koru_workspace::store::revisions::{self, shared};
    let f = Fixture::new();
    seed_shared_page(&f);
    let bytes = f.client().snapshot(f.shared, f.page).unwrap();
    let doc = loro::LoroDoc::new();
    doc.import(&bytes).unwrap();
    let basis = f
        .client()
        .manifest_ref(f.shared)
        .unwrap()
        .sharing
        .unwrap()
        .publication_basis
        .unwrap();
    let branch = LocalPendingBranchId::new();
    let record = shared::Record {
        format: shared::FORMAT,
        workspace: f.shared,
        registration: LocalPendingRegistration {
            branch_id: branch,
            document: f.page,
            kind: LocalPendingResourceKind::Content,
            basis: Some(basis),
            observed_held: false,
        },
        version: doc.oplog_vv().encode(),
        blobs: Vec::new(),
        page: None,
    };
    let directory = shared::document_dir(Some(&f.root()), f.shared, f.page)
        .unwrap()
        .join(branch.to_storage());
    let name = revisions::RevisionName {
        replica: doc.peer_id(),
        rev: 1,
    };
    record
        .writer(
            &directory,
            name,
            "coverage-proof",
            bytes.clone(),
            Vec::new(),
        )
        .run(&mut revisions::DiskFs)
        .unwrap();
    let record_bytes = std::fs::read(directory.join(name.record_name())).unwrap();
    let log = &f.server.as_ref().unwrap().observed;
    log.lock().unwrap().paths.clear();
    let mut window = f.open_native(f.shared).unwrap();
    let path = format!(
        "/v1/workspaces/{}/snapshot/{}",
        f.shared.to_storage(),
        f.page.to_storage()
    );
    wait_for(
        "the retained branch's read-only coverage observation to finish",
        || {
            window.tick();
            log.lock().unwrap().paths.contains(&path) && window.next_due().is_none()
        },
    );
    assert_eq!(window.unconfirmed().documents, 0);
    assert!(
        !log.lock().unwrap().branches.contains(&branch),
        "covered work was registered instead of observed read-only"
    );
    assert_eq!(
        std::fs::read(directory.join(name.record_name())).unwrap(),
        record_bytes
    );
    assert_eq!(
        std::fs::read(directory.join(name.dir_name()).join(revisions::UPDATES)).unwrap(),
        bytes
    );
}

// ------------------------------------------------- lenient reading (D)

#[cfg(feature = "test-support")]
#[test]
#[ignore = "native isolated held Manifest rename, restore and reopen proof"]
fn a_native_manifest_retains_a_refused_rename_without_replaying_it_on_reopen() {
    use koru_workspace::store::revisions::{self, shared};
    let f = Fixture::new();
    seed_shared_page(&f);
    let (editor, grant) = f.member(Role::Editor);
    f.act_as(editor);
    let mut window = f.open_native(f.shared).unwrap();
    window
        .rename_document(koru(f.page), "accepted manifest name")
        .unwrap();
    wait_for("the accepted manifest baseline", || {
        window.tick();
        f.client()
            .documents(f.shared)
            .unwrap()
            .iter()
            .any(|entry| entry.id == f.page && entry.title == "accepted manifest name")
    });
    let removed = remove_editor(&f, editor, grant);
    window
        .rename_document(koru(f.page), "refused manifest name")
        .unwrap();
    window.save();
    wait_for("durable held manifest source", || {
        window.tick();
        window.save();
        matches!(window.shared().unwrap().state, SharedState::Refused { .. })
            && !window.is_preserving()
            && window.unconfirmed().not_buffered.is_none()
    });
    let manifest = f.manifest_id(f.shared);
    let directory = shared::document_dir(Some(&f.root()), f.shared, manifest).unwrap();
    let mut held = false;
    for branch in std::fs::read_dir(&directory).unwrap() {
        let path = branch.unwrap().path();
        if !path.is_dir() {
            continue;
        }
        for source in revisions::discover_records::<shared::Record>(&revisions::DiskFs, &path)
            .unwrap()
            .complete
        {
            if !source.record.registration.observed_held {
                continue;
            }
            assert_eq!(
                source.record.registration.kind,
                koru_store_core::local_pending::LocalPendingResourceKind::Manifest
            );
            let bytes = std::fs::read(source.dir.join(revisions::UPDATES)).unwrap();
            held |= Manifest::from_snapshot(&bytes)
                .unwrap()
                .entries()
                .iter()
                .any(|entry| entry.id == f.page && entry.title == "refused manifest name");
        }
    }
    assert!(
        held,
        "the refused manifest revision was not retained exactly"
    );
    let originals = native_pending_files(&directory);
    regrant_editor(&f, editor, grant, removed);
    wait_for("accepted manifest restore before new writes", || {
        window.tick();
        window.may_write()
            && window
                .entries()
                .iter()
                .any(|entry| entry.id == koru(f.page) && entry.title == "accepted manifest name")
    });
    assert!(
        !window
            .entries()
            .iter()
            .any(|entry| entry.title == "refused manifest name")
    );
    window
        .rename_document(koru(f.page), "authorized manifest name")
        .unwrap();
    wait_for("the new manifest write to reach Store", || {
        window.tick();
        f.client()
            .documents(f.shared)
            .unwrap()
            .iter()
            .any(|entry| entry.id == f.page && entry.title == "authorized manifest name")
    });
    drop(window);
    let mut reopened = f.open_native(f.shared).unwrap();
    wait_for("reopened manifest retained-branch observations", || {
        reopened.tick();
        !reopened.is_preserving() && reopened.next_due().is_none()
    });
    assert!(
        reopened
            .entries()
            .iter()
            .any(|entry| entry.id == koru(f.page) && entry.title == "authorized manifest name")
    );
    assert!(
        !f.store_manifest(f.shared)
            .entries()
            .iter()
            .any(|entry| entry.title == "refused manifest name")
    );
    for (path, bytes) in originals {
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
}

#[cfg(feature = "test-support")]
fn native_pending_files(directory: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files.extend(native_pending_files(&path));
        } else if !path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with(".part")
        {
            files.push((path.clone(), std::fs::read(path).unwrap()));
        }
    }
    files
}

#[cfg(feature = "test-support")]
fn remove_editor(f: &Fixture, editor: ProfileId, grant: FactId) -> FactId {
    let fact = f.sign(
        &[grant],
        Action::Remove {
            target: editor,
            expected: Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(grant),
            },
        },
    );
    let id = fact.id().unwrap();
    f.state
        .store
        .lock()
        .unwrap()
        .apply_governance_fact(&fact, f.keys.as_ref(), at())
        .unwrap();
    id
}

#[cfg(feature = "test-support")]
fn regrant_editor(f: &Fixture, editor: ProfileId, grant: FactId, removed: FactId) {
    let fact = f.sign(
        &[removed],
        Action::Grant {
            target: editor,
            expected: Some(Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(removed),
            }),
            role: Role::Editor,
            pin: Some(reference(editor, [2; 16]).id().unwrap()),
        },
    );
    f.state
        .store
        .lock()
        .unwrap()
        .apply_governance_grant(&fact, &reference(editor, [2; 16]), f.keys.as_ref(), at())
        .unwrap();
}

#[cfg(feature = "test-support")]
#[test]
#[ignore = "native isolated page seed S1 retry, S2 recovery and refused reopen proof"]
fn a_native_page_retries_exact_s1_after_s2_and_keeps_refused_work_out_of_reopen() {
    use koru_workspace::pages::PagePhase;
    use koru_workspace::store::revisions::{self, shared};
    let f = Fixture::new();
    let mut owner = f.open_native(f.shared).unwrap();
    let list = owner
        .create_list_under(None, "first page title", None)
        .unwrap()
        .id();
    wait_for("accepted page list", || {
        owner.tick();
        f.store_system()
            .is_some_and(|(_, doc)| doc.lists().iter().any(|row| row.id == list))
    });
    drop(owner);
    let (editor, grant) = f.member(Role::Editor);
    f.act_as(editor);
    let mut window = f.open_native(f.shared).unwrap();
    let page = koru_core::ids::PageKey::List(list);
    let mut state = None;
    wait_for("the Editor's pre-edit page owner", || {
        window.tick();
        state = window.ensure_page(page);
        state.is_some()
    });
    let document = state.unwrap().document;
    let stored = koru_store_core::DocumentId::from_uuid(document.as_uuid());
    let server = f.server.as_ref().unwrap();
    server.observed.lock().unwrap().seeds.clear();
    server
        .refuse_seed
        .store(true, std::sync::atomic::Ordering::SeqCst);
    window.open_document(document).unwrap();
    window
        .ws
        .set_text(
            koru_core::schema::genesis_seed_id(document),
            "first S1 page text",
        )
        .unwrap();
    window.save();
    wait_for(
        "the first HTTP seed attempt to fail after durable S1 selection",
        || {
            window.tick();
            !server.observed.lock().unwrap().seeds.is_empty()
                && window
                    .ensure_page(page)
                    .is_some_and(|state| matches!(state.phase, PagePhase::Failed { .. }))
        },
    );
    let first = server.observed.lock().unwrap().seeds[0].clone();
    let request: koru_store_wire::SeedDocumentWithCandidateRequest =
        serde_json::from_slice(&first).unwrap();
    assert_eq!(request.candidate, stored);
    assert_eq!(
        request
            .publication
            .as_ref()
            .unwrap()
            .basis
            .membership
            .generation,
        Generation::Granted(grant)
    );
    window
        .ws
        .set_text(
            koru_core::schema::genesis_seed_id(document),
            "second S2 page text",
        )
        .unwrap();
    assert!(window.rename_list(list, "renamed after S1"));
    window.save();
    let directory = shared::document_dir(Some(&f.root()), f.shared, stored).unwrap();
    wait_for("a distinct durable S2 page capture", || {
        window.tick();
        window.save();
        if window.is_preserving() {
            return false;
        }
        let Ok(branches) = std::fs::read_dir(&directory) else {
            return false;
        };
        branches
            .filter_map(|branch| branch.ok())
            .filter(|entry| entry.path().is_dir())
            .any(|branch| {
                revisions::discover_records::<shared::Record>(&revisions::DiskFs, &branch.path())
                    .unwrap()
                    .complete
                    .len()
                    >= 2
            })
    });
    let mut originals = native_pending_files(&directory);
    assert!(!originals.is_empty());
    drop(window);
    server
        .refuse_seed
        .store(false, std::sync::atomic::Ordering::SeqCst);
    server
        .lose_seed_reply
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let mut uncertain = f.open_native(f.shared).unwrap();
    wait_for(
        "the exact S1 retry to commit before its reply is delivered",
        || {
            uncertain.tick();
            server
                .seed_committed
                .load(std::sync::atomic::Ordering::SeqCst)
                && f.client()
                    .snapshot(f.shared, stored)
                    .ok()
                    .and_then(|bytes| WorkspaceDoc::from_snapshot(&bytes).ok())
                    .is_some_and(|doc| texts(&doc).iter().any(|text| text == "first S1 page text"))
        },
    );
    let creation_attempts = server.observed.lock().unwrap().seeds.len();
    drop(uncertain);
    server
        .lose_seed_reply
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let mut window = f.open_native(f.shared).unwrap();
    wait_for(
        "original branch S1 seed and later S2 delivery after reopen",
        || {
            window.tick();
            f.client()
                .snapshot(f.shared, stored)
                .ok()
                .and_then(|bytes| WorkspaceDoc::from_snapshot(&bytes).ok())
                .is_some_and(|doc| texts(&doc).iter().any(|text| text == "second S2 page text"))
        },
    );
    let retries = server.observed.lock().unwrap().seeds.clone();
    assert_eq!(
        retries.len(),
        creation_attempts,
        "a listed candidate was reseeded instead of reconnecting its original branch"
    );
    assert!(
        retries.len() >= 2,
        "the restarted queue never retried the original raw request"
    );
    for retry in retries {
        assert_eq!(
            retry, first,
            "S2 or the renamed list replaced the immutable S1 request"
        );
    }
    wait_for("listed page attachment to its independent owner", || {
        window.tick();
        window
            .ensure_page(page)
            .is_some_and(|state| state.phase == PagePhase::Ready)
    });
    window.open_document(document).unwrap();
    let removed = remove_editor(&f, editor, grant);
    window
        .ws
        .set_text(
            koru_core::schema::genesis_seed_id(document),
            "refused page work",
        )
        .unwrap();
    window.save();
    wait_for("durable refused page source", || {
        window.tick();
        window.save();
        matches!(window.shared().unwrap().state, SharedState::Refused { .. })
            && !window.is_preserving()
            && window.unconfirmed().not_buffered.is_none()
    });
    let mut saw_refused = false;
    for branch in std::fs::read_dir(&directory).unwrap() {
        let branch = branch.unwrap().path();
        if !branch.is_dir() {
            continue;
        }
        for source in revisions::discover_records::<shared::Record>(&revisions::DiskFs, &branch)
            .unwrap()
            .complete
        {
            if !source.record.registration.observed_held {
                continue;
            }
            let bytes = std::fs::read(source.dir.join(revisions::UPDATES)).unwrap();
            if texts(&WorkspaceDoc::from_snapshot(&bytes).unwrap())
                .iter()
                .any(|text| text == "refused page work")
            {
                saw_refused = true;
            }
        }
    }
    assert!(saw_refused, "no exact held page source was retained");
    originals.extend(native_pending_files(&directory));
    regrant_editor(&f, editor, grant, removed);
    wait_for("accepted page restore after regrant", || {
        window.tick();
        window.may_edit(document)
            && texts(&window.ws)
                .iter()
                .any(|text| text == "second S2 page text")
    });
    assert!(
        !texts(&window.ws)
            .iter()
            .any(|text| text == "refused page work")
    );
    window
        .ws
        .set_text(
            koru_core::schema::genesis_seed_id(document),
            "authorized page after regrant",
        )
        .unwrap();
    assert!(reaches_store(
        &f,
        &mut window,
        f.shared,
        stored,
        "authorized page after regrant"
    ));
    drop(window);
    let mut reopened = f.open_native(f.shared).unwrap();
    reopened.open_document(document).unwrap();
    wait_for("reopened page retained-branch observations", || {
        reopened.tick();
        !reopened.is_preserving() && reopened.next_due().is_none()
    });
    assert!(
        !texts(&reopened.ws)
            .iter()
            .any(|text| text == "refused page work")
    );
    let accepted =
        WorkspaceDoc::from_snapshot(&f.client().snapshot(f.shared, stored).unwrap()).unwrap();
    assert!(
        !texts(&accepted)
            .iter()
            .any(|text| text == "refused page work")
    );
    for (path, bytes) in originals {
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
}

#[cfg(feature = "test-support")]
#[test]
#[ignore = "native isolated unavailable shared blob read and safe retention proof"]
fn native_unavailable_shared_blob_reads_preserve_owned_copies_without_refusal_or_upload() {
    use koru_store_core::local_pending::{
        LocalPendingBranchId, LocalPendingRegistration, LocalPendingResourceKind,
    };
    use koru_workspace::store::revisions::{self, shared};
    let mut f = Fixture::new();
    f.enable_native_scoped_blobs();
    seed_shared_page(&f);
    let bytes = f.client().snapshot(f.shared, f.page).unwrap();
    let doc = loro::LoroDoc::new();
    doc.import(&bytes).unwrap();
    let basis = f
        .client()
        .manifest_ref(f.shared)
        .unwrap()
        .sharing
        .unwrap()
        .publication_basis
        .unwrap();
    let branch = LocalPendingBranchId::new();
    let copy = b"exact original owned-copy bytes".to_vec();
    // These arbitrary bytes are not a sealed attachment of the source page.
    // A private copy grants no shared-resource access; the legacy shared blob
    // read API remains deliberately closed in this prerequisite.
    f.client()
        .put_blob(f.private, copy.clone(), "application/octet-stream", None)
        .unwrap();
    let copy_hash =
        koru_store_core::BlobHash::from_digest("b3", &koru_store_core::checksum(&copy)).unwrap();
    assert_eq!(
        f.client()
            .store()
            .shared_blob_presence(f.shared, f.page, &copy_hash)
            .unwrap_err()
            .code(),
        Code::Forbidden,
        "the actual scoped reader must refuse this ungranted resource/hash, despite private bytes being present"
    );
    let record = shared::Record {
        format: shared::FORMAT,
        workspace: f.shared,
        registration: LocalPendingRegistration {
            branch_id: branch,
            document: f.page,
            kind: LocalPendingResourceKind::Content,
            basis: Some(basis),
            observed_held: false,
        },
        version: doc.oplog_vv().encode(),
        blobs: vec!["owned-copy".into()],
        page: None,
    };
    let directory = shared::document_dir(Some(&f.root()), f.shared, f.page)
        .unwrap()
        .join(branch.to_storage());
    let name = revisions::RevisionName {
        replica: doc.peer_id(),
        rev: 1,
    };
    record
        .writer(
            &directory,
            name,
            "owned-copy-proof",
            bytes.clone(),
            vec![("owned-copy".into(), copy.clone())],
        )
        .run(&mut revisions::DiskFs)
        .unwrap();
    let record_path = directory.join(name.record_name());
    let record_bytes = std::fs::read(&record_path).unwrap();
    let mut window = f.open_native(f.shared).unwrap();
    let diagnostic_at = Instant::now() + Duration::from_secs(25);
    let mut diagnosed = false;
    let range_path = format!("/v1/workspaces/{}/blobs/{copy_hash}", f.shared.to_storage());
    wait_for(
        "unavailable original-resource range with safe retained coverage",
        || {
            window.tick();
            if !diagnosed && Instant::now() >= diagnostic_at {
                diagnosed = true;
                eprintln!(
                    "Q48 scoped negative pending={:?} preserving={} due={:?} trouble={:?}",
                    window.unconfirmed(),
                    window.is_preserving(),
                    window.next_due(),
                    window.store_trouble().map(|trouble| trouble.message),
                );
                eprintln!(
                    "Q48 scoped negative HTTP paths={:?}",
                    f.server.as_ref().unwrap().observed.lock().unwrap().paths,
                );
            }
            f.server
                .as_ref()
                .unwrap()
                .observed
                .lock()
                .unwrap()
                .blob_results
                .contains(&(range_path.clone(), f.page, 0, copy.len(), 403))
                && window.unconfirmed().documents == 1
                && !window.is_preserving()
        },
    );
    assert_eq!(window.unconfirmed().documents, 1);
    eprintln!(
        "Q48-OWNED not_buffered={:?} trouble={:?}",
        window.unconfirmed().not_buffered,
        window.store_trouble().map(|trouble| trouble.message)
    );
    assert!(window.unconfirmed().not_buffered.is_none());
    assert!(
        !f.server
            .as_ref()
            .unwrap()
            .observed
            .lock()
            .unwrap()
            .branches
            .contains(&branch)
    );
    assert!(
        !shared::Record::decode(&std::fs::read(&record_path).unwrap())
            .unwrap()
            .registration
            .observed_held,
        "missing coverage is not membership denial"
    );
    drop(window);
    f.server
        .as_ref()
        .unwrap()
        .observed
        .lock()
        .unwrap()
        .blob_results
        .clear();
    let mut reopened = f.open_native(f.shared).unwrap();
    wait_for("safe unavailable scoped coverage after reopen", || {
        reopened.tick();
        f.server
            .as_ref()
            .unwrap()
            .observed
            .lock()
            .unwrap()
            .blob_results
            .contains(&(range_path.clone(), f.page, 0, copy.len(), 403))
            && reopened.unconfirmed().documents == 1
            && !reopened.is_preserving()
    });
    assert_eq!(reopened.unconfirmed().documents, 1);
    assert!(reopened.unconfirmed().not_buffered.is_none());
    let upload = format!("/v1/workspaces/{}/blobs", f.shared.to_storage());
    assert!(
        !f.server
            .as_ref()
            .unwrap()
            .observed
            .lock()
            .unwrap()
            .paths
            .contains(&upload),
        "recovery tried an implicit blob upload"
    );
    assert!(
        !f.server
            .as_ref()
            .unwrap()
            .observed
            .lock()
            .unwrap()
            .branches
            .contains(&branch)
    );
    assert_eq!(std::fs::read(&record_path).unwrap(), record_bytes);
    assert_eq!(
        std::fs::read(directory.join(name.dir_name()).join(revisions::UPDATES)).unwrap(),
        bytes
    );
    assert_eq!(
        std::fs::read(directory.join(name.dir_name()).join("owned-copy.blob")).unwrap(),
        copy
    );
}

#[cfg(feature = "test-support")]
#[test]
#[ignore = "isolated native eligible object medium, scoped SDK, Q48 full coverage and reopen"]
fn native_scoped_blob_ranges_cover_only_the_original_eligible_resource_without_retiring_files() {
    use koru_store_core::local_pending::{
        LocalPendingBranchId, LocalPendingRegistration, LocalPendingResourceKind,
    };
    use koru_workspace::store::revisions::{self, shared};
    let copy: Vec<u8> = (0..koru_store_core::shared_blobs::MAX_RANGE * 2 + 17)
        .map(|index| (index % 251) as u8)
        .collect();
    let mut f = Fixture::with_attachment(Some(&copy));
    f.enable_native_scoped_blobs();
    let hash =
        koru_store_core::BlobHash::from_digest("b3", &koru_store_core::checksum(&copy)).unwrap();
    let client = f.client();
    let ungranted = client
        .documents(f.shared)
        .unwrap()
        .into_iter()
        .find(|entry| entry.title == "No attachment")
        .unwrap()
        .id;
    assert!(
        client
            .store()
            .shared_blob_presence(f.shared, f.page, &hash)
            .unwrap()
    );
    assert_eq!(
        client
            .store()
            .shared_blob_range(f.shared, f.page, &hash, 7, 19)
            .unwrap(),
        copy[7..26]
    );
    assert_eq!(
        client
            .store()
            .shared_blob_presence(f.shared, ungranted, &hash)
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
    assert_eq!(
        client
            .store()
            .shared_blob_range(f.private, f.private_page, &hash, 0, 1)
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
    let bytes = client.snapshot(f.shared, f.page).unwrap();
    let doc = loro::LoroDoc::new();
    doc.import(&bytes).unwrap();
    let basis = client
        .manifest_ref(f.shared)
        .unwrap()
        .sharing
        .unwrap()
        .publication_basis
        .unwrap();
    let branch = LocalPendingBranchId::new();
    let record = shared::Record {
        format: shared::FORMAT,
        workspace: f.shared,
        registration: LocalPendingRegistration {
            branch_id: branch,
            document: f.page,
            kind: LocalPendingResourceKind::Content,
            basis: Some(basis),
            observed_held: false,
        },
        version: doc.oplog_vv().encode(),
        blobs: vec!["owned-copy".into()],
        page: None,
    };
    let directory = shared::document_dir(Some(&f.root()), f.shared, f.page)
        .unwrap()
        .join(branch.to_storage());
    let name = revisions::RevisionName {
        replica: doc.peer_id(),
        rev: 1,
    };
    record
        .writer(
            &directory,
            name,
            "eligible-owned-copy",
            bytes.clone(),
            vec![("owned-copy".into(), copy.clone())],
        )
        .run(&mut revisions::DiskFs)
        .unwrap();
    let originals = [
        directory.join(name.record_name()),
        directory.join(name.dir_name()).join(revisions::UPDATES),
        directory.join(name.dir_name()).join("owned-copy.blob"),
    ]
    .into_iter()
    .map(|path| {
        let bytes = std::fs::read(&path).unwrap();
        (path, bytes)
    })
    .collect::<Vec<_>>();
    drop(client);
    for restart in [false, true] {
        if restart {
            f.restart();
        }
        let mut window = f.open_native(f.shared).unwrap();
        let diagnostic_at = Instant::now() + Duration::from_secs(25);
        let mut diagnosed = false;
        wait_for(
            "full original eligible blob coverage through exact bounded ranges and EOF",
            || {
                window.tick();
                if !diagnosed && Instant::now() >= diagnostic_at {
                    diagnosed = true;
                    eprintln!(
                        "Q48 scoped positive restart={restart} pending={:?} preserving={} due={:?} trouble={:?}",
                        window.unconfirmed(),
                        window.is_preserving(),
                        window.next_due(),
                        window.store_trouble().map(|trouble| trouble.message),
                    );
                    eprintln!(
                        "Q48 scoped positive HTTP paths={:?}",
                        f.server.as_ref().unwrap().observed.lock().unwrap().paths,
                    );
                }
                let path = format!("/v1/workspaces/{}/blobs/{hash}", f.shared.to_storage());
                let ranges = &f
                    .server
                    .as_ref()
                    .unwrap()
                    .observed
                    .lock()
                    .unwrap()
                    .blob_results;
                let limit = koru_store_core::shared_blobs::MAX_RANGE;
                let complete_reads = [
                    (0, limit),
                    (limit as u64, limit),
                    ((limit * 2) as u64, 17),
                    (copy.len() as u64, 1),
                ]
                .into_iter()
                .all(|(offset, length)| {
                    ranges.contains(&(path.clone(), f.page, offset, length, 200))
                });
                complete_reads && window.unconfirmed().documents == 0 && !window.is_preserving()
            },
        );
        eprintln!(
            "Q48 before full Manifest settlement restart={restart} pending={:?} preserving={} trouble={:?}",
            window.unconfirmed(),
            window.is_preserving(),
            window.store_trouble().map(|trouble| trouble.message),
        );
        // The global saving projection includes the newly joined Manifest,
        // independently of the artifact coverage completed above. Wait for
        // that actual obligation before asserting global safety/retention.
        wait_for(
            "full shared Manifest and retained-artifact settlement",
            || {
                window.tick();
                let pending = window.unconfirmed();
                !pending.document_list
                    && pending.documents == 0
                    && pending.not_buffered.is_none()
                    && !window.is_preserving()
                    && window.next_due().is_none()
            },
        );
        assert!(window.unconfirmed().not_buffered.is_none());
        assert!(
            !f.server
                .as_ref()
                .unwrap()
                .observed
                .lock()
                .unwrap()
                .branches
                .contains(&branch),
            "covered artifacts must not be registered/redelivered"
        );
        let upload = format!("/v1/workspaces/{}/blobs", f.shared.to_storage());
        assert!(
            !f.server
                .as_ref()
                .unwrap()
                .observed
                .lock()
                .unwrap()
                .paths
                .contains(&upload)
        );
        for (path, bytes) in &originals {
            assert_eq!(std::fs::read(path).unwrap(), *bytes);
        }
        drop(window);
    }
}

#[cfg(feature = "test-support")]
#[test]
#[ignore = "isolated native System branch preservation and reopen proof"]
fn a_native_system_branch_is_preserved_after_refusal_without_rebasing_on_regrant() {
    let f = Fixture::new();
    let mut owner = f.open_native(f.shared).unwrap();
    assert!(
        owner
            .create_list_under(None, "accepted list", None)
            .is_some()
    );
    wait_for("the original System candidate seed to reach Store", || {
        owner.tick();
        f.store_system()
            .is_some_and(|(_, doc)| doc.lists().iter().any(|list| list.name == "accepted list"))
    });
    let system_id = f.store_system().unwrap().0;
    let mut accepted_import = koru_workspace::system::ImportSystemSession::open_with_recovery(
        koru_channel::segment(),
        Some(&f.root()),
        f.shared,
        owner.import_recovery(),
    )
    .unwrap();
    let mut imported =
        koru_core::system::SystemDoc::from_snapshot(&accepted_import.snapshot().unwrap().unwrap())
            .unwrap();
    imported.create_tag("accepted import", None, 1).unwrap();
    accepted_import
        .publish_staged(&imported.export_snapshot().unwrap(), false)
        .expect("shared import success requires actual accepted VV");
    assert!(
        f.store_system()
            .unwrap()
            .1
            .tags()
            .iter()
            .any(|tag| tag.name == "accepted import")
    );
    drop(accepted_import);
    drop(owner);
    let (editor, grant) = f.member(Role::Editor);
    f.act_as(editor);
    let mut window = f.open_native(f.shared).unwrap();
    wait_for("the Editor's accepted System replica", || {
        window.tick();
        window
            .lists_snapshot()
            .iter()
            .any(|list| list.name == "accepted list")
    });
    let mut refused_import = koru_workspace::system::ImportSystemSession::open_with_recovery(
        koru_channel::segment(),
        Some(&f.root()),
        f.shared,
        window.import_recovery(),
    )
    .unwrap();
    let mut staged_import =
        koru_core::system::SystemDoc::from_snapshot(&refused_import.snapshot().unwrap().unwrap())
            .unwrap();
    staged_import.create_tag("refused import", None, 2).unwrap();
    let removal = f.sign(
        &[grant],
        Action::Remove {
            target: editor,
            expected: Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(grant),
            },
        },
    );
    let removed = removal.id().unwrap();
    f.state
        .store
        .lock()
        .unwrap()
        .apply_governance_fact(&removal, f.keys.as_ref(), at())
        .unwrap();
    let refusal = refused_import
        .publish_staged(&staged_import.export_snapshot().unwrap(), false)
        .unwrap_err();
    assert!(refusal.contains("retained on this computer"), "{refusal}");
    drop(refused_import);
    assert!(window.create_tag("refused System work").is_some());
    window.save();
    wait_for("durable refused System work", || {
        window.tick();
        window.save();
        matches!(window.shared().unwrap().state, SharedState::Refused { .. })
            && !window.is_preserving()
            && window.unconfirmed().not_buffered.is_none()
    });
    let directory = koru_workspace::store::revisions::shared::document_dir(
        Some(&f.root()),
        f.shared,
        system_id,
    )
    .unwrap();
    let mut originals = Vec::new();
    let mut retained_import = false;
    for branch in std::fs::read_dir(&directory).unwrap() {
        let path = branch.unwrap().path();
        if !path.is_dir() {
            continue;
        }
        let found = koru_workspace::store::revisions::discover_records::<
            koru_workspace::store::revisions::shared::Record,
        >(&koru_workspace::store::revisions::DiskFs, &path)
        .unwrap();
        for revision in found.complete {
            if !revision.record.registration.observed_held {
                continue;
            }
            let payload = revision.dir.join(koru_workspace::store::revisions::UPDATES);
            let bytes = std::fs::read(&payload).unwrap();
            let doc = koru_core::system::SystemDoc::from_snapshot(&bytes).unwrap();
            retained_import |= doc.tags().iter().any(|tag| tag.name == "refused import");
            if doc
                .tags()
                .iter()
                .any(|tag| tag.name == "refused System work" || tag.name == "refused import")
            {
                assert_eq!(
                    revision
                        .record
                        .registration
                        .basis
                        .as_ref()
                        .unwrap()
                        .membership
                        .generation,
                    Generation::Granted(grant)
                );
                originals.push((
                    revision.record_path.clone(),
                    std::fs::read(&revision.record_path).unwrap(),
                ));
                originals.push((payload, bytes));
            }
        }
    }
    assert!(
        !originals.is_empty(),
        "the exact refused System source was not retained"
    );
    assert!(
        retained_import,
        "the refused import has no exact retained original source"
    );
    let regrant = f.sign(
        &[removed],
        Action::Grant {
            target: editor,
            expected: Some(Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(removed),
            }),
            role: Role::Editor,
            pin: Some(reference(editor, [2; 16]).id().unwrap()),
        },
    );
    f.state
        .store
        .lock()
        .unwrap()
        .apply_governance_grant(&regrant, &reference(editor, [2; 16]), f.keys.as_ref(), at())
        .unwrap();
    wait_for("a fresh accepted System replica after regrant", || {
        window.tick();
        window.shared().unwrap().state == SharedState::Writable
            && window
                .lists_snapshot()
                .iter()
                .any(|list| list.name == "accepted list")
            && !window
                .tags_snapshot()
                .iter()
                .any(|tag| tag.name == "refused System work")
    });
    assert!(window.create_tag("accepted after regrant").is_some());
    wait_for("the new authorized System edit", || {
        window.tick();
        f.store_system().is_some_and(|(_, doc)| {
            doc.tags()
                .iter()
                .any(|tag| tag.name == "accepted after regrant")
        })
    });
    drop(window);
    let mut reopened = f.open_native(f.shared).unwrap();
    wait_for("the reopened accepted System document", || {
        reopened.tick();
        reopened
            .tags_snapshot()
            .iter()
            .any(|tag| tag.name == "accepted after regrant")
    });
    assert!(
        !reopened
            .tags_snapshot()
            .iter()
            .any(|tag| tag.name == "refused System work" || tag.name == "refused import")
    );
    assert!(
        !f.store_system()
            .unwrap()
            .1
            .tags()
            .iter()
            .any(|tag| tag.name == "refused System work" || tag.name == "refused import")
    );
    for (path, bytes) in originals {
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }
}

/// A newer Store stating a role or a statement this build cannot read does
/// not make the manifest answer unreadable: the workspace reads as shared
/// and read-only.
#[test]
fn an_unknown_role_or_unreadable_statement_still_reads_the_manifest() {
    let document = DocumentId::new();
    let id = serde_json::to_string(&document).unwrap();
    let governance = serde_json::to_string(&DocumentId::new()).unwrap();
    let unknown_role = format!(
        "{{\"document\":{id},\"sharing\":{{\"governance\":{governance},\"genesis\":\"{}\",\
         \"role\":\"commenter\",\"may_write\":true}}}}",
        "ab".repeat(32)
    );
    let parsed: koru_api_client::ManifestRef = serde_json::from_str(&unknown_role).unwrap();
    assert_eq!(parsed.document, document);
    let stated = parsed.sharing.unwrap();
    assert_eq!(stated.role, MemberRole::Unknown);

    let unreadable = format!("{{\"document\":{id},\"sharing\":{{\"level\":7}}}}");
    let parsed: koru_api_client::ManifestRef = serde_json::from_str(&unreadable).unwrap();
    assert_eq!(parsed.document, document);
    let stated = parsed.sharing.unwrap();
    assert_eq!(stated.role, MemberRole::Unknown);
    assert!(!stated.may_write);
    assert!(stated.genesis_id().is_none());

    // And a real shared manifest, adopted under either, is read-only.
    let f = Fixture::new();
    let client = f.client();
    let reference = client.manifest_ref(f.shared).unwrap();
    let snapshot = client.snapshot(f.shared, reference.document).unwrap();
    let mut known = reference.sharing.unwrap();
    known.role = MemberRole::Unknown;
    let mut manifest = Manifest::from_snapshot(&snapshot).unwrap();
    assert_eq!(
        adopt(&mut manifest, Some(&known)).unwrap().state,
        SharedState::ReadOnly
    );
    let mut manifest = Manifest::from_snapshot(&snapshot).unwrap();
    assert_eq!(
        adopt(&mut manifest, Some(&SharedStanding::unreadable()))
            .unwrap()
            .state,
        SharedState::IdentityMismatch
    );
    // The id-only reader every caller uses still answers.
    assert_eq!(client.manifest(f.shared).unwrap(), reference.document);
}

// ------------------------------------------ the event loop (E) and timing

/// A Viewer's keystroke is refused by the replica itself, and the turn after
/// it does no network work: measured on a 3,000-paragraph page.
#[test]
fn a_viewers_keystroke_is_refused_at_the_source_and_the_turn_stays_cheap() {
    let f = Fixture::new();
    let mut owner = f.open(f.shared).unwrap();
    owner.open_document(koru(f.page)).unwrap();
    let root = koru_workspace::document_root(&owner.ws).unwrap();
    let line = "The quick brown fox jumps over the lazy dog, again and again. ".repeat(2);
    for i in 0..3000 {
        owner
            .ws
            .insert(
                Parent::Node(root),
                Node::paragraph(&format!("{i} {line}")).unwrap(),
            )
            .unwrap();
    }
    settle(&mut owner);
    drop(owner);
    let snapshot_bytes = f
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .snapshot(f.shared, f.page)
        .unwrap()
        .len();

    let (viewer, _) = f.member(Role::Viewer);
    f.act_as(viewer);
    let mut window = f.open(f.shared).unwrap();
    window.open_document(koru(f.page)).unwrap();
    let quiet = Instant::now();
    for _ in 0..20 {
        window.tick();
    }
    let quiet = quiet.elapsed() / 20;
    let mut worst = Duration::ZERO;
    let mut total = Duration::ZERO;
    for i in 0..20 {
        let root = koru_workspace::document_root(&window.ws).unwrap();
        let started = Instant::now();
        let refused = window
            .ws
            .insert(
                Parent::Node(root),
                Node::paragraph(&format!("k{i}")).unwrap(),
            )
            .is_err();
        window.tick();
        let took = started.elapsed();
        assert!(refused, "keystroke {i} reached the replica");
        worst = worst.max(took);
        total += took;
    }
    eprintln!(
        "W5A-TIMING snapshot_bytes={snapshot_bytes} quiet_tick={quiet:?} \
         keystroke_and_tick_mean={:?} keystroke_and_tick_worst={worst:?}",
        total / 20
    );
    assert!(
        worst < Duration::from_millis(16),
        "one refused keystroke and its turn took {worst:?} (quiet turn {quiet:?})"
    );
}

// ---------------------------------------------- whose standing is stated

/// A credential without the edit scope is told its effective standing: the
/// member's role, and no write permission it could not use.
#[test]
fn a_credential_without_the_edit_scope_is_told_it_may_not_write() {
    let f = Fixture::new();
    let mut request = axum::http::Request::builder()
        .method("GET")
        .uri(format!("/v1/workspaces/{}/manifest", f.shared.to_storage()))
        .body(axum::body::Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(koru_store_api::auth::Caller {
            scopes: vec![Scope::ReadDocuments],
            label: "narrow".into(),
        });
    let router = koru_store_api::router_for_trusted_requests(f.state.clone());
    let (status, body) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async move {
            let response = router.oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap()
                .to_vec();
            (status, bytes)
        });
    assert!(status.is_success());
    let told: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(told["sharing"]["role"], "owner");
    assert_eq!(told["sharing"]["may_write"], false, "{told}");
}

/// An Editor's manifest update cannot rewrite the sharing stamp, so no
/// writer's open window is pushed into `IdentityMismatch` by another member.
#[test]
fn an_editor_cannot_restamp_the_shared_manifest() {
    let f = Fixture::new();
    let (editor, _) = f.member(Role::Editor);
    let mut victim = f.open(f.shared).unwrap();
    settle(&mut victim);
    f.act_as(editor);
    let (mut session, snapshot) = koru_workspace::store::StoreSession::join_manifest(
        koru_channel::segment(),
        Some(&f.root()),
        f.shared,
    )
    .unwrap();
    let update = {
        let doc = loro::LoroDoc::new();
        doc.import(&snapshot).unwrap();
        let before = doc.oplog_vv();
        doc.get_map("meta")
            .insert("shared_genesis", FactId([0x5a; 32]).key())
            .unwrap();
        doc.commit();
        doc.export(loro::ExportMode::updates(&before)).unwrap()
    };
    let mut replica = Manifest::from_snapshot(&snapshot).unwrap();
    replica.import_frames(&[update]).unwrap();
    // A shared room sends nothing until the Store has registered the
    // session's branch; drive it until it does, then send the restamp.
    let registered = Instant::now() + Duration::from_secs(5);
    let batch = loop {
        if let Some(batch) = session.publish(&replica).unwrap() {
            break batch;
        }
        assert!(
            Instant::now() < registered,
            "the Editor's branch was never registered"
        );
        let _ = session.drain(&mut replica);
        std::thread::sleep(Duration::from_millis(20));
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && !session.is_durable(batch) && session.stopped().is_none() {
        let _ = session.drain(&mut replica);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !session.is_durable(batch),
        "the Store took a restamp from an Editor"
    );
    f.act_as(f.profile);
    let _ = within(&mut victim, Duration::from_secs(2), |_| false);
    assert_eq!(victim.shared().unwrap().state, SharedState::Writable);
    assert!(victim.may_write());
}

/// Creating documents in a private workspace: each is listed at once, and
/// after trash and empty trash none is listed.
#[test]
fn private_creations_are_listed_at_once_and_gone_after_empty_trash() {
    let f = Fixture::new();
    let mut window = f.open(f.private).unwrap();
    let mut made = Vec::new();
    for i in 0..15 {
        let id = window.create_document(&format!("Made {i}")).unwrap();
        assert!(
            window.entries().iter().any(|e| e.id == id),
            "creation {i} was not listed at once"
        );
        made.push(id);
        if i % 3 == 0 {
            window.tick();
        }
    }
    settle(&mut window);
    for id in &made {
        assert!(
            window.entries().iter().any(|e| e.id == *id),
            "lost after settle"
        );
    }
    for id in &made {
        window.trash_document(*id).unwrap();
    }
    // Main's durable purge: the manifest waits for durable final-purge
    // evidence, so nothing is removed by the call itself and `tick` finishes
    // each purge once its event is written.
    assert_eq!(
        window.empty_trashed_documents().unwrap(),
        0,
        "the manifest must wait for durable final-purge evidence"
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !made.iter().all(|id| window.is_document_purged(*id)) {
        assert!(Instant::now() < deadline, "the purges never finished");
        window.tick();
        std::thread::sleep(Duration::from_millis(10));
    }
    settle(&mut window);
    let ghosts: Vec<_> = window
        .entries()
        .into_iter()
        .filter(|e| made.contains(&e.id))
        .map(|e| e.title)
        .collect();
    assert!(
        ghosts.is_empty(),
        "purged documents still listed: {ghosts:?}"
    );
}

// ----------------------------------------- demotion and transient answers (F)

/// An Editor demoted to Viewer while open: their next edit is refused, the
/// Store states `may_write: false`, the window ends `ReadOnly` (not
/// `Refused`), and the refused edit is put back to the Store's copy off the
/// event loop. The refused edit is not dropped: it is preserved on this
/// computer for explicit recovery (Q48), which the window reports as one
/// unconfirmed document already saved here, never as work it still sends.
#[test]
fn an_editor_demoted_while_open_ends_read_only_and_the_refused_edit_is_restored() {
    let f = Fixture::new();
    seed_shared_page(&f);
    let (editor, grant) = f.member(Role::Editor);
    f.act_as(editor);
    let mut window = f.open(f.shared).unwrap();
    window.open_document(koru(f.page)).unwrap();
    settle(&mut window);
    let demote = f.sign(
        &[grant],
        Action::SetRole {
            target: editor,
            expected: Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(grant),
            },
            role: Role::Viewer,
        },
    );
    f.state
        .store
        .lock()
        .unwrap()
        .apply_governance_fact(&demote, f.keys.as_ref(), at())
        .unwrap();
    let root = koru_workspace::document_root(&window.ws).unwrap();
    window
        .ws
        .insert(
            Parent::Node(root),
            Node::paragraph("after demotion").unwrap(),
        )
        .unwrap();
    wait_for("the window to learn it reads only", || {
        window.tick();
        window.shared().unwrap().state == SharedState::ReadOnly
    });
    assert_eq!(window.shared().unwrap().role, MemberRole::Viewer);
    wait_for("the refused edit to be put back", || {
        window.tick();
        texts(&window.ws) == f.store_texts(f.shared, f.page)
    });
    assert!(!texts(&window.ws).iter().any(|r| r == "after demotion"));
    assert!(!window.may_edit(koru(f.page)));
    // Preserving runs off the event loop; the list's own branch is captured
    // too and then reports nothing, so wait for the window to settle on what
    // it keeps: the one document's refused edit, already on this disk.
    wait_for("the refused edit to be preserved on this computer", || {
        window.tick();
        let unconfirmed = window.unconfirmed();
        unconfirmed.not_buffered.is_none()
            && unconfirmed.documents == 1
            && !unconfirmed.document_list
    });
    assert_eq!(window.owed(), 0, "the refused edit is still being sent");
    assert!(
        !f.store_texts(f.shared, f.page)
            .iter()
            .any(|r| r == "after demotion"),
        "the refused edit reached the Store"
    );
    window.save();
    assert_no_outbox(&f.root(), f.shared);
}

/// A refusal that can pass — here the member's vouching is briefly not
/// current — leaves the window `Unconfirmed`, asked again with a bounded
/// backoff, and back to `Writable` without reopening once the Store states
/// standing again; the held edit then reaches the Store.
#[test]
fn a_transient_refusal_is_left_when_the_store_states_standing_again() {
    let f = Fixture::new();
    seed_shared_page(&f);
    let (editor, _) = f.member(Role::Editor);
    f.act_as(editor);
    let mut window = f.open(f.shared).unwrap();
    window.open_document(koru(f.page)).unwrap();
    settle(&mut window);
    let vouched = {
        let mut keys = f.keys.0.lock().unwrap();
        let at = keys
            .iter()
            .position(|actor| actor.profile == editor)
            .unwrap();
        keys.remove(at)
    };
    let root = koru_workspace::document_root(&window.ws).unwrap();
    window
        .ws
        .insert(
            Parent::Node(root),
            Node::paragraph("while unvouched").unwrap(),
        )
        .unwrap();
    wait_for("the window to hold while the Store is asked", || {
        window.tick();
        matches!(
            window.shared().unwrap().state,
            SharedState::Unconfirmed { .. }
        )
    });
    // Still not vouched for: the answer can pass, so it stays Unconfirmed and
    // is asked again on a schedule, never Refused.
    let _ = within(&mut window, Duration::from_millis(1500), |_| false);
    assert!(matches!(
        window.shared().unwrap().state,
        SharedState::Unconfirmed { .. }
    ));
    assert!(window.next_due().is_some(), "a retry is scheduled");
    f.keys.0.lock().unwrap().push(vouched);
    wait_for("the window to be writable again", || {
        window.tick();
        window.shared().unwrap().state == SharedState::Writable
    });
    assert!(window.may_edit(koru(f.page)));
    assert!(reaches_store(
        &f,
        &mut window,
        f.shared,
        f.page,
        "while unvouched"
    ));
}

// ------------------------------------------- re-review: liveness and restores

/// A writer left `Unconfirmed` after its first retries ran out keeps being
/// asked, so typing — refused at the source — ends writable once the Store
/// would answer writable, and there is always a next probe due meanwhile.
#[test]
fn a_writer_left_unconfirmed_is_asked_again_while_it_types() {
    let f = Fixture::new();
    seed_shared_page(&f);
    let (editor, _) = f.member(Role::Editor);
    f.act_as(editor);
    let mut window = f.open(f.shared).unwrap();
    window.open_document(koru(f.page)).unwrap();
    settle(&mut window);
    let vouched = {
        let mut keys = f.keys.0.lock().unwrap();
        let at = keys
            .iter()
            .position(|actor| actor.profile == editor)
            .unwrap();
        keys.remove(at)
    };
    let root = koru_workspace::document_root(&window.ws).unwrap();
    window
        .ws
        .insert(
            Parent::Node(root),
            Node::paragraph("while unvouched").unwrap(),
        )
        .unwrap();
    wait_for("Unconfirmed", || {
        window.tick();
        matches!(
            window.shared().unwrap().state,
            SharedState::Unconfirmed { .. }
        )
    });
    // Every first retry runs out: 1 + 2 + 4 + 8 + 16 s.
    let _ = within(&mut window, Duration::from_secs(36), |_| false);
    let SharedState::Unconfirmed { reason } = window.shared().unwrap().state.clone() else {
        panic!("left Unconfirmed without an answer");
    };
    assert!(!reason.contains("forbidden: forbidden"), "{reason}");
    assert!(
        window.next_due().is_some(),
        "an Unconfirmed workspace has no next probe due"
    );
    // A view asking whether it may edit counts as the person trying to.
    assert!(!window.may_edit(koru(f.page)));
    // The Store would now answer that this member writes.
    f.keys.0.lock().unwrap().push(vouched);
    let mut refused = 0usize;
    let became = within(&mut window, Duration::from_secs(25), |w| {
        if let Some(root) = koru_workspace::document_root(&w.ws)
            && w.ws
                .insert(Parent::Node(root), Node::paragraph("typing").unwrap())
                .is_err()
        {
            refused += 1;
        }
        w.shared().unwrap().state == SharedState::Writable
    });
    assert!(
        became,
        "25 s of typing after the Store recovered never asked it again: state {:?}, \
         {refused} keystrokes refused, next_due {:?}",
        window.shared().unwrap().state,
        window.next_due()
    );
    // Held only while unconfirmed: what waited is sent.
    assert!(reaches_store(
        &f,
        &mut window,
        f.shared,
        f.page,
        "while unvouched"
    ));
}

/// A restored copy is complete and keeps following: updates the held
/// replica took in while the copy was on its way, and everything after,
/// reach the Viewer.
#[test]
fn a_restored_copy_is_complete_and_keeps_following_the_document() {
    let f = Fixture::new();
    let mut owner = f.open(f.shared).unwrap();
    owner.open_document(koru(f.page)).unwrap();
    let root = koru_workspace::document_root(&owner.ws).unwrap();
    let line = "The quick brown fox jumps over the lazy dog, again and again. ".repeat(2);
    let rows: usize = std::env::var("W5A2_ROWS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(15000);
    for i in 0..rows {
        owner
            .ws
            .insert(
                Parent::Node(root),
                Node::paragraph(&format!("{i} {line}")).unwrap(),
            )
            .unwrap();
    }
    settle(&mut owner);

    let (editor, grant) = f.member(Role::Editor);
    f.act_as(editor);
    let mut window = f.open(f.shared).unwrap();
    window.open_document(koru(f.page)).unwrap();
    settle(&mut window);
    let demote = f.sign(
        &[grant],
        Action::SetRole {
            target: editor,
            expected: Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(grant),
            },
            role: Role::Viewer,
        },
    );
    f.state
        .store
        .lock()
        .unwrap()
        .apply_governance_fact(&demote, f.keys.as_ref(), at())
        .unwrap();
    let root = koru_workspace::document_root(&window.ws).unwrap();
    window
        .ws
        .insert(
            Parent::Node(root),
            Node::paragraph("after demotion").unwrap(),
        )
        .unwrap();
    wait_for("the window to learn it reads only", || {
        window.tick();
        window.shared().unwrap().state == SharedState::ReadOnly
    });
    // The restore is fetching; the Owner writes and the Viewer's window
    // drains each write meanwhile.
    f.act_as(f.profile);
    let owner_root = koru_workspace::document_root(&owner.ws).unwrap();
    let mut restored_at = None;
    let mut i = 0;
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        owner
            .ws
            .insert(
                Parent::Node(owner_root),
                Node::paragraph(&format!("owner {i}")).unwrap(),
            )
            .unwrap();
        owner.tick();
        for _ in 0..5 {
            window.tick();
            owner.tick();
            std::thread::sleep(Duration::from_millis(1));
        }
        i += 1;
        if restored_at.is_none() && !texts(&window.ws).iter().any(|r| r == "after demotion") {
            restored_at = Some(i);
        }
        if restored_at.is_some_and(|at| i >= at + 20) {
            break;
        }
    }
    settle(&mut owner);
    assert!(restored_at.is_some(), "the restore never happened");
    let complete = within(&mut window, Duration::from_secs(10), |w| {
        let shown = texts(&w.ws);
        f.store_texts(f.shared, f.page)
            .iter()
            .all(|row| shown.contains(row))
    });
    let store = f.store_texts(f.shared, f.page);
    let shown = texts(&window.ws);
    let missing: Vec<_> = store
        .iter()
        .filter(|r| !shown.contains(r))
        .cloned()
        .collect();
    assert!(
        complete && missing.is_empty(),
        "the restored replica stopped following the document: {} rows missing, first {:?}",
        missing.len(),
        missing.iter().take(5).collect::<Vec<_>>()
    );
    assert!(!shown.iter().any(|r| r == "after demotion"));
}

/// The accepted replica replaces work typed after removal without sending it;
/// the native variant separately verifies that the refused branch is retained.
/// When standing returns in the same open, the replica uses Store's accepted
/// copy before it writes again.
#[test]
fn work_typed_after_removal_is_discarded_when_standing_returns() {
    discarded_work_stays_discarded(false);
}

/// Explicit disk lane: preserve a real pre-refusal outbox across a restore
/// and reopen. Ordinary test invocations do not add this native fixture.
#[cfg(feature = "test-support")]
#[test]
#[ignore = "native disk-backed refusal/reopen proof"]
fn buffered_work_refused_after_removal_does_not_replay_after_restoration_and_reopen() {
    discarded_work_stays_discarded(true);
}

fn discarded_work_stays_discarded(buffer_before_refusal: bool) {
    let f = Fixture::new();
    if buffer_before_refusal {
        let status = f.client().store().status();
        eprintln!("Q48-NATIVE actual_store_status={status:?}");
        assert!(
            status.is_ok(),
            "the native fixture must negotiate the actual Store status alias"
        );
        assert!(
            status
                .unwrap()
                .capabilities
                .iter()
                .any(|capability| capability == koru_store_core::local_pending::CAPABILITY)
        );
    }
    seed_shared_page(&f);
    let (editor, grant) = f.member(Role::Editor);
    f.act_as(editor);
    let mut window = f
        .open_with_pending_storage(f.shared, buffer_before_refusal)
        .unwrap();
    window.open_document(koru(f.page)).unwrap();
    settle(&mut window);
    let remove = f.sign(
        &[grant],
        Action::Remove {
            target: editor,
            expected: Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(grant),
            },
        },
    );
    let removed = remove.id().unwrap();
    f.state
        .store
        .lock()
        .unwrap()
        .apply_governance_fact(&remove, f.keys.as_ref(), at())
        .unwrap();
    let root = koru_workspace::document_root(&window.ws).unwrap();
    window
        .ws
        .insert(
            Parent::Node(root),
            Node::paragraph("typed after removal").unwrap(),
        )
        .unwrap();
    // A save can race ahead of the room refusal. A later restore must not
    // leave these rejected bytes in the ordinary replay path on reopen.
    if buffer_before_refusal {
        // Model a format1 file left by a previous client. The new shared
        // writer must neither create another mutable outbox nor adopt this
        // unprovenanced payload after standing returns.
        koru_workspace::store::outbox::write(
            Some(&f.root()),
            f.shared,
            f.page,
            window.ws.peer_id(),
            &loro::VersionVector::default(),
            &window.ws.export_all_updates().unwrap(),
        )
        .unwrap();
        window.save();
    }
    let mut buffered_originals: Vec<Vec<u8>> = if buffer_before_refusal {
        let (buffers, errors) =
            koru_workspace::store::outbox::read_all(Some(&f.root()), f.shared, f.page);
        assert!(errors.is_empty());
        assert!(
            !buffers.is_empty(),
            "the native fixture did not create an outbox"
        );
        buffers
            .into_iter()
            .map(|buffer| std::fs::read(buffer.path).unwrap())
            .collect()
    } else {
        Vec::new()
    };
    wait_for("Refused", || {
        window.tick();
        matches!(window.shared().unwrap().state, SharedState::Refused { .. })
    });
    if buffer_before_refusal {
        wait_for(
            "the original refused frontier to be durably preserved",
            || {
                window.tick();
                window
                    .durability()
                    .documents
                    .iter()
                    .any(|(id, durability)| *id == koru(f.page) && durability.buffered)
                    && !window.is_preserving()
            },
        );
        let dir = koru_workspace::store::revisions::shared::document_dir(
            Some(&f.root()),
            f.shared,
            f.page,
        )
        .unwrap();
        let mut observed_original_hold = false;
        for branch in std::fs::read_dir(dir).unwrap() {
            let branch = branch.unwrap().path();
            if !branch.is_dir() {
                continue;
            }
            let found = koru_workspace::store::revisions::discover_records::<
                koru_workspace::store::revisions::shared::Record,
            >(&koru_workspace::store::revisions::DiskFs, &branch)
            .unwrap();
            for revision in found.complete {
                observed_original_hold |= revision.record.registration.observed_held
                    && revision
                        .record
                        .registration
                        .basis
                        .as_ref()
                        .is_some_and(|basis| {
                            basis.actor.profile == editor
                                && basis.membership.generation == Generation::Granted(grant)
                        });
                buffered_originals.push(std::fs::read(&revision.record_path).unwrap());
                buffered_originals.push(
                    std::fs::read(revision.dir.join(koru_workspace::store::revisions::UPDATES))
                        .unwrap(),
                );
            }
        }
        assert!(
            observed_original_hold,
            "the exact original writer basis and terminal observation were not preserved"
        );
    }
    // Granted again, after the removal it builds on.
    let regrant = f.sign(
        &[removed],
        Action::Grant {
            target: editor,
            expected: Some(Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(removed),
            }),
            role: Role::Editor,
            pin: Some(reference(editor, [2; 16]).id().unwrap()),
        },
    );
    f.state
        .store
        .lock()
        .unwrap()
        .apply_governance_grant(&regrant, &reference(editor, [2; 16]), f.keys.as_ref(), at())
        .expect("re-granted as a new member grant");
    let back = within(&mut window, Duration::from_secs(25), |w| {
        let _ = w.may_edit(koru(f.page));
        w.shared().unwrap().state == SharedState::Writable
    });
    let direct = f.client().manifest_ref(f.shared).map(|r| r.sharing);
    assert!(
        back,
        "the window never left Refused: {:?}; the Store answers {direct:?}",
        window.shared().unwrap().state
    );
    assert!(
        within(&mut window, Duration::from_secs(10), |w| w
            .may_edit(koru(f.page))),
        "the document never became editable again"
    );
    assert!(!texts(&window.ws).iter().any(|r| r == "typed after removal"));
    let sent = within(&mut window, Duration::from_secs(3), |_| {
        f.store_texts(f.shared, f.page)
            .iter()
            .any(|r| r == "typed after removal")
    });
    assert!(!sent, "work typed after removal went out on re-admission");
    // And it writes again.
    let root = koru_workspace::document_root(&window.ws).unwrap();
    window
        .ws
        .insert(
            Parent::Node(root),
            Node::paragraph("typed after re-admission").unwrap(),
        )
        .unwrap();
    assert!(reaches_store(
        &f,
        &mut window,
        f.shared,
        f.page,
        "typed after re-admission"
    ));
    if !buffer_before_refusal {
        return;
    }
    drop(window);
    let mut reopened = f.open_with_pending_storage(f.shared, true).unwrap();
    reopened.open_document(koru(f.page)).unwrap();
    settle(&mut reopened);
    let mut candidates = vec![f.root().join("outbox"), f.root().join("outbox-v2")];
    let mut retained = Vec::new();
    while let Some(candidate) = candidates.pop() {
        if candidate.is_dir() {
            candidates.extend(
                std::fs::read_dir(candidate)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
        } else if let Ok(bytes) = std::fs::read(candidate) {
            retained.push(bytes);
        }
    }
    eprintln!(
        "W5A-NATIVE rejected_in_replica={} rejected_in_store={} exact_original_retained={}",
        texts(&reopened.ws)
            .iter()
            .any(|row| row == "typed after removal"),
        f.store_texts(f.shared, f.page)
            .iter()
            .any(|row| row == "typed after removal"),
        buffered_originals
            .iter()
            .all(|original| retained.contains(original))
    );
    assert!(
        buffered_originals
            .iter()
            .all(|original| retained.contains(original)),
        "the original rejected bytes were deleted instead of preserved for explicit recovery"
    );
    assert!(
        !texts(&reopened.ws)
            .iter()
            .any(|row| row == "typed after removal"),
        "the old rejected outbox branch replayed after restoration and reopen"
    );
    assert!(
        !f.store_texts(f.shared, f.page)
            .iter()
            .any(|row| row == "typed after removal"),
        "reopening published the rejected outbox branch"
    );
}

/// A document of a workspace the window does not know opens at once, its
/// room deferred while the Store is asked off the event loop. For a Viewer,
/// what was typed in that moment is never sent and is put back.
#[test]
fn a_document_of_an_unknown_workspace_opens_at_once_and_a_viewers_early_edit_is_put_back() {
    let f = Fixture::new();
    seed_shared_page(&f);
    let (viewer, _) = f.member(Role::Viewer);
    f.act_as(viewer);
    let mut window = f.open(f.private).unwrap();
    let page_before = f.store_version(f.shared, f.page);
    window
        .open_document_in(shared_ws(&f), koru(f.page))
        .unwrap();
    // Not known yet: nothing is assumed, nothing is sent.
    let root = koru_workspace::document_root(&window.ws).unwrap();
    let early = window
        .ws
        .insert(
            Parent::Node(root),
            Node::paragraph("typed before the answer").unwrap(),
        )
        .is_ok();
    wait_for("the answer to hold the document", || {
        window.tick();
        window
            .shared_in(shared_ws(&f))
            .is_some_and(|shared| shared.state == SharedState::ReadOnly)
    });
    if early {
        wait_for("the early edit to be put back", || {
            window.tick();
            !texts(&window.ws)
                .iter()
                .any(|r| r == "typed before the answer")
        });
    }
    assert!(!window.may_edit(koru(f.page)));
    assert_eq!(f.store_version(f.shared, f.page), page_before);
    window.save();
    assert_no_outbox(&f.root(), f.shared);
    // A private document of a workspace not known yet opens and writes too.
    seed_private_page(&f);
    let mut other = f.open(f.shared).unwrap();
    other
        .open_document_in(private_ws(&f), koru(f.private_page))
        .unwrap();
    let root = koru_workspace::document_root(&other.ws).unwrap();
    other
        .ws
        .insert(
            Parent::Node(root),
            Node::paragraph("private, opened in place").unwrap(),
        )
        .unwrap();
    assert!(reaches_store(
        &f,
        &mut other,
        f.private,
        f.private_page,
        "private, opened in place"
    ));
}

/// Keep the standing routes unanswered until the foreign open returns. A
/// synchronous standing read can only finish after the watchdog releases it,
/// and fails this test even if the subsequent 503 was swallowed correctly.
#[cfg(feature = "test-support")]
#[test]
#[ignore = "native disk-backed route-gating proof"]
fn a_private_foreign_open_does_not_wait_for_or_fail_with_the_standing_probe() {
    let f = Fixture::new();
    seed_private_page(&f);
    let mut window = f.open_native(f.shared).unwrap();
    let gate = f.server.as_ref().unwrap().block_manifest.clone();
    gate.store(true, std::sync::atomic::Ordering::SeqCst);
    let (returned, wait_for_return) = std::sync::mpsc::channel();
    let release = gate.clone();
    let watchdog = std::thread::spawn(move || {
        let timed_out = wait_for_return
            .recv_timeout(Duration::from_secs(10))
            .is_err();
        release.store(false, std::sync::atomic::Ordering::SeqCst);
        timed_out
    });
    let opened = window.open_document_in(private_ws(&f), koru(f.private_page));
    wait_for(
        "the background standing probe to reach the blocked route",
        || {
            f.server
                .as_ref()
                .unwrap()
                .manifest_blocked
                .load(std::sync::atomic::Ordering::SeqCst)
        },
    );
    let _ = returned.send(());
    assert!(
        !watchdog.join().unwrap(),
        "foreign open waited on the standing route"
    );
    opened.expect("a failed standing probe cannot fail an ordinary document open");
    let root = koru_workspace::document_root(&window.ws).unwrap();
    window
        .ws
        .insert(
            Parent::Node(root),
            Node::paragraph("private edit while standing unavailable").unwrap(),
        )
        .unwrap();
    assert!(reaches_store(
        &f,
        &mut window,
        f.private,
        f.private_page,
        "private edit while standing unavailable"
    ));
}

// ------------------------------------------------------- what is owed (B1)

/// **Opening documents and typing nothing owes nothing, at every turn.** A
/// private and a shared workspace each: before the Store has stated the
/// standing (the rooms are deferred), while a shared document's branch waits
/// for registration, and after; and still nothing once the Store stops
/// answering. Each window's documents are copies of what the Store holds.
#[test]
fn an_untouched_window_owes_nothing_before_and_after_its_standing_and_without_a_store() {
    let mut f = Fixture::new();
    for (workspace, page) in [(f.private, f.private_page), (f.shared, f.page)] {
        // The Store creates pages empty and the first window seeds them,
        // which is real work to send; seed them first.
        let mut seeding = f.open(workspace).unwrap();
        seeding.open_document(koru(page)).unwrap();
        settle(&mut seeding);
        wait_for("the seed to be acknowledged", || {
            seeding.tick();
            seeding.owed() == 0 && seeding.unconfirmed().documents == 0
        });
        drop(seeding);
        let mut window = f.open(workspace).unwrap();
        assert_eq!(window.owed(), 0, "{workspace:?}: owed on opening");
        window.open_document(koru(page)).unwrap();
        for turn in 0..50 {
            window.tick();
            assert_eq!(window.owed(), 0, "{workspace:?}: owed at turn {turn}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    // The Store goes away: an untouched shared document still owes nothing.
    let mut window = f.open(f.shared).unwrap();
    window.open_document(koru(f.page)).unwrap();
    settle(&mut window);
    f.close_store();
    for turn in 0..30 {
        window.tick();
        assert_eq!(window.owed(), 0, "owed with no Store at turn {turn}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// **A first edit counts from the moment it is typed until the Store holds
/// it.** In a freshly opened shared document the edit waits for the branch to
/// be registered; it is owed throughout, and nothing is owed once the Store
/// has it.
#[test]
fn a_first_edit_is_owed_until_the_store_holds_it() {
    let f = Fixture::new();
    let mut window = f.open(f.shared).unwrap();
    window.open_document(koru(f.page)).unwrap();
    let root = koru_workspace::document_root(&window.ws).unwrap();
    window
        .ws
        .insert(Parent::Node(root), Node::paragraph("first edit").unwrap())
        .unwrap();
    window.tick();
    let mut seen_owed = false;
    wait_for("the edit to reach the Store", || {
        window.tick();
        let in_store = f
            .store_texts(f.shared, f.page)
            .iter()
            .any(|row| row == "first edit");
        if !in_store {
            assert!(window.owed() > 0, "an unsent edit read as safe");
            seen_owed = true;
        }
        in_store
    });
    settle(&mut window);
    assert_eq!(window.owed(), 0);
    let _ = seen_owed;
}

/// **A document holding refused work opens in the former member's copy.**
/// The Editor types after being removed: the edit is refused and preserved
/// on this computer. Reopened as the former member's copy, the document
/// opens read-only with the Store's content, and the preserved work is still
/// there, untouched and never sent.
#[test]
fn a_document_holding_refused_work_opens_in_the_copy_with_its_work_preserved() {
    let f = Fixture::new();
    let (editor, grant) = f.member(Role::Editor);
    f.act_as(editor);
    let mut window = f.open(f.shared).unwrap();
    window.open_document(koru(f.page)).unwrap();
    settle(&mut window);
    f.remove(editor, grant);
    let root = koru_workspace::document_root(&window.ws).unwrap();
    window
        .ws
        .insert(
            Parent::Node(root),
            Node::paragraph("typed after removal").unwrap(),
        )
        .unwrap();
    wait_for("the refused work to be preserved", || {
        window.tick();
        matches!(window.shared().unwrap().state, SharedState::Refused { .. })
            && window.unconfirmed().not_buffered.is_none()
    });
    assert_eq!(
        window.unconfirmed().documents,
        1,
        "the refused work is kept"
    );
    drop(window);

    let store_page = f.store_texts(f.shared, f.page);
    assert!(!store_page.iter().any(|row| row == "typed after removal"));
    let mut copy = f.open(f.shared).expect("the copy opens");
    assert!(matches!(
        copy.shared().unwrap().state,
        SharedState::Refused { ended: true, .. }
    ));
    copy.open_document(koru(f.page))
        .expect("the document opens");
    // The only thing the window reports is the preserved work: nothing owed,
    // one document's work kept for recovery.
    let opened = within(&mut copy, Duration::from_secs(10), |copy| {
        texts(&copy.ws) == store_page
            && copy
                .store_trouble()
                .is_none_or(|trouble| trouble.owed == 0 && trouble.unconfirmed.documents == 1)
    });
    assert!(
        opened,
        "the document did not open: texts {:?}, trouble {:?}",
        texts(&copy.ws),
        copy.store_trouble()
    );
    assert!(!copy.may_edit_quietly(koru(f.page)));
    assert_eq!(copy.owed(), 0);
    wait_for(
        "the preserved work to be reported, already on this disk",
        || {
            copy.tick();
            let unconfirmed = copy.unconfirmed();
            unconfirmed.documents == 1 && unconfirmed.not_buffered.is_none()
        },
    );
    assert_eq!(
        f.store_texts(f.shared, f.page),
        store_page,
        "the copy sent its refused work"
    );
}

/// **A document purged from another window is let go, not a failure.**
/// One window keeps a document open; another empties it from the Trash. When
/// the first window's room rejoins (here after the Store restarts), the Store
/// refuses it as not found; the first window's list no longer has the
/// document, so the session is held instead of stopping, and the window
/// reports no store problem and owes nothing.
#[test]
#[ignore = "Q55: Empty trash is not offered in a shared workspace, so a shared document can no longer be purged from another window; kept for when purge returns with a way to show and recover a purged document"]
fn a_document_purged_from_another_window_is_held_not_failed() {
    let mut f = Fixture::new();
    let mut keeping = f.open(f.shared).unwrap();
    let doomed = keeping.create_document("Doomed").unwrap();
    wait_for("the document to reach the manifest", || {
        keeping.tick();
        store_listing(&f.store_manifest(f.shared))
            .iter()
            .any(|(id, _, _)| *id == doomed)
    });
    settle(&mut keeping);
    let mut purging = f.open(f.shared).unwrap();
    wait_for("the other window to list it", || {
        purging.tick();
        purging.entries().iter().any(|entry| entry.id == doomed)
    });
    purging.trash_document(doomed).unwrap();
    assert_eq!(purging.empty_trashed_documents().unwrap(), 1);
    settle(&mut purging);
    drop(purging);
    f.restart();
    let mut quiet_since: Option<Instant> = None;
    wait_for("the keeping window to let the purged document go", || {
        keeping.tick();
        let at_rest = !keeping.entries().iter().any(|entry| entry.id == doomed)
            && keeping.owed() == 0
            && keeping.store_trouble().is_none();
        if at_rest {
            quiet_since.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(500)
        } else {
            quiet_since = None;
            false
        }
    });
}

/// **A purged document shown in another workspace's window keeps its failure.**
/// The hold above judges a refusal by the window's own list, which names only
/// the current workspace's documents. A tab of another workspace is never in
/// that list, so judging it there would hold every such tab the Store refuses
/// as not found, for whatever reason. Here a private window shows a shared
/// document in place; another window purges it; after the Store restarts the
/// refusal stays visible as a store problem, and the tab is not held.
#[test]
#[ignore = "Q55: Empty trash is not offered in a shared workspace, so a shared document can no longer be purged from another window; kept for when purge returns with a way to show and recover a purged document"]
fn a_purged_document_in_another_workspaces_window_keeps_its_failure() {
    let mut f = Fixture::new();
    let mut owner = f.open(f.shared).unwrap();
    let doomed = owner.create_document("Doomed elsewhere").unwrap();
    wait_for("the document to reach the manifest", || {
        owner.tick();
        store_listing(&f.store_manifest(f.shared))
            .iter()
            .any(|(id, _, _)| *id == doomed)
    });
    settle(&mut owner);
    drop(owner);
    let mut window = f.open(f.private).unwrap();
    window.open_document_in(shared_ws(&f), doomed).unwrap();
    // Asked off the event loop; the owner's answer lets the room start.
    wait_for("the shared document to open writable", || {
        window.tick();
        window
            .shared_in(shared_ws(&f))
            .is_some_and(|shared| shared.state == SharedState::Writable)
            && !window.ws.is_read_only()
            && window.owed() == 0
            && window.store_trouble().is_none()
    });
    let mut purging = f.open(f.shared).unwrap();
    wait_for("the other window to list it", || {
        purging.tick();
        purging.entries().iter().any(|entry| entry.id == doomed)
    });
    purging.trash_document(doomed).unwrap();
    assert_eq!(purging.empty_trashed_documents().unwrap(), 1);
    settle(&mut purging);
    drop(purging);
    f.restart();
    // Holding a purged session clears its stop in the same turn that saw it,
    // so a stop that shows at all, and still shows half a second on, is one
    // the hold left alone.
    wait_for("the refusal to show as a store problem", || {
        window.tick();
        window.store_trouble().is_some_and(|trouble| trouble.fatal)
    });
    let _ = within(&mut window, Duration::from_millis(500), |_| false);
    assert!(
        window.store_trouble().is_some_and(|trouble| trouble.fatal),
        "the refusal of another workspace's tab was held away"
    );
}

/// **A document the Store lacks is owed for itself alone.** The AI chat
/// releases a turn once this window owes nothing for the documents the turn
/// reads. Here one open document takes an edit while the Store is away: it is
/// owed, the other open document is not, and once the Store is back the edit
/// is held and the document owes nothing again.
#[test]
fn a_document_the_store_lacks_is_owed_for_itself_alone() {
    let mut f = Fixture::new();
    let mut window = f.open(f.shared).unwrap();
    let kept = window.create_document("Kept").unwrap();
    let typed = window.create_document("Typed").unwrap();
    settle(&mut window);
    // Both open: the first parked as a tab, the second shown.
    window.open_document(kept).unwrap();
    window.open_document(typed).unwrap();
    settle(&mut window);
    assert_eq!(window.owed_for([kept, typed]), 0);
    f.close_store();
    let root = koru_workspace::document_root(&window.ws).unwrap();
    window
        .ws
        .insert(
            Parent::Node(root),
            Node::paragraph("typed while the Store was away").unwrap(),
        )
        .unwrap();
    wait_for("the edit to be owed", || {
        window.tick();
        window.owed_for([typed]) > 0
    });
    assert_eq!(window.owed_for([kept]), 0, "the untouched tab is owed");
    assert!(window.owed() >= window.owed_for([typed, kept]));
    f.restart();
    wait_for("the Store to hold the edit", || {
        window.tick();
        window.owed_for([typed]) == 0
    });
}
