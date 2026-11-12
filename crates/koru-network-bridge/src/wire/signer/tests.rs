// SPDX-License-Identifier: MPL-2.0

//! Real bridge Links over an in-process duplex, the real Agent-side decision
//! and a real Ed25519 key the test can see being used. The Agent's facts
//! ([`Anchors`]) are scripted here; the Agent's own implementation is tested
//! in `koru-agent`. Every wait is bounded; a held decision is released when
//! its guard drops, so a failing test does not leave a blocking thread behind.

use super::*;
use koru_account_runtime::identity::SqliteTrustRepository;
use koru_device::{
    DeviceDescriptorV1, DeviceId, DeviceSigningKey, EndpointBindingV1, RecordId,
    ReplicationEndpointSecret, SignatureBytes, TrustRepository,
};
use koru_store_core::admission::{Digest, Invitation, Mode, Request as AdmissionRequest};
use koru_store_core::collaboration::{Action, ActivationBasis, Appearance, FactId, Generation};
use koru_store_core::creation::{Intent, Request as CreationRequest, Retry, Seal, WorkspaceFields};
use koru_store_core::ids::{AdmissionInvitationId, ConversationId};
use koru_store_core::profile_units::binding::BindingReference;
use koru_store_core::{Code, DocumentId, WorkspaceId};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Condvar;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

const BOUND: Duration = Duration::from_secs(10);

async fn within<T>(work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(BOUND, work)
        .await
        .expect("signer fixture deadline")
}

fn secret() -> [u8; 32] {
    [21; 32]
}

fn identity() -> DeviceIdentity {
    DeviceIdentity {
        device: [31; 16],
        public_key: *DeviceSigningKey::from_secret_bytes(secret())
            .public_key()
            .as_bytes(),
        endpoint: [32; 32],
    }
}

fn origin(profile: ProfileId) -> BindingEvidenceId {
    BindingReference::device_chain(profile, identity(), identity(), vec![])
        .unwrap()
        .id()
        .unwrap()
}

fn actor(profile: ProfileId) -> Actor {
    Actor {
        profile,
        device: identity().device,
        binding: origin(profile),
    }
}

fn genesis(actor: &Actor) -> Vec<u8> {
    SignedGenesis::signing_bytes(&GenesisBody {
        basis: ActivationBasis {
            workspace: WorkspaceId::new(),
            authority_id: [9; 32],
            actor: actor.clone(),
        },
        request_id: [8; 16],
        manifest: DocumentId::new(),
        governance: DocumentId::new(),
        manifest_version: vec![],
        appearance: Appearance {
            name: "Fixture".into(),
            icon: None,
            color: None,
        },
        initial_attachments: None,
        invitations: None,
    })
    .unwrap()
}

fn fact(actor: &Actor) -> Vec<u8> {
    SignedFact::signing_bytes(&FactBody {
        workspace: WorkspaceId::new(),
        governance: DocumentId::new(),
        genesis: FactId([1; 32]),
        actor: actor.clone(),
        issuer_generation: Generation::Initial,
        dependencies: BTreeSet::new(),
        action: Action::SetAppearance(Appearance {
            name: "Renamed".into(),
            icon: None,
            color: None,
        }),
    })
    .unwrap()
}

fn request(claimant: ProfileId, target: Target) -> AdmissionRequest {
    AdmissionRequest {
        invitation: Invitation {
            target,
            instance: AdmissionInvitationId::new(),
            mode: Mode::OneOff,
            policy: Digest([1; 32]),
            digest: Digest([2; 32]),
            expires_at_ms: 1_800_000_000_000,
        },
        claimant,
        effect: Digest([3; 32]),
    }
}

fn claim(actor: &Actor) -> Vec<u8> {
    claim_proof::message(&request(
        actor.profile,
        Target::Workspace(WorkspaceId::new()),
    ))
}

fn verifies(message: &[u8], signature: &[u8; 64]) -> bool {
    DevicePublicKey::from_bytes(identity().public_key)
        .verify_message(message, SignatureBytes::from_bytes(*signature))
}

