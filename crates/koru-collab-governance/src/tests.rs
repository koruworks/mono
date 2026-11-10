// SPDX-License-Identifier: MPL-2.0

use super::*;

const A: Profile = Profile(1);
const B: Profile = Profile(2);
const C: Profile = Profile(3);

#[test]
fn appearance_matches_independent_oracle_across_role_removal_and_regrant() {
    let model = model([Role::Owner, Role::Owner, Role::Editor]);
    // New P02a action evidence, separate from the original finite P01 bounds.
    for issuer in [A, B, C] {
        for ids in [[10, 20, 30], [30, 10, 20], [20, 30, 10]] {
            let appearance = fact(ids[0], issuer, issuer, Action::SetAppearance);
            let remove = fact(ids[1], A, B, Action::Remove);
            let mut regrant = after(
                fact(ids[2], A, B, Action::Grant(Role::Owner)),
                &[ids[1]],
                Some(ids[1]),
            );
            regrant.expected.as_mut().unwrap().generation = Generation::Initial;
            for schedule in permutations(&[appearance.clone(), remove.clone(), regrant.clone()]) {
                verify(&model, &schedule);
            }
        }
    }
}

fn model(roles: [Role; 3]) -> Model {
    Model::new([A, B, C].into_iter().zip(roles)).unwrap()
}

fn fact(id: u64, issuer: Profile, target: Profile, action: Action) -> Fact {
    Fact {
        id: FactId(id),
        issuer,
        issuer_generation: Generation::Initial,
        target,
        expected: Some(Expected {
            generation: Generation::Initial,
            predecessor: None,
        }),
        action,
        dependencies: BTreeSet::new(),
    }
}

fn after(mut fact: Fact, dependencies: &[u64], predecessor: Option<u64>) -> Fact {
    fact.dependencies = dependencies.iter().map(|id| FactId(*id)).collect();
    fact.expected.as_mut().unwrap().predecessor = predecessor.map(FactId);
    fact
}

fn permutations<T: Clone>(values: &[T]) -> Vec<Vec<T>> {
    if values.is_empty() {
        return vec![Vec::new()];
    }
    let mut result = Vec::new();
    for i in 0..values.len() {
        let mut tail = values.to_vec();
        let first = tail.remove(i);
        for mut rest in permutations(&tail) {
            rest.insert(0, first.clone());
            result.push(rest);
        }
    }
    result
}

// Independent specification interpreter for COMPLETE small DAGs only. It
// enumerates every causal linearization, selecting the lexicographically least
// (reduction priority, ID) sequence. It does not call collect/check/apply/replay
// or Model::project, and computes causal authority recursively on strict subsets.
fn oracle(initial: &Members, facts: &[Fact]) -> (Members, BTreeSet<FactId>) {
    let mut metadata = BTreeMap::new();
    for fact in facts {
        let ancestors = ancestor_facts(facts, fact);
        let (basis, _) = oracle(initial, &ancestors);
        let reducing = matches!(fact.action, Action::Remove | Action::Leave)
            || matches!(fact.action, Action::SetRole(role) if basis.get(&fact.target)
                .and_then(|member| member.role).is_some_and(|before| before > role));
        metadata.insert(fact.id, (allowed(&basis, fact), reducing));
    }
    let order = permutations(facts)
        .into_iter()
        .filter(|order| {
            let mut seen = BTreeSet::new();
            order.iter().all(|fact| {
                let ready = fact.dependencies.is_subset(&seen);
                seen.insert(fact.id);
                ready
            })
        })
        .min_by_key(|order| {
            order
                .iter()
                .map(|fact| (!metadata[&fact.id].1, fact.id))
                .collect::<Vec<_>>()
        })
        .unwrap();
    let mut members = initial.clone();
    let mut applied = BTreeSet::new();
    for fact in order {
        // Invitation policy is authorized at its causal basis only.
        if metadata[&fact.id].0 && (policy(&fact) || allowed(&members, &fact)) {
            specification_transition(&mut members, &fact);
            applied.insert(fact.id);
        }
    }
    (members, applied)
}

