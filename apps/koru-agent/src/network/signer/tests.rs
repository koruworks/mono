// SPDX-License-Identifier: MPL-2.0

//! The Agent's own answers, through real bridge Links over an in-process
//! duplex: the real identity database in memory, the real own-Profile
//! verifier and a real device key whose uses the test counts. Every wait is
//! bounded.

use super::*;
use koru_device::{
    DeviceDescriptorV1, DeviceId, DevicePublicKey, ProfileLifecycleStateV1, ProfileLifecycleV1,
    RecordId, ReplicationEndpointSecret, SignatureBytes,
};
use koru_network_bridge::wire::signer::{Purpose, RecordKey, SignError};
use koru_network_bridge::wire::{Link, Side};
use koru_store_core::DocumentId;
use koru_store_core::collaboration::{
    Action, ActivationBasis, Appearance, FactBody, FactId, Generation, GenesisBody, SignedFact,
    SignedGenesis,
};
use std::sync::atomic::{AtomicUsize, Ordering};

async fn within<T>(work: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(10), work)
        .await
        .expect("Agent signer fixture deadline")
}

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

struct Fixture {
    anchors: Arc<AgentAnchors>,
    published: Published,
    session: Session,
    key: Arc<CountingKey>,
    identity: DeviceIdentity,
    device: DeviceId,
    _agent: Link,
    gateway: Link,
}

const SECRET: [u8; 32] = [41; 32];

fn fixture() -> Fixture {
    fixture_with_key(SECRET)
}

/// `signing` is the key the signer holds; the identity database always
/// names the key from [`SECRET`].
fn fixture_with_key(signing: [u8; 32]) -> Fixture {
    let identity_key = DeviceSigningKey::from_secret_bytes(SECRET);
    let device = DeviceId::new();
    let mut repository = SqliteTrustRepository::in_memory().unwrap();
    repository
        .initialize(&DeviceDescriptorV1::new(
            device,
            "Here".into(),
            &identity_key,
            ReplicationEndpointSecret::from_secret_bytes([42; 32]).endpoint_id(),
            1,
        ))
        .unwrap();
    let identity = repository.creation_issuer().unwrap();
    let published = Published::default();
    let session = published.begin_session();
    let anchors = Arc::new(AgentAnchors::new(repository, published.clone()));
    let key = Arc::new(CountingKey {
        key: DeviceSigningKey::from_secret_bytes(signing),
        uses: AtomicUsize::new(0),
    });
    let handle = Arc::new(SignerHandle::new(anchors.clone(), key.clone()));
    let (a, b) = tokio::io::duplex(256 * 1024);
    Fixture {
        anchors,
        published,
        session,
        key,
        identity,
        device,
        _agent: Link::attach_with_services(a, Side::Agent, None, None, Some(handle)).unwrap(),
        gateway: Link::attach(b, Side::Gateway, None).unwrap(),
    }
}

impl Fixture {
    fn reference(&self, profile: ProfileId) -> BindingReference {
        BindingReference::device_chain(profile, self.identity, self.identity, vec![]).unwrap()
    }
    fn binding(&self, profile: ProfileId) -> LocalBinding {
        LocalBinding {
            profile,
            reference: self.reference(profile).encode().unwrap(),
        }
    }
    fn actor(&self, profile: ProfileId) -> Actor {
        Actor {
            profile,
            device: self.identity.device,
            binding: self.reference(profile).id().unwrap(),
        }
    }
    fn uses(&self) -> usize {
        self.key.uses.load(Ordering::SeqCst)
    }
    async fn sign(&self, actor: &Actor) -> Result<[u8; 64], SignError> {
        within(self.gateway.sign_record(Purpose::Fact, actor, &fact(actor))).await
    }
}

fn fact(actor: &Actor) -> Vec<u8> {
    SignedFact::signing_bytes(&FactBody {
        workspace: WorkspaceId::new(),
        governance: DocumentId::new(),
        genesis: FactId([1; 32]),
        actor: actor.clone(),
        issuer_generation: Generation::Initial,
        dependencies: Default::default(),
        action: Action::SetAppearance(Appearance {
            name: "Renamed".into(),
            icon: None,
            color: None,
        }),
    })
    .unwrap()
}

