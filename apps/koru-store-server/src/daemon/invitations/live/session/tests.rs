// SPDX-License-Identifier: MPL-2.0

//! The handshake's own checks over real Ed25519 signatures. The two-Store
//! sessions over the real channel and signer are in
//! `first_share/tests/live_session.rs`.
use super::*;
use koru_device::DeviceSigningKey;
use koru_store_core::profile_units::binding::DeviceIdentity;

struct Side {
    key: DeviceSigningKey,
    reference: BindingReference,
    actor: Actor,
    endpoint: [u8; 32],
}

fn side(secret: u8, endpoint: u8) -> Side {
    let key = DeviceSigningKey::from_secret_bytes([secret; 32]);
    let identity = DeviceIdentity {
        device: [secret; 16],
        public_key: *key.public_key().as_bytes(),
        endpoint: [endpoint; 32],
    };
    let reference =
        BindingReference::device_chain(ProfileId::new(), identity, identity, vec![]).unwrap();
    let actor = actor_of(&reference).unwrap();
    Side {
        key,
        reference,
        actor,
        endpoint: [endpoint; 32],
    }
}

fn sign(key: &DeviceSigningKey, context: &Context) -> [u8; 64] {
    *key.sign_message(&context.message().unwrap()).as_bytes()
}

struct Session {
    workspace: WorkspaceId,
    genesis: FactId,
    opener: Side,
    answerer: Side,
    answerer_member: CollaboratorMember,
    opener_nonce: [u8; 32],
    answerer_nonce: [u8; 32],
}

impl Session {
    fn new() -> Self {
        let answerer = side(2, 20);
        Self {
            workspace: WorkspaceId::new(),
            genesis: FactId([4; 32]),
            opener: side(1, 10),
            answerer_member: CollaboratorMember {
                generation: Generation::Granted(FactId([5; 32])),
                role: Role::Editor,
                reference: answerer.reference.clone(),
            },
            answerer,
            opener_nonce: [7; 32],
            answerer_nonce: [8; 32],
        }
    }
    /// What the opener must sign: its own context with the answerer's nonce.
    fn opener_context(&self) -> Context {
        Context {
            workspace: self.workspace,
            genesis: self.genesis,
            actor: self.opener.actor.clone(),
            generation: Generation::Initial,
            claimant_endpoint: self.opener.endpoint,
            provider_endpoint: self.answerer.endpoint,
            scope: Scope::Live,
            nonce: self.answerer_nonce,
        }
    }
    /// What the answerer signs: its own context with the opener's nonce.
    fn answerer_context(&self) -> Context {
        Context {
            workspace: self.workspace,
            genesis: self.genesis,
            actor: self.answerer.actor.clone(),
            generation: self.answerer_member.generation,
            claimant_endpoint: self.answerer.endpoint,
            provider_endpoint: self.opener.endpoint,
            scope: Scope::Live,
            nonce: self.opener_nonce,
        }
    }
    fn expected(&self) -> Opened<'_> {
        Opened {
            workspace: self.workspace,
            genesis: self.genesis,
            own: &self.opener.actor,
            own_generation: Generation::Initial,
            own_endpoint: self.opener.endpoint,
            peer: &self.answerer_member,
            peer_endpoint: self.answerer.endpoint,
            nonce: self.opener_nonce,
        }
    }
    fn challenge(&self, provider: &Context, signature: &[u8; 64]) -> Result<Context> {
        check_challenge(
            &self.expected(),
            &self.opener_context(),
            provider,
            &self.answerer.reference,
            signature,
        )
    }
}

#[test]
fn an_honest_challenge_and_proof_pass_and_name_exactly_this_session() {
    let s = Session::new();
    let provider = s.answerer_context();
    let ours = s
        .challenge(&provider, &sign(&s.answerer.key, &provider))
        .unwrap();
    assert!(ours == s.opener_context());
    check_proof(&ours, &s.opener.reference, &sign(&s.opener.key, &ours)).unwrap();
}

#[test]
fn a_proof_from_another_session_another_direction_or_one_changed_nonce_refuses() {
    let s = Session::new();
    let provider = s.answerer_context();
    let honest = sign(&s.answerer.key, &provider);

    // Another session: the same answerer signed for an earlier opener nonce.
    let mut earlier = provider.clone();
    earlier.nonce = [9; 32];
    assert!(
        s.challenge(&provider, &sign(&s.answerer.key, &earlier))
            .is_err()
    );
    assert!(
        s.challenge(&earlier, &sign(&s.answerer.key, &earlier))
            .is_err()
    );

    // The other direction: the answerer's signature from a session the
    // answerer opened, which names the same two endpoints the other way.
    let mut reversed = provider.clone();
    reversed.claimant_endpoint = s.opener.endpoint;
    reversed.provider_endpoint = s.answerer.endpoint;
    assert!(
        s.challenge(&provider, &sign(&s.answerer.key, &reversed))
            .is_err()
    );
    assert!(
        s.challenge(&reversed, &sign(&s.answerer.key, &reversed))
            .is_err()
    );

    // Reflection: the answerer's own signature handed back as the opener's
    // proof, and the opener's handed in as the answerer's.
    let ours = s.challenge(&provider, &honest).unwrap();
    assert!(check_proof(&ours, &s.opener.reference, &honest).is_err());
    assert!(s.challenge(&provider, &sign(&s.opener.key, &ours)).is_err());

    // One nonce changed in what the opener signs.
    let mut changed = ours.clone();
    changed.nonce[0] ^= 1;
    assert!(check_proof(&ours, &s.opener.reference, &sign(&s.opener.key, &changed)).is_err());

    // Another device's key over the right context.
    let stranger = side(3, 10);
    assert!(check_proof(&ours, &s.opener.reference, &sign(&stranger.key, &ours)).is_err());
    assert!(check_proof(&ours, &stranger.reference, &sign(&stranger.key, &ours)).is_err());
}

