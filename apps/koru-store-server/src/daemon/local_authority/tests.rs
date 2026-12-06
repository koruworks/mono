// SPDX-License-Identifier: MPL-2.0

//! Real in-memory SQLite, the real `dispatch::serve` worker, the real
//! `ControlHost` driven through the control handler `serve` itself uses, and a
//! real Ed25519 device key. No IPC socket, no disk, no telemetry. The binding
//! verdict is the only fake in the Slice A tests: [`Vouch`] decides current
//! authority by fingerprint, so revocation can be driven without a binding
//! list. The W1 tests at the end use the production [`Published`] verdict.
//!
//! **A failing test fails; it never hangs.** Every wait is bounded by
//! [`BOUND`]: channel receives use `recv_timeout`, every future runs under
//! `tokio::time::timeout`, every runtime is shut down with a timeout, and work
//! that could deadlock runs on a detached thread. The bound is a liveness
//! guard only; no ordering depends on it. Every ordering is signalled, with
//! two exceptions that poll state under the bound because nothing can signal
//! them: [`writer_queued`] (a thread blocked inside `RwLock::write` cannot
//! announce it, so the test watches for the lock refusing a new reader) and
//! [`wait_for_identity`] (the refresher loop installs on its own task, after
//! the bridge call the test does see). The retention task signals its own
//! completion ([`retention_settled`]).

use super::*;
use koru_device::DeviceId;

fn device_bytes(device: DeviceId) -> [u8; 16] {
    *device.as_uuid().as_bytes()
}
use crate::daemon::{StoreWorkerClient, WorkerCommand};
use crate::sync_control::{self, ReplicationRuntime};
use koru_device::DeviceSigningKey;
use koru_device::collaboration::Verified;
use koru_store_api::creation::{CreationIssuer, Issued, IssuerFuture};
use koru_store_core::admission::workspace::conformance;
use koru_store_core::collaboration::{ActivationEvidence, Authority, Generation, SignedGenesis};
use koru_store_core::creation::{Allocation, Intent, Request, Retry, Seal, WorkspaceFields};
use koru_store_core::profile_units::binding::{EdgeReference, GrantKind};
use koru_store_core::profile_units::vouch::{DeviceVouchId, DeviceVouchV1, VouchedDevice};
use koru_store_core::profile_units::{IdentityManifest, ProfileUnitRef};
use koru_store_core::scoped_content::{
    AccessFence, Carrier, Ceiling, ContentBatch, Context as ContentContext, Target as ContentTarget,
};
use koru_store_core::{DocumentId, Locale};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use koru_sync_control::{
    CONTROL_PROTOCOL_VERSION, ControlHello, ControlHost, ControlRequest, ControlResponse,
    LocalBinding,
};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

/// Liveness only: how long anything may take before the test calls it stuck.
/// Never used to order two events.
const BOUND: Duration = Duration::from_secs(10);
const VOUCHED: [u8; 32] = [1; 32];
const CHANGED: [u8; 32] = [2; 32];

fn at() -> Timestamp {
    Timestamp::from_millis(1000)
}

fn key() -> DeviceSigningKey {
    DeviceSigningKey::from_secret_bytes([7; 32])
}

fn identity_of(device: DeviceId) -> DeviceIdentity {
    DeviceIdentity {
        device: device_bytes(device),
        public_key: *key().public_key().as_bytes(),
        endpoint: [5; 32],
    }
}

/// The zero-edge claim that `identity` is `profile`'s origin device.
fn origin_of(profile: ProfileId, identity: DeviceIdentity) -> BindingReference {
    BindingReference::device_chain(profile, identity, identity, vec![]).unwrap()
}

/// This test key's device acting for `profile` with its own origin binding:
/// the actor the Agent would publish for a Profile `device` created.
fn actor_on(profile: ProfileId, device: DeviceId) -> Actor {
    Actor {
        profile,
        device: device_bytes(device),
        binding: origin_of(profile, identity_of(device)).id().unwrap(),
    }
}

fn entry(reference: &BindingReference) -> LocalBinding {
    LocalBinding {
        profile: reference.profile(),
        reference: reference.encode().unwrap(),
    }
}

/// The test verdict: vouches for exactly one evidence fingerprint.
struct Vouch([u8; 32]);
impl LocalBindings for Vouch {
    fn current(&self, inputs: &Inputs, _: &Actor) -> bool {
        inputs.fingerprint == self.0
    }
    fn activation(&self, inputs: &Inputs, _: &ActivationBasis, _: &ActivationEvidence) -> bool {
        inputs.fingerprint == self.0
    }
}

/// A test verdict that admits every actor and no activation: effects run
/// whatever the binding list says, so a list change can be watched against a
/// held effect without the list itself deciding admission.
struct Always;
impl LocalBindings for Always {
    fn current(&self, _: &Inputs, _: &Actor) -> bool {
        true
    }
    fn activation(&self, _: &Inputs, _: &ActivationBasis, _: &ActivationEvidence) -> bool {
        false
    }
}

/// What the Store would read for a workspace sealed by `seal`, placed in
/// `placement`.
fn evidence(seal: &Seal, placement: Option<ProfileId>) -> ActivationEvidence {
    ActivationEvidence {
        seal: Some(seal.clone()),
        placement,
    }
}

/// The bridge's creation context, scripted. `gate` pauses one fetch until
/// released; `probe` asserts the refresher holds no fence lock while it waits
/// on the bridge; `calls` signals every fetch.
struct Issuer {
    answer: Mutex<std::result::Result<DeviceIdentity, Code>>,
    gate: Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
    probe: std::sync::OnceLock<Arc<LocalAuthority>>,
    calls: Mutex<Option<mpsc::Sender<usize>>>,
    count: AtomicUsize,
}
impl Issuer {
    fn answering(answer: std::result::Result<DeviceIdentity, Code>) -> Arc<Self> {
        Arc::new(Self {
            answer: Mutex::new(answer),
            gate: Mutex::new(None),
            probe: std::sync::OnceLock::new(),
            calls: Mutex::new(None),
            count: AtomicUsize::new(0),
        })
    }
}
impl CreationIssuer for Issuer {
    fn context(&self) -> IssuerFuture<'_, DeviceIdentity> {
        Box::pin(async move {
            let call = self.count.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some(local) = self.probe.get() {
                assert!(
                    local.feed.state.barrier().try_write().is_ok(),
                    "the bridge fetch ran inside the fence"
                );
                assert!(
                    local.feed.state.leaf().try_lock().is_ok(),
                    "the bridge fetch ran under the leaf lock"
                );
            }
            let gate = self.gate.lock().unwrap().take();
            if let Some((entered, release)) = gate {
                let _ = entered.send(());
                let _ = tokio::time::timeout(BOUND, release).await;
            }
            let answer = *self.answer.lock().unwrap();
            if let Some(calls) = self.calls.lock().unwrap().as_ref() {
                let _ = calls.send(call);
            }
            answer.map_err(Error::bare)
        })
    }
    fn issue(&self, _: koru_store_core::creation::Request) -> IssuerFuture<'_, Issued> {
        Box::pin(async { Err(Error::bare(Code::CreationUnavailable)) })
    }
}

fn required(issuer: &Arc<Issuer>) -> Composition {
    Composition::required(Some(Arc::clone(issuer) as Arc<dyn CreationIssuer>))
}

/// A runtime that is always shut down with a bound, so a stuck worker or
/// blocking task fails the test instead of keeping the process alive.
struct TestRuntime(Option<tokio::runtime::Runtime>);
impl TestRuntime {
    fn multi(workers: usize) -> Self {
        Self(Some(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(workers)
                .enable_all()
                .build()
                .unwrap(),
        ))
    }
    fn current() -> Self {
        Self(Some(
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap(),
        ))
    }
    fn handle(&self) -> &tokio::runtime::Runtime {
        self.0.as_ref().expect("a live runtime")
    }
    /// Run `future` to completion, bounded.
    fn run<F: std::future::Future>(&self, future: F) -> F::Output {
        self.handle()
            .block_on(async { tokio::time::timeout(BOUND, future).await })
            .expect("timed out")
    }
    fn spawn<F>(&self, future: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.handle().spawn(future)
    }
}
impl Drop for TestRuntime {
    fn drop(&mut self) {
        if let Some(runtime) = self.0.take() {
            runtime.shutdown_timeout(BOUND);
        }
    }
}

/// One future on a fresh current-thread runtime, bounded end to end.
fn block_on<F: std::future::Future>(future: F) -> F::Output {
    TestRuntime::current().run(future)
}

