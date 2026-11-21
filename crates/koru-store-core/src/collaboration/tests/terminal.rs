// SPDX-License-Identifier: MPL-2.0

//! A removal (or a Leave) carries its history: the facts it depends on,
//! whoever signed them, taken only with it and only as history
//! (`Governance::foreign_terminal_candidate`). Member 3's copy receives the
//! Owner's removal of member 3, made after member 4 joined and stated its
//! name, which member 3 never heard of.

use super::*;

fn grant(target: u128, role: Role) -> Action {
    Action::Grant {
        target: actor(target).profile,
        expected: None,
        role,
        pin: None,
    }
}

fn named(name: &str) -> Action {
    Action::SetMemberProfile(MemberProfile {
        icon: None,
        name: name.into(),
        color: None,
    })
}

fn remove(target: u128, generation: Generation, predecessor: FactId) -> Action {
    Action::Remove {
        target: actor(target).profile,
        expected: Expected {
            generation,
            predecessor: Some(predecessor),
        },
    }
}

/// The Owner (1) admits an Admin (2), who admits an Editor (3), and the
/// Owner admits a Viewer (5): member 3's copy. Answers it and the ids of the
/// Admin's, the Editor's and the Viewer's Grants.
fn copy(x: &Fx) -> (Governance, FactId, FactId, FactId) {
    let unit = x.create(7);
    let admin = x.fact(1, Generation::Initial, &[], grant(2, Role::Admin));
    let a = admin.id().unwrap();
    let unit = x.add(&unit, &admin).unwrap();
    let editor = x.fact(2, Generation::Granted(a), &[a], grant(3, Role::Editor));
    let e = editor.id().unwrap();
    let unit = x.add(&unit, &editor).unwrap();
    let viewer = x.fact(1, Generation::Initial, &[e], grant(5, Role::Viewer));
    let v = viewer.id().unwrap();
    (x.add(&unit, &viewer).unwrap(), a, e, v)
}

/// The Owner admits member 4, who states its name; then the Owner removes
/// member 3 over both. Answers the three new facts.
fn newcomer_then_removal(x: &Fx, v: FactId, e: FactId) -> [SignedFact; 3] {
    let admit = x.fact(1, Generation::Initial, &[v], grant(4, Role::Editor));
    let g = admit.id().unwrap();
    let name = x.fact(4, Generation::Granted(g), &[g], named("Four"));
    let removal = x.fact(
        1,
        Generation::Initial,
        &[name.id().unwrap()],
        remove(3, Generation::Granted(e), e),
    );
    [admit, name, removal]
}

/// Member 3's copy judges a terminal of `facts` from the Owner whose loss is
/// the last of them.
fn judged(
    held: &Governance,
    x: &Fx,
    facts: &[SignedFact],
) -> std::result::Result<Option<ForeignCandidate>, ForeignRefusal> {
    // The newcomer's reference only with its Grant, as a terminal carries it.
    let admits_four = facts.iter().any(|fact| {
        matches!(&fact.body.action, Action::Grant { target, .. } if *target == actor(4).profile)
    });
    let references = if admits_four {
        vec![reference(1), reference(4)]
    } else {
        vec![reference(1)]
    };
    held.foreign_terminal_candidate(
        &x.g,
        &references,
        facts,
        &pinned(1),
        Generation::Initial,
        facts.last().unwrap().id().unwrap(),
        &Evidence,
    )
}

fn refused(
    result: std::result::Result<Option<ForeignCandidate>, ForeignRefusal>,
) -> ForeignRefusal {
    match result {
        Ok(_) => panic!("the terminal was accepted"),
        Err(refusal) => refusal,
    }
}

