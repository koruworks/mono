// SPDX-License-Identifier: MPL-2.0

//! Review of "a removal or a Leave carries its history" (2026-11-16). Each
//! test asserts what the amendment claims; a failing test is a finding.
//! Facts are fabricated the way Q49's late-fabrication adversary would: signed
//! now, with a key the author legitimately held, at an old causal position
//! that leaves out whatever ended the author's authority.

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

fn leave(generation: Generation, predecessor: FactId) -> Action {
    Action::Leave {
        expected: Expected {
            generation,
            predecessor: Some(predecessor),
        },
    }
}

/// The Owner (1) admits an Admin (2), who admits an Editor (3), and the
/// Owner admits a Viewer (5): member 3's copy, the receiver throughout.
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

fn membership_facts(unit: &Governance) -> usize {
    unit.facts()
        .unwrap()
        .values()
        .filter(|fact| !fact.body.action.is_member_profile())
        .count()
}

/// `count` invitations signed by the Admin (2) at its own generation, each
/// over the one before, starting from the Editor's admission: a position
/// before anything the Owner did to the Admin.
fn invitations_by_the_admin(x: &Fx, a: FactId, e: FactId, count: usize) -> Vec<SignedFact> {
    let mut out: Vec<SignedFact> = Vec::new();
    let mut last = e;
    for i in 0..count {
        let issue = x.fact(
            2,
            Generation::Granted(a),
            &[last],
            Action::Issue(policy(10_000 + i as u128)),
        );
        last = issue.id().unwrap();
        out.push(issue);
    }
    out
}

/// Finding (Q46's freeze, reopened): the Owner removed the Admin, and every
/// device holds that removal. The removed Admin signs, now, invitations at a
/// position before its removal; a colluding Viewer leaves over them. Each is
/// valid at its basis and refused only at projection (outside the removal
/// line), so `valid_history` takes it. The record of every device that
/// accepts the Leave is filled to the reserve, and the Owner can no longer
/// admit anyone. Before the amendment the removed Admin could not add a
/// single fact to anyone's record.
#[test]
fn review_a_removed_admins_late_facts_cannot_ride_a_colluding_leave() {
    let x = Fx::pinned();
    let (held, a, e, v) = copy(&x);
    let admin_removed = x.fact(
        1,
        Generation::Initial,
        &[v],
        remove(2, Generation::Granted(a), a),
    );
    let r = admin_removed.id().unwrap();
    let held = x.add(&held, &admin_removed).unwrap();
    let before = membership_facts(&held);
    let fill = history::RESERVE_LIMIT - before - 1;
    let mut facts = invitations_by_the_admin(&x, a, e, fill);
    let last = facts.last().unwrap().id().unwrap();
    let leaving = x.fact(
        5,
        Generation::Granted(v),
        &[last, r],
        leave(Generation::Granted(v), v),
    );
    let loss = leaving.id().unwrap();
    facts.push(leaving);
    let started = std::time::Instant::now();
    let judged = held.foreign_terminal_candidate(
        &x.g,
        &[reference(1)],
        &facts,
        &pinned(5),
        Generation::Granted(v),
        loss,
        &Evidence,
    );
    let took = started.elapsed();
    if let Ok(Some(candidate)) = &judged {
        let projection = candidate.unit.project(&Evidence).unwrap();
        let first = facts[0].id().unwrap();
        eprintln!(
            "accepted in {took:?}: {} membership facts now (reserve starts past {}); a removed Admin's late invitation is {:?}",
            membership_facts(&candidate.unit),
            history::RESERVE_LIMIT,
            projection.outcomes.get(&first)
        );
        // The Owner's next admission, which the same record took before.
        let admit = |unit: &Governance, over: FactId| {
            x.add(
                unit,
                &x.fact(1, Generation::Initial, &[over], grant(6, Role::Editor)),
            )
        };
        assert!(
            admit(&held, r).is_ok(),
            "control: the Owner could admit before"
        );
        eprintln!(
            "the Owner's next admission after the Leave: {:?}",
            admit(&candidate.unit, loss).err()
        );
    }
    assert!(
        judged.is_err(),
        "REVIEW: a removed Admin's {fill} late facts rode a Viewer's Leave into the record"
    );
}

/// Finding, the same with no accomplice: an Admin the Owner demoted (still a
/// member) leaves, and its own earlier facts in the Leave's closure are
/// history too, never judged against its current role.
#[test]
fn review_a_demoted_admins_own_leave_cannot_carry_its_late_facts() {
    let x = Fx::pinned();
    let (held, a, e, v) = copy(&x);
    let demoted = x.fact(
        1,
        Generation::Initial,
        &[v],
        Action::SetRole {
            target: actor(2).profile,
            expected: Expected {
                generation: Generation::Granted(a),
                predecessor: Some(a),
            },
            role: Role::Editor,
        },
    );
    let d = demoted.id().unwrap();
    let held = x.add(&held, &demoted).unwrap();
    let mut facts = invitations_by_the_admin(&x, a, e, 40);
    let last = facts.last().unwrap().id().unwrap();
    let leaving = x.fact(
        2,
        Generation::Granted(a),
        &[last, d],
        leave(Generation::Granted(a), d),
    );
    let loss = leaving.id().unwrap();
    facts.push(leaving);
    let judged = held.foreign_terminal_candidate(
        &x.g,
        &[reference(1)],
        &facts,
        &pinned(2),
        Generation::Granted(a),
        loss,
        &Evidence,
    );
    if let Ok(Some(candidate)) = &judged {
        eprintln!(
            "accepted: {} membership facts, was {}",
            membership_facts(&candidate.unit),
            membership_facts(&held)
        );
    } else {
        eprintln!("judged: {:?}", judged.as_ref().err());
    }
    assert!(
        judged.is_err(),
        "REVIEW: a demoted Admin's late facts rode its own Leave"
    );
}

