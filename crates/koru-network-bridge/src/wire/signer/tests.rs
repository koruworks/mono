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

const INVITER: [u8; 32] = [41; 32];
const SESSION: [u8; 32] = [42; 32];

/// A claim's input: the request's canonical bytes, the inviter's endpoint
/// id and the session binding.
fn claim_input(request: &AdmissionRequest, inviter: [u8; 32], session: [u8; 32]) -> Vec<u8> {
    [request.canonical().as_slice(), &inviter, &session].concat()
}

fn claim(actor: &Actor) -> Vec<u8> {
    claim_input(
        &request(actor.profile, Target::Workspace(WorkspaceId::new())),
        INVITER,
        SESSION,
    )
}
fn member_read(actor: &Actor) -> Vec<u8> {
    member_read_in(actor, member_read_proof::Scope::Bootstrap)
}

fn member_read_in(actor: &Actor, scope: member_read_proof::Scope) -> Vec<u8> {
    member_read_proof::Context {
        workspace: WorkspaceId::new(),
        genesis: FactId([51; 32]),
        actor: actor.clone(),
        generation: Generation::Granted(FactId([52; 32])),
        claimant_endpoint: identity().endpoint,
        provider_endpoint: INVITER,
        scope,
        nonce: SESSION,
    }
    .message()
    .unwrap()
}

