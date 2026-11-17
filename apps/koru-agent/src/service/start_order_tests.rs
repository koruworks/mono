// SPDX-License-Identifier: MPL-2.0

//! **A fresh Profile's first share, in the order a real start-up produces.**
//!
//! The smoke run of 2026-11-16 (two real copies in Windows Sandbox) found
//! every first share refused for ever: the Store judged the workspace ready
//! and asked the Agent to sign its genesis, and the Agent's signer answered
//! `NotAnchored`. The control session had taken its bridge Link generation
//! 3 to 4 seconds before the gateway's Store registered its Link, so every
//! list it published was refused by the signer's "a list belongs to the Link
//! it was applied for" rule while the Store held it. Every test that existed
//! passed, because none had both halves: the first-share suites sign with an
//! in-process key that publishes nothing, the joint bridge suite scripts the
//! Agent's facts, and the Agent's own suite checks the generation rule alone.
//!
//! This drives the real pieces of both, in that order, in one process:
//!
//! - the Agent's identity journal on disk under a temp root, and its real
//!   creation issuer and membership-record signer opened over it;
//! - a control session that begins **before** the Link registers — the old
//!   order, and what a gateway restarting between a session's start and its
//!   first list still produces;
//! - the Agent's real registration step (`network::attach_registered`) over
//!   an in-process duplex, the gateway half reading the Accepted preamble as
//!   a gateway does;
//! - the Store's supervised collaboration composition (the daemon's own
//!   `compose_state`: the production fence, first share, invitations) with
//!   the adapters a supervised gateway installs from that Link;
//! - the app's first-run creation through the Store's HTTP routes
//!   (`/v1/issued-profile-workspaces`, with the request type the app sends),
//!   sealed by the Agent's journal over the Link;
//! - the control loop's own publication step (`publish_local_bindings`) and
//!   binding list (`profile_anchors::local_bindings` over the journal and the
//!   Store's `/v1/profiles`), answered by the Store's control handler, and the
//!   loop's rule that a session ending in error is followed by a new one;
//! - share and an invitation through the Store's HTTP routes.
//!
//! Not driven: the control socket, `gateway_host::ensure`, HTTP discovery and
//! iroh. Where in `run_sync_control` the generation is taken is read in the
//! code; what this proves is that a session whose Link was replaced under it
//! ends, and that the next one makes the first share succeed.

use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Request as HttpRequest, StatusCode};
use koru_account_runtime::identity::SqliteTrustRepository;
use koru_device::{
    DeviceDescriptorV1, DeviceId, DeviceSigningKey, ReplicationEndpointSecret, TrustRepository as _,
};
use koru_network_bridge::wire::{Link, RegistrationReply, Side};
use koru_network_edge::{EdgeError, NetworkEgress, NetworkTarget, ProtocolToken, TransportSession};
use koru_store_server::supervised_memory::SupervisedMemoryStore;
use koru_store_wire::{SharingEligibility, WorkspaceSharing};
use koru_sync_control::{
    AuthorizationSnapshot, CONTROL_PROTOCOL_VERSION, ControlHello, ControlRequest, ControlResponse,
    ControlSessionId, EndpointSecretBytes, LocalBindingsSnapshot,
};
use serde_json::Value;
use tower::ServiceExt as _;

use crate::network::signer::{ClearOnExit, Published, Session};

const BOUND: Duration = Duration::from_secs(10);
const SIGNING_SECRET: [u8; 32] = [91; 32];
const ENDPOINT_SECRET: [u8; 32] = [92; 32];

async fn within<T>(work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(BOUND, work)
        .await
        .expect("start-order fixture deadline")
}