/// Finding: the amendment says a name signed after its author's removal
/// never rides. That holds only when the name lists the removal among its
/// dependencies, as the author's test writes it. A removed Viewer that
/// leaves its removal out of the name's dependencies renames itself on every
/// device that accepts a colluding member's Leave.
#[test]
fn review_a_name_a_removed_member_signs_later_never_rides() {
    let x = Fx::pinned();
    let (held, a, _e, v) = copy(&x);
    let viewer_removed = x.fact(
        1,
        Generation::Initial,
        &[v],
        remove(5, Generation::Granted(v), v),
    );
    let r = viewer_removed.id().unwrap();
    let held = x.add(&held, &viewer_removed).unwrap();
    // Signed now, after the removal, at a position that leaves it out.
    let ghost = x.fact(5, Generation::Granted(v), &[v], named("The Owner"));
    let leaving = x.fact(
        2,
        Generation::Granted(a),
        &[ghost.id().unwrap(), r],
        leave(Generation::Granted(a), a),
    );
    let loss = leaving.id().unwrap();
    let judged = held.foreign_terminal_candidate(
        &x.g,
        &[reference(1)],
        &[ghost, leaving],
        &pinned(2),
        Generation::Granted(a),
        loss,
        &Evidence,
    );
    if let Ok(Some(candidate)) = &judged {
        let projection = candidate.unit.project(&Evidence).unwrap();
        eprintln!(
            "accepted: the removed Viewer is now named {:?}",
            projection
                .profiles
                .get(&actor(5).profile)
                .map(|p| p.name.clone())
        );
    }
    assert!(
        judged.is_err(),
        "REVIEW: a removed member's later name rode a Leave"
    );
}

/// Probe: a name statement signed at the Owner's generation (Initial) by a
/// member who is not the Owner. `valid_history` checks a Granted generation
/// only; for a name it checks no outcome either.
#[test]
fn review_a_name_at_the_owners_generation_by_another_member_never_rides() {
    let x = Fx::pinned();
    let (held, a, _e, v) = copy(&x);
    let initial_name = x.fact(5, Generation::Initial, &[v], named("Initial"));
    let leaving = x.fact(
        2,
        Generation::Granted(a),
        &[initial_name.id().unwrap()],
        leave(Generation::Granted(a), a),
    );
    let loss = leaving.id().unwrap();
    let judged = held.foreign_terminal_candidate(
        &x.g,
        &[reference(1)],
        &[initial_name, leaving],
        &pinned(2),
        Generation::Granted(a),
        loss,
        &Evidence,
    );
    eprintln!(
        "judged: {:?}",
        judged.as_ref().map(|c| c.as_ref().map(|c| c.added.len()))
    );
    assert!(
        judged.is_err(),
        "REVIEW: a non-Owner's name at the Owner's generation rode a Leave"
    );
}

/// What held: a removed Admin's late fact that would TAKE EFFECT does not.
/// The Admin, removed by the Owner, signs at an old position a removal of
/// the Viewer; riding a Leave, the model keeps it outside the removal line,
/// so the Viewer stays a member on the receiver whatever the fact's id.
#[test]
fn review_a_removed_admins_late_removal_takes_no_effect() {
    let x = Fx::pinned();
    let (held, a, e, v) = copy(&x);
    let admin_removed = x.fact(
        1,
        Generation::Initial,
        &[v],
        remove(2, Generation::Granted(a), a),
    );
    let r = admin_removed.id().unwrap();
    let held = x.add(&held, &admin_removed).unwrap();
    // Try several spellings, so some fact id sorts before the Owner's removal.
    let mut accepted = 0;
    for nonce in 0..8u8 {
        // Vary the fact id through an unrelated invitation it depends on.
        let spacer = x.fact(
            2,
            Generation::Granted(a),
            &[e],
            Action::Issue(policy(20_000 + u128::from(nonce))),
        );
        let fabricated = x.fact(
            2,
            Generation::Granted(a),
            &[v, spacer.id().unwrap()],
            Action::Remove {
                target: actor(5).profile,
                expected: Expected {
                    generation: Generation::Granted(v),
                    predecessor: Some(v),
                },
            },
        );
        let leaving = x.fact(
            3,
            Generation::Granted(e),
            &[fabricated.id().unwrap(), spacer.id().unwrap(), r],
            leave(Generation::Granted(e), e),
        );
        let loss = leaving.id().unwrap();
        // The receiver here is the Owner's view of member 3 leaving: member
        // 3's own copy cannot receive its own Leave, so judge on a copy held
        // as the Viewer's device would hold it (same facts).
        let judged = held.foreign_terminal_candidate(
            &x.g,
            &[reference(1)],
            &[fabricated.clone(), spacer, leaving],
            &pinned(3),
            Generation::Granted(e),
            loss,
            &Evidence,
        );
        if let Ok(Some(candidate)) = judged {
            accepted += 1;
            let projection = candidate.unit.project(&Evidence).unwrap();
            assert_eq!(
                projection.active_role(actor(5).profile),
                Some(Role::Viewer),
                "a removed Admin's late removal took effect"
            );
            assert!(matches!(
                projection.outcomes.get(&fabricated.id().unwrap()),
                Some(Outcome::RejectedAtProjection(_))
            ));
        }
    }
    eprintln!("{accepted} of 8 Leaves carrying a late removal were accepted, none took effect");
    // Since every history fact must take effect, a late removal kept outside
    // the removal line refuses the Leave that carries it: none is accepted,
    // which holds the property above more strongly than taking it inert.
    assert_eq!(accepted, 0, "a Leave carrying a late removal was accepted");
}
