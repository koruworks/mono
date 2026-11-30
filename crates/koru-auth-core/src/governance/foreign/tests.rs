// SPDX-License-Identifier: MPL-2.0

//! The live rule over held values: what a peer may bring, and what a
//! terminal transfer may carry as history. Member `n` signs with seed `n`;
//! member 1 is the Owner.

use super::*;
use crate::governance::fixtures::{fact, genesis, grant, member, profile, reference};
use crate::governance::{Expected, SignedGenesis};

type Held = (
    BTreeMap<BindingEvidenceId, BindingReference>,
    BTreeMap<FactId, SignedFact>,
);

fn held(facts: &[&SignedFact], members: &[u128]) -> Held {
    (
        members
            .iter()
            .map(|n| (reference(*n).id().unwrap(), reference(*n)))
            .collect(),
        facts
            .iter()
            .map(|fact| (fact.id().unwrap(), (*fact).clone()))
            .collect(),
    )
}

fn admit(g: &SignedGenesis, n: u128, role: Role) -> SignedFact {
    fact(g, 1, Generation::Initial, &[], grant(n, role))
}

fn sent(
    g: &SignedGenesis,
    (references, facts): &Held,
    sent_references: &[BindingReference],
    sent_facts: &[SignedFact],
    peer: u128,
    generation: Generation,
    loss: Option<FactId>,
) -> Result<Option<Accepted>, ForeignRefusal> {
    judge(
        g,
        references,
        facts,
        sent_references,
        sent_facts,
        &crate::governance::fixtures::pinned(peer),
        generation,
        loss,
    )
}

#[test]
fn a_peers_own_fact_crosses_and_anything_already_held_is_nothing() {
    let g = genesis(10);
    let two = admit(&g, 2, Role::Editor);
    let receiver = held(&[&two], &[1, 2]);
    let named = fact(&g, 1, Generation::Initial, &[], member("Owner"));
    let accepted = sent(
        &g,
        &receiver,
        &[],
        std::slice::from_ref(&named),
        1,
        Generation::Initial,
        None,
    )
    .unwrap()
    .unwrap();
    assert_eq!(accepted.added, vec![named.id().unwrap()]);
    assert_eq!(accepted.facts, vec![named]);
    // What is held, byte for byte, is nothing to take.
    assert!(
        sent(
            &g,
            &receiver,
            &[reference(2)],
            std::slice::from_ref(&two),
            1,
            Generation::Initial,
            None
        )
        .unwrap()
        .is_none()
    );
    // A held id with other bytes is not an honest transfer.
    let mut resigned = two.clone();
    resigned.signature = vec![9; 64];
    assert_eq!(
        sent(
            &g,
            &receiver,
            &[],
            &[resigned],
            1,
            Generation::Initial,
            None
        )
        .err(),
        Some(ForeignRefusal::Invalid)
    );
}

#[test]
fn only_the_author_may_bring_a_fact_and_only_with_its_ancestors() {
    let g = genesis(10);
    let two = admit(&g, 2, Role::Editor);
    let receiver = held(&[&two], &[1, 2]);
    // Member 2's name, sent by the Owner: a third party's fact.
    let named = fact(
        &g,
        2,
        Generation::Granted(two.id().unwrap()),
        &[two.id().unwrap()],
        member("Two"),
    );
    assert_eq!(
        sent(
            &g,
            &receiver,
            &[],
            std::slice::from_ref(&named),
            1,
            Generation::Initial,
            None
        )
        .err(),
        Some(ForeignRefusal::NoCurrentWitness)
    );
    // The Owner's fact over something the receiver never got.
    let missing = FactId([7; 32]);
    let late = fact(&g, 1, Generation::Initial, &[missing], member("Owner"));
    assert_eq!(
        sent(&g, &receiver, &[], &[late], 1, Generation::Initial, None).err(),
        Some(ForeignRefusal::MissingAncestors)
    );
}

#[test]
fn an_admins_grant_is_refused() {
    let g = genesis(10);
    let two = admit(&g, 2, Role::Admin);
    let receiver = held(&[&two], &[1, 2]);
    let three = fact(
        &g,
        2,
        Generation::Granted(two.id().unwrap()),
        &[two.id().unwrap()],
        grant(3, Role::Viewer),
    );
    assert_eq!(
        sent(
            &g,
            &receiver,
            &[reference(3)],
            &[three],
            2,
            Generation::Granted(two.id().unwrap()),
            None
        )
        .err(),
        Some(ForeignRefusal::NotPermitted)
    );
}

#[test]
fn a_removal_carries_a_third_members_fact_as_history_only_as_a_terminal() {
    let g = genesis(10);
    let two = admit(&g, 2, Role::Editor);
    let three = admit(&g, 3, Role::Editor);
    let named = fact(
        &g,
        3,
        Generation::Granted(three.id().unwrap()),
        &[three.id().unwrap()],
        member("Three"),
    );
    let removal = fact(
        &g,
        1,
        Generation::Initial,
        &[two.id().unwrap(), three.id().unwrap(), named.id().unwrap()],
        Action::Remove {
            target: profile(2),
            expected: Expected {
                generation: Generation::Granted(two.id().unwrap()),
                predecessor: Some(two.id().unwrap()),
            },
        },
    );
    // Member 2's copy: the Owner and itself. It never heard of member 3.
    let receiver = held(&[&two], &[1, 2]);
    let closure = [three.clone(), named.clone(), removal.clone()];
    // Not a terminal: member 3's name is a third party's fact.
    assert_eq!(
        sent(
            &g,
            &receiver,
            &[reference(3)],
            &closure,
            1,
            Generation::Initial,
            None
        )
        .err(),
        Some(ForeignRefusal::NoCurrentWitness)
    );
    // As the removal's terminal, the closure rides in with it.
    let accepted = sent(
        &g,
        &receiver,
        &[reference(3)],
        &closure,
        1,
        Generation::Initial,
        Some(removal.id().unwrap()),
    )
    .unwrap()
    .unwrap();
    assert_eq!(accepted.added.len(), 3);
    assert_eq!(accepted.references, vec![reference(3)]);
    // A terminal whose loss is not new carries nothing.
    let after = held(&[&two, &three, &named, &removal], &[1, 2, 3]);
    let extra = fact(&g, 1, Generation::Initial, &[], member("Owner"));
    assert_eq!(
        sent(
            &g,
            &after,
            &[],
            &[extra],
            1,
            Generation::Initial,
            Some(removal.id().unwrap())
        )
        .err(),
        Some(ForeignRefusal::NoCurrentWitness)
    );
}