fn ancestor_facts(facts: &[Fact], fact: &Fact) -> Vec<Fact> {
    let mut selected = fact.dependencies.clone();
    loop {
        let before = selected.len();
        for ancestor in facts
            .iter()
            .filter(|candidate| selected.contains(&candidate.id))
            .cloned()
            .collect::<Vec<_>>()
        {
            selected.extend(ancestor.dependencies);
        }
        if before == selected.len() {
            break;
        }
    }
    facts
        .iter()
        .filter(|candidate| selected.contains(&candidate.id))
        .cloned()
        .collect()
}

// Deliberately boolean and declarative: no production refusal/check helpers.
fn allowed(members: &Members, fact: &Fact) -> bool {
    let issuer = members.get(&fact.issuer);
    let target = members.get(&fact.target);
    let valid_issuer = issuer.is_some_and(|issuer| {
        issuer.generation == fact.issuer_generation
            && issuer.role.is_some()
            && if fact.action == Action::Leave {
                fact.issuer == fact.target
            } else {
                issuer.role == Some(Role::Owner)
            }
    });
    if fact.action == Action::SetAppearance || policy(fact) {
        return valid_issuer;
    }
    let expected = target.map(|target| Expected {
        generation: target.generation,
        predecessor: target.predecessor,
    });
    let old = target.and_then(|target| target.role);
    let valid_action = match fact.action {
        Action::Grant(_) => old.is_none(),
        _ => old.is_some(),
    };
    let new = match fact.action {
        Action::Grant(role) | Action::SetRole(role) => Some(role),
        _ => None,
    };
    let retains_owner = old != Some(Role::Owner)
        || new == Some(Role::Owner)
        || members
            .iter()
            .any(|(profile, member)| *profile != fact.target && member.role == Some(Role::Owner));
    valid_issuer && fact.expected == expected && valid_action && retains_owner
}

fn policy(fact: &Fact) -> bool {
    matches!(fact.action, Action::Issue(..) | Action::Cancel(_))
}

fn specification_transition(members: &mut Members, fact: &Fact) {
    match fact.action {
        Action::SetAppearance | Action::Issue(..) | Action::Cancel(_) => {}
        Action::Grant(role) => {
            members.insert(
                fact.target,
                Membership {
                    role: Some(role),
                    predecessor: Some(fact.id),
                    generation: Generation::Granted(fact.id),
                },
            );
        }
        Action::SetRole(role) => {
            let target = members.get_mut(&fact.target).unwrap();
            target.role = Some(role);
            target.predecessor = Some(fact.id);
        }
        Action::Remove | Action::Leave => {
            let target = members.get_mut(&fact.target).unwrap();
            target.role = None;
            target.predecessor = Some(fact.id);
        }
    }
}

fn verify(model: &Model, facts: &[Fact]) -> Projection {
    let projection = model.project(facts).unwrap();
    let (expected_members, expected_applied) = oracle(model.initial(), facts);
    assert_eq!(projection.members, expected_members, "facts: {facts:?}");
    assert_eq!(
        projection
            .outcomes
            .iter()
            .filter_map(|(id, outcome)| (*outcome == Outcome::Applied).then_some(*id))
            .collect::<BTreeSet<_>>(),
        expected_applied,
        "facts: {facts:?}"
    );
    // Check every applied prefix, including causal-basis rights independent of
    // the reducer's classification and current projected role/generation.
    let mut members = model.initial().clone();
    for id in &projection.order {
        let fact = facts.iter().find(|fact| fact.id == *id).unwrap();
        if projection.outcomes[id] == Outcome::Applied {
            let (basis, _) = oracle(model.initial(), &ancestor_facts(facts, fact));
            assert!(allowed(&basis, fact), "unauthorized basis: {fact:?}");
            assert!(
                policy(fact) || allowed(&members, fact),
                "unauthorized current state: {fact:?}"
            );
            specification_transition(&mut members, fact);
        }
        assert!(
            members
                .values()
                .any(|member| member.role == Some(Role::Owner))
        );
    }
    assert_eq!(members, projection.members);
    for arrival in permutations(facts) {
        assert_eq!(projection, model.project(&arrival).unwrap());
        for end in 1..=arrival.len() {
            verify_partial(model, &arrival[..end]);
        }
    }
    projection
}