/// The Agent's device network, absent: nothing here dials anyone.
struct NoNetwork;
impl NetworkEgress for NoNetwork {
    fn open(
        &self,
        _: NetworkTarget,
        _: ProtocolToken,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<TransportSession, EdgeError>> + Send + '_>,
    > {
        Box::pin(std::future::ready(Err(EdgeError::Closed)))
    }
}

/// One request through the Store's own router, as the gateway forwards a
/// window's request: a trusted caller holding every scope.
async fn http(
    store: &SupervisedMemoryStore,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = HttpRequest::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .body(match body {
            Some(body) => Body::from(body.to_string()),
            None => Body::empty(),
        })
        .unwrap();
    request
        .extensions_mut()
        .insert(koru_store_api::auth::Caller {
            scopes: koru_store_core::model::Scope::ALL.to_vec(),
            label: "start-order".into(),
        });
    within(async {
        let reply = koru_store_api::router_for_trusted_requests(Arc::clone(store.state()))
            .oneshot(request)
            .await
            .unwrap();
        let status = reply.status();
        let bytes = to_bytes(reply.into_body(), 4 * 1024 * 1024).await.unwrap();
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        };
        (status, value)
    })
    .await
}

/// What a control session holds while it lives: the Store's session and the
/// signer's, which empties when it is dropped (`ClearOnExit`).
struct Live {
    _signer: ClearOnExit,
}

/// One control session, in `run_sync_control`'s order: Hello, the endpoint,
/// the authorization snapshot (the signer cleared before it), then the
/// binding list through the loop's own publication step. `begun` is a signer
/// session taken before this point (the old order); `None` takes it after
/// the Hello, where the loop now takes it. An `Err` ends the session as the
/// socket closing would.
fn control_session(
    store: &SupervisedMemoryStore,
    published: &Published,
    paths: &crate::Paths,
    device: DeviceId,
    profiles: &[(koru_store_core::ProfileId, i64)],
    begun: Option<Session>,
) -> Result<Live, String> {
    let session_id = ControlSessionId::new();
    assert!(store.open_session(&ControlHello {
        protocol_version: CONTROL_PROTOCOL_VERSION,
        session_id,
        local_device: device,
    }));
    let signer_session = begun.unwrap_or_else(|| published.begin_session());
    let live = Live {
        _signer: ClearOnExit(published.clone()),
    };
    let result = (|| {
        let provisioned = store
            .answer(
                session_id,
                ControlRequest::ProvisionEndpoint {
                    secret: EndpointSecretBytes::new(ENDPOINT_SECRET),
                },
            )
            .ok_or("the Store's control host is poisoned")?;
        if provisioned != ControlResponse::Ok {
            return Err(format!(
                "endpoint provisioning was rejected: {provisioned:?}"
            ));
        }
        let repository =
            SqliteTrustRepository::open(&paths.identity_db()).map_err(|e| e.to_string())?;
        let view = repository.trust_view().map_err(|e| e.to_string())?;
        assert!(
            koru_device::Authorization::devices(&view).is_empty(),
            "a fresh device has no peers"
        );
        published.clear();
        let snapshot = AuthorizationSnapshot {
            evidence_fingerprint: koru_device::collaboration::own_profile::authority_fingerprint(
                &view,
            ),
            session_id,
            sequence: 1,
            local_device: device,
            peers: vec![],
            local_build: view.build_of(view.local_device.device_id),
        };
        let applied = store
            .answer(
                session_id,
                ControlRequest::ReplaceAuthorization { snapshot },
            )
            .ok_or("the Store's control host is poisoned")?;
        if applied
            != (ControlResponse::AuthorizationApplied {
                session_id,
                sequence: 1,
            })
        {
            return Err(format!("authorization replacement failed: {applied:?}"));
        }
        let creations = repository.profile_creations().map_err(|e| e.to_string())?;
        let bindings =
            crate::identity::profile_anchors::local_bindings(&view, &creations, profiles).bindings;
        assert_eq!(bindings.len(), 1, "the first-run Profile is this device's");
        super::publish_local_bindings(published, signer_session, &bindings, || {
            let response = store
                .answer(
                    session_id,
                    ControlRequest::ReplaceLocalBindings {
                        snapshot: LocalBindingsSnapshot {
                            session_id,
                            sequence: 2,
                            local_device: device,
                            bindings: bindings.clone(),
                        },
                    },
                )
                .ok_or("the Store's control host is poisoned")?;
            if response
                != (ControlResponse::LocalBindingsApplied {
                    session_id,
                    sequence: 2,
                })
            {
                return Err(format!("local binding replacement failed: {response:?}"));
            }
            Ok(())
        })
    })();
    match result {
        Ok(()) => Ok(live),
        Err(error) => {
            drop(live);
            store.close_session(session_id);
            Err(error)
        }
    }
}

