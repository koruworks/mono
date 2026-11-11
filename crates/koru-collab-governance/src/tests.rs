// SPDX-License-Identifier: MPL-2.0

use super::*;

const A: Profile = Profile(1);
const B: Profile = Profile(2);
const C: Profile = Profile(3);
const D: Profile = Profile(4);
const I: Invitation = Invitation(7);

/// A is always the Owner; B and C take the given roles.
fn team(b: Role, c: Role) -> Model {
    Model::new([(A, Role::Owner), (B, b), (C, c)]).unwrap()
}

/// A Grant names no prior membership (a first grant); `after` turns it into
/// a regrant naming the tombstone.
fn fact(id: u64, issuer: Profile, target: Profile, action: Action) -> Fact {
    let names_target = matches!(action, Action::SetRole(_) | Action::Remove | Action::Leave);
    Fact {
        id: FactId(id),
        issuer,
        issuer_generation: Generation::Initial,
        target,
        expected: names_target.then_some(Expected {
            generation: Generation::Initial,
            predecessor: None,
        }),
        action,
        dependencies: BTreeSet::new(),
    }
}

fn offer(id: u64, to: Profile) -> Fact {
    fact(id, A, to, Action::OfferOwnership(Generation::Initial))
}
fn accept(id: u64, by: Profile, offer: u64) -> Fact {
    fact(id, by, by, Action::AcceptOwnership(FactId(offer)))
}
fn withdraw(id: u64, by: Profile, offer: u64) -> Fact {
    fact(id, by, by, Action::WithdrawOwnership(FactId(offer)))
}
fn yields(id: u64, by: Profile) -> Fact {
    fact(id, by, by, Action::YieldOwnership)
}

fn on(mut fact: Fact, dependencies: &[u64]) -> Fact {
    fact.dependencies = dependencies.iter().map(|id| FactId(*id)).collect();
    fact
}

fn after(mut fact: Fact, dependencies: &[u64], predecessor: Option<u64>) -> Fact {
    fact.dependencies = dependencies.iter().map(|id| FactId(*id)).collect();
    fact.expected
        .get_or_insert(Expected {
            generation: Generation::Initial,
            predecessor: None,
        })
        .predecessor = predecessor.map(FactId);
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

// ---------------------------------------------------------------------------
// Independent specification, for COMPLETE small DAGs only.
//
// Written from amendment 2 part 1 and the README's statement of the rules,
// not from the reducer. It shares nothing with lib.rs beyond the data types:
// no capability function, no check/permits/classify/replay/collect. It derives
// each fact's causal basis by recursion on a strict subset and picks the
// replay order by enumerating every causal linearization and taking the least
// (reduction priority, ID) sequence.
// ---------------------------------------------------------------------------

/// The open-question defaults this specification is written against. Changing
/// a default in lib.rs must change these too, which the capability test checks.
const FORMER_OWNER_BECOMES: Role = Role::Admin;
const YIELDING_RECIPIENT_BECOMES: Role = Role::Admin;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Cut {
    members: Members,
    applied: BTreeSet<FactId>,
    /// offer -> (offerer, its generation, recipient, its generation)
    offers: BTreeMap<FactId, (Profile, Generation, Profile, Generation)>,
    transfers: u64,
    claimants: BTreeSet<Profile>,
    claims: BTreeSet<FactId>,
}

impl Cut {
    fn owner(&self) -> Profile {
        let owners: Vec<_> = self
            .members
            .iter()
            .filter(|(_, member)| member.role == Some(Role::Owner))
            .map(|(profile, _)| *profile)
            .collect();
        assert_eq!(owners.len(), 1, "exactly one Owner, never zero or two");
        owners[0]
    }
    fn role(&self, profile: Profile) -> Option<Role> {
        self.members.get(&profile).and_then(|member| member.role)
    }
}

/// "The Owner may grant, change and remove Admins, Editors and Viewers. An
/// Admin may grant Editor or Viewer, change a member between Editor and
/// Viewer, remove an Editor or Viewer. Editors and Viewers manage nobody."
fn reach(role: Role) -> &'static [Role] {
    match role {
        Role::Owner => &[Role::Viewer, Role::Editor, Role::Admin],
        Role::Admin => &[Role::Viewer, Role::Editor],
        Role::Editor | Role::Viewer => &[],
    }
}

/// The permission table alone, by the issuer's role and the target's role.
fn may(role: Role, action: Action, held: Option<Role>) -> bool {
    let reach = reach(role);
    match action {
        Action::Grant(given) => held.is_none() && reach.contains(&given),
        Action::SetRole(given) => {
            held.is_some_and(|held| reach.contains(&held)) && reach.contains(&given)
        }
        Action::Remove => held.is_some_and(|held| reach.contains(&held)),
        // "the Owner may offer Viewer, Editor or Admin; an Admin may offer
        // Viewer or Editor; nobody may offer Owner"
        Action::Issue(_, offered) => reach.contains(&offered),
        Action::Cancel(_) => role == Role::Owner || role == Role::Admin,
        // Appearance stays Owner-only; only the Owner offers or withdraws.
        Action::SetAppearance | Action::OfferOwnership(_) | Action::WithdrawOwnership(_) => {
            role == Role::Owner
        }
        // "cannot Leave"; Editors, Viewers and Admins may.
        Action::Leave => role != Role::Owner,
        Action::AcceptOwnership(_) | Action::YieldOwnership => true,
    }
}

/// Whether one cut permits a fact: the issuer's exact generation is active
/// and the table, the target's named state, the offers and the dispute agree.
fn lawful(cut: &Cut, fact: &Fact) -> bool {
    let Some(issuer) = cut.members.get(&fact.issuer) else {
        return false;
    };
    let Some(role) = issuer.role else {
        return false;
    };
    if issuer.generation != fact.issuer_generation {
        return false;
    }
    let held = cut.role(fact.target);
    let names_target = fact.expected
        == cut.members.get(&fact.target).map(|member| Expected {
            generation: member.generation,
            predecessor: member.predecessor,
        });
    let own = fact.target == fact.issuer && fact.expected.is_none();
    let table = may(role, fact.action, held);
    match fact.action {
        // "Leave still applies" in a dispute, except for a claimant.
        Action::Leave => {
            fact.target == fact.issuer
                && names_target
                && table
                && !cut.claimants.contains(&fact.issuer)
        }
        Action::YieldOwnership => own && cut.claimants.contains(&fact.issuer),
        // "no management action applies" while ownership is disputed.
        _ if !cut.claimants.is_empty() => false,
        Action::SetAppearance | Action::Issue(..) | Action::Cancel(_) => table,
        Action::OfferOwnership(generation) => {
            table
                && fact.target != fact.issuer
                && fact.expected.is_none()
                && cut
                    .members
                    .get(&fact.target)
                    .is_some_and(|member| member.role.is_some() && member.generation == generation)
        }
        Action::WithdrawOwnership(offer) => {
            own && table
                && cut.offers.get(&offer).is_some_and(|terms| {
                    terms.0 == fact.issuer && terms.1 == fact.issuer_generation
                })
        }
        Action::AcceptOwnership(offer) => {
            own && cut.offers.get(&offer).is_some_and(
                |&(offerer, offerer_generation, recipient, recipient_generation)| {
                    recipient == fact.issuer
                        && recipient_generation == fact.issuer_generation
                        && cut.owner() == offerer
                        && cut.members[&offerer].generation == offerer_generation
                },
            )
        }
        Action::Grant(_) => names_target && held.is_none() && table,
        Action::SetRole(_) | Action::Remove => {
            names_target && held.is_some() && held != Some(Role::Owner) && table
        }
    }
}

fn transition(cut: &mut Cut, fact: &Fact) {
    match fact.action {
        Action::SetAppearance | Action::Issue(..) | Action::Cancel(_) | Action::YieldOwnership => {}
        Action::Grant(role) => {
            cut.members.insert(
                fact.target,
                Membership {
                    role: Some(role),
                    predecessor: Some(fact.id),
                    generation: Generation::Granted(fact.id),
                },
            );
        }
        Action::SetRole(role) => {
            let target = cut.members.get_mut(&fact.target).unwrap();
            target.role = Some(role);
            target.predecessor = Some(fact.id);
        }
        Action::Remove | Action::Leave => {
            let target = cut.members.get_mut(&fact.target).unwrap();
            target.role = None;
            target.predecessor = Some(fact.id);
        }
        Action::OfferOwnership(generation) => {
            cut.offers.insert(
                fact.id,
                (fact.issuer, fact.issuer_generation, fact.target, generation),
            );
        }
        Action::WithdrawOwnership(offer) => {
            cut.offers.remove(&offer);
        }
        Action::AcceptOwnership(offer) => {
            let (offerer, _, recipient, _) = cut.offers[&offer];
            for (profile, role) in [(recipient, Role::Owner), (offerer, FORMER_OWNER_BECOMES)] {
                let member = cut.members.get_mut(&profile).unwrap();
                member.role = Some(role);
                member.predecessor = Some(fact.id);
            }
            cut.offers.clear();
            cut.transfers += 1;
        }
    }
}

/// What the specification derives about one fact from its causal basis.
struct Seen {
    basis: Cut,
    lawful: bool,
    past: BTreeSet<FactId>,
}