fn refused(refusal: Refusal) -> Result<[u8; 64], SignError> {
    Err(SignError::Refused(refusal))
}

/// Decisive test 2 against the Agent's own answers: it signs for a Profile
/// only while that Profile's binding is published, with exactly that
/// binding's evidence id, as this device; a withdrawal (the narrowing the
/// control loop does before it sends a list) and a session's end stop it at
/// once; and no refusal uses the key.
#[tokio::test(flavor = "multi_thread")]
async fn the_agent_signs_only_for_what_it_publishes_now() {
    let fixture = fixture();
    let (mine, other) = (ProfileId::new(), ProfileId::new());
    let actor = fixture.actor(mine);
    assert_eq!(fixture.sign(&actor).await, refused(Refusal::NotAnchored));

    assert!(
        fixture
            .published
            .install(fixture.session, &[fixture.binding(mine)])
    );
    let message = fact(&actor);
    let signature = within(fixture.gateway.sign_record(Purpose::Fact, &actor, &message))
        .await
        .unwrap();
    assert!(
        DevicePublicKey::from_bytes(fixture.identity.public_key)
            .verify_message(&message, SignatureBytes::from_bytes(signature))
    );
    assert_eq!(fixture.uses(), 1);

    let rebound = Actor {
        binding: BindingEvidenceId([7; 32]),
        ..actor.clone()
    };
    assert_eq!(
        fixture.sign(&rebound).await,
        refused(Refusal::BindingMismatch)
    );
    let elsewhere = Actor {
        device: *DeviceId::new().as_uuid().as_bytes(),
        ..actor.clone()
    };
    assert_eq!(
        fixture.sign(&elsewhere).await,
        refused(Refusal::NotThisDevice)
    );
    assert_eq!(
        fixture.sign(&fixture.actor(other)).await,
        refused(Refusal::NotAnchored)
    );

    // Withdrawn: the control loop narrows before it sends the next list.
    fixture.published.narrow_to(&[]);
    assert_eq!(fixture.sign(&actor).await, refused(Refusal::NotAnchored));
    assert!(
        fixture
            .published
            .install(fixture.session, &[fixture.binding(mine)])
    );
    fixture.sign(&actor).await.unwrap();
    // The control session ends.
    drop(ClearOnExit(fixture.published.clone()));
    assert_eq!(fixture.sign(&actor).await, refused(Refusal::NotAnchored));
    assert_eq!(fixture.uses(), 2, "a refusal used the key");
}

/// A Profile the trust view records deleted through its hosted lifecycle is
/// refused at the next request, before the control loop's next pass
/// withdraws it from the list.
#[tokio::test(flavor = "multi_thread")]
async fn a_profile_deleted_in_the_trust_view_is_refused_before_the_next_pass() {
    let fixture = fixture();
    let mine = ProfileId::new();
    let actor = fixture.actor(mine);
    assert!(
        fixture
            .published
            .install(fixture.session, &[fixture.binding(mine)])
    );
    fixture.sign(&actor).await.unwrap();
    let key = DeviceSigningKey::from_secret_bytes(SECRET);
    let deleted = ProfileLifecycleV1::sign(
        RecordId::new(),
        fixture.device,
        mine,
        ProfileLifecycleStateV1::Deleted,
        2,
        uuid::Uuid::new_v4(),
        2_000,
        &key,
    )
    .verify(key.public_key())
    .unwrap();
    fixture
        .anchors
        .repository
        .lock()
        .unwrap()
        .apply(deleted)
        .unwrap();
    assert_eq!(fixture.sign(&actor).await, refused(Refusal::NotAnchored));
    assert_eq!(fixture.uses(), 1);
}

