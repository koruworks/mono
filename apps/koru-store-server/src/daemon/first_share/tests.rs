// SPDX-License-Identifier: MPL-2.0

//! Production Published policy, real sealed Store creation, bounded worker
//! and real device signatures. Ordinary fixtures keep every byte in memory.
use super::*;
use koru_device::{DeviceId, DeviceSigningKey};
use koru_store_api::{
    creation::{Composition, CreationIssuer, Issued, IssuerFuture},
    signer::{RecordSigner, SignerFuture, SigningError, SigningPurpose},
};
use koru_store_core::creation::{
    Allocation, Intent, PublicationAuthority, Retry, Seal, WorkspaceFields,
};
use koru_store_core::profile_units::binding::DeviceIdentity;
use koru_store_core::service::Store;
use koru_store_core::{DocumentId, Locale, ProfileId};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use koru_sync_control::{
    AuthorizationSnapshot, ControlSessionId, LocalBinding, LocalBindingsSnapshot,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

const BOUND: Duration = Duration::from_secs(15);
fn at() -> Timestamp {
    Timestamp::from_millis(1000)
}
fn key() -> DeviceSigningKey {
    DeviceSigningKey::from_secret_bytes([71; 32])
}

struct Issuer(DeviceIdentity);
impl CreationIssuer for Issuer {
    fn context(&self) -> IssuerFuture<'_, DeviceIdentity> {
        Box::pin(async { Ok(self.0) })
    }
    fn issue(&self, _: koru_store_core::creation::Request) -> IssuerFuture<'_, Issued> {
        Box::pin(async { Err(Error::bare(Code::CreationUnavailable)) })
    }
}
struct Signer {
    state: Weak<AppState>,
    calls: AtomicUsize,
    fail_at: AtomicUsize,
}
impl RecordSigner for Signer {
    fn sign(&self, _: SigningPurpose, _: Actor, input: Vec<u8>) -> SignerFuture<'_> {
        Box::pin(async move {
            assert!(
                self.state.upgrade().unwrap().store.try_lock().is_ok(),
                "signing held the Store"
            );
            let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if call == self.fail_at.load(Ordering::SeqCst) {
                return Err(SigningError::Closed);
            }
            Ok(*key().sign_message(&input).as_bytes())
        })
    }
}
struct Permit;
impl PublicationAuthority for Permit {
    fn with_current(&self, _: &Allocation, effect: &mut dyn FnMut() -> Result<()>) -> Result<()> {
        effect()
    }
}
fn sealed(
    store: &mut crate::WorkerStore,
    profile: ProfileId,
    identity: DeviceIdentity,
) -> WorkspaceId {
    let request = koru_store_core::creation::Request {
        retry: Retry::fresh(identity),
        intent: Intent {
            profile,
            welcome: None,
            workspace: WorkspaceFields {
                name: "Shared".into(),
                icon: None,
                color: None,
            },
        },
    };
    let allocation = Allocation {
        operation: request.retry.operation,
        issuer: identity,
        request_digest: request.intent.digest().unwrap(),
        workspace: WorkspaceId::new(),
        manifest: DocumentId::new(),
        placement: uuid::Uuid::new_v4(),
        created_at_ms: at().millis(),
    };
    let seal = Seal {
        signature: key()
            .sign_message(&allocation.canonical().unwrap())
            .as_bytes()
            .to_vec(),
        allocation,
    };
    let basis = store.begin_workspace_creation(&request.intent).unwrap();
    store
        .complete_workspace_creation(basis, &request, &seal, &Permit)
        .unwrap()
        .workspace
        .id
}