fn spec(initial: &Members, facts: &[Fact]) -> Cut {
    let seen: BTreeMap<FactId, Seen> = facts
        .iter()
        .map(|fact| {
            let ancestors = ancestor_facts(facts, fact);
            let basis = spec(initial, &ancestors);
            (
                fact.id,
                Seen {
                    lawful: lawful(&basis, fact),
                    past: ancestors.iter().map(|ancestor| ancestor.id).collect(),
                    basis,
                },
            )
        })
        .collect();
    let by_id: BTreeMap<FactId, &Fact> = facts.iter().map(|fact| (fact.id, fact)).collect();
    let concurrent = |a: &Fact, b: &Fact| {
        a.id != b.id && !seen[&a.id].past.contains(&b.id) && !seen[&b.id].past.contains(&a.id)
    };
    let held_at = |fact: &Fact| seen[&fact.id].basis.role(fact.target);
    let tenure = |fact: &Fact| (seen[&fact.id].basis.owner(), seen[&fact.id].basis.transfers);
    let is_accept = |fact: &Fact| matches!(fact.action, Action::AcceptOwnership(_));

    // "either claimant may sign a Yield": it withdraws the claims its issuer
    // held in the dispute it observed.
    let withdrawn: BTreeSet<FactId> = facts
        .iter()
        .filter(|y| y.action == Action::YieldOwnership && seen[&y.id].lawful)
        .flat_map(|y| {
            seen[&y.id]
                .basis
                .claims
                .iter()
                .copied()
                .filter(|claim| by_id[claim].issuer == y.issuer)
        })
        .collect();
    let standing = |fact: &Fact| seen[&fact.id].lawful && !withdrawn.contains(&fact.id);
    let yields_acceptance = |y: &Fact| {
        seen[&y.id]
            .basis
            .claims
            .iter()
            .any(|claim| by_id[claim].issuer == y.issuer && is_accept(by_id[claim]))
    };
    let terms = |acceptance: &Fact| {
        let Action::AcceptOwnership(offer) = acceptance.action else {
            unreachable!()
        };
        let offer = by_id[&offer];
        let Action::OfferOwnership(recipient_generation) = offer.action else {
            unreachable!()
        };
        (offer.issuer, offer.issuer_generation, recipient_generation)
    };
    let removes = |e: &Fact, who: Profile, generation: Generation| {
        e.action == Action::Remove
            && e.target == who
            && seen[&e.id]
                .basis
                .members
                .get(&who)
                .is_some_and(|member| member.generation == generation)
    };
    // The offerer's own concurrent removal of the recipient, in the same
    // tenure: neither side can be told from a forgery, so they are rivals.
    let rival = |e: &Fact, acceptance: &Fact| {
        let (offerer, offerer_generation, recipient_generation) = terms(acceptance);
        standing(e)
            && concurrent(e, acceptance)
            && removes(e, acceptance.issuer, recipient_generation)
            && e.issuer == offerer
            && e.issuer_generation == offerer_generation
            && tenure(e) == tenure(acceptance)
    };
    // Any other concurrent removal of the recipient, or its own concurrent
    // Leave, ends the membership the acceptance was issued under.
    let lost = |acceptance: &Fact| {
        let (_, _, recipient_generation) = terms(acceptance);
        facts.iter().any(|e| {
            standing(e)
                && concurrent(e, acceptance)
                && ((removes(e, acceptance.issuer, recipient_generation) && !rival(e, acceptance))
                    || (e.action == Action::Leave
                        && e.issuer == acceptance.issuer
                        && e.issuer_generation == recipient_generation))
        })
    };

    // Ownership moves tenure by tenure. "Two accepted transfers that neither
    // causally follow the other are an ownership conflict."
    let mut owner = initial
        .iter()
        .find(|(_, member)| member.role == Some(Role::Owner))
        .map(|(profile, _)| *profile)
        .unwrap();
    let mut count = 0;
    let mut completed: Vec<&Fact> = Vec::new();
    let mut claimants = BTreeSet::new();
    let mut claims = BTreeSet::new();
    loop {
        let candidates: Vec<&Fact> = facts
            .iter()
            .filter(|a| is_accept(a) && standing(a) && !lost(a) && tenure(a) == (owner, count))
            .collect();
        if candidates.is_empty() {
            break;
        }
        let rivals: Vec<&Fact> = facts
            .iter()
            .filter(|e| candidates.iter().any(|a| rival(e, a)))
            .collect();
        let who: BTreeSet<Profile> = candidates
            .iter()
            .chain(rivals.iter())
            .map(|fact| fact.issuer)
            .collect();
        if who.len() >= 2 {
            claimants = who;
            claims = candidates
                .iter()
                .chain(rivals.iter())
                .map(|fact| fact.id)
                .collect();
            break;
        }
        owner = candidates[0].issuer;
        count += 1;
        completed.extend(candidates);
    }
    // "In that state no management action applies": the claims, and anything
    // issued after one of them, wait. Leave and Yield do not.
    let waits = |fact: &Fact| {
        claims.contains(&fact.id)
            || (!matches!(fact.action, Action::Leave | Action::YieldOwnership)
                && seen[&fact.id].past.iter().any(|past| claims.contains(past)))
    };
    // "The former Owner's later facts issued as Owner apply only inside the
    // closure of the acceptance."
    let acceptances: Vec<&Fact> = completed
        .iter()
        .copied()
        .chain(
            facts
                .iter()
                .filter(|f| claims.contains(&f.id) && is_accept(f)),
        )
        .collect();
    let beyond_transfer_line = |fact: &Fact| {
        acceptances.iter().any(|acceptance| {
            let (offerer, offerer_generation, _) = terms(acceptance);
            fact.issuer == offerer
                && fact.issuer_generation == offerer_generation
                && concurrent(acceptance, fact)
                && !matches!(
                    fact.action,
                    Action::Leave
                        | Action::YieldOwnership
                        | Action::OfferOwnership(_)
                        | Action::AcceptOwnership(_)
                )
                && !claims.contains(&fact.id)
                && !may(FORMER_OWNER_BECOMES, fact.action, held_at(fact))
        })
    };
    // "a fact that member issued under the lost authority applies only if it
    // is in the causal ancestor closure of that ending fact."
    let ended_by = |e: &Fact| -> Option<(Profile, Generation, Option<Role>)> {
        if !standing(e) || beyond_transfer_line(e) || waits(e) {
            return None;
        }
        let generation = seen[&e.id].basis.members.get(&e.target)?.generation;
        match e.action {
            Action::Remove => Some((e.target, generation, None)),
            Action::SetRole(role) if held_at(e).is_some_and(|held| role < held) => {
                Some((e.target, generation, Some(role)))
            }
            _ => None,
        }
    };
    let beyond_removal_line = |fact: &Fact| {
        !matches!(
            fact.action,
            Action::Leave | Action::YieldOwnership | Action::AcceptOwnership(_)
        ) && facts.iter().any(|e| {
            ended_by(e).is_some_and(|(member, generation, keeps)| {
                fact.issuer == member
                    && fact.issuer_generation == generation
                    && concurrent(e, fact)
                    && !keeps.is_some_and(|role| may(role, fact.action, held_at(fact)))
            })
        })
    };
    let reducing = |fact: &Fact| match fact.action {
        Action::Remove | Action::Leave | Action::AcceptOwnership(_) => true,
        Action::SetRole(role) => held_at(fact).is_some_and(|held| role < held),
        Action::YieldOwnership => {
            yields_acceptance(fact)
                && seen[&fact.id]
                    .basis
                    .role(fact.issuer)
                    .is_some_and(|held| YIELDING_RECIPIENT_BECOMES < held)
        }
        _ => false,
    };
    let order = permutations(facts)
        .into_iter()
        .filter(|order| {
            let mut done = BTreeSet::new();
            order.iter().all(|fact| {
                let ready = fact.dependencies.is_subset(&done);
                done.insert(fact.id);
                ready
            })
        })
        .min_by_key(|order| {
            order
                .iter()
                .map(|fact| (!reducing(fact), fact.id))
                .collect::<Vec<_>>()
        })
        .unwrap();
    let mut cut = Cut {
        members: initial.clone(),
        ..Cut::default()
    };
    for fact in order {
        if !seen[&fact.id].lawful
            || withdrawn.contains(&fact.id)
            || (is_accept(&fact) && lost(&fact))
            || beyond_transfer_line(&fact)
            || beyond_removal_line(&fact)
            || waits(&fact)
        {
            continue;
        }
        match fact.action {
            // Invitation policy is authorized at its causal basis only.
            Action::Issue(..) | Action::Cancel(_) => {}
            Action::YieldOwnership => {
                if yields_acceptance(&fact) {
                    if let Some(member) = cut.members.get_mut(&fact.issuer) {
                        if member.generation == fact.issuer_generation
                            && member.role.is_some()
                            && member.role != Some(Role::Owner)
                        {
                            member.role = Some(YIELDING_RECIPIENT_BECOMES);
                            member.predecessor = Some(fact.id);
                        }
                    }
                }
            }
            _ if lawful(&cut, &fact) => transition(&mut cut, &fact),
            _ => continue,
        }
        cut.applied.insert(fact.id);
    }
    cut.claimants = claimants;
    cut.claims = claims;
    cut
}

fn applied(projection: &Projection) -> BTreeSet<FactId> {
    projection
        .outcomes
        .iter()
        .filter_map(|(id, outcome)| (*outcome == Outcome::Applied).then_some(*id))
        .collect()
}

fn matches_spec(projection: &Projection, cut: &Cut, facts: &[Fact]) {
    assert_eq!(projection.members, cut.members, "facts: {facts:?}");
    assert_eq!(applied(projection), cut.applied, "facts: {facts:?}");
    assert_eq!(projection.transfers, cut.transfers, "facts: {facts:?}");
    let offers: BTreeMap<_, _> = projection
        .offers
        .iter()
        .map(|(id, offer)| {
            (
                *id,
                (
                    offer.offerer,
                    offer.offerer_generation,
                    offer.recipient,
                    offer.recipient_generation,
                ),
            )
        })
        .collect();
    assert_eq!(offers, cut.offers, "facts: {facts:?}");
    assert_eq!(
        projection
            .dispute
            .as_ref()
            .map(|dispute| (dispute.claimants.clone(), dispute.claims.clone())),
        (!cut.claimants.is_empty()).then(|| (cut.claimants.clone(), cut.claims.clone())),
        "facts: {facts:?}"
    );
}

