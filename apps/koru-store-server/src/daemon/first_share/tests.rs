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
mod auth_ledger;
mod invitation_admin;
mod invitation_network;
mod invitation_runtime;
mod live_session;
mod members;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bootstrap_capture_detaches_complete_cut_and_checks_original_genesis_proof() {
    use koru_store_core::bootstrap::Identity;
    use koru_store_core::ports::WorkspaceRepo;
    let f = Fixture::new().await;
    let document = f
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .create_document(
            f.workspace,
            "Page",
            koru_core::explore::KIND_DOCUMENT,
            None,
            None,
            at(),
        )
        .unwrap()
        .0;
    f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
    let authority = f.state.collaboration_authority().unwrap();
    let host = f.state.workspace_admission().unwrap();
    let reference = f.local.member_reference(f.profile).unwrap();
    let actor = Actor {
        profile: f.profile,
        device: reference.actor().device,
        binding: reference.id().unwrap(),
    };
    let (source, receipt, token) = f
        .state
        .store
        .lock()
        .unwrap()
        .prepare_bootstrap_source(
            f.workspace,
            &actor,
            Generation::Initial,
            &host,
            authority.as_ref(),
        )
        .unwrap();
    let cut = source
        .capture_bootstrap_cut(
            &receipt,
            authority.as_ref(),
            &crate::daemon::shared_blobs::KoruReferences,
        )
        .unwrap();
    assert!(
        cut.index
            .index()
            .entries
            .iter()
            .any(|entry| entry.identity == Identity::Current { document })
    );
    let proof = source.initial_attachment_cut(&receipt).unwrap();
    let initial = koru_store_core::shared_blobs::InitialCut::decode(&proof).unwrap();
    assert!(initial.matches(&receipt.genesis.body).unwrap());
    for (ordinal, entry) in cut.index.index().entries.iter().enumerate() {
        if matches!(entry.identity, Identity::Current { .. }) {
            let (header, bytes) = cut.current(&source, ordinal as u64).unwrap();
            assert_eq!(header.length as usize, bytes.len());
            assert_eq!(header.cut, cut.index.digest());
        }
    }
    let mut published = 0;
    f.state
        .store
        .lock()
        .unwrap()
        .publish_governance_response(&token, &host, authority.as_ref(), &mut || {
            published += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(published, 1);
    drop(source);
    drop(authority);
    drop(host);
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "explicit isolated on-disk WAL writer-wait/cancellation fixture"]
async fn invitation_native_wal_cancel_after_admission_fence_refuses_after_writer_wait() {
    invitation_native_wal_interruption(false).await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "explicit disposable WAL writer-wait/original transport reset fixture"]
async fn invitation_native_wal_transport_reset_after_fence_refuses_after_writer_wait() {
    invitation_native_wal_interruption(true).await;
}
async fn invitation_native_wal_interruption(reset_transport: bool) {
    use crate::daemon::invitations::{authority::Lifetime, claims};
    use koru_store_core::admission::{Invitation, Mode, Request, code::InvitationSecret};
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(
        SqliteCatalog::open(&directory.path().join("catalog.db")).unwrap(),
        SqliteBackend::new(directory.path()),
    )
    .unwrap();
    let f = Fixture::with_store(store).await;
    f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
    crate::daemon::invitations::install(
        &f.state,
        f.client.clone(),
        f.local.clone(),
        f.admission.clone(),
    );
    let service = f.state.invitation_service().unwrap();
    let instance = koru_store_core::ids::AdmissionInvitationId::new();
    let secret = InvitationSecret::from_bytes([110; 32]).unwrap();
    let prepared = service
        .prepare(
            f.workspace,
            koru_store_wire::PrepareInvitation::Issue {
                expected_profile: f.profile,
                instance,
                mode: koru_store_wire::InvitationMode::OneOff,
                role: MemberRole::Viewer,
                history: true,
                trash: true,
                expires_at_ms: Timestamp::now().millis() + 86400000,
                secret_digest: secret.digest(f.workspace, instance),
            },
        )
        .await
        .unwrap();
    let body = prepared.attempt.body.clone();
    service.commit(f.workspace, prepared.attempt).await.unwrap();
    let Action::Issue(policy) = &body.action else {
        panic!("Issue");
    };
    let policy_id = SignedFact {
        body: body.clone(),
        signature: Vec::new(),
    }
    .id()
    .unwrap();
    let claimant = ProfileId::new();
    let remote_key = DeviceSigningKey::from_secret_bytes([111; 32]);
    let identity = DeviceIdentity {
        device: [112; 16],
        public_key: *remote_key.public_key().as_bytes(),
        endpoint: [113; 32],
    };
    let reference = BindingReference::device_chain(claimant, identity, identity, vec![]).unwrap();
    let actor = Actor {
        profile: claimant,
        device: identity.device,
        binding: reference.id().unwrap(),
    };
    let request = Request {
        invitation: Invitation {
            target: Target::Workspace(f.workspace),
            instance,
            mode: Mode::OneOff,
            policy: admission::Digest(policy_id.0),
            digest: policy.digest().unwrap(),
            expires_at_ms: policy.expires_at_ms,
        },
        claimant,
        effect: policy.effect().unwrap(),
    };
    let nonce = [114; 32];
    let proof = remote_key.sign_message(
        &koru_device::collaboration::claim_proof::message(
            &request,
            &actor,
            &f.identity.endpoint,
            &nonce,
        )
        .unwrap(),
    );
    let lifetime = Lifetime::new();
    let (session, custodian, coordinator) = claims::authenticate(
        &f.state,
        &f.local,
        request,
        reference,
        &secret,
        identity.endpoint,
        nonce,
        proof.as_bytes(),
        lifetime.clone(),
    )
    .unwrap();
    assert!(
        session.check().is_err(),
        "an unbound authenticated claim cannot dispatch"
    );
    let principal = |endpoint| koru_network_edge::NetworkPrincipal::Collaborator {
        collaborator: koru_network_edge::CollaboratorPrincipal {
            endpoint_id: koru_device::ReplicationEndpointId::from_bytes(endpoint),
        },
    };
    let (incoming, _outgoing) = koru_network_edge::TransportSession::pair(
        principal(identity.endpoint),
        principal(f.identity.endpoint),
        koru_network_edge::collaborator::collaborator_protocol(),
        2,
    );
    let transport_control = incoming.control();
    session.bind_transport(transport_control.clone()).unwrap();
    let path = directory
        .path()
        .join("workspaces")
        .join(f.workspace.to_storage())
        .join("workspace.db");
    let writer = rusqlite::Connection::open(&path).unwrap();
    let mode: String = writer
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(mode.to_ascii_lowercase(), "wal");
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let (signal, waiting) = tokio::sync::oneshot::channel();
    *f.admission.before_admission_effect.lock().unwrap() = Some(signal);
    let before = f.signer.calls.load(Ordering::SeqCst);
    let state = f.state.clone();
    let admission = f.admission.clone();
    let client = f.client.clone();
    let operation = tokio::spawn(async move {
        claims::resolve(&state, admission, client, session, custodian, coordinator).await
    });
    tokio::time::timeout(BOUND, waiting).await.unwrap().unwrap();
    assert!(!operation.is_finished());
    if reset_transport {
        transport_control.reset(91);
    } else {
        lifetime.cancel();
    } // immediate even while a blocking-pool drain is delayed
    writer.execute_batch("ROLLBACK").unwrap();
    let error = tokio::time::timeout(BOUND, operation)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(
        error.code(),
        Code::Forbidden,
        "the test must reach the post-writer cancellation check, not just SQLITE_BUSY"
    );
    lifetime.drain();
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), before + 1);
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
    assert_eq!(projection.active_role(claimant), None);
    assert_eq!(
        writer
            .query_row("SELECT COUNT(*) FROM admission_results", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        writer
            .query_row("SELECT COUNT(*) FROM admission_outbox", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    drop(writer);
    drop(service);
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invitation_issue_cancel_are_exact_replays_without_secret_storage() {
    use koru_store_wire::{InvitationMode, PrepareInvitation};
    let f = Fixture::new().await;
    f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
    crate::daemon::invitations::install(
        &f.state,
        f.client.clone(),
        f.local.clone(),
        f.admission.clone(),
    );
    let service = f.state.invitation_service().unwrap();
    let instance = koru_store_core::ids::AdmissionInvitationId::new();
    let request = PrepareInvitation::Issue {
        expected_profile: f.profile,
        instance,
        mode: InvitationMode::OneOff,
        role: MemberRole::Editor,
        history: true,
        trash: true,
        expires_at_ms: Timestamp::now().millis() + 86400000,
        secret_digest: [61; 32],
    };
    let before = f.signer.calls.load(Ordering::SeqCst);
    let prepared = service.prepare(f.workspace, request.clone()).await.unwrap();
    assert!(
        !prepared.redeemer_available,
        "no network owner is installed in this memory fixture"
    );
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), before);
    let body = prepared.attempt.body.clone();
    let committed = service
        .commit(f.workspace, prepared.attempt.clone())
        .await
        .unwrap();
    assert_eq!(committed.definitions, vec![body.clone()]);
    assert!(!committed.cancelled);
    let signed = f.signer.calls.load(Ordering::SeqCst);
    assert_eq!(signed, before + 1);
    service
        .commit(f.workspace, prepared.attempt.clone())
        .await
        .unwrap();
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), signed);
    assert_eq!(
        service
            .prepare(f.workspace, request)
            .await
            .unwrap()
            .attempt
            .body,
        body
    );
    let mut changed = prepared.attempt.clone();
    if let Action::Issue(policy) = &mut changed.body.action {
        policy.role = Role::Viewer;
    }
    assert!(service.commit(f.workspace, changed).await.is_err());
    let mut wrong = prepared.attempt;
    wrong.expected_profile = ProfileId::new();
    assert!(service.commit(f.workspace, wrong).await.is_err());
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), signed);
    let cancel = service
        .prepare(
            f.workspace,
            PrepareInvitation::Cancel {
                expected_profile: f.profile,
                instance,
            },
        )
        .await
        .unwrap();
    assert!(
        service
            .commit(f.workspace, cancel.attempt.clone())
            .await
            .unwrap()
            .cancelled
    );
    let after_cancel = f.signer.calls.load(Ordering::SeqCst);
    service.commit(f.workspace, cancel.attempt).await.unwrap();
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), after_cancel);
    assert!(service.read(f.workspace, instance).await.unwrap().cancelled);
    drop(service);
    f.stop().await;
}
fn at() -> Timestamp {
    Timestamp::from_millis(1000)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invitation_issue_drops_signed_candidate_if_placement_designation_or_expiry_changes_during_signing()
 {
    use koru_store_core::ports::Catalog;
    use koru_store_wire::{InvitationMode, PrepareInvitation};
    for boundary in 0..3 {
        let catalog_name = koru_sqlite::MemoryName::fresh("invitation-signing-fence");
        let store = Store::open(
            SqliteCatalog::in_named_memory(&catalog_name).unwrap(),
            SqliteBackend::in_memory(),
        )
        .unwrap();
        let f = Fixture::with_store(store).await;
        f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
        crate::daemon::invitations::install(
            &f.state,
            f.client.clone(),
            f.local.clone(),
            f.admission.clone(),
        );
        let service = f.state.invitation_service().unwrap();
        let instance = koru_store_core::ids::AdmissionInvitationId::new();
        let now = Timestamp::now().millis();
        let expiry = now + 86400000;
        f.admission.clock.store(now, Ordering::SeqCst);
        let prepared = service
            .prepare(
                f.workspace,
                PrepareInvitation::Issue {
                    expected_profile: f.profile,
                    instance,
                    mode: InvitationMode::OneOff,
                    role: MemberRole::Editor,
                    history: true,
                    trash: true,
                    expires_at_ms: expiry,
                    secret_digest: [91; 32],
                },
            )
            .await
            .unwrap();
        let other = f
            .state
            .store
            .lock()
            .unwrap()
            .create_profile("Other", None, None, Locale::default(), at())
            .unwrap()
            .id;
        let weak = Arc::downgrade(&f.state);
        let admission = f.admission.clone();
        let workspace = f.workspace;
        let actor = prepared.attempt.body.actor.clone();
        let changed_catalog = catalog_name.clone();
        *f.signer.before_return.lock().unwrap() = Some(Box::new(move || match boundary {
            0 => {
                let mut catalog = SqliteCatalog::in_named_memory(&changed_catalog).unwrap();
                let mut row = catalog.workspace(workspace).unwrap().unwrap();
                row.owner = other;
                catalog.put_workspace(&row).unwrap();
            }
            1 => {
                let state = weak.upgrade().unwrap();
                let mut store = state.store.lock().unwrap();
                let expected = store.admission_fence(workspace).unwrap().unwrap();
                let change = Change::Fence {
                    expected,
                    transfer: koru_store_core::ids::AdmissionTransferId::new(),
                };
                admission
                    .with_owner(workspace, actor.clone(), || {
                        admission.with_transition(change.clone(), true, || {
                            store.change_workspace_admission(&change, &actor, admission.as_ref())
                        })
                    })
                    .unwrap();
            }
            _ => admission.clock.store(expiry, Ordering::SeqCst),
        }));
        let before = f.signer.calls.load(Ordering::SeqCst);
        assert!(
            service.commit(f.workspace, prepared.attempt).await.is_err(),
            "boundary{boundary} released a signed candidate"
        );
        assert_eq!(
            f.signer.calls.load(Ordering::SeqCst),
            before + 1,
            "test did not cross the signing wait"
        );
        if boundary == 0 {
            let mut catalog = SqliteCatalog::in_named_memory(&catalog_name).unwrap();
            let mut row = catalog.workspace(f.workspace).unwrap().unwrap();
            row.owner = f.profile;
            catalog.put_workspace(&row).unwrap();
        }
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
        assert!(!projection.invitations.contains_key(&instance));
        drop(service);
        f.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invitation_claim_uses_authenticated_providers_and_one_atomic_result_then_replays_after_cancel()
 {
    use crate::daemon::{admission::Resolution, invitations::claims};
    use koru_store_core::admission::{Invitation, Mode, Request, Target, code::InvitationSecret};
    use koru_store_core::ports::Catalog;
    use koru_store_wire::{InvitationMode, PrepareInvitation};
    let name = koru_sqlite::MemoryName::fresh("invitation-result-recovery");
    // A named memory database survives only while a connection remains open.
    let keeper = SqliteCatalog::in_named_memory(&name).unwrap();
    let store = Store::open(
        SqliteCatalog::in_named_memory(&name).unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let f = Fixture::with_store(store).await;
    f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
    crate::daemon::invitations::install(
        &f.state,
        f.client.clone(),
        f.local.clone(),
        f.admission.clone(),
    );
    let service = f.state.invitation_service().unwrap();
    let instance = koru_store_core::ids::AdmissionInvitationId::new();
    let secret = InvitationSecret::from_bytes([81; 32]).unwrap();
    let prepared = service
        .prepare(
            f.workspace,
            PrepareInvitation::Issue {
                expected_profile: f.profile,
                instance,
                mode: InvitationMode::OneOff,
                role: MemberRole::Editor,
                history: true,
                trash: true,
                expires_at_ms: Timestamp::now().millis() + 86400000,
                secret_digest: secret.digest(f.workspace, instance),
            },
        )
        .await
        .unwrap();
    let body = prepared.attempt.body.clone();
    service.commit(f.workspace, prepared.attempt).await.unwrap();
    let Action::Issue(policy) = &body.action else {
        panic!("expected Issue");
    };
    let policy_id = SignedFact {
        body: body.clone(),
        signature: Vec::new(),
    }
    .id()
    .unwrap();
    let claimant = ProfileId::new();
    let remote_key = DeviceSigningKey::from_secret_bytes([82; 32]);
    let remote_identity = DeviceIdentity {
        device: [83; 16],
        public_key: *remote_key.public_key().as_bytes(),
        endpoint: [84; 32],
    };
    let reference =
        BindingReference::device_chain(claimant, remote_identity, remote_identity, vec![]).unwrap();
    let actor = Actor {
        profile: claimant,
        device: remote_identity.device,
        binding: reference.id().unwrap(),
    };
    let request = Request {
        invitation: Invitation {
            target: Target::Workspace(f.workspace),
            instance,
            mode: Mode::OneOff,
            policy: admission::Digest(policy_id.0),
            digest: policy.digest().unwrap(),
            expires_at_ms: policy.expires_at_ms,
        },
        claimant,
        effect: policy.effect().unwrap(),
    };
    let nonce = [85; 32];
    let proof = remote_key.sign_message(
        &koru_device::collaboration::claim_proof::message(
            &request,
            &actor,
            &f.identity.endpoint,
            &nonce,
        )
        .unwrap(),
    );
    let calls = f.signer.calls.load(Ordering::SeqCst);
    for (provided_secret, endpoint, signature) in [
        (&secret, [86; 32], proof.as_bytes().as_slice()),
        (&secret, remote_identity.endpoint, &[0; 64][..]),
    ] {
        assert!(
            claims::accept(
                &f.state,
                &f.local,
                f.admission.clone(),
                f.client.clone(),
                request.clone(),
                reference.clone(),
                provided_secret,
                endpoint,
                nonce,
                signature
            )
            .await
            .is_err()
        );
    }
    let wrong_secret = InvitationSecret::from_bytes([87; 32]).unwrap();
    assert!(
        claims::accept(
            &f.state,
            &f.local,
            f.admission.clone(),
            f.client.clone(),
            request.clone(),
            reference.clone(),
            &wrong_secret,
            remote_identity.endpoint,
            nonce,
            proof.as_bytes()
        )
        .await
        .is_err()
    );
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), calls);
    assert!(
        claims::accept(
            &f.state,
            &f.local,
            f.admission.clone(),
            f.client.clone(),
            request.clone(),
            reference.clone(),
            &secret,
            remote_identity.endpoint,
            [86; 32],
            proof.as_bytes()
        )
        .await
        .is_err(),
        "a proof from another challenge was replayed"
    );
    assert!(
        SqliteCatalog::in_named_memory(&name)
            .unwrap()
            .admission_read(&request.key())
            .unwrap()
            .is_none()
    );
    // Resource Grant/result/outbox commits, then coordinator observation is
    // interrupted. Reopen every Store/backend/provider before admin recovery.
    let preview_authority = f.state.collaboration_authority().unwrap();
    let preview_host = f.state.workspace_admission().unwrap();
    let preview = {
        let mut store = f.state.store.lock().unwrap();
        let (_, held) = store
            .read_shared_governance_unit(f.workspace, preview_authority.as_ref())
            .unwrap();
        let (preview, availability) = store
            .prepare_invitation_preview_publication(
                f.workspace,
                instance,
                &secret,
                &held.version(),
                &preview_host,
                preview_authority.as_ref(),
            )
            .unwrap();
        assert_eq!(
            availability,
            koru_store_core::service::InvitationPreviewAvailability::Available
        );
        preview
    };
    // Reserve only: governance has not changed. This proves the slot fence
    // independently of the governance row-version publication guard.
    {
        let _serialization = f.state.store.lock().unwrap();
        let mut catalog = SqliteCatalog::in_named_memory(&name).unwrap();
        let expected = catalog
            .admission_coordinator(Target::Workspace(f.workspace))
            .unwrap()
            .unwrap();
        catalog
            .admission_reserve(&request, &actor, &expected)
            .unwrap();
    }
    let mut stale_published = false;
    assert!(
        f.state
            .store
            .lock()
            .unwrap()
            .publish_governance_response(
                &preview,
                &preview_host,
                preview_authority.as_ref(),
                &mut || {
                    stale_published = true;
                    Ok(())
                },
            )
            .is_err()
    );
    assert!(!stale_published);
    f.admission.interruption.store(5, Ordering::SeqCst);
    assert!(
        claims::accept(
            &f.state,
            &f.local,
            f.admission.clone(),
            f.client.clone(),
            request.clone(),
            reference.clone(),
            &secret,
            remote_identity.endpoint,
            nonce,
            proof.as_bytes()
        )
        .await
        .is_err()
    );
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), calls + 1);
    let mut published = false;
    assert!(
        f.state
            .store
            .lock()
            .unwrap()
            .publish_governance_response(
                &preview,
                &preview_host,
                preview_authority.as_ref(),
                &mut || {
                    published = true;
                    Ok(())
                },
            )
            .is_err()
    );
    assert!(
        !published,
        "a changed slot published a stale available summary"
    );
    {
        let mut store = f.state.store.lock().unwrap();
        let (_, held) = store
            .read_shared_governance_unit(f.workspace, preview_authority.as_ref())
            .unwrap();
        let (_, availability) = store
            .prepare_invitation_preview_publication(
                f.workspace,
                instance,
                &secret,
                &held.version(),
                &preview_host,
                preview_authority.as_ref(),
            )
            .unwrap();
        assert_eq!(
            availability,
            koru_store_core::service::InvitationPreviewAvailability::Pending
        );
    }
    let (device, identity, profile, workspace) = (f.device, f.identity, f.profile, f.workspace);
    let coordinator_before = keeper
        .admission_coordinator(Target::Workspace(workspace))
        .unwrap();
    drop(service);
    let backend = f.stop().await.into_backend();
    assert!(keeper.workspace(workspace).unwrap().is_some());
    assert_eq!(
        keeper
            .admission_coordinator(Target::Workspace(workspace))
            .unwrap(),
        coordinator_before
    );
    let store = Store::open(SqliteCatalog::in_named_memory(&name).unwrap(), backend).unwrap();
    let f = Fixture::start(store, device, identity, profile, workspace).await;
    crate::daemon::invitations::install(
        &f.state,
        f.client.clone(),
        f.local.clone(),
        f.admission.clone(),
    );
    let service = f.state.invitation_service().unwrap();
    let recovered = claims::recover_workspace(
        &f.state,
        &f.local,
        f.admission.clone(),
        f.client.clone(),
        f.workspace,
    )
    .await
    .unwrap();
    assert_eq!(recovered.delivered, 1);
    assert_eq!(recovered.retained, 0);
    assert_eq!(
        f.signer.calls.load(Ordering::SeqCst),
        0,
        "restart recovery required a claimant or key"
    );
    assert_eq!(
        claims::recover_workspace(
            &f.state,
            &f.local,
            f.admission.clone(),
            f.client.clone(),
            f.workspace
        )
        .await
        .unwrap()
        .delivered,
        0
    );
    let nonce = [89; 32];
    let proof = remote_key.sign_message(
        &koru_device::collaboration::claim_proof::message(
            &request,
            &actor,
            &f.identity.endpoint,
            &nonce,
        )
        .unwrap(),
    );
    let (resolution, session) = claims::accept(
        &f.state,
        &f.local,
        f.admission.clone(),
        f.client.clone(),
        request.clone(),
        reference.clone(),
        &secret,
        remote_identity.endpoint,
        nonce,
        proof.as_bytes(),
    )
    .await
    .unwrap();
    let Resolution::Recorded(claim) = resolution else {
        panic!("claim not durably recorded");
    };
    let outcome = claim.outcome.unwrap();
    assert_eq!(outcome.terminal, admission::Terminal::Completed);
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), 0);
    let authority = f.state.collaboration_authority().unwrap();
    let (_, projection) = f
        .state
        .store
        .lock()
        .unwrap()
        .read_shared_governance(f.workspace, authority.as_ref())
        .unwrap();
    assert_eq!(projection.active_role(claimant), Some(Role::Editor));
    assert_eq!(projection.pin(claimant), Some(actor.binding));
    let probe = f
        .state
        .store
        .lock()
        .unwrap()
        .prepare_admission_probe(f.workspace)
        .unwrap();
    let observed = probe.observe(&outcome).unwrap();
    assert!(observed.matches(&outcome));
    // W9 consumes the exact W8 package, not an unsigned Outcome assertion.
    {
        use crate::daemon::invitations::protocol::admitted;
        let (receipt, held) = f
            .state
            .store
            .lock()
            .unwrap()
            .read_shared_governance_unit(f.workspace, authority.as_ref())
            .unwrap();
        let governance_bytes = held.snapshot().unwrap();
        let accepted = koru_store_core::adoption::Consent {
            workspace: f.workspace,
            instance,
            inviter: body.actor.profile,
            role: policy.role,
            mode: policy.mode,
            disclosure: policy.disclosure,
            expires_at_ms: policy.expires_at_ms,
            policy: policy_id,
            policy_digest: policy.digest().unwrap(),
            genesis: receipt.genesis_id,
        };
        let bytes = admitted::encode(
            &admitted::AdmittedMetadata {
                outcome: outcome.clone(),
                receipt,
            },
            observed.result_bytes(),
            &governance_bytes,
        )
        .unwrap();
        let expected = || admitted::Expected {
            accepted: &accepted,
            request: &request,
            actor: &actor,
            claimant_endpoint: &remote_identity.endpoint,
            provider_endpoint: &f.identity.endpoint,
        };
        let verified = admitted::decode(&bytes, expected(), authority.as_ref()).unwrap();
        assert_eq!(verified.metadata().outcome, outcome);
        assert_eq!(verified.result().request, request);
        assert_eq!(verified.result_bytes(), observed.result_bytes());
        assert_eq!(verified.governance().version(), held.version());
        assert_eq!(verified.governance_bytes(), governance_bytes);
        for field in 0..8 {
            let mut changed = accepted.clone();
            match field {
                0 => changed.genesis.0[0] ^= 1,
                1 => changed.policy.0[0] ^= 1,
                2 => changed.role = Role::Viewer,
                3 => changed.disclosure.history = false,
                4 => changed.expires_at_ms += 1,
                5 => changed.workspace = WorkspaceId::new(),
                6 => changed.inviter = ProfileId::new(),
                _ => changed.mode = Mode::Open,
            }
            assert!(
                admitted::decode(
                    &bytes,
                    admitted::Expected {
                        accepted: &changed,
                        ..expected()
                    },
                    authority.as_ref()
                )
                .is_err()
            );
        }
        for end in [0, 3, 4, bytes.len() - 1] {
            assert!(admitted::decode(&bytes[..end], expected(), authority.as_ref()).is_err());
        }
        let mut wrong_request = request.clone();
        wrong_request.claimant = ProfileId::new();
        assert!(
            admitted::decode(
                &bytes,
                admitted::Expected {
                    request: &wrong_request,
                    ..expected()
                },
                authority.as_ref()
            )
            .is_err()
        );
        assert!(
            admitted::decode(
                &bytes,
                admitted::Expected {
                    provider_endpoint: &[0; 32],
                    ..expected()
                },
                authority.as_ref()
            )
            .is_err()
        );
        assert!(
            admitted::decode(
                &bytes,
                admitted::Expected {
                    claimant_endpoint: &[0; 32],
                    ..expected()
                },
                authority.as_ref()
            )
            .is_err()
        );
        let mut wrong_actor = actor.clone();
        wrong_actor.binding.0[0] ^= 1;
        assert!(
            admitted::decode(
                &bytes,
                admitted::Expected {
                    actor: &wrong_actor,
                    ..expected()
                },
                authority.as_ref()
            )
            .is_err()
        );
        let mut changed = bytes.clone();
        changed[3] ^= 1;
        assert!(admitted::decode(&changed, expected(), authority.as_ref()).is_err());
    }
    // Capture authorization, then backpressure the response before queue
    // publication. Removal must refuse the pending frame after capacity frees.
    let host = f.state.workspace_admission().unwrap();
    let (_, _, publication) = f
        .state
        .store
        .lock()
        .unwrap()
        .prepare_governance_publication(f.workspace, &actor, &host, authority.as_ref())
        .unwrap();
    let principal = |endpoint| koru_network_edge::NetworkPrincipal::Collaborator {
        collaborator: koru_network_edge::CollaboratorPrincipal {
            endpoint_id: koru_device::ReplicationEndpointId::from_bytes(endpoint),
        },
    };
    let (server, client) = koru_network_edge::TransportSession::pair(
        principal(remote_identity.endpoint),
        principal(f.identity.endpoint),
        koru_network_edge::collaborator::collaborator_protocol(),
        1,
    );
    let server =
        koru_network_edge::collaborator::CollaboratorSession::from_transport(server).unwrap();
    let mut receiver =
        koru_network_edge::collaborator::CollaboratorSession::from_transport(client).unwrap();
    server.send_frame(b"already published").await.unwrap();
    let mut blocked = Box::pin(crate::daemon::invitations::channel::send_member(
        f.state.clone(),
        session.clone(),
        Arc::new(publication),
        &server,
        crate::daemon::invitations::protocol::Message::AdmittedChunk {
            index: 0,
            bytes: vec![1, 2, 3],
        },
    ));
    use std::future::Future as _;
    assert!(
        std::future::poll_fn(|cx| std::task::Poll::Ready(blocked.as_mut().poll(cx)))
            .await
            .is_pending()
    );
    let (_, held) = f
        .state
        .store
        .lock()
        .unwrap()
        .read_shared_governance_unit(f.workspace, authority.as_ref())
        .unwrap();
    let member = projection.members[&claimant];
    let removal = FactBody {
        workspace: f.workspace,
        governance: body.governance,
        genesis: body.genesis,
        actor: body.actor.clone(),
        issuer_generation: body.issuer_generation,
        dependencies: held.facts().unwrap().keys().copied().collect(),
        action: Action::Remove {
            target: claimant,
            expected: Expected {
                generation: member.0,
                predecessor: member.1,
            },
        },
    };
    f.state.sign_and_commit_fact(removal).await.unwrap();
    assert_eq!(
        receiver.recv_frame().await.unwrap(),
        Some(b"already published".to_vec())
    );
    assert!(
        blocked.await.is_err(),
        "late frame escaped the current-cut fence"
    );
    server.finish();
    assert_eq!(receiver.recv_frame().await.unwrap(), None);
    assert!(
        f.state
            .store
            .lock()
            .unwrap()
            .prepare_governance_publication(f.workspace, &actor, &host, authority.as_ref())
            .is_err(),
        "old outcome replay authorized a fresh snapshot after removal"
    );
    drop(host);
    drop(session);
    let cancel = service
        .prepare(
            f.workspace,
            PrepareInvitation::Cancel {
                expected_profile: f.profile,
                instance,
            },
        )
        .await
        .unwrap();
    service.commit(f.workspace, cancel.attempt).await.unwrap();
    let calls = f.signer.calls.load(Ordering::SeqCst);
    let nonce = [88; 32];
    let proof = remote_key.sign_message(
        &koru_device::collaboration::claim_proof::message(
            &request,
            &actor,
            &f.identity.endpoint,
            &nonce,
        )
        .unwrap(),
    );
    let (resolution, session) = claims::accept(
        &f.state,
        &f.local,
        f.admission.clone(),
        f.client.clone(),
        request,
        reference,
        &secret,
        remote_identity.endpoint,
        nonce,
        proof.as_bytes(),
    )
    .await
    .unwrap();
    assert!(matches!(resolution, Resolution::Recorded(claim) if claim.outcome == Some(outcome)));
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), calls);
    drop(session);
    drop(service);
    drop(authority);
    f.stop().await;
}
fn key() -> DeviceSigningKey {
    DeviceSigningKey::from_secret_bytes([71; 32])
}