#[test]
fn a_challenge_must_come_from_the_pinned_member_at_its_own_endpoint() {
    let s = Session::new();
    let provider = s.answerer_context();
    let signature = sign(&s.answerer.key, &provider);

    // Another member's reference, even with a valid signature by its key.
    let other = side(3, 20);
    let mut posing = provider.clone();
    posing.actor = other.actor.clone();
    assert!(
        check_challenge(
            &s.expected(),
            &s.opener_context(),
            &posing,
            &other.reference,
            &sign(&other.key, &posing),
        )
        .is_err()
    );

    // The channel authenticated another endpoint than the pinned reference's.
    let mut elsewhere = s.expected();
    elsewhere.peer_endpoint = [21; 32];
    assert!(
        check_challenge(
            &elsewhere,
            &s.opener_context(),
            &provider,
            &s.answerer.reference,
            &signature,
        )
        .is_err()
    );

    // A stale generation, the Bootstrap scope, another workspace.
    for change in 0..3 {
        let mut wrong = provider.clone();
        match change {
            0 => wrong.generation = Generation::Granted(FactId([6; 32])),
            1 => wrong.scope = Scope::Bootstrap,
            _ => wrong.workspace = WorkspaceId::new(),
        }
        assert!(s.challenge(&wrong, &sign(&s.answerer.key, &wrong)).is_err());
    }

    // The context the opener is asked to sign must be its own, exactly.
    let mut theirs = s.opener_context();
    theirs.actor = other.actor;
    assert!(
        check_challenge(
            &s.expected(),
            &theirs,
            &provider,
            &s.answerer.reference,
            &signature,
        )
        .is_err()
    );
}

#[test]
fn only_a_strict_begin_opens_a_live_session() {
    let s = Session::new();
    let begin = Frame::Begin {
        workspace: s.workspace,
        genesis: s.genesis,
        generation: Generation::Initial,
        reference: s.opener.reference.clone(),
        nonce: s.opener_nonce,
    }
    .encode()
    .unwrap();
    assert_eq!(&begin[..4], &BEGIN);
    assert!(matches!(begin_frame(&begin), Ok(Frame::Begin { .. })));
    let ready = Frame::Ready.encode().unwrap();
    assert!(begin_frame(&ready).is_err());
    let proof = Frame::Proof([8; 64]).encode().unwrap();
    assert!(begin_frame(&proof).is_err());
    let mut trailing = begin.clone();
    trailing.push(0);
    assert!(begin_frame(&trailing).is_err());
}

#[test]
fn after_ready_only_a_well_formed_heartbeat_or_the_final_notice_is_understood() {
    let cut = koru_store_core::collaborator_live::GovernanceCut::from_bytes([3; 32]).unwrap();
    let have = Frame::GovernanceHave {
        cut,
        facts: vec![FactId([1; 32]), FactId([2; 32])],
    }
    .encode()
    .unwrap();
    assert!(matches!(after_ready(&have), Some(Incoming::Have)));
    let empty = Frame::GovernanceHave {
        cut,
        facts: Vec::new(),
    }
    .encode()
    .unwrap();
    assert!(matches!(after_ready(&empty), Some(Incoming::Have)));
    // The decoder takes any order; liveness does not: repeated, descending
    // or zero ids renew nothing and end the session.
    for ids in [[1u8, 1], [2, 1], [0, 1]] {
        let mut bytes = vec![1, 18, 1, 5];
        bytes.extend_from_slice(&[3; 32]);
        bytes.extend_from_slice(&2u16.to_be_bytes());
        for id in ids {
            bytes.extend_from_slice(&[id; 32]);
        }
        assert!(after_ready(&bytes).is_none(), "{ids:?}");
    }
    let notice = Frame::Unavailable {
        reason: UnavailableReason::AuthorityChanged,
        transfer: None,
    }
    .encode()
    .unwrap();
    assert!(matches!(after_ready(&notice), Some(Incoming::Final)));
    // Any other reason, a transfer-scoped one, or any other frame ends it.
    for frame in [
        Frame::Unavailable {
            reason: UnavailableReason::Unsupported,
            transfer: None,
        },
        Frame::Ready,
        Frame::Proof([8; 64]),
    ] {
        assert!(after_ready(&frame.encode().unwrap()).is_none());
    }
    let mut trailing = have.clone();
    trailing.push(0);
    assert!(after_ready(&trailing).is_none());
}

#[test]
fn a_roster_never_goes_backwards() {
    let at = |counter: i32| {
        let mut version = loro::VersionVector::default();
        version.set_end(loro::ID::new(1, counter));
        version
    };
    let (old, new) = (at(3), at(5));
    // A capture over the roster it was decided against, however old.
    assert!(takes(true, Some(&new), Some(&old)));
    // Over a roster installed meanwhile: only if not newer than itself.
    assert!(takes(false, Some(&old), Some(&new)));
    assert!(takes(false, Some(&new), Some(&new)));
    assert!(!takes(false, Some(&new), Some(&old)));
    // Never back over a removal made meanwhile; the first roster is taken.
    assert!(!takes(false, None, Some(&new)));
    assert!(takes(true, None, Some(&new)));
    // A removal removes only what it was decided against.
    assert!(takes(true, Some(&old), None));
    assert!(!takes(false, Some(&new), None));
    assert!(!takes(true, None, None));
}

/// `begin` in an internal build, which the test build is.
fn begin_frame(bytes: &[u8]) -> Result<Frame> {
    assert!(koru_channel::ReleaseChannel::this_build_is_internal());
    begin(bytes)
}
