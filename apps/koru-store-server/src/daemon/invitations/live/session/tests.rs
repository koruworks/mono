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
fn only_a_well_formed_have_is_taken() {
    assert!(well_formed_have(&[]));
    assert!(well_formed_have(&[FactId([1; 32]), FactId([2; 32])]));
    // The decoder takes any order; liveness and the exchange do not.
    for ids in [[1u8, 1], [2, 1], [0, 1]] {
        assert!(
            !well_formed_have(&[FactId([ids[0]; 32]), FactId([ids[1]; 32])]),
            "{ids:?}"
        );
    }
}

#[test]
fn after_ready_only_the_exchanges_frames_are_understood_and_anything_else_ends_the_session() {
    let cut = GovernanceCut::from_bytes([3; 32]).unwrap();
    let transfer = TransferId::from_bytes([4; 32]).unwrap();
    let have = Frame::GovernanceHave {
        cut,
        facts: vec![FactId([1; 32]), FactId([2; 32])],
    }
    .encode()
    .unwrap();
    assert!(matches!(
        after_ready(&have),
        Some(Frame::GovernanceHave { .. })
    ));
    let empty = Frame::GovernanceHave {
        cut,
        facts: Vec::new(),
    }
    .encode()
    .unwrap();
    assert!(matches!(
        after_ready(&empty),
        Some(Frame::GovernanceHave { .. })
    ));
    // The decoder takes any order; a held session does not: repeated,
    // descending or zero ids end it.
    for ids in [[1u8, 1], [2, 1], [0, 1]] {
        let mut bytes = vec![1, 18, 1, 5];
        bytes.extend_from_slice(&[3; 32]);
        bytes.extend_from_slice(&2u16.to_be_bytes());
        for id in ids {
            bytes.extend_from_slice(&[id; 32]);
        }
        assert!(after_ready(&bytes).is_none(), "{ids:?}");
    }
    let understood = [
        Frame::Unavailable {
            reason: UnavailableReason::AuthorityChanged,
            transfer: None,
        },
        Frame::Unavailable {
            reason: UnavailableReason::GovernancePending,
            transfer: Some(transfer),
        },
        Frame::Accepted {
            kind: AcceptedKind::Governance,
            transfer,
        },
        Frame::GovernanceHeader {
            transfer,
            total: 10,
            facts: 1,
            references: 1,
            terminal: None,
        },
        Frame::Chunk {
            transfer,
            offset: 0,
            bytes: vec![1; 10],
        },
    ];
    for frame in understood {
        // A chunk's bytes run to the frame's end; every other frame's
        // layout is exact, and trailing bytes end the session.
        let exact = !matches!(frame, Frame::Chunk { .. });
        let bytes = frame.encode().unwrap();
        assert!(after_ready(&bytes).is_some());
        let mut trailing = bytes;
        trailing.push(0);
        assert_eq!(after_ready(&trailing).is_none(), exact);
    }
    // Any other frame: the handshake's, after Ready.
    for frame in [Frame::Ready, Frame::Proof([8; 64])] {
        assert!(after_ready(&frame.encode().unwrap()).is_none());
    }
    let mut trailing = have;
    trailing.push(0);
    assert!(after_ready(&trailing).is_none());
    assert!(after_ready(&[]).is_none());
    assert!(after_ready(&[1, 18, 1, 99]).is_none());
}

#[test]
fn back_offs_grow_to_their_most_and_bar_a_misbehaving_pair() {
    let mut delay = Duration::ZERO;
    let mut steps = Vec::new();
    for _ in 0..7 {
        delay = grown(delay, SEND_BACKOFF);
        steps.push(delay.as_secs());
    }
    assert_eq!(steps, [1, 2, 4, 8, 16, 30, 30]);
    let shared = Shared::default();
    let key = (WorkspaceId::new(), ProfileId::new());
    assert!(!shared.judge_waiting(&key));
    shared.judge_refused(&key);
    assert!(shared.judge_waiting(&key));
    shared.judge_accepted(&key);
    assert!(!shared.judge_waiting(&key));
    assert!(!shared.barred(&key));
    shared.misbehaved(&key);
    assert!(shared.barred(&key));
    // Accepting a transfer resets the judgement back-off, never the bar.
    shared.judge_accepted(&key);
    assert!(shared.barred(&key));
    assert!(!shared.barred(&(key.0, ProfileId::new())));
}