/// One request to the Store's real routes as the trusted local caller the
/// app is, with every scope: its status and its JSON body.
async fn call(
    state: &Arc<AppState>,
    method: &str,
    uri: String,
    body: serde_json::Value,
) -> (axum::http::StatusCode, serde_json::Value) {
    call_as(state, koru_store_core::model::Scope::ALL, method, uri, body).await
}

/// [`call`] as a caller holding only `scopes`.
async fn call_as(
    state: &Arc<AppState>,
    scopes: &[koru_store_core::model::Scope],
    method: &str,
    uri: String,
    body: serde_json::Value,
) -> (axum::http::StatusCode, serde_json::Value) {
    use tower::ServiceExt;
    let mut request = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(axum::body::Body::from(serde_json::to_vec(&body).unwrap()))
        .unwrap();
    request
        .extensions_mut()
        .insert(koru_store_api::auth::Caller {
            scopes: scopes.to_vec(),
            label: "test".into(),
        });
    let response = tokio::time::timeout(
        BOUND,
        koru_store_api::router_for_trusted_requests(state.clone()).oneshot(request),
    )
    .await
    .unwrap()
    .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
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
    fact_calls: AtomicUsize,
    fail_at: AtomicUsize,
    missing_creation_seal: std::sync::atomic::AtomicBool,
    before_return: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}