fn verify_partial(model: &Model, known: &[Fact]) {
    // Compute the greatest dependency-closed subset by repeatedly eliminating
    // incomplete facts. This is independent of the reducer's graph traversal.
    // Generated inputs are DAGs; explicit cycle vectors are checked separately.
    let mut complete = known.to_vec();
    loop {
        let ids: BTreeSet<_> = complete.iter().map(|fact| fact.id).collect();
        let length = complete.len();
        complete.retain(|fact| fact.dependencies.is_subset(&ids));
        if complete.len() == length {
            break;
        }
    }
    let result = model.project(known).unwrap();
    let (members, applied) = oracle(model.initial(), &complete);
    assert_eq!(result.members, members);
    assert_eq!(
        result
            .outcomes
            .iter()
            .filter_map(|(id, outcome)| (*outcome == Outcome::Applied).then_some(*id))
            .collect::<BTreeSet<_>>(),
        applied
    );
    assert!(
        result
            .members
            .values()
            .any(|member| member.role == Some(Role::Owner))
    );
    for fact in known {
        if !complete.iter().any(|candidate| candidate.id == fact.id) {
            assert!(matches!(
                result.outcomes[&fact.id],
                Outcome::PendingDependencies(_)
            ));
        }
    }
}

#[test]
fn mutual_removals_and_creator_has_no_protection() {
    let model = model([Role::Owner, Role::Owner, Role::Viewer]);
    let a_removes_b = fact(20, A, B, Action::Remove);
    let b_removes_a = fact(10, B, A, Action::Remove);
    let result = verify(&model, &[a_removes_b, b_removes_a]);
    assert_eq!(result.members[&A].role, None);
    assert_eq!(result.members[&B].role, Some(Role::Owner));
    assert_eq!(
        result.outcomes[&FactId(20)],
        Outcome::RejectedAtProjection(Refusal::IssuerInactive)
    );
    // Changing symbolic stable-ID order changes the surviving owner. Neither
    // first-listed Profile nor smallest Profile ID has creator protection.
    let result = verify(
        &model,
        &[
            fact(10, A, B, Action::Remove),
            fact(20, B, A, Action::Remove),
        ],
    );
    assert_eq!(result.members[&A].role, Some(Role::Owner));
    assert_eq!(result.members[&B].role, None);
}

#[test]
fn simultaneous_self_demotions_and_three_owner_cycle_retain_owner() {
    let model = model([Role::Owner; 3]);
    let result = verify(
        &model,
        &[
            fact(1, A, A, Action::SetRole(Role::Editor)),
            fact(2, B, B, Action::SetRole(Role::Viewer)),
            fact(3, C, C, Action::Leave),
        ],
    );
    assert_eq!(result.members[&C].role, Some(Role::Owner));
    assert_eq!(
        result.outcomes[&FactId(3)],
        Outcome::RejectedAtProjection(Refusal::LastOwner)
    );
    verify(
        &model,
        &[
            fact(3, A, B, Action::Remove),
            fact(1, B, C, Action::Remove),
            fact(2, C, A, Action::Remove),
        ],
    );
}

#[test]
fn last_owner_checks_causal_basis_even_when_concurrent_promotion_would_save_it() {
    let model = model([Role::Owner, Role::Editor, Role::Viewer]);
    let result = verify(
        &model,
        &[
            fact(1, A, B, Action::SetRole(Role::Owner)),
            fact(2, A, A, Action::Leave),
        ],
    );
    assert_eq!(
        result.outcomes[&FactId(2)],
        Outcome::RejectedAtBasis(Refusal::LastOwner)
    );
    let result = verify(
        &model,
        &[
            fact(1, A, B, Action::SetRole(Role::Owner)),
            after(fact(2, A, A, Action::Leave), &[1], None),
        ],
    );
    assert_eq!(result.members[&A].role, None);
    assert_eq!(result.members[&B].role, Some(Role::Owner));
}