use koru_device::DevicePublicKey;

/// The key, counting its uses.
struct CountingKey {
    key: DeviceSigningKey,
    uses: AtomicUsize,
}

impl RecordKey for CountingKey {
    fn public_key(&self) -> [u8; 32] {
        RecordKey::public_key(&self.key)
    }
    fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.uses.fetch_add(1, Ordering::SeqCst);
        RecordKey::sign(&self.key, message)
    }
}

/// Scripted Agent facts. `gate` holds every decision inside `published`
/// until released; `entered` reports each decision that reached it.
struct Facts {
    identity: Mutex<std::result::Result<DeviceIdentity, Refusal>>,
    published: Mutex<BTreeMap<ProfileId, BindingEvidenceId>>,
    asked: AtomicUsize,
    held: Mutex<bool>,
    changed: Condvar,
    entered: Mutex<Option<tokio::sync::mpsc::UnboundedSender<()>>>,
}

impl Facts {
    fn hold(self: &Arc<Self>) -> Held {
        *self.held.lock().unwrap() = true;
        Held(Arc::clone(self))
    }
    fn release(&self) {
        *self.held.lock().unwrap() = false;
        self.changed.notify_all();
    }
    fn publish(&self, profile: ProfileId, evidence: BindingEvidenceId) {
        self.published.lock().unwrap().insert(profile, evidence);
    }
    fn withdraw(&self, profile: ProfileId) {
        self.published.lock().unwrap().remove(&profile);
    }
}

/// Releases the gate however the test ends.
struct Held(Arc<Facts>);
impl Drop for Held {
    fn drop(&mut self) {
        self.0.release();
    }
}

impl Anchors for Facts {
    fn identity(&self) -> std::result::Result<DeviceIdentity, Refusal> {
        *self.identity.lock().unwrap()
    }
    fn published(
        &self,
        profile: ProfileId,
    ) -> std::result::Result<Option<BindingEvidenceId>, Refusal> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        if let Some(entered) = self.entered.lock().unwrap().as_ref() {
            let _ = entered.send(());
        }
        let held = self.held.lock().unwrap();
        let _released = self
            .changed
            .wait_timeout_while(held, BOUND, |held| *held)
            .unwrap();
        Ok(self.published.lock().unwrap().get(&profile).copied())
    }
}

struct Fixture {
    facts: Arc<Facts>,
    key: Arc<CountingKey>,
    handle: Arc<SignerHandle>,
    entered: tokio::sync::mpsc::UnboundedReceiver<()>,
}

impl Fixture {
    fn new() -> Self {
        let (sender, entered) = tokio::sync::mpsc::unbounded_channel();
        let facts = Arc::new(Facts {
            identity: Mutex::new(Ok(identity())),
            published: Mutex::new(BTreeMap::new()),
            asked: AtomicUsize::new(0),
            held: Mutex::new(false),
            changed: Condvar::new(),
            entered: Mutex::new(Some(sender)),
        });
        let key = Arc::new(CountingKey {
            key: DeviceSigningKey::from_secret_bytes(secret()),
            uses: AtomicUsize::new(0),
        });
        let handle = Arc::new(SignerHandle::new(facts.clone(), key.clone()));
        Self {
            facts,
            key,
            handle,
            entered,
        }
    }
    fn uses(&self) -> usize {
        self.key.uses.load(Ordering::SeqCst)
    }
    fn pair(&self) -> (Link, Link) {
        pair(None, Some(self.handle.clone()))
    }
    /// A decision has reached the held gate.
    async fn entered(&mut self) {
        within(self.entered.recv()).await.expect("entered channel");
    }
}

fn pair(
    creation: Option<Arc<creation::IssuerHandle>>,
    signer: Option<Arc<SignerHandle>>,
) -> (Link, Link) {
    let (a, b) = tokio::io::duplex(4 * MAX_CONTROL);
    (
        Link::attach_with_services(a, Side::Agent, None, creation, signer).unwrap(),
        Link::attach(b, Side::Gateway, None).unwrap(),
    )
}

