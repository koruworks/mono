// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::governance::fixtures::{fact, genesis, grant, member, profile, reference};
use crate::governance::history::MAX_FACTS;
use crate::governance::{Expected, Generation, Role};

type Facts = BTreeMap<FactId, SignedFact>;
type References = BTreeMap<BindingEvidenceId, BindingReference>;

fn by_id(facts: &[SignedFact]) -> Facts {
    facts
        .iter()
        .map(|fact| (fact.id().unwrap(), fact.clone()))
        .collect()
}

fn references(members: &[u128]) -> References {
    members
        .iter()
        .map(|n| (reference(*n).id().unwrap(), reference(*n)))
        .collect()
}

/// The Owner admits member 2 as an Editor, who states a name; the Owner then
/// removes them.
fn history() -> (SignedGenesis, Facts, References) {
    let g = genesis(10);
    let admit = fact(&g, 1, Generation::Initial, &[], grant(2, Role::Editor));
    let admitted = admit.id().unwrap();
    let name = fact(
        &g,
        2,
        Generation::Granted(admitted),
        &[admitted],
        member("Ana"),
    );
    let remove = fact(
        &g,
        1,
        Generation::Initial,
        &[admitted],
        Action::Remove {
            target: profile(2),
            expected: Expected {
                generation: Generation::Granted(admitted),
                predecessor: Some(admitted),
            },
        },
    );
    (g, by_id(&[admit, name, remove]), references(&[1, 2]))
}

#[test]
fn a_signed_history_verifies_from_its_values_alone() {
    let (g, facts, references) = history();
    assert_eq!(verify_set(&g, &facts, &references), Ok(()));
    // And so does the genesis with only its Owner's reference.
    assert_eq!(
        verify_set(&g, &Facts::new(), &self::references(&[1])),
        Ok(())
    );
}

#[test]
fn formats_one_and_two_cannot_verify_themselves() {
    let (mut g, _, references) = history();
    g.body.invitations = None;
    assert_eq!(
        verify_set(&g, &Facts::new(), &references),
        Err(SetError::Governance(GovernanceError::Pin(
            PinError::Unpinned
        )))
    );
}

#[test]
fn a_genesis_outside_its_contract_refuses_before_anything_else() {
    let (g, facts, references) = history();
    let mut short = g.clone();
    short.signature.pop();
    assert_eq!(
        verify_set(&short, &facts, &references),
        Err(SetError::Governance(GovernanceError::Refused))
    );
    let mut same = g;
    same.body.manifest = same.body.governance;
    assert_eq!(
        verify_set(&same, &Facts::new(), &references),
        Err(SetError::Governance(GovernanceError::Refused))
    );
}

#[test]
fn a_fact_under_another_id_or_of_another_governance_refuses() {
    let (g, mut facts, references) = history();
    let (id, moved) = facts.pop_first().unwrap();
    let mut wrong = facts.clone();
    wrong.insert(FactId([0xee; 32]), moved.clone());
    assert_eq!(
        verify_set(&g, &wrong, &references),
        Err(SetError::Governance(GovernanceError::Refused))
    );
    // The same fact shape, signed for another workspace's governance.
    let other = genesis(20);
    let foreign = fact(&other, 1, Generation::Initial, &[], grant(2, Role::Editor));
    facts.insert(id, moved);
    facts.insert(foreign.id().unwrap(), foreign);
    assert_eq!(
        verify_set(&g, &facts, &references),
        Err(SetError::Governance(GovernanceError::Refused))
    );
}

#[test]
fn a_reference_under_another_id_refuses() {
    let (g, facts, mut references) = history();
    let (_, moved) = references.pop_last().unwrap();
    references.insert(BindingEvidenceId([0xee; 32]), moved);
    assert_eq!(
        verify_set(&g, &facts, &references),
        Err(SetError::Governance(GovernanceError::Refused))
    );
}

#[test]
fn a_forged_signature_refuses() {
    let (g, mut facts, references) = history();
    let fact = facts.values_mut().next().unwrap();
    fact.signature[0] ^= 1;
    assert_eq!(
        verify_set(&g, &facts, &references),
        Err(SetError::Governance(GovernanceError::Pin(
            PinError::Signature
        )))
    );
}

#[test]
fn a_fact_whose_dependency_is_missing_refuses() {
    let (g, mut facts, references) = history();
    // Drop the Grant the other two depend on.
    let grant = facts
        .iter()
        .find(|(_, fact)| matches!(fact.body.action, Action::Grant { .. }))
        .map(|(id, _)| *id)
        .unwrap();
    facts.remove(&grant);
    assert!(verify_set(&g, &facts, &references).is_err());
}

#[test]
fn a_grant_without_a_pin_refuses() {
    let g = genesis(10);
    let mut unpinned = fact(&g, 1, Generation::Initial, &[], grant(2, Role::Editor));
    let Action::Grant { pin, .. } = &mut unpinned.body.action else {
        unreachable!()
    };
    *pin = None;
    assert_eq!(
        check_fact(
            g.body.basis.workspace,
            g.body.governance,
            g.id().unwrap(),
            true,
            &unpinned
        ),
        Err(GovernanceError::Pin(PinError::PinRequired))
    );
}

#[test]
fn a_format_three_action_is_refused_outside_format_three() {
    let g = genesis(10);
    let name = fact(&g, 1, Generation::Initial, &[], member("Ada"));
    let check = |invitations| {
        check_fact(
            g.body.basis.workspace,
            g.body.governance,
            g.id().unwrap(),
            invitations,
            &name,
        )
    };
    assert_eq!(check(true), Ok(()));
    assert_eq!(check(false), Err(GovernanceError::Refused));
}

#[test]
fn a_set_past_its_bounds_refuses_before_any_signature() {
    let g = genesis(10);
    // Unsigned junk: were a signature checked first, this would refuse as a
    // signature, not as size.
    let junk: Vec<SignedFact> = (0..=MAX_FACTS)
        .map(|n| {
            let mut fact = fact(
                &g,
                1,
                Generation::Initial,
                &[],
                Action::SetAppearance(crate::governance::fixtures::appearance(&format!("N{n}"))),
            );
            fact.signature = vec![0; 64];
            fact
        })
        .collect();
    assert_eq!(
        verify_set(&g, &by_id(&junk), &references(&[1])),
        Err(SetError::TooLarge)
    );
    // One fact naming more dependencies than a fact may.
    let many: Vec<FactId> = (0..=MAX_DEPENDENCIES as u8)
        .map(|n| FactId([n; 32]))
        .collect();
    let wide = fact(&g, 1, Generation::Initial, &many, member("Ada"));
    assert_eq!(
        verify_set(&g, &by_id(&[wide]), &references(&[1])),
        Err(SetError::TooLarge)
    );
}