#[test]
fn promotion_does_not_authorize_unobserved_owner_action() {
    let model = model([Role::Owner, Role::Editor, Role::Viewer]);
    let promote = fact(1, A, B, Action::SetRole(Role::Owner));
    let unobserved = fact(2, B, C, Action::SetRole(Role::Owner));
    let result = verify(&model, &[promote.clone(), unobserved.clone()]);
    assert_eq!(
        result.outcomes[&FactId(2)],
        Outcome::RejectedAtBasis(Refusal::OwnerRequired)
    );
    let result = verify(&model, &[promote, after(unobserved, &[1], None)]);
    assert_eq!(result.members[&C].role, Some(Role::Owner));
}

#[test]
fn causal_owner_authority_does_not_survive_current_demotion() {
    let model = model([Role::Owner, Role::Owner, Role::Editor]);
    let result = verify(
        &model,
        &[
            fact(20, B, C, Action::SetRole(Role::Owner)),
            fact(10, A, B, Action::SetRole(Role::Viewer)),
        ],
    );
    assert_eq!(
        result.outcomes[&FactId(20)],
        Outcome::RejectedAtProjection(Refusal::OwnerRequired)
    );
}

#[test]
fn newly_ready_reduction_precedes_existing_ready_promotion() {
    let model = model([Role::Owner, Role::Owner, Role::Editor]);
    let result = verify(
        &model,
        &[
            fact(30, A, C, Action::SetRole(Role::Owner)),
            fact(10, A, A, Action::SetRole(Role::Editor)),
            after(fact(20, B, C, Action::Remove), &[10], None),
        ],
    );
    assert_eq!(result.order, [FactId(10), FactId(20), FactId(30)]);
    assert_eq!(result.members[&C].role, None);
    // A breadth/layer pass would consume 30 before newly-ready 20. Use B as
    // the promoter to expose target-predecessor failure rather than issuer loss.
    let result = verify(
        &model,
        &[
            fact(30, B, C, Action::SetRole(Role::Owner)),
            fact(10, A, A, Action::SetRole(Role::Editor)),
            after(fact(20, B, C, Action::Remove), &[10], None),
        ],
    );
    assert_eq!(
        result.outcomes[&FactId(30)],
        Outcome::RejectedAtProjection(Refusal::TargetPredecessor)
    );
}

#[test]
fn removal_closes_generation_and_observed_regrant_never_resurrects_old_authority() {
    let model = model([Role::Owner, Role::Owner, Role::Editor]);
    let remove = fact(10, A, B, Action::Remove);
    let regrant = after(fact(20, A, B, Action::Grant(Role::Owner)), &[10], Some(10));
    let stale_action = after(fact(30, B, C, Action::SetRole(Role::Owner)), &[20], None);
    let mut current_action = stale_action.clone();
    current_action.issuer_generation = Generation::Granted(FactId(20));
    let result = verify(&model, &[remove.clone(), regrant.clone(), stale_action]);
    assert_eq!(
        result.members[&B].generation,
        Generation::Granted(FactId(20))
    );
    assert_eq!(
        result.outcomes[&FactId(30)],
        Outcome::RejectedAtBasis(Refusal::IssuerGeneration)
    );
    let result = verify(&model, &[remove.clone(), regrant.clone(), current_action]);
    assert_eq!(result.members[&C].role, Some(Role::Owner));
    let result = verify(
        &model,
        &[
            remove,
            regrant,
            fact(30, B, C, Action::SetRole(Role::Owner)),
        ],
    );
    assert_eq!(
        result.outcomes[&FactId(30)],
        Outcome::RejectedAtProjection(Refusal::IssuerGeneration)
    );
}