/// The removal arrives with the newcomer's Grant and own name as history and
/// takes effect; the newcomer is a member with its name. The rule for every
/// other transfer, from the author alone, still refuses the same facts.
#[test]
fn a_removal_carries_a_newcomers_own_name_as_history() {
    let x = Fx::pinned();
    let (held, _, e, v) = copy(&x);
    let facts = newcomer_then_removal(&x, v, e);
    let candidate = judged(&held, &x, &facts).unwrap().expect("something new");
    let ids: BTreeSet<FactId> = facts.iter().map(|fact| fact.id().unwrap()).collect();
    assert_eq!(
        candidate.added.iter().copied().collect::<BTreeSet<_>>(),
        ids
    );
    let projection = candidate.unit.project(&Evidence).unwrap();
    assert_eq!(projection.active_role(actor(3).profile), None);
    assert_eq!(projection.active_role(actor(4).profile), Some(Role::Editor));
    assert_eq!(projection.profiles[&actor(4).profile].name, "Four");
    // Each fact keeps its own author.
    let all = candidate.unit.facts().unwrap();
    assert_eq!(
        all[&facts[1].id().unwrap()].body.actor.profile,
        actor(4).profile
    );
    assert_eq!(
        held.foreign_candidate(
            &x.g,
            &[reference(1), reference(4)],
            &facts,
            &pinned(1),
            Generation::Initial,
            &Evidence,
        )
        .err(),
        Some(ForeignRefusal::NoCurrentWitness),
        "a transfer that is not a terminal gained history"
    );
}

/// Nothing outside the loss's closure rides in: a later statement of the
/// newcomer's that the removal does not depend on refuses the transfer.
#[test]
fn a_fact_the_removal_does_not_depend_on_refuses_the_terminal() {
    let x = Fx::pinned();
    let (held, _, e, v) = copy(&x);
    let [admit, name, removal] = newcomer_then_removal(&x, v, e);
    let g = admit.id().unwrap();
    let later = x.fact(
        4,
        Generation::Granted(g),
        &[name.id().unwrap()],
        named("Again"),
    );
    assert_eq!(
        refused(judged(&held, &x, &[admit, name, later, removal])),
        ForeignRefusal::Invalid
    );
}

/// All or nothing: a removal the sender may not make takes nothing in, its
/// history included, and a terminal whose loss is not the sender's own (here
/// the newcomer's name named as the loss) takes nothing either.
#[test]
fn nothing_is_taken_unless_the_removal_itself_is() {
    let x = Fx::pinned();
    let (held, a, e, v) = copy(&x);
    let before = held.facts().unwrap().len();
    let [admit, name, _] = newcomer_then_removal(&x, v, e);
    // The Admin "removes" the Owner over the newcomer's facts.
    let owner_removed = x.fact(
        2,
        Generation::Granted(a),
        &[name.id().unwrap()],
        Action::Remove {
            target: actor(1).profile,
            expected: Expected {
                generation: Generation::Initial,
                predecessor: None,
            },
        },
    );
    let from_admin = held.foreign_terminal_candidate(
        &x.g,
        &[reference(1), reference(4)],
        &[admit.clone(), name.clone(), owner_removed.clone()],
        &pinned(2),
        Generation::Granted(a),
        owner_removed.id().unwrap(),
        &Evidence,
    );
    assert!(from_admin.is_err(), "a removal of the Owner was accepted");
    // The loss named is a history fact, not the sender's.
    let named_loss = held.foreign_terminal_candidate(
        &x.g,
        &[reference(1), reference(4)],
        &[admit, name.clone()],
        &pinned(1),
        Generation::Initial,
        name.id().unwrap(),
        &Evidence,
    );
    assert_eq!(refused(named_loss), ForeignRefusal::NoCurrentWitness);
    assert_eq!(held.facts().unwrap().len(), before);
}

/// The removal itself is judged as before: from the sender at its own
/// generation.
#[test]
fn the_removal_is_still_the_senders_own_at_its_generation() {
    let x = Fx::pinned();
    let (held, _, e, v) = copy(&x);
    let facts = newcomer_then_removal(&x, v, e);
    let wrong_generation = held.foreign_terminal_candidate(
        &x.g,
        &[reference(1), reference(4)],
        &facts,
        &pinned(1),
        Generation::Granted(e),
        facts[2].id().unwrap(),
        &Evidence,
    );
    assert_eq!(refused(wrong_generation), ForeignRefusal::NoCurrentWitness);
}