/// A reply the test waits for directly, for a request frame it hands the
/// Agent itself (what the gateway's own checks would never send).
async fn agent_answer(agent: &Link, gateway: &Link, id: u64, body: Vec<u8>) -> Answer {
    let (answer, receiver) = oneshot::channel();
    gateway
        .core
        .signer
        .waiting
        .lock()
        .unwrap()
        .calls
        .insert(id, answer);
    dispatch(
        &agent.core,
        WireFrame {
            kind: Kind::SignerRequest,
            session_id: id,
            body,
        },
    )
    .unwrap();
    within(receiver).await.unwrap()
}

fn frame_body(purpose: u8, actor: &Actor, message: &[u8]) -> Vec<u8> {
    let mut body = vec![purpose];
    body.extend_from_slice(actor.profile.as_uuid().as_bytes());
    body.extend_from_slice(&actor.device);
    body.extend_from_slice(&actor.binding.0);
    body.extend_from_slice(message);
    body
}

/// Decisive test 1, at the bridge: each purpose's canonical input for an
/// anchored Profile is signed and verifies; the same bytes under either other
/// purpose refuse as another purpose's input, with the key untouched; and a
/// signature made for one purpose verifies as neither other.
#[tokio::test(flavor = "multi_thread")]
async fn each_purpose_signs_its_own_input_and_nothing_crosses() {
    within(async {
        let fixture = Fixture::new();
        let profile = ProfileId::new();
        fixture.facts.publish(profile, origin(profile));
        let actor = actor(profile);
        let (_agent, gateway) = fixture.pair();
        let inputs = [
            (Purpose::Genesis, genesis(&actor)),
            (Purpose::Fact, fact(&actor)),
            (Purpose::ClaimProof, claim(&actor)),
        ];
        let mut signatures = Vec::new();
        for (purpose, message) in &inputs {
            let before = fixture.uses();
            let signature = gateway
                .sign_record(*purpose, &actor, message)
                .await
                .unwrap();
            assert_eq!(fixture.uses(), before + 1);
            assert!(verifies(message, &signature), "{purpose:?} did not verify");
            for other in Purpose::ALL.into_iter().filter(|other| other != purpose) {
                assert_eq!(
                    gateway.sign_record(other, &actor, message).await,
                    Err(SignError::Refused(Refusal::WrongPurpose)),
                    "{purpose:?} bytes requested as {other:?}"
                );
            }
            assert_eq!(fixture.uses(), before + 1, "a refusal used the key");
            signatures.push(signature);
        }
        for (index, signature) in signatures.iter().enumerate() {
            for (other, (purpose, message)) in inputs.iter().enumerate() {
                if other != index {
                    assert!(
                        !verifies(message, signature),
                        "the {:?} signature verified as {purpose:?}",
                        inputs[index].0
                    );
                }
            }
        }
        // The claim proof is the admission request's own encoding, and the
        // claim-proof verifier accepts exactly it.
        let request = claim_proof::decode(&inputs[2].1).unwrap();
        claim_proof::verify(
            &DevicePublicKey::from_bytes(identity().public_key),
            &request,
            &signatures[2],
        )
        .unwrap();
        assert!(
            claim_proof::verify(
                &DevicePublicKey::from_bytes(identity().public_key),
                &request,
                &signatures[0]
            )
            .is_err()
        );
    })
    .await;
}