/// The safety properties, checked on the reducer's own applied facts.
fn check_properties(model: &Model, facts: &[Fact], projection: &Projection) {
    let find = |id: &FactId| facts.iter().find(|fact| fact.id == *id).unwrap();
    let basis = |fact: &Fact| spec(model.initial(), &ancestor_facts(facts, fact));
    let concurrent = |a: &Fact, b: &Fact| {
        a.id != b.id
            && !ancestor_facts(facts, a).iter().any(|f| f.id == b.id)
            && !ancestor_facts(facts, b).iter().any(|f| f.id == a.id)
    };
    let applied = applied(projection);
    // Every applied fact is permitted at its causal basis and, unless it is
    // basis-only policy or a Yield, at the replayed state; and there is
    // exactly one Owner at every step.
    let mut cut = Cut {
        members: model.initial().clone(),
        ..Cut::default()
    };
    for id in &projection.order {
        let fact = find(id);
        if applied.contains(id) {
            let seen = basis(fact);
            assert!(lawful(&seen, fact), "unauthorized basis: {fact:?}");
            match fact.action {
                Action::Issue(..) | Action::Cancel(_) => {}
                Action::YieldOwnership => {
                    let promotes = seen.claims.iter().any(|claim| {
                        find(claim).issuer == fact.issuer
                            && matches!(find(claim).action, Action::AcceptOwnership(_))
                    });
                    let member = cut.members.get_mut(&fact.issuer).unwrap();
                    if promotes
                        && member.generation == fact.issuer_generation
                        && member.role.is_some()
                        && member.role != Some(Role::Owner)
                    {
                        member.role = Some(YIELDING_RECIPIENT_BECOMES);
                        member.predecessor = Some(fact.id);
                    }
                }
                _ => {
                    assert!(lawful(&cut, fact), "unauthorized current state: {fact:?}");
                    transition(&mut cut, fact);
                }
            }
        }
        cut.owner();
    }
    assert_eq!(cut.members, projection.members);
    assert_eq!(projection.owner(), cut.owner());
    // A dispute names at least two claimants; while it lasts no claim and no
    // management fact issued after a claim applies.
    if let Some(dispute) = &projection.dispute {
        assert!(dispute.claimants.len() >= 2);
        for id in &applied {
            let fact = find(id);
            assert!(!dispute.claims.contains(id));
            if !matches!(fact.action, Action::Leave | Action::YieldOwnership) {
                assert!(
                    ancestor_facts(facts, fact)
                        .iter()
                        .all(|past| !dispute.claims.contains(&past.id)),
                    "management after a disputed claim applied: {fact:?}"
                );
            }
        }
    }
    // The removal line, stated on applied facts only: when an applied fact
    // ends or reduces a member's authority, nothing that member issued
    // concurrently under the lost authority is applied, whatever its order.
    for e in applied.iter().map(find) {
        let seen = basis(e);
        let ended = match e.action {
            Action::Remove => Some((e.target, seen.members[&e.target].generation, None)),
            Action::SetRole(role) if seen.role(e.target).is_some_and(|held| role < held) => {
                Some((e.target, seen.members[&e.target].generation, Some(role)))
            }
            Action::AcceptOwnership(offer) => {
                let (offerer, generation, _, _) = seen.offers[&offer];
                Some((offerer, generation, Some(FORMER_OWNER_BECOMES)))
            }
            _ => None,
        };
        let Some((member, generation, keeps)) = ended else {
            continue;
        };
        for fact in applied.iter().map(find) {
            let exempt = match e.action {
                Action::AcceptOwnership(_) => matches!(
                    fact.action,
                    Action::Leave
                        | Action::YieldOwnership
                        | Action::OfferOwnership(_)
                        | Action::AcceptOwnership(_)
                ),
                _ => matches!(
                    fact.action,
                    Action::Leave | Action::YieldOwnership | Action::AcceptOwnership(_)
                ),
            };
            if fact.issuer == member
                && fact.issuer_generation == generation
                && concurrent(e, fact)
                && !exempt
            {
                assert!(
                    keeps.is_some_and(|role| may(role, fact.action, basis(fact).role(fact.target))),
                    "{fact:?} is outside the line of {e:?} and applied"
                );
            }
        }
    }
}

fn verify(model: &Model, facts: &[Fact]) -> Projection {
    let projection = model.project(facts).unwrap();
    matches_spec(&projection, &spec(model.initial(), facts), facts);
    check_properties(model, facts, &projection);
    for arrival in permutations(facts) {
        assert_eq!(projection, model.project(&arrival).unwrap());
        for end in 1..=arrival.len() {
            verify_partial(model, &arrival[..end]);
        }
    }
    projection
}

/// The specification and the properties for one complete set, without every
/// arrival order: for vectors too large to permute.
fn verify_once(model: &Model, facts: &[Fact]) -> Projection {
    let projection = model.project(facts).unwrap();
    matches_spec(&projection, &spec(model.initial(), facts), facts);
    check_properties(model, facts, &projection);
    let mut reversed = facts.to_vec();
    reversed.reverse();
    assert_eq!(projection, model.project(&reversed).unwrap());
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
    matches_spec(&result, &spec(model.initial(), &complete), &complete);
    result.owner();
    for fact in known {
        if !complete.iter().any(|candidate| candidate.id == fact.id) {
            assert!(matches!(
                result.outcomes[&fact.id],
                Outcome::PendingDependencies(_)
            ));
        }
    }
}

fn outcome(projection: &Projection, id: u64) -> Outcome {
    projection.outcomes[&FactId(id)].clone()
}

// ---------------------------------------------------------------------------
// The rules themselves.
// ---------------------------------------------------------------------------

#[test]
fn capability_functions_are_amendment_two_and_the_defaults_are_pinned() {
    let roles = [Role::Viewer, Role::Editor, Role::Admin, Role::Owner];
    for issuer in roles {
        assert_eq!(
            can_manage_invitations(issuer),
            matches!(issuer, Role::Owner | Role::Admin)
        );
        assert_eq!(can_set_appearance(issuer), issuer == Role::Owner);
        assert_eq!(can_transfer_ownership(issuer), issuer == Role::Owner);
        assert_eq!(can_leave(issuer), issuer != Role::Owner);
        assert_eq!(can_write_content(issuer), issuer != Role::Viewer);
        for other in roles {
            assert_eq!(
                can_offer_role(issuer, other),
                reach(issuer).contains(&other)
            );
            assert_eq!(
                can_manage_member(issuer, other),
                reach(issuer).contains(&other)
            );
        }
        assert!(!can_offer_role(issuer, Role::Owner), "nobody offers Owner");
    }
    assert_eq!(former_owner_role(), FORMER_OWNER_BECOMES);
    assert_eq!(yielded_claimant_role(), YIELDING_RECIPIENT_BECOMES);
    assert!(ownership_recipient_must_be_member());
}

#[test]
fn the_model_refuses_any_initial_state_without_exactly_one_owner() {
    assert_eq!(
        Model::new([(A, Role::Admin), (B, Role::Editor)]).unwrap_err(),
        InputError::NoInitialOwner
    );
    assert_eq!(
        Model::new([(A, Role::Owner), (B, Role::Owner)]).unwrap_err(),
        InputError::SeveralInitialOwners
    );
    assert_eq!(
        Model::new([(A, Role::Owner), (A, Role::Editor)]).unwrap_err(),
        InputError::DuplicateInitialProfile(A)
    );
    assert!(Model::new([(A, Role::Owner)]).is_ok());
}

#[test]
fn nobody_creates_touches_or_replaces_the_owner_except_by_transfer() {
    let model = team(Role::Admin, Role::Editor);
    for (action, refusal) in [
        (Action::Remove, Refusal::OwnerProtected),
        (Action::SetRole(Role::Admin), Refusal::OwnerProtected),
        (Action::SetRole(Role::Owner), Refusal::OwnerProtected),
    ] {
        for issuer in [A, B, C] {
            let result = verify(&model, &[fact(1, issuer, A, action)]);
            assert_eq!(outcome(&result, 1), Outcome::RejectedAtBasis(refusal));
        }
    }
    for (issuer, target) in [(A, B), (A, C), (B, C)] {
        let result = verify(
            &model,
            &[fact(1, issuer, target, Action::SetRole(Role::Owner))],
        );
        assert_eq!(
            outcome(&result, 1),
            Outcome::RejectedAtBasis(Refusal::NotPermitted)
        );
    }
    let result = verify(&model, &[fact(1, A, D, Action::Grant(Role::Owner))]);
    assert_eq!(
        outcome(&result, 1),
        Outcome::RejectedAtBasis(Refusal::NotPermitted)
    );
    let result = verify(&model, &[fact(1, A, A, Action::Leave)]);
    assert_eq!(
        outcome(&result, 1),
        Outcome::RejectedAtBasis(Refusal::OwnerCannotLeave)
    );
}