/// The identity the Agent signs as is the identity journal's creation
/// issuer, and a signer holding any other key refuses rather than sign.
#[tokio::test(flavor = "multi_thread")]
async fn the_signer_signs_only_with_the_identity_key() {
    let fixture = fixture();
    assert_eq!(fixture.anchors.identity().unwrap(), fixture.identity);
    let stranger = fixture_with_key([43; 32]);
    let mine = ProfileId::new();
    assert!(
        stranger
            .published
            .install(stranger.session, &[stranger.binding(mine)])
    );
    assert_eq!(
        stranger.sign(&stranger.actor(mine)).await,
        refused(Refusal::Unavailable)
    );
    assert_eq!(stranger.uses(), 0);
}

/// The published set follows the control loop's two steps exactly:
/// narrowing keeps only entries the next list keeps unchanged, and
/// installing leaves out an entry that does not decode or names another
/// Profile.
#[test]
fn the_published_set_narrows_before_and_widens_after() {
    let fixture_profiles = (ProfileId::new(), ProfileId::new(), ProfileId::new());
    let (first, second, third) = fixture_profiles;
    let identity = DeviceIdentity {
        device: [1; 16],
        public_key: [2; 32],
        endpoint: [3; 32],
    };
    let binding = |profile| LocalBinding {
        profile,
        reference: BindingReference::device_chain(profile, identity, identity, vec![])
            .unwrap()
            .encode()
            .unwrap(),
    };
    let published = Published::default();
    let session = published.begin_session();
    assert!(published.install(session, &[binding(first), binding(second)]));
    assert!(published.get(first).is_some() && published.get(second).is_some());

    // The next list keeps `first`, drops `second`, adds `third`.
    published.narrow_to(&[binding(first), binding(third)]);
    assert!(published.get(first).is_some());
    assert!(
        published.get(second).is_none(),
        "a withdrawal waited for the Store"
    );
    assert!(
        published.get(third).is_none(),
        "an addition preceded the Store"
    );
    assert!(published.install(session, &[binding(first), binding(third)]));
    assert!(published.get(third).is_some());

    // A changed reference for a kept Profile is a withdrawal too.
    let mut changed = binding(first);
    changed.reference = BindingReference::device_chain(
        first,
        DeviceIdentity {
            device: [9; 16],
            ..identity
        },
        DeviceIdentity {
            device: [9; 16],
            ..identity
        },
        vec![],
    )
    .unwrap()
    .encode()
    .unwrap();
    published.narrow_to(&[changed]);
    assert!(published.get(first).is_none());

    // Undecodable, and naming another Profile: left out.
    assert!(published.install(
        session,
        &[
            LocalBinding {
                profile: first,
                reference: vec![1, 2, 3],
            },
            LocalBinding {
                profile: second,
                reference: binding(third).reference,
            },
        ],
    ));
    assert!(published.get(first).is_none() && published.get(second).is_none());
}

fn genesis(actor: &Actor, workspace: WorkspaceId) -> Vec<u8> {
    SignedGenesis::signing_bytes(&GenesisBody {
        basis: ActivationBasis {
            workspace,
            authority_id: [9; 32],
            actor: actor.clone(),
        },
        request_id: [8; 16],
        manifest: DocumentId::new(),
        governance: DocumentId::new(),
        manifest_version: vec![],
        appearance: Appearance {
            name: "Shared".into(),
            icon: None,
            color: None,
        },
        initial_attachments: None,
        invitations: None,
    })
    .unwrap()
}