#[test]
fn regrant_requires_observed_removal_and_stale_target_cannot_modify_new_generation() {
    let model = model([Role::Owner, Role::Owner, Role::Editor]);
    let remove = fact(10, A, B, Action::Remove);
    let regrant = after(fact(20, A, B, Action::Grant(Role::Owner)), &[10], Some(10));
    let stale = fact(30, A, B, Action::SetRole(Role::Owner));
    let result = verify(&model, &[remove.clone(), regrant.clone(), stale]);
    assert_eq!(
        result.outcomes[&FactId(30)],
        Outcome::RejectedAtProjection(Refusal::TargetGeneration)
    );
    let unobserved = after(fact(20, A, B, Action::Grant(Role::Owner)), &[], Some(10));
    let result = verify(&model, &[remove.clone(), unobserved]);
    assert_eq!(
        result.outcomes[&FactId(20)],
        Outcome::RejectedAtBasis(Refusal::TargetPredecessor)
    );
    let competitor = after(fact(21, A, B, Action::Grant(Role::Editor)), &[10], Some(10));
    let result = verify(&model, &[remove, regrant, competitor]);
    assert_eq!(
        result.outcomes[&FactId(21)],
        Outcome::RejectedAtProjection(Refusal::TargetGeneration)
    );
}

#[test]
fn leave_needs_no_owner_approval_but_cannot_impersonate_another_member() {
    let model = model([Role::Owner, Role::Editor, Role::Viewer]);
    let result = verify(
        &model,
        &[fact(1, B, B, Action::Leave), fact(2, C, A, Action::Leave)],
    );
    assert_eq!(result.members[&B].role, None);
    assert_eq!(
        result.outcomes[&FactId(2)],
        Outcome::RejectedAtBasis(Refusal::LeaveOtherMember)
    );
}

#[test]
fn missing_ancestors_are_pending_then_recomputed_not_rejected() {
    let model = model([Role::Owner, Role::Editor, Role::Viewer]);
    let promote = fact(10, A, B, Action::SetRole(Role::Owner));
    let child = after(fact(20, B, C, Action::SetRole(Role::Owner)), &[10], None);
    let descendant = after(fact(30, C, C, Action::Leave), &[20], Some(20));
    let pending = model.project(&[descendant.clone(), child.clone()]).unwrap();
    assert_eq!(pending.members, *model.initial());
    for outcome in pending.outcomes.values() {
        assert_eq!(*outcome, Outcome::PendingDependencies([FactId(10)].into()));
    }
    verify(&model, &[promote, child, descendant]);
}

#[test]
fn cycles_and_their_descendants_are_malformed_even_with_missing_dependencies() {
    let model = model([Role::Owner; 3]);
    let facts = [
        after(fact(1, A, B, Action::Remove), &[2, 99], None),
        after(fact(2, B, C, Action::Remove), &[1], None),
        after(fact(3, C, A, Action::Remove), &[2], None),
    ];
    for arrival in permutations(&facts) {
        let result = model.project(&arrival).unwrap();
        assert_eq!(result.members, *model.initial());
        assert!(
            result
                .outcomes
                .values()
                .all(|outcome| *outcome == Outcome::MalformedCausalCycle)
        );
    }
    let self_cycle = after(fact(4, A, A, Action::Leave), &[4], None);
    assert_eq!(
        model.project(&[self_cycle]).unwrap().outcomes[&FactId(4)],
        Outcome::MalformedCausalCycle
    );
}

#[test]
fn late_branch_can_revise_applied_outcome_without_arrival_preference() {
    let model = model([Role::Owner; 3]);
    let original = fact(20, A, B, Action::Remove);
    let late = fact(10, B, A, Action::Remove);
    assert_eq!(
        model
            .project(std::slice::from_ref(&original))
            .unwrap()
            .outcomes[&FactId(20)],
        Outcome::Applied
    );
    let result = verify(&model, &[original, late]);
    assert_eq!(
        result.outcomes[&FactId(20)],
        Outcome::RejectedAtProjection(Refusal::IssuerInactive)
    );
    assert_eq!(result.members[&B].role, Some(Role::Owner));
}

#[test]
fn duplicate_delivery_is_idempotent_but_conflicting_identity_is_refused() {
    let model = model([Role::Owner; 3]);
    let first = fact(1, A, B, Action::Remove);
    assert_eq!(
        model.project(std::slice::from_ref(&first)),
        model.project(&[first.clone(), first.clone()])
    );
    let mut conflict = first.clone();
    conflict.target = C;
    assert_eq!(
        model.project(&[first, conflict]),
        Err(InputError::ConflictingFactId(FactId(1)))
    );
    assert!(matches!(
        Model::new([(A, Role::Editor)]),
        Err(InputError::NoInitialOwner)
    ));
    assert!(matches!(
        Model::new([(A, Role::Owner), (A, Role::Editor)]),
        Err(InputError::DuplicateInitialProfile(A))
    ));
}