#[test]
fn the_owner_manages_admins_and_an_admin_manages_only_editors_and_viewers() {
    let model = Model::new([
        (A, Role::Owner),
        (B, Role::Admin),
        (C, Role::Admin),
        (D, Role::Editor),
    ])
    .unwrap();
    // The Owner may promote, demote and remove an Admin.
    for action in [Action::SetRole(Role::Editor), Action::Remove] {
        let result = verify(&model, &[fact(1, A, B, action)]);
        assert_eq!(outcome(&result, 1), Outcome::Applied);
    }
    let result = verify(&model, &[fact(1, A, D, Action::SetRole(Role::Admin))]);
    assert_eq!(result.members[&D].role, Some(Role::Admin));
    // An Admin manages Editors and Viewers...
    for action in [
        Action::SetRole(Role::Viewer),
        Action::Remove,
        Action::SetRole(Role::Editor),
    ] {
        let result = verify(&model, &[fact(1, B, D, action)]);
        assert_eq!(outcome(&result, 1), Outcome::Applied, "{action:?}");
    }
    let result = verify(
        &model,
        &[fact(1, B, Profile(5), Action::Grant(Role::Editor))],
    );
    assert_eq!(outcome(&result, 1), Outcome::Applied);
    // ...but never grants, promotes to, demotes or removes an Admin.
    for (target, action) in [
        (C, Action::Remove),
        (C, Action::SetRole(Role::Editor)),
        (B, Action::SetRole(Role::Editor)),
        (D, Action::SetRole(Role::Admin)),
        (Profile(5), Action::Grant(Role::Admin)),
    ] {
        let result = verify(&model, &[fact(1, B, target, action)]);
        assert_eq!(
            outcome(&result, 1),
            Outcome::RejectedAtBasis(Refusal::NotPermitted),
            "{target:?} {action:?}"
        );
    }
    // Editors and Viewers manage nobody; everyone but the Owner may Leave.
    let result = verify(
        &model,
        &[fact(1, D, Profile(5), Action::Grant(Role::Viewer))],
    );
    assert_eq!(
        outcome(&result, 1),
        Outcome::RejectedAtBasis(Refusal::NotPermitted)
    );
    for member in [B, D] {
        let result = verify(&model, &[fact(1, member, member, Action::Leave)]);
        assert_eq!(outcome(&result, 1), Outcome::Applied);
    }
    // Appearance stays Owner-only.
    let result = verify(&model, &[fact(1, B, B, Action::SetAppearance)]);
    assert_eq!(
        outcome(&result, 1),
        Outcome::RejectedAtBasis(Refusal::NotPermitted)
    );
}

// ---------------------------------------------------------------------------
// The removal line.
// ---------------------------------------------------------------------------

#[test]
fn an_admins_forged_removal_concurrent_with_its_own_removal_never_applies() {
    let model = team(Role::Admin, Role::Editor);
    // The forged fact's ID sorts first and last; every arrival order is
    // checked by verify. The Owner's device had not seen it.
    for (forged, removal) in [(10, 20), (20, 10)] {
        let result = verify(
            &model,
            &[
                fact(removal, A, B, Action::Remove),
                fact(forged, B, C, Action::Remove),
            ],
        );
        assert_eq!(
            outcome(&result, forged),
            Outcome::RejectedAtProjection(Refusal::OutsideRemovalLine)
        );
        assert_eq!(result.members[&C].role, Some(Role::Editor));
        assert_eq!(result.members[&B].role, None);
        // Seen by the Owner's device: inside the line, applied.
        let result = verify(
            &model,
            &[
                fact(forged, B, C, Action::Remove),
                on(
                    after(fact(removal, A, B, Action::Remove), &[], None),
                    &[forged],
                ),
            ],
        );
        assert_eq!(outcome(&result, forged), Outcome::Applied);
        assert_eq!(result.members[&C].role, None);
    }
    // The line also covers the Admin's invitations, appearance-free policy
    // and grants; its own Leave is unaffected.
    for (action, target) in [
        (Action::Issue(I, Role::Editor), B),
        (Action::Cancel(I), B),
        (Action::Grant(Role::Viewer), D),
        (Action::SetRole(Role::Viewer), C),
    ] {
        let result = verify(
            &model,
            &[fact(10, B, target, action), fact(20, A, B, Action::Remove)],
        );
        assert_eq!(
            outcome(&result, 10),
            Outcome::RejectedAtProjection(Refusal::OutsideRemovalLine),
            "{action:?}"
        );
    }
    let result = verify(
        &model,
        &[
            fact(10, B, B, Action::Leave),
            fact(20, A, B, Action::Remove),
        ],
    );
    assert_eq!(result.members[&B].role, None);
    assert!(applied(&result).len() == 1);
}

#[test]
fn a_demoted_admin_loses_management_but_keeps_editor_level_behaviour() {
    let model = team(Role::Admin, Role::Editor);
    let demote = fact(20, A, B, Action::SetRole(Role::Editor));
    let result = verify(
        &model,
        &[
            demote.clone(),
            fact(10, B, C, Action::SetRole(Role::Viewer)),
        ],
    );
    assert_eq!(
        outcome(&result, 10),
        Outcome::RejectedAtProjection(Refusal::OutsideRemovalLine)
    );
    assert_eq!(result.members[&C].role, Some(Role::Editor));
    // Its own concurrent Leave is unaffected.
    let result = verify(&model, &[demote.clone(), fact(10, B, B, Action::Leave)]);
    assert_eq!(outcome(&result, 10), Outcome::Applied);
    // Re-promotion observed by the Admin restores management for later facts,
    // never for the concurrent ones.
    let promote = after(
        fact(30, A, B, Action::SetRole(Role::Admin)),
        &[20],
        Some(20),
    );
    let later = on(fact(40, B, C, Action::SetRole(Role::Viewer)), &[30]);
    let concurrent = fact(5, B, C, Action::Remove);
    let result = verify(&model, &[demote, promote, later, concurrent]);
    assert_eq!(outcome(&result, 40), Outcome::Applied);
    assert_eq!(
        outcome(&result, 5),
        Outcome::RejectedAtProjection(Refusal::OutsideRemovalLine)
    );
}

#[test]
fn two_admins_acting_on_one_member_converge_by_the_reductions_first_rule() {
    let model = Model::new([
        (A, Role::Owner),
        (B, Role::Admin),
        (C, Role::Admin),
        (D, Role::Editor),
    ])
    .unwrap();
    for (first, second) in [(10, 20), (20, 10)] {
        let result = verify(
            &model,
            &[
                fact(first, B, D, Action::Remove),
                fact(second, C, D, Action::SetRole(Role::Viewer)),
            ],
        );
        // Both are reductions: the lower ID goes first and the other finds a
        // stale predecessor. No arrival order changes it.
        assert_eq!(result.members[&D].role.is_none(), first < second);
    }
    // A removal beats a concurrent promotion whatever the IDs.
    for (removal, promotion) in [(10, 20), (20, 10)] {
        let result = verify(
            &model,
            &[
                fact(removal, B, D, Action::Remove),
                fact(promotion, A, D, Action::SetRole(Role::Admin)),
            ],
        );
        assert_eq!(result.members[&D].role, None);
    }
}

#[test]
fn causal_and_current_authority_are_both_required() {
    let model = team(Role::Editor, Role::Viewer);
    // B acts as Admin before it has observed its promotion: refused.
    let promote = fact(1, A, B, Action::SetRole(Role::Admin));
    let unobserved = fact(2, B, C, Action::SetRole(Role::Editor));
    let result = verify(&model, &[promote.clone(), unobserved.clone()]);
    assert_eq!(
        outcome(&result, 2),
        Outcome::RejectedAtBasis(Refusal::NotPermitted)
    );
    let result = verify(&model, &[promote, on(unobserved, &[1])]);
    assert_eq!(result.members[&C].role, Some(Role::Editor));
    // An Admin demoted concurrently cannot act after the reduction.
    let model = team(Role::Admin, Role::Viewer);
    let result = verify(
        &model,
        &[
            fact(20, B, C, Action::SetRole(Role::Editor)),
            fact(10, A, B, Action::SetRole(Role::Viewer)),
        ],
    );
    assert_ne!(outcome(&result, 20), Outcome::Applied);
    assert_eq!(result.members[&C].role, Some(Role::Viewer));
}

#[test]
fn newly_ready_reduction_precedes_existing_ready_promotion() {
    let model = Model::new([
        (A, Role::Owner),
        (B, Role::Admin),
        (C, Role::Editor),
        (D, Role::Admin),
    ])
    .unwrap();
    // 10 demotes D; 20 (B removes C) depends on it; 30 (A promotes C to
    // Admin) is ready from the start. Reduction 20 must precede 30.
    let result = verify(
        &model,
        &[
            fact(30, A, C, Action::SetRole(Role::Admin)),
            fact(10, A, D, Action::SetRole(Role::Editor)),
            on(fact(20, B, C, Action::Remove), &[10]),
        ],
    );
    assert_eq!(result.order, [FactId(10), FactId(20), FactId(30)]);
    assert_eq!(result.members[&C].role, None);
    assert_eq!(
        outcome(&result, 30),
        Outcome::RejectedAtProjection(Refusal::TargetPredecessor)
    );
}

#[test]
fn removal_closes_generation_and_observed_regrant_never_resurrects_old_authority() {
    let model = team(Role::Admin, Role::Editor);
    let remove = fact(10, A, B, Action::Remove);
    let regrant = after(fact(20, A, B, Action::Grant(Role::Admin)), &[10], Some(10));
    let stale_action = on(fact(30, B, C, Action::SetRole(Role::Viewer)), &[20]);
    let mut current_action = stale_action.clone();
    current_action.issuer_generation = Generation::Granted(FactId(20));
    let result = verify(&model, &[remove.clone(), regrant.clone(), stale_action]);
    assert_eq!(
        result.members[&B].generation,
        Generation::Granted(FactId(20))
    );
    assert_eq!(
        outcome(&result, 30),
        Outcome::RejectedAtBasis(Refusal::IssuerGeneration)
    );
    let result = verify(&model, &[remove.clone(), regrant.clone(), current_action]);
    assert_eq!(result.members[&C].role, Some(Role::Viewer));
    // An old-generation fact the Owner had not seen is outside the line.
    let result = verify(
        &model,
        &[
            remove,
            regrant,
            fact(30, B, C, Action::SetRole(Role::Viewer)),
        ],
    );
    assert_eq!(
        outcome(&result, 30),
        Outcome::RejectedAtProjection(Refusal::OutsideRemovalLine)
    );
}

