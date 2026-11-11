// SPDX-License-Identifier: MPL-2.0

//! Real in-memory SQLite, the real `dispatch::serve` worker, the real
//! `ControlHost` driven through the control handler `serve` itself uses, and a
//! real Ed25519 device key. No IPC socket, no disk, no telemetry. The binding
//! verdict is the only fake: [`Vouch`] stands in for the anchor decision that
//! production does not have, exactly where [`Unanchored`] sits.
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
//! the bridge call the test does see).

use super::*;
use crate::daemon::{StoreWorkerClient, WorkerCommand};
use crate::sync_control::{self, ReplicationRuntime};
use koru_device::DeviceSigningKey;
use koru_device::collaboration::Verified;
use koru_store_api::creation::{CreationIssuer, Issued, IssuerFuture};
use koru_store_core::admission::workspace::conformance;
use koru_store_core::collaboration::{Authority, BindingEvidenceId, Generation};
use koru_store_core::scoped_content::{
    AccessFence, Carrier, Ceiling, ContentBatch, Context as ContentContext, Target as ContentTarget,
};
use koru_store_core::{DocumentId, Locale};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use koru_sync_control::{
    CONTROL_PROTOCOL_VERSION, ControlHello, ControlHost, ControlRequest, ControlResponse,
};
use std::sync::atomic::{AtomicU64, AtomicUsize};
use std::sync::mpsc;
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

fn actor_on(profile: koru_store_core::ProfileId, device: DeviceId) -> Actor {
    Actor {
        profile,
        device: device_bytes(device),
        binding: BindingEvidenceId([3; 32]),
    }
}

/// The test verdict: vouches for exactly one evidence fingerprint.
struct Vouch([u8; 32]);
impl LocalBindings for Vouch {
    fn current(&self, inputs: &Inputs, _: &Actor) -> bool {
        inputs.fingerprint == self.0
    }
    fn activation(&self, inputs: &Inputs, _: &ActivationBasis) -> bool {
        inputs.fingerprint == self.0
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
                    local.barrier.try_write().is_ok(),
                    "the bridge fetch ran inside the fence"
                );
                assert!(
                    local.inputs.try_lock().is_ok(),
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
        Arc::new(Self {
            host: Arc::new(Mutex::new(ControlHost::default())),
            replication,
            store,
            local,
            creation: state.creation.clone(),
            device,
            session: Mutex::new(None),
            sequence: AtomicU64::new(0),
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
    let actor = actor_on(koru_store_core::ProfileId::new(), control.device);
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
        match local.barrier.try_read() {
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
    let actor = actor_on(koru_store_core::ProfileId::new(), control.device);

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
    let authority = Verified(scratch);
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
    // (with a fresh identity, as after any fingerprint change) and is revoked
    // again with no effect in flight; what follows refuses.
    f.control.publish(VOUCHED);
    f.control.refetch();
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
        &actor_on(koru_store_core::ProfileId::new(), control.device)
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
    let actor = actor_on(koru_store_core::ProfileId::new(), control.device);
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
    let actor = actor_on(koru_store_core::ProfileId::new(), control.device);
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
    // A fingerprint change clears the identity, so history refuses until the
    // fresh one lands (F4); then it verifies although the new fingerprint is
    // not vouched — history is not current authority.
    control.publish(CHANGED);
    assert!(
        authority
            .verify_history(workspace, &actor, &message, &mine)
            .is_err()
    );
    control.refetch();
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

/// Decisive test 7: the production composition. Even with a live session, a
/// published snapshot and this device's identity installed, `Unanchored`
/// refuses every collaboration command on the real worker, and the two
/// admission authorities stay absent. F8: a second install finds the slot
/// taken and wires nothing.
#[test]
fn the_production_composition_refuses_every_collaboration_command() {
    let staging = Arc::new(LocalAuthority::new(Arc::new(Vouch(VOUCHED))));
    let f = served(staging, false);
    let local = f
        .runtime
        .run(async { install(&f.state) })
        .expect("installed on a fresh state");
    assert!(f.state.collaboration_authority().is_some());
    assert!(f.state.workspace_admission().is_none());
    assert!(f.state.admission_authority().is_none());
    assert!(
        f.runtime.run(async { install(&f.state) }).is_none(),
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
    assert!(
        TrustedBindings::check_activation(
            local.as_ref(),
            &ActivationBasis {
                workspace: f.context.target.workspace,
                actor: f.context.actor.clone(),
                authority_id: [4; 32],
            }
        )
        .is_err()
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
            memory_store(),
            "<memory>".into(),
            "test".into(),
            at().millis(),
            koru_store_api::sessions::SessionTtl::DEFAULT,
            required(&issuer),
        )
    });
    let local = local.expect("the daemon installs its fence");
    let control = Control::new(&state, local, crate::daemon::test_store_client());
    *issuer.answer.lock().unwrap() = Ok(identity_of(control.device));
    let installed = state.collaboration_authority().expect("installed");
    let workspace = WorkspaceId::new();
    let actor = actor_on(koru_store_core::ProfileId::new(), control.device);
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
    installed
        .verify_history(workspace, &actor, &message, &signature)
        .expect("the installed authority did not see the control publication");
    // Production policy still binds no actor.
    assert!(installed.check_current(workspace, &actor).is_err());
    control.close(session);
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
    let actor = actor_on(koru_store_core::ProfileId::new(), control.device);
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
        local.barrier.read().is_ok(),
        "a read guard's unwind poisoned the barrier"
    );
    let revoker = Arc::clone(&control);
    bounded(move || revoker.publish(CHANGED));
    assert!(!allowed(&local, &actor));
    control.publish(VOUCHED);
    control.refetch();
    assert!(allowed(&local, &actor));
    assert!(!local.poison_reported.load(Ordering::SeqCst));

    // A poisoned barrier refuses every effect, says so once, a revocation
    // still completes, and nothing is ever admitted again.
    let poisoner = Arc::clone(&local);
    assert!(panics(move || {
        let _write = poisoner.barrier.write().unwrap();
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
    assert!(local.poison_reported.load(Ordering::SeqCst));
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
        let _leaf = poisoner.inputs.lock().unwrap();
        panic!("a swap panicked holding the leaf");
    }));
    assert!(!allowed(&control.local, &actor));
    assert!(control.local.poison_reported.load(Ordering::SeqCst));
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