/// The sharing status, once the Store's fence has this device's identity
/// (fetched over the Link after each authorization) and so judges it.
async fn ready(
    store: &SupervisedMemoryStore,
    workspace: koru_store_core::WorkspaceId,
) -> WorkspaceSharing {
    let started = std::time::Instant::now();
    loop {
        let (status, body) = http(
            store,
            "GET",
            &format!("/v1/workspaces/{workspace}/sharing"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let sharing: WorkspaceSharing = serde_json::from_value(body).unwrap();
        if sharing.eligibility != SharingEligibility::PendingAuthority {
            return sharing;
        }
        assert!(
            started.elapsed() < BOUND,
            "the Store never installed this device's identity"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_fresh_profiles_first_share_succeeds_when_the_link_registers_after_the_control_session_began()
 {
    // The Agent, as a first start leaves it: an identity journal under its
    // root, and the issuer and signer opened over it.
    let root = tempfile::tempdir().unwrap();
    let paths = crate::Paths::for_root(root.path().to_path_buf());
    std::fs::create_dir_all(paths.agent_dir()).unwrap();
    let device = DeviceId::new();
    let key = || DeviceSigningKey::from_secret_bytes(SIGNING_SECRET);
    SqliteTrustRepository::open(&paths.identity_db())
        .unwrap()
        .initialize(&DeviceDescriptorV1::new(
            device,
            "Start order".into(),
            &key(),
            ReplicationEndpointSecret::from_secret_bytes(ENDPOINT_SECRET).endpoint_id(),
            1,
        ))
        .unwrap();
    let published = Published::default();
    let signer = crate::network::signer::open(&paths, key(), published.clone()).unwrap();
    let creation = crate::network::creation::open(&paths, key()).unwrap();

    // The control session begins before any gateway has registered.
    let early = published.begin_session();

    // The gateway's Store registers its bridge Link.
    let (agent_io, mut gateway_io) = tokio::io::duplex(1 << 20);
    let _agent_link = crate::network::attach_registered(
        agent_io,
        Arc::new(NoNetwork),
        Some(creation),
        Some(signer),
        Some(&published),
    )
    .unwrap();
    let (_, reply) = within(koru_network_bridge::wire::read_registration::<
        RegistrationReply,
    >(&mut gateway_io))
    .await
    .unwrap();
    assert!(matches!(reply, RegistrationReply::Accepted));
    let gateway = Link::attach(gateway_io, Side::Gateway, None).unwrap();
    let (store_creation, store_signer) =
        koru_api_gateway::test_support::bridge_store_services(gateway.clone());
    let store = Arc::new(
        SupervisedMemoryStore::open(store_creation, store_signer, Arc::new(gateway)).unwrap(),
    );

    // First run: the Welcome screen's Profile and first workspace, sealed by
    // the Agent's journal over the Link.
    let (status, context) = http(&store, "GET", "/v1/workspace-creation-context", None).await;
    assert_eq!(status, StatusCode::OK, "{context}");
    let context: koru_store_wire::WorkspaceCreationContext =
        serde_json::from_value(context).unwrap();
    assert_eq!(
        context.mode,
        koru_store_core::creation::Mode::RequiredIssuer
    );
    let request = koru_store_wire::CreateProfileWithWorkspace {
        creation: Some(koru_store_wire::CreationAttempt::RequiredIssuer {
            retry: koru_store_core::creation::Retry::fresh(context.issuer.unwrap()),
        }),
        id: koru_store_core::ProfileId::new(),
        name: "Personal".into(),
        collaboration_display_name: Some("Person".into()),
        locale: None,
        purpose: None,
        avatar: None,
        icon: None,
        color: None,
        workspace: koru_store_wire::FirstWorkspace {
            name: "Roadmap".into(),
            icon: None,
            color: None,
        },
    };
    let (status, created) = http(
        &store,
        "POST",
        "/v1/issued-profile-workspaces",
        Some(serde_json::to_value(&request).unwrap()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let created: koru_store_wire::CreatedProfile = serde_json::from_value(created).unwrap();
    let (profile, workspace) = (created.profile.id, created.workspace.id);

    // The Store's live Profile list, as the control loop reads it.
    let (status, rows) = http(&store, "GET", "/v1/profiles", None).await;
    assert_eq!(status, StatusCode::OK, "{rows}");
    let rows: Vec<koru_store_core::Profile> = serde_json::from_value(rows).unwrap();
    let live: Vec<_> = rows
        .iter()
        .map(|row| (row.id, row.created_at.millis()))
        .collect();

    // The control loop: a session that ends in error is followed by a new
    // one (`start_sync_control`), at most a few times here.
    let mut begun = Some(early);
    let mut ended = Vec::new();
    let session = loop {
        let attempt = {
            let (store, published, paths) = (Arc::clone(&store), published.clone(), paths.clone());
            let live = live.clone();
            let begun = begun.take();
            within(tokio::task::spawn_blocking(move || {
                control_session(&store, &published, &paths, device, &live, begun)
            }))
            .await
            .unwrap()
        };
        match attempt {
            Ok(session) => break session,
            Err(error) => {
                assert!(ended.len() < 3, "the control loop never settled: {ended:?}");
                ended.push(error);
            }
        }
    };
    // Ready: sealed here, this device the Profile's origin, a public name.
    let sharing = ready(&store, workspace).await;
    assert_eq!(sharing.eligibility, SharingEligibility::Ready);
    assert_eq!(sharing.local_profile, Some(profile));

    // Share.
    let attempt = koru_store_wire::ShareWorkspace::fresh(profile);
    let (status, shared) = http(
        &store,
        "POST",
        &format!("/v1/workspaces/{workspace}/sharing"),
        Some(serde_json::to_value(&attempt).unwrap()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the first share failed: {shared}");
    let shared: WorkspaceSharing = serde_json::from_value(shared).unwrap();
    assert!(shared.shared && shared.complete, "{shared:?}");
    assert_eq!(shared.local_role, Some(koru_store_wire::MemberRole::Owner));

    // An invitation: prepared, then committed with the Agent's signature.
    let instance = koru_store_core::ids::AdmissionInvitationId::new();
    let (status, prepared) = http(
        &store,
        "POST",
        &format!("/v1/workspaces/{workspace}/invitations/prepare"),
        Some(
            serde_json::to_value(koru_store_wire::PrepareInvitation::Issue {
                expected_profile: profile,
                instance,
                mode: koru_store_wire::InvitationMode::OneOff,
                role: koru_store_wire::MemberRole::Editor,
                history: true,
                trash: true,
                expires_at_ms: koru_store_core::Timestamp::now().millis() + 86_400_000,
                secret_digest: [93; 32],
            })
            .unwrap(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{prepared}");
    let prepared: koru_store_wire::PreparedInvitation = serde_json::from_value(prepared).unwrap();
    let (status, invitation) = http(
        &store,
        "POST",
        &format!("/v1/workspaces/{workspace}/invitations/commit"),
        Some(serde_json::to_value(&prepared.attempt).unwrap()),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the invitation failed: {invitation}"
    );
    let invitation: koru_store_wire::WorkspaceInvitation =
        serde_json::from_value(invitation).unwrap();
    assert_eq!(invitation.instance, instance);
    assert_eq!(invitation.definitions, vec![prepared.attempt.body]);
    assert!(!invitation.cancelled);

    // Last, so that without the fix the failure above is the smoke run's own
    // (the share refused while the Store says Ready): the session begun
    // before the Link ended, and only it.
    assert_eq!(
        ended,
        vec![super::STALE_SIGNER_SESSION.to_owned()],
        "the session begun before the Link must end, and only it"
    );
    drop(session);
}