#[test]
fn regrant_requires_observed_removal_and_stale_target_cannot_modify_new_generation() {
    let model = team(Role::Admin, Role::Editor);
    let remove = fact(10, A, B, Action::Remove);
    let regrant = after(fact(20, A, B, Action::Grant(Role::Admin)), &[10], Some(10));
    // Not a reduction, so it is replayed after the regrant it did not see.
    let stale = fact(30, A, B, Action::SetRole(Role::Admin));
    let result = verify(&model, &[remove.clone(), regrant.clone(), stale]);
    assert_eq!(
        outcome(&result, 30),
        Outcome::RejectedAtProjection(Refusal::TargetGeneration)
    );
    let unobserved = after(fact(20, A, B, Action::Grant(Role::Admin)), &[], Some(10));
    let result = verify(&model, &[remove.clone(), unobserved]);
    assert_eq!(
        outcome(&result, 20),
        Outcome::RejectedAtBasis(Refusal::TargetPredecessor)
    );
    let competitor = after(fact(21, A, B, Action::Grant(Role::Editor)), &[10], Some(10));
    let result = verify(&model, &[remove, regrant, competitor]);
    assert_eq!(
        outcome(&result, 21),
        Outcome::RejectedAtProjection(Refusal::TargetGeneration)
    );
}

#[test]
fn leave_needs_no_approval_but_cannot_impersonate_another_member() {
    let model = team(Role::Editor, Role::Viewer);
    let result = verify(
        &model,
        &[fact(1, B, B, Action::Leave), fact(2, C, A, Action::Leave)],
    );
    assert_eq!(result.members[&B].role, None);
    assert_eq!(
        outcome(&result, 2),
        Outcome::RejectedAtBasis(Refusal::LeaveOtherMember)
    );
}

