// SPDX-License-Identifier: MPL-2.0

//! The handshake between two members' auths over an in-memory transport,
//! and what is refused before anything is signed.

use std::sync::atomic::Ordering;

use koru_auth_core::governance::Role;
use koru_auth_core::governance::fixtures::{profile, reference};

use super::*;
use crate::peer::testing::{Signer, admission, device, endpoint, pair, set, workspace};

const ON: Config = Config { internal: true };

#[tokio::test]
async fn two_members_prove_each_other_in_either_direction() {
    let g = workspace();
    let two = admission(&g, 2, Role::Editor);
    let held = set(&[1, 2], &[&two]);
    let (owner, editor) = (device(1, &g, &held), device(2, &g, &held));
    let (one, two_signs) = (Signer::of(1), Signer::of(2));
    let places = Semaphore::new(1);
    let workspace = g.body.basis.workspace;
    for owner_opens in [true, false] {
        let (a, b) = pair(endpoint(1), endpoint(2));
        let b_admitted = b.admitted.clone();
        let a_admitted = a.admitted.clone();
        let (opened, answered) = if owner_opens {
            tokio::join!(
                open(
                    &*owner,
                    &*one,
                    &places,
                    ON,
                    Box::new(a),
                    workspace,
                    profile(2)
                ),
                answer(&*editor, &*two_signs, &places, ON, Box::new(b)),
            )
        } else {
            let (answered, opened) = tokio::join!(
                answer(&*owner, &*one, &places, ON, Box::new(a)),
                open(
                    &*editor,
                    &*two_signs,
                    &places,
                    ON,
                    Box::new(b),
                    workspace,
                    profile(1)
                ),
            );
            (opened, answered)
        };
        let (opened, answered) = (opened.unwrap(), answered.unwrap());
        assert!(opened.opener && !answered.opener);
        assert_eq!(opened.workspace, workspace);
        assert_eq!(opened.peer, answered.own);
        assert_eq!(answered.peer, opened.own);
        // The answerer admits the session once the opener proved itself.
        let answerer_admitted = if owner_opens { b_admitted } else { a_admitted };
        assert!(answerer_admitted.load(Ordering::SeqCst));
    }
    assert_eq!(one.calls.load(Ordering::SeqCst), 2);
    assert_eq!(two_signs.calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_begin_the_view_does_not_name_is_refused_before_any_signature() {
    let g = workspace();
    let two = admission(&g, 2, Role::Editor);
    let held = set(&[1, 2], &[&two]);
    let owner = device(1, &g, &held);
    let signer = Signer::of(1);
    let places = Semaphore::new(1);
    let begin = |reference: BindingReference, generation| {
        Frame::Begin {
            workspace: g.body.basis.workspace,
            genesis: g.id().unwrap(),
            generation,
            reference,
            nonce: [9; 32],
        }
        .encode()
        .unwrap()
    };
    // Someone who is not a member; a member at another generation; a member
    // from another endpoint than its pinned device's.
    for (from, frame) in [
        (endpoint(3), begin(reference(3), Generation::Initial)),
        (endpoint(2), begin(reference(2), Generation::Initial)),
        (
            endpoint(3),
            begin(reference(2), Generation::Granted(two.id().unwrap())),
        ),
    ] {
        let (remote, local) = pair(from, endpoint(1));
        assert!(remote.sender().send(frame).await);
        assert!(
            answer(&*owner, &*signer, &places, ON, Box::new(local))
                .await
                .is_err()
        );
        drop(remote);
    }
    assert_eq!(signer.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_dial_that_does_not_reach_the_members_pinned_device_sends_nothing() {
    let g = workspace();
    let two = admission(&g, 2, Role::Editor);
    let held = set(&[1, 2], &[&two]);
    let owner = device(1, &g, &held);
    let signer = Signer::of(1);
    let places = Semaphore::new(1);
    let (local, mut remote) = pair(endpoint(1), endpoint(3));
    assert_eq!(
        open(
            &*owner,
            &*signer,
            &places,
            ON,
            Box::new(local),
            g.body.basis.workspace,
            profile(2),
        )
        .await
        .err(),
        Some(Failure::Refused)
    );
    assert_eq!(remote.recv().await, None);
    // Nor is anyone dialed who is not a member.
    let (local, _remote) = pair(endpoint(1), endpoint(3));
    assert_eq!(
        open(
            &*owner,
            &*signer,
            &places,
            ON,
            Box::new(local),
            g.body.basis.workspace,
            profile(3),
        )
        .await
        .err(),
        Some(Failure::NoStanding)
    );
    assert_eq!(signer.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_published_build_takes_part_in_nothing() {
    let g = workspace();
    let two = admission(&g, 2, Role::Editor);
    let held = set(&[1, 2], &[&two]);
    let owner = device(1, &g, &held);
    let signer = Signer::of(1);
    let places = Semaphore::new(1);
    let off = Config { internal: false };
    let (local, _remote) = pair(endpoint(1), endpoint(2));
    assert_eq!(
        open(
            &*owner,
            &*signer,
            &places,
            off,
            Box::new(local),
            g.body.basis.workspace,
            profile(2),
        )
        .await
        .err(),
        Some(Failure::Refused)
    );
    let (_remote, local) = pair(endpoint(2), endpoint(1));
    assert_eq!(
        answer(&*owner, &*signer, &places, off, Box::new(local))
            .await
            .err(),
        Some(Failure::Refused)
    );
    assert_eq!(signer.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn a_challenge_signed_for_live_does_not_pass_for_membership() {
    use ed25519_dalek::Signer as _;
    let g = workspace();
    let owner = actor_of(&reference(1)).unwrap();
    let editor_reference = reference(2);
    let editor = actor_of(&editor_reference).unwrap();
    let expected = Expected {
        workspace: g.body.basis.workspace,
        genesis: g.id().unwrap(),
        own: &owner,
        own_generation: Generation::Initial,
        own_endpoint: endpoint(1),
        peer_reference: &editor_reference,
        peer_generation: Generation::Initial,
        peer_endpoint: endpoint(2),
        nonce: [5; 32],
        scope: Scope::Membership,
    };
    let provider = |scope| Context {
        workspace: expected.workspace,
        genesis: expected.genesis,
        actor: editor.clone(),
        generation: Generation::Initial,
        claimant_endpoint: endpoint(2),
        provider_endpoint: endpoint(1),
        scope,
        nonce: [5; 32],
    };
    let initiator = Context {
        workspace: expected.workspace,
        genesis: expected.genesis,
        actor: owner.clone(),
        generation: Generation::Initial,
        claimant_endpoint: endpoint(1),
        provider_endpoint: endpoint(2),
        scope: Scope::Membership,
        nonce: [6; 32],
    };
    let key = ed25519_dalek::SigningKey::from_bytes(&[2; 32]);
    let sign = |context: &Context| key.sign(&context.message().unwrap()).to_bytes();
    let honest = provider(Scope::Membership);
    assert!(
        check_challenge(
            &expected,
            &initiator,
            &honest,
            &editor_reference,
            &sign(&honest)
        )
        .is_ok()
    );
    let live = provider(Scope::Live);
    assert!(
        check_challenge(
            &expected,
            &initiator,
            &live,
            &editor_reference,
            &sign(&live)
        )
        .is_err()
    );
    assert!(
        check_challenge(
            &expected,
            &initiator,
            &honest,
            &editor_reference,
            &sign(&live)
        )
        .is_err()
    );
}
