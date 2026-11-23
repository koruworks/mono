// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::governance::{Actor, Appearance, Expected, FactBody, MemberProfile};
use crate::{BindingEvidenceId, DocumentId, WorkspaceId};

fn fact(n: u8, binding: u8, generation: Generation, deps: &[FactId], action: Action) -> SignedFact {
    SignedFact {
        body: FactBody {
            workspace: WorkspaceId::from_uuid(uuid::Uuid::from_u128(10)),
            governance: DocumentId::from_uuid(uuid::Uuid::from_u128(12)),
            genesis: FactId([1; 32]),
            actor: Actor {
                profile: ProfileId::from_uuid(uuid::Uuid::from_u128(n.into())),
                device: [n; 16],
                binding: BindingEvidenceId([binding; 32]),
            },
            issuer_generation: generation,
            dependencies: deps.iter().copied().collect(),
            action,
        },
        signature: vec![0; 64],
    }
}
fn look(name: &str) -> Action {
    Action::SetAppearance(Appearance {
        name: name.into(),
        icon: None,
        color: None,
    })
}
fn named(name: &str) -> Action {
    Action::SetMemberProfile(MemberProfile {
        name: name.into(),
        color: None,
        icon: None,
    })
}
fn by_id(facts: &[SignedFact]) -> BTreeMap<FactId, SignedFact> {
    facts
        .iter()
        .map(|fact| (fact.id().unwrap(), fact.clone()))
        .collect()
}

#[test]
fn the_causal_order_is_topological_with_the_smallest_ready_id_first() {
    let root = fact(1, 1, Generation::Initial, &[], look("Root"));
    let r = root.id().unwrap();
    let left = fact(1, 1, Generation::Initial, &[r], look("Left"));
    let right = fact(1, 1, Generation::Initial, &[r], look("Right"));
    let (l, rt) = (left.id().unwrap(), right.id().unwrap());
    let join = fact(1, 1, Generation::Initial, &[l, rt], look("Join"));
    let j = join.id().unwrap();
    let facts = by_id(&[join, right, left, root]);
    let order = causal_order(&facts).unwrap();
    assert_eq!(order, vec![r, l.min(rt), l.max(rt), j]);
    let past = Past::of(&order, &facts);
    assert!(past.contains(j, r) && past.contains(j, l) && past.contains(j, rt));
    assert!(!past.contains(l, rt) && !past.contains(rt, l) && !past.contains(r, j));
    assert!(!past.contains(j, j));
    // A dependency the set lacks has no order.
    let orphan = fact(
        1,
        1,
        Generation::Initial,
        &[FactId([9; 32])],
        look("Orphan"),
    );
    assert_eq!(causal_order(&by_id(&[orphan])), None);
}

#[test]
fn dependencies_name_what_is_required_then_heads_up_to_the_bound() {
    let required = [FactId([0; 32]), FactId([1; 32])];
    let heads: Vec<_> = (2..200u8).map(|n| FactId([n; 32])).collect();
    let chosen = bounded_dependencies(required, heads.clone());
    assert_eq!(chosen.len(), MAX_DEPENDENCIES);
    assert!(required.iter().all(|id| chosen.contains(id)));
    assert!(chosen.contains(&heads[61]) && !chosen.contains(&heads[62]));
    // Required facts are never dropped, even past the bound.
    let many: Vec<_> = (0..70u8).map(|n| FactId([n; 32])).collect();
    assert_eq!(bounded_dependencies(many, heads).len(), 70);
}

#[test]
fn the_reserve_takes_only_owner_removals_leaves_and_names() {
    let owner = ProfileId::from_uuid(uuid::Uuid::from_u128(1));
    let expected = Expected {
        generation: Generation::Initial,
        predecessor: None,
    };
    let remove = |n| {
        fact(
            n,
            n,
            Generation::Initial,
            &[],
            Action::Remove {
                target: ProfileId::from_uuid(uuid::Uuid::from_u128(5)),
                expected,
            },
        )
    };
    assert!(reserve_allows(owner, &remove(1)));
    assert!(!reserve_allows(owner, &remove(2)));
    assert!(reserve_allows(
        owner,
        &fact(3, 3, Generation::Initial, &[], Action::Leave { expected })
    ));
    assert!(reserve_allows(
        owner,
        &fact(3, 3, Generation::Initial, &[], named("Ada"))
    ));
    assert!(!reserve_allows(
        owner,
        &fact(1, 1, Generation::Initial, &[], look("New"))
    ));
    assert_eq!(RESERVE_LIMIT, 176);
    assert_eq!(HistoryFull.to_string(), "membership history is full");
}

#[test]
fn a_members_names_count_per_profile_binding_and_generation() {
    let generation = Generation::Granted(FactId([4; 32]));
    let held: Vec<_> = (0..NAMES_PER_MEMBER)
        .map(|i| fact(2, 2, generation, &[], named(&format!("Ada {i}"))))
        .collect();
    let next = fact(2, 2, generation, &[], named("Ada again"));
    assert!(!names_fit(held.iter(), &[&next]));
    // Another binding, or a new generation, spends nothing of these.
    assert!(names_fit(
        held.iter(),
        &[&fact(2, 3, generation, &[], named("Squat"))]
    ));
    let readmitted = fact(
        2,
        2,
        Generation::Granted(FactId([5; 32])),
        &[],
        named("Ada"),
    );
    assert!(names_fit(held.iter(), &[&readmitted]));
    assert!(names_fit(held[1..].iter(), &[&next]));
    // Membership facts are not names.
    assert!(names_fit(
        held.iter(),
        &[&fact(2, 2, generation, &[], look("x"))]
    ));
}