/// Decisive test 2, the structural half: malformed, oversized, unknown,
/// mismatched and other-purpose inputs refuse, typed, and neither the key
/// nor the Agent's anchors are consulted. "Other purposes" include
/// everything else this key signs.
#[tokio::test(flavor = "multi_thread")]
async fn structural_refusals_never_reach_the_key() {
    within(async {
        let fixture = Fixture::new();
        let profile = ProfileId::new();
        fixture.facts.publish(profile, origin(profile));
        let actor = actor(profile);
        let stranger = self::actor(ProfileId::new());
        let (agent, gateway) = fixture.pair();
        let genesis = genesis(&actor);
        let fact = fact(&actor);
        let claim = claim(&actor);

        let mut retagged = b"koru:workspace-governance:genesis:v3\0".to_vec();
        retagged.extend_from_slice(&genesis[genesis.iter().position(|b| *b == 0).unwrap() + 1..]);
        let conversation = claim_proof::message(&request(
            profile,
            Target::Conversation(ConversationId::new()),
        ));
        let mut cases: Vec<(&str, Purpose, &Actor, Vec<u8>, Refusal)> = vec![
            (
                "empty",
                Purpose::Genesis,
                &actor,
                vec![],
                Refusal::Malformed,
            ),
            (
                "noise",
                Purpose::Fact,
                &actor,
                vec![7; 300],
                Refusal::Malformed,
            ),
            (
                "trailing whitespace",
                Purpose::Genesis,
                &actor,
                [genesis.as_slice(), b" "].concat(),
                Refusal::Malformed,
            ),
            (
                "a v1 body under the v3 domain",
                Purpose::Genesis,
                &actor,
                retagged,
                Refusal::Malformed,
            ),
            (
                "a trailing NUL",
                Purpose::Fact,
                &actor,
                [fact.as_slice(), &[0]].concat(),
                Refusal::Malformed,
            ),
            (
                "a truncated claim",
                Purpose::ClaimProof,
                &actor,
                claim[..claim.len() - 1].to_vec(),
                Refusal::Malformed,
            ),
            (
                "a Conversation claim",
                Purpose::ClaimProof,
                &actor,
                conversation,
                Refusal::Malformed,
            ),
            (
                "genesis of another actor",
                Purpose::Genesis,
                &stranger,
                genesis.clone(),
                Refusal::ActorMismatch,
            ),
            (
                "fact of another actor",
                Purpose::Fact,
                &stranger,
                fact.clone(),
                Refusal::ActorMismatch,
            ),
            (
                "claim for another Profile",
                Purpose::ClaimProof,
                &stranger,
                claim.clone(),
                Refusal::ActorMismatch,
            ),
            (
                "oversized",
                Purpose::Genesis,
                &actor,
                vec![b'x'; MAX_MESSAGE + 1],
                Refusal::TooLarge,
            ),
        ];
        // Everything else this key signs, under every purpose.
        let key = DeviceSigningKey::from_secret_bytes(secret());
        let seal = koru_store_core::creation::Allocation {
            operation: uuid::Uuid::new_v4(),
            issuer: identity(),
            request_digest: [4; 32],
            workspace: WorkspaceId::new(),
            manifest: DocumentId::new(),
            placement: uuid::Uuid::new_v4(),
            created_at_ms: 1,
        }
        .canonical()
        .unwrap();
        let endpoint = EndpointBindingV1::sign(
            RecordId::new(),
            DeviceId::new(),
            &key,
            ReplicationEndpointSecret::from_secret_bytes([5; 32]).endpoint_id(),
            1,
        )
        .signing_bytes();
        let name = koru_device::DeviceNameV1::sign(
            RecordId::new(),
            DeviceId::new(),
            "Name".into(),
            1,
            &key,
        )
        .signing_bytes();
        let reference = BindingReference::device_chain(profile, identity(), identity(), vec![])
            .unwrap()
            .encode()
            .unwrap();
        for other in [seal, endpoint, name, reference] {
            for purpose in Purpose::ALL {
                cases.push((
                    "another domain",
                    purpose,
                    &actor,
                    other.clone(),
                    Refusal::Malformed,
                ));
            }
        }
        for (what, purpose, acting, message, expected) in cases {
            assert_eq!(
                gateway.sign_record(purpose, acting, &message).await,
                Err(SignError::Refused(expected)),
                "{what} as {purpose:?}"
            );
        }
        // What the gateway would never send, handed to the Agent directly.
        assert_eq!(
            agent_answer(&agent, &gateway, 1 << 40, frame_body(9, &actor, &genesis)).await,
            Err(SignError::Refused(Refusal::UnknownPurpose))
        );
        assert_eq!(
            agent_answer(
                &agent,
                &gateway,
                (1 << 40) + 1,
                frame_body(1, &actor, &vec![b'x'; MAX_MESSAGE + 1])
            )
            .await,
            Err(SignError::Refused(Refusal::TooLarge))
        );
        assert_eq!(
            agent_answer(&agent, &gateway, (1 << 40) + 2, vec![1; HEADER]).await,
            Err(SignError::Refused(Refusal::Malformed))
        );
        assert_eq!(fixture.uses(), 0, "a structural refusal used the key");
        assert_eq!(
            fixture.facts.asked.load(Ordering::SeqCst),
            0,
            "a structural refusal consulted the Agent's anchors"
        );
        assert!(!gateway.is_closed() && !agent.is_closed());
        // And the same Link still signs.
        gateway
            .sign_record(Purpose::Genesis, &actor, &genesis)
            .await
            .unwrap();
    })
    .await;
}