struct NoEgress;
impl koru_network_edge::NetworkEgress for NoEgress {
    fn open(
        &self,
        _: koru_network_edge::NetworkTarget,
        _: koru_network_edge::ProtocolToken,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = std::result::Result<
                        koru_network_edge::TransportSession,
                        koru_network_edge::EdgeError,
                    >,
                > + Send
                + '_,
        >,
    > {
        Box::pin(async { Err(koru_network_edge::EdgeError::Closed) })
    }
}

fn memory_store() -> crate::WorkerStore {
    koru_store_core::service::Store::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap()
}

fn memory_state(creation: Composition) -> Arc<AppState> {
    Arc::new(
        AppState::new(
            memory_store(),
            "<memory>".into(),
            "test".into(),
            at().millis(),
        )
        .with_creation(creation),
    )
}

/// The Agent's side of one control channel, through the very functions the
/// socket loop calls: the real `ControlHost`, the real runtime action, the
/// local fence.
struct Control {
    host: Arc<Mutex<ControlHost>>,
    replication: ReplicationRuntime,
    store: StoreWorkerClient,
    local: Arc<LocalAuthority>,
    creation: Composition,
    device: DeviceId,
    session: Mutex<Option<ControlSessionId>>,
    sequence: AtomicU64,
    /// The control loop hands every request the Cloud inspection hub. These
    /// tests start no inspection; the hub only needs a runtime to exist on.
    inspections: Arc<crate::cloud_inspection_host::InspectionHub>,
    bot_peers: crate::bot_peers::BotPeers,
    inspection_runtime: Option<tokio::runtime::Runtime>,
}
impl Drop for Control {
    fn drop(&mut self) {
        // Never block here: a harness may be dropped inside another runtime.
        if let Some(runtime) = self.inspection_runtime.take() {
            runtime.shutdown_background();
        }
    }
}
impl Control {
    fn new(
        state: &Arc<AppState>,
        local: Arc<LocalAuthority>,
        store: StoreWorkerClient,
    ) -> Arc<Self> {
        Self::on(state, local, store, DeviceId::new())
    }
    fn on(
        state: &Arc<AppState>,
        local: Arc<LocalAuthority>,
        store: StoreWorkerClient,
        device: DeviceId,
    ) -> Arc<Self> {
        let replication =
            ReplicationRuntime::Session(koru_network_iroh::SessionRuntimeHandle::new(
                Arc::new(crate::replication::LiveReplicationStore::new(Arc::clone(
                    state,
                ))),
                Arc::new(NoEgress),
            ));
        let inspection_runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let inspections =
            crate::cloud_inspection_host::InspectionHub::new(inspection_runtime.handle().clone());
        Arc::new(Self {
            host: Arc::new(Mutex::new(ControlHost::default())),
            replication,
            store,
            local,
            creation: state.creation.clone(),
            device,
            session: Mutex::new(None),
            sequence: AtomicU64::new(0),
            inspections,
            bot_peers: crate::bot_peers::BotPeers::new(),
            inspection_runtime: Some(inspection_runtime),
        })
    }
    fn fence(&self) -> Option<&LocalAuthority> {
        Some(self.local.as_ref())
    }
    fn hello(&self, session: ControlSessionId) -> ControlHello {
        ControlHello {
            protocol_version: CONTROL_PROTOCOL_VERSION,
            session_id: session,
            local_device: self.device,
        }
    }
    fn open(&self) -> ControlSessionId {
        let session = ControlSessionId::new();
        assert!(sync_control::open_session(
            &self.host,
            self.fence(),
            &self.hello(session)
        ));
        *self.session.lock().unwrap() = Some(session);
        session
    }
    fn close(&self, session: ControlSessionId) {
        sync_control::close_session(&self.host, self.fence(), session);
    }
    fn current(&self) -> ControlSessionId {
        self.session.lock().unwrap().expect("an open session")
    }
    fn snapshot(
        &self,
        session: ControlSessionId,
        sequence: u64,
        fingerprint: [u8; 32],
    ) -> AuthorizationSnapshot {
        AuthorizationSnapshot {
            evidence_fingerprint: fingerprint,
            session_id: session,
            sequence,
            local_device: self.device,
            peers: vec![],
            local_build: None,
        }
    }
    fn send(
        &self,
        session: ControlSessionId,
        sequence: u64,
        fingerprint: [u8; 32],
    ) -> ControlResponse {
        sync_control::answer(
            &self.host,
            session,
            &self.replication,
            &self.store,
            self.fence(),
            &self.inspections,
            &self.bot_peers,
            ControlRequest::ReplaceAuthorization {
                snapshot: self.snapshot(session, sequence, fingerprint),
            },
            0,
        )
        .expect("the host lock is healthy")
    }
    /// The next publication of this session, answered as the Agent sees it.
    fn publish(&self, fingerprint: [u8; 32]) -> ControlResponse {
        let sequence = self.sequence.fetch_add(1, Ordering::SeqCst) + 1;
        let session = self.current();
        let response = self.send(session, sequence, fingerprint);
        assert_eq!(
            response,
            ControlResponse::AuthorizationApplied {
                session_id: session,
                sequence
            }
        );
        response
    }
    /// One identity fetch through the real refresh step, bounded.
    fn refetch(&self) {
        block_on(self.local.refresh_identity(&self.creation));
    }
    /// A binding list for `session` at `sequence`, answered through the very
    /// handler the socket loop uses.
    fn send_bindings(
        &self,
        session: ControlSessionId,
        sequence: u64,
        bindings: Vec<LocalBinding>,
    ) -> ControlResponse {
        sync_control::answer(
            &self.host,
            session,
            &self.replication,
            &self.store,
            self.fence(),
            &self.inspections,
            &self.bot_peers,
            ControlRequest::ReplaceLocalBindings {
                snapshot: LocalBindingsSnapshot {
                    session_id: session,
                    sequence,
                    local_device: self.device,
                    bindings,
                },
            },
            0,
        )
        .expect("the host lock is healthy")
    }
    /// The next binding list of this session, in the authorization's
    /// sequence space, answered as the Agent sees it.
    fn bind(&self, references: &[BindingReference]) -> ControlResponse {
        let sequence = self.sequence.fetch_add(1, Ordering::SeqCst) + 1;
        let session = self.current();
        let response =
            self.send_bindings(session, sequence, references.iter().map(entry).collect());
        assert_eq!(
            response,
            ControlResponse::LocalBindingsApplied {
                session_id: session,
                sequence
            }
        );
        response
    }
    /// This device as the origin of each of `profiles`: what the Agent
    /// publishes for Profiles it created.
    fn bind_origins(&self, profiles: &[ProfileId]) -> ControlResponse {
        let identity = identity_of(self.device);
        let references: Vec<_> = profiles
            .iter()
            .map(|profile| origin_of(*profile, identity))
            .collect();
        self.bind(&references)
    }
}

/// A fence whose live session vouches for [`VOUCHED`], with this device's
/// identity installed through the real refresh step.
fn armed() -> (Arc<Control>, Arc<Issuer>, Actor) {
    let issuer = Issuer::answering(Err(Code::CreationUnavailable));
    let state = memory_state(required(&issuer));
    let local = Arc::new(LocalAuthority::new(Arc::new(Vouch(VOUCHED))));
    let control = Control::new(&state, local, crate::daemon::test_store_client());
    *issuer.answer.lock().unwrap() = Ok(identity_of(control.device));
    control.open();
    control.publish(VOUCHED);
    control.refetch();
    assert_eq!(control.local.identity(), Some(identity_of(control.device)));
    let actor = actor_on(ProfileId::new(), control.device);
    // History is only for a bound actor; current authority here is `Vouch`.
    control.bind_origins(&[actor.profile]);
    (control, issuer, actor)
}

fn allowed(local: &LocalAuthority, actor: &Actor) -> bool {
    let mut ran = false;
    let admitted = local
        .with_current(WorkspaceId::new(), actor, &mut || {
            ran = true;
            Ok(())
        })
        .is_ok();
    assert_eq!(
        admitted, ran,
        "an effect ran without admission, or the reverse"
    );
    admitted && TrustedBindings::check_current(local, WorkspaceId::new(), actor).is_ok()
}

/// Polls state under the bound (see the module header): wait until a
/// revocation is really queued on the write side while an admitted effect
/// still holds the read side, or until it returned early, which is the
/// failure. `std`'s `RwLock` refuses `try_read` while a writer waits (the
/// tripwire test below), and nothing but `replace` ever takes the write side.
fn writer_queued<T>(
    local: &LocalAuthority,
    returned: &mpsc::Receiver<T>,
) -> std::result::Result<(), T> {
    let deadline = Instant::now() + BOUND;
    loop {
        if let Ok(early) = returned.try_recv() {
            return Err(early);
        }
        match local.feed.state.barrier().try_read() {
            Err(std::sync::TryLockError::WouldBlock) => return Ok(()),
            Err(std::sync::TryLockError::Poisoned(_)) => panic!("the barrier is poisoned"),
            Ok(_) => {}
        }
        assert!(
            Instant::now() < deadline,
            "no revocation queued behind the held effect"
        );
        std::thread::yield_now();
    }
}

/// Polls state under the bound (see the module header): the refresher loop
/// installs on its own task, after the bridge call the test has seen.
fn wait_for_identity(local: &LocalAuthority) {
    let deadline = Instant::now() + BOUND;
    while local.identity().is_none() {
        assert!(Instant::now() < deadline, "the identity never installed");
        std::thread::yield_now();
    }
}

/// Wait, bounded, for a gated bridge fetch to begin. A fetch that never
/// starts fails the test rather than leaving the gate armed forever.
fn entered_bounded(runtime: &TestRuntime, entered: tokio::sync::oneshot::Receiver<()>) {
    runtime
        .run(entered)
        .expect("the gate was dropped before the fetch reached the bridge");
}

/// Run on a detached thread and wait, bounded: a deadlock fails the test.
fn bounded<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    spawn_bounded(work)
        .recv_timeout(BOUND)
        .expect("deadlocked, or the work panicked")
}

/// A detached thread whose result is joined later with `recv_timeout`.
fn spawn_bounded<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> mpsc::Receiver<T> {
    let (done, result) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(work());
    });
    result
}

/// Whether `work` panicked on its own thread, joined with a bound.
fn panics(work: impl FnOnce() + Send + 'static) -> bool {
    match spawn_bounded(work).recv_timeout(BOUND) {
        Ok(()) => false,
        Err(mpsc::RecvTimeoutError::Disconnected) => true,
        Err(mpsc::RecvTimeoutError::Timeout) => panic!("the thread never finished"),
    }
}

/// **Tripwire for the trap the fence is shaped around.** On the pinned
/// toolchain a `std::sync::RwLock` with a waiting writer refuses a new reader,
/// even on a thread that already holds a read guard — which is why a nested
/// read inside an effect deadlocks against a revocation. If this ever fails,
/// std changed its policy: re-read STORE.md "The fence is two things" and
/// `writer_queued` above before trusting either.
#[test]
fn std_rwlock_refuses_a_new_reader_while_a_writer_waits() {
    let lock = Arc::new(RwLock::new(()));
    let held = lock.read().unwrap();
    let (writing, written) = mpsc::channel();
    let writer = Arc::clone(&lock);
    std::thread::spawn(move || {
        let _write = writer.write().unwrap();
        let _ = writing.send(());
    });
    let deadline = Instant::now() + BOUND;
    while lock.try_read().is_ok() {
        assert!(
            Instant::now() < deadline,
            "a waiting writer never blocked a reader"
        );
        std::thread::yield_now();
    }
    assert!(
        written.try_recv().is_err(),
        "the writer ran past a held reader"
    );
    drop(held);
    written.recv_timeout(BOUND).unwrap();
}

/// Decisive test 1: the provider passes `admission::workspace::conformance`,
/// revoked through the real control path — a new-fingerprint snapshot through
/// the extracted handler, with the binding verdict vouching only for the first.
#[test]
fn conformance_through_the_agents_real_publication() {
    let (control, _issuer, actor) = armed();
    let revoker = Arc::clone(&control);
    let provider: Arc<dyn CurrentEvidence> = control.local.clone();
    conformance(
        provider,
        Target::Workspace(WorkspaceId::new()),
        actor.clone(),
        Arc::new(move || {
            revoker.publish(CHANGED);
        }),
    )
    .unwrap();
    // The revoked fingerprint stays revoked; republishing the vouched one
    // asks for the identity again (any fingerprint change does), and then
    // admits.
    assert!(!allowed(&control.local, &actor));
    control.publish(VOUCHED);
    assert!(!allowed(&control.local, &actor));
    control.refetch();
    assert!(allowed(&control.local, &actor));
    // Workspace admission's batch rules: never an empty list, never a
    // Conversation target, never a batch with one unbound actor.
    let mut ran = false;
    let mut effect = || {
        ran = true;
        Ok(())
    };
    let workspace = Target::Workspace(WorkspaceId::new());
    assert!(
        control
            .local
            .with_batch(workspace, &[], &mut effect)
            .is_err()
    );
    let stranger = actor_on(actor.profile, DeviceId::new());
    assert!(
        control
            .local
            .with_batch(
                workspace,
                &[(Standing::Claimant, &actor), (Standing::Signer, &stranger)],
                &mut effect
            )
            .is_err()
    );
    let conversation = Target::Conversation(koru_store_core::ids::ConversationId::new());
    assert!(
        control
            .local
            .with_batch(conversation, &[(Standing::Claimant, &actor)], &mut effect)
            .is_err()
    );
    assert!(!ran);
}

/// F1: a panic while a session is being served — here inside the request
/// handling, after a real publication through `answer` — still ends that
/// session's fence on the unwind, in the host and the fence alike, so the
/// fence refuses with no session left to revoke it. A normal exit ends it
/// too.
#[test]
fn a_panic_while_serving_a_session_still_ends_its_fence() {
    let issuer = Issuer::answering(Err(Code::CreationUnavailable));
    let state = memory_state(required(&issuer));
    let local = Arc::new(LocalAuthority::new(Arc::new(Vouch(VOUCHED))));
    let control = Control::new(
        &state,
        Arc::clone(&local),
        crate::daemon::test_store_client(),
    );
    *issuer.answer.lock().unwrap() = Ok(identity_of(control.device));
    let actor = actor_on(ProfileId::new(), control.device);

    for panicking in [true, false] {
        let session = ControlSessionId::new();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            sync_control::with_session(
                &control.host,
                control.fence(),
                &control.hello(session),
                || {
                    *control.session.lock().unwrap() = Some(session);
                    control.publish(VOUCHED);
                    control.refetch();
                    assert!(allowed(&local, &actor), "the session never admitted");
                    if panicking {
                        panic!("a request handler panicked mid-session");
                    }
                },
            )
        }));
        assert_eq!(outcome.is_err(), panicking);
        if !panicking {
            assert!(outcome.unwrap().is_some());
        }
        assert!(!allowed(&local, &actor), "a dead session's fence admits");
        assert!(local.identity().is_none());
        // The host ended the session too: its publications are stale now.
        assert!(matches!(
            control.send(session, 1_000, VOUCHED),
            ControlResponse::Rejected { .. }
        ));
        assert!(!allowed(&local, &actor));
    }
}

/// A shared workspace activated through the fence itself, served by the
/// real worker, with the Agent's control channel beside it. The runtime is
/// shut down with a bound when the fixture drops.
struct Served {
    runtime: TestRuntime,
    state: Arc<AppState>,
    control: Arc<Control>,
    client: StoreWorkerClient,
    context: ContentContext,
}

