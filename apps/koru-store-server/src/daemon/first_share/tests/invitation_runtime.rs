// SPDX-License-Identifier: MPL-2.0

//! Real Edge registration/framing and production service/provider composition;
//! a controlled transport owner keeps all ordinary fixtures in memory.
use super::*;
use crate::daemon::invitations::protocol::{Message, Refusal};
use koru_network_edge::collaborator::{
    ADMIT_MARKER, EdgeCollaboratorPort, FrameDecoder, TAKEN_MARKER, collaborator_protocol,
    encode_frame,
};
use koru_network_edge::{
    CollaboratorAddress, CollaboratorPrincipal, EdgeError, NetworkEgress, NetworkPrincipal,
    NetworkTarget, ProtocolToken, TransportSession,
};
use std::{future::Future, pin::Pin};

struct Owner {
    failures_through: AtomicUsize,
    attempts: tokio::sync::watch::Sender<usize>,
    active: tokio::sync::watch::Sender<(u64, bool)>,
    ended: tokio::sync::watch::Sender<u64>,
    address: CollaboratorAddress,
}
impl Owner {
    fn new(endpoint: [u8; 32], failures: usize) -> Arc<Self> {
        Arc::new(Self {
            failures_through: AtomicUsize::new(failures),
            attempts: tokio::sync::watch::channel(0).0,
            active: tokio::sync::watch::channel((0, false)).0,
            ended: tokio::sync::watch::channel(0).0,
            address: CollaboratorAddress {
                endpoint_id: koru_device::ReplicationEndpointId::from_bytes(endpoint),
                relay_url: None,
                direct_addresses: vec!["192.0.2.72:4433".parse().unwrap()],
            },
        })
    }
    fn lose(&self) {
        let (token, _) = *self.active.borrow();
        self.active.send_replace((token, false));
        self.ended.send_replace(token);
    }
    async fn registered_after(&self, prior: u64) -> u64 {
        let mut active = self.active.subscribe();
        let result = tokio::time::timeout(
            BOUND,
            active.wait_for(|(token, live)| *live && *token > prior),
        )
        .await
        .unwrap()
        .unwrap();
        result.0
    }
}
impl NetworkEgress for Owner {
    fn open(
        &self,
        _: NetworkTarget,
        _: ProtocolToken,
    ) -> Pin<Box<dyn Future<Output = std::result::Result<TransportSession, EdgeError>> + Send + '_>>
    {
        Box::pin(async { Err(EdgeError::Closed) })
    }
    fn collaborator_local_address(
        &self,
    ) -> Pin<
        Box<dyn Future<Output = std::result::Result<CollaboratorAddress, EdgeError>> + Send + '_>,
    > {
        Box::pin(async { Ok(self.address.clone()) })
    }
    fn listen_collaborators(
        &self,
        _: u64,
        listening: bool,
    ) -> Pin<Box<dyn Future<Output = std::result::Result<u64, EdgeError>> + Send + 'static>> {
        if !listening {
            let (token, _) = *self.active.borrow();
            self.active.send_replace((token, false));
            self.ended.send_replace(token);
            return Box::pin(async move { Ok(token) });
        }
        let attempt = *self.attempts.borrow() + 1;
        self.attempts.send_replace(attempt);
        if attempt <= self.failures_through.load(Ordering::SeqCst) {
            return Box::pin(async { Err(EdgeError::Closed) });
        }
        self.active.send_replace((attempt as u64, true));
        Box::pin(async move { Ok(attempt as u64) })
    }
    fn collaborator_registration_ended(
        &self,
        _: u64,
        token: u64,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'static>> {
        let mut ended = self.ended.subscribe();
        Box::pin(async move {
            let _ = ended.wait_for(|seen| *seen >= token).await;
        })
    }
}
fn principal(endpoint: [u8; 32]) -> NetworkPrincipal {
    NetworkPrincipal::Collaborator {
        collaborator: CollaboratorPrincipal {
            endpoint_id: koru_device::ReplicationEndpointId::from_bytes(endpoint),
        },
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invitation_owned_composition_requires_port_and_signer_and_drains_before_dispatcher_stop() {
    let f = Fixture::new().await;
    f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
    crate::daemon::invitations::install(
        &f.state,
        f.client.clone(),
        f.local.clone(),
        f.admission.clone(),
    );
    assert!(
        crate::daemon::invitations::Listener::start(&f.state).is_none(),
        "missing port started ingress"
    );
    let owner = Owner::new(f.identity.endpoint, 0);
    let port = EdgeCollaboratorPort::new(owner.clone());
    let unsigned = Arc::new(AppState::new(
        Store::open(
            SqliteCatalog::in_memory().unwrap(),
            SqliteBackend::in_memory(),
        )
        .unwrap(),
        "<memory>".into(),
        "invitation-no-signer".into(),
        1000,
    ));
    assert!(unsigned.set_collaborator_port(Arc::new(port.clone())));
    crate::daemon::invitations::install(
        &unsigned,
        f.client.clone(),
        f.local.clone(),
        f.admission.clone(),
    );
    assert!(
        crate::daemon::invitations::Listener::start(&unsigned).is_none(),
        "missing signer started ingress"
    );
    assert_eq!(*owner.attempts.borrow(), 0);
    drop(unsigned);
    assert!(f.state.set_collaborator_port(Arc::new(port)));
    let listener = crate::daemon::invitations::Listener::start(&f.state).unwrap();
    owner.registered_after(0).await;
    tokio::time::timeout(BOUND, listener.stop())
        .await
        .unwrap()
        .unwrap();
    assert!(!owner.active.borrow().1);
    // This requires a live dispatcher: listener shutdown must precede it.
    assert_eq!(f.status().await.local_role, Some(MemberRole::Owner));
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invitation_runtime_registers_and_relistens_while_outbox_recovery_is_blocked_and_preview_drains()
 {
    let endpoint = koru_device::ReplicationEndpointSecret::generate().endpoint_id();
    let f = Fixture::with_store_endpoint(
        Store::open(
            SqliteCatalog::in_memory().unwrap(),
            SqliteBackend::in_memory(),
        )
        .unwrap(),
        *endpoint.as_bytes(),
    )
    .await;
    f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
    let owner = Owner::new(f.identity.endpoint, 1);
    let port = EdgeCollaboratorPort::new(owner.clone());
    assert!(f.state.set_collaborator_port(Arc::new(port.clone())));
    // Hold the first recovery command's reply forever. This models arbitrary
    // historical backlog without blocking Store, listener or authority guards.
    let (requests, mut paused) = tokio::sync::mpsc::channel(2);
    crate::daemon::invitations::install(
        &f.state,
        StoreWorkerClient { requests },
        f.local.clone(),
        f.admission.clone(),
    );
    let service = f.state.invitation_service().unwrap();
    let task = service.start_listener().unwrap();
    assert!(service.start_listener().is_none());
    let blocked_recovery = tokio::time::timeout(BOUND, paused.recv())
        .await
        .unwrap()
        .unwrap();
    let token = owner.registered_after(0).await;
    assert!(
        token >= 2,
        "a transient live-owner refusal was never retried"
    );
    assert!(f.state.store.try_lock().is_ok());
    let before = f.signer.calls.load(Ordering::SeqCst);
    let mut draft = koru_store_client::InvitationDraft::new(
        f.workspace,
        f.profile,
        koru_store_wire::InvitationMode::OneOff,
        MemberRole::Editor,
        Timestamp::now().millis() + 86400000,
    )
    .unwrap();
    draft
        .retain_preparation(
            service
                .prepare(f.workspace, draft.prepare_request().clone())
                .await
                .unwrap(),
        )
        .unwrap();
    let committed = service
        .commit(f.workspace, draft.commit_request().unwrap().clone())
        .await
        .unwrap();
    let code = draft.code(&committed).unwrap();
    let parsed = koru_store_core::admission::code::InvitationCode::parse(&code).unwrap();
    let (mut incoming, outgoing) = TransportSession::pair(
        principal([99; 32]),
        principal(f.identity.endpoint),
        collaborator_protocol(),
        2,
    );
    incoming.path.outbound = false;
    port.deliver(incoming);
    let TransportSession {
        send, mut receive, ..
    } = outgoing;
    let request = Message::PreviewRequest {
        workspace: f.workspace,
        instance: parsed.instance(),
        secret: koru_store_core::admission::code::InvitationSecret::from_bytes(
            *parsed.secret().expose(),
        )
        .unwrap(),
    }
    .encode()
    .unwrap();
    send.send(encode_frame(&request).unwrap()).await.unwrap();
    drop(send);
    let mut decoder = FrameDecoder::new();
    let mut frames = Vec::new();
    let mut admitted = false;
    tokio::time::timeout(BOUND, async {
        while let Some(chunk) = receive.recv().await.unwrap() {
            if chunk == TAKEN_MARKER.to_be_bytes() {
                continue;
            }
            if chunk == ADMIT_MARKER.to_be_bytes() {
                admitted = true;
                continue;
            }
            decoder.push(&chunk).unwrap();
            while let Some(frame) = decoder.next_frame().unwrap() {
                frames.push(Message::decode(&frame).unwrap());
            }
        }
    })
    .await
    .unwrap();
    assert!(!admitted, "preview promoted the transport before Accept");
    assert!(
        matches!(frames.as_slice(), [Message::PreviewSummary(summary)] if summary.workspace == f.workspace && summary.instance == parsed.instance())
    );
    assert_eq!(
        f.signer.calls.load(Ordering::SeqCst),
        before + 1,
        "preview signed or admitted anything"
    );
    owner.lose();
    owner.registered_after(token).await;
    service.stop_listener();
    tokio::time::timeout(BOUND, task).await.unwrap().unwrap();
    assert!(!owner.active.borrow().1);
    drop(blocked_recovery);
    drop(paused);
    drop(service);
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invitation_runtime_exhaustion_waits_for_explicit_local_retry_and_stop_drains_it() {
    let f = Fixture::new().await;
    f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
    let owner = Owner::new(f.identity.endpoint, usize::MAX);
    let port = EdgeCollaboratorPort::new(owner.clone());
    assert!(f.state.set_collaborator_port(Arc::new(port)));
    crate::daemon::invitations::install(
        &f.state,
        f.client.clone(),
        f.local.clone(),
        f.admission.clone(),
    );
    let service = f.state.invitation_service().unwrap();
    let task = service.start_listener().unwrap();
    let mut attempts = owner.attempts.subscribe();
    tokio::time::timeout(BOUND, attempts.wait_for(|count| *count == 4))
        .await
        .unwrap()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(
        *owner.attempts.borrow(),
        4,
        "dead-owner registration became a polling loop"
    );
    owner.failures_through.store(4, Ordering::SeqCst);
    let request = koru_store_wire::PrepareInvitation::Issue {
        expected_profile: f.profile,
        instance: koru_store_core::ids::AdmissionInvitationId::new(),
        mode: koru_store_wire::InvitationMode::OneOff,
        role: MemberRole::Viewer,
        history: true,
        trash: true,
        expires_at_ms: Timestamp::now().millis() + 86400000,
        secret_digest: [98; 32],
    };
    service.prepare(f.workspace, request).await.unwrap();
    owner.registered_after(4).await;
    service.stop_listener();
    tokio::time::timeout(BOUND, task).await.unwrap().unwrap();
    assert!(!owner.active.borrow().1);
    drop(service);
    f.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn invitation_pending_response_survives_finish_and_eof_after_designation_changes_during_signing()
 {
    use koru_store_core::admission::{Invitation, Mode, Request, code::InvitationSecret};
    use koru_store_core::ports::Catalog;
    let name = koru_sqlite::MemoryName::fresh("invitation-consent");
    let store = Store::open(
        SqliteCatalog::in_named_memory(&name).unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let f = Fixture::with_store(store).await;
    f.share(ShareWorkspace::fresh(f.profile)).await.unwrap();
    let owner = Owner::new(f.identity.endpoint, 0);
    let port = EdgeCollaboratorPort::new(owner.clone());
    assert!(f.state.set_collaborator_port(Arc::new(port.clone())));
    crate::daemon::invitations::install(
        &f.state,
        f.client.clone(),
        f.local.clone(),
        f.admission.clone(),
    );
    let service = f.state.invitation_service().unwrap();
    let listener = service.start_listener().unwrap();
    owner.registered_after(0).await;
    let instance = koru_store_core::ids::AdmissionInvitationId::new();
    let secret = InvitationSecret::from_bytes([121; 32]).unwrap();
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
    let remote_key = DeviceSigningKey::from_secret_bytes([122; 32]);
    let claimant = ProfileId::new();
    let identity = DeviceIdentity {
        device: [123; 16],
        public_key: *remote_key.public_key().as_bytes(),
        endpoint: [124; 32],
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
    let weak = Arc::downgrade(&f.state);
    let admission = f.admission.clone();
    let workspace = f.workspace;
    let custodian = body.actor.clone();
    *f.signer.before_return.lock().unwrap() = Some(Box::new(move || {
        let state = weak.upgrade().unwrap();
        let mut store = state.store.lock().unwrap();
        admission
            .with_owner(workspace, custodian.clone(), || {
                let expected = store.admission_fence(workspace)?.unwrap();
                let transfer = koru_store_core::ids::AdmissionTransferId::new();
                let fence = Change::Fence { expected, transfer };
                let fenced = admission.with_transition(fence.clone(), true, || {
                    store.change_workspace_admission(&fence, &custodian, admission.as_ref())
                })?;
                let activate = Change::Activate {
                    expected: fenced,
                    generation: 2,
                    transfer,
                };
                admission.with_transition(activate.clone(), true, || {
                    store.change_workspace_admission(&activate, &custodian, admission.as_ref())
                })?;
                Ok(())
            })
            .unwrap();
    }));
    let before = f.signer.calls.load(Ordering::SeqCst);
    let (mut incoming, outgoing) = TransportSession::pair(
        principal(identity.endpoint),
        principal(f.identity.endpoint),
        collaborator_protocol(),
        2,
    );
    incoming.path.outbound = false;
    port.deliver(incoming);
    let TransportSession {
        send, mut receive, ..
    } = outgoing;
    let begin = Message::BeginClaim {
        request: request.clone(),
        reference,
        secret,
    }
    .encode()
    .unwrap();
    send.send(encode_frame(&begin).unwrap()).await.unwrap();
    let mut decoder = FrameDecoder::new();
    let mut admitted = false;
    let challenge = tokio::time::timeout(BOUND, async {
        loop {
            let chunk = receive.recv().await.unwrap().unwrap();
            if chunk == TAKEN_MARKER.to_be_bytes() {
                continue;
            }
            if chunk == ADMIT_MARKER.to_be_bytes() {
                admitted = true;
                continue;
            }
            decoder.push(&chunk).unwrap();
            if let Some(frame) = decoder.next_frame().unwrap() {
                break Message::decode(&frame).unwrap();
            }
        }
    })
    .await
    .unwrap();
    let Message::Challenge {
        request: digest,
        nonce,
    } = challenge
    else {
        panic!("expected challenge");
    };
    assert_eq!(digest, request.digest());
    assert_ne!(nonce, [0; 32]);
    assert!(!admitted);
    assert_eq!(
        f.signer.calls.load(Ordering::SeqCst),
        before,
        "a challenge reserved or signed before acceptance proof"
    );
    assert!(
        SqliteCatalog::in_named_memory(&name)
            .unwrap()
            .admission_read(&request.key())
            .unwrap()
            .is_none()
    );
    let proof = remote_key.sign_message(
        &koru_device::collaboration::claim_proof::message(
            &request,
            &actor,
            &f.identity.endpoint,
            &nonce,
        )
        .unwrap(),
    );
    let proof = Message::ClaimProof {
        request: digest,
        signature: *proof.as_bytes(),
    }
    .encode()
    .unwrap();
    send.send(encode_frame(&proof).unwrap()).await.unwrap();
    drop(send);
    let mut responses = Vec::new();
    tokio::time::timeout(BOUND, async {
        while let Some(chunk) = receive.recv().await.unwrap() {
            if chunk == ADMIT_MARKER.to_be_bytes() {
                admitted = true;
                continue;
            }
            decoder.push(&chunk).unwrap();
            while let Some(frame) = decoder.next_frame().unwrap() {
                responses.push(Message::decode(&frame).unwrap());
            }
        }
    })
    .await
    .unwrap();
    assert!(matches!(
        responses.as_slice(),
        [Message::Refused(Refusal::Pending)]
    ));
    assert!(!admitted);
    assert!(
        SqliteCatalog::in_named_memory(&name)
            .unwrap()
            .admission_read(&request.key())
            .unwrap()
            .unwrap()
            .outcome
            .is_none()
    );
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
    service.stop_listener();
    tokio::time::timeout(BOUND, listener)
        .await
        .unwrap()
        .unwrap();
    drop(service);
    f.stop().await;
}