/// Every history fact keeps its own signature, scope and pin checks: an
/// altered signature, a statement for another workspace, and one signed from
/// a device that is not the newcomer's pin each refuse the whole transfer as
/// something an honest device never sends.
#[test]
fn a_history_fact_with_a_bad_signature_scope_or_pin_refuses_the_terminal() {
    let x = Fx::pinned();
    let (held, _, e, v) = copy(&x);
    let [admit, name, _] = newcomer_then_removal(&x, v, e);
    let g = admit.id().unwrap();
    let over = |history: &SignedFact| {
        x.fact(
            1,
            Generation::Initial,
            &[history.id().unwrap()],
            remove(3, Generation::Granted(e), e),
        )
    };
    let mut altered = name.clone();
    altered.signature[0] ^= 1;
    let mut elsewhere_body = name.body.clone();
    elsewhere_body.workspace = WorkspaceId::from_uuid(uuid::Uuid::from_u128(0xE15E));
    let elsewhere = SignedFact {
        signature: ed_sign(4, &SignedFact::signing_bytes(&elsewhere_body).unwrap()),
        body: elsewhere_body,
    };
    let other_device = signed_with(&x.g, 4, 0xA0, Generation::Granted(g), &[g], named("Four"));
    for history in [altered, elsewhere, other_device] {
        let removal = over(&history);
        assert_eq!(
            refused(judged(&held, &x, &[admit.clone(), history, removal])),
            ForeignRefusal::Invalid
        );
    }
}

/// Only history that takes effect rides a removal. A fact its author never
/// had the right to make (the Viewer "removes" the Admin) is refused; so are
/// a name and a Leave the Viewer signed after its removal, here listing the
/// removal among their dependencies (the review's tests cover a name that
/// leaves it out). The cost, accepted: the Viewer's name stated before its
/// removal, honest but no longer in effect once the Viewer is removed,
/// refuses the removal that carries it too.
#[test]
fn only_history_that_takes_effect_rides_a_removal() {
    let x = Fx::pinned();
    let (held, a, e, v) = copy(&x);
    let over = |history: &SignedFact| {
        x.fact(
            1,
            Generation::Initial,
            &[history.id().unwrap()],
            remove(3, Generation::Granted(e), e),
        )
    };
    // Never had the right.
    let fabricated = x.fact(
        5,
        Generation::Granted(v),
        &[v],
        remove(2, Generation::Granted(a), a),
    );
    let removal = over(&fabricated);
    assert_eq!(
        refused(judged(&held, &x, &[fabricated, removal])),
        ForeignRefusal::NotPermitted
    );
    // Removed before it: the Viewer's removal is held by member 3 too.
    let viewer_removed = x.fact(
        1,
        Generation::Initial,
        &[v],
        remove(5, Generation::Granted(v), v),
    );
    let r = viewer_removed.id().unwrap();
    let after = x.add(&held, &viewer_removed).unwrap();
    let ghost_name = x.fact(5, Generation::Granted(v), &[r], named("Ghost"));
    let ghost_leave = x.fact(
        5,
        Generation::Granted(v),
        &[r],
        Action::Leave {
            expected: Expected {
                generation: Generation::Granted(v),
                predecessor: Some(r),
            },
        },
    );
    for ghost in [ghost_name, ghost_leave] {
        let removal = over(&ghost);
        assert_eq!(
            refused(judged(&after, &x, &[ghost, removal])),
            ForeignRefusal::NotPermitted
        );
    }
    // Stated before the removal, which member 3 never heard of either: no
    // longer in effect, so refused (the accepted cost).
    let stated = x.fact(5, Generation::Granted(v), &[v], named("Five"));
    let later_removed = x.fact(
        1,
        Generation::Initial,
        &[stated.id().unwrap()],
        remove(5, Generation::Granted(v), v),
    );
    let removal = over(&later_removed);
    assert_eq!(
        refused(judged(&held, &x, &[stated, later_removed, removal])),
        ForeignRefusal::NotPermitted
    );
}

/// The name limit still applies to what history brings in: a newcomer's
/// ninth statement refuses the removal that depends on it.
#[test]
fn history_past_a_members_name_limit_refuses_the_terminal() {
    let x = Fx::pinned();
    let (held, _, e, v) = copy(&x);
    let admit = x.fact(1, Generation::Initial, &[v], grant(4, Role::Editor));
    let g = admit.id().unwrap();
    let mut facts = vec![admit];
    let mut last = g;
    for i in 0..=history::NAMES_PER_MEMBER {
        let name = x.fact(
            4,
            Generation::Granted(g),
            &[last],
            named(&format!("Four {i}")),
        );
        last = name.id().unwrap();
        facts.push(name);
    }
    facts.push(x.fact(
        1,
        Generation::Initial,
        &[last],
        remove(3, Generation::Granted(e), e),
    ));
    assert_eq!(
        refused(judged(&held, &x, &facts)),
        ForeignRefusal::HistoryFull
    );
}