impl RecordSigner for Signer {
    fn sign(&self, purpose: SigningPurpose, actor: Actor, input: Vec<u8>) -> SignerFuture<'_> {
        Box::pin(async move {
            // Concurrent pure status reads may briefly own Store. A bounded
            // independent acquisition proves that the caller did not retain
            // it across this Agent wait, without mistaking another reader's
            // legitimate turn for a same-call-chain deadlock.
            let state = self.state.upgrade().unwrap();
            tokio::time::timeout(
                BOUND,
                tokio::task::spawn_blocking(move || {
                    drop(state.store.lock().unwrap());
                }),
            )
            .await
            .expect("signing held the Store across Agent wait")
            .unwrap();
            let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
            if call == self.fail_at.load(Ordering::SeqCst) {
                return Err(SigningError::Closed);
            }
            if purpose == SigningPurpose::Genesis
                && self.missing_creation_seal.load(Ordering::SeqCst)
            {
                return Err(SigningError::Refused(
                    koru_store_api::signer::SigningRefusal::NotSealedHere,
                ));
            }
            if matches!(&purpose, SigningPurpose::Fact) {
                self.fact_calls.fetch_add(1, Ordering::SeqCst);
            }
            let message = match purpose {
                SigningPurpose::ClaimProof => {
                    let split = input.len().checked_sub(64).unwrap();
                    let request =
                        koru_device::collaboration::claim_proof::decode(&input[..split]).unwrap();
                    let inviter = input[split..split + 32].try_into().unwrap();
                    let nonce = input[split + 32..].try_into().unwrap();
                    koru_device::collaboration::claim_proof::message(
                        &request, &actor, &inviter, &nonce,
                    )
                    .unwrap()
                }
                _ => input,
            };
            let signature = *key().sign_message(&message).as_bytes();
            let effect = self.before_return.lock().unwrap().take();
            if let Some(effect) = effect {
                effect();
            }
            Ok(signature)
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
    sealed_with(store, profile, identity, &key())
}
/// [`sealed`] under the device key `key`, which `identity` names.
fn sealed_with(
    store: &mut crate::WorkerStore,
    profile: ProfileId,
    identity: DeviceIdentity,
    key: &DeviceSigningKey,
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
        signature: key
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
    /// This root's auth: the Store's governance ledger and the identity
    /// state the local authority reads, composed as the daemon composes them.
    auth: Arc<koru_auth_server::RootAuth>,
    /// The Store following auth's gate, as the daemon composes it; dropped
    /// first when the fixture stops.
    follower: Option<crate::auth::Follower>,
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
    async fn with_store(store: crate::WorkerStore) -> Self {
        Self::with_store_endpoint(store, [72; 32]).await
    }
    async fn with_store_endpoint(mut store: crate::WorkerStore, endpoint: [u8; 32]) -> Self {
        let device = DeviceId::new();
        let identity = DeviceIdentity {
            device: *device.as_uuid().as_bytes(),
            public_key: *key().public_key().as_bytes(),
            endpoint,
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
        Self::start_with(store, device, identity, profile, workspace, None).await
    }
    /// [`Self::start`] with `signer` installed as the record signer instead of
    /// the in-process one (whose key is [`key`]); `signer` still exists, unused.
    async fn start_with(
        mut store: crate::WorkerStore,
        device: DeviceId,
        identity: DeviceIdentity,
        profile: ProfileId,
        workspace: WorkspaceId,
        record_signer: Option<Arc<dyn RecordSigner>>,
    ) -> Self {
        let auth = koru_auth_server::in_memory();
        store.set_governance_ledger(Arc::new(crate::auth::Ledger::new(auth.clone())));
        let state = Arc::new(
            AppState::new(store, "<memory>".into(), "sharing-test".into(), 1000)
                .with_creation(Composition::required(Some(Arc::new(Issuer(identity))))),
        );
        let local = Arc::new(LocalAuthority::over(
            Arc::clone(auth.identity()),
            Arc::new(super::super::local_authority::Published),
        ));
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
            fact_calls: AtomicUsize::new(0),
            fail_at: AtomicUsize::new(0),
            missing_creation_seal: std::sync::atomic::AtomicBool::new(false),
            before_return: Mutex::new(None),
        });
        match record_signer {
            Some(record_signer) => assert!(state.set_record_signer(record_signer)),
            None => assert!(state.set_record_signer(signer.clone())),
        }
        let (requests, receiver) =
            tokio::sync::mpsc::channel(super::super::WORKER_COMMAND_CAPACITY);
        let client = StoreWorkerClient { requests };
        let admission = install(&state, client.clone(), local.clone());
        let follower = crate::auth::follow(&state, auth.clone());
        let worker = tokio::spawn(super::super::dispatch::serve(receiver, state.clone()));
        Self {
            client,
            admission,
            state,
            follower,
            auth,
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
            appearance_turns: AppearanceTurns::default(),
            unavailable_seals: Mutex::default(),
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
        self.stop_with_store_drain(false).await
    }

    async fn stop_with_store_drain(mut self, drain: bool) -> crate::WorkerStore {
        drop(self.follower.take());
        self.worker.abort();
        let _ = self.worker.await;
        drop(self.signer);
        drop(self.local);
        // The gate follower holds the state only during a reload it already
        // started; let that finish.
        let follower_until = tokio::time::Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&self.state) > 1 && tokio::time::Instant::now() < follower_until {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        if drain {
            // The listener and dispatch task are closed. A blocking Store turn
            // that already started can still hold the state until it completes.
            tokio::time::timeout(Duration::from_secs(5), async {
                while Arc::strong_count(&self.state) > 1 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("Store turns did not release the fixture state during shutdown");
        }
        let state = Arc::try_unwrap(self.state).ok().expect("no retained state");
        state.store.into_inner().unwrap()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_share_remembers_a_missing_agent_seal_until_control_is_replaced() {
    let f = Fixture::new().await;
    let attempt = ShareWorkspace::fresh(f.profile);
    f.signer.fail_at.store(1, Ordering::SeqCst);
    assert!(f.share(attempt.clone()).await.is_err());
    assert_eq!(f.status().await.eligibility, Eligibility::Ready);
    f.signer.missing_creation_seal.store(true, Ordering::SeqCst);
    assert_eq!(
        f.share(attempt.clone()).await.unwrap().eligibility,
        Eligibility::NotLocalOrigin
    );
    assert_eq!(f.status().await.eligibility, Eligibility::NotLocalOrigin);
    let (session, epoch) = f.local.control_epoch().unwrap();
    f.local.authorized(&AuthorizationSnapshot {
        evidence_fingerprint: [73; 32],
        session_id: session,
        sequence: 3,
        local_device: f.device,
        peers: vec![],
        local_build: None,
    });
    assert_eq!(f.local.control_epoch(), Some((session, epoch)));
    assert_eq!(f.status().await.eligibility, Eligibility::NotLocalOrigin);
    assert_eq!(
        f.share(attempt.clone()).await.unwrap().eligibility,
        Eligibility::NotLocalOrigin
    );
    assert_eq!(f.signer.calls.load(Ordering::SeqCst), 2);
    f.signer
        .missing_creation_seal
        .store(false, Ordering::SeqCst);
    f.bind(&[f.profile]).await;
    assert_eq!(f.status().await.eligibility, Eligibility::Ready);
    assert!(f.share(attempt).await.unwrap().complete);
    drop(f.stop().await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn first_share_commits_pinned_genesis_name_and_both_fences_and_retries_exactly() {
    let f = Fixture::new().await;
    let attempt = ShareWorkspace::fresh(f.profile);
    assert_eq!(f.status().await.eligibility, Eligibility::Ready);
    let shared = f.share(attempt.clone()).await.unwrap();
    assert!(shared.shared && shared.complete);
    assert_eq!(shared.local_role, Some(MemberRole::Owner));
    // Confirmation enables sharing; signed appearance uses the Profile name.
    assert_eq!(shared.members[0].display_name.as_deref(), Some("Work"));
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
    // Auth holds the same governance, finalized, and answers for it without
    // the Store: the Owner is a member there, acting from this device.
    let members = f
        .auth
        .members(f.workspace)
        .expect("auth holds the workspace");
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].view.profile, f.profile);
    assert_eq!(members[0].view.name.as_deref(), Some("Work"));
    assert!(matches!(
        f.auth.local_standing(f.workspace, f.profile),
        koru_auth_server::LocalStanding::Member {
            role: koru_store_core::collaboration::Role::Owner,
            ..
        }
    ));
    assert_eq!(
        f.auth.view(f.workspace).unwrap().key.genesis,
        receipt.genesis_id
    );
    f.stop().await;
}

/// Version history is closed for a shared workspace, so automatic history
/// leaves its documents alone instead of failing (and warning) on each pass;
/// the same document is captured as before while the workspace is private.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn automatic_history_leaves_a_shared_workspace_alone() {
    let f = Fixture::new().await;
    let document = f
        .state
        .store
        .lock()
        .unwrap()
        .local_client()
        .create_document(f.workspace, "Page", "page", None, None, at())
        .unwrap()
        .0;
    let source = crate::projection::StoreSource::new(f.state.clone(), true);
    assert!(
        source.run_due_history_for_tests(f.workspace, document),
        "a private document is captured and stays scheduled"
    );
    let history = |store: &mut crate::WorkerStore| {
        store
            .history_entries(f.workspace, document, None, 10)
            .map(|e| e.len())
    };
    let private = history(&mut f.state.store.lock().unwrap()).unwrap();
    assert!(private >= 1, "the private capture was recorded");
    f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
    assert!(
        !source.run_due_history_for_tests(f.workspace, document),
        "a shared document is dropped from the schedule, not retried"
    );
    drop(source);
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
            .rename_profile(f.profile, "Changed while pending")
            .unwrap();
        let (device, identity, profile, workspace) = (f.device, f.identity, f.profile, f.workspace);
        assert_eq!(calls, 2);
        let backend = f.stop().await.into_backend();
        let store = Store::open(SqliteCatalog::in_named_memory(&name).unwrap(), backend).unwrap();
        let reopened = Fixture::start(store, device, identity, profile, workspace).await;
        let status = reopened.share(attempt).await.unwrap();
        assert!(status.complete);
        assert_eq!(status.members[0].display_name.as_deref(), Some("Work"));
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
        .rename_profile(f.profile, "Changed later")
        .unwrap();
    let status = f.share(attempt).await.unwrap();
    assert!(status.complete);
    assert_eq!(status.members[0].display_name.as_deref(), Some("Work"));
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
