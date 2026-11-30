// SPDX-License-Identifier: MPL-2.0

//! Two members' auths holding a session: what crosses, what does not, and
//! how a membership ends. No Store anywhere.

use std::time::Duration;

use koru_auth_core::governance::fixtures::{fact, member, profile};
use koru_auth_core::governance::{Action, Expected, Generation, Role, SignedFact, SignedGenesis};
use koru_auth_worker::Offer;
use tokio::sync::Semaphore;

use super::*;
use crate::RootAuth;
use crate::peer::Config;
use crate::peer::handshake::{answer, open};
use crate::peer::testing::{Set, Signer, admission, device, endpoint, pair, set, workspace};

const ON: Config = Config { internal: true };

fn fast() -> Timing {
    Timing {
        idle: Duration::from_millis(200),
        silence: Duration::from_secs(5),
        recheck: Duration::from_millis(10),
        answer: Duration::from_secs(2),
    }
}

/// Member 1's and member 2's devices, proved to each other.
async fn established(
    g: &SignedGenesis,
    owner_holds: &Set,
    editor_holds: &Set,
) -> (Arc<RootAuth>, Arc<RootAuth>, Established, Established) {
    let (owner, editor) = (device(1, g, owner_holds), device(2, g, editor_holds));
    let places = Semaphore::new(2);
    let (one, two) = (Signer::of(1), Signer::of(2));
    let (a, b) = pair(endpoint(1), endpoint(2));
    let (opened, answered) = tokio::join!(
        open(
            &*owner,
            &*one,
            &places,
            ON,
            Box::new(a),
            g.body.basis.workspace,
            profile(2)
        ),
        answer(&*editor, &*two, &places, ON, Box::new(b)),
    );
    (owner, editor, opened.unwrap(), answered.unwrap())
}