fn served(local: Arc<LocalAuthority>, install: bool) -> Served {
    let runtime = TestRuntime::multi(2);
    let issuer = Issuer::answering(Err(Code::CreationUnavailable));
    let state = memory_state(required(&issuer));
    let (requests, receiver) = tokio::sync::mpsc::channel(16);
    let client = StoreWorkerClient { requests };
    let control = Control::new(&state, Arc::clone(&local), client.clone());
    *issuer.answer.lock().unwrap() = Ok(identity_of(control.device));
    if install {
        assert!(state.set_collaboration_authority(Arc::new(Verified(Arc::clone(&local)))));
    }
    // The fence has to vouch for the activation itself, so the activation
    // runs on a scratch fence over the same device and key.
    let scratch = Arc::new(LocalAuthority::new(Arc::new(Vouch(VOUCHED))));
    let session = ControlSessionId::new();
    scratch.begin(session);
    scratch.authorized(&control.snapshot(session, 1, VOUCHED));
    runtime.run(scratch.refresh_identity(&required(&issuer)));
    let authority = Verified(Arc::clone(&scratch));
    let context = {
        let mut store = state.store.lock().unwrap();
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
        let actor = actor_on(profile.id, control.device);
        // Signing the genesis verifies it as history, which needs the binding.
        scratch.bindings_replaced(&LocalBindingsSnapshot {
            session_id: session,
            sequence: 2,
            local_device: control.device,
            bindings: vec![entry(&origin_of(profile.id, identity_of(control.device)))],
        });
        let basis = ActivationBasis {
            workspace,
            actor: actor.clone(),
            authority_id: [4; 32],
        };
        let body = store
            .prepare_shared_activation(basis, [5; 16], DocumentId::new(), &authority, at())
            .unwrap();
        let genesis = koru_device::collaboration::sign_genesis(body, &key(), &authority).unwrap();
        store
            .activate_shared_workspace(&genesis, &authority, at())
            .unwrap();
        ContentContext {
            target: ContentTarget {
                workspace,
                resource: document,
                genesis: genesis.id().unwrap(),
            },
            actor,
            generation: Generation::Initial,
            ceiling: Ceiling::Write,
            carrier: Carrier::Store {},
            fence: AccessFence::default(),
        }
    };
    runtime.spawn(super::super::dispatch::serve(receiver, Arc::clone(&state)));
    control.open();
    control.publish(VOUCHED);
    control.refetch();
    control.bind_origins(&[context.actor.profile]);
    Served {
        runtime,
        state,
        control,
        client,
        context,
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

impl Served {
    fn commit(&self) -> Result<u64> {
        let client = self.client.clone();
        let context = self.context.clone();
        self.runtime
            .run(client.commit_shared_content(context.target, context, batch(), at()))
            .unwrap()
    }
    fn publish(&self) -> Result<()> {
        let client = self.client.clone();
        let context = self.context.clone();
        self.runtime
            .run(client.publish_shared_content(context.target, context, |_| {
                panic!("a refused publication ran its effect")
            }))
            .unwrap()
    }
}

/// Decisive test 2: revocation against the real worker. A shared-content
/// publication is held inside its effect — inside the fence's read side and
/// inside the real SQLite `BEGIN IMMEDIATE` writer reservation the workspace
/// repository holds around it — and released only by signal. The Agent's
/// fingerprint change must not be acknowledged before that effect finished,
/// the `ControlHost` mutex is free the whole time, and every later command
/// refuses. Then the other order: a revocation that lands first refuses the
/// command that follows it.
#[test]
fn a_fingerprint_change_waits_for_the_real_worker_effect_and_the_next_command_refuses() {
    let local = Arc::new(LocalAuthority::new(Arc::new(Vouch(VOUCHED))));
    let f = served(Arc::clone(&local), true);
    f.commit().unwrap();

    // Order 1: the effect is admitted first.
    let (entered, inside) = mpsc::channel();
    let (release, held) = mpsc::channel::<()>();
    let finished = Arc::new(AtomicBool::new(false));
    let effect_finished = Arc::clone(&finished);
    let publication = {
        let client = f.client.clone();
        let context = f.context.clone();
        f.runtime.spawn(async move {
            client
                .publish_shared_content(context.target, context, move |_| {
                    let _ = entered.send(());
                    let _ = held.recv_timeout(BOUND);
                    effect_finished.store(true, Ordering::SeqCst);
                    Ok(())
                })
                .await
        })
    };
    inside.recv_timeout(BOUND).expect("the effect never ran");
    let (revoked, acknowledged) = mpsc::channel();
    let revoker = Arc::clone(&f.control);
    let observed = Arc::clone(&finished);
    std::thread::spawn(move || {
        let response = revoker.publish(CHANGED);
        // Read the instant the acknowledgement exists, before anything else.
        let _ = revoked.send((observed.load(Ordering::SeqCst), response));
    });
    if writer_queued(&local, &acknowledged).is_err() {
        panic!("the fingerprint change was acknowledged while the effect was still running");
    }
    // Refuse first: nothing new is admitted while the drain waits, and the
    // ControlHost mutex (the Cloud driver's too) is not held by the drain.
    // Bounded: a check that took the barrier would wait behind the queued
    // writer here, on this very thread, and the effect would never be
    // released — the trap itself.
    let probe = Arc::clone(&local);
    let probe_actor = f.context.actor.clone();
    assert!(bounded(move || {
        TrustedBindings::check_current(probe.as_ref(), WorkspaceId::new(), &probe_actor).is_err()
    }));
    assert!(f.control.host.try_lock().is_ok());
    // A command queued now waits for the worker, then must refuse.
    let late = {
        let client = f.client.clone();
        let context = f.context.clone();
        f.runtime.spawn(async move {
            client
                .commit_shared_content(context.target, context, batch(), at())
                .await
        })
    };
    release.send(()).unwrap();
    let (finished_before_ack, _) = acknowledged
        .recv_timeout(BOUND)
        .expect("the revocation never completed");
    assert!(
        finished_before_ack,
        "AuthorizationApplied returned before the admitted effect finished"
    );
    f.runtime.run(publication).unwrap().unwrap().unwrap();
    assert_eq!(
        f.runtime.run(late).unwrap().unwrap().unwrap_err().code(),
        Code::Forbidden
    );
    assert_eq!(f.commit().unwrap_err().code(), Code::Forbidden);
    assert_eq!(f.publish().unwrap_err().code(), Code::Forbidden);

    // Order 2: the revocation lands first. The vouched fingerprint returns
    // (with a fresh identity, and the list the Agent sends after every
    // snapshot) and is revoked again with no effect in flight; what follows
    // refuses.
    f.control.publish(VOUCHED);
    f.control.refetch();
    f.control.bind_origins(&[f.context.actor.profile]);
    f.commit().unwrap();
    f.control.publish(CHANGED);
    assert_eq!(f.commit().unwrap_err().code(), Code::Forbidden);
    assert_eq!(f.publish().unwrap_err().code(), Code::Forbidden);
}

/// Decisive test 3: inside an admitted effect, with a revocation really
/// queued on the write side, the Store's nested calls — `check_current`,
/// `check_activation`, `verify_history` and the clock — return at once. If any
/// of them took the barrier this thread would wait behind the writer that is
/// waiting for this thread.
#[test]
fn nested_checks_inside_an_effect_never_wait_on_a_queued_revocation() {
    let (control, _issuer, actor) = armed();
    let authority = Arc::new(Verified(Arc::clone(&control.local)));
    let message = b"a governance fact this device signed".to_vec();
    let signature = key().sign_message(&message).as_bytes().to_vec();
    let workspace = WorkspaceId::new();
    let basis = ActivationBasis {
        workspace,
        actor: actor.clone(),
        authority_id: [4; 32],
    };
    let revoker = Arc::clone(&control);
    let (current, activation, history, clock, revoked_after) = bounded(move || {
        let mut seen = None;
        let (revoked, done) = mpsc::channel();
        authority
            .with_current(workspace, &actor, &mut || {
                let revoker = Arc::clone(&revoker);
                let revoked = revoked.clone();
                std::thread::spawn(move || {
                    revoker.publish(CHANGED);
                    let _ = revoked.send(());
                });
                if writer_queued(&authority.0, &done).is_err() {
                    panic!("the revocation did not wait for this effect");
                }
                seen = Some((
                    authority.check_current(workspace, &actor).is_ok(),
                    authority.check_activation(&basis).is_ok(),
                    authority
                        .verify_history(workspace, &actor, &message, &signature)
                        .is_ok(),
                    CurrentEvidence::now_ms(authority.0.as_ref()).is_ok(),
                ));
                Ok(())
            })
            .unwrap();
        let revoked_after = done.recv_timeout(BOUND).is_ok();
        let (current, activation, history, clock) = seen.unwrap();
        (current, activation, history, clock, revoked_after)
    });
    // Refused first, yet answered; history (the identity is swapped only
    // after the drain) and the clock still answer.
    assert!(!current);
    assert!(!activation);
    assert!(history);
    assert!(clock);
    assert!(
        revoked_after,
        "the revocation never completed after the effect"
    );
    assert!(!allowed(
        &control.local,
        &actor_on(ProfileId::new(), control.device)
    ));
}

/// Decisive test 4: the session lifecycle, through the real `ControlHost`.
#[test]
fn the_fence_follows_the_control_session_and_ignores_stale_publications() {
    let issuer = Issuer::answering(Err(Code::CreationUnavailable));
    let state = memory_state(required(&issuer));
    let local = Arc::new(LocalAuthority::new(Arc::new(Vouch(VOUCHED))));
    let control = Control::new(
        &state,
        Arc::clone(&local),
        crate::daemon::test_store_client(),
    );
    *issuer.answer.lock().unwrap() = Ok(identity_of(control.device));
    let actor = actor_on(ProfileId::new(), control.device);
    let basis = ActivationBasis {
        workspace: WorkspaceId::new(),
        actor: actor.clone(),
        authority_id: [4; 32],
    };

    // Before any session nothing is admitted, and a stray snapshot is ignored.
    assert!(!allowed(&local, &actor));
    local.authorized(&control.snapshot(ControlSessionId::new(), 1, VOUCHED));
    control.refetch();
    assert!(!allowed(&local, &actor));
    assert!(local.identity().is_none());

    // Session, then snapshot, then identity: only all three admit.
    let first = control.open();
    assert!(!allowed(&local, &actor));
    control.publish(VOUCHED);
    assert!(
        !allowed(&local, &actor),
        "admitted before the identity arrived"
    );
    assert!(TrustedBindings::check_activation(local.as_ref(), &basis).is_ok());
    control.refetch();
    assert!(allowed(&local, &actor));

    // An out-of-order sequence is refused by the host and never reaches the
    // fence; sent to the fence directly, it is ignored there too.
    let replay = control.send(first, 1, CHANGED);
    assert!(
        matches!(replay, ControlResponse::Rejected { .. }),
        "{replay:?}"
    );
    assert!(allowed(&local, &actor));
    local.authorized(&control.snapshot(first, 1, CHANGED));
    assert!(allowed(&local, &actor));
    local.authorized(&control.snapshot(ControlSessionId::new(), 99, CHANGED));
    assert!(allowed(&local, &actor));

    // An unchanged fingerprint only moves the sequence: no drain, so it is
    // acknowledged while an admitted effect is still running.
    let (entered, inside) = mpsc::channel();
    let (release, held) = mpsc::channel::<()>();
    let holder = Arc::clone(&local);
    let held_actor = actor.clone();
    let effect = spawn_bounded(move || {
        holder.with_current(WorkspaceId::new(), &held_actor, &mut || {
            let _ = entered.send(());
            let _ = held.recv_timeout(BOUND);
            Ok(())
        })
    });
    inside.recv_timeout(BOUND).unwrap();
    let republisher = Arc::clone(&control);
    bounded(move || republisher.publish(VOUCHED));
    release.send(()).unwrap();
    effect.recv_timeout(BOUND).unwrap().unwrap();
    assert!(allowed(&local, &actor));

    // A stale end is ignored.
    control.close(ControlSessionId::new());
    assert!(allowed(&local, &actor));

    // The real end drains what it admitted, then refuses and forgets the
    // identity.
    let (entered, inside) = mpsc::channel();
    let (release, held) = mpsc::channel::<()>();
    let finished = Arc::new(AtomicBool::new(false));
    let holder = Arc::clone(&local);
    let held_actor = actor.clone();
    let effect_finished = Arc::clone(&finished);
    let effect = spawn_bounded(move || {
        holder.with_current(WorkspaceId::new(), &held_actor, &mut || {
            let _ = entered.send(());
            let _ = held.recv_timeout(BOUND);
            effect_finished.store(true, Ordering::SeqCst);
            Ok(())
        })
    });
    inside.recv_timeout(BOUND).unwrap();
    let (ended, closed) = mpsc::channel();
    let closer = Arc::clone(&control);
    let observed = Arc::clone(&finished);
    std::thread::spawn(move || {
        closer.close(first);
        let _ = ended.send(observed.load(Ordering::SeqCst));
    });
    if writer_queued(&local, &closed).is_err() {
        panic!("the session end returned while an effect was running");
    }
    release.send(()).unwrap();
    assert!(
        closed.recv_timeout(BOUND).unwrap(),
        "end returned before the drain"
    );
    effect.recv_timeout(BOUND).unwrap().unwrap();
    assert!(!allowed(&local, &actor));
    assert!(local.identity().is_none());
    assert!(TrustedBindings::check_activation(local.as_ref(), &basis).is_err());

    // A new session refuses until its own snapshot and identity arrive.
    control.open();
    assert!(!allowed(&local, &actor));
    control.publish(VOUCHED);
    assert!(!allowed(&local, &actor));
    control.refetch();
    assert!(allowed(&local, &actor));
}

/// Decisive test 5 (the part inside this crate; the joint bridge test is in
/// `koru-api-gateway`): only this snapshot's device is installed, only for the
/// epoch it was fetched under, never from LegacyUnsealed or a missing issuer,
/// and the bridge is called outside every fence lock. F4: any fingerprint
/// change clears it and asks again, even for the same device id; only a
/// sequence-only publication keeps it.
#[test]
fn the_identity_is_this_devices_and_only_for_the_epoch_it_was_fetched_under() {
    let issuer = Issuer::answering(Err(Code::CreationUnavailable));
    let state = memory_state(required(&issuer));
    let local = Arc::new(LocalAuthority::new(Arc::new(Vouch(VOUCHED))));
    let control = Control::new(
        &state,
        Arc::clone(&local),
        crate::daemon::test_store_client(),
    );
    let actor = actor_on(ProfileId::new(), control.device);
    assert!(issuer.probe.set(Arc::clone(&local)).is_ok());
    control.open();
    control.publish(VOUCHED);

    // Another device's identity is never installed.
    *issuer.answer.lock().unwrap() = Ok(identity_of(DeviceId::new()));
    control.refetch();
    assert!(local.identity().is_none());
    assert!(!allowed(&local, &actor));

    // LegacyUnsealed and a configured but missing issuer never install.
    *issuer.answer.lock().unwrap() = Ok(identity_of(control.device));
    block_on(local.refresh_identity(&Composition::legacy_unsealed()));
    block_on(local.refresh_identity(&Composition::required(None)));
    assert!(local.identity().is_none());

    // A fetch whose epoch moves while it waits on the bridge is discarded:
    // by a fingerprint change, and by a sequence-only publication that finds
    // no identity (it asks again, F5), alike.
    let runtime = TestRuntime::multi(1);
    for fingerprint in [CHANGED, CHANGED] {
        let (entered, waiting) = tokio::sync::oneshot::channel();
        let (release, gate) = tokio::sync::oneshot::channel();
        *issuer.gate.lock().unwrap() = Some((entered, gate));
        let fetching = {
            let local = Arc::clone(&local);
            let creation = required(&issuer);
            runtime.spawn(async move { local.refresh_identity(&creation).await })
        };
        entered_bounded(&runtime, waiting);
        control.publish(fingerprint);
        let _ = release.send(());
        runtime.run(fetching).unwrap();
        assert!(
            local.identity().is_none(),
            "a stale epoch's identity was installed"
        );
    }

    // The current epoch installs.
    control.refetch();
    assert_eq!(local.identity(), Some(identity_of(control.device)));

    // F4: a sequence-only publication keeps it; any fingerprint change, even
    // for the same device id (a re-keyed device), clears it at once and asks
    // again, so old-key signatures stop verifying until the fresh one lands.
    control.publish(CHANGED);
    assert_eq!(local.identity(), Some(identity_of(control.device)));
    control.publish(VOUCHED);
    assert!(
        local.identity().is_none(),
        "a fingerprint change kept the old identity"
    );
    assert!(!allowed(&local, &actor));
    control.refetch();
    assert!(allowed(&local, &actor));

    // A device change clears it too.
    let mut moved = control.snapshot(control.current(), 1000, VOUCHED);
    moved.local_device = DeviceId::new();
    local.authorized(&moved);
    assert!(local.identity().is_none());
}

/// Decisive test 6: history verifies this device's own key only.
#[test]
fn history_verifies_only_signatures_this_devices_own_key_made() {
    let (control, _issuer, actor) = armed();
    let authority = Verified(Arc::clone(&control.local));
    let workspace = WorkspaceId::new();
    let message = b"koru:workspace-governance:fact:v1\0{}".to_vec();
    let mine = key().sign_message(&message).as_bytes().to_vec();
    let other = DeviceSigningKey::from_secret_bytes([8; 32])
        .sign_message(&message)
        .as_bytes()
        .to_vec();
    authority
        .verify_history(workspace, &actor, &message, &mine)
        .unwrap();
    assert!(
        authority
            .verify_history(workspace, &actor, &message, &other)
            .is_err()
    );
    let elsewhere = actor_on(actor.profile, DeviceId::new());
    assert!(
        authority
            .verify_history(workspace, &elsewhere, &message, &mine)
            .is_err()
    );
    let mut altered = message.clone();
    altered.push(b' ');
    assert!(
        authority
            .verify_history(workspace, &actor, &altered, &mine)
            .is_err()
    );
    // A fingerprint change clears the identity and the list, so history
    // refuses until the fresh identity and the list the Agent sends after the
    // snapshot land (F4, review fix 2); then it verifies although the new
    // fingerprint is not vouched — history is not current authority.
    control.publish(CHANGED);
    assert!(
        authority
            .verify_history(workspace, &actor, &message, &mine)
            .is_err()
    );
    control.refetch();
    assert!(
        authority
            .verify_history(workspace, &actor, &message, &mine)
            .is_err()
    );
    control.bind_origins(&[actor.profile]);
    authority
        .verify_history(workspace, &actor, &message, &mine)
        .unwrap();
    assert!(!allowed(&control.local, &actor));
    // The end of the session clears the identity: nothing verifies (Q37).
    control.close(control.current());
    assert!(
        authority
            .verify_history(workspace, &actor, &message, &mine)
            .is_err()
    );
}

/// Decisive test 7, and W1 decisive test 1: the production composition
/// installs `Published`. With a live session, a published snapshot and this
/// device's identity installed but **no binding published**, it refuses every
/// collaboration command on the real worker; the two admission authorities
/// stay absent. Once the Agent publishes this device as the origin of the
/// workspace's Profile, exactly that actor commits and publishes, and the
/// admission command is still refused (no admission host is installed). F8:
/// a second install finds the slot taken and wires nothing.
#[test]
fn the_production_composition_installs_the_published_policy() {
    let staging = Arc::new(LocalAuthority::new(Arc::new(Vouch(VOUCHED))));
    let f = served(staging, false);
    let local = f
        .runtime
        .run(async { install(&f.state, None, None) })
        .expect("installed on a fresh state");
    assert!(f.state.collaboration_authority().is_some());
    assert!(f.state.workspace_admission().is_none());
    assert!(f.state.admission_authority().is_none());
    assert!(
        f.runtime
            .run(async { install(&f.state, None, None) })
            .is_none(),
        "a fence that was not installed was handed out"
    );
    let device = f.control.device;
    let control = Control::on(&f.state, Arc::clone(&local), f.client.clone(), device);
    control.open();
    control.publish(VOUCHED);
    control.refetch();
    assert_eq!(local.identity(), Some(identity_of(device)));

    assert_eq!(f.commit().unwrap_err().code(), Code::Forbidden);
    assert_eq!(f.publish().unwrap_err().code(), Code::Forbidden);
    let (reply, answer) = tokio::sync::oneshot::channel();
    f.client
        .requests
        .try_send(WorkerCommand::WorkspaceAdmission {
            command: super::super::workspace_admission::Command::Initialize(
                f.context.target.workspace,
            ),
            actor: f.context.actor.clone(),
            reply,
        })
        .map_err(|_| ())
        .unwrap();
    assert_eq!(
        f.runtime.run(answer).unwrap().err().unwrap().code(),
        Code::Forbidden
    );
    let basis = ActivationBasis {
        workspace: f.context.target.workspace,
        actor: f.context.actor.clone(),
        authority_id: [4; 32],
    };
    assert!(TrustedBindings::check_activation(local.as_ref(), &basis).is_err());

    // The Agent publishes this device as the origin of the workspace's
    // Profile: exactly that actor is current through the installed authority.
    control.bind_origins(&[f.context.actor.profile]);
    f.commit()
        .expect("the bound actor commits through the production fence");
    let client = f.client.clone();
    let context = f.context.clone();
    f.runtime
        .run(client.publish_shared_content(context.target, context, |_| Ok(())))
        .unwrap()
        .expect("the bound actor publishes through the production fence");
    // Admission has no installed host, and an unsealed workspace never
    // activates.
    let (reply, answer) = tokio::sync::oneshot::channel();
    f.client
        .requests
        .try_send(WorkerCommand::WorkspaceAdmission {
            command: super::super::workspace_admission::Command::Initialize(
                f.context.target.workspace,
            ),
            actor: f.context.actor.clone(),
            reply,
        })
        .map_err(|_| ())
        .unwrap();
    assert_eq!(
        f.runtime.run(answer).unwrap().err().unwrap().code(),
        Code::Forbidden
    );
    assert!(TrustedBindings::check_activation(local.as_ref(), &basis).is_err());
    // Any other binding id for the same Profile and device refuses.
    let mut other = f.context.clone();
    other.actor.binding = koru_store_core::collaboration::BindingEvidenceId([3; 32]);
    let client = f.client.clone();
    assert_eq!(
        f.runtime
            .run(client.commit_shared_content(other.target, other, batch(), at()))
            .unwrap()
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
}

/// F11: the daemon's own composition hands sync control the very fence it
/// installed on `AppState`: a publication through the control handler with
/// the returned fence changes what the installed authority answers.
#[test]
fn the_daemon_hands_sync_control_the_fence_it_installed() {
    let runtime = TestRuntime::multi(1);
    let issuer = Issuer::answering(Err(Code::CreationUnavailable));
    let (state, local) = runtime.run(async {
        super::super::compose_state(
            Some(koru_auth_server::in_memory()),
            None,
            None,
            memory_store(),
            "<memory>".into(),
            "test".into(),
            at().millis(),
            koru_store_api::sessions::SessionTtl::DEFAULT,
            required(&issuer),
            crate::daemon::test_store_client(),
            false,
        )
    });
    let local = local.expect("the daemon installs its fence");
    assert!(
        state.workspace_admission().is_some(),
        "production host absent"
    );
    assert!(
        state.admission_authority().is_some(),
        "production admission authority absent"
    );
    assert!(
        state.sharing_service().is_some(),
        "production first-share port absent"
    );
    let control = Control::new(&state, local, crate::daemon::test_store_client());
    *issuer.answer.lock().unwrap() = Ok(identity_of(control.device));
    let installed = state.collaboration_authority().expect("installed");
    let workspace = WorkspaceId::new();
    let actor = actor_on(ProfileId::new(), control.device);
    let message = b"signed by this device".to_vec();
    let signature = key().sign_message(&message).as_bytes().to_vec();
    assert!(
        installed
            .verify_history(workspace, &actor, &message, &signature)
            .is_err()
    );
    let session = control.open();
    control.publish(VOUCHED);
    control.refetch();
    // With no binding published, this device's own key verifies nothing and
    // no actor is current.
    assert!(
        installed
            .verify_history(workspace, &actor, &message, &signature)
            .is_err()
    );
    assert!(installed.check_current(workspace, &actor).is_err());
    control.bind_origins(&[actor.profile]);
    installed
        .verify_history(workspace, &actor, &message, &signature)
        .expect("the installed authority did not see the control publication");
    installed
        .check_current(workspace, &actor)
        .expect("the installed authority is not the published policy");
    // The production composition installs the same placement-derived member
    // seam as its authority, not merely the authority and the route service.
    let profile = state
        .store
        .lock()
        .unwrap()
        .create_profile("Owner", None, None, Locale::default(), at())
        .unwrap()
        .id;
    control.bind_origins(&[actor.profile, profile]);
    {
        let mut store = state.store.lock().unwrap();
        let workspace = sealed_workspace(&mut store, profile, identity_of(control.device), &key());
        let mut preparation = store
            .begin_sealed_activation(
                ActivationBasis {
                    workspace,
                    actor: actor_on(profile, control.device),
                    authority_id: [4; 32],
                },
                [5; 16],
                DocumentId::new(),
                installed.as_ref(),
                at(),
            )
            .unwrap()
            .decode()
            .unwrap();
        preparation
            .enable_invitations(origin_of(profile, identity_of(control.device)))
            .unwrap();
        let body = preparation.signing_body().unwrap();
        let genesis = SignedGenesis {
            signature: key()
                .sign_message(&SignedGenesis::signing_bytes(&body).unwrap())
                .as_bytes()
                .to_vec(),
            body,
        };
        let sealed = preparation
            .stage(genesis, installed.as_ref(), at())
            .unwrap();
        store
            .commit_sealed_activation(&sealed, installed.as_ref())
            .unwrap();
        assert!(
            store.local_client().documents(workspace).is_ok(),
            "production member seam absent"
        );
    }
    control.close(session);
    assert!(installed.check_current(workspace, &actor).is_err());
    assert!(
        installed
            .verify_history(workspace, &actor, &message, &signature)
            .is_err()
    );
}

/// Decisive test 8: failure injection. A failing bridge leaves the fence
/// refusing and the real refresher retries on the next publication, even a
/// sequence-only one (F5); a poisoned barrier or leaf refuses for good and
/// says so once (F9); a panicking effect releases the barrier.
#[test]
fn failures_refuse_and_a_panicking_effect_releases_the_fence() {
    // The refresher loop, retrying after an error on the next publication.
    let issuer = Issuer::answering(Err(Code::CreationUnavailable));
    let state = memory_state(required(&issuer));
    let local = Arc::new(LocalAuthority::new(Arc::new(Vouch(VOUCHED))));
    let control = Control::new(
        &state,
        Arc::clone(&local),
        crate::daemon::test_store_client(),
    );
    let actor = actor_on(ProfileId::new(), control.device);
    let (calls, called) = mpsc::channel();
    *issuer.calls.lock().unwrap() = Some(calls);
    let runtime = TestRuntime::multi(1);
    runtime.spawn(refresh(Arc::clone(&state), Arc::clone(&local)));
    control.open();
    control.publish(VOUCHED);
    assert_eq!(called.recv_timeout(BOUND).unwrap(), 1);
    assert!(!allowed(&local, &actor));
    // F5: the session's first fetch failed; a sequence-only publication (the
    // evidence did not move) is the retry.
    *issuer.answer.lock().unwrap() = Ok(identity_of(control.device));
    control.publish(VOUCHED);
    assert_eq!(called.recv_timeout(BOUND).unwrap(), 2);
    wait_for_identity(&local);
    assert!(allowed(&local, &actor));
    // F4: a fingerprint change clears it at once and the loop refetches.
    control.publish(CHANGED);
    assert!(local.identity().is_none());
    assert_eq!(called.recv_timeout(BOUND).unwrap(), 3);
    wait_for_identity(&local);
    // A sequence-only publication with an identity keeps it: nothing to ask.
    control.publish(CHANGED);
    assert_eq!(local.identity(), Some(identity_of(control.device)));
    drop(runtime);
    control.publish(VOUCHED);
    control.refetch();
    assert!(allowed(&local, &actor));

    // A panicking effect: the read guard is released by the unwind without
    // poisoning, so a revocation completes and the fence still works.
    let panicking = Arc::clone(&local);
    let panic_actor = actor.clone();
    assert!(panics(move || {
        let _ = panicking.with_current(WorkspaceId::new(), &panic_actor, &mut || {
            panic!("an effect panicked inside the fence")
        });
    }));
    assert!(
        local.feed.state.barrier().read().is_ok(),
        "a read guard's unwind poisoned the barrier"
    );
    let revoker = Arc::clone(&control);
    bounded(move || revoker.publish(CHANGED));
    assert!(!allowed(&local, &actor));
    control.publish(VOUCHED);
    control.refetch();
    assert!(allowed(&local, &actor));
    assert!(!local.feed.state.poison_reported());

    // A poisoned barrier refuses every effect, says so once, a revocation
    // still completes, and nothing is ever admitted again.
    let poisoner = Arc::clone(&local);
    assert!(panics(move || {
        let _write = poisoner.feed.state.barrier().write().unwrap();
        panic!("a writer panicked holding the barrier");
    }));
    let mut ran = false;
    assert!(
        local
            .with_current(WorkspaceId::new(), &actor, &mut || {
                ran = true;
                Ok(())
            })
            .is_err()
    );
    assert!(local.feed.state.poison_reported());
    assert!(
        local
            .with_batch(
                Target::Workspace(WorkspaceId::new()),
                &[(Standing::Claimant, &actor)],
                &mut || {
                    ran = true;
                    Ok(())
                }
            )
            .is_err()
    );
    assert!(!ran);
    let revoker = Arc::clone(&control);
    bounded(move || revoker.publish(CHANGED));
    control.publish(VOUCHED);
    control.refetch();
    assert!(!allowed(&local, &actor));
    assert!(local.identity().is_none());

    // A poisoned leaf refuses current authority and history alike.
    let (control, _issuer, actor) = armed();
    let poisoner = Arc::clone(&control.local);
    assert!(panics(move || {
        let _leaf = poisoner.feed.state.leaf().lock().unwrap();
        panic!("a swap panicked holding the leaf");
    }));
    assert!(!allowed(&control.local, &actor));
    assert!(control.local.feed.state.poison_reported());
    assert!(
        control
            .local
            .historical_key(WorkspaceId::new(), &actor)
            .is_err()
    );
    let revoker = Arc::clone(&control);
    bounded(move || revoker.publish(CHANGED));
    assert!(!allowed(&control.local, &actor));
}

// ----------------------------------------------------------------------------
// Collaboration W1: the published policy, its tightenings, activation and
// retention. The binding verdict is the production `Published` from here on.

/// A fence on the production policy with a live session, a published
/// snapshot and this device's identity installed, and no binding yet.
fn published() -> Arc<Control> {
    let issuer = Issuer::answering(Err(Code::CreationUnavailable));
    let state = memory_state(required(&issuer));
    let local = Arc::new(LocalAuthority::new(Arc::new(Published)));
    let control = Control::new(&state, local, crate::daemon::test_store_client());
    *issuer.answer.lock().unwrap() = Ok(identity_of(control.device));
    control.open();
    control.publish(VOUCHED);
    control.refetch();
    assert_eq!(control.local.identity(), Some(identity_of(control.device)));
    control
}

#[test]
fn pending_publication_distinguishes_bridge_gaps_from_positive_binding_mismatch() {
    use koru_store_core::local_pending::states_authoritative_denial;
    let control = published();
    let actor = actor_on(ProfileId::new(), control.device);
    let local = control.local.as_ref();
    let absent = local.classify_current(&actor).unwrap_err();
    assert!(!states_authoritative_denial(&absent));
    control.bind_origins(&[actor.profile]);
    local.classify_current(&actor).unwrap();
    let mut stale = actor.clone();
    stale.binding = koru_store_core::collaboration::BindingEvidenceId([99; 32]);
    assert!(states_authoritative_denial(
        &local.classify_current(&stale).unwrap_err()
    ));
    let mut called = false;
    let denied = TrustedBindings::with_current(local, WorkspaceId::new(), &stale, &mut || {
        called = true;
        Ok(())
    })
    .unwrap_err();
    assert!(states_authoritative_denial(&denied));
    assert!(!called);
    control.open(); // A new bridge epoch has not published identity/bindings yet.
    assert!(!states_authoritative_denial(
        &local.classify_current(&actor).unwrap_err()
    ));
}

/// The account's well-formed statement for `device` (signed with the test
/// key; no verifier is configured anywhere in the Store).
fn statement(profile: ProfileId, device: DeviceIdentity) -> DeviceVouchV1 {
    let mut record = DeviceVouchV1 {
        statement_id: DeviceVouchId([1; 16]),
        profile,
        device: VouchedDevice {
            device: device.device,
            public_key: device.public_key,
            endpoint: device.endpoint,
        },
        issued_at_millis: 1,
        signer: *key().public_key().as_bytes(),
        signature: [0; 64],
    };
    record.signature = *key()
        .sign_message(&record.signing_bytes().unwrap())
        .as_bytes();
    record
}

fn edge() -> EdgeReference {
    EdgeReference {
        forward_kind: GrantKind::Profile,
        reverse_kind: GrantKind::Profile,
        relationship: [1; 16],
        forward_grant: [2; 16],
        reverse_grant: [3; 16],
    }
}

fn historical(local: &LocalAuthority, actor: &Actor) -> bool {
    local.historical_key(WorkspaceId::new(), actor).is_ok()
}

/// W1 decisive test 2: the anchored Profile's actor with exactly its
/// published binding is current, and nothing else is: another binding id,
/// another Profile on this device, this Profile on another device, and a
/// published chain with edges, account-vouched reference, reference naming
/// another device or this device id under another key all refuse — as
/// current authority and as history alike.
#[test]
fn the_published_policy_binds_only_this_devices_origin_binding() {
    let control = published();
    let local = control.local.as_ref();
    let here = identity_of(control.device);
    let (mine, also) = (ProfileId::new(), ProfileId::new());
    let actor = actor_on(mine, control.device);
    assert!(!allowed(local, &actor), "nothing published, nothing bound");
    assert!(!historical(local, &actor));

    control.bind_origins(&[mine]);
    assert!(allowed(local, &actor));
    assert!(historical(local, &actor));
    let elsewhere = DeviceId::new();
    for stranger in [
        Actor {
            binding: koru_store_core::collaboration::BindingEvidenceId([3; 32]),
            ..actor.clone()
        },
        actor_on(also, control.device),
        Actor {
            profile: also,
            ..actor.clone()
        },
        actor_on(mine, elsewhere),
        Actor {
            device: device_bytes(elsewhere),
            ..actor.clone()
        },
    ] {
        assert!(!allowed(local, &stranger), "{stranger:?}");
        assert!(!historical(local, &stranger), "{stranger:?}");
    }

    let other = DeviceIdentity {
        device: device_bytes(elsewhere),
        public_key: [9; 32],
        endpoint: [9; 32],
    };
    let refused = [
        (
            "a chain with edges",
            BindingReference::device_chain(mine, here, other, vec![edge()]).unwrap(),
        ),
        (
            "account-vouched",
            BindingReference::account_vouched(mine, here, statement(mine, here)).unwrap(),
        ),
        ("another device's origin claim", origin_of(mine, other)),
        (
            "this device id under another key",
            origin_of(
                mine,
                DeviceIdentity {
                    public_key: [8; 32],
                    ..here
                },
            ),
        ),
        (
            "this device id under another endpoint",
            origin_of(
                mine,
                DeviceIdentity {
                    endpoint: [8; 32],
                    ..here
                },
            ),
        ),
    ];
    for (what, reference) in refused {
        control.bind(&[reference.clone()]);
        for device in [control.device, elsewhere] {
            let claimant = Actor {
                profile: mine,
                device: device_bytes(device),
                binding: reference.id().unwrap(),
            };
            assert!(!allowed(local, &claimant), "{what} bound {device:?}");
            assert!(!historical(local, &claimant), "{what} verified history");
        }
        assert!(
            !allowed(local, &actor),
            "{what} left the replaced binding bound"
        );
    }

    // Two Profiles created here are both bound, each by its own binding only.
    control.bind_origins(&[mine, also]);
    let second = actor_on(also, control.device);
    assert!(allowed(local, &actor));
    assert!(allowed(local, &second));
    assert!(!allowed(
        local,
        &Actor {
            binding: second.binding,
            ..actor.clone()
        }
    ));
}

/// W1 decisive test 3: `historical_key` answers for the bound Profile and
/// binding only. A fact signed by another device's key under this device's
/// id refuses; this device's own key for a Profile it is not bound to
/// refuses; the bound one verifies, and stops verifying when its binding is
/// withdrawn.
#[test]
fn history_verifies_only_the_bound_profile_and_binding() {
    let control = published();
    let mine = ProfileId::new();
    control.bind_origins(&[mine]);
    let authority = Verified(Arc::clone(&control.local));
    let workspace = WorkspaceId::new();
    let actor = actor_on(mine, control.device);
    let message = b"koru:workspace-governance:fact:v1\0{}".to_vec();
    let ours = key().sign_message(&message).as_bytes().to_vec();
    let theirs = DeviceSigningKey::from_secret_bytes([8; 32])
        .sign_message(&message)
        .as_bytes()
        .to_vec();
    authority
        .verify_history(workspace, &actor, &message, &ours)
        .unwrap();
    assert!(
        authority
            .verify_history(workspace, &actor, &message, &theirs)
            .is_err(),
        "another device's key verified under this device's id"
    );
    for unbound in [
        actor_on(ProfileId::new(), control.device),
        Actor {
            binding: koru_store_core::collaboration::BindingEvidenceId([3; 32]),
            ..actor.clone()
        },
    ] {
        assert!(
            authority
                .verify_history(workspace, &unbound, &message, &ours)
                .is_err(),
            "this device's key verified for an actor it is not bound as"
        );
    }
    control.bind(&[]);
    assert!(
        authority
            .verify_history(workspace, &actor, &message, &ours)
            .is_err()
    );
}

/// W1 decisive test 4 (and the revocation race on the new policy): a
/// publication that changes **only** the binding list — adding a Profile,
/// replacing this Profile's reference, removing it — is not acknowledged
/// before a held real-worker effect finished, the `ControlHost` mutex stays
/// free, and checks refuse while it drains. Then the other order: a list
/// change that lands first decides the next command. Removing (or replacing)
/// the Profile's binding refuses its next command; adding another does not.
#[test]
fn a_binding_list_change_drains_the_real_worker_before_it_is_acknowledged() {
    let local = Arc::new(LocalAuthority::new(Arc::new(Published)));
    let f = served(Arc::clone(&local), true);
    f.commit().unwrap();
    let profile = f.context.actor.profile;
    let here = identity_of(f.control.device);
    let own = origin_of(profile, here);
    let other = origin_of(ProfileId::new(), here);
    let chain =
        BindingReference::device_chain(profile, here, identity_of(DeviceId::new()), vec![edge()])
            .unwrap();
    let changes: [(&str, Vec<BindingReference>, bool); 3] = [
        ("add", vec![own.clone(), other.clone()], true),
        ("replace", vec![chain.clone()], false),
        ("remove", vec![], false),
    ];
    for (what, list, still) in changes {
        // Order 1: the effect is admitted first.
        let (entered, inside) = mpsc::channel();
        let (release, held) = mpsc::channel::<()>();
        let finished = Arc::new(AtomicBool::new(false));
        let effect_finished = Arc::clone(&finished);
        let publication = {
            let client = f.client.clone();
            let context = f.context.clone();
            f.runtime.spawn(async move {
                client
                    .publish_shared_content(context.target, context, move |_| {
                        let _ = entered.send(());
                        let _ = held.recv_timeout(BOUND);
                        effect_finished.store(true, Ordering::SeqCst);
                        Ok(())
                    })
                    .await
            })
        };
        inside.recv_timeout(BOUND).expect("the effect never ran");
        let (changed, acknowledged) = mpsc::channel();
        let revoker = Arc::clone(&f.control);
        let observed = Arc::clone(&finished);
        let next = list.clone();
        std::thread::spawn(move || {
            let response = revoker.bind(&next);
            let _ = changed.send((observed.load(Ordering::SeqCst), response));
        });
        if writer_queued(&local, &acknowledged).is_err() {
            panic!("the {what} was acknowledged while the effect was still running");
        }
        let probe = Arc::clone(&local);
        let probe_actor = f.context.actor.clone();
        assert!(bounded(move || {
            TrustedBindings::check_current(probe.as_ref(), WorkspaceId::new(), &probe_actor)
                .is_err()
        }));
        assert!(f.control.host.try_lock().is_ok());
        release.send(()).unwrap();
        let (finished_before_ack, _) = acknowledged
            .recv_timeout(BOUND)
            .expect("the list change never completed");
        assert!(
            finished_before_ack,
            "LocalBindingsApplied ({what}) returned before the admitted effect finished"
        );
        f.runtime.run(publication).unwrap().unwrap().unwrap();
        assert_eq!(f.commit().is_ok(), still, "{what}");

        // Order 2: the same change lands first, with nothing in flight.
        f.control.bind(std::slice::from_ref(&own));
        f.commit().unwrap();
        f.control.bind(&list);
        assert_eq!(f.commit().is_ok(), still, "{what}, landing first");
        f.control.bind(std::slice::from_ref(&own));
        f.commit().unwrap();
    }
    // An unchanged list only advances the sequence: acknowledged while an
    // admitted effect is still running.
    let (entered, inside) = mpsc::channel();
    let (release, held) = mpsc::channel::<()>();
    let publication = {
        let client = f.client.clone();
        let context = f.context.clone();
        f.runtime.spawn(async move {
            client
                .publish_shared_content(context.target, context, move |_| {
                    let _ = entered.send(());
                    let _ = held.recv_timeout(BOUND);
                    Ok(())
                })
                .await
        })
    };
    inside.recv_timeout(BOUND).unwrap();
    let republisher = Arc::clone(&f.control);
    let same = own.clone();
    bounded(move || republisher.bind(&[same]));
    release.send(()).unwrap();
    f.runtime.run(publication).unwrap().unwrap().unwrap();
    f.commit().unwrap();
}

/// W1 decisive test 9, the no-deadlock case on the new policy: inside an
/// admitted effect, with a binding-list revocation really queued on the
/// write side, the Store's nested calls return at once.
#[test]
fn nested_checks_never_wait_on_a_queued_binding_revocation() {
    let control = published();
    let mine = ProfileId::new();
    control.bind_origins(&[mine]);
    let actor = actor_on(mine, control.device);
    let authority = Arc::new(Verified(Arc::clone(&control.local)));
    let message = b"a governance fact this device signed".to_vec();
    let signature = key().sign_message(&message).as_bytes().to_vec();
    let workspace = WorkspaceId::new();
    let basis = ActivationBasis {
        workspace,
        actor: actor.clone(),
        authority_id: [4; 32],
    };
    let seal = seal_by(workspace, identity_of(control.device), &key());
    let revoker = Arc::clone(&control);
    let (current, activation, history, clock, revoked_after) = bounded(move || {
        let mut seen = None;
        let (revoked, done) = mpsc::channel();
        authority
            .with_current(workspace, &actor, &mut || {
                let revoker = Arc::clone(&revoker);
                let revoked = revoked.clone();
                std::thread::spawn(move || {
                    revoker.bind(&[]);
                    let _ = revoked.send(());
                });
                if writer_queued(&authority.0, &done).is_err() {
                    panic!("the binding revocation did not wait for this effect");
                }
                seen = Some((
                    authority.check_current(workspace, &actor).is_ok(),
                    authority
                        .check_sealed_activation(&basis, &evidence(&seal, Some(mine)))
                        .is_ok(),
                    authority
                        .verify_history(workspace, &actor, &message, &signature)
                        .is_ok(),
                    CurrentEvidence::now_ms(authority.0.as_ref()).is_ok(),
                ));
                Ok(())
            })
            .unwrap();
        let revoked_after = done.recv_timeout(BOUND).is_ok();
        let (current, activation, history, clock) = seen.unwrap();
        (current, activation, history, clock, revoked_after)
    });
    // Refused first, yet answered; history (the list is swapped only after
    // the drain) and the clock still answer.
    assert!(!current);
    assert!(!activation);
    assert!(history);
    assert!(clock);
    assert!(
        revoked_after,
        "the revocation never completed after the effect"
    );
    assert!(!allowed(&control.local, &actor_on(mine, control.device)));
}

/// A creation seal over `workspace` by `issuer`, signed with `signer`.
fn seal_by(workspace: WorkspaceId, issuer: DeviceIdentity, signer: &DeviceSigningKey) -> Seal {
    let allocation = Allocation {
        operation: uuid::Uuid::new_v4(),
        issuer,
        request_digest: [9; 32],
        workspace,
        manifest: DocumentId::new(),
        placement: uuid::Uuid::new_v4(),
        created_at_ms: at().millis(),
    };
    let signature = signer
        .sign_message(&allocation.canonical().unwrap())
        .as_bytes()
        .to_vec();
    Seal {
        allocation,
        signature,
    }
}

/// W1 decisive test 6, the verdict: a workspace this device sealed, placed in
/// the actor's Profile, permits a current actor; no seal, another issuer
/// (another device, or this device id under another key), a seal for another
/// workspace, a forged signature, a workspace placed in another Profile or
/// unassigned, a non-current actor, and a fence whose identity was cleared
/// all refuse.
#[test]
fn activation_needs_this_devices_seal_and_a_current_actor() {
    let control = published();
    let mine = ProfileId::new();
    control.bind_origins(&[mine]);
    let local = control.local.as_ref();
    let here = identity_of(control.device);
    let workspace = WorkspaceId::new();
    let basis = ActivationBasis {
        workspace,
        actor: actor_on(mine, control.device),
        authority_id: [4; 32],
    };
    let check = |basis: &ActivationBasis, seal: Option<&Seal>| {
        let read = ActivationEvidence {
            seal: seal.cloned(),
            placement: Some(basis.actor.profile),
        };
        TrustedBindings::check_sealed_activation(local, basis, &read).is_ok()
    };
    let ours = seal_by(workspace, here, &key());
    assert!(check(&basis, Some(&ours)));
    assert!(!check(&basis, None));
    assert!(TrustedBindings::check_activation(local, &basis).is_err());
    for placement in [None, Some(ProfileId::new())] {
        assert!(
            TrustedBindings::check_sealed_activation(local, &basis, &evidence(&ours, placement))
                .is_err(),
            "a workspace placed in {placement:?} permitted"
        );
    }
    let stranger = DeviceSigningKey::from_secret_bytes([8; 32]);
    let theirs = seal_by(
        workspace,
        DeviceIdentity {
            device: device_bytes(DeviceId::new()),
            public_key: *stranger.public_key().as_bytes(),
            endpoint: [6; 32],
        },
        &stranger,
    );
    let rekeyed = seal_by(
        workspace,
        DeviceIdentity {
            public_key: *stranger.public_key().as_bytes(),
            ..here
        },
        &stranger,
    );
    let elsewhere = seal_by(WorkspaceId::new(), here, &key());
    let mut forged = ours.clone();
    forged.allocation.created_at_ms += 1;
    for (what, seal) in [
        ("another issuer", theirs),
        ("this device id under another key", rekeyed),
        ("another workspace", elsewhere),
        ("a forged signature", forged),
    ] {
        assert!(!check(&basis, Some(&seal)), "{what} permitted");
    }
    let unbound = ActivationBasis {
        actor: actor_on(ProfileId::new(), control.device),
        ..basis.clone()
    };
    assert!(
        !check(&unbound, Some(&ours)),
        "a non-current actor permitted"
    );
    control.publish(CHANGED);
    assert!(!check(&basis, Some(&ours)), "permitted with no identity");
    control.refetch();
    assert!(
        !check(&basis, Some(&ours)),
        "permitted with no list after it"
    );
    control.bind_origins(&[mine]);
    assert!(check(&basis, Some(&ours)));
}

/// A real sealed workspace in `store`, through the Store's own creation path
/// with a seal this test key signs as `issuer`.
fn sealed_workspace(
    store: &mut crate::WorkerStore,
    profile: ProfileId,
    issuer: DeviceIdentity,
    signer: &DeviceSigningKey,
) -> WorkspaceId {
    struct Permit;
    impl koru_store_core::creation::PublicationAuthority for Permit {
        fn with_current(
            &self,
            _: &Allocation,
            effect: &mut dyn FnMut() -> Result<()>,
        ) -> Result<()> {
            effect()
        }
    }
    let request = Request {
        retry: Retry {
            operation: uuid::Uuid::new_v4(),
            issuer,
        },
        intent: Intent {
            profile,
            welcome: None,
            workspace: WorkspaceFields {
                name: "Sealed".into(),
                icon: None,
                color: None,
            },
        },
    };
    let mut seal = seal_by(WorkspaceId::new(), issuer, signer);
    seal.allocation.operation = request.retry.operation;
    seal.allocation.request_digest = request.intent.digest().unwrap();
    seal.signature = signer
        .sign_message(&seal.allocation.canonical().unwrap())
        .as_bytes()
        .to_vec();
    let basis = store.begin_workspace_creation(&request.intent).unwrap();
    store
        .complete_workspace_creation(basis, &request, &seal, &Permit)
        .unwrap()
        .workspace
        .id
}

/// W1 decisive test 6 through the Store: the Store reads the seal from the
/// workspace's own root catalog unit and hands it to the installed policy. A
/// workspace this device sealed starts an activation; one with no seal, and
/// one another device sealed, refuse; a Profile this device is not bound for
/// refuses on its own sealed workspace.
#[test]
fn the_store_hands_the_root_units_seal_to_the_activation_check() {
    let control = published();
    let state = memory_state(Composition::legacy_unsealed());
    let authority = Verified(Arc::clone(&control.local));
    let here = identity_of(control.device);
    let stranger = DeviceSigningKey::from_secret_bytes([8; 32]);
    let there = DeviceIdentity {
        device: device_bytes(DeviceId::new()),
        public_key: *stranger.public_key().as_bytes(),
        endpoint: [6; 32],
    };
    let mut store = state.store.lock().unwrap();
    let owner = store
        .create_profile("Owner", None, None, Locale::default(), at())
        .unwrap()
        .id;
    let other = store
        .create_profile("Other", None, None, Locale::default(), at())
        .unwrap()
        .id;
    control.bind_origins(&[owner]);
    let ours = sealed_workspace(&mut store, owner, here, &key());
    let theirs = sealed_workspace(&mut store, owner, there, &stranger);
    let unsealed = store.create_workspace(owner, "Plain", at()).unwrap().id;
    let unbound = sealed_workspace(&mut store, other, here, &key());
    assert_eq!(
        store
            .workspace_creation_seal(ours)
            .unwrap()
            .unwrap()
            .allocation
            .issuer,
        here
    );
    assert!(store.workspace_creation_seal(unsealed).unwrap().is_none());
    let mut prepare = |workspace: WorkspaceId, profile: ProfileId| {
        store.prepare_shared_activation(
            ActivationBasis {
                workspace,
                actor: actor_on(profile, control.device),
                authority_id: [4; 32],
            },
            [5; 16],
            DocumentId::new(),
            &authority,
            at(),
        )
    };
    prepare(ours, owner).expect("this device's sealed workspace refused");
    for (what, workspace, profile) in [
        ("sealed by another device", theirs, owner),
        ("without a seal", unsealed, owner),
        ("for an unbound Profile", unbound, other),
        ("of another Profile, by the bound one", unbound, owner),
    ] {
        assert_eq!(
            prepare(workspace, profile).map(|_| ()).unwrap_err().code(),
            Code::Forbidden,
            "{what}"
        );
    }
}

/// Review attack A: the actor bound for one Profile cannot activate a
/// workspace this device sealed inside another Profile (an older or synced
/// one, not bound here): the policy refuses on the evidence the Store reads,
/// and the Store refuses to prepare the genesis.
#[test]
fn a_bound_actor_activates_another_profiles_sealed_workspace() {
    let control = published();
    let state = memory_state(Composition::legacy_unsealed());
    let authority = Verified(Arc::clone(&control.local));
    let here = identity_of(control.device);
    let mut store = state.store.lock().unwrap();
    let owner = store
        .create_profile("Owner", None, None, Locale::default(), at())
        .unwrap()
        .id;
    let other = store
        .create_profile("Other", None, None, Locale::default(), at())
        .unwrap()
        .id;
    control.bind_origins(&[owner]);
    let foreign = sealed_workspace(&mut store, other, here, &key());
    assert_eq!(store.workspace(foreign).unwrap().owner, other);
    let basis = ActivationBasis {
        workspace: foreign,
        actor: actor_on(owner, control.device),
        authority_id: [4; 32],
    };
    let read = store.workspace_activation_evidence(foreign).unwrap();
    assert_eq!(read.placement, Some(other));
    let policy_permits =
        TrustedBindings::check_sealed_activation(control.local.as_ref(), &basis, &read).is_ok();
    let prepared = store
        .prepare_shared_activation(basis.clone(), [5; 16], DocumentId::new(), &authority, at())
        .is_ok();
    let begun = store
        .begin_sealed_activation(basis, [6; 16], DocumentId::new(), &authority, at())
        .is_ok();
    assert!(
        !policy_permits && !prepared && !begun,
        "Owner's actor may activate Other's workspace: policy permits = {policy_permits}, \
         Store prepared the genesis = {prepared}, began the sealed activation = {begun}"
    );
}

/// The genesis for `body`, signed by the test key directly: `sign_genesis`
/// asks the seal-less `check_activation`, which the production policy refuses.
fn signed(body: koru_store_core::collaboration::GenesisBody) -> SignedGenesis {
    let message = SignedGenesis::signing_bytes(&body).unwrap();
    SignedGenesis {
        body,
        signature: key().sign_message(&message).as_bytes().to_vec(),
    }
}

/// Review fix 1: activation follows the workspace's **current** placement,
/// read at prepare and again inside the fence at commit, on the
/// collaboration path and the sealed (shared-blob) path. A workspace this
/// device sealed in another Profile and moved into the bound one activates;
/// one moved out of it refuses; and a move between the prepare and the commit
/// (the signing wait, the only window in which a move can race: both run
/// under the Store mutex) refuses the commit.
#[test]
fn activation_follows_the_workspaces_current_placement() {
    let control = published();
    let state = memory_state(Composition::legacy_unsealed());
    let authority = Verified(Arc::clone(&control.local));
    let here = identity_of(control.device);
    let mut store = state.store.lock().unwrap();
    let owner = store
        .create_profile("Owner", None, None, Locale::default(), at())
        .unwrap()
        .id;
    let other = store
        .create_profile("Other", None, None, Locale::default(), at())
        .unwrap()
        .id;
    control.bind_origins(&[owner]);
    let basis = |workspace| ActivationBasis {
        workspace,
        actor: actor_on(owner, control.device),
        authority_id: [4; 32],
    };

    // Moved in: sealed inside Other, moved to Owner before sharing.
    let moved_in = sealed_workspace(&mut store, other, here, &key());
    store.move_workspace(moved_in, owner).unwrap();
    let body = store
        .prepare_shared_activation(
            basis(moved_in),
            [5; 16],
            DocumentId::new(),
            &authority,
            at(),
        )
        .expect("a workspace moved into the bound Profile refused");
    store
        .activate_shared_workspace(&signed(body), &authority, at())
        .expect("a workspace moved into the bound Profile did not activate");

    // Moved out: sealed in Owner, moved to Other.
    let moved_out = sealed_workspace(&mut store, owner, here, &key());
    store.move_workspace(moved_out, other).unwrap();
    for refused in [
        store
            .prepare_shared_activation(
                basis(moved_out),
                [5; 16],
                DocumentId::new(),
                &authority,
                at(),
            )
            .map(|_| ()),
        store
            .begin_sealed_activation(
                basis(moved_out),
                [6; 16],
                DocumentId::new(),
                &authority,
                at(),
            )
            .map(|_| ()),
    ] {
        assert_eq!(refused.unwrap_err().code(), Code::Forbidden);
    }

    // Moved between the prepare and the commit.
    let racing = sealed_workspace(&mut store, owner, here, &key());
    let body = store
        .prepare_shared_activation(basis(racing), [5; 16], DocumentId::new(), &authority, at())
        .unwrap();
    store.move_workspace(racing, other).unwrap();
    assert_eq!(
        store
            .activate_shared_workspace(&signed(body.clone()), &authority, at())
            .unwrap_err()
            .code(),
        Code::Forbidden,
        "the commit did not read the placement again"
    );
    // Moved back, the same genesis commits.
    store.move_workspace(racing, owner).unwrap();
    store
        .activate_shared_workspace(&signed(body), &authority, at())
        .unwrap();
}

/// Review attack B: a list the Agent judged under the previous evidence does
/// not bind under the new evidence. A fingerprint change (a hosted deletion
/// record, say, which is in the fingerprint and in the Agent's own check)
/// drops the list with the identity; the refresher reinstalls the same
/// identity, and nothing is current until the Agent's next list.
#[test]
fn a_fingerprint_change_rearms_the_previous_binding_list() {
    let control = published();
    let mine = ProfileId::new();
    control.bind_origins(&[mine]);
    let actor = actor_on(mine, control.device);
    assert!(allowed(&control.local, &actor));
    control.publish(CHANGED);
    assert!(!allowed(&control.local, &actor));
    control.refetch();
    assert!(
        !allowed(&control.local, &actor),
        "a list published under the previous evidence authorizes under the new one"
    );
    assert!(!historical(&control.local, &actor));
    // The list the Agent sends after the new snapshot binds again.
    control.bind_origins(&[mine]);
    assert!(allowed(&control.local, &actor));
    // A sequence-only snapshot (the evidence did not move) keeps it.
    control.publish(CHANGED);
    assert!(allowed(&control.local, &actor));
    // A device change forgets it too.
    let mut moved = control.snapshot(control.current(), 1_000, CHANGED);
    moved.local_device = DeviceId::new();
    control.local.authorized(&moved);
    assert!(
        control
            .local
            .feed
            .state
            .load()
            .unwrap()
            .inputs
            .unwrap()
            .bindings
            .is_empty()
    );
}

/// Review fix 2: re-arming, after a revoking snapshot, with the very list it
/// dropped needs no drain beyond the snapshot's own: it is acknowledged while
/// an admitted effect is still running. Any other list after a snapshot
/// drains as usual.
#[test]
fn rearming_the_same_list_after_a_snapshot_needs_no_second_drain() {
    let issuer = Issuer::answering(Err(Code::CreationUnavailable));
    let state = memory_state(required(&issuer));
    let local = Arc::new(LocalAuthority::new(Arc::new(Always)));
    let control = Control::new(
        &state,
        Arc::clone(&local),
        crate::daemon::test_store_client(),
    );
    *issuer.answer.lock().unwrap() = Ok(identity_of(control.device));
    control.open();
    control.publish(VOUCHED);
    control.refetch();
    let (mine, also) = (ProfileId::new(), ProfileId::new());
    let actor = actor_on(mine, control.device);
    control.bind_origins(&[mine]);
    assert!(historical(&local, &actor));

    let hold = |local: &Arc<LocalAuthority>| {
        let (entered, inside) = mpsc::channel();
        let (release, held) = mpsc::channel::<()>();
        let holder = Arc::clone(local);
        let held_actor = actor.clone();
        let effect = spawn_bounded(move || {
            holder.with_current(WorkspaceId::new(), &held_actor, &mut || {
                let _ = entered.send(());
                let _ = held.recv_timeout(BOUND);
                Ok(())
            })
        });
        inside.recv_timeout(BOUND).unwrap();
        (release, effect)
    };

    control.publish(CHANGED);
    control.refetch();
    assert!(!historical(&local, &actor), "the snapshot kept the list");
    let (release, effect) = hold(&local);
    let rearm = Arc::clone(&control);
    bounded(move || rearm.bind_origins(&[mine]));
    release.send(()).unwrap();
    effect.recv_timeout(BOUND).unwrap().unwrap();
    assert!(historical(&local, &actor), "the same list did not re-arm");

    // Another list after a snapshot drains before it is acknowledged.
    control.publish(VOUCHED);
    control.refetch();
    let (release, effect) = hold(&local);
    let (sent, acknowledged) = mpsc::channel();
    let changer = Arc::clone(&control);
    std::thread::spawn(move || {
        let _ = sent.send(changer.bind_origins(&[mine, also]));
    });
    if writer_queued(&local, &acknowledged).is_err() {
        panic!("a different list after a snapshot was acknowledged without a drain");
    }
    release.send(()).unwrap();
    acknowledged.recv_timeout(BOUND).unwrap();
    effect.recv_timeout(BOUND).unwrap().unwrap();
}

/// Review fix 4: a bridge that fails when the session starts is retried on
/// the refresher's own backoff while the session has no identity, with no
/// new publication; and a binding list that arrives with no identity runs the
/// fetch at once rather than waiting for the backoff.
#[test]
fn a_missing_identity_is_retried_on_a_backoff_and_when_a_list_arrives() {
    for by_list in [false, true] {
        let issuer = Issuer::answering(Err(Code::CreationUnavailable));
        let state = memory_state(required(&issuer));
        let local = Arc::new(LocalAuthority::new(Arc::new(Published)));
        let control = Control::new(
            &state,
            Arc::clone(&local),
            crate::daemon::test_store_client(),
        );
        let (calls, called) = mpsc::channel();
        *issuer.calls.lock().unwrap() = Some(calls);
        let runtime = TestRuntime::multi(1);
        // With `by_list`, the backoff is far past the bound: only the list can
        // trigger the second fetch inside it.
        let (first, longest) = if by_list {
            (BOUND * 6, BOUND * 6)
        } else {
            (Duration::from_millis(10), Duration::from_millis(40))
        };
        runtime.spawn(refresh_with_backoff(
            Arc::clone(&state),
            Arc::clone(&local),
            first,
            longest,
        ));
        control.open();
        control.publish(VOUCHED);
        assert_eq!(called.recv_timeout(BOUND).unwrap(), 1);
        assert!(local.identity().is_none());
        *issuer.answer.lock().unwrap() = Ok(identity_of(control.device));
        let mine = ProfileId::new();
        if by_list {
            control.bind_origins(&[mine]);
        }
        assert!(called.recv_timeout(BOUND).unwrap() >= 2, "no retry");
        wait_for_identity(&local);
        if !by_list {
            control.bind_origins(&[mine]);
        }
        assert!(allowed(&local, &actor_on(mine, control.device)));
    }
}

/// Wait, bounded, until the retention task has finished a pass for every
/// change made so far: its own completion signal, not a poll.
fn retention_settled(runtime: &TestRuntime, local: &LocalAuthority) {
    let target = *local.feed.retention.borrow();
    let mut done = local.retained.subscribe();
    runtime
        .run(async move { done.wait_for(|seen| *seen >= target).await.map(|_| ()) })
        .expect("the retention task stopped");
}

/// The reference the identity unit retains under `evidence`, if any.
fn retained(
    state: &AppState,
    profile: ProfileId,
    evidence: koru_store_core::collaboration::BindingEvidenceId,
) -> Option<BindingReference> {
    let store = state.store.lock().unwrap();
    let snapshot = store
        .profile_unit_snapshot(ProfileUnitRef::Identity { profile })
        .ok()?;
    IdentityManifest::from_snapshot(&snapshot)
        .ok()?
        .binding_reference(evidence)
        .ok()
}

fn identity_version(state: &AppState, profile: ProfileId) -> loro::VersionVector {
    state
        .store
        .lock()
        .unwrap()
        .profile_unit_version(ProfileUnitRef::Identity { profile })
        .unwrap()
}

/// W1 decisive test 7: the real retention task keeps a published binding in
/// its Profile's identity unit once it binds this device; republishing (and a
/// new identity) changes nothing in the unit; a binding the Store cannot
/// retain (its Profile is not here) still binds, and the other one is kept.
#[test]
fn the_store_retains_each_published_binding_once_and_never_decides_with_it() {
    let runtime = TestRuntime::multi(1);
    let issuer = Issuer::answering(Err(Code::CreationUnavailable));
    let state = memory_state(required(&issuer));
    let local = Arc::new(LocalAuthority::new(Arc::new(Published)));
    let control = Control::new(
        &state,
        Arc::clone(&local),
        crate::daemon::test_store_client(),
    );
    *issuer.answer.lock().unwrap() = Ok(identity_of(control.device));
    runtime.spawn(retain(Arc::clone(&state), Arc::clone(&local)));
    let (first, second) = {
        let mut store = state.store.lock().unwrap();
        (
            store
                .create_profile("First", None, None, Locale::default(), at())
                .unwrap()
                .id,
            store
                .create_profile("Second", None, None, Locale::default(), at())
                .unwrap()
                .id,
        )
    };
    let here = identity_of(control.device);
    let reference = origin_of(first, here);
    let evidence = reference.id().unwrap();
    control.open();
    control.publish(VOUCHED);
    // Published before the identity arrives: nothing binds yet, so nothing
    // is retained until the identity does.
    control.bind(std::slice::from_ref(&reference));
    let before = identity_version(&state, first);
    retention_settled(&runtime, &local);
    assert!(
        retained(&state, first, evidence).is_none(),
        "retained before the identity"
    );
    control.refetch();
    retention_settled(&runtime, &local);
    assert_eq!(retained(&state, first, evidence), Some(reference.clone()));
    let after = identity_version(&state, first);
    assert_ne!(before, after);

    // Republication, a fingerprint change and a fresh identity: the unit is
    // unchanged.
    control.bind(std::slice::from_ref(&reference));
    control.publish(CHANGED);
    control.refetch();
    let ghost = ProfileId::new();
    control.bind_origins(&[first, second, ghost]);
    let kept = origin_of(second, here).id().unwrap();
    retention_settled(&runtime, &local);
    assert!(retained(&state, second, kept).is_some());
    assert_eq!(identity_version(&state, first), after);
    assert_eq!(
        state
            .store
            .lock()
            .unwrap()
            .retain_profile_binding_reference(&reference)
            .unwrap(),
        evidence
    );
    assert_eq!(identity_version(&state, first), after);
    // The ghost Profile could not be retained in the same pass; it binds all
    // the same, and the others are untouched.
    assert!(allowed(&local, &actor_on(ghost, control.device)));
    assert!(allowed(&local, &actor_on(first, control.device)));
    // A binding that does not bind this device is never retained.
    let foreign = origin_of(first, identity_of(DeviceId::new()));
    control.bind(&[foreign.clone()]);
    retention_settled(&runtime, &local);
    assert!(retained(&state, first, foreign.id().unwrap()).is_none());
    assert_eq!(identity_version(&state, first), after);
}

/// W1 decisive test 8, on the Store side: a binding list the host refuses
/// (one Profile twice) leaves nothing bound: the fence withdraws the previous
/// list, draining a held effect, before the refusal is written; a valid list
/// binds again.
#[test]
fn a_refused_binding_list_withdraws_the_previous_one_before_the_refusal() {
    let control = published();
    let mine = ProfileId::new();
    control.bind_origins(&[mine]);
    let actor = actor_on(mine, control.device);
    assert!(allowed(&control.local, &actor));
    let (entered, inside) = mpsc::channel();
    let (release, held) = mpsc::channel::<()>();
    let finished = Arc::new(AtomicBool::new(false));
    let holder = Arc::clone(&control.local);
    let held_actor = actor.clone();
    let effect_finished = Arc::clone(&finished);
    let effect = spawn_bounded(move || {
        holder.with_current(WorkspaceId::new(), &held_actor, &mut || {
            let _ = entered.send(());
            let _ = held.recv_timeout(BOUND);
            effect_finished.store(true, Ordering::SeqCst);
            Ok(())
        })
    });
    inside.recv_timeout(BOUND).unwrap();
    let (refused, answered) = mpsc::channel();
    let sender = Arc::clone(&control);
    let observed = Arc::clone(&finished);
    let duplicate = entry(&origin_of(mine, identity_of(control.device)));
    std::thread::spawn(move || {
        let sequence = sender.sequence.fetch_add(1, Ordering::SeqCst) + 1;
        let response = sender.send_bindings(
            sender.current(),
            sequence,
            vec![duplicate.clone(), duplicate],
        );
        let _ = refused.send((observed.load(Ordering::SeqCst), response));
    });
    if writer_queued(&control.local, &answered).is_err() {
        panic!("the refusal was written while the effect was still running");
    }
    release.send(()).unwrap();
    let (finished_before, response) = answered.recv_timeout(BOUND).unwrap();
    assert_eq!(
        response,
        ControlResponse::Rejected {
            code: "malformed_local_bindings".into()
        }
    );
    assert!(
        finished_before,
        "refused before the admitted effect finished"
    );
    effect.recv_timeout(BOUND).unwrap().unwrap();
    assert!(!allowed(&control.local, &actor));
    assert!(!historical(&control.local, &actor));
    control.bind_origins(&[mine]);
    assert!(allowed(&control.local, &actor));
}

// ----------------------------------------------------------------------------
// Collaboration W3: governance format 3 verifies history from the unit, so
// this device's own history no longer depends on what it has published.

/// Activates anything and vouches for any current actor; refuses history,
/// which a format 3 unit never asks for.
struct Permissive;
impl Authority for Permissive {
    fn verify_history(&self, _: WorkspaceId, _: &Actor, _: &[u8], _: &[u8]) -> Result<()> {
        Err(refused())
    }
    fn check_current(&self, _: WorkspaceId, _: &Actor) -> Result<()> {
        Ok(())
    }
    fn check_activation(&self, _: &ActivationBasis) -> Result<()> {
        Ok(())
    }
    fn with_current(
        &self,
        _: WorkspaceId,
        _: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        effect()
    }
}

/// W3 decisive test 5: a format 3 workspace this device activated, read
/// through the real Store with the production local authority, verifies and
/// projects whatever the authority holds — no binding published, another
/// Profile bound instead, another device's fence altogether — while acting
/// still needs the local authority's current verdict for exactly this actor.
#[test]
fn this_devices_own_history_verifies_from_the_unit_whatever_is_published() {
    let control = published();
    let mut store = memory_store();
    let profile = store
        .create_profile("Owner", None, None, Locale::default(), at())
        .unwrap();
    let workspace = store
        .create_workspace(profile.id, "Shared", at())
        .unwrap()
        .id;
    let actor = actor_on(profile.id, control.device);
    let reference = origin_of(profile.id, identity_of(control.device));
    let mut prep = store
        .begin_sealed_activation(
            ActivationBasis {
                workspace,
                authority_id: [1; 32],
                actor: actor.clone(),
            },
            [4; 16],
            DocumentId::new(),
            &Permissive,
            at(),
        )
        .unwrap()
        .decode()
        .unwrap();
    assert!(prep.next_resource().is_none());
    prep.enable_invitations(reference).unwrap();
    let body = prep.signing_body().unwrap();
    let genesis = SignedGenesis {
        signature: key()
            .sign_message(&SignedGenesis::signing_bytes(&body).unwrap())
            .as_bytes()
            .to_vec(),
        body,
    };
    let sealed = prep.stage(genesis.clone(), &Permissive, at()).unwrap();
    store
        .commit_sealed_activation(&sealed, &Permissive)
        .unwrap();
    let rename = |name: &str| {
        let body = koru_store_core::collaboration::FactBody {
            workspace,
            governance: genesis.body.governance,
            genesis: genesis.id().unwrap(),
            actor: actor.clone(),
            issuer_generation: Generation::Initial,
            dependencies: Default::default(),
            action: koru_store_core::collaboration::Action::SetMemberProfile(
                koru_store_core::collaboration::MemberProfile {
                    icon: None,
                    name: name.into(),
                    color: None,
                },
            ),
        };
        koru_store_core::collaboration::SignedFact {
            signature: key()
                .sign_message(
                    &koru_store_core::collaboration::SignedFact::signing_bytes(&body).unwrap(),
                )
                .as_bytes()
                .to_vec(),
            body,
        }
    };
    let initial_name = rename("Owner");
    store
        .apply_governance_fact(&initial_name, &Permissive, at())
        .unwrap();

    let local = Verified(Arc::clone(&control.local));
    let reads = |store: &mut crate::WorkerStore, authority: &dyn Authority| {
        let members = store
            .shared_workspace_members(workspace, authority)
            .unwrap();
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].profile, profile.id);
        assert_eq!(members[0].pin, actor.binding);
        assert_eq!(members[0].name.as_deref(), Some("Owner"));
        store
            .shared_governance_projection(workspace, authority)
            .unwrap();
    };
    // Nothing published: history verifies; acting refuses.
    assert!(!historical(&control.local, &actor));
    reads(&mut store, &local);
    assert!(local.check_current(workspace, &actor).is_err());
    assert!(
        store
            .apply_governance_fact(&rename("Again"), &local, at())
            .is_err()
    );
    // Bound: it acts.
    control.bind_origins(&[profile.id]);
    // Serial Store calls do not imply causal order between signed facts.
    // Observe the initial name rather than racing it by random FactId.
    let mut bound_name = rename("Bound");
    bound_name
        .body
        .dependencies
        .insert(initial_name.id().unwrap());
    bound_name.signature = key()
        .sign_message(
            &koru_store_core::collaboration::SignedFact::signing_bytes(&bound_name.body).unwrap(),
        )
        .as_bytes()
        .to_vec();
    store
        .apply_governance_fact(&bound_name, &local, at())
        .unwrap();
    // Another Profile bound instead (this device no longer anchors this
    // one): history verifies, acting refuses.
    control.bind_origins(&[ProfileId::new()]);
    reads_named(&mut store, workspace, &local, "Bound");
    assert!(
        store
            .apply_governance_fact(&rename("Later"), &local, at())
            .is_err()
    );
    // Another device's fence (the identity changed): the same.
    let elsewhere = published();
    elsewhere.bind_origins(&[profile.id]);
    let other = Verified(Arc::clone(&elsewhere.local));
    reads_named(&mut store, workspace, &other, "Bound");
    assert!(other.check_current(workspace, &actor).is_err());
    // A fence that never saw a session at all.
    let cold = Verified(Arc::new(LocalAuthority::new(Arc::new(Published))));
    reads_named(&mut store, workspace, &cold, "Bound");
}

fn reads_named(
    store: &mut crate::WorkerStore,
    workspace: WorkspaceId,
    authority: &dyn Authority,
    name: &str,
) {
    let members = store
        .shared_workspace_members(workspace, authority)
        .unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].name.as_deref(), Some(name));
}

/// The fence reads exactly what the host's feed writes: one writer of auth's
/// identity state, and a fence that writes nothing of its own.
#[test]
fn the_fence_reads_what_a_hosted_feed_writes() {
    let feed = crate::identity_feed::IdentityFeed::new(Arc::new(koru_auth_server::Identity::new()));
    let local = LocalAuthority::reading(Arc::clone(&feed), Arc::new(Published));
    assert!(Arc::ptr_eq(local.auth(), feed.identity()));
    assert!(local.control_epoch().is_none());
    let session = ControlSessionId::new();
    let changes = local.changes();
    feed.begin(session);
    feed.authorized(&AuthorizationSnapshot {
        evidence_fingerprint: [9; 32],
        session_id: session,
        sequence: 1,
        local_device: DeviceId::new(),
        peers: vec![],
        local_build: None,
    });
    assert_eq!(local.control_epoch().map(|(live, _)| live), Some(session));
    assert!(local.is_live());
    feed.end(session);
    assert!(local.control_epoch().is_none());
    drop(changes);
}