/// The content budget, in operations, is kept per workspace and delivering
/// peer: spending one pair's leaves another peer in the same workspace and
/// the same peer in another workspace whole. A change over what is left
/// waits for that much; the budget refills evenly with time, never past
/// full; it goes below zero only when more was imported than allowed (a
/// staging is charged whatever came of it), and later changes then wait
/// until it is paid back. No change larger than the whole budget is ever
/// admitted.
#[test]
fn the_content_budget_is_per_pair_and_refills() {
    let shared = Shared::default();
    *shared.hooks.content_budget.lock().unwrap() = Some((1_000, Duration::from_millis(400)));
    let (here, elsewhere) = (WorkspaceId::new(), WorkspaceId::new());
    let (peer, other) = (ProfileId::new(), ProfileId::new());
    let key = (here, peer);
    assert_eq!(shared.content_budget_size(), 1_000);
    assert_eq!(
        shared.content_allowance(&key),
        1_000,
        "a fresh pair's budget is full"
    );
    shared.charge_content(&key, 800);
    let left = shared.content_allowance(&key);
    assert!((200..400).contains(&left), "after 800 of 1,000: {left}");
    assert_eq!(shared.content_allowance(&(here, other)), 1_000);
    assert_eq!(shared.content_allowance(&(elsewhere, peer)), 1_000);
    // A change over what is left waits for it; nobody else waits.
    shared.content_over_budget(&key, 900);
    assert!(shared.budget_waiting(&key));
    assert!(!shared.budget_waiting(&(here, other)));
    assert!(!shared.budget_waiting(&(elsewhere, peer)));
    // It refills with time, and is never more than full.
    std::thread::sleep(Duration::from_millis(500));
    assert!(!shared.budget_waiting(&key), "the budget did not refill");
    assert_eq!(shared.content_allowance(&key), 1_000);
    // An admitted change no longer waits.
    shared.budget_admitted(&key);
    assert!(!shared.budget_waiting(&key));
    // Charged more than it holds (an import past what its headers said, or
    // stagings charged whatever came of them): the next waits until it is
    // paid back. (1,000 refills in 400 ms: from -2,000, ten take 804 ms.)
    shared.charge_content(&key, 3_000);
    assert_eq!(shared.content_allowance(&key), 0);
    assert!(shared.budget_left(&key) < -1_500.0);
    shared.content_over_budget(&key, 10);
    assert!(shared.budget_waiting(&key));
    std::thread::sleep(Duration::from_millis(400));
    assert!(shared.budget_waiting(&key), "a debt was forgiven");
    std::thread::sleep(Duration::from_millis(500));
    assert!(!shared.budget_waiting(&key), "a debt was never paid back");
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

/// Review: `is_ready` answers `true` on a poisoned session table, the safe
/// answer for the dialer (it then does not dial a pair twice). The delivery
/// read reuses it for what the Share panel tells a person, where `true`
/// becomes "Connected. Your changes reach the members who are online now."
/// for every member, while no session can be read at all. The delivery read
/// now asks `is_connected`, which answers no; the dialer keeps its yes.
#[test]
fn review_a_poisoned_session_table_never_reads_as_connected() {
    let shared = std::sync::Arc::new(Shared::default());
    let poison = std::sync::Arc::clone(&shared);
    let _ = std::thread::spawn(move || {
        let _held = poison.sessions.lock().unwrap();
        panic!("a panic while the session table is held");
    })
    .join();
    assert!(shared.sessions.is_poisoned());
    let key = (WorkspaceId::new(), ProfileId::new());
    assert!(
        !shared.is_connected(&key),
        "a member with no readable session is reported as connected"
    );
    assert!(
        shared.is_ready(&key),
        "the dialer's answer changed: it would dial a pair twice"
    );
}