/// Wait until `check` holds, or fail.
async fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    while !check() {
        assert!(Instant::now() < until, "{what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn holds(auth: &RootAuth, g: &SignedGenesis, fact: &SignedFact) -> bool {
    auth.view(g.body.basis.workspace)
        .is_some_and(|view| view.facts.contains_key(&fact.id().unwrap()))
}

/// A Store-side write on one device: the committed copy grew by `facts`.
fn committed(auth: &RootAuth, g: &SignedGenesis, held: &Set, facts: &[&SignedFact]) -> Set {
    let mut next = held.clone();
    for fact in facts {
        next.1.insert(fact.id().unwrap(), (*fact).clone());
    }
    auth.union(g, &next.0, &next.1, Offer::Committed).unwrap();
    next
}

#[tokio::test]
async fn each_members_own_change_reaches_the_other_and_a_third_partys_does_not() {
    let g = workspace();
    let two = admission(&g, 2, Role::Editor);
    let three = admission(&g, 3, Role::Viewer);
    let base = set(&[1, 2, 3], &[&two, &three]);
    let (owner, editor, a, b) = established(&g, &base, &base).await;
    let (_stop, stopped) = watch::channel(false);
    let held = (
        tokio::spawn(hold(owner.clone(), a, fast(), stopped.clone())),
        tokio::spawn(hold(editor.clone(), b, fast(), stopped)),
    );
    // The Owner's own name, written on the Owner's device.
    let owner_name = fact(&g, 1, Generation::Initial, &[], member("Owner"));
    let after = committed(&owner, &g, &base, &[&owner_name]);
    eventually("the Owner's name reaches the editor", || {
        holds(&editor, &g, &owner_name)
    })
    .await;
    // The editor's own name, written on the editor's device.
    let editor_name = fact(
        &g,
        2,
        Generation::Granted(two.id().unwrap()),
        &[two.id().unwrap()],
        member("Two"),
    );
    committed(&editor, &g, &base, &[&editor_name]);
    eventually("the editor's name reaches the Owner", || {
        holds(&owner, &g, &editor_name)
    })
    .await;
    // Member 3's name, which only the Owner's device holds: only its author
    // may bring it, so it never crosses.
    let third = fact(
        &g,
        3,
        Generation::Granted(three.id().unwrap()),
        &[three.id().unwrap()],
        member("Three"),
    );
    committed(&owner, &g, &after, &[&third]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!holds(&editor, &g, &third));
    held.0.abort();
    held.1.abort();
}

#[tokio::test]
async fn a_removal_reaches_the_removed_member_and_ends_the_session() {
    let g = workspace();
    let two = admission(&g, 2, Role::Editor);
    let base = set(&[1, 2], &[&two]);
    let (owner, editor, a, b) = established(&g, &base, &base).await;
    let (_stop, stopped) = watch::channel(false);
    let held = (
        tokio::spawn(hold(owner.clone(), a, fast(), stopped.clone())),
        tokio::spawn(hold(editor.clone(), b, fast(), stopped)),
    );
    let removal = fact(
        &g,
        1,
        Generation::Initial,
        &[two.id().unwrap()],
        Action::Remove {
            target: profile(2),
            expected: Expected {
                generation: Generation::Granted(two.id().unwrap()),
                predecessor: Some(two.id().unwrap()),
            },
        },
    );
    committed(&owner, &g, &base, &[&removal]);
    assert_eq!(held.0.await.unwrap(), Ended::MembershipOver);
    assert_eq!(held.1.await.unwrap(), Ended::MembershipOver);
    // The removed member's own auth holds its removal.
    assert!(holds(&editor, &g, &removal));
    assert_eq!(editor.members(g.body.basis.workspace).unwrap().len(), 1);
}

#[tokio::test]
async fn a_members_leave_reaches_the_other_side() {
    let g = workspace();
    let two = admission(&g, 2, Role::Editor);
    let base = set(&[1, 2], &[&two]);
    let (owner, editor, a, b) = established(&g, &base, &base).await;
    let (_stop, stopped) = watch::channel(false);
    let held = (
        tokio::spawn(hold(owner.clone(), a, fast(), stopped.clone())),
        tokio::spawn(hold(editor.clone(), b, fast(), stopped)),
    );
    let leave = fact(
        &g,
        2,
        Generation::Granted(two.id().unwrap()),
        &[two.id().unwrap()],
        Action::Leave {
            expected: Expected {
                generation: Generation::Granted(two.id().unwrap()),
                predecessor: Some(two.id().unwrap()),
            },
        },
    );
    committed(&editor, &g, &base, &[&leave]);
    assert_eq!(held.1.await.unwrap(), Ended::MembershipOver);
    assert_eq!(held.0.await.unwrap(), Ended::MembershipOver);
    assert!(holds(&owner, &g, &leave));
    assert_eq!(owner.members(g.body.basis.workspace).unwrap().len(), 1);
}

#[tokio::test]
async fn a_fact_the_peer_may_not_bring_is_refused_and_a_broken_frame_ends_the_session() {
    let g = workspace();
    let two = admission(&g, 2, Role::Editor);
    let three = admission(&g, 3, Role::Viewer);
    let base = set(&[1, 2, 3], &[&two, &three]);
    let (owner, _editor, a, mut b) = established(&g, &base, &base).await;
    let (_stop, stopped) = watch::channel(false);
    let held = tokio::spawn(hold(owner.clone(), a, fast(), stopped));
    // The editor's side, by hand: member 3's name sent by member 2.
    let third = fact(
        &g,
        3,
        Generation::Granted(three.id().unwrap()),
        &[three.id().unwrap()],
        member("Three"),
    );
    let material = koru_auth_core::governance::material::Material {
        genesis: g.clone(),
        references: vec![koru_auth_core::governance::fixtures::reference(1)],
        facts: vec![third.clone()],
    };
    let (transfer, frames) = exchange::frames(&material, None).unwrap();
    let sender = b.transport.sender();
    for frame in frames {
        assert!(sender.send(frame).await);
    }
    let answer = loop {
        let frame = Frame::decode(&b.transport.recv().await.unwrap()).unwrap();
        if let Frame::Unavailable { reason, transfer } = frame {
            break (reason, transfer);
        }
    };
    assert_eq!(answer, (Reason::NoCurrentWitness, Some(transfer)));
    assert!(!holds(&owner, &g, &third));
    // A handshake frame after Ready is not what an honest device sends.
    assert!(sender.send(Frame::Ready.encode().unwrap()).await);
    assert_eq!(held.await.unwrap(), Ended::Malformed);
}