/// Decisive test 2, the identity half: another device, a Profile this device
/// does not anchor, the right Profile with another binding, a binding
/// withdrawn between two requests, and an identity whose key is not the
/// signer's all refuse, typed, with the key untouched.
#[tokio::test(flavor = "multi_thread")]
async fn identity_refusals_never_reach_the_key() {
    within(async {
        let fixture = Fixture::new();
        let profile = ProfileId::new();
        fixture.facts.publish(profile, origin(profile));
        let actor = actor(profile);
        let (_agent, gateway) = fixture.pair();
        let refused = |refusal| Err(SignError::Refused(refusal));

        let elsewhere = Actor {
            device: [99; 16],
            ..actor.clone()
        };
        assert_eq!(
            gateway
                .sign_record(Purpose::Fact, &elsewhere, &fact(&elsewhere))
                .await,
            refused(Refusal::NotThisDevice)
        );
        let unanchored = self::actor(ProfileId::new());
        assert_eq!(
            gateway
                .sign_record(Purpose::Genesis, &unanchored, &genesis(&unanchored))
                .await,
            refused(Refusal::NotAnchored)
        );
        let rebound = Actor {
            binding: BindingEvidenceId([77; 32]),
            ..actor.clone()
        };
        assert_eq!(
            gateway
                .sign_record(Purpose::ClaimProof, &rebound, &claim(&rebound))
                .await,
            refused(Refusal::BindingMismatch)
        );
        assert_eq!(fixture.uses(), 0);

        // Withdrawn between two requests.
        let message = fact(&actor);
        gateway
            .sign_record(Purpose::Fact, &actor, &message)
            .await
            .unwrap();
        assert_eq!(fixture.uses(), 1);
        fixture.facts.withdraw(profile);
        assert_eq!(
            gateway.sign_record(Purpose::Fact, &actor, &message).await,
            refused(Refusal::NotAnchored)
        );
        // Another identity key, and an unreadable identity.
        fixture.facts.publish(profile, origin(profile));
        *fixture.facts.identity.lock().unwrap() = Ok(DeviceIdentity {
            public_key: [1; 32],
            ..identity()
        });
        assert_eq!(
            gateway.sign_record(Purpose::Fact, &actor, &message).await,
            refused(Refusal::Unavailable)
        );
        *fixture.facts.identity.lock().unwrap() = Err(Refusal::Unavailable);
        assert_eq!(
            gateway.sign_record(Purpose::Fact, &actor, &message).await,
            refused(Refusal::Unavailable)
        );
        assert_eq!(fixture.uses(), 1, "a refusal used the key");

        // An Agent Link with no signer at all.
        let (_agent, bare) = pair(None, None);
        assert_eq!(
            bare.sign_record(Purpose::Fact, &actor, &message).await,
            refused(Refusal::Unavailable)
        );
        assert_eq!(fixture.uses(), 1);
    })
    .await;
}