#[test]
fn missing_ancestors_are_pending_then_recomputed_not_rejected() {
    let model = team(Role::Editor, Role::Viewer);
    let promote = fact(10, A, B, Action::SetRole(Role::Admin));
    let child = on(fact(20, B, C, Action::SetRole(Role::Editor)), &[10]);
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
    let model = team(Role::Admin, Role::Admin);
    let facts = [
        after(fact(1, A, B, Action::Remove), &[2, 99], None),
        after(fact(2, A, C, Action::Remove), &[1], None),
        after(fact(3, B, B, Action::Leave), &[2], None),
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
    let self_cycle = after(fact(4, B, B, Action::Leave), &[4], None);
    assert_eq!(
        model.project(&[self_cycle]).unwrap().outcomes[&FactId(4)],
        Outcome::MalformedCausalCycle
    );
}

#[test]
fn late_branch_can_revise_an_applied_outcome_without_arrival_preference() {
    let model = team(Role::Admin, Role::Editor);
    let original = fact(20, B, C, Action::Remove);
    assert_eq!(
        model
            .project(std::slice::from_ref(&original))
            .unwrap()
            .outcomes[&FactId(20)],
        Outcome::Applied
    );
    let result = verify(&model, &[original, fact(30, A, B, Action::Remove)]);
    assert_eq!(
        outcome(&result, 20),
        Outcome::RejectedAtProjection(Refusal::OutsideRemovalLine)
    );
    assert_eq!(result.members[&C].role, Some(Role::Editor));
}

#[test]
fn duplicate_delivery_is_idempotent_but_conflicting_identity_is_refused() {
    let model = team(Role::Admin, Role::Editor);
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
}

#[test]
fn appearance_matches_the_specification_across_removal_and_regrant() {
    let model = team(Role::Admin, Role::Editor);
    for issuer in [A, B, C] {
        for ids in [[10, 20, 30], [30, 10, 20], [20, 30, 10]] {
            let appearance = fact(ids[0], issuer, issuer, Action::SetAppearance);
            let remove = fact(ids[1], A, B, Action::Remove);
            let regrant = after(
                fact(ids[2], A, B, Action::Grant(Role::Admin)),
                &[ids[1]],
                Some(ids[1]),
            );
            let result = verify(&model, &[appearance, remove, regrant]);
            assert_eq!(outcome(&result, ids[0]) == Outcome::Applied, issuer == A);
        }
    }
}

// ---------------------------------------------------------------------------
// Transfer: offer and accept, withdraw, disputes and Yield.
// ---------------------------------------------------------------------------

#[test]
fn transfer_is_offer_and_accept_and_the_former_owner_becomes_admin() {
    let model = team(Role::Editor, Role::Admin);
    let result = verify(&model, &[offer(1, B), on(accept(2, B, 1), &[1])]);
    assert_eq!(result.owner(), B);
    assert_eq!(result.members[&A].role, Some(Role::Admin));
    assert_eq!(result.members[&A].predecessor, Some(FactId(2)));
    assert_eq!(result.members[&B].predecessor, Some(FactId(2)));
    assert_eq!(result.transfers, 1);
    assert!(result.offers.is_empty());
    // Only the recipient accepts, only after observing the offer, and only
    // the Owner offers, to another current member.
    for refused in [
        on(accept(2, C, 1), &[1]),
        accept(2, B, 1),
        on(fact(2, C, C, Action::AcceptOwnership(FactId(1))), &[1]),
    ] {
        let result = verify(&model, &[offer(1, B), refused]);
        assert_eq!(result.owner(), A);
    }
    for (issuer, target, refusal) in [
        (C, B, Refusal::NotPermitted),
        (A, A, Refusal::OfferTarget),
        (A, D, Refusal::OfferTarget),
    ] {
        let result = verify(
            &model,
            &[fact(
                1,
                issuer,
                target,
                Action::OfferOwnership(Generation::Initial),
            )],
        );
        assert_eq!(outcome(&result, 1), Outcome::RejectedAtBasis(refusal));
    }
}

#[test]
fn the_former_owners_backdated_owner_acts_are_outside_the_transfer_line() {
    let model = team(Role::Editor, Role::Admin);
    let transfer = [offer(1, B), on(accept(2, B, 1), &[1])];
    for (action, target, voided) in [
        (Action::Remove, C, true),
        (Action::SetRole(Role::Editor), C, true),
        (Action::SetAppearance, A, true),
        (Action::Grant(Role::Admin), D, true),
        (Action::Issue(I, Role::Admin), A, true),
        (Action::WithdrawOwnership(FactId(1)), A, true),
        // Admin-level acts are what the former Owner keeps.
        (Action::Grant(Role::Editor), D, false),
        (Action::Issue(I, Role::Editor), A, false),
    ] {
        for id in [3, 0] {
            let mut backdated = on(fact(id, A, target, action), &[1]);
            if id == 0 {
                backdated.dependencies.clear();
            }
            if matches!(action, Action::WithdrawOwnership(_)) {
                backdated.dependencies.insert(FactId(1));
            }
            let mut facts = transfer.to_vec();
            facts.push(backdated);
            let result = verify(&model, &facts);
            assert_eq!(result.owner(), B, "{action:?}");
            assert_eq!(
                outcome(&result, id) == Outcome::RejectedAtProjection(Refusal::OutsideRemovalLine),
                voided,
                "{action:?}"
            );
        }
    }
    // Facts the acceptance observed stay applied.
    let result = verify(
        &model,
        &[
            offer(1, B),
            on(fact(3, A, C, Action::Remove), &[1]),
            on(accept(2, B, 1), &[3]),
        ],
    );
    assert_eq!(result.members[&C].role, None);
    assert_eq!(result.owner(), B);
}

#[test]
fn withdraw_racing_accept_lets_the_acceptance_stand_and_an_observed_withdraw_wins() {
    let model = team(Role::Editor, Role::Viewer);
    for (withdrawal, acceptance) in [(2, 3), (3, 2)] {
        let result = verify(
            &model,
            &[
                offer(1, B),
                on(withdraw(withdrawal, A, 1), &[1]),
                on(accept(acceptance, B, 1), &[1]),
            ],
        );
        assert_eq!(result.owner(), B);
        assert_eq!(
            outcome(&result, withdrawal),
            Outcome::RejectedAtProjection(Refusal::OutsideRemovalLine)
        );
    }
    let result = verify(
        &model,
        &[
            offer(1, B),
            on(withdraw(2, A, 1), &[1]),
            on(accept(3, B, 1), &[2]),
        ],
    );
    assert_eq!(result.owner(), A);
    assert_eq!(
        outcome(&result, 3),
        Outcome::RejectedAtBasis(Refusal::OfferNotStanding)
    );
    assert!(result.offers.is_empty());
}

#[test]
fn a_double_transfer_from_two_devices_is_a_dispute_that_freezes_management() {
    let model = team(Role::Editor, Role::Viewer);
    let race = [
        offer(1, B),
        offer(2, C),
        on(accept(3, B, 1), &[1]),
        on(accept(4, C, 2), &[2]),
    ];
    let result = verify(&model, &race);
    let dispute = result.dispute.clone().unwrap();
    assert_eq!(dispute.claimants, [B, C].into());
    assert_eq!(dispute.claims, [FactId(3), FactId(4)].into());
    assert_eq!(result.owner(), A, "nothing picks a winner");
    for id in [3, 4] {
        assert_eq!(
            outcome(&result, id),
            Outcome::RejectedAtProjection(Refusal::OwnershipDisputed)
        );
    }
    // A claimant acting as Owner on its own branch does not apply; neither
    // does management issued in the dispute; a non-claimant may still Leave.
    let model = Model::new([
        (A, Role::Owner),
        (B, Role::Editor),
        (C, Role::Viewer),
        (D, Role::Editor),
    ])
    .unwrap();
    for (extra, applies) in [
        (on(fact(5, B, B, Action::SetAppearance), &[3]), false),
        (
            on(fact(5, B, D, Action::SetRole(Role::Viewer)), &[3]),
            false,
        ),
        (
            on(fact(5, A, D, Action::SetRole(Role::Viewer)), &[3, 4]),
            false,
        ),
        (on(fact(5, D, D, Action::Leave), &[3, 4]), true),
        (on(fact(5, B, B, Action::Leave), &[3, 4]), false),
    ] {
        let mut facts = race.to_vec();
        facts.push(extra.clone());
        let result = verify(&model, &facts);
        assert!(result.dispute.is_some());
        assert_eq!(
            outcome(&result, 5) == Outcome::Applied,
            applies,
            "{extra:?}"
        );
    }
}

#[test]
fn a_yield_ends_the_dispute_and_the_yielding_claimant_becomes_admin() {
    let model = team(Role::Editor, Role::Viewer);
    let race = [
        offer(1, B),
        offer(2, C),
        on(accept(3, B, 1), &[1]),
        on(accept(4, C, 2), &[2]),
    ];
    let mut facts = race.to_vec();
    facts.push(on(yields(5, B), &[3, 4]));
    let result = verify(&model, &facts);
    assert!(result.dispute.is_none());
    assert_eq!(result.owner(), C);
    assert_eq!(result.members[&B].role, Some(Role::Admin));
    assert_eq!(result.members[&A].role, Some(Role::Admin));
    assert_eq!(
        outcome(&result, 3),
        Outcome::RejectedAtProjection(Refusal::Yielded)
    );
    // Management resumes for facts that observe the Yield.
    facts.push(after(
        fact(6, C, B, Action::SetRole(Role::Editor)),
        &[5],
        Some(5),
    ));
    let result = verify(&model, &facts);
    assert_eq!(result.members[&B].role, Some(Role::Editor));
    // A Yield without a dispute, or by a non-claimant, does nothing.
    let mut facts = race.to_vec();
    facts.push(on(yields(5, A), &[3, 4]));
    let result = verify(&model, &facts);
    assert_eq!(
        outcome(&result, 5),
        Outcome::RejectedAtBasis(Refusal::NotClaimant)
    );
    assert!(result.dispute.is_some());
    // Both claimants yielding concurrently: nobody takes ownership, the
    // offerer stays Owner and both become Admin.
    let mut facts = race.to_vec();
    facts.push(on(yields(5, B), &[3, 4]));
    facts.push(on(yields(6, C), &[3, 4]));
    let result = verify(&model, &facts);
    assert!(result.dispute.is_none());
    assert_eq!(result.owner(), A);
    assert_eq!(result.members[&B].role, Some(Role::Admin));
    assert_eq!(result.members[&C].role, Some(Role::Admin));
}

#[test]
fn a_former_owners_backdated_second_transfer_after_a_real_one_cannot_win_alone() {
    let model = team(Role::Editor, Role::Viewer);
    let real = [offer(1, B), on(accept(2, B, 1), &[1])];
    // Without a colluding recipient the backdated offer does nothing.
    let mut facts = real.to_vec();
    facts.push(offer(3, C));
    let result = verify(&model, &facts);
    assert_eq!(result.owner(), B);
    assert!(result.dispute.is_none());
    // With one, the conflict is symmetric and frozen, never reverted.
    facts.push(on(accept(4, C, 3), &[3]));
    let result = verify(&model, &facts);
    assert_eq!(result.dispute.unwrap().claimants, [B, C].into());
    // A backdated removal of the new Owner is a rival claim, never a revert.
    let mut facts = real.to_vec();
    facts.push(on(fact(5, A, B, Action::Remove), &[1]));
    let result = verify(&model, &facts);
    let dispute = result.dispute.clone().unwrap();
    assert_eq!(dispute.claimants, [A, B].into());
    assert_eq!(result.members[&B].role, Some(Role::Editor));
    // Whoever yields: B yielding leaves A Owner and B removed (the removal is
    // then uncontested); A yielding completes the transfer.
    let mut b_yields = facts.clone();
    b_yields.push(on(yields(6, B), &[2, 5]));
    let result = verify(&model, &b_yields);
    assert_eq!(result.owner(), A);
    assert_eq!(result.members[&B].role, None);
    let mut a_yields = facts.clone();
    a_yields.push(on(yields(6, A), &[2, 5]));
    let result = verify(&model, &a_yields);
    assert_eq!(result.owner(), B);
    assert_eq!(result.members[&A].role, Some(Role::Admin));
}

#[test]
fn a_transfer_racing_a_removal_of_the_recipient() {
    // An Admin's concurrent removal of the recipient wins, as a removal wins
    // a concurrent promotion: no transfer, whatever the IDs.
    let model = team(Role::Editor, Role::Admin);
    for (removal, acceptance) in [(3, 4), (4, 3)] {
        let result = verify(
            &model,
            &[
                offer(1, B),
                on(accept(acceptance, B, 1), &[1]),
                fact(removal, C, B, Action::Remove),
            ],
        );
        assert_eq!(result.owner(), A);
        assert_eq!(result.members[&B].role, None);
        assert_eq!(
            outcome(&result, acceptance),
            Outcome::RejectedAtProjection(Refusal::OutsideRemovalLine)
        );
    }
    // The recipient's own concurrent Leave cancels its acceptance.
    let result = verify(
        &model,
        &[
            offer(1, B),
            on(accept(2, B, 1), &[1]),
            fact(3, B, B, Action::Leave),
        ],
    );
    assert_eq!(result.owner(), A);
    assert_eq!(result.members[&B].role, None);
    // The offerer's own concurrent removal of the recipient is a dispute.
    let result = verify(
        &model,
        &[
            offer(1, B),
            on(accept(2, B, 1), &[1]),
            on(fact(3, A, B, Action::Remove), &[1]),
        ],
    );
    assert_eq!(result.dispute.as_ref().unwrap().claimants, [A, B].into());
    assert_eq!(result.owner(), A);
    assert_eq!(result.members[&B].role, Some(Role::Editor));
}

/// A three-way knot: the Owner demotes Admin C, C removes recipient B, and B
/// accepts, all concurrently. Each would void the next. The acceptance is
/// blocked by C's removal as authorized at its basis, before removal lines
/// are drawn, so the line then voids C's removal and keeps the demotion. The
/// documented cost: a demoted Admin's backdated removal can stop a transfer,
/// which the Owner simply offers again. Nobody gains authority.
#[test]
fn a_removal_outside_the_line_can_still_stop_a_concurrent_transfer_but_grants_nothing() {
    let model = team(Role::Editor, Role::Admin);
    let knot = [
        offer(1, B),
        on(fact(2, A, C, Action::SetRole(Role::Editor)), &[1]),
        on(accept(3, B, 1), &[1]),
        fact(4, C, B, Action::Remove),
    ];
    let result = verify(&model, &knot);
    assert_eq!(result.owner(), A);
    assert_eq!(result.members[&B].role, Some(Role::Editor));
    assert_eq!(result.members[&C].role, Some(Role::Editor));
    assert_eq!(
        outcome(&result, 4),
        Outcome::RejectedAtProjection(Refusal::OutsideRemovalLine)
    );
    // Offered again after the knot is known, the transfer completes.
    let mut facts = knot.to_vec();
    facts.push(on(offer(5, B), &[2, 3, 4]));
    facts.push(on(accept(6, B, 5), &[5]));
    let result = verify_once(&model, &facts);
    assert_eq!(result.owner(), B);
}

#[test]
fn ownership_moves_on_through_successive_tenures_and_old_offers_lapse() {
    let model = team(Role::Editor, Role::Viewer);
    let facts = [
        offer(1, B),
        offer(2, C),
        on(accept(3, B, 1), &[1, 2]),
        on(
            fact(4, B, C, Action::OfferOwnership(Generation::Initial)),
            &[3],
        ),
        on(accept(5, C, 4), &[4]),
    ];
    let result = verify(&model, &facts);
    assert_eq!(result.owner(), C);
    assert_eq!(result.transfers, 2);
    assert_eq!(result.members[&B].role, Some(Role::Admin));
    assert_eq!(result.members[&A].role, Some(Role::Admin));
    // A's offer 2 lapsed when B accepted; C cannot accept it afterwards.
    let result = verify(
        &model,
        &[
            offer(1, B),
            offer(2, C),
            on(accept(3, B, 1), &[1, 2]),
            on(accept(4, C, 2), &[3]),
        ],
    );
    assert_eq!(result.owner(), B);
    assert_eq!(
        outcome(&result, 4),
        Outcome::RejectedAtBasis(Refusal::OfferNotStanding)
    );
}

// ---------------------------------------------------------------------------
// Invitations under the new roles.
// ---------------------------------------------------------------------------

// Independent invitation eligibility from the specification's applied set and
// final members. It does not read Projection::invitations or call redeemable.
fn spec_redeemable(model: &Model, facts: &[Fact], invitation: Invitation) -> bool {
    let cut = spec(model.initial(), facts);
    let applied: Vec<_> = facts
        .iter()
        .filter(|fact| cut.applied.contains(&fact.id))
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
        && cut.claimants.is_empty()
        && cut.members.get(&issues[0].issuer).is_some_and(|member| {
            let Action::Issue(_, offered) = issues[0].action else {
                unreachable!()
            };
            member.generation == issues[0].issuer_generation
                && member
                    .role
                    .is_some_and(|role| reach(role).contains(&offered))
        })
}

fn verify_invitation(model: &Model, facts: &[Fact]) -> Projection {
    let projection = verify(model, facts);
    assert_eq!(
        projection.redeemable(I).is_ok(),
        spec_redeemable(model, facts, I),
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
fn invitation_policy_matches_the_specification_across_issuer_loss_and_cancel() {
    let model = team(Role::Admin, Role::Editor);
    let others = [
        fact(20, A, B, Action::Remove),
        fact(20, A, B, Action::SetRole(Role::Editor)),
        fact(20, A, A, Action::Cancel(I)),
        fact(20, C, C, Action::Cancel(I)),
        fact(20, B, B, Action::Leave),
        fact(20, B, B, Action::Cancel(I)),
    ];
    let mut schedules = 0;
    for issuer in [A, B] {
        for offered in [Role::Editor, Role::Admin] {
            for other in &others {
                for observes in [false, true] {
                    for issue_id in [10, 30] {
                        let issue = fact(issue_id, issuer, issuer, Action::Issue(I, offered));
                        let mut other = other.clone();
                        if observes {
                            other.dependencies.insert(FactId(issue_id));
                        }
                        verify_invitation(&model, &[issue, other]);
                        schedules += 1;
                    }
                }
            }
        }
    }
    assert_eq!(schedules, 2 * 2 * 6 * 2 * 2);
}

#[test]
fn invitation_actions_do_not_advance_membership_predecessors() {
    let model = team(Role::Admin, Role::Viewer);
    for issuer in [A, B] {
        let issue = fact(1, issuer, issuer, Action::Issue(I, Role::Editor));
        let cancel = on(fact(2, issuer, issuer, Action::Cancel(I)), &[1]);
        let projection = verify_invitation(&model, &[issue, cancel]);
        assert_eq!(&projection.members, model.initial());
        assert_eq!(projection.redeemable(I), Err(Refusal::InvitationCancelled));
    }
}

#[test]
fn demotion_blocks_redemption_and_same_generation_repromotion_requalifies() {
    let model = team(Role::Admin, Role::Editor);
    let issue = fact(1, B, B, Action::Issue(I, Role::Editor));
    let demote = after(fact(2, A, B, Action::SetRole(Role::Editor)), &[1], None);
    let projection = verify_invitation(&model, &[issue.clone(), demote.clone()]);
    assert_eq!(projection.redeemable(I), Err(Refusal::NotPermitted));
    let promote = after(fact(3, A, B, Action::SetRole(Role::Admin)), &[2], Some(2));
    let projection = verify_invitation(&model, &[issue, demote, promote]);
    assert_eq!(projection.redeemable(I), Ok(FactId(1)));
    // The former Owner's Admin invitation stops redeeming after a transfer;
    // its Editor invitation still does.
    for (offered, redeemable) in [(Role::Admin, false), (Role::Editor, true)] {
        let issue = fact(1, A, A, Action::Issue(I, offered));
        let projection = verify_invitation(
            &model,
            &[issue, on(offer(2, B), &[1]), on(accept(3, B, 2), &[2])],
        );
        assert_eq!(projection.redeemable(I).is_ok(), redeemable);
    }
}

#[test]
fn removal_and_regrant_permanently_invalidate_the_issuer_generation() {
    let model = team(Role::Admin, Role::Editor);
    let issue = fact(1, B, B, Action::Issue(I, Role::Editor));
    let remove = after(fact(2, A, B, Action::Remove), &[1], None);
    let projection = verify_invitation(&model, &[issue.clone(), remove.clone()]);
    assert_eq!(projection.redeemable(I), Err(Refusal::IssuerInactive));
    let regrant = after(fact(3, A, B, Action::Grant(Role::Admin)), &[2], Some(2));
    let projection = verify_invitation(&model, &[issue, remove, regrant]);
    assert_eq!(projection.members[&B].role, Some(Role::Admin));
    assert_eq!(projection.redeemable(I), Err(Refusal::IssuerGeneration));
}

#[test]
fn conflicting_definitions_are_ineligible_everywhere_and_duplicates_are_idempotent() {
    let model = team(Role::Admin, Role::Editor);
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
    let model = team(Role::Editor, Role::Admin);
    let editor_issue = fact(1, B, B, Action::Issue(I, Role::Editor));
    let projection = verify_invitation(&model, &[editor_issue.clone()]);
    assert_eq!(
        outcome(&projection, 1),
        Outcome::RejectedAtBasis(Refusal::NotPermitted)
    );
    assert_eq!(projection.redeemable(I), Err(Refusal::InvitationUnknown));
    // An Admin may not offer Admin.
    let admin_offers_admin = fact(1, C, C, Action::Issue(I, Role::Admin));
    let projection = verify_invitation(&model, &[admin_offers_admin]);
    assert_eq!(
        outcome(&projection, 1),
        Outcome::RejectedAtBasis(Refusal::NotPermitted)
    );
    // A refused definition cannot poison, and a refused cancel cannot close.
    let admin_issue = fact(2, C, C, Action::Issue(I, Role::Editor));
    let editor_cancel = fact(3, B, B, Action::Cancel(I));
    let projection = verify_invitation(&model, &[editor_issue, admin_issue, editor_cancel]);
    assert_eq!(projection.redeemable(I), Ok(FactId(2)));
    let mut stale = fact(4, A, A, Action::Issue(Invitation(8), Role::Editor));
    stale.issuer_generation = Generation::Granted(FactId(99));
    let projection = model.project(&[stale]).unwrap();
    assert_eq!(
        outcome(&projection, 4),
        Outcome::RejectedAtBasis(Refusal::IssuerGeneration)
    );
    assert!(projection.invitations.is_empty());
}

#[test]
fn cancel_is_terminal_even_against_a_concurrent_or_later_issue() {
    let model = team(Role::Admin, Role::Editor);
    let issue = fact(1, A, A, Action::Issue(I, Role::Editor));
    let cancel = fact(2, B, B, Action::Cancel(I));
    let reissue = on(fact(3, A, A, Action::Issue(I, Role::Editor)), &[2]);
    let projection = verify_invitation(&model, &[issue, cancel, reissue]);
    assert_eq!(projection.redeemable(I), Err(Refusal::InvitationCancelled));
    let pending = on(
        fact(5, A, A, Action::Issue(Invitation(9), Role::Editor)),
        &[99],
    );
    let projection = model.project(&[pending]).unwrap();
    assert_eq!(
        projection.redeemable(Invitation(9)),
        Err(Refusal::InvitationUnknown)
    );
}

#[test]
fn offered_roles_follow_can_offer_role_and_a_dispute_blocks_redemption() {
    let model = team(Role::Admin, Role::Editor);
    for offered in [Role::Viewer, Role::Editor, Role::Admin, Role::Owner] {
        for issuer in [A, B, C] {
            let issue = fact(1, issuer, issuer, Action::Issue(I, offered));
            let projection = verify_invitation(&model, &[issue]);
            let role = model.initial()[&issuer].role.unwrap();
            assert_eq!(
                projection.redeemable(I).is_ok(),
                can_offer_role(role, offered),
                "{issuer:?} offers {offered:?}"
            );
        }
    }
    let projection = verify_invitation(
        &model,
        &[
            fact(9, A, A, Action::Issue(I, Role::Editor)),
            offer(1, B),
            offer(2, C),
            on(accept(3, B, 1), &[1]),
            on(accept(4, C, 2), &[2]),
        ],
    );
    assert_eq!(projection.redeemable(I), Err(Refusal::OwnershipDisputed));
}

// ---------------------------------------------------------------------------
// Generated finite histories.
// ---------------------------------------------------------------------------

/// The author of each generated fact names what its own causal basis shows:
/// the target's generation and predecessor, and the generation it offers to.
fn author(model: &Model, facts: &mut [Fact]) {
    for index in 0..facts.len() {
        let basis = spec(model.initial(), &ancestor_facts(facts, &facts[index]));
        let target = basis.members.get(&facts[index].target);
        match facts[index].action {
            Action::Grant(_) | Action::SetRole(_) | Action::Remove | Action::Leave => {
                facts[index].expected = target.map(|member| Expected {
                    generation: member.generation,
                    predecessor: member.predecessor,
                });
            }
            Action::OfferOwnership(_) => {
                facts[index].action = Action::OfferOwnership(
                    target.map_or(Generation::Initial, |member| member.generation),
                );
            }
            _ => {}
        }
    }
}

/// One generated action, with the slot it refers to for accept/withdraw.
#[derive(Clone, Copy, Debug)]
enum Step {
    Plain(Profile, Profile, Action),
    Accept(Profile, usize),
    Withdraw(Profile, usize),
}

fn materialize(steps: &[Step], ids: &[u64], graph: u32) -> Vec<Fact> {
    let mut facts: Vec<_> = steps
        .iter()
        .zip(ids)
        .map(|(step, id)| match *step {
            Step::Plain(issuer, target, action) => fact(*id, issuer, target, action),
            Step::Accept(issuer, slot) => accept(*id, issuer, ids[slot]),
            Step::Withdraw(issuer, slot) => withdraw(*id, issuer, ids[slot]),
        })
        .collect();
    // Every forward-edge DAG on the slots, with IDs deliberately not in
    // topological order.
    let mut bit = 0;
    for child in 0..facts.len() {
        for parent in 0..child {
            if graph & (1 << bit) != 0 {
                let dependency = facts[parent].id;
                facts[child].dependencies.insert(dependency);
            }
            bit += 1;
        }
    }
    facts
}

/// Management and the removal line: every issuer/target among the Owner and
/// two members, grants to a newcomer, invitation policy and appearance.
fn management_steps() -> Vec<Step> {
    let mut steps = Vec::new();
    for issuer in [A, B, C] {
        for target in [A, B, C] {
            if target != issuer {
                steps.push(Step::Plain(issuer, target, Action::Remove));
                for role in [Role::Viewer, Role::Admin] {
                    steps.push(Step::Plain(issuer, target, Action::SetRole(role)));
                }
            }
        }
        steps.push(Step::Plain(issuer, issuer, Action::Leave));
        steps.push(Step::Plain(issuer, D, Action::Grant(Role::Editor)));
        steps.push(Step::Plain(issuer, issuer, Action::Issue(I, Role::Editor)));
        steps.push(Step::Plain(issuer, issuer, Action::Cancel(I)));
        steps.push(Step::Plain(issuer, issuer, Action::SetAppearance));
    }
    steps
}

/// Transfer: offers to either member, accepts and withdrawals naming another
/// slot, removals of members, Leave, the Owner's appearance and yields.
fn transfer_steps(slots: usize, own: usize) -> Vec<Step> {
    let mut steps = Vec::new();
    for target in [B, C] {
        steps.push(Step::Plain(
            A,
            target,
            Action::OfferOwnership(Generation::Initial),
        ));
        steps.push(Step::Plain(A, target, Action::Remove));
    }
    steps.push(Step::Plain(B, C, Action::Remove));
    steps.push(Step::Plain(C, B, Action::Remove));
    for member in [B, C] {
        steps.push(Step::Plain(member, member, Action::Leave));
        steps.push(Step::Plain(member, member, Action::YieldOwnership));
    }
    steps.push(Step::Plain(A, A, Action::SetAppearance));
    for slot in (0..slots).filter(|slot| *slot != own) {
        steps.push(Step::Accept(B, slot));
        steps.push(Step::Accept(C, slot));
        steps.push(Step::Withdraw(A, slot));
    }
    steps
}

/// The non-Owner role mixes a generator runs over.
const ALL_MIXES: [(Role, Role); 9] = [
    (Role::Viewer, Role::Viewer),
    (Role::Viewer, Role::Editor),
    (Role::Viewer, Role::Admin),
    (Role::Editor, Role::Viewer),
    (Role::Editor, Role::Editor),
    (Role::Editor, Role::Admin),
    (Role::Admin, Role::Viewer),
    (Role::Admin, Role::Editor),
    (Role::Admin, Role::Admin),
];

/// The position of the edge `child -> parent` in a DAG shape bitmask.
fn edge(child: usize, parent: usize) -> u32 {
    1 << (child * (child - 1) / 2 + parent)
}

/// Every history of `ids.len()` facts drawn from `alphabet(slot)`, across the
/// given role mixes and every DAG shape that has the `required` edges and
/// keeps the `fixed` edges absent.
fn generate(
    ids: &[u64],
    mixes: &[(Role, Role)],
    required: u32,
    fixed: u32,
    alphabet: impl Fn(usize) -> Vec<Step>,
) -> usize {
    let slots = ids.len();
    let alphabets: Vec<_> = (0..slots).map(&alphabet).collect();
    let shapes = 1u32 << (slots * (slots - 1) / 2);
    let mut cases = 0;
    for (b, c) in mixes {
        let model = team(*b, *c);
        let mut choice = vec![0; slots];
        'histories: loop {
            let steps: Vec<_> = (0..slots)
                .map(|slot| alphabets[slot][choice[slot]])
                .collect();
            for graph in
                (0..shapes).filter(|graph| graph & required == required && graph & fixed == 0)
            {
                let mut facts = materialize(&steps, ids, graph);
                author(&model, &mut facts);
                verify(&model, &facts);
                cases += 1;
            }
            for slot in 0..slots {
                choice[slot] += 1;
                if choice[slot] < alphabets[slot].len() {
                    continue 'histories;
                }
                choice[slot] = 0;
            }
            break;
        }
    }
    cases
}

#[test]
fn finite_two_fact_histories_over_every_action_match_the_specification() {
    let alphabet = |own| {
        let mut steps = management_steps();
        steps.extend(transfer_steps(2, own));
        steps
    };
    let per_slot = alphabet(0).len();
    let cases = generate(&[20, 10], &ALL_MIXES, 0, 0, alphabet);
    assert_eq!(cases, 9 * per_slot * per_slot * 2);
}

/// The default three-fact management bound: the mixes in which an Admin can
/// act on a member, on another Admin, and be acted on by the Owner.
const MANAGEMENT_MIXES: [(Role, Role); 3] = [
    (Role::Admin, Role::Admin),
    (Role::Admin, Role::Editor),
    (Role::Viewer, Role::Admin),
];

#[test]
fn finite_three_fact_management_histories_match_the_specification() {
    let per_slot = management_steps().len();
    let cases = generate(&[30, 10, 20], &MANAGEMENT_MIXES, 0, 0, |_| {
        management_steps()
    });
    assert_eq!(cases, 3 * per_slot.pow(3) * 8);
}

/// The same alphabet across all nine role mixes. Slow; run it with
/// `cargo test --locked -p koru-collab-governance --lib -- --ignored`.
#[test]
#[ignore = "largest bound; minutes in the optimized test profile"]
fn finite_three_fact_management_histories_in_every_role_mix() {
    let per_slot = management_steps().len();
    let cases = generate(&[30, 10, 20], &ALL_MIXES, 0, 0, |_| management_steps());
    assert_eq!(cases, 9 * per_slot.pow(3) * 8);
}

#[test]
fn finite_three_fact_transfer_histories_match_the_specification() {
    let per_slot = transfer_steps(3, 0).len();
    let cases = generate(&[30, 10, 20], &ALL_MIXES, 0, 0, |own| {
        transfer_steps(3, own)
    });
    assert_eq!(cases, 9 * per_slot.pow(3) * 8);
}

/// An offer to B and B's acceptance of it, then two more facts from the
/// transfer alphabet in every shape: removals racing the acceptance, the
/// offerer's rival removal, withdrawals, yields, Leave and a second offer.
fn after_an_accepted_offer(mixes: &[(Role, Role)]) -> usize {
    let ids = [40, 10, 30, 20];
    generate(&ids, mixes, edge(1, 0), 0, |slot| match slot {
        0 => vec![Step::Plain(
            A,
            B,
            Action::OfferOwnership(Generation::Initial),
        )],
        1 => vec![Step::Accept(B, 0)],
        own => transfer_steps(4, own),
    })
}

const TRANSFER_MIXES: [(Role, Role); 3] = [
    (Role::Editor, Role::Admin),
    (Role::Admin, Role::Editor),
    (Role::Viewer, Role::Viewer),
];

#[test]
fn finite_four_fact_histories_after_an_accepted_offer_match_the_specification() {
    let per_slot = transfer_steps(4, 2).len();
    assert_eq!(
        after_an_accepted_offer(&TRANSFER_MIXES),
        3 * per_slot.pow(2) * 32
    );
}

#[test]
#[ignore = "largest bound; minutes in the optimized test profile"]
fn finite_four_fact_histories_after_an_accepted_offer_in_every_role_mix() {
    let per_slot = transfer_steps(4, 2).len();
    assert_eq!(
        after_an_accepted_offer(&ALL_MIXES),
        9 * per_slot.pow(2) * 32
    );
}

/// Two offers from two devices, both accepted, then one more fact: a yield by
/// either claimant or by the former Owner, Leave, a claimant acting as Owner,
/// the former Owner's removals and withdrawals, and a claimant's next offer.
/// The offers may be ordered or concurrent, the second acceptance may observe
/// the first, and the last fact takes every dependency subset.
#[test]
fn finite_double_transfer_disputes_with_one_more_fact_match_the_specification() {
    let ids = [10, 20, 30, 40, 25];
    let last = || -> Vec<Step> {
        vec![
            Step::Plain(A, A, Action::YieldOwnership),
            Step::Plain(B, B, Action::YieldOwnership),
            Step::Plain(C, C, Action::YieldOwnership),
            Step::Plain(B, B, Action::Leave),
            Step::Plain(B, B, Action::SetAppearance),
            Step::Plain(A, A, Action::SetAppearance),
            Step::Plain(A, B, Action::Remove),
            Step::Plain(B, C, Action::Remove),
            Step::Plain(B, C, Action::OfferOwnership(Generation::Initial)),
            Step::Withdraw(A, 0),
            Step::Accept(C, 0),
        ]
    };
    let required = edge(2, 0) | edge(3, 1);
    // The base facts vary only in: offers ordered or not, and whether the
    // second acceptance observes the first.
    let fixed = edge(2, 1) | edge(3, 0);
    let cases = generate(
        &ids,
        &[(Role::Editor, Role::Viewer)],
        required,
        fixed,
        |slot| match slot {
            0 => vec![Step::Plain(
                A,
                B,
                Action::OfferOwnership(Generation::Initial),
            )],
            1 => vec![Step::Plain(
                A,
                C,
                Action::OfferOwnership(Generation::Initial),
            )],
            2 => vec![Step::Accept(B, 0)],
            3 => vec![Step::Accept(C, 1)],
            _ => last(),
        },
    );
    assert_eq!(cases, 11 * 4 * 16);
}
