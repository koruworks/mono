// SPDX-License-Identifier: MPL-2.0

//! A member removed while apart dials its remover: told once, by its
//! remover only, and not at all when the remover chose not to tell.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use koru_auth_core::governance::fixtures::{fact, profile};
use koru_auth_core::governance::{Action, Expected, Role, SignedFact, SignedGenesis};
use tokio::sync::Semaphore;

use super::*;
use crate::RootAuth;
use crate::peer::handshake::{Answered, open, respond};
use crate::peer::testing::{Set, Signer, admission, device, endpoint, pair, set, workspace};
use crate::peer::{Config, Failure};

const ON: Config = Config { internal: true };

fn removal_of_two(
    g: &SignedGenesis,
    by: u128,
    by_generation: Generation,
    two: &SignedFact,
    deps: &[FactId],
) -> SignedFact {
    fact(
        g,
        by,
        by_generation,
        deps,
        Action::Remove {
            target: profile(2),
            expected: Expected {
                generation: Generation::Granted(two.id().unwrap()),
                predecessor: Some(two.id().unwrap()),
            },
        },
    )
}

/// The removed editor dials the Owner, which answers with `notices`.
async fn dial(
    owner: &Arc<RootAuth>,
    editor: &Arc<RootAuth>,
    g: &SignedGenesis,
    notices: &Notices,
    owner_signs: &Signer,
) -> (Result<(), Failure>, Result<Answered, Failure>) {
    let places = Semaphore::new(2);
    let editor_signs = Signer::of(2);
    let (a, b) = pair(endpoint(2), endpoint(1));
    let (opened, answered) = tokio::join!(
        open(
            editor,
            &*editor_signs,
            &places,
            ON,
            Box::new(a),
            g.body.basis.workspace,
            profile(1)
        ),
        respond(
            &**owner,
            owner_signs,
            &places,
            ON,
            Box::new(b),
            Some(notices)
        ),
    );
    (opened.map(|_| ()), answered)
}

fn holds(auth: &RootAuth, g: &SignedGenesis, fact: &SignedFact) -> bool {
    auth.view(g.body.basis.workspace)
        .is_some_and(|view| view.facts.contains_key(&fact.id().unwrap()))
}

fn base(g: &SignedGenesis) -> (SignedFact, Set) {
    let two = admission(g, 2, Role::Editor);
    let held = set(&[1, 2], &[&two]);
    (two, held)
}

#[tokio::test]
async fn a_member_removed_while_apart_is_told_once_when_it_dials() {
    let g = workspace();
    let (two, held) = base(&g);
    let removal = removal_of_two(&g, 1, Generation::Initial, &two, &[two.id().unwrap()]);
    let owner = device(1, &g, &set(&[1, 2], &[&two, &removal]));
    let editor = device(2, &g, &held);
    let notices = Notices::default();
    let signer = Signer::of(1);
    let (opened, answered) = dial(&owner, &editor, &g, &notices, &signer).await;
    assert_eq!(opened.err(), Some(Failure::Removed));
    assert!(matches!(answered, Ok(Answered::Told { accepted: true })));
    assert!(holds(&editor, &g, &removal));
    assert_eq!(notices.told(), 1);
    // Told and taken: never answered again, and nothing more is signed.
    let signed = signer.calls.load(Ordering::SeqCst);
    let editor_again = device(2, &g, &held);
    let (_, answered) = dial(&owner, &editor_again, &g, &notices, &signer).await;
    assert!(matches!(answered, Err(Failure::NoStanding)));
    assert_eq!(signer.calls.load(Ordering::SeqCst), signed);
}

#[tokio::test]
async fn a_removal_chosen_not_to_be_told_is_not_answered() {
    let g = workspace();
    let (two, held) = base(&g);
    let removal = removal_of_two(&g, 1, Generation::Initial, &two, &[two.id().unwrap()]);
    let owner = device(1, &g, &set(&[1, 2], &[&two, &removal]));
    owner
        .set_untold_removal(
            g.body.basis.workspace,
            profile(2),
            Generation::Granted(two.id().unwrap()),
        )
        .unwrap();
    let editor = device(2, &g, &held);
    let notices = Notices::default();
    let signer = Signer::of(1);
    let (opened, answered) = dial(&owner, &editor, &g, &notices, &signer).await;
    assert!(opened.is_err());
    assert!(matches!(answered, Err(Failure::NoStanding)));
    assert!(!holds(&editor, &g, &removal));
    assert_eq!(signer.calls.load(Ordering::SeqCst), 0);
    // The choice cleared, the removal is told.
    owner
        .clear_untold_removal(g.body.basis.workspace, profile(2))
        .unwrap();
    let (opened, _) = dial(&owner, &editor, &g, &notices, &signer).await;
    assert_eq!(opened.err(), Some(Failure::Removed));
}

#[tokio::test]
async fn only_the_remover_tells() {
    let g = workspace();
    let two = admission(&g, 2, Role::Editor);
    let three = admission(&g, 3, Role::Admin);
    // Member 3, an Admin, removed member 2; the Owner's device holds it.
    let removal = removal_of_two(
        &g,
        3,
        Generation::Granted(three.id().unwrap()),
        &two,
        &[two.id().unwrap(), three.id().unwrap()],
    );
    let owner = device(1, &g, &set(&[1, 2, 3], &[&two, &three, &removal]));
    let editor = device(2, &g, &set(&[1, 2, 3], &[&two, &three]));
    let notices = Notices::default();
    let signer = Signer::of(1);
    let (opened, answered) = dial(&owner, &editor, &g, &notices, &signer).await;
    assert!(opened.is_err());
    assert!(matches!(answered, Err(Failure::NoStanding)));
    assert_eq!(signer.calls.load(Ordering::SeqCst), 0);
}