/// Decisive test 4: more requests than the bound refuse at once rather than
/// queue; a caller that is cancelled frees its slot at once (the next request
/// reaches the Agent, whose own process-wide bound is full and says so); the
/// cancelled request's late reply is dropped without closing the Link; and
/// once the Agent is free the same Link signs again.
#[tokio::test(flavor = "multi_thread")]
async fn the_lane_is_bounded_and_a_cancelled_caller_frees_its_slot() {
    let mut fixture = Fixture::new();
    let profile = ProfileId::new();
    fixture.facts.publish(profile, origin(profile));
    let actor = actor(profile);
    let (agent, gateway) = fixture.pair();
    let held = fixture.facts.hold();
    let mut calls = Vec::new();
    for _ in 0..CAPACITY {
        let gateway = gateway.clone();
        let actor = actor.clone();
        calls.push(tokio::spawn(async move {
            gateway
                .sign_record(Purpose::Fact, &actor, &fact(&actor))
                .await
        }));
    }
    for _ in 0..CAPACITY {
        fixture.entered().await;
    }
    assert_eq!(gateway.core.signer.in_flight(), CAPACITY);
    assert_eq!(
        within(gateway.sign_record(Purpose::Fact, &actor, &fact(&actor))).await,
        Err(SignError::Busy),
        "a full lane queued instead of refusing"
    );
    // Cancel one caller: its slot is free before the Agent answers it.
    let cancelled = calls.pop().unwrap();
    cancelled.abort();
    assert!(within(cancelled).await.unwrap_err().is_cancelled());
    assert_eq!(gateway.core.signer.in_flight(), CAPACITY - 1);
    // The next request is sent; the Agent's own bound (still four decisions
    // held) refuses it.
    assert_eq!(
        within(gateway.sign_record(Purpose::Fact, &actor, &fact(&actor))).await,
        Err(SignError::Refused(Refusal::Busy))
    );
    assert_eq!(fixture.uses(), 0);
    drop(held);
    for call in calls {
        let signature = within(call).await.unwrap().unwrap();
        assert!(signature.len() == 64);
    }
    // The cancelled request was decided too; its reply found nobody.
    within(async {
        while fixture.uses() < CAPACITY {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(!gateway.is_closed() && !agent.is_closed());
    assert_eq!(gateway.core.signer.in_flight(), 0);
    let message = genesis(&actor);
    let signature = within(gateway.sign_record(Purpose::Genesis, &actor, &message))
        .await
        .unwrap();
    assert!(verifies(&message, &signature));
}

/// The Agent's bound is shared by every Link of the process: a replaced or
/// second Link cannot add decisions beside a held one's.
#[tokio::test(flavor = "multi_thread")]
async fn the_agent_bound_is_shared_across_links() {
    let mut fixture = Fixture::new();
    let profile = ProfileId::new();
    fixture.facts.publish(profile, origin(profile));
    let actor = actor(profile);
    let (_first_agent, first) = fixture.pair();
    let (_second_agent, second) = fixture.pair();
    let held = fixture.facts.hold();
    let mut calls = Vec::new();
    for _ in 0..CAPACITY {
        let first = first.clone();
        let actor = actor.clone();
        calls.push(tokio::spawn(async move {
            first
                .sign_record(Purpose::Fact, &actor, &fact(&actor))
                .await
        }));
    }
    for _ in 0..CAPACITY {
        fixture.entered().await;
    }
    assert_eq!(
        within(second.sign_record(Purpose::Fact, &actor, &fact(&actor))).await,
        Err(SignError::Refused(Refusal::Busy))
    );
    drop(held);
    for call in calls {
        within(call).await.unwrap().unwrap();
    }
    within(second.sign_record(Purpose::Fact, &actor, &fact(&actor)))
        .await
        .unwrap();
}

/// Decisive test 4: a reply that never comes ends the caller's wait at its
/// deadline and frees its slot; when it does come, late, it is dropped — the
/// Link stays open and the next request gets its own answer, not the late
/// one. A reply naming a request nobody ever made is dropped the same way.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_reply_times_out_and_a_late_one_closes_nothing() {
    let mut fixture = Fixture::new();
    let profile = ProfileId::new();
    fixture.facts.publish(profile, origin(profile));
    let actor = actor(profile);
    let (agent, gateway) = fixture.pair();
    let held = fixture.facts.hold();
    let late = genesis(&actor);
    let waited =
        within(gateway.sign_within(Purpose::Genesis, &actor, &late, Duration::from_millis(200)))
            .await;
    assert_eq!(waited, Err(SignError::TimedOut));
    assert_eq!(
        gateway.core.signer.in_flight(),
        0,
        "the timed-out slot leaked"
    );
    fixture.entered().await;
    drop(held);
    within(async {
        while fixture.uses() < 1 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let message = fact(&actor);
    let signature = within(gateway.sign_record(Purpose::Fact, &actor, &message))
        .await
        .unwrap();
    assert!(
        verifies(&message, &signature),
        "a later request got the late reply"
    );
    assert!(!verifies(&late, &signature));
    dispatch(
        &gateway.core,
        WireFrame {
            kind: Kind::SignerReply,
            session_id: 1 << 50,
            body: [&[SIGNED][..], &[0; 64]].concat(),
        },
    )
    .unwrap();
    assert!(!gateway.is_closed() && !agent.is_closed());
    within(gateway.sign_record(Purpose::Fact, &actor, &message))
        .await
        .unwrap();
}

/// Decisive test 4: a Link that closes ends every pending request with a
/// typed `Closed`, from either side, and empties the table.
#[tokio::test(flavor = "multi_thread")]
async fn a_closed_link_ends_pending_requests_with_closed() {
    for close_agent in [false, true] {
        let mut fixture = Fixture::new();
        let profile = ProfileId::new();
        fixture.facts.publish(profile, origin(profile));
        let actor = actor(profile);
        let (agent, gateway) = fixture.pair();
        let held = fixture.facts.hold();
        let mut calls = Vec::new();
        for _ in 0..2 {
            let gateway = gateway.clone();
            let actor = actor.clone();
            calls.push(tokio::spawn(async move {
                gateway
                    .sign_record(Purpose::Fact, &actor, &fact(&actor))
                    .await
            }));
        }
        fixture.entered().await;
        fixture.entered().await;
        if close_agent {
            agent.close();
        } else {
            gateway.close();
        }
        for call in calls {
            assert_eq!(within(call).await.unwrap(), Err(SignError::Closed));
        }
        assert_eq!(gateway.core.signer.in_flight(), 0);
        assert_eq!(
            within(gateway.sign_record(Purpose::Fact, &actor, &fact(&actor))).await,
            Err(SignError::Closed)
        );
        drop(held);
    }
}

/// A signer frame in the wrong direction is a broken peer, refused as every
/// other family refuses one.
#[tokio::test(flavor = "multi_thread")]
async fn a_signer_frame_in_the_wrong_direction_is_refused() {
    let fixture = Fixture::new();
    let (agent, gateway) = fixture.pair();
    let request = WireFrame {
        kind: Kind::SignerRequest,
        session_id: 1,
        body: vec![1; HEADER + 1],
    };
    assert!(dispatch(&gateway.core, request).is_err());
    let reply = WireFrame {
        kind: Kind::SignerReply,
        session_id: 1,
        body: vec![REFUSED, 1],
    };
    assert!(dispatch(&agent.core, reply).is_err());
    assert_eq!(
        agent
            .sign_record(Purpose::Fact, &actor(ProfileId::new()), &[1])
            .await,
        Err(SignError::Unavailable),
        "an Agent-side Link asked for a signature"
    );
}

// ----------------------------------------------------------------------------
// Independence from creation: the real creation family beside the signer.

struct Journal {
    repository: Mutex<SqliteTrustRepository>,
    key: DeviceSigningKey,
    pause: Mutex<Option<(oneshot::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
}

impl creation::Issuer for Journal {
    fn context(&self) -> koru_store_core::Result<DeviceIdentity> {
        Ok(self.repository.lock().unwrap().creation_issuer().unwrap())
    }
    fn issue(&self, request: &CreationRequest) -> koru_store_core::Result<Seal> {
        let pause = self.pause.lock().unwrap().take();
        if let Some((entered, release)) = pause {
            let _ = entered.send(());
            let _ = release.recv_timeout(BOUND);
        }
        self.repository
            .lock()
            .unwrap()
            .issue_workspace_creation(request, &self.key, 123)
            .map_err(|_| koru_store_core::Error::bare(Code::CreationUnavailable))
    }
}

/// Decisive test 4: a held signing request does not block creation, and a
/// creation lane held and filled to its 32 slots does not block signing.
#[tokio::test(flavor = "multi_thread")]
async fn signing_and_creation_never_wait_on_each_other() {
    let mut fixture = Fixture::new();
    let profile = ProfileId::new();
    fixture.facts.publish(profile, origin(profile));
    let actor = actor(profile);
    let key = DeviceSigningKey::from_secret_bytes(secret());
    let mut repository = SqliteTrustRepository::in_memory().unwrap();
    repository
        .initialize(&DeviceDescriptorV1::new(
            DeviceId::new(),
            "Fixture".into(),
            &key,
            ReplicationEndpointSecret::from_secret_bytes([6; 32]).endpoint_id(),
            1,
        ))
        .unwrap();
    let journal = Arc::new(Journal {
        repository: Mutex::new(repository),
        key,
        pause: Mutex::new(None),
    });
    let issuer = Arc::new(creation::IssuerHandle::new(journal.clone()));
    let (_agent, gateway) = pair(Some(issuer), Some(fixture.handle.clone()));

    // A held signing request; creation still answers.
    let held = fixture.facts.hold();
    let signing = {
        let gateway = gateway.clone();
        let actor = actor.clone();
        tokio::spawn(async move {
            gateway
                .sign_record(Purpose::Fact, &actor, &fact(&actor))
                .await
        })
    };
    fixture.entered().await;
    within(gateway.creation_context()).await.unwrap();
    drop(held);
    within(signing).await.unwrap().unwrap();

    // A held creation issue and every creation slot taken; signing answers.
    let (entered, waiting) = oneshot::channel();
    let (release, blocked) = std::sync::mpsc::channel();
    *journal.pause.lock().unwrap() = Some((entered, blocked));
    let issuing = {
        let gateway = gateway.clone();
        let request = CreationRequest {
            retry: Retry {
                operation: uuid::Uuid::new_v4(),
                issuer: journal
                    .repository
                    .lock()
                    .unwrap()
                    .creation_issuer()
                    .unwrap(),
            },
            intent: Intent {
                profile: ProfileId::new(),
                welcome: None,
                workspace: WorkspaceFields {
                    name: "Fixture".into(),
                    icon: None,
                    color: None,
                },
            },
        };
        tokio::spawn(async move { gateway.issue_creation(request).await })
    };
    within(waiting).await.unwrap();
    let mut contexts = Vec::new();
    for _ in 1..creation::CAPACITY {
        let gateway = gateway.clone();
        contexts.push(tokio::spawn(
            async move { gateway.creation_context().await },
        ));
    }
    within(async {
        while gateway.core.creation.in_flight() < creation::CAPACITY {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_eq!(
        within(gateway.creation_context()).await.unwrap_err().code(),
        Code::CreationUnavailable,
        "the creation lane was not full"
    );
    let message = genesis(&actor);
    let signature = within(gateway.sign_record(Purpose::Genesis, &actor, &message))
        .await
        .unwrap();
    assert!(verifies(&message, &signature));
    release.send(()).unwrap();
    within(issuing).await.unwrap().unwrap();
    for context in contexts {
        within(context).await.unwrap().unwrap();
    }
}