struct Fixture {
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    signer: Arc<Signer>,
    admission: Arc<LocalAdmission>,
    client: StoreWorkerClient,
    worker: tokio::task::JoinHandle<()>,
    workspace: WorkspaceId,
    profile: ProfileId,
    identity: DeviceIdentity,
    device: DeviceId,
}
impl Fixture {
    async fn new() -> Self {
        let store = Store::open(
            SqliteCatalog::in_memory().unwrap(),
            SqliteBackend::in_memory(),
        )
        .unwrap();
        Self::with_store(store).await
    }
    async fn with_store(mut store: crate::WorkerStore) -> Self {
        let device = DeviceId::new();
        let identity = DeviceIdentity {
            device: *device.as_uuid().as_bytes(),
            public_key: *key().public_key().as_bytes(),
            endpoint: [72; 32],
        };
        let profile = store
            .create_profile("Work", None, None, Locale::default(), at())
            .unwrap()
            .id;
        store
            .set_profile_collaboration_display_name(profile, "Person")
            .unwrap();
        let workspace = sealed(&mut store, profile, identity);
        Self::start(store, device, identity, profile, workspace).await
    }
    async fn start(
        store: crate::WorkerStore,
        device: DeviceId,
        identity: DeviceIdentity,
        profile: ProfileId,
        workspace: WorkspaceId,
    ) -> Self {
        let state = Arc::new(
            AppState::new(store, "<memory>".into(), "sharing-test".into(), 1000)
                .with_creation(Composition::required(Some(Arc::new(Issuer(identity))))),
        );
        let local = Arc::new(LocalAuthority::new(Arc::new(
            super::super::local_authority::Published,
        )));
        assert!(
            state.set_collaboration_authority(Arc::new(koru_device::collaboration::Verified(
                local.clone()
            )))
        );
        assert!(state.set_local_member(local.clone()));
        let session = ControlSessionId::new();
        local.begin(session);
        local.authorized(&AuthorizationSnapshot {
            evidence_fingerprint: [73; 32],
            session_id: session,
            sequence: 1,
            local_device: device,
            peers: vec![],
            local_build: None,
        });
        local.refresh_identity(&state.creation).await;
        let reference =
            BindingReference::device_chain(profile, identity, identity, vec![]).unwrap();
        local.bindings_replaced(&LocalBindingsSnapshot {
            session_id: session,
            sequence: 2,
            local_device: device,
            bindings: vec![LocalBinding {
                profile,
                reference: reference.encode().unwrap(),
            }],
        });
        let signer = Arc::new(Signer {
            state: Arc::downgrade(&state),
            calls: AtomicUsize::new(0),
            fail_at: AtomicUsize::new(0),
        });
        assert!(state.set_record_signer(signer.clone()));
        let (requests, receiver) =
            tokio::sync::mpsc::channel(super::super::WORKER_COMMAND_CAPACITY);
        let client = StoreWorkerClient { requests };
        let admission = install(&state, client.clone(), local.clone());
        let worker = tokio::spawn(super::super::dispatch::serve(receiver, state.clone()));
        Self {
            client,
            admission,
            state,
            local,
            signer,
            worker,
            workspace,
            profile,
            identity,
            device,
        }
    }
    async fn status(&self) -> WorkspaceSharing {
        tokio::time::timeout(
            BOUND,
            self.state.sharing_service().unwrap().status(self.workspace),
        )
        .await
        .unwrap()
        .unwrap()
    }
    fn host(&self) -> Host {
        Host {
            state: Arc::downgrade(&self.state),
            client: self.client.clone(),
            local: self.local.clone(),
            admission: self.admission.clone(),
        }
    }
    async fn bind(&self, profiles: &[ProfileId]) {
        let session = ControlSessionId::new();
        self.local.begin(session);
        self.local.authorized(&AuthorizationSnapshot {
            evidence_fingerprint: [73; 32],
            session_id: session,
            sequence: 1,
            local_device: self.device,
            peers: vec![],
            local_build: None,
        });
        self.local.refresh_identity(&self.state.creation).await;
        self.local.bindings_replaced(&LocalBindingsSnapshot {
            session_id: session,
            sequence: 2,
            local_device: self.device,
            bindings: profiles
                .iter()
                .map(|profile| {
                    let reference = BindingReference::device_chain(
                        *profile,
                        self.identity,
                        self.identity,
                        vec![],
                    )
                    .unwrap();
                    LocalBinding {
                        profile: *profile,
                        reference: reference.encode().unwrap(),
                    }
                })
                .collect(),
        });
    }
    async fn share(&self, attempt: ShareWorkspace) -> Result<WorkspaceSharing> {
        tokio::time::timeout(
            BOUND,
            self.state
                .sharing_service()
                .unwrap()
                .share(self.workspace, attempt),
        )
        .await
        .unwrap()
    }
    fn receipt(&self) -> ActivationReceipt {
        self.state
            .store
            .lock()
            .unwrap()
            .shared_activation_receipt(
                self.workspace,
                self.state.collaboration_authority().unwrap().as_ref(),
            )
            .unwrap()
    }
    async fn stop(self) -> crate::WorkerStore {
        self.worker.abort();
        let _ = self.worker.await;
        drop(self.signer);
        drop(self.local);
        Arc::try_unwrap(self.state)
            .ok()
            .expect("no retained state")
            .store
            .into_inner()
            .unwrap()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_share_commits_pinned_genesis_name_and_both_fences_and_retries_exactly() {
    let f = Fixture::new().await;
    let attempt = ShareWorkspace::fresh(f.profile);
    assert_eq!(f.status().await.eligibility, Eligibility::Ready);
    let shared = f.share(attempt.clone()).await.unwrap();
    assert!(shared.shared && shared.complete);
    assert_eq!(shared.local_role, Some(MemberRole::Owner));
    assert_eq!(shared.members[0].display_name.as_deref(), Some("Person"));
    let receipt = f.receipt();
    assert!(receipt.genesis.body.issues_invitations());
    assert_eq!(receipt.genesis.body.governance, attempt.governance);
    assert_eq!(
        receipt.genesis.body.request_id,
        *attempt.request_id.as_bytes()
    );
    let calls = f.signer.calls.load(Ordering::SeqCst);
    assert!(f.share(attempt.clone()).await.unwrap().complete);
    assert_eq!(f.receipt(), receipt);
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), calls);
    assert_eq!(
        f.share(ShareWorkspace::fresh(f.profile))
            .await
            .unwrap_err()
            .code(),
        Code::IdempotencyConflict
    );
    // Real local-client operations now work for this Owner.
    let mut store = f.state.store.lock().unwrap();
    let id = store
        .local_client()
        .create_document(f.workspace, "Page", "page", None, None, at())
        .unwrap()
        .0;
    assert!(store.local_client().snapshot(f.workspace, id).is_ok());
    drop(store);
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_share_recovers_after_genesis_commit_and_get_remains_read_only() {
    let name = koru_sqlite::MemoryName::fresh("first-share-reopen");
    let _keeper = koru_sqlite::open_memory(&name).unwrap();
    let store = Store::open(
        SqliteCatalog::in_named_memory(&name).unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let f = Fixture::with_store(store).await;
    let attempt = ShareWorkspace::fresh(f.profile);
    f.signer.fail_at.store(2, Ordering::SeqCst); // genesis landed; name did not
    assert!(f.share(attempt.clone()).await.is_err());
    let receipt = f.receipt();
    let calls = f.signer.calls.load(Ordering::SeqCst);
    let pending = f.status().await;
    assert!(pending.shared && !pending.complete);
    assert_eq!(pending.pending_attempt, Some(attempt.clone()));
    assert_eq!(
        f.signer.calls.load(Ordering::SeqCst),
        calls,
        "GET resumed a mutation"
    );
    let other = f
        .state
        .store
        .lock()
        .unwrap()
        .create_profile("Other", None, None, Locale::default(), at())
        .unwrap()
        .id;
    f.bind(&[other]).await;
    let unauthorized = f.status().await;
    assert!(unauthorized.members.is_empty() && unauthorized.pending_attempt.is_none());
    assert!(f.share(attempt.clone()).await.is_err());
    f.bind(&[f.profile]).await;
    let (device, identity, profile, workspace) = (f.device, f.identity, f.profile, f.workspace);
    let backend = f.stop().await.into_backend();
    let store = Store::open(SqliteCatalog::in_named_memory(&name).unwrap(), backend).unwrap();
    let reopened = Fixture::start(store, device, identity, profile, workspace).await;
    assert_eq!(
        reopened.status().await.pending_attempt,
        Some(attempt.clone())
    );
    assert!(reopened.share(attempt).await.unwrap().complete);
    assert_eq!(reopened.receipt(), receipt, "retry replaced genesis");
    assert_eq!(
        reopened.signer.calls.load(Ordering::SeqCst),
        1,
        "retry signed genesis again"
    );
    reopened.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_share_refuses_unsealed_missing_name_and_prohibited_formats_without_signing() {
    for kind in [
        koru_core::explore::KIND_RUN,
        koru_core::explore::KIND_SCHEDULE,
        koru_core::explore::KIND_SOCIAL_POST,
        koru_core::explore::KIND_SOCIAL_CHANNEL,
    ] {
        let f = Fixture::new().await;
        f.state
            .store
            .lock()
            .unwrap()
            .create_document(f.workspace, "Unsupported", kind, None, None, at())
            .unwrap();
        assert_eq!(
            f.share(ShareWorkspace::fresh(f.profile))
                .await
                .unwrap()
                .eligibility,
            Eligibility::UnsupportedContent
        );
        assert_eq!(f.signer.calls.load(Ordering::SeqCst), 0);
        assert!(
            !f.state
                .store
                .lock()
                .unwrap()
                .has_shared_authority(f.workspace)
                .unwrap()
        );
        f.stop().await;
    }
    let mut f = Fixture::new().await;
    f.workspace = f
        .state
        .store
        .lock()
        .unwrap()
        .create_workspace(f.profile, "Legacy", at())
        .unwrap()
        .id;
    assert_eq!(
        f.status().await.eligibility,
        Eligibility::CreationSealMissing
    );
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), 0);
    f.stop().await;

    let mut f = Fixture::new().await;
    let profile = f
        .state
        .store
        .lock()
        .unwrap()
        .create_profile("Unnamed", None, None, Locale::default(), at())
        .unwrap()
        .id;
    f.workspace = sealed(&mut f.state.store.lock().unwrap(), profile, f.identity);
    f.bind(&[profile]).await;
    assert_eq!(
        f.share(ShareWorkspace::fresh(profile))
            .await
            .unwrap()
            .eligibility,
        Eligibility::NeedsName
    );
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), 0);
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_share_replays_every_partial_fence_boundary_without_a_new_genesis() {
    for checkpoint in 1..=4 {
        let name = koru_sqlite::MemoryName::fresh("first-share-fence-reopen");
        let _keeper = koru_sqlite::open_memory(&name).unwrap();
        let f = Fixture::with_store(
            Store::open(
                SqliteCatalog::in_named_memory(&name).unwrap(),
                SqliteBackend::in_memory(),
            )
            .unwrap(),
        )
        .await;
        let attempt = ShareWorkspace::fresh(f.profile);
        f.admission.interruption.store(checkpoint, Ordering::SeqCst);
        assert!(f.share(attempt.clone()).await.is_err());
        let receipt = f.receipt();
        let calls = f.signer.calls.load(Ordering::SeqCst);
        let status = f.status().await;
        assert_eq!(status.complete, checkpoint == 4);
        // The initial name side effect already committed before every fence
        // checkpoint. An exact recovery must not become a name-change command.
        f.state
            .store
            .lock()
            .unwrap()
            .set_profile_collaboration_display_name(f.profile, "Changed while pending")
            .unwrap();
        let (device, identity, profile, workspace) = (f.device, f.identity, f.profile, f.workspace);
        assert_eq!(calls, 2);
        let backend = f.stop().await.into_backend();
        let store = Store::open(SqliteCatalog::in_named_memory(&name).unwrap(), backend).unwrap();
        let reopened = Fixture::start(store, device, identity, profile, workspace).await;
        let status = reopened.share(attempt).await.unwrap();
        assert!(status.complete);
        assert_eq!(status.members[0].display_name.as_deref(), Some("Person"));
        assert_eq!(reopened.receipt(), receipt);
        assert_eq!(reopened.signer.calls.load(Ordering::SeqCst), 0);
        reopened.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_share_retry_before_any_commit_creates_only_one_genesis() {
    let f = Fixture::new().await;
    let attempt = ShareWorkspace::fresh(f.profile);
    f.signer.fail_at.store(1, Ordering::SeqCst);
    assert!(f.share(attempt.clone()).await.is_err());
    assert!(
        !f.state
            .store
            .lock()
            .unwrap()
            .has_shared_authority(f.workspace)
            .unwrap()
    );
    f.signer.fail_at.store(0, Ordering::SeqCst);
    assert!(f.share(attempt.clone()).await.unwrap().complete);
    assert_eq!(
        f.receipt().genesis.body.request_id,
        *attempt.request_id.as_bytes()
    );
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_share_refuses_non_rfc_random_ids_before_any_signing() {
    let f = Fixture::new().await;
    for governance in [false, true] {
        let mut attempt = ShareWorkspace::fresh(f.profile);
        let mut bytes = *attempt.request_id.as_bytes();
        bytes[8] = 0xc0; // Retain version 4, but use Microsoft's variant.
        let invalid = uuid::Uuid::from_bytes(bytes);
        if governance {
            attempt.governance = DocumentId::from_uuid(invalid);
        } else {
            attempt.request_id = invalid;
        }
        assert_eq!(
            f.share(attempt).await.unwrap_err().code(),
            Code::InvalidRequest
        );
    }
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), 0);
    f.stop().await;
}

/// Explicit isolated filesystem evidence; never selected by ordinary tests.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "file-backed: isolated activation/reopen and committed-read WAL probe"]
async fn first_share_native_wal_activation_reopen_and_committed_outcome_probe() {
    use koru_store_core::admission::{Digest, Invitation, Mode};
    let directory = tempfile::tempdir().unwrap();
    let catalog = directory.path().join("catalog.db");
    let store = Store::open(
        SqliteCatalog::open(&catalog).unwrap(),
        SqliteBackend::new(directory.path()),
    )
    .unwrap();
    let f = Fixture::with_store(store).await;
    let attempt = ShareWorkspace::fresh(f.profile);
    assert!(f.share(attempt.clone()).await.unwrap().complete);
    let receipt = f.receipt();
    let workspace_path = directory
        .path()
        .join("workspaces")
        .join(f.workspace.to_storage())
        .join("workspace.db");
    let sql = rusqlite::Connection::open(&workspace_path).unwrap();
    let mode: String = sql
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode.to_ascii_lowercase(), "wal");
    drop(sql);
    let owner = f.local.acting(f.workspace, f.profile).unwrap();
    let policy = InvitationPolicy {
        instance: koru_store_core::ids::AdmissionInvitationId::new(),
        mode: Mode::Open,
        role: Role::Viewer,
        disclosure: Disclosure {
            history: true,
            trash: true,
        },
        expires_at_ms: Timestamp::now().millis() + 60_000,
        secret_digest: [78; 32],
        redeemer: Designation {
            generation: 1,
            transfer: koru_store_core::ids::AdmissionTransferId::from_uuid(attempt.request_id),
        },
    };
    let authority = f.state.collaboration_authority().unwrap();
    let (_, projection) = f
        .state
        .store
        .lock()
        .unwrap()
        .read_shared_governance(f.workspace, authority.as_ref())
        .unwrap();
    let issue = f
        .state
        .sign_and_commit_fact(FactBody {
            workspace: f.workspace,
            governance: receipt.genesis.body.governance,
            genesis: receipt.genesis_id,
            actor: owner.clone(),
            issuer_generation: Generation::Initial,
            dependencies: projection.order.into_iter().collect(),
            action: Action::Issue(policy.clone()),
        })
        .await
        .unwrap();
    let request = Request {
        invitation: Invitation {
            target: Target::Workspace(f.workspace),
            instance: policy.instance,
            mode: policy.mode,
            policy: Digest(issue.id().unwrap().0),
            digest: policy.digest().unwrap(),
            expires_at_ms: policy.expires_at_ms,
        },
        claimant: f.profile,
        effect: policy.effect().unwrap(),
    };
    // The claim remains a test-owned local input, never production ingress.
    struct LocalRequest;
    impl admission::Authority for LocalRequest {
        fn verify_request(&self, _: &Request) -> Result<()> {
            Ok(())
        }
        fn verify_outcome(&self, _: &Outcome) -> Result<()> {
            Err(forbidden())
        }
        fn verify_change(&self, _: &Change) -> Result<()> {
            Err(forbidden())
        }
        fn with_current(
            &self,
            _: Target,
            _: &Actor,
            _: &mut dyn FnMut() -> Result<()>,
        ) -> Result<()> {
            Err(forbidden())
        }
    }
    let host = f.state.workspace_admission().unwrap();
    let reference = f.local.member_reference(f.profile).unwrap();
    let outcome = {
        let mut store = f.state.store.lock().unwrap();
        let coordinator = store
            .admission_coordinator(Target::Workspace(f.workspace))
            .unwrap()
            .unwrap();
        match store
            .workspace_admission_commit(
                &request,
                &owner,
                &reference,
                &coordinator,
                None,
                Timestamp::now(),
                authority.as_ref(),
                &LocalRequest,
                &host,
            )
            .unwrap()
        {
            admission::workspace::CommitReply::Outcome(outcome) => outcome,
            _ => panic!("local existing member did not commit a closure"),
        }
    };
    let (device, identity, profile, workspace) = (f.device, f.identity, f.profile, f.workspace);
    drop(host);
    drop(authority);
    drop(f.stop().await);
    let store = Store::open(
        SqliteCatalog::open(&catalog).unwrap(),
        SqliteBackend::new(directory.path()),
    )
    .unwrap();
    let reopened = Fixture::start(store, device, identity, profile, workspace).await;
    assert_eq!(reopened.receipt(), receipt);
    assert!(reopened.status().await.complete);
    let probe = reopened
        .state
        .store
        .lock()
        .unwrap()
        .prepare_admission_probe(workspace)
        .unwrap();
    // The committed read runs after releasing the Store mutex, on a fresh
    // connection to the WAL database, and sees the exact durable result.
    let writer = rusqlite::Connection::open(&workspace_path).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(probe.observe(&outcome).unwrap().matches(&outcome));
    writer.execute_batch("ROLLBACK").unwrap();
    drop(writer);
    reopened.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_share_concurrent_retries_use_the_committed_receipt() {
    let f = Fixture::new().await;
    let attempt = ShareWorkspace::fresh(f.profile);
    let (left, right) = tokio::join!(f.share(attempt.clone()), f.share(attempt.clone()));
    assert!(left.unwrap().complete);
    assert!(right.unwrap().complete);
    let receipt = f.receipt();
    assert_eq!(
        receipt.genesis.body.request_id,
        *attempt.request_id.as_bytes()
    );
    assert!(f.share(attempt).await.unwrap().complete);
    assert_eq!(f.receipt(), receipt);
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_share_duplicate_stale_name_preparation_accepts_only_the_exact_durable_name() {
    let f = Fixture::new().await;
    let attempt = ShareWorkspace::fresh(f.profile);
    f.signer.fail_at.store(2, Ordering::SeqCst);
    assert!(f.share(attempt.clone()).await.is_err());
    f.signer.fail_at.store(0, Ordering::SeqCst);
    let host = f.host();
    let first = host.inspect(f.workspace).await.unwrap();
    let stale = host.inspect(f.workspace).await.unwrap();
    assert!(first.status.members[0].display_name.is_none());
    assert!(stale.status.members[0].display_name.is_none());
    assert!(
        host.finish(f.workspace, attempt.clone(), first)
            .await
            .unwrap()
            .complete
    );
    let calls = f.signer.calls.load(Ordering::SeqCst);
    let receipt = f.receipt();
    assert!(
        host.finish(f.workspace, attempt, stale)
            .await
            .unwrap()
            .complete
    );
    assert_eq!(f.receipt(), receipt);
    assert_eq!(
        f.signer.calls.load(Ordering::SeqCst),
        calls,
        "duplicate reached the key"
    );
    let (_, projection) = f
        .state
        .store
        .lock()
        .unwrap()
        .read_shared_governance(
            f.workspace,
            f.state.collaboration_authority().unwrap().as_ref(),
        )
        .unwrap();
    assert_eq!(
        projection.profiles.len(),
        1,
        "duplicate published a second name"
    );
    drop(host);
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_share_completed_retry_does_not_republish_a_later_profile_name() {
    let f = Fixture::new().await;
    let attempt = ShareWorkspace::fresh(f.profile);
    assert!(f.share(attempt.clone()).await.unwrap().complete);
    let receipt = f.receipt();
    let authority = f.state.collaboration_authority().unwrap();
    let before = f
        .state
        .store
        .lock()
        .unwrap()
        .read_shared_governance(f.workspace, authority.as_ref())
        .unwrap()
        .1
        .order;
    let calls = f.signer.calls.load(Ordering::SeqCst);
    f.state
        .store
        .lock()
        .unwrap()
        .set_profile_collaboration_display_name(f.profile, "Changed later")
        .unwrap();
    let status = f.share(attempt).await.unwrap();
    assert!(status.complete);
    assert_eq!(status.members[0].display_name.as_deref(), Some("Person"));
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), calls);
    assert_eq!(f.receipt(), receipt);
    assert_eq!(
        f.state
            .store
            .lock()
            .unwrap()
            .read_shared_governance(f.workspace, authority.as_ref())
            .unwrap()
            .1
            .order,
        before
    );
    drop(authority);
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_share_precommit_retry_refuses_a_different_profile_and_recovers_when_moved_back() {
    let f = Fixture::new().await;
    let attempt = ShareWorkspace::fresh(f.profile);
    f.signer.fail_at.store(1, Ordering::SeqCst);
    assert!(f.share(attempt.clone()).await.is_err());
    let other = {
        let mut store = f.state.store.lock().unwrap();
        let other = store
            .create_profile("Other", None, None, Locale::default(), at())
            .unwrap()
            .id;
        store
            .set_profile_collaboration_display_name(other, "Other person")
            .unwrap();
        store.move_workspace(f.workspace, other).unwrap();
        other
    };
    f.bind(&[f.profile, other]).await;
    f.signer.fail_at.store(0, Ordering::SeqCst);
    let calls = f.signer.calls.load(Ordering::SeqCst);
    assert_eq!(
        f.share(attempt.clone()).await.unwrap_err().code(),
        Code::IdempotencyConflict
    );
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), calls);
    assert!(
        !f.state
            .store
            .lock()
            .unwrap()
            .has_shared_authority(f.workspace)
            .unwrap()
    );
    f.state
        .store
        .lock()
        .unwrap()
        .move_workspace(f.workspace, f.profile)
        .unwrap();
    assert!(f.share(attempt).await.unwrap().complete);
    assert_eq!(f.receipt().genesis.body.basis.actor.profile, f.profile);
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_share_production_member_seam_keeps_a_viewer_read_only() {
    // W9's foreign-install path is not built. Prepare its already-authorized
    // unit explicitly, then exercise only the real local Published seam.
    struct InstalledReplica;
    impl Authority for InstalledReplica {
        fn verify_history(&self, _: WorkspaceId, _: &Actor, _: &[u8], _: &[u8]) -> Result<()> {
            Err(forbidden())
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
    let mut store = Store::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let device = DeviceId::new();
    let identity = DeviceIdentity {
        device: *device.as_uuid().as_bytes(),
        public_key: *key().public_key().as_bytes(),
        endpoint: [72; 32],
    };
    let owner = store
        .create_profile("Owner", None, None, Locale::default(), at())
        .unwrap()
        .id;
    let viewer = store
        .create_profile("Viewer", None, None, Locale::default(), at())
        .unwrap()
        .id;
    store
        .set_profile_collaboration_display_name(viewer, "Viewer person")
        .unwrap();
    let workspace = sealed(&mut store, viewer, identity);
    let reference =
        |profile| BindingReference::device_chain(profile, identity, identity, vec![]).unwrap();
    let owner_actor = Actor {
        profile: owner,
        device: identity.device,
        binding: reference(owner).id().unwrap(),
    };
    let mut preparation = store
        .begin_sealed_activation(
            ActivationBasis {
                workspace,
                actor: owner_actor.clone(),
                authority_id: [79; 32],
            },
            [80; 16],
            DocumentId::new(),
            &InstalledReplica,
            at(),
        )
        .unwrap()
        .decode()
        .unwrap();
    preparation.enable_invitations(reference(owner)).unwrap();
    let body = preparation.signing_body().unwrap();
    let genesis = SignedGenesis {
        signature: key()
            .sign_message(&SignedGenesis::signing_bytes(&body).unwrap())
            .as_bytes()
            .to_vec(),
        body,
    };
    let prepared = preparation.stage(genesis, &InstalledReplica, at()).unwrap();
    let receipt = store
        .commit_sealed_activation(&prepared, &InstalledReplica)
        .unwrap();
    let body = FactBody {
        workspace,
        governance: receipt.genesis.body.governance,
        genesis: receipt.genesis_id,
        actor: owner_actor,
        issuer_generation: Generation::Initial,
        dependencies: Default::default(),
        action: Action::Grant {
            target: viewer,
            expected: None,
            role: Role::Viewer,
            pin: Some(reference(viewer).id().unwrap()),
        },
    };
    let grant = SignedFact {
        signature: key()
            .sign_message(&SignedFact::signing_bytes(&body).unwrap())
            .as_bytes()
            .to_vec(),
        body,
    };
    store
        .apply_governance_grant(&grant, &reference(viewer), &InstalledReplica, at())
        .unwrap();
    let f = Fixture::start(store, device, identity, viewer, workspace).await;
    let status = f.status().await;
    assert_eq!(status.local_role, Some(MemberRole::Viewer));
    assert!(!status.may_manage && status.pending_attempt.is_none());
    let mut store = f.state.store.lock().unwrap();
    let manifest = store.local_client().manifest_id(workspace).unwrap();
    assert!(store.local_client().snapshot(workspace, manifest).is_ok());
    assert!(store.local_client().documents(workspace).is_ok());
    assert!(
        store
            .local_client()
            .create_document(workspace, "Denied", "page", None, None, at())
            .is_err()
    );
    drop(store);
    assert!(f.share(ShareWorkspace::fresh(viewer)).await.is_err());
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_share_invalidates_prior_manifest_and_document_only_rooms_once_after_activation() {
    use koru_store_api::rooms::Room;
    use loro_protocol::protocol::{ProtocolMessage, RoomErrorCode};
    let f = Fixture::new().await;
    let (ordinary, foreign_only, unrelated, other) = {
        let mut store = f.state.store.lock().unwrap();
        let ordinary = store
            .create_document(f.workspace, "Ordinary", "page", None, None, at())
            .unwrap()
            .0;
        let foreign_only = store
            .create_document(f.workspace, "Foreign only", "page", None, None, at())
            .unwrap()
            .0;
        let other = store
            .create_workspace(f.profile, "Unrelated", at())
            .unwrap()
            .id;
        let unrelated = store
            .create_document(other, "Unrelated", "page", None, None, at())
            .unwrap()
            .0;
        (ordinary, foreign_only, unrelated, other)
    };
    let subscribe = |room: Room| {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        let who = f.state.rooms.next_connection();
        assert!(f.state.rooms.join(room, who, sender));
        receiver
    };
    let mut manifest = subscribe(Room::Manifest(f.workspace));
    let mut document = subscribe(Room::Document(ordinary));
    let mut foreign = subscribe(Room::Document(foreign_only));
    let mut unaffected = subscribe(Room::Document(unrelated));
    let mut unaffected_manifest = subscribe(Room::Manifest(other));
    let attempt = ShareWorkspace::fresh(f.profile);
    f.signer.fail_at.store(2, Ordering::SeqCst);
    assert!(
        f.share(attempt.clone()).await.is_err(),
        "follow-up must remain incomplete"
    );
    assert!(f.receipt().genesis.body.issues_invitations());
    for (receiver, room) in [
        (&mut manifest, Room::Manifest(f.workspace)),
        (&mut document, Room::Document(ordinary)),
        (&mut foreign, Room::Document(foreign_only)),
    ] {
        let frame = receiver
            .try_recv()
            .expect("durable activation did not invalidate existing subscriber");
        assert!(
            matches!(loro_protocol::encoding::try_decode(&frame), Some(ProtocolMessage::RoomError {
            room_id, code: RoomErrorCode::RejoinSuggested, ..
        }) if room_id == room.to_id()),
            "activation published something other than a scoped control"
        );
        assert!(receiver.try_recv().is_err());
    }
    assert!(unaffected.try_recv().is_err() && unaffected_manifest.try_recv().is_err());
    f.signer.fail_at.store(0, Ordering::SeqCst);
    assert!(f.share(attempt.clone()).await.unwrap().complete);
    assert!(f.share(attempt).await.unwrap().complete);
    assert!(
        manifest.try_recv().is_err() && document.try_recv().is_err() && foreign.try_recv().is_err(),
        "exact retry invalidated healthy rooms again"
    );
    f.stop().await;
}
