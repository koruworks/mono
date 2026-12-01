// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_auth_server::Identity;
use koru_device::{DeviceId, DeviceSigningKey};
use koru_store_core::ProfileId;
use koru_store_core::profile_units::binding::{BindingReference, DeviceIdentity};
use koru_sync_control::{
    AuthorizationSnapshot, EndpointSecretBytes, LocalBinding, LocalBindingsSnapshot,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// The gateway's endpoint, served over a fresh root, with no Store worker.
struct Served {
    _root: tempfile::TempDir,
    endpoint: koru_ipc::Endpoint,
    identity: Arc<Identity>,
    slot: HandlerSlot,
}

fn serve_fresh() -> Served {
    let root = tempfile::tempdir().unwrap();
    let identity = Arc::new(Identity::new());
    let feed = IdentityFeed::new(Arc::clone(&identity));
    let slot = HandlerSlot::default();
    start(
        root.path(),
        "internal-debug",
        Arc::new(Mutex::new(ControlHost::default())),
        feed,
        Arc::clone(&slot),
    )
    .unwrap();
    let endpoint =
        koru_ipc::Endpoint::for_service_root(CONTROL_SERVICE, "internal-debug", root.path())
            .unwrap();
    Served {
        _root: root,
        endpoint,
        identity,
        slot,
    }
}

/// An Agent's control client: the hello, the greeting, then requests.
struct Client {
    stream: koru_ipc::Stream,
    session: ControlSessionId,
    device: DeviceId,
    next: u64,
}

impl Client {
    fn open(endpoint: &koru_ipc::Endpoint, device: DeviceId) -> Self {
        let mut stream = koru_ipc::connect(endpoint).unwrap();
        koru_ipc::set_timeouts(&stream, Some(Duration::from_secs(10)));
        let session = ControlSessionId::new();
        koru_ipc::frame::write_frame(
            &mut stream,
            CONTROL_FRAME_VERSION,
            &ControlHello {
                protocol_version: CONTROL_PROTOCOL_VERSION,
                session_id: session,
                local_device: device,
            },
        )
        .unwrap();
        let (_, greeting) = koru_ipc::frame::read_frame::<_, ControlGreeting>(&mut stream).unwrap();
        assert!(matches!(greeting, ControlGreeting::Welcome { .. }));
        Self {
            stream,
            session,
            device,
            next: 0,
        }
    }

    /// One request; `None` when the gateway ended the session instead.
    fn ask(&mut self, request: ControlRequest) -> Option<ControlResponse> {
        self.next += 1;
        koru_ipc::frame::write_frame(
            &mut self.stream,
            CONTROL_FRAME_VERSION,
            &RequestFrame {
                id: self.next,
                request,
            },
        )
        .ok()?;
        let (_, frame) = koru_ipc::frame::read_frame::<_, ResponseFrame>(&mut self.stream).ok()?;
        assert_eq!(frame.id, self.next);
        Some(frame.response)
    }

    fn authorize(&mut self, sequence: u64) -> Option<ControlResponse> {
        let snapshot = AuthorizationSnapshot {
            evidence_fingerprint: [3; 32],
            session_id: self.session,
            sequence,
            local_device: self.device,
            peers: vec![],
            local_build: None,
        };
        self.ask(ControlRequest::ReplaceAuthorization { snapshot })
    }
}

fn bytes(device: DeviceId) -> [u8; 16] {
    *device.as_uuid().as_bytes()
}

fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// C2's point: with no Store worker at all, an Agent's control session is
/// welcomed by the gateway, its authorization and binding list reach auth's
/// identity (which comes up live), the Store's own requests are refused
/// clearly, and the session ending takes the identity with it.
#[test]
fn an_agent_publishes_with_no_store_and_auths_identity_comes_up_live() {
    let served = serve_fresh();
    let device = DeviceId::new();
    let mut agent = Client::open(&served.endpoint, device);
    assert_eq!(
        agent.ask(ControlRequest::ProvisionEndpoint {
            secret: EndpointSecretBytes::new([7; 32]),
        }),
        Some(ControlResponse::Ok)
    );
    // Acknowledged only after auth drained it.
    assert_eq!(
        agent.authorize(1),
        Some(ControlResponse::AuthorizationApplied {
            session_id: agent.session,
            sequence: 1,
        })
    );
    assert_eq!(
        served
            .identity
            .control_epoch()
            .map(|(_, sequence)| sequence),
        Some(1)
    );
    // The device identity the gateway's refresher fetches over the bridge,
    // installed directly: the feed asks for it for exactly this device.
    let waiting = served
        .identity
        .waiting()
        .expect("auth asks for the identity");
    assert_eq!(waiting.local_device, bytes(device));
    let key = DeviceSigningKey::from_secret_bytes([71; 32]);
    let own = DeviceIdentity {
        device: bytes(device),
        public_key: *key.public_key().as_bytes(),
        endpoint: [9; 32],
    };
    assert!(served.identity.install_identity(&waiting, own));
    assert!(served.identity.live().is_some(), "auth's identity is live");
    // The Profiles this device speaks for.
    let profile = ProfileId::new();
    let reference = BindingReference::device_chain(profile, own, own, vec![])
        .unwrap()
        .encode()
        .unwrap();
    assert_eq!(
        agent.ask(ControlRequest::ReplaceLocalBindings {
            snapshot: LocalBindingsSnapshot {
                session_id: agent.session,
                sequence: 2,
                local_device: device,
                bindings: vec![LocalBinding { profile, reference }],
            },
        }),
        Some(ControlResponse::LocalBindingsApplied {
            session_id: agent.session,
            sequence: 2,
        })
    );
    assert_eq!(served.identity.bound_references().len(), 1);
    // The Store's own requests, with no Store: refused, by name.
    assert_eq!(
        agent.ask(ControlRequest::ConnectPeer {
            peer: DeviceId::new()
        }),
        Some(ControlResponse::Rejected {
            code: STORE_NOT_RUNNING.into()
        })
    );
    assert!(served.identity.live().is_some(), "a refusal ends nothing");
    // The session ends with the connection, and auth's identity with it.
    drop(agent);
    eventually("the ended session clears auth's identity", || {
        served.identity.control_epoch().is_none() && served.identity.live().is_none()
    });
    // A later session is welcomed again.
    let mut again = Client::open(&served.endpoint, device);
    assert!(matches!(
        again.authorize(1),
        Some(ControlResponse::AuthorizationApplied { sequence: 1, .. })
    ));
}

/// A stand-in for the Store worker's handler.
#[derive(Default)]
struct Store {
    opened: AtomicUsize,
    answered: AtomicUsize,
    closed: AtomicUsize,
}

impl ControlHandler for Store {
    fn opened(&self, _: ControlSessionId) {
        self.opened.fetch_add(1, Ordering::SeqCst);
    }

    fn answer(&self, _: ControlSessionId, _: ControlRequest, _: usize) -> Option<ControlResponse> {
        self.answered.fetch_add(1, Ordering::SeqCst);
        Some(ControlResponse::Ok)
    }

    fn undelivered(&self, _: ControlResponse) {}

    fn closed(&self, _: ControlSessionId) {
        self.closed.fetch_add(1, Ordering::SeqCst);
    }
}

fn install(slot: &HandlerSlot, store: &Arc<Store>) {
    *slot.lock().unwrap() = Some(Arc::clone(store) as Arc<dyn ControlHandler>);
}

/// While the Store runs it answers every request of the session; a Store
/// that stops leaves the session to the gateway; a Store that starts during
/// a session ends it, so the Agent republishes into it.
#[test]
fn the_store_answers_while_it_runs_and_its_start_or_stop_is_handled() {
    let served = serve_fresh();
    let device = DeviceId::new();
    let store = Arc::new(Store::default());
    install(&served.slot, &store);

    let mut agent = Client::open(&served.endpoint, device);
    assert_eq!(
        agent.ask(ControlRequest::ConnectPeer {
            peer: DeviceId::new()
        }),
        Some(ControlResponse::Ok)
    );
    assert_eq!(store.opened.load(Ordering::SeqCst), 1);
    assert_eq!(store.answered.load(Ordering::SeqCst), 1);
    // The Store stops: the gateway answers the rest of the session itself.
    served.slot.lock().unwrap().take();
    assert!(matches!(
        agent.authorize(1),
        Some(ControlResponse::AuthorizationApplied { sequence: 1, .. })
    ));
    assert_eq!(store.closed.load(Ordering::SeqCst), 1);
    assert_eq!(store.answered.load(Ordering::SeqCst), 1);
    assert!(served.identity.control_epoch().is_some());
    // The Store starts again: this session ends, and the next is its own.
    install(&served.slot, &store);
    assert_eq!(
        agent.ask(ControlRequest::ConnectPeer {
            peer: DeviceId::new()
        }),
        None
    );
    eventually("the ended session clears auth's identity", || {
        served.identity.control_epoch().is_none()
    });
    assert_eq!(store.opened.load(Ordering::SeqCst), 1);
    let mut next = Client::open(&served.endpoint, device);
    assert_eq!(
        next.ask(ControlRequest::ConnectPeer {
            peer: DeviceId::new()
        }),
        Some(ControlResponse::Ok)
    );
    assert_eq!(store.opened.load(Ordering::SeqCst), 2);
    drop(next);
    eventually("the Store is told the session closed", || {
        store.closed.load(Ordering::SeqCst) == 2
    });
}