#[test]
fn finite_three_owner_dags_match_independent_specification() {
    let model = model([Role::Owner; 3]);
    let mut actions = Vec::new();
    for issuer in [A, B, C] {
        for target in [A, B, C] {
            actions.push((issuer, target, Action::Remove));
        }
        actions.push((issuer, issuer, Action::SetRole(Role::Editor)));
        actions.push((issuer, issuer, Action::Leave));
    }
    let mut cases = 0;
    for a in &actions {
        for b in &actions {
            for c in &actions {
                for graph in 0..8 {
                    // All forward-edge DAGs on three slots, with IDs deliberately not in
                    // topological order. There are 15^3 * 2^3 = 27,000 cases.
                    let mut facts: Vec<_> = [a, b, c]
                        .into_iter()
                        .zip([30, 10, 20])
                        .map(|((issuer, target, action), id)| fact(id, *issuer, *target, *action))
                        .collect();
                    for (bit, (parent, child)) in [(0, 1), (0, 2), (1, 2)].into_iter().enumerate() {
                        if graph & (1 << bit) != 0 {
                            let dependency = facts[parent].id;
                            facts[child].dependencies.insert(dependency);
                        }
                    }
                    // The author names the predecessor actually visible in its basis;
                    // concurrent facts can still make it stale in the final projection.
                    for index in 0..3 {
                        let (basis, _) =
                            oracle(model.initial(), &ancestor_facts(&facts, &facts[index]));
                        facts[index].expected =
                            basis.get(&facts[index].target).map(|member| Expected {
                                generation: member.generation,
                                predecessor: member.predecessor,
                            });
                    }
                    verify(&model, &facts);
                    cases += 1;
                }
            }
        }
    }
    assert_eq!(cases, 27_000);
}

#[test]
fn finite_two_fact_role_and_admission_races_match_independent_specification() {
    let mut cases = 0;
    for owner_mask in 1..8 {
        let model = model(std::array::from_fn(|index| {
            if owner_mask & (1 << index) != 0 {
                Role::Owner
            } else {
                Role::Editor
            }
        }));
        let mut actions = Vec::new();
        for issuer in [A, B, C] {
            for target in [A, B, C] {
                for role in [Role::Viewer, Role::Editor, Role::Owner] {
                    actions.push((issuer, target, Action::SetRole(role)));
                }
                actions.push((issuer, target, Action::Remove));
            }
            actions.push((issuer, issuer, Action::Leave));
            actions.push((issuer, Profile(4), Action::Grant(Role::Owner)));
        }
        for a in &actions {
            for b in &actions {
                for observes in [false, true] {
                    let mut facts: Vec<_> = [a, b]
                        .into_iter()
                        .zip([20, 10])
                        .map(|((issuer, target, action), id)| fact(id, *issuer, *target, *action))
                        .collect();
                    if observes {
                        facts[1].dependencies.insert(FactId(20));
                    }
                    for index in 0..2 {
                        let (basis, _) =
                            oracle(model.initial(), &ancestor_facts(&facts, &facts[index]));
                        facts[index].expected =
                            basis.get(&facts[index].target).map(|member| Expected {
                                generation: member.generation,
                                predecessor: member.predecessor,
                            });
                    }
                    verify(&model, &facts);
                    cases += 1;
                }
            }
        }
    }
    assert_eq!(cases, 7 * 42 * 42 * 2);
}

const I: Invitation = Invitation(7);