/// Review round F4, against the real journal: a genesis is signed for a
/// workspace this identity sealed through the real issuance path, and
/// refused as `NotSealedHere` for one it never sealed (created before
/// custody, unsealed, or elsewhere), before the key.
#[tokio::test(flavor = "multi_thread")]
async fn a_genesis_needs_a_seal_this_identity_issued() {
    let fixture = fixture();
    let mine = ProfileId::new();
    let actor = fixture.actor(mine);
    assert!(
        fixture
            .published
            .install(fixture.session, &[fixture.binding(mine)])
    );
    let request = koru_store_core::creation::Request {
        retry: koru_store_core::creation::Retry {
            operation: uuid::Uuid::new_v4(),
            issuer: fixture.identity,
        },
        intent: koru_store_core::creation::Intent {
            profile: mine,
            welcome: None,
            workspace: koru_store_core::creation::WorkspaceFields {
                name: "Shared".into(),
                icon: None,
                color: None,
            },
        },
    };
    let sealed = fixture
        .anchors
        .repository
        .lock()
        .unwrap()
        .issue_workspace_creation(
            &request,
            &DeviceSigningKey::from_secret_bytes(SECRET),
            1_000,
        )
        .unwrap()
        .allocation
        .workspace;
    assert_eq!(
        within(fixture.gateway.sign_record(
            Purpose::Genesis,
            &actor,
            &genesis(&actor, WorkspaceId::new())
        ))
        .await,
        refused(Refusal::NotSealedHere)
    );
    assert_eq!(fixture.uses(), 0);
    within(
        fixture
            .gateway
            .sign_record(Purpose::Genesis, &actor, &genesis(&actor, sealed)),
    )
    .await
    .unwrap();
    assert_eq!(fixture.uses(), 1);
}

/// Review round F6: a withdrawal between the decision's read of the set and
/// the signature stops the signature; and while a signature is being made,
/// the set's write side, which `clear` and `narrow_to` take, is held, so a
/// withdrawal that has returned cannot be followed by one.
#[test]
fn a_withdrawal_that_returned_is_never_followed_by_a_signature() {
    let fixture = fixture_without_runtime();
    let mine = ProfileId::new();
    assert!(
        fixture
            .published
            .install(fixture.session, &[fixture.binding(mine)])
    );
    let evidence = fixture.anchors.published(mine).unwrap().unwrap();
    // Withdrawn after the read, before the signature.
    fixture.published.narrow_to(&[]);
    let mut signed = false;
    assert_eq!(
        fixture.anchors.while_published(mine, evidence, &mut || {
            signed = true;
            [0; 64]
        }),
        Err(Refusal::NotAnchored)
    );
    assert!(!signed);

    // While a signature is made, no withdrawal can run.
    assert!(
        fixture
            .published
            .install(fixture.session, &[fixture.binding(mine)])
    );
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release_tx, release) = std::sync::mpsc::channel::<()>();
    let anchors = Arc::clone(&fixture.anchors);
    let signing = std::thread::spawn(move || {
        anchors.while_published(mine, evidence, &mut || {
            entered_tx.send(()).unwrap();
            let _ = release.recv_timeout(std::time::Duration::from_secs(10));
            [1; 64]
        })
    });
    entered
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    assert!(
        matches!(
            fixture.published.0.try_write(),
            Err(std::sync::TryLockError::WouldBlock)
        ),
        "a withdrawal could run while a signature was being made"
    );
    release_tx.send(()).unwrap();
    assert_eq!(signing.join().unwrap(), Ok([1; 64]));
    fixture.published.clear();
    assert_eq!(
        fixture
            .anchors
            .while_published(mine, evidence, &mut || [2; 64]),
        Err(Refusal::NotAnchored)
    );
}

/// Review round F6: a new bridge Link empties the set, and a list a control
/// session acknowledged installs only in the Link generation it began in,
/// so a list from the previous session is never served to the new Link.
#[test]
fn a_new_link_is_served_nothing_from_the_previous_session() {
    let fixture = fixture_without_runtime();
    let mine = ProfileId::new();
    let old = fixture.session;
    assert!(fixture.published.install(old, &[fixture.binding(mine)]));
    assert!(fixture.published.get(mine).is_some());
    fixture.published.link_registered();
    assert!(
        fixture.published.get(mine).is_none(),
        "the new Link inherited a list"
    );
    // A late acknowledgement from the old session installs nothing, and says
    // so: that session can never install again.
    assert!(!fixture.published.install(old, &[fixture.binding(mine)]));
    assert!(fixture.published.get(mine).is_none());
    // The new Link's own session installs.
    let new = fixture.published.begin_session();
    assert!(fixture.published.install(new, &[fixture.binding(mine)]));
    assert!(fixture.published.get(mine).is_some());
}

/// The fixture's anchors and set, built outside a runtime (no Link).
fn fixture_without_runtime() -> Fixture {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async { fixture() })
}