/// The bytes the Agent signs for `input`.
fn signed(purpose: Purpose, actor: &Actor, input: &[u8]) -> Vec<u8> {
    check_input(purpose, actor, input).unwrap().message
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

/// Scripted Agent facts. `held` keeps every decision inside `published`,
/// after it read the set and before it answers, until released; `entered`
/// reports each decision that reached it. A workspace in `unsealed` has no
/// creation seal from this device.
struct Facts {
    identity: Mutex<std::result::Result<DeviceIdentity, Refusal>>,
    published: Mutex<BTreeMap<ProfileId, BindingEvidenceId>>,
    unsealed: Mutex<BTreeSet<WorkspaceId>>,
    /// Decisions for these Profiles are held too, whatever `held` says.
    held_profiles: Mutex<BTreeSet<ProfileId>>,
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
        self.held_profiles.lock().unwrap().clear();
        self.changed.notify_all();
    }
    /// Hold only `profile`'s decisions, until the guard drops.
    fn hold_profile(self: &Arc<Self>, profile: ProfileId) -> Held {
        self.held_profiles.lock().unwrap().insert(profile);
        Held(Arc::clone(self))
    }
    /// Let `profile`'s decisions go, keeping every other hold.
    fn release_profile(&self, profile: ProfileId) {
        let _held = self.held.lock().unwrap();
        self.held_profiles.lock().unwrap().remove(&profile);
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
        // Read first, as the Agent does before its slow trust-view read; a
        // withdrawal while held is then seen only by `while_published`.
        let answer = self.published.lock().unwrap().get(&profile).copied();
        if let Some(entered) = self.entered.lock().unwrap().as_ref() {
            let _ = entered.send(());
        }
        let held = self.held.lock().unwrap();
        let _released = self
            .changed
            .wait_timeout_while(held, BOUND, |held| {
                *held || self.held_profiles.lock().unwrap().contains(&profile)
            })
            .unwrap();
        Ok(answer)
    }
    fn sealed(&self, workspace: WorkspaceId) -> std::result::Result<bool, Refusal> {
        Ok(!self.unsealed.lock().unwrap().contains(&workspace))
    }
    fn while_published(
        &self,
        profile: ProfileId,
        evidence: BindingEvidenceId,
        sign: &mut dyn FnMut() -> [u8; 64],
    ) -> std::result::Result<[u8; 64], Refusal> {
        let published = self.published.lock().unwrap();
        if published.get(&profile) == Some(&evidence) {
            Ok(sign())
        } else {
            Err(Refusal::NotAnchored)
        }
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
            unsealed: Mutex::new(BTreeSet::new()),
            held_profiles: Mutex::new(BTreeSet::new()),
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
            (Purpose::MemberReadProof, member_read(&actor)),
        ];
        let messages: Vec<Vec<u8>> = inputs
            .iter()
            .map(|(purpose, input)| signed(*purpose, &actor, input))
            .collect();
        // A genesis and a fact are signed as given; a claim's signed bytes
        // are built by the Agent.
        assert_eq!(messages[0], inputs[0].1);
        assert_eq!(messages[1], inputs[1].1);
        assert!(messages[2].starts_with(claim_proof::DOMAIN));
        assert!(messages[3].starts_with(member_read_proof::DOMAIN));
        let mut signatures = Vec::new();
        for ((purpose, input), message) in inputs.iter().zip(&messages) {
            let before = fixture.uses();
            let signature = gateway.sign_record(*purpose, &actor, input).await.unwrap();
            assert_eq!(fixture.uses(), before + 1);
            assert!(verifies(message, &signature), "{purpose:?} did not verify");
            for other in Purpose::ALL.into_iter().filter(|other| other != purpose) {
                assert_eq!(
                    gateway.sign_record(other, &actor, input).await,
                    Err(SignError::Refused(Refusal::WrongPurpose)),
                    "{purpose:?} input requested as {other:?}"
                );
            }
            assert_eq!(fixture.uses(), before + 1, "a refusal used the key");
            signatures.push(signature);
        }
        for (index, signature) in signatures.iter().enumerate() {
            for (other, message) in messages.iter().enumerate() {
                if other != index {
                    assert!(
                        !verifies(message, signature),
                        "the {:?} signature verified as {:?}",
                        inputs[index].0,
                        inputs[other].0
                    );
                }
            }
        }
        // The claim-proof verifier accepts exactly the claim's signature,
        // for its request, actor, inviter and session.
        let request = claim_proof::decode(&inputs[2].1[..claim_proof::request_len()]).unwrap();
        let public = DevicePublicKey::from_bytes(identity().public_key);
        claim_proof::verify(
            &public,
            &request,
            &actor,
            &INVITER,
            &SESSION,
            &signatures[2],
        )
        .unwrap();
        assert!(
            claim_proof::verify(
                &public,
                &request,
                &actor,
                &INVITER,
                &SESSION,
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
async fn member_read_binds_current_agent_endpoint_actor_and_publication() {
    within(async {
        let fixture = Fixture::new();
        let profile = ProfileId::new();
        fixture.facts.publish(profile, origin(profile));
        let actor = actor(profile);
        let (_agent, gateway) = fixture.pair();
        let input = member_read(&actor);
        let context = member_read_proof::Context::decode(&input).unwrap();
        let mut changed = context.clone();
        changed.claimant_endpoint = [99; 32];
        assert_eq!(
            gateway
                .sign_record(
                    Purpose::MemberReadProof,
                    &actor,
                    &changed.message().unwrap()
                )
                .await,
            Err(SignError::Refused(Refusal::NotThisDevice))
        );
        changed = context.clone();
        changed.actor.profile = ProfileId::new();
        assert_eq!(
            gateway
                .sign_record(
                    Purpose::MemberReadProof,
                    &actor,
                    &changed.message().unwrap()
                )
                .await,
            Err(SignError::Refused(Refusal::ActorMismatch))
        );
        assert_eq!(fixture.uses(), 0);
        let signature = gateway
            .sign_record(Purpose::MemberReadProof, &actor, &input)
            .await
            .unwrap();
        context.verify(&identity().public_key, &signature).unwrap();
        fixture.facts.withdraw(profile);
        assert_eq!(
            gateway
                .sign_record(Purpose::MemberReadProof, &actor, &input)
                .await,
            Err(SignError::Refused(Refusal::NotAnchored))
        );
        assert_eq!(fixture.uses(), 1);
    })
    .await;
}

/// Every scope of the member read proof is signed by this same build's
/// Agent, auth's membership scope included, and each signature verifies
/// only for its own scope.
#[tokio::test(flavor = "multi_thread")]
async fn member_read_signs_every_scope_including_auths_membership_session() {
    within(async {
        let fixture = Fixture::new();
        let profile = ProfileId::new();
        fixture.facts.publish(profile, origin(profile));
        let actor = actor(profile);
        let (_agent, gateway) = fixture.pair();
        for scope in [
            member_read_proof::Scope::Bootstrap,
            member_read_proof::Scope::Live,
            member_read_proof::Scope::Membership,
        ] {
            let input = member_read_in(&actor, scope);
            let context = member_read_proof::Context::decode(&input).unwrap();
            assert_eq!(context.scope, scope);
            let signature = gateway
                .sign_record(Purpose::MemberReadProof, &actor, &input)
                .await
                .unwrap();
            context.verify(&identity().public_key, &signature).unwrap();
            let mut other = context.clone();
            other.scope = if scope == member_read_proof::Scope::Membership {
                member_read_proof::Scope::Live
            } else {
                member_read_proof::Scope::Membership
            };
            assert!(other.verify(&identity().public_key, &signature).is_err());
        }
        assert_eq!(fixture.uses(), 3);
    })
    .await;
}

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
        let conversation = claim_input(
            &request(profile, Target::Conversation(ConversationId::new())),
            INVITER,
            SESSION,
        );
        let workspace_claim = request(profile, Target::Workspace(WorkspaceId::new()));
        let no_session = claim_input(&workspace_claim, INVITER, [0; 32]);
        let built = signed(Purpose::ClaimProof, &actor, &claim);
        let mut cases: Vec<(&str, Purpose, &Actor, Vec<u8>, Refusal)> = vec![
            (
                "an all-zero session binding",
                Purpose::ClaimProof,
                &actor,
                no_session,
                Refusal::Malformed,
            ),
            (
                "the request alone (the earlier form)",
                Purpose::ClaimProof,
                &actor,
                workspace_claim.canonical(),
                Refusal::Malformed,
            ),
            (
                "a bare request digest",
                Purpose::ClaimProof,
                &actor,
                workspace_claim.digest().0.to_vec(),
                Refusal::Malformed,
            ),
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
        // A claim-proof message is never itself an input.
        for other in [seal, endpoint, name, reference, built] {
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
/// deadline and frees its slot. When it does come, late, another request is
/// still waiting — the late reply arrives first on the ordered Link — and it
/// is dropped: the waiting request gets its own signature, not the late one,
/// and the Link stays open. A reply naming a request nobody ever made is
/// dropped the same way.
#[tokio::test(flavor = "multi_thread")]
async fn a_lost_reply_times_out_and_a_late_one_closes_nothing() {
    let mut fixture = Fixture::new();
    let (late_profile, waiting_profile) = (ProfileId::new(), ProfileId::new());
    fixture.facts.publish(late_profile, origin(late_profile));
    fixture
        .facts
        .publish(waiting_profile, origin(waiting_profile));
    let late_actor = actor(late_profile);
    let waiting_actor = actor(waiting_profile);
    let (agent, gateway) = fixture.pair();
    let held = fixture.facts.hold_profile(late_profile);
    let late = genesis(&late_actor);
    let waited = within(gateway.sign_within(
        Purpose::Genesis,
        &late_actor,
        &late,
        Duration::from_millis(200),
    ))
    .await;
    assert_eq!(waited, Err(SignError::TimedOut));
    assert_eq!(
        gateway.core.signer.in_flight(),
        0,
        "the timed-out slot leaked"
    );
    fixture.entered().await;

    // A second request waits, held, while the late reply is answered.
    let _waiting_held = fixture.facts.hold_profile(waiting_profile);
    let message = fact(&waiting_actor);
    let waiting = {
        let gateway = gateway.clone();
        let actor = waiting_actor.clone();
        let message = message.clone();
        tokio::spawn(async move { gateway.sign_record(Purpose::Fact, &actor, &message).await })
    };
    fixture.entered().await;
    assert_eq!(gateway.core.signer.in_flight(), 1);
    fixture.facts.release_profile(late_profile);
    // The late reply arrives and is dropped while the other request waits.
    within(async {
        while gateway.core.signer.dropped.load(Ordering::SeqCst) < 1 {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_eq!(fixture.uses(), 1);
    assert_eq!(gateway.core.signer.in_flight(), 1);
    fixture.facts.release_profile(waiting_profile);
    let signature = within(waiting).await.unwrap().unwrap();
    assert!(
        verifies(&message, &signature),
        "the waiting request was handed the late reply"
    );
    assert!(!verifies(&late, &signature));
    drop(held);
    let actor = waiting_actor;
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

// ----------------------------------------------------------------------------
// Review round: the Agent's own bounds and guards.

/// The reviewer's attack, as fixed: a peer that floods the Agent with signer
/// requests and never reads its replies (here, 20,000 refused at once for an
/// unknown purpose) does not grow the Agent's tasks without bound: each
/// request holds one of `REPLY_PLACES` until its reply is in the control
/// lane, and a request finding none closes the Link, which aborts the rest.
#[tokio::test(flavor = "multi_thread")]
async fn an_unread_flood_of_signer_requests_closes_the_link_with_bounded_tasks() {
    use tokio::io::AsyncWriteExt as _;
    let fixture = Fixture::new();
    let (mut raw, agent_end) = tokio::io::duplex(4096);
    let agent = Link::attach_with_services(
        agent_end,
        Side::Agent,
        None,
        None,
        Some(fixture.handle.clone()),
    )
    .unwrap();
    let actor = actor(ProfileId::new());
    // Purpose 9: answered at once with UnknownPurpose, no decision, no permit.
    let body = frame_body(9, &actor, b"x");
    const FLOOD: u64 = 20_000;
    let mut most_waiting = 0;
    for id in 1..=FLOOD {
        let mut header = [0u8; HEADER_LEN];
        header[..4].copy_from_slice(&MAGIC);
        header[4] = WIRE_VERSION;
        header[5] = Kind::SignerRequest as u8;
        header[6..14].copy_from_slice(&id.to_le_bytes());
        header[14..].copy_from_slice(&(body.len() as u32).to_le_bytes());
        let written = within(async {
            raw.write_all(&header).await?;
            raw.write_all(&body).await
        })
        .await;
        most_waiting = most_waiting.max(agent.core.signer.places.taken());
        if written.is_err() || agent.is_closed() {
            break;
        }
    }
    within(async {
        while !agent.is_closed() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(
        most_waiting <= REPLY_PLACES,
        "{most_waiting} replies waited for room"
    );
    let tasks = agent.core.tasks.lock().unwrap().len();
    assert!(
        tasks < 1_000,
        "the Agent holds {tasks} tasks for {FLOOD} unread signer refusals"
    );
}

/// The Agent signs a genesis only for a workspace its creation journal
/// sealed: another workspace refuses as `NotSealedHere`, before the key.
#[tokio::test(flavor = "multi_thread")]
async fn a_genesis_for_a_workspace_this_device_never_sealed_refuses() {
    let fixture = Fixture::new();
    let profile = ProfileId::new();
    fixture.facts.publish(profile, origin(profile));
    let actor = actor(profile);
    let (_agent, gateway) = fixture.pair();
    let input = genesis(&actor);
    let workspace = check_input(Purpose::Genesis, &actor, &input)
        .unwrap()
        .genesis_workspace
        .unwrap();
    fixture.facts.unsealed.lock().unwrap().insert(workspace);
    assert_eq!(
        within(gateway.sign_record(Purpose::Genesis, &actor, &input)).await,
        Err(SignError::Refused(Refusal::NotSealedHere))
    );
    assert_eq!(fixture.uses(), 0, "an unsealed genesis reached the key");
    // A fact or a claim for that workspace is not a genesis, and is not
    // asked about seals.
    within(gateway.sign_record(Purpose::Fact, &actor, &fact(&actor)))
        .await
        .unwrap();
    fixture.facts.unsealed.lock().unwrap().clear();
    within(gateway.sign_record(Purpose::Genesis, &actor, &input))
        .await
        .unwrap();
    assert_eq!(fixture.uses(), 2);
}

/// A binding withdrawn after the decision read it and before the signature
/// stops the signature: the key is used only under the Agent's guard, after
/// checking the published set again.
#[tokio::test(flavor = "multi_thread")]
async fn a_withdrawal_during_the_decision_stops_the_signature() {
    let mut fixture = Fixture::new();
    let profile = ProfileId::new();
    fixture.facts.publish(profile, origin(profile));
    let actor = actor(profile);
    let (_agent, gateway) = fixture.pair();
    let held = fixture.facts.hold();
    let pending = {
        let gateway = gateway.clone();
        let actor = actor.clone();
        tokio::spawn(async move {
            gateway
                .sign_record(Purpose::Fact, &actor, &fact(&actor))
                .await
        })
    };
    // The decision has read "published" and waits; now withdraw.
    fixture.entered().await;
    fixture.facts.withdraw(profile);
    drop(held);
    assert_eq!(
        within(pending).await.unwrap(),
        Err(SignError::Refused(Refusal::NotAnchored))
    );
    assert_eq!(fixture.uses(), 0, "a withdrawn binding was signed for");
}

/// Governance format 3's new fact shapes cross the Agent's decode and
/// re-encode byte for byte: a Grant with its pin (serialized last, only when
/// present) and a member-profile fact are signed as given; a Grant whose pin
/// field is spelled out as null, which the encoder never writes, is not.
#[tokio::test(flavor = "multi_thread")]
async fn format_three_facts_survive_the_agents_re_encoding() {
    let fixture = Fixture::new();
    let profile = ProfileId::new();
    fixture.facts.publish(profile, origin(profile));
    let actor = actor(profile);
    let (_agent, gateway) = fixture.pair();
    let body = |action| FactBody {
        workspace: WorkspaceId::new(),
        governance: DocumentId::new(),
        genesis: FactId([1; 32]),
        actor: actor.clone(),
        issuer_generation: Generation::Initial,
        dependencies: BTreeSet::new(),
        action,
    };
    let member = ProfileId::new();
    let pinned = SignedFact::signing_bytes(&body(Action::Grant {
        target: member,
        expected: None,
        role: koru_store_core::collaboration::Role::Viewer,
        pin: Some(origin(member)),
    }))
    .unwrap();
    let named = SignedFact::signing_bytes(&body(Action::SetMemberProfile(
        koru_store_core::collaboration::MemberProfile {
            icon: None,
            name: "Member".into(),
            color: None,
        },
    )))
    .unwrap();
    for input in [&pinned, &named] {
        assert_eq!(&signed(Purpose::Fact, &actor, input), input);
        let signature = within(gateway.sign_record(Purpose::Fact, &actor, input))
            .await
            .unwrap();
        assert!(verifies(input, &signature));
    }
    let unpinned = SignedFact::signing_bytes(&body(Action::Grant {
        target: member,
        expected: None,
        role: koru_store_core::collaboration::Role::Viewer,
        pin: None,
    }))
    .unwrap();
    let text = String::from_utf8(unpinned).unwrap();
    assert!(!text.contains("\"pin\""), "an absent pin was written");
    let spelled = text.replacen("\"role\":\"Viewer\"", "\"role\":\"Viewer\",\"pin\":null", 1);
    assert_ne!(spelled, text);
    assert_eq!(
        within(gateway.sign_record(Purpose::Fact, &actor, spelled.as_bytes())).await,
        Err(SignError::Refused(Refusal::Malformed))
    );
    assert_eq!(fixture.uses(), 2);
}