// Independent invitation eligibility from the oracle's applied set and final
// members. It does not read Projection::invitations or call redeemable.
fn oracle_redeemable(model: &Model, facts: &[Fact], invitation: Invitation) -> bool {
    let (members, applied) = oracle(model.initial(), facts);
    let applied: Vec<_> = facts
        .iter()
        .filter(|fact| applied.contains(&fact.id))
        .collect();
    let issues: Vec<_> = applied
        .iter()
        .filter(|fact| matches!(fact.action, Action::Issue(id, _) if id == invitation))
        .collect();
    let cancelled = applied
        .iter()
        .any(|fact| fact.action == Action::Cancel(invitation));
    !cancelled
        && issues.len() == 1
        && members.get(&issues[0].issuer).is_some_and(|member| {
            member.generation == issues[0].issuer_generation && member.role == Some(Role::Owner)
        })
}

fn verify_invitation(model: &Model, facts: &[Fact]) -> Projection {
    let projection = verify(model, facts);
    assert_eq!(
        projection.redeemable(I).is_ok(),
        oracle_redeemable(model, facts, I),
        "facts: {facts:?}"
    );
    for arrival in permutations(facts) {
        assert_eq!(
            model.project(&arrival).unwrap().redeemable(I),
            projection.redeemable(I)
        );
    }
    projection
}

#[test]
fn invitation_policy_matches_independent_oracle_across_issuer_loss_and_cancel() {
    let model = model([Role::Owner, Role::Owner, Role::Editor]);
    let others = [
        fact(20, B, A, Action::Remove),
        fact(20, B, A, Action::SetRole(Role::Editor)),
        fact(20, B, B, Action::Cancel(I)),
        fact(20, C, C, Action::Cancel(I)),
        fact(20, A, A, Action::Leave),
    ];
    let mut schedules = 0;
    for other in others {
        for observes in [false, true] {
            for issue_id in [10, 30] {
                let issue = fact(issue_id, A, A, Action::Issue(I, Role::Editor));
                let mut other = other.clone();
                if observes {
                    other.dependencies.insert(FactId(issue_id));
                }
                verify_invitation(&model, &[issue, other]);
                schedules += 1;
            }
        }
    }
    assert_eq!(schedules, 5 * 2 * 2);
}

#[test]
fn invitation_actions_do_not_advance_membership_predecessors() {
    let model = model([Role::Owner, Role::Editor, Role::Viewer]);
    let issue = fact(1, A, A, Action::Issue(I, Role::Editor));
    let cancel = after(fact(2, A, A, Action::Cancel(I)), &[1], None);
    let projection = verify_invitation(&model, &[issue, cancel]);
    assert_eq!(&projection.members, model.initial());
    assert_eq!(projection.redeemable(I), Err(Refusal::InvitationCancelled));
}

#[test]
fn demotion_blocks_redemption_and_same_generation_repromotion_requalifies() {
    let model = model([Role::Owner, Role::Owner, Role::Editor]);
    let issue = fact(1, A, A, Action::Issue(I, Role::Editor));
    let demote = after(fact(2, B, A, Action::SetRole(Role::Editor)), &[1], None);
    let projection = verify_invitation(&model, &[issue.clone(), demote.clone()]);
    assert_eq!(projection.redeemable(I), Err(Refusal::OwnerRequired));
    let promote = after(fact(3, B, A, Action::SetRole(Role::Owner)), &[2], Some(2));
    let projection = verify_invitation(&model, &[issue, demote, promote]);
    assert_eq!(projection.redeemable(I), Ok(FactId(1)));
}

#[test]
fn removal_and_regrant_permanently_invalidate_the_issuer_generation() {
    let model = model([Role::Owner, Role::Owner, Role::Editor]);
    let issue = fact(1, A, A, Action::Issue(I, Role::Editor));
    let remove = after(fact(2, B, A, Action::Remove), &[1], None);
    let projection = verify_invitation(&model, &[issue.clone(), remove.clone()]);
    assert_eq!(projection.redeemable(I), Err(Refusal::IssuerInactive));
    let regrant = after(fact(3, B, A, Action::Grant(Role::Owner)), &[2], Some(2));
    let projection = verify_invitation(&model, &[issue, remove, regrant]);
    assert_eq!(projection.members[&A].role, Some(Role::Owner));
    assert_eq!(projection.redeemable(I), Err(Refusal::IssuerGeneration));
}

