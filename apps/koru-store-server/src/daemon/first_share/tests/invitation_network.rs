// SPDX-License-Identifier: MPL-2.0

//! Explicit isolated network gate: real QUIC, bridge framing and Owner service.
use super::*;
use crate::daemon::invitations::protocol::{Message, ResultBuffer};
use koru_network_bridge::wire::{Link, Side};
use koru_network_edge::collaborator::{
    ADMIT_MARKER, EdgeCollaboratorPort, TAKEN_MARKER, encode_frame,
};
use koru_network_edge::{
    CollaboratorAddress, EdgeError, NetworkEgress, NetworkIngress, NetworkTarget, PathKind,
    ProtocolToken, TransportSession,
};
use koru_network_iroh::{IrohNetworkConfig, RelayProviderConfig, RuntimeHandle};

#[derive(Default)]
struct Ingress {
    link: Mutex<Option<Link>>,
    paths: Mutex<Vec<PathKind>>,
}
impl NetworkIngress for Ingress {
    fn admit(&self, session: TransportSession) -> std::result::Result<(), EdgeError> {
        self.paths.lock().unwrap().push(session.path.kind);
        self.link
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .admit(session)
            .map_err(|_| EdgeError::Closed)
    }
}
struct Egress(RuntimeHandle);
impl NetworkEgress for Egress {
    fn open(
        &self,
        target: NetworkTarget,
        protocol: ProtocolToken,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = std::result::Result<TransportSession, EdgeError>>
                + Send
                + '_,
        >,
    > {
        Box::pin(self.0.open_product_session(target, protocol))
    }
    fn collaborator_local_address(
        &self,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = std::result::Result<CollaboratorAddress, EdgeError>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async {
            let address = self.0.endpoint_addr().ok_or(EdgeError::Closed)?;
            Ok(CollaboratorAddress {
                endpoint_id: koru_device::ReplicationEndpointId::from_bytes(*address.id.as_bytes()),
                relay_url: address.relay_urls().next().map(ToString::to_string),
                direct_addresses: address.ip_addrs().copied().collect(),
            })
        })
    }
    fn listen_collaborators(
        &self,
        owner: u64,
        listening: bool,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = std::result::Result<u64, EdgeError>> + Send + 'static>,
    > {
        Box::pin(self.0.listen_collaborators(owner, listening))
    }
    fn collaborator_registration_ended(
        &self,
        owner: u64,
        token: u64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>> {
        Box::pin(self.0.collaborator_registration_ended(owner, token))
    }
}
async fn eventually(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(BOUND, async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
async fn next(recv: &mut iroh::endpoint::RecvStream) -> Option<Message> {
    loop {
        let mut header = [0; 4];
        match recv.read_exact(&mut header).await {
            Ok(()) => {}
            Err(iroh::endpoint::ReadExactError::FinishedEarly(0)) => return None,
            Err(error) => panic!("response read: {error}"),
        }
        let length = u32::from_be_bytes(header);
        assert_ne!(
            length, TAKEN_MARKER,
            "Agent Taken control escaped onto QUIC"
        );
        assert_ne!(
            length, ADMIT_MARKER,
            "Agent Admit control escaped onto QUIC"
        );
        assert!(length > 0 && length <= 65536);
        let mut bytes = vec![0; length as usize];
        recv.read_exact(&mut bytes).await.unwrap();
        return Some(Message::decode(&bytes).unwrap());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "explicit isolated two-endpoint QUIC/bridge direct and local relay gate"]
async fn invitation_network_direct_and_relay_preview_then_accept_commits_one_verified_result() {
    for relay_only in [false, true] {
        let relay = if relay_only {
            Some(
                koru_relay_test_support::TestRelayServer::start()
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        let config = IrohNetworkConfig {
            relay_provider: relay
                .as_ref()
                .map(|relay| RelayProviderConfig::CustomUrls(vec![relay.url().to_string()]))
                .unwrap_or(RelayProviderConfig::Disabled),
            ..IrohNetworkConfig::isolated()
        };
        let ingress = Arc::new(Ingress::default());
        let runtime = RuntimeHandle::spawn_with_opaque_ingress(config, ingress.clone());
        runtime.set_collaborator_loopback(true);
        let endpoint = koru_device::ReplicationEndpointSecret::generate();
        runtime.provision_endpoint(endpoint.secret_bytes());
        eventually(|| runtime.endpoint_addr().is_some()).await;
        if relay_only {
            eventually(|| {
                matches!(
                    runtime.status().relay,
                    koru_network_iroh::RelayConnectionStatus::Connected { .. }
                )
            })
            .await;
            eventually(|| {
                runtime
                    .endpoint_addr()
                    .is_some_and(|address| address.relay_urls().next().is_some())
            })
            .await;
        }
        let (agent_stream, gateway_stream) = tokio::io::duplex(1024 * 1024);
        let agent = Link::attach(
            agent_stream,
            Side::Agent,
            Some(Arc::new(Egress(runtime.clone()))),
        )
        .unwrap();
        *ingress.link.lock().unwrap() = Some(agent.clone());
        let gateway = Link::attach(gateway_stream, Side::Gateway, None).unwrap();
        let port = EdgeCollaboratorPort::new(Arc::new(gateway.clone()));
        let receive_link = gateway.clone();
        let delivery = port.clone();
        let pump = tokio::spawn(async move {
            while let Some(session) = receive_link.accepted().await {
                delivery.deliver(session);
            }
        });
        let mut store = Store::open(
            SqliteCatalog::in_memory().unwrap(),
            SqliteBackend::in_memory(),
        )
        .unwrap();
        let device = DeviceId::new();
        let identity = DeviceIdentity {
            device: *device.as_uuid().as_bytes(),
            public_key: *key().public_key().as_bytes(),
            endpoint: *endpoint.endpoint_id().as_bytes(),
        };
        let profile = store
            .create_profile("Owner", None, None, Locale::default(), at())
            .unwrap()
            .id;
        store
            .set_profile_collaboration_display_name(profile, "Owner person")
            .unwrap();
        let workspace = sealed(&mut store, profile, identity);
        let f = Fixture::start(store, device, identity, profile, workspace).await;
        f.share(ShareWorkspace::fresh(profile)).await.unwrap();
        assert!(f.state.set_collaborator_port(Arc::new(port)));
        crate::daemon::invitations::install(
            &f.state,
            f.client.clone(),
            f.local.clone(),
            f.admission.clone(),
        );
        let service = f.state.invitation_service().unwrap();
        let listener = service.start_listener().unwrap();
        eventually(|| runtime.collaborators_listening()).await;
        let mut draft = koru_store_client::InvitationDraft::new(
            workspace,
            profile,
            koru_store_wire::InvitationMode::OneOff,
            MemberRole::Viewer,
            Timestamp::now().millis() + 86400000,
        )
        .unwrap();
        draft
            .retain_preparation(
                service
                    .prepare(workspace, draft.prepare_request().clone())
                    .await
                    .unwrap(),
            )
            .unwrap();
        let committed = service
            .commit(workspace, draft.commit_request().unwrap().clone())
            .await
            .unwrap();
        let code = draft.code(&committed).unwrap();
        let parsed = admission::code::InvitationCode::parse(&code).unwrap();
        let peer_secret = iroh::SecretKey::generate();
        let mut builder = iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
            .secret_key(peer_secret)
            .relay_mode(iroh::RelayMode::Disabled);
        if let Some(relay) = &relay {
            builder = builder
                .relay_mode(iroh::RelayMode::Custom(iroh::RelayMap::from(
                    relay.url().clone(),
                )))
                .clear_ip_transports();
        }
        let peer = tokio::time::timeout(BOUND, builder.bind())
            .await
            .unwrap()
            .unwrap();
        if relay_only {
            tokio::time::timeout(BOUND, peer.online()).await.unwrap();
        }
        assert_eq!(parsed.inviter().endpoint_id(), &identity.endpoint);
        let mut address = iroh::EndpointAddr::new(
            iroh::EndpointId::from_bytes(parsed.inviter().endpoint_id()).unwrap(),
        );
        if relay_only {
            let relay_hint = parsed
                .inviter()
                .relay_url()
                .expect("code omitted actual relay");
            assert_eq!(relay_hint, relay.as_ref().unwrap().url().as_str());
            address = address.with_relay_url(relay_hint.parse().unwrap());
        } else {
            assert!(!parsed.inviter().direct_addresses().is_empty());
            for direct in parsed.inviter().direct_addresses() {
                address = address.with_ip_addr(*direct);
            }
        }
        let connection =
            tokio::time::timeout(BOUND, peer.connect(address.clone(), b"koru/collab/1"))
                .await
                .unwrap()
                .unwrap();
        let (mut send, mut recv) = connection.open_bi().await.unwrap();
        send.write_all(b"KCO1").await.unwrap();
        let secret =
            || admission::code::InvitationSecret::from_bytes(*parsed.secret().expose()).unwrap();
        send.write_all(
            &encode_frame(
                &Message::PreviewRequest {
                    workspace,
                    instance: parsed.instance(),
                    secret: secret(),
                }
                .encode()
                .unwrap(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
        send.finish().unwrap();
        assert!(matches!(
            tokio::time::timeout(BOUND, next(&mut recv)).await.unwrap(),
            Some(Message::PreviewSummary(_))
        ));
        assert!(
            tokio::time::timeout(BOUND, next(&mut recv))
                .await
                .unwrap()
                .is_none()
        );
        connection.close(0u32.into(), b"preview complete");
        let policy = match &committed.definitions[0].action {
            Action::Issue(policy) => policy,
            _ => panic!("Issue"),
        };
        let fact = SignedFact {
            body: committed.definitions[0].clone(),
            signature: vec![],
        };
        let claimant = ProfileId::new();
        let remote_key = DeviceSigningKey::from_secret_bytes([127; 32]);
        let remote = DeviceIdentity {
            device: [128; 16],
            public_key: *remote_key.public_key().as_bytes(),
            endpoint: *peer.id().as_bytes(),
        };
        let reference = BindingReference::device_chain(claimant, remote, remote, vec![]).unwrap();
        let actor = Actor {
            profile: claimant,
            device: remote.device,
            binding: reference.id().unwrap(),
        };
        let request = admission::Request {
            invitation: admission::Invitation {
                target: Target::Workspace(workspace),
                instance: parsed.instance(),
                mode: admission::Mode::OneOff,
                policy: admission::Digest(fact.id().unwrap().0),
                digest: policy.digest().unwrap(),
                expires_at_ms: policy.expires_at_ms,
            },
            claimant,
            effect: policy.effect().unwrap(),
        };
        let connection = tokio::time::timeout(BOUND, peer.connect(address, b"koru/collab/1"))
            .await
            .unwrap()
            .unwrap();
        let (mut send, mut recv) = connection.open_bi().await.unwrap();
        send.write_all(b"KCO1").await.unwrap();
        send.write_all(
            &encode_frame(
                &Message::BeginClaim {
                    request: request.clone(),
                    reference,
                    secret: secret(),
                }
                .encode()
                .unwrap(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
        let Message::Challenge {
            request: challenge,
            nonce,
        } = tokio::time::timeout(BOUND, next(&mut recv))
            .await
            .unwrap()
            .unwrap()
        else {
            panic!("challenge");
        };
        let proof = remote_key.sign_message(
            &koru_device::collaboration::claim_proof::message(
                &request,
                &actor,
                &identity.endpoint,
                &nonce,
            )
            .unwrap(),
        );
        send.write_all(
            &encode_frame(
                &Message::ClaimProof {
                    request: challenge,
                    signature: *proof.as_bytes(),
                }
                .encode()
                .unwrap(),
            )
            .unwrap(),
        )
        .await
        .unwrap();
        send.finish().unwrap();
        let header = tokio::time::timeout(BOUND, next(&mut recv))
            .await
            .unwrap()
            .unwrap();
        let Message::AdmittedHeader {
            total,
            chunks,
            digest,
        } = header
        else {
            panic!("admitted header");
        };
        let mut result = ResultBuffer::new(total, chunks, digest).unwrap();
        for _ in 0..chunks {
            let Message::AdmittedChunk { index, bytes } =
                tokio::time::timeout(BOUND, next(&mut recv))
                    .await
                    .unwrap()
                    .unwrap()
            else {
                panic!("chunk");
            };
            result.push(index, &bytes).unwrap();
        }
        let bytes = result.finish().unwrap();
        let metadata_len = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
        let metadata: crate::daemon::invitations::protocol::admitted::AdmittedMetadata =
            serde_json::from_slice(&bytes[4..4 + metadata_len]).unwrap();
        let start = 4 + metadata_len;
        let result_len = u32::from_be_bytes(bytes[start..start + 4].try_into().unwrap()) as usize;
        let result = admission::workspace::WorkspaceResult::decode(
            &bytes[start + 4..start + 4 + result_len],
        )
        .unwrap();
        assert_eq!(result.request, request);
        assert_eq!(result.outcome().unwrap(), metadata.outcome);
        assert_eq!(metadata.receipt.genesis.body.basis.workspace, workspace);
        let admission::workspace::Decision::Admitted { fact, .. } = &result.decision else {
            panic!("admitted result");
        };
        f.state
            .collaboration_authority()
            .unwrap()
            .verify_history(
                workspace,
                &fact.body.actor,
                &SignedFact::signing_bytes(&fact.body).unwrap(),
                &fact.signature,
            )
            .unwrap();
        assert!(
            bytes.len() > start + 4 + result_len,
            "governance snapshot missing"
        );
        assert!(
            tokio::time::timeout(BOUND, next(&mut recv))
                .await
                .unwrap()
                .is_none()
        );
        let (_, projection) = f
            .state
            .store
            .lock()
            .unwrap()
            .read_shared_governance(
                workspace,
                f.state.collaboration_authority().unwrap().as_ref(),
            )
            .unwrap();
        assert_eq!(projection.active_role(claimant), Some(Role::Viewer));
        assert!(ingress.paths.lock().unwrap().iter().all(|path| *path
            == if relay_only {
                PathKind::Relay
            } else {
                PathKind::Direct
            }));
        connection.close(0u32.into(), b"done");
        peer.close().await;
        service.stop_listener();
        tokio::time::timeout(BOUND, listener)
            .await
            .unwrap()
            .unwrap();
        drop(service);
        agent.close();
        gateway.close();
        ingress.link.lock().unwrap().take();
        pump.abort();
        let _ = pump.await;
        // Replacing/clearing the runtime must withdraw the private old
        // endpoint clone too; no old identity may remain in self-route reads.
        let replacement = koru_device::ReplicationEndpointSecret::generate();
        runtime.provision_endpoint(replacement.secret_bytes());
        eventually(|| {
            runtime.endpoint_addr().is_some_and(|address| {
                address.id.as_bytes() == replacement.endpoint_id().as_bytes()
            })
        })
        .await;
        runtime.clear();
        eventually(|| runtime.endpoint_addr().is_none()).await;
        f.stop().await;
        if let Some(relay) = relay {
            relay.shutdown().await.unwrap();
        }
    }
}