#[test]
fn conflicting_definitions_are_ineligible_everywhere_and_duplicates_are_idempotent() {
    let model = model([Role::Owner, Role::Owner, Role::Editor]);
    let first = fact(1, A, A, Action::Issue(I, Role::Editor));
    let second = fact(2, B, B, Action::Issue(I, Role::Editor));
    let projection = verify_invitation(&model, &[first.clone(), second.clone()]);
    assert_eq!(projection.redeemable(I), Err(Refusal::InvitationConflict));
    assert_eq!(projection.invitations[&I].issued.len(), 2, "both retained");
    let duplicate = model
        .project(&[first.clone(), first.clone(), second.clone()])
        .unwrap();
    assert_eq!(duplicate, projection);
    let alone = model.project(&[first.clone(), first]).unwrap();
    assert_eq!(alone.redeemable(I), Ok(FactId(1)));
}

#[test]
fn rejected_policy_facts_never_become_eligible_policy() {
    let model = model([Role::Owner, Role::Editor, Role::Viewer]);
    let editor_issue = fact(1, B, B, Action::Issue(I, Role::Editor));
    let projection = verify_invitation(&model, &[editor_issue.clone()]);
    assert!(matches!(
        projection.outcomes[&FactId(1)],
        Outcome::RejectedAtBasis(Refusal::OwnerRequired)
    ));
    assert_eq!(projection.redeemable(I), Err(Refusal::InvitationUnknown));
    // A refused definition cannot poison, and a refused cancel cannot close.
    let owner_issue = fact(2, A, A, Action::Issue(I, Role::Editor));
    let editor_cancel = fact(3, B, B, Action::Cancel(I));
    let projection = verify_invitation(&model, &[editor_issue, owner_issue, editor_cancel]);
    assert_eq!(projection.redeemable(I), Ok(FactId(2)));
    // Wrong issuer generation is rejected at the basis, not at redemption.
    let mut stale = fact(4, A, A, Action::Issue(Invitation(8), Role::Editor));
    stale.issuer_generation = Generation::Granted(FactId(99));
    let projection = model.project(&[stale]).unwrap();
    assert!(matches!(
        projection.outcomes[&FactId(4)],
        Outcome::RejectedAtBasis(Refusal::IssuerGeneration)
    ));
    assert!(projection.invitations.is_empty());
}

#[test]
fn cancel_is_terminal_even_against_a_concurrent_or_later_issue() {
    let model = model([Role::Owner, Role::Owner, Role::Editor]);
    let issue = fact(1, A, A, Action::Issue(I, Role::Editor));
    let cancel = fact(2, B, B, Action::Cancel(I));
    let reissue = after(fact(3, A, A, Action::Issue(I, Role::Editor)), &[2], None);
    let projection = verify_invitation(&model, &[issue, cancel, reissue]);
    assert_eq!(projection.redeemable(I), Err(Refusal::InvitationCancelled));
    // A pending Issue is not yet eligible policy on any replica.
    let pending = after(
        fact(5, A, A, Action::Issue(Invitation(9), Role::Editor)),
        &[99],
        None,
    );
    let projection = model.project(&[pending]).unwrap();
    assert_eq!(
        projection.redeemable(Invitation(9)),
        Err(Refusal::InvitationUnknown)
    );
}

#[test]
fn offered_role_is_one_rule_and_today_any_role_may_be_offered_by_an_owner() {
    let model = model([Role::Owner, Role::Editor, Role::Viewer]);
    for offered in [Role::Viewer, Role::Editor, Role::Owner] {
        assert!(can_offer_role(Role::Owner, offered));
        assert!(!can_offer_role(Role::Editor, offered));
        let owner = fact(1, A, A, Action::Issue(I, offered));
        assert_eq!(
            model.project(&[owner]).unwrap().redeemable(I),
            Ok(FactId(1))
        );
        let editor = fact(2, B, B, Action::Issue(Invitation(8), offered));
        assert!(matches!(
            model.project(&[editor]).unwrap().outcomes[&FactId(2)],
            Outcome::RejectedAtBasis(Refusal::OwnerRequired)
        ));
    }
}
