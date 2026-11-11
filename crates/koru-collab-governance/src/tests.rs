// SPDX-License-Identifier: MPL-2.0

use super::*;

const A: Profile = Profile(1);
const B: Profile = Profile(2);
const C: Profile = Profile(3);
const D: Profile = Profile(4);
const E: Profile = Profile(5);
/// A Profile a former Owner controls.
const S: Profile = Profile(9);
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

fn offer_by(id: u64, by: Profile, to: Profile, deps: &[u64]) -> Fact {
    on(
        fact(id, by, to, Action::OfferOwnership(Generation::Initial)),
        deps,
    )
}
fn offer(id: u64, to: Profile, deps: &[u64]) -> Fact {
    offer_by(id, A, to, deps)
}
fn accept(id: u64, by: Profile, offer: u64, deps: &[u64]) -> Fact {
    on(
        fact(id, by, by, Action::AcceptOwnership(FactId(offer))),
        deps,
    )
}
fn confirm_by(id: u64, by: Profile, acceptance: u64, deps: &[u64]) -> Fact {
    on(
        fact(id, by, by, Action::ConfirmOwnership(FactId(acceptance))),
        deps,
    )
}
fn confirm(id: u64, acceptance: u64, deps: &[u64]) -> Fact {
    confirm_by(id, A, acceptance, deps)
}
fn withdraw(id: u64, by: Profile, offer: u64, deps: &[u64]) -> Fact {
    on(
        fact(id, by, by, Action::WithdrawOwnership(FactId(offer))),
        deps,
    )
}
fn yields(id: u64, by: Profile, deps: &[u64]) -> Fact {
    on(fact(id, by, by, Action::YieldOwnership), deps)
}
fn grant(id: u64, by: Profile, to: Profile, role: Role, deps: &[u64]) -> Fact {
    on(fact(id, by, to, Action::Grant(role)), deps)
}
/// A complete transfer from A to `to`, IDs `base`, `base+1`, `base+2`.
fn transfer(base: u64, to: Profile, deps: &[u64]) -> [Fact; 3] {
    [
        offer(base, to, deps),
        accept(base + 1, to, base, &[base]),
        confirm(base + 2, base + 1, &[base + 1]),
    ]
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

fn with_generation(mut fact: Fact, generation: Generation) -> Fact {
    fact.issuer_generation = generation;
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

fn past(facts: &[Fact], fact: &Fact) -> BTreeSet<FactId> {
    ancestor_facts(facts, fact)
        .iter()
        .map(|ancestor| ancestor.id)
        .collect()
}

// ---------------------------------------------------------------------------
// Independent specification, for COMPLETE small DAGs only.
//
// Written from the README's statement of the rules. It shares nothing with
// lib.rs beyond the data types: no capability function, no check, classify,
// select, replay or traversal helper. Each causal basis is the specification
// of a strict subset. The replay order is the causal linearization (keeping
// each live removal after the facts it is ordered behind) that places the
// highest-priority fact earliest, then the next, and so on; it is built from
// the end, not by the reducer's descent. The rule layers mirror the README;
// the properties further down do not depend on either implementation.
// ---------------------------------------------------------------------------

/// The open-question defaults this specification is written against.
const FORMER_OWNER_BECOMES: Role = Role::Admin;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Cut {
    members: Members,
    applied: BTreeSet<FactId>,
    /// offer -> (offerer, its generation, recipient, its generation)
    offers: BTreeMap<FactId, (Profile, Generation, Profile, Generation)>,
    /// acceptance -> offer
    acceptances: BTreeMap<FactId, FactId>,
    /// invitation -> (issues: fact -> (issuer, generation, offered), cancelled)
    invitations: BTreeMap<Invitation, (BTreeMap<FactId, (Profile, Generation, Role)>, bool)>,
    transfers: u64,
    disputed: Option<Profile>,
    claimants: BTreeSet<Profile>,
    claims: BTreeSet<FactId>,
}

impl Cut {
    fn holder(&self) -> Option<Profile> {
        let owners: Vec<_> = self
            .members
            .iter()
            .filter(|(_, member)| member.role == Some(Role::Owner))
            .map(|(profile, _)| *profile)
            .collect();
        assert!(owners.len() <= 1, "never two Owners");
        owners.first().copied()
    }
    fn owner(&self) -> Option<Profile> {
        if self.claimants.is_empty() {
            self.holder()
        } else {
            None
        }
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
        Action::Issue(_, offered) => reach.contains(&offered),
        Action::Cancel(_) => role == Role::Owner || role == Role::Admin,
        Action::SetAppearance
        | Action::OfferOwnership(_)
        | Action::ConfirmOwnership(_)
        | Action::WithdrawOwnership(_) => role == Role::Owner,
        Action::Leave => role != Role::Owner,
        Action::AcceptOwnership(_) | Action::YieldOwnership => true,
    }
}

/// "Only Owner-level authority is suspended": what the Owner may do and an
/// Admin may not.
fn owner_level(action: Action, held: Option<Role>) -> bool {
    may(Role::Owner, action, held) && !may(Role::Admin, action, held)
}

/// Whether one cut permits a fact.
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
    if !cut.claimants.is_empty()
        && (owner_level(fact.action, held)
            || (fact.action == Action::Leave && cut.claimants.contains(&fact.issuer)))
    {
        return false;
    }
    match fact.action {
        // A member leaves the generation it names, whatever role it now has.
        Action::Leave => {
            fact.target == fact.issuer
                && fact.expected.map(|e| e.generation) == Some(issuer.generation)
                && table
        }
        Action::YieldOwnership => own && cut.claimants.contains(&fact.issuer),
        Action::SetAppearance | Action::Issue(..) => table,
        Action::Cancel(invitation) => {
            table
                && cut.invitations.get(&invitation).is_some_and(|(issues, _)| {
                    !issues.is_empty()
                        && issues
                            .values()
                            .all(|(_, _, offered)| reach(role).contains(offered))
                })
        }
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
            own && cut
                .offers
                .get(&offer)
                .is_some_and(|terms| terms.2 == fact.issuer && terms.3 == fact.issuer_generation)
        }
        Action::ConfirmOwnership(acceptance) => {
            own && table
                && cut
                    .acceptances
                    .get(&acceptance)
                    .and_then(|offer| cut.offers.get(offer))
                    .is_some_and(|&(offerer, offerer_generation, recipient, generation)| {
                        offerer == fact.issuer
                            && offerer_generation == fact.issuer_generation
                            && cut.members.get(&recipient).is_some_and(|member| {
                                member.role.is_some() && member.generation == generation
                            })
                    })
        }
        Action::Grant(_) => names_target && held.is_none() && table,
        Action::SetRole(_) | Action::Remove => {
            names_target && held.is_some() && held != Some(Role::Owner) && table
        }
    }
}

fn transition(cut: &mut Cut, fact: &Fact) {
    match fact.action {
        Action::SetAppearance | Action::YieldOwnership => {}
        Action::Issue(invitation, offered) => {
            cut.invitations
                .entry(invitation)
                .or_default()
                .0
                .insert(fact.id, (fact.issuer, fact.issuer_generation, offered));
        }
        Action::Cancel(invitation) => {
            cut.invitations.entry(invitation).or_default().1 = true;
        }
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
        Action::AcceptOwnership(offer) => {
            cut.acceptances.insert(fact.id, offer);
        }
        Action::WithdrawOwnership(offer) => {
            cut.offers.remove(&offer);
            cut.acceptances.retain(|_, named| *named != offer);
        }
        Action::ConfirmOwnership(acceptance) => {
            let (offerer, _, recipient, _) = cut.offers[&cut.acceptances[&acceptance]];
            for (profile, role) in [(recipient, Role::Owner), (offerer, FORMER_OWNER_BECOMES)] {
                let member = cut.members.get_mut(&profile).unwrap();
                member.role = Some(role);
                member.predecessor = Some(fact.id);
            }
            cut.offers.clear();
            cut.acceptances.clear();
            cut.transfers += 1;
        }
    }
}

struct Seen {
    basis: Cut,
    lawful: bool,
    past: BTreeSet<FactId>,
}

fn initial_owner(initial: &Members) -> Profile {
    initial
        .iter()
        .find(|(_, member)| member.role == Some(Role::Owner))
        .map(|(profile, _)| *profile)
        .unwrap()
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
    let concurrent =
        |a: FactId, b: FactId| a != b && !seen[&a].past.contains(&b) && !seen[&b].past.contains(&a);
    let tenure = |id: FactId| {
        let basis = &seen[&id].basis;
        basis.owner().map(|owner| (owner, basis.transfers))
    };
    let recipient = |confirm: FactId| {
        let Action::ConfirmOwnership(acceptance) = by_id[&confirm].action else {
            unreachable!()
        };
        by_id[&acceptance].issuer
    };
    let named_generation = |confirm: FactId| {
        let Action::ConfirmOwnership(acceptance) = by_id[&confirm].action else {
            unreachable!()
        };
        let Action::AcceptOwnership(offer) = by_id[&acceptance].action else {
            unreachable!()
        };
        let Action::OfferOwnership(generation) = by_id[&offer].action else {
            unreachable!()
        };
        generation
    };
    // "Yield ends a claimant's claim": the claims in the dispute it saw whose
    // recipient it is.
    let withdrawn: BTreeSet<FactId> = facts
        .iter()
        .filter(|y| y.action == Action::YieldOwnership && seen[&y.id].lawful)
        .flat_map(|y| {
            seen[&y.id]
                .basis
                .claims
                .iter()
                .copied()
                .filter(|claim| recipient(*claim) == y.issuer)
                .collect::<Vec<_>>()
        })
        .collect();

    // The tenure chain. "Two applied Confirms by the same Owner tenure,
    // neither in the other's closure, are the ownership dispute"; a rival
    // whose recipient is no member in the world of the other is not a claim.
    let mut chain: Vec<(Profile, BTreeSet<FactId>)> =
        vec![(initial_owner(initial), BTreeSet::new())];
    let mut disputed = None;
    let mut claimants = BTreeSet::new();
    let mut claims = BTreeSet::new();
    loop {
        let count = chain.len() as u64 - 1;
        let owner = chain.last().unwrap().0;
        let rivals: Vec<FactId> = facts
            .iter()
            .filter(|f| {
                matches!(f.action, Action::ConfirmOwnership(_))
                    && seen[&f.id].lawful
                    && !withdrawn.contains(&f.id)
                    && tenure(f.id) == Some((owner, count))
            })
            .map(|f| f.id)
            .collect();
        if rivals.is_empty() {
            break;
        }
        let recipients: BTreeSet<Profile> = rivals.iter().map(|c| recipient(*c)).collect();
        let world_of = |kept: Profile| -> Vec<Fact> {
            let gone: BTreeSet<FactId> = rivals
                .iter()
                .copied()
                .filter(|c| recipient(*c) != kept)
                .collect();
            facts
                .iter()
                .filter(|f| !gone.contains(&f.id) && seen[&f.id].past.is_disjoint(&gone))
                .cloned()
                .collect()
        };
        let credible: Vec<Profile> = recipients
            .iter()
            .copied()
            .filter(|r| {
                let generation =
                    named_generation(*rivals.iter().find(|c| recipient(**c) == *r).unwrap());
                recipients.iter().filter(|o| *o != r).all(|o| {
                    let world = spec(initial, &world_of(*o));
                    world
                        .members
                        .get(r)
                        .is_some_and(|m| m.role.is_some() && m.generation == generation)
                })
            })
            .collect();
        let winner = if recipients.len() == 1 {
            recipients.first().copied()
        } else if credible.len() == 1 {
            Some(credible[0])
        } else {
            None
        };
        match winner {
            Some(winner) => {
                chain.last_mut().unwrap().1 = rivals
                    .iter()
                    .copied()
                    .filter(|c| recipient(*c) == winner)
                    .collect();
                chain.push((winner, BTreeSet::new()));
            }
            None => {
                claimants = if credible.is_empty() {
                    recipients
                } else {
                    credible.into_iter().collect()
                };
                claims = rivals
                    .iter()
                    .copied()
                    .filter(|c| claimants.contains(&recipient(*c)))
                    .collect();
                disputed = Some(owner);
                break;
            }
        }
    }
    // Live Owner authority.
    let live = |id: FactId| -> bool {
        let fact = by_id[&id];
        let Some((owner, count)) = tenure(id) else {
            return false;
        };
        if !seen[&id].lawful
            || seen[&id].basis.role(fact.issuer) != Some(Role::Owner)
            || fact.issuer != owner
        {
            return false;
        }
        let Some((tenure_owner, ended_by)) = chain.get(count as usize) else {
            return false;
        };
        if *tenure_owner != owner {
            return false;
        }
        let saw = |confirms: &BTreeSet<FactId>| {
            confirms.contains(&id) || confirms.iter().any(|c| seen[c].past.contains(&id))
        };
        if (count as usize) + 1 < chain.len() {
            saw(ended_by)
        } else if disputed.is_some() {
            saw(&claims)
        } else {
            true
        }
    };
    // Everything below runs with a set of "sighted" live facts allowed to
    // order others; "applied Owner-authority fact" (R5) is honored by
    // narrowing that set to the ones that applied, until it is stable.
    let run = |sighted: &BTreeSet<FactId>| -> Cut {
        // R5: a live removal waits for the removed member's facts that another
        // applied fact of the same Owner, concurrent with it, saw.
        let mut behind: Vec<(FactId, FactId)> = Vec::new();
        for e in facts.iter().filter(|e| live(e.id)) {
            let held = seen[&e.id].basis.members.get(&e.target).copied();
            let lowers = match e.action {
                Action::Remove => true,
                Action::SetRole(role) => held.and_then(|m| m.role).is_some_and(|h| role < h),
                _ => false,
            };
            if !lowers || !seen[&e.id].lawful {
                continue;
            }
            let generation = held.unwrap().generation;
            for p in facts.iter().filter(|p| {
                sighted.contains(&p.id)
                    && p.issuer == e.issuer
                    && tenure(p.id) == tenure(e.id)
                    && concurrent(p.id, e.id)
            }) {
                for f in &seen[&p.id].past {
                    let x = by_id[f];
                    if x.issuer == e.target
                        && x.issuer_generation == generation
                        && concurrent(*f, e.id)
                    {
                        for g in seen[f].past.iter().chain([f]) {
                            if concurrent(*g, e.id) {
                                behind.push((*g, e.id));
                            }
                        }
                    }
                }
            }
        }
        // "...whatever its id or arrival order": a live raise of a member comes
        // after the member's facts concurrent with the live fact that lowered it.
        let lowered_by = |e: &Fact| -> Option<(Profile, Generation)> {
            if !live(e.id) || !seen[&e.id].lawful {
                return None;
            }
            let held = seen[&e.id].basis.members.get(&e.target).copied();
            match e.action {
                Action::Remove => held.map(|m| (e.target, m.generation)),
                Action::SetRole(role) if held.and_then(|m| m.role).is_some_and(|h| role < h) => {
                    held.map(|m| (e.target, m.generation))
                }
                Action::ConfirmOwnership(_) => Some((e.issuer, e.issuer_generation)),
                _ => None,
            }
        };
        for p in facts
            .iter()
            .filter(|p| sighted.contains(&p.id) && seen[&p.id].lawful)
        {
            let raised = match p.action {
                Action::SetRole(role)
                    if seen[&p.id].basis.role(p.target).is_some_and(|h| h < role) =>
                {
                    Some(p.target)
                }
                Action::ConfirmOwnership(_) => Some(recipient(p.id)),
                _ => None,
            };
            let Some(raised) = raised else { continue };
            for e in facts.iter().filter(|e| seen[&p.id].past.contains(&e.id)) {
                let Some((member, generation)) = lowered_by(e) else {
                    continue;
                };
                if member != raised {
                    continue;
                }
                for f in facts.iter().filter(|f| {
                    f.issuer == member
                        && f.issuer_generation == generation
                        && concurrent(f.id, e.id)
                        && concurrent(f.id, p.id)
                }) {
                    for g in seen[&f.id].past.iter().chain([&f.id]) {
                        if concurrent(*g, p.id) {
                            behind.push((*g, p.id));
                        }
                    }
                }
            }
        }
        // A fact refused at its own basis ranks last.
        let class = |id: FactId| -> (bool, u8, u64, bool, bool, std::cmp::Reverse<FactId>) {
            let fact = by_id[&id];
            let basis = &seen[&id].basis;
            let held = basis.role(fact.target);
            let reducing = match fact.action {
                Action::Remove | Action::Leave | Action::ConfirmOwnership(_) => true,
                Action::SetRole(role) => held.is_some_and(|h| role < h),
                _ => false,
            };
            let lawful = seen[&id].lawful;
            if live(id) {
                (
                    lawful,
                    2,
                    basis.transfers,
                    matches!(fact.action, Action::ConfirmOwnership(_)),
                    reducing,
                    std::cmp::Reverse(id),
                )
            } else {
                let manager = matches!(basis.role(fact.issuer), Some(Role::Admin | Role::Owner));
                (
                    lawful,
                    manager as u8,
                    0,
                    false,
                    reducing,
                    std::cmp::Reverse(id),
                )
            }
        };
        // The causal order placing the highest-priority fact as early as
        // possible, then the next: built from the end, each time placing last
        // the lowest-priority fact that nothing still unplaced must follow.
        let build = |with_behind: bool| -> Option<Vec<Fact>> {
            let mut unplaced: BTreeSet<FactId> = facts.iter().map(|f| f.id).collect();
            let mut reversed = Vec::new();
            while !unplaced.is_empty() {
                let last = unplaced
                    .iter()
                    .copied()
                    .filter(|candidate| {
                        !unplaced.iter().any(|other| {
                            by_id[other].dependencies.contains(candidate)
                                || (with_behind && behind.contains(&(*candidate, *other)))
                        })
                    })
                    .min_by_key(|id| class(*id))?;
                unplaced.remove(&last);
                reversed.push(by_id[&last].clone());
            }
            reversed.reverse();
            Some(reversed)
        };
        let order = build(true).or_else(|| build(false)).unwrap();

        let mut cut = Cut {
            members: initial.clone(),
            ..Cut::default()
        };
        let mut rivals_seen = 0;
        for fact in order {
            if !seen[&fact.id].lawful || withdrawn.contains(&fact.id) {
                continue;
            }
            if claims.contains(&fact.id) {
                // "While disputed there is no acting Owner", from the moment every
                // rival Confirm stands.
                rivals_seen += 1;
                if rivals_seen == claims.len() {
                    let owner = disputed.unwrap();
                    let member = cut.members.get_mut(&owner).unwrap();
                    member.role = Some(FORMER_OWNER_BECOMES);
                    member.predecessor = Some(fact.id);
                }
                continue;
            }
            if fact.action == Action::YieldOwnership {
                cut.applied.insert(fact.id);
                continue;
            }
            if lawful(&cut, &fact) {
                transition(&mut cut, &fact);
                cut.applied.insert(fact.id);
            }
        }
        cut
    };
    let mut sighted: BTreeSet<FactId> = facts.iter().map(|f| f.id).filter(|id| live(*id)).collect();
    let mut cut = loop {
        let cut = run(&sighted);
        let narrowed: BTreeSet<FactId> = sighted.intersection(&cut.applied).copied().collect();
        if narrowed == sighted {
            break cut;
        }
        sighted = narrowed;
    };
    cut.disputed = disputed;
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
    assert_eq!(projection.owner(), cut.owner(), "facts: {facts:?}");
    assert_eq!(
        projection.dispute.as_ref().map(|dispute| (
            dispute.owner,
            dispute.claimants.clone(),
            dispute.claims.clone()
        )),
        cut.disputed
            .map(|owner| (owner, cut.claimants.clone(), cut.claims.clone())),
        "facts: {facts:?}"
    );
}

/// What P1 and P5 compare: memberships, the Owner or dispute, and
/// invitation eligibility.
fn state(projection: &Projection) -> (Members, Option<Profile>, Option<BTreeSet<Profile>>, String) {
    (
        projection.members.clone(),
        projection.owner(),
        projection.dispute.as_ref().map(|d| d.claimants.clone()),
        format!("{:?}", projection.redeemable(I)),
    )
}

/// The facts with `removed` taken out, each remaining fact's dependency on
/// it replaced by its own dependencies, so every other causal relation holds.
fn without(facts: &[Fact], removed: FactId) -> Vec<Fact> {
    let gone = facts
        .iter()
        .find(|f| f.id == removed)
        .unwrap()
        .dependencies
        .clone();
    facts
        .iter()
        .filter(|f| f.id != removed)
        .map(|f| {
            let mut f = f.clone();
            if f.dependencies.remove(&removed) {
                f.dependencies.extend(gone.iter().copied());
            }
            f
        })
        .collect()
}

/// The safety properties P1 to P4, checked on the reducer's own output and
/// independent of either implementation's structure.
fn check_properties(model: &Model, facts: &[Fact], projection: &Projection) {
    let find = |id: &FactId| facts.iter().find(|fact| fact.id == *id).unwrap();
    let basis = |fact: &Fact| spec(model.initial(), &ancestor_facts(facts, fact));
    let concurrent = |a: &Fact, b: &Fact| {
        a.id != b.id && !past(facts, a).contains(&b.id) && !past(facts, b).contains(&a.id)
    };
    let applied = applied(projection);
    let claims = projection
        .dispute
        .as_ref()
        .map(|d| d.claims.clone())
        .unwrap_or_default();

    // P2: walking the reducer's order, a role rises only through an applied
    // fact whose issuer may then give it, and the Owner changes only by an
    // applied Confirm of the Owner of that moment.
    let mut cut = Cut {
        members: model.initial().clone(),
        ..Cut::default()
    };
    let mut rivals_seen = 0;
    let mut standing_at: BTreeMap<FactId, Option<Role>> = BTreeMap::new();
    for id in &projection.order {
        let fact = find(id);
        if claims.contains(id) {
            rivals_seen += 1;
            if rivals_seen == claims.len() {
                let owner = projection.dispute.as_ref().unwrap().owner;
                cut.members.get_mut(&owner).unwrap().role = Some(FORMER_OWNER_BECOMES);
                cut.members.get_mut(&owner).unwrap().predecessor = Some(*id);
            }
        }
        if !applied.contains(id) {
            continue;
        }
        standing_at.insert(*id, cut.role(fact.issuer));
        let before = cut.clone();
        assert!(lawful(&basis(fact), fact), "unauthorized basis: {fact:?}");
        if fact.action != Action::YieldOwnership {
            assert!(lawful(&cut, fact), "unauthorized current state: {fact:?}");
            transition(&mut cut, fact);
        }
        for (profile, member) in &cut.members {
            let old = before.role(*profile);
            if member.role > old || (member.role.is_some() && old.is_none()) {
                let new = member.role.unwrap();
                if new == Role::Owner {
                    assert!(
                        matches!(fact.action, Action::ConfirmOwnership(_))
                            && before.holder() == Some(fact.issuer),
                        "ownership moved without a Confirm by the Owner: {fact:?}"
                    );
                } else {
                    let issuer = before.role(fact.issuer).expect("active issuer");
                    assert!(reach(issuer).contains(&new), "escalation by {fact:?}");
                }
            }
        }
        if before.holder() != cut.holder() {
            assert!(matches!(fact.action, Action::ConfirmOwnership(_)));
        }
    }
    assert_eq!(cut.members, projection.members);

    // P3: no applied removal or demotion whose issuer could not manage the
    // target's highest role among the applied facts concurrent with it.
    for e in applied.iter().map(find) {
        let lowers = match e.action {
            Action::Remove => true,
            Action::SetRole(role) => basis(e).role(e.target).is_some_and(|held| role < held),
            _ => false,
        };
        if !lowers {
            continue;
        }
        let issuer = standing_at[&e.id].expect("active issuer");
        for p in applied.iter().map(find).filter(|p| concurrent(e, p)) {
            let raised = match p.action {
                Action::SetRole(role) if p.target == e.target => Some(role),
                Action::ConfirmOwnership(acceptance) if find(&acceptance).issuer == e.target => {
                    Some(Role::Owner)
                }
                _ => None,
            };
            if let Some(raised) = raised {
                assert!(
                    reach(issuer).contains(&raised),
                    "{e:?} applied against the concurrent {p:?}"
                );
            }
        }
    }

    // P4: exactly one Owner, or a dispute naming at least two claimants who
    // are members, and then no Owner-level fact applied that no claim saw.
    match &projection.dispute {
        None => {
            let holders = projection
                .members
                .values()
                .filter(|m| m.role == Some(Role::Owner))
                .count();
            assert_eq!(holders, 1, "exactly one Owner");
            assert_eq!(
                applied
                    .iter()
                    .filter(|id| matches!(find(id).action, Action::ConfirmOwnership(_)))
                    .count() as u64,
                projection.transfers
            );
        }
        Some(dispute) => {
            assert!(dispute.claimants.len() >= 2);
            assert!(
                projection
                    .members
                    .values()
                    .all(|m| m.role != Some(Role::Owner))
            );
            for claimant in &dispute.claimants {
                assert!(
                    projection
                        .members
                        .get(claimant)
                        .is_some_and(|m| m.role.is_some())
                );
            }
            for f in applied.iter().map(find) {
                if owner_level(f.action, basis(f).role(f.target)) {
                    assert!(
                        dispute
                            .claims
                            .iter()
                            .any(|c| past(facts, find(c)).contains(&f.id)),
                        "Owner-level fact applied during the dispute: {f:?}"
                    );
                }
            }
        }
    }

    // P1: a fact that did not apply has no effect at all. Removing it
    // together with its descendants changes nothing: compared as the history
    // without its descendants, with and without the fact, whenever the fact
    // does not apply there either. Rival Confirms count as applied, both
    // while the dispute is open (they are the dispute) and once a Yield
    // withdrew them (they opened the dispute it resolved).
    for fact in facts {
        let descendants: BTreeSet<FactId> = facts
            .iter()
            .filter(|other| past(facts, other).contains(&fact.id))
            .map(|other| other.id)
            .collect();
        let context: Vec<Fact> = facts
            .iter()
            .filter(|other| !descendants.contains(&other.id))
            .cloned()
            .collect();
        let with = model.project(&context).unwrap();
        let disputed = with
            .dispute
            .as_ref()
            .is_some_and(|d| d.claims.contains(&fact.id));
        if disputed
            || matches!(
                with.outcomes[&fact.id],
                Outcome::Applied
                    | Outcome::PendingDependencies(_)
                    | Outcome::MalformedCausalCycle
                    | Outcome::RejectedAtProjection(Refusal::Yielded)
            )
        {
            continue;
        }
        let rest = without(&context, fact.id);
        let without_it = model.project(&rest).unwrap();
        assert_eq!(
            state(&without_it),
            state(&with),
            "non-applied {:?} had an effect: {context:?}",
            fact.id
        );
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

/// For histories too large to permute: the specification, the properties,
/// and a fixed sample of arrival orders and prefixes.
fn verify_once(model: &Model, facts: &[Fact]) -> Projection {
    let projection = model.project(facts).unwrap();
    matches_spec(&projection, &spec(model.initial(), facts), facts);
    check_properties(model, facts, &projection);
    let mut arrival = facts.to_vec();
    for turn in 0..facts.len() {
        arrival.rotate_left(1);
        if turn % 2 == 1 {
            arrival.reverse();
        }
        assert_eq!(projection, model.project(&arrival).unwrap());
        verify_partial(model, &arrival[..facts.len() / 2 + 1]);
    }
    projection
}

fn verify_partial(model: &Model, known: &[Fact]) {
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
fn role(projection: &Projection, who: Profile) -> Option<Role> {
    projection.members.get(&who).and_then(|m| m.role)
}
const VOID: Outcome = Outcome::RejectedAtProjection(Refusal::OutsideRemovalLine);
const SUSPENDED: Outcome = Outcome::RejectedAtProjection(Refusal::OwnershipDisputed);

// ---------------------------------------------------------------------------
// The rules.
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
            assert_eq!(
                can_cancel_invitation(issuer, other),
                reach(issuer).contains(&other)
            );
        }
        assert!(!can_offer_role(issuer, Role::Owner), "nobody offers Owner");
    }
    assert_eq!(former_owner_role(), FORMER_OWNER_BECOMES);
    assert!(ownership_recipient_must_be_member());
    assert!(owner_sight_spans_devices());
    for action in [
        Action::SetAppearance,
        Action::OfferOwnership(Generation::Initial),
        Action::ConfirmOwnership(FactId(1)),
        Action::Grant(Role::Admin),
    ] {
        assert!(dispute_suspends(action, None) || dispute_suspends(action, Some(Role::Admin)));
    }
    assert!(!dispute_suspends(Action::Grant(Role::Editor), None));
    assert!(!dispute_suspends(Action::Remove, Some(Role::Editor)));
    assert!(dispute_suspends(Action::Remove, Some(Role::Admin)));
    assert!(!dispute_suspends(Action::Leave, Some(Role::Editor)));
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
}

#[test]
fn nobody_creates_touches_or_replaces_the_owner_except_by_transfer() {
    let model = team(Role::Admin, Role::Editor);
    for action in [
        Action::Remove,
        Action::SetRole(Role::Admin),
        Action::SetRole(Role::Owner),
    ] {
        for issuer in [A, B, C] {
            let result = verify(&model, &[fact(1, issuer, A, action)]);
            assert_eq!(
                outcome(&result, 1),
                Outcome::RejectedAtBasis(Refusal::OwnerProtected)
            );
        }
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
    for action in [Action::SetRole(Role::Editor), Action::Remove] {
        assert_eq!(
            outcome(&verify(&model, &[fact(1, A, B, action)]), 1),
            Outcome::Applied
        );
    }
    for action in [Action::SetRole(Role::Viewer), Action::Remove] {
        assert_eq!(
            outcome(&verify(&model, &[fact(1, B, D, action)]), 1),
            Outcome::Applied
        );
    }
    for (target, action) in [
        (C, Action::Remove),
        (C, Action::SetRole(Role::Editor)),
        (D, Action::SetRole(Role::Admin)),
        (E, Action::Grant(Role::Admin)),
    ] {
        let result = verify(&model, &[fact(1, B, target, action)]);
        assert_eq!(
            outcome(&result, 1),
            Outcome::RejectedAtBasis(Refusal::NotPermitted)
        );
    }
    let result = verify(&model, &[fact(1, B, B, Action::SetAppearance)]);
    assert_eq!(
        outcome(&result, 1),
        Outcome::RejectedAtBasis(Refusal::NotPermitted)
    );
}

#[test]
fn an_admins_forged_fact_concurrent_with_its_own_removal_never_applies() {
    let model = team(Role::Admin, Role::Editor);
    for (forged, removal) in [(10, 20), (20, 10)] {
        for action in [
            Action::Remove,
            Action::SetRole(Role::Viewer),
            Action::Issue(I, Role::Editor),
        ] {
            let target = if matches!(action, Action::Issue(..)) {
                B
            } else {
                C
            };
            let result = verify(
                &model,
                &[
                    fact(removal, A, B, Action::Remove),
                    fact(forged, B, target, action),
                ],
            );
            assert_eq!(outcome(&result, forged), VOID, "{action:?}");
            assert_eq!(role(&result, C), Some(Role::Editor));
        }
        // Seen by the removing fact: inside the line.
        let result = verify(
            &model,
            &[
                fact(forged, B, C, Action::Remove),
                on(fact(removal, A, B, Action::Remove), &[forged]),
            ],
        );
        assert_eq!(outcome(&result, forged), Outcome::Applied);
    }
    // The member's own concurrent Leave does not let its forgery survive.
    let result = verify(
        &model,
        &[
            fact(20, A, B, Action::Remove),
            fact(10, B, C, Action::Remove),
            on(fact(5, B, B, Action::Leave), &[10]),
        ],
    );
    assert_eq!(role(&result, C), Some(Role::Editor));
    assert_eq!(role(&result, B), None);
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
    assert_eq!(outcome(&result, 10), VOID);
    let result = verify(&model, &[demote.clone(), fact(10, B, B, Action::Leave)]);
    assert_eq!(role(&result, B), None);
    let promote = after(
        fact(30, A, B, Action::SetRole(Role::Admin)),
        &[20],
        Some(20),
    );
    let later = on(fact(40, B, C, Action::SetRole(Role::Viewer)), &[30]);
    let result = verify(
        &model,
        &[demote, promote, later, fact(5, B, C, Action::Remove)],
    );
    assert_eq!(outcome(&result, 40), Outcome::Applied);
    assert_eq!(outcome(&result, 5), VOID);
}

#[test]
fn r1_an_admin_never_overrides_the_owners_concurrent_promotion() {
    let model = Model::new([
        (A, Role::Owner),
        (B, Role::Editor),
        (C, Role::Admin),
        (D, Role::Admin),
    ])
    .unwrap();
    for id in [5, 50] {
        for action in [Action::Remove, Action::SetRole(Role::Viewer)] {
            let result = verify(
                &model,
                &[
                    fact(10, A, B, Action::SetRole(Role::Admin)),
                    fact(id, C, B, action),
                ],
            );
            assert_eq!(role(&result, B), Some(Role::Admin), "{action:?} id {id}");
            assert_ne!(outcome(&result, id), Outcome::Applied);
        }
    }
    // Between equals, reductions first still decides: two Admins on an Editor.
    let model = Model::new([
        (A, Role::Owner),
        (B, Role::Editor),
        (C, Role::Admin),
        (D, Role::Admin),
    ])
    .unwrap();
    for (first, second) in [(10, 20), (20, 10)] {
        let result = verify(
            &model,
            &[
                fact(first, C, B, Action::Remove),
                fact(second, D, B, Action::SetRole(Role::Viewer)),
            ],
        );
        assert_eq!(role(&result, B).is_none(), first < second);
    }
}

#[test]
fn r5_work_the_owner_built_on_from_another_device_survives_the_removal() {
    let model = team(Role::Admin, Role::Viewer);
    let gd = Generation::Granted(FactId(1));
    let ratified = [
        grant(1, B, D, Role::Editor, &[]),
        on(
            Fact {
                expected: Some(Expected {
                    generation: gd,
                    predecessor: Some(FactId(1)),
                }),
                ..fact(2, A, D, Action::SetRole(Role::Viewer))
            },
            &[1],
        ),
        fact(3, A, B, Action::Remove),
    ];
    let result = verify(&model, &ratified);
    assert_eq!(outcome(&result, 1), Outcome::Applied);
    assert_eq!(role(&result, D), Some(Role::Viewer));
    // An Owner fact after the removal ratifies nothing: a later sync cannot
    // bless a forgery.
    let result = verify(
        &model,
        &[
            grant(1, B, D, Role::Editor, &[]),
            fact(3, A, B, Action::Remove),
            on(fact(4, A, A, Action::SetAppearance), &[1, 3]),
        ],
    );
    assert_eq!(outcome(&result, 1), VOID);
    assert_eq!(role(&result, D), None);
}

#[test]
fn r6_an_admin_cancels_only_invitations_it_could_itself_offer() {
    let model = team(Role::Admin, Role::Editor);
    for (offered, cancels) in [(Role::Editor, true), (Role::Admin, false)] {
        let issue = fact(1, A, A, Action::Issue(I, offered));
        let result = verify(
            &model,
            &[issue.clone(), on(fact(2, B, B, Action::Cancel(I)), &[1])],
        );
        assert_eq!(
            outcome(&result, 2) == Outcome::Applied,
            cancels,
            "{offered:?}"
        );
        // The Owner cancels any.
        let result = verify(&model, &[issue, on(fact(2, A, A, Action::Cancel(I)), &[1])]);
        assert_eq!(outcome(&result, 2), Outcome::Applied);
    }
    // A Cancel that has not seen the Issue is not applied.
    let result = verify(
        &model,
        &[
            fact(1, A, A, Action::Issue(I, Role::Editor)),
            fact(2, B, B, Action::Cancel(I)),
        ],
    );
    assert_eq!(
        outcome(&result, 2),
        Outcome::RejectedAtBasis(Refusal::InvitationUnknown)
    );
    assert_eq!(result.redeemable(I), Ok(FactId(1)));
}

#[test]
fn removal_closes_generation_and_regrant_never_resurrects_old_authority() {
    let model = team(Role::Admin, Role::Editor);
    let remove = fact(10, A, B, Action::Remove);
    let regrant = after(fact(20, A, B, Action::Grant(Role::Admin)), &[10], Some(10));
    let stale = on(fact(30, B, C, Action::SetRole(Role::Viewer)), &[20]);
    let current = with_generation(stale.clone(), Generation::Granted(FactId(20)));
    let result = verify(&model, &[remove.clone(), regrant.clone(), stale]);
    assert_eq!(
        outcome(&result, 30),
        Outcome::RejectedAtBasis(Refusal::IssuerGeneration)
    );
    let result = verify(&model, &[remove.clone(), regrant.clone(), current]);
    assert_eq!(role(&result, C), Some(Role::Viewer));
    // Acting from the closed generation, backdated: never applied.
    let result = verify(
        &model,
        &[
            remove,
            regrant,
            fact(30, B, C, Action::SetRole(Role::Viewer)),
        ],
    );
    assert_ne!(outcome(&result, 30), Outcome::Applied);
    assert_eq!(role(&result, C), Some(Role::Editor));
}

#[test]
fn missing_ancestors_cycles_duplicates_and_late_branches() {
    let model = team(Role::Editor, Role::Viewer);
    let promote = fact(10, A, B, Action::SetRole(Role::Admin));
    let child = on(fact(20, B, C, Action::SetRole(Role::Editor)), &[10]);
    let pending = model.project(std::slice::from_ref(&child)).unwrap();
    assert_eq!(pending.members, *model.initial());
    assert_eq!(
        outcome(&pending, 20),
        Outcome::PendingDependencies([FactId(10)].into())
    );
    verify(&model, &[promote, child]);
    let facts = [
        after(fact(1, A, B, Action::Remove), &[2, 99], None),
        after(fact(2, A, C, Action::Remove), &[1], None),
    ];
    let result = model.project(&facts).unwrap();
    assert!(
        result
            .outcomes
            .values()
            .all(|o| *o == Outcome::MalformedCausalCycle)
    );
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

// ---------------------------------------------------------------------------
// R3: transfer is Offer, Accept, Confirm.
// ---------------------------------------------------------------------------

#[test]
fn r3_ownership_moves_when_the_owners_confirm_applies_and_only_then() {
    let model = team(Role::Editor, Role::Admin);
    let [o, a, c] = transfer(1, B, &[]);
    let result = verify(&model, &[o.clone(), a.clone()]);
    assert_eq!(result.owner(), Some(A), "an acceptance alone gives nothing");
    let result = verify(&model, &[o.clone(), a.clone(), c.clone()]);
    assert_eq!(result.owner(), Some(B));
    assert_eq!(role(&result, A), Some(Role::Admin));
    assert_eq!(result.transfers, 1);
    // Only the Owner confirms, only an acceptance in its closure.
    for refused in [
        confirm_by(3, B, 2, &[2]),
        confirm_by(3, C, 2, &[2]),
        confirm(3, 2, &[1]),
    ] {
        let result = verify(&model, &[o.clone(), a.clone(), refused]);
        assert_eq!(result.owner(), Some(A));
    }
}

#[test]
fn r3_before_the_confirm_the_owner_may_withdraw_remove_or_demote() {
    let model = team(Role::Editor, Role::Admin);
    let [o, a, _] = transfer(1, B, &[]);
    let withdrawn = withdraw(4, A, 1, &[2]);
    let result = verify(
        &model,
        &[o.clone(), a.clone(), withdrawn, confirm(3, 2, &[4])],
    );
    assert_eq!(result.owner(), Some(A));
    let removed = after(fact(4, A, B, Action::Remove), &[2], None);
    let result = verify(
        &model,
        &[o.clone(), a.clone(), removed, confirm(3, 2, &[4])],
    );
    assert_eq!(result.owner(), Some(A));
    assert_eq!(role(&result, B), None);
    // A demotion does not stop a Confirm that saw it.
    let demoted = after(fact(4, A, B, Action::SetRole(Role::Viewer)), &[2], None);
    let result = verify(&model, &[o, a, demoted, confirm(3, 2, &[4])]);
    assert_eq!(result.owner(), Some(B));
}

#[test]
fn r3_the_confirm_is_the_former_owners_own_line() {
    let model = team(Role::Editor, Role::Admin);
    let base = transfer(1, B, &[]).to_vec();
    for (action, target, voided) in [
        (Action::WithdrawOwnership(FactId(1)), A, true),
        (Action::Remove, B, true),
        (Action::SetRole(Role::Viewer), B, true),
        (Action::Remove, C, true),
        (Action::SetAppearance, A, true),
        (Action::Grant(Role::Admin), D, true),
        (Action::Grant(Role::Editor), D, false),
    ] {
        let mut facts = base.clone();
        facts.push(on(fact(4, A, target, action), &[1]));
        let result = verify(&model, &facts);
        assert_eq!(result.owner(), Some(B), "{action:?}");
        assert_eq!(
            outcome(&result, 4) != Outcome::Applied,
            voided,
            "{action:?}"
        );
    }
    // Anyone else's concurrent removal of the recipient acts on the Owner.
    let mut facts = base.clone();
    facts.push(fact(4, C, B, Action::Remove));
    let result = verify(&model, &facts);
    assert_eq!(result.owner(), Some(B));
    // The recipient's own concurrent Leave is void; one the Confirm saw stops it.
    let mut facts = base.clone();
    facts.push(fact(4, B, B, Action::Leave));
    assert_eq!(verify(&model, &facts).owner(), Some(B));
    let result = verify(
        &model,
        &[
            offer(1, B, &[]),
            accept(2, B, 1, &[1]),
            on(fact(4, B, B, Action::Leave), &[2]),
            confirm(3, 2, &[4]),
        ],
    );
    assert_eq!(result.owner(), Some(A));
}

#[test]
fn successive_tenures_and_lapsed_offers() {
    let model = team(Role::Editor, Role::Viewer);
    let facts = [
        offer(1, B, &[]),
        offer(2, C, &[]),
        accept(3, B, 1, &[1]),
        accept(4, C, 2, &[2]),
        confirm(5, 3, &[3, 4]),
        on(confirm(6, 4, &[]), &[5]),
    ];
    let result = verify_once(&model, &facts);
    assert_eq!(result.owner(), Some(B));
    assert_ne!(outcome(&result, 6), Outcome::Applied);
    let facts = [
        offer(1, B, &[]),
        accept(2, B, 1, &[1]),
        confirm(3, 2, &[2]),
        offer_by(4, B, C, &[3]),
        accept(5, C, 4, &[4]),
        confirm_by(6, B, 5, &[5]),
    ];
    let result = verify_once(&model, &facts);
    assert_eq!(result.owner(), Some(C));
    assert_eq!(result.transfers, 2);
}

// ---------------------------------------------------------------------------
// R4: the one remaining conflict.
// ---------------------------------------------------------------------------

fn double_transfer() -> Vec<Fact> {
    vec![
        offer(1, B, &[]),
        offer(2, C, &[]),
        accept(3, B, 1, &[1]),
        accept(4, C, 2, &[2]),
        confirm(5, 3, &[3]),
        confirm(6, 4, &[4]),
    ]
}

#[test]
fn r4_two_concurrent_confirms_are_a_dispute_with_no_acting_owner() {
    let model = Model::new([
        (A, Role::Owner),
        (B, Role::Editor),
        (C, Role::Viewer),
        (D, Role::Admin),
    ])
    .unwrap();
    let result = verify_once(&model, &double_transfer());
    let dispute = result.dispute.clone().unwrap();
    assert_eq!(dispute.claimants, [B, C].into());
    assert_eq!(dispute.owner, A);
    assert_eq!(result.owner(), None);
    assert_eq!(role(&result, A), Some(Role::Admin));
    for id in [5, 6] {
        assert_eq!(outcome(&result, id), SUSPENDED);
    }
    // Only Owner-level authority is suspended: an Admin keeps managing, the
    // former Owner too within Admin, a member may Leave; a claimant's
    // Owner-level act waits.
    for (extra, applies) in [
        (grant(7, D, E, Role::Editor, &[5, 6]), true),
        (grant(7, D, E, Role::Editor, &[]), true),
        (grant(7, A, E, Role::Editor, &[5, 6]), true),
        (grant(7, A, E, Role::Admin, &[5, 6]), false),
        (on(fact(7, D, D, Action::Leave), &[5, 6]), true),
        (on(fact(7, B, B, Action::SetAppearance), &[5]), false),
        (on(fact(7, B, D, Action::Remove), &[5]), false),
    ] {
        let mut facts = double_transfer();
        facts.push(extra.clone());
        let result = verify_once(&model, &facts);
        assert!(result.dispute.is_some());
        assert_eq!(
            outcome(&result, 7) == Outcome::Applied,
            applies,
            "{extra:?}"
        );
    }
}

#[test]
fn r4_a_yield_resolves_and_the_winners_suspended_owner_acts_apply() {
    let model = Model::new([
        (A, Role::Owner),
        (B, Role::Editor),
        (C, Role::Viewer),
        (D, Role::Admin),
    ])
    .unwrap();
    let mut facts = double_transfer();
    facts.push(on(fact(7, C, D, Action::Remove), &[6]));
    facts.push(yields(8, B, &[5, 6]));
    let result = verify_once(&model, &facts);
    assert_eq!(result.owner(), Some(C));
    assert_eq!(role(&result, D), None, "C's suspended removal applied");
    assert_eq!(
        role(&result, B),
        Some(Role::Editor),
        "the yielder keeps its role"
    );
    assert_eq!(role(&result, A), Some(Role::Admin));
    assert_eq!(
        outcome(&result, 5),
        Outcome::RejectedAtProjection(Refusal::Yielded)
    );
    // Every claimant yields: no transfer; A is the Owner again and the
    // claimants' suspended acts never apply.
    let mut facts = double_transfer();
    facts.push(on(fact(7, C, D, Action::Remove), &[6]));
    facts.push(yields(8, B, &[5, 6]));
    facts.push(yields(9, C, &[5, 6]));
    let result = verify_once(&model, &facts);
    assert_eq!(result.owner(), Some(A));
    assert_eq!(role(&result, D), Some(Role::Admin));
    assert_eq!(result.transfers, 0);
}

#[test]
fn r4_a_dispute_keeps_an_admins_editor_invitation_working_and_stops_owner_level_ones() {
    let model = Model::new([
        (A, Role::Owner),
        (B, Role::Editor),
        (C, Role::Viewer),
        (D, Role::Admin),
    ])
    .unwrap();
    for (issuer, offered, works) in [
        (D, Role::Editor, true),
        (A, Role::Admin, false),
        (A, Role::Editor, true),
    ] {
        let mut facts = double_transfer();
        facts.push(fact(9, issuer, issuer, Action::Issue(I, offered)));
        let result = verify_once(&model, &facts);
        assert_eq!(
            result.redeemable(I).is_ok(),
            works,
            "{issuer:?} {offered:?}"
        );
    }
}

// ---------------------------------------------------------------------------
// The reviewer's nineteen attack histories, under the new rules.
// ---------------------------------------------------------------------------

/// T1: the removed former Owner backdates Remove(new Owner) and management;
/// fails: its Confirm ended its Owner authority and the removal its Admin one.
#[test]
fn attack_t1_removed_former_owner_cannot_freeze_or_annul_the_new_owner() {
    let model = team(Role::Editor, Role::Admin);
    let mut facts = transfer(1, B, &[]).to_vec();
    facts.extend([
        after(fact(4, B, A, Action::Remove), &[3], Some(3)),
        grant(5, B, D, Role::Editor, &[4]),
        after(fact(6, B, C, Action::SetRole(Role::Editor)), &[5], None),
        on(fact(7, A, B, Action::Remove), &[1]),
        on(fact(8, A, C, Action::SetRole(Role::Viewer)), &[1]),
        grant(9, A, E, Role::Editor, &[1]),
    ]);
    let result = verify_once(&model, &facts);
    assert_eq!(result.owner(), Some(B));
    assert!(result.dispute.is_none());
    assert_eq!(role(&result, A), None);
    assert_eq!(role(&result, D), Some(Role::Editor));
    assert_eq!(role(&result, C), Some(Role::Editor));
    assert_eq!(role(&result, E), None);
    for id in [7, 8, 9] {
        assert_ne!(outcome(&result, id), Outcome::Applied);
    }
}

/// A backdated puppet: Grant, Offer, Accept and Confirm, depending on
/// nothing the transfer to B produced.
fn puppet() -> Vec<Fact> {
    let generation = Generation::Granted(FactId(10));
    vec![
        grant(10, A, S, Role::Viewer, &[]),
        on(fact(11, A, S, Action::OfferOwnership(generation)), &[10]),
        with_generation(accept(12, S, 11, &[11]), generation),
        confirm(13, 12, &[12]),
    ]
}

/// T2: the removed former Owner mints a puppet with a backdated Grant, Offer,
/// Accept and Confirm; fails: the Grant is void against the removal, so the
/// puppet is no member in the new Owner's world and not a claimant.
#[test]
fn attack_t2_a_removed_former_owners_puppet_is_not_a_claimant() {
    let model = team(Role::Editor, Role::Viewer);
    let mut facts = transfer(1, B, &[]).to_vec();
    facts.push(after(fact(4, B, A, Action::Remove), &[3], Some(3)));
    facts.extend(puppet());
    let result = verify_once(&model, &facts);
    assert_eq!(result.owner(), Some(B));
    assert!(result.dispute.is_none());
    assert_eq!(role(&result, S), None);
    assert_ne!(outcome(&result, 13), Outcome::Applied);
}

/// T2b: the same puppet while the former Owner is still Admin; still a
/// dispute: a second backdated Confirm to a member it controls cannot be
/// prevented in the model. The puppet gains nothing by yielding.
#[test]
fn attack_t2b_an_unremoved_former_owners_puppet_opens_a_dispute_but_gains_nothing_by_yielding() {
    let model = team(Role::Editor, Role::Viewer);
    let mut facts = transfer(1, B, &[]).to_vec();
    facts.extend(puppet());
    let result = verify_once(&model, &facts);
    assert_eq!(result.dispute.as_ref().unwrap().claimants, [B, S].into());
    assert_eq!(result.owner(), None);
    facts.push(with_generation(
        yields(14, S, &[3, 13]),
        Generation::Granted(FactId(10)),
    ));
    let result = verify_once(&model, &facts);
    assert_eq!(result.owner(), Some(B));
    assert_eq!(role(&result, S), Some(Role::Viewer), "no Admin by losing");
    assert_eq!(role(&result, A), Some(Role::Admin));
}

/// T3: B accepts an offer withdrawn long ago; fails: an acceptance gives
/// nothing and only the Owner's Confirm moves ownership.
#[test]
fn attack_t3_a_withdrawn_offer_is_dead() {
    let model = team(Role::Editor, Role::Admin);
    let facts = [
        offer(1, B, &[]),
        withdraw(2, A, 1, &[1]),
        after(fact(3, A, C, Action::SetRole(Role::Editor)), &[2], None),
        on(fact(4, A, A, Action::SetAppearance), &[3]),
        grant(5, A, D, Role::Admin, &[4]),
        accept(6, B, 1, &[1]),
    ];
    let result = verify_once(&model, &facts);
    assert_eq!(result.owner(), Some(A));
    assert_eq!(role(&result, C), Some(Role::Editor));
    assert_eq!(role(&result, D), Some(Role::Admin));
    for id in [2, 3, 4, 5] {
        assert_eq!(outcome(&result, id), Outcome::Applied);
    }
}

/// T4: a removed member holding a withdrawn offer accepts; fails: inert.
#[test]
fn attack_t4_a_removed_member_with_an_old_offer_changes_nothing() {
    let model = team(Role::Editor, Role::Viewer);
    let facts = [
        offer(1, B, &[]),
        withdraw(2, A, 1, &[1]),
        after(fact(3, A, B, Action::Remove), &[2], None),
        grant(4, A, D, Role::Editor, &[3]),
        accept(5, B, 1, &[1]),
    ];
    let result = verify(&model, &facts);
    assert_eq!(result.owner(), Some(A));
    assert_eq!(role(&result, B), None);
    assert_eq!(role(&result, D), Some(Role::Editor));
}

/// T5: a long-removed Admin backdates a removal of the recipient; fails: it
/// is replayed after its own removal, and it would act on the Owner anyway.
#[test]
fn attack_t5_a_removed_admin_cannot_undo_a_later_transfer() {
    let model = team(Role::Editor, Role::Admin);
    let facts = [
        fact(1, A, C, Action::Remove),
        offer(2, B, &[1]),
        accept(3, B, 2, &[2]),
        confirm(4, 3, &[3]),
        grant(5, B, D, Role::Admin, &[4]),
        fact(6, C, B, Action::Remove),
    ];
    let result = verify_once(&model, &facts);
    assert_eq!(result.owner(), Some(B));
    assert_eq!(role(&result, D), Some(Role::Admin));
    assert_ne!(outcome(&result, 6), Outcome::Applied);
}

/// T6: an Admin the new Owner removed backdates a removal of the new Owner;
/// fails: void against its removal and against the Confirm.
#[test]
fn attack_t6_an_admin_removed_by_the_new_owner_cannot_revert_the_transfer() {
    let model = team(Role::Editor, Role::Admin);
    let mut facts = transfer(1, B, &[]).to_vec();
    facts.push(on(fact(4, B, C, Action::Remove), &[3]));
    facts.push(fact(5, C, B, Action::Remove));
    let result = verify(&model, &facts);
    assert_eq!(result.owner(), Some(B));
    assert_eq!(role(&result, C), None);
    assert_ne!(outcome(&result, 5), Outcome::Applied);
}

/// T7: a former Owner of an earlier tenure backdates a removal of a later
/// recipient; fails: that recipient is the Owner by an applied Confirm.
#[test]
fn attack_t7_an_earlier_former_owner_cannot_revert_a_later_transfer() {
    let model = team(Role::Editor, Role::Viewer);
    let mut facts = transfer(1, B, &[]).to_vec();
    facts.extend([
        offer_by(4, B, C, &[3]),
        accept(5, C, 4, &[4]),
        confirm_by(6, B, 5, &[5]),
        fact(7, A, C, Action::Remove),
    ]);
    let result = verify_once(&model, &facts);
    assert_eq!(result.owner(), Some(C));
    assert_eq!(outcome(&result, 7) == Outcome::Applied, false);
}

/// T7b: as T7 with the earlier former Owner removed; fails the same way.
#[test]
fn attack_t7b_a_removed_earlier_former_owner_cannot_revert_a_later_transfer() {
    let model = team(Role::Editor, Role::Viewer);
    let mut facts = transfer(1, B, &[]).to_vec();
    facts.extend([
        after(fact(4, B, A, Action::Remove), &[3], Some(3)),
        offer_by(5, B, C, &[4]),
        accept(6, C, 5, &[5]),
        confirm_by(7, B, 6, &[6]),
        fact(8, A, C, Action::Remove),
    ]);
    let result = verify_once(&model, &facts);
    assert_eq!(result.owner(), Some(C));
    assert_eq!(role(&result, A), None);
    assert_ne!(outcome(&result, 8), Outcome::Applied);
}

/// T8: a Viewer colluding with the former Owner tries to gain Admin by
/// yielding a forged claim; fails: without a second Confirm there is no
/// claim, and with one the Viewer stays a Viewer after yielding.
#[test]
fn attack_t8_a_viewer_gains_nothing_by_yielding_a_forged_claim() {
    let model = team(Role::Editor, Role::Viewer);
    let mut facts = transfer(1, B, &[]).to_vec();
    facts.extend([
        offer(4, C, &[]),
        accept(5, C, 4, &[4]),
        yields(6, C, &[3, 5]),
    ]);
    let result = verify_once(&model, &facts);
    assert_eq!(result.owner(), Some(B));
    assert_eq!(
        outcome(&result, 6),
        Outcome::RejectedAtBasis(Refusal::NotClaimant)
    );
    let mut facts = transfer(1, B, &[]).to_vec();
    facts.extend([
        offer(4, C, &[]),
        accept(5, C, 4, &[4]),
        confirm(6, 5, &[5]),
        yields(7, C, &[3, 6]),
    ]);
    let result = verify_once(&model, &facts);
    assert_eq!(result.owner(), Some(B));
    assert_eq!(role(&result, C), Some(Role::Viewer));
}

/// T9: one Owner device built on an Admin's grant, another removed the Admin;
/// fails no longer: work any concurrent Owner fact saw survives (R5).
#[test]
fn attack_t9_owner_endorsed_work_survives_another_devices_removal() {
    let model = team(Role::Admin, Role::Viewer);
    let gd = Generation::Granted(FactId(1));
    let named = |id, predecessor, deps: &[u64], role| {
        on(
            Fact {
                expected: Some(Expected {
                    generation: gd,
                    predecessor: Some(FactId(predecessor)),
                }),
                ..fact(id, A, D, Action::SetRole(role))
            },
            deps,
        )
    };
    let facts = [
        grant(1, B, D, Role::Editor, &[]),
        named(2, 1, &[1], Role::Viewer),
        fact(3, A, B, Action::Remove),
        named(4, 2, &[2, 3], Role::Editor),
    ];
    let result = verify(&model, &facts);
    assert_eq!(role(&result, D), Some(Role::Editor));
    assert_eq!(role(&result, B), None);
}

/// T10: a regranted member accepts with its closed generation's offer;
/// fails: inert, and the Owner's Confirm would see the closed generation.
#[test]
fn attack_t10_a_regranted_members_old_acceptance_is_dead() {
    let model = team(Role::Editor, Role::Viewer);
    let facts = [
        offer(1, B, &[]),
        after(fact(2, A, B, Action::Remove), &[1], None),
        after(fact(3, A, B, Action::Grant(Role::Viewer)), &[2], Some(2)),
        accept(4, B, 1, &[1]),
        confirm(5, 4, &[3, 4]),
    ];
    let result = verify_once(&model, &facts);
    assert_eq!(result.owner(), Some(A));
    assert!(result.dispute.is_none());
    assert_eq!(role(&result, B), Some(Role::Viewer));
    assert_ne!(outcome(&result, 5), Outcome::Applied);
}

/// T11: the new Owner backdates its own Leave to undo its tenure and revive
/// the former Owner's acts; fails: the Owner cannot Leave.
#[test]
fn attack_t11_the_new_owners_backdated_leave_undoes_nothing() {
    let model = team(Role::Editor, Role::Admin);
    let mut facts = transfer(1, B, &[]).to_vec();
    facts.extend([
        on(fact(4, B, C, Action::Remove), &[3]),
        on(fact(5, A, C, Action::SetRole(Role::Viewer)), &[1]),
        fact(6, B, B, Action::Leave),
    ]);
    let result = verify_once(&model, &facts);
    assert_eq!(result.owner(), Some(B));
    assert_eq!(role(&result, C), None);
    assert_ne!(outcome(&result, 5), Outcome::Applied);
    assert_ne!(outcome(&result, 6), Outcome::Applied);
}

/// T12: arrival order and prefixes on the attack histories converge.
#[test]
fn attack_t12_attack_histories_converge_in_every_sampled_order() {
    let model = team(Role::Editor, Role::Viewer);
    let mut facts = transfer(1, B, &[]).to_vec();
    facts.push(after(fact(4, B, A, Action::Remove), &[3], Some(3)));
    facts.extend(puppet());
    let reference = model.project(&facts).unwrap();
    for arrival in permutations(&facts).into_iter().step_by(97) {
        assert_eq!(reference, model.project(&arrival).unwrap());
    }
    // Before the puppet's Confirm arrives B removed A for good.
    let prefix = &facts[..7];
    let result = model.project(prefix).unwrap();
    assert_eq!(result.owner(), Some(B));
    assert_eq!(role(&result, S), None);
}

/// T13: a zombie acceptance tries to block every later transfer; fails: an
/// acceptance is inert and only Confirms compete.
#[test]
fn attack_t13_a_zombie_acceptance_blocks_nothing() {
    let model = team(Role::Editor, Role::Viewer);
    let mut facts = transfer(1, B, &[]).to_vec();
    facts.push(after(fact(4, B, A, Action::Remove), &[3], Some(3)));
    facts.extend(puppet().into_iter().take(3));
    facts.extend([
        offer_by(14, B, C, &[4]),
        accept(15, C, 14, &[14]),
        confirm_by(16, B, 15, &[15]),
    ]);
    let result = verify_once(&model, &facts);
    assert_eq!(result.owner(), Some(C));
    assert!(result.dispute.is_none());
}

/// T14: the former Owner's backdated offer to a member is meant to annul the
/// new Owner's work; fails without a second Confirm. With one it is the
/// unpreventable dispute, and only Owner-level authority is suspended.
#[test]
fn attack_t14_a_dispute_is_not_retroactive_below_owner_level() {
    let model = Model::new([
        (A, Role::Owner),
        (B, Role::Viewer),
        (C, Role::Editor),
        (D, Role::Admin),
    ])
    .unwrap();
    let mut facts = transfer(1, B, &[]).to_vec();
    facts.extend([
        grant(4, B, E, Role::Editor, &[3]),
        grant(5, D, S, Role::Viewer, &[3]),
        offer(6, C, &[]),
        accept(7, C, 6, &[6]),
    ]);
    let result = verify_once(&model, &facts);
    assert_eq!(result.owner(), Some(B));
    assert_eq!(role(&result, E), Some(Role::Editor));
    facts.push(confirm(8, 7, &[7]));
    let result = verify_once(&model, &facts);
    assert_eq!(result.dispute.as_ref().unwrap().claimants, [B, C].into());
    assert_eq!(
        role(&result, S),
        Some(Role::Viewer),
        "the Admin's grant stands"
    );
    assert_eq!(
        role(&result, C),
        Some(Role::Editor),
        "members keep their roles"
    );
    assert_eq!(outcome(&result, 4), SUSPENDED, "B's act as Owner waits");
}

/// T15: an Admin removes or demotes another Admin by naming a basis before
/// the Owner promoted it; fails: the Owner's promotion is replayed first.
#[test]
fn attack_t15_an_admin_cannot_remove_an_admin_promoted_concurrently() {
    let model = team(Role::Editor, Role::Admin);
    for id in [3, 99] {
        for action in [Action::Remove, Action::SetRole(Role::Viewer)] {
            let facts = [
                fact(1, A, B, Action::SetRole(Role::Admin)),
                grant(2, B, D, Role::Editor, &[1]),
                fact(id, C, B, action),
            ];
            let result = verify(&model, &facts);
            assert_eq!(role(&result, B), Some(Role::Admin));
            assert_eq!(role(&result, D), Some(Role::Editor));
            assert_ne!(outcome(&result, id), Outcome::Applied);
        }
    }
}

/// T16: the former Owner (still Admin) makes a puppet and confirms to it; the
/// dispute cannot be prevented in the model, and if B yields the puppet is
/// the Owner. Reported, not fixed: only a serializing Owner device or Koru
/// Cloud stops a second Confirm.
#[test]
fn attack_t16_an_unremoved_former_owners_puppet_takes_ownership_if_b_yields() {
    let model = team(Role::Editor, Role::Viewer);
    let mut facts = transfer(1, B, &[]).to_vec();
    facts.extend(puppet());
    facts.push(yields(14, B, &[3, 13]));
    let result = verify_once(&model, &facts);
    assert_eq!(result.owner(), Some(S));
}

/// T17: the Owner removes the recipient while it accepts, then both yield;
/// fails: without a Confirm there is no dispute and the removal stands.
#[test]
fn attack_t17_no_confirm_no_dispute_and_no_promotion() {
    let model = team(Role::Editor, Role::Viewer);
    let facts = [
        offer(1, B, &[]),
        accept(2, B, 1, &[1]),
        after(fact(3, A, B, Action::Remove), &[1], None),
        yields(4, A, &[2, 3]),
        yields(5, B, &[2, 3]),
    ];
    let result = verify(&model, &facts);
    assert_eq!(result.owner(), Some(A));
    assert_eq!(role(&result, B), None);
}

// ---------------------------------------------------------------------------
// Invitations under the new roles.
// ---------------------------------------------------------------------------

#[test]
fn invitation_issue_cancel_and_redemption_under_admins() {
    let model = team(Role::Admin, Role::Editor);
    // An Admin's Editor invitation; demotion blocks, re-promotion requalifies.
    let issue = fact(1, B, B, Action::Issue(I, Role::Editor));
    let demote = after(fact(2, A, B, Action::SetRole(Role::Editor)), &[1], None);
    let result = verify(&model, &[issue.clone(), demote.clone()]);
    assert_eq!(result.redeemable(I), Err(Refusal::NotPermitted));
    let promote = after(fact(3, A, B, Action::SetRole(Role::Admin)), &[2], Some(2));
    let result = verify(&model, &[issue.clone(), demote, promote]);
    assert_eq!(result.redeemable(I), Ok(FactId(1)));
    // Removal and regrant never requalify.
    let remove = after(fact(2, A, B, Action::Remove), &[1], None);
    let regrant = after(fact(3, A, B, Action::Grant(Role::Admin)), &[2], Some(2));
    let result = verify(&model, &[issue.clone(), remove, regrant]);
    assert_eq!(result.redeemable(I), Err(Refusal::IssuerGeneration));
    // An Admin may not offer Admin; an Editor may not issue.
    for (issuer, offered) in [(B, Role::Admin), (C, Role::Editor)] {
        let result = verify(
            &model,
            &[fact(1, issuer, issuer, Action::Issue(I, offered))],
        );
        assert_eq!(
            outcome(&result, 1),
            Outcome::RejectedAtBasis(Refusal::NotPermitted)
        );
    }
    // Conflicting definitions stay ineligible; Cancel is terminal.
    let result = verify(
        &model,
        &[issue.clone(), fact(2, A, A, Action::Issue(I, Role::Editor))],
    );
    assert_eq!(result.redeemable(I), Err(Refusal::InvitationConflict));
    let result = verify(&model, &[issue, on(fact(2, A, A, Action::Cancel(I)), &[1])]);
    assert_eq!(result.redeemable(I), Err(Refusal::InvitationCancelled));
    // After a transfer the former Owner's Admin invitation stops redeeming.
    for (offered, works) in [(Role::Admin, false), (Role::Editor, true)] {
        let mut facts = vec![fact(1, A, A, Action::Issue(I, offered))];
        facts.extend(transfer(2, B, &[1]));
        assert_eq!(verify_once(&model, &facts).redeemable(I).is_ok(), works);
    }
}

// ---------------------------------------------------------------------------
// Generated finite histories.
// ---------------------------------------------------------------------------

/// The author of each generated fact names what its own causal basis shows.
fn author(model: &Model, facts: &mut [Fact]) {
    for index in 0..facts.len() {
        let basis = spec(model.initial(), &ancestor_facts(facts, &facts[index]));
        let target = basis.members.get(&facts[index].target).copied();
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
        if let Some(member) = basis.members.get(&facts[index].issuer) {
            facts[index].issuer_generation = member.generation;
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Step {
    Plain(Profile, Profile, Action),
    Accept(Profile, usize),
    Confirm(Profile, usize),
    Withdraw(Profile, usize),
}

fn materialize(steps: &[Step], ids: &[u64], graph: u32) -> Vec<Fact> {
    let mut facts: Vec<_> = steps
        .iter()
        .zip(ids)
        .map(|(step, id)| match *step {
            Step::Plain(issuer, target, action) => fact(*id, issuer, target, action),
            Step::Accept(issuer, slot) => accept(*id, issuer, ids[slot], &[]),
            Step::Confirm(issuer, slot) => confirm_by(*id, issuer, ids[slot], &[]),
            Step::Withdraw(issuer, slot) => withdraw(*id, issuer, ids[slot], &[]),
        })
        .collect();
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
        steps.push(Step::Confirm(A, slot));
        steps.push(Step::Withdraw(A, slot));
    }
    steps
}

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

fn edge(child: usize, parent: usize) -> u32 {
    1 << (child * (child - 1) / 2 + parent)
}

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
fn finite_two_fact_histories_over_every_action() {
    let alphabet = |own| {
        let mut steps = management_steps();
        steps.extend(transfer_steps(2, own));
        steps
    };
    let per_slot = alphabet(0).len();
    assert_eq!(
        generate(&[20, 10], &ALL_MIXES, 0, 0, alphabet),
        9 * per_slot * per_slot * 2
    );
}

const MANAGEMENT_MIXES: [(Role, Role); 2] =
    [(Role::Admin, Role::Admin), (Role::Admin, Role::Editor)];

#[test]
fn finite_three_fact_management_histories() {
    let per_slot = management_steps().len();
    let cases = generate(&[30, 10, 20], &MANAGEMENT_MIXES, 0, 0, |_| {
        management_steps()
    });
    assert_eq!(cases, 2 * per_slot.pow(3) * 8);
}

/// Run with `cargo test --locked -p koru-collab-governance --lib -- --ignored`.
#[test]
#[ignore = "largest bound; many minutes in the optimized test profile"]
fn finite_three_fact_management_histories_in_every_role_mix() {
    let per_slot = management_steps().len();
    let cases = generate(&[30, 10, 20], &ALL_MIXES, 0, 0, |_| management_steps());
    assert_eq!(cases, 9 * per_slot.pow(3) * 8);
}

const TRANSFER_MIXES: [(Role, Role); 3] = [
    (Role::Editor, Role::Admin),
    (Role::Admin, Role::Editor),
    (Role::Viewer, Role::Viewer),
];

#[test]
fn finite_three_fact_transfer_histories() {
    let per_slot = transfer_steps(3, 0).len();
    let cases = generate(&[30, 10, 20], &TRANSFER_MIXES, 0, 0, |own| {
        transfer_steps(3, own)
    });
    assert_eq!(cases, 3 * per_slot.pow(3) * 8);
}

#[test]
#[ignore = "largest bound; many minutes in the optimized test profile"]
fn finite_three_fact_transfer_histories_in_every_role_mix() {
    let per_slot = transfer_steps(3, 0).len();
    let cases = generate(&[30, 10, 20], &ALL_MIXES, 0, 0, |own| {
        transfer_steps(3, own)
    });
    assert_eq!(cases, 9 * per_slot.pow(3) * 8);
}

/// An offer to B and B's acceptance, then two more facts from the transfer
/// alphabet (including the Owner's Confirm) in every shape.
#[test]
fn finite_four_fact_histories_after_an_offer_and_acceptance() {
    let ids = [40, 10, 30, 20];
    let per_slot = transfer_steps(4, 2).len();
    let cases = generate(
        &ids,
        &TRANSFER_MIXES[..2],
        edge(1, 0),
        0,
        |slot| match slot {
            0 => vec![Step::Plain(
                A,
                B,
                Action::OfferOwnership(Generation::Initial),
            )],
            1 => vec![Step::Accept(B, 0)],
            own => transfer_steps(4, own),
        },
    );
    assert_eq!(cases, 2 * per_slot.pow(2) * 32);
}

/// What the new Owner, the former Owner and a third member can do around a
/// completed transfer: two more facts after Offer, Accept, Confirm, each
/// depending on nothing, on the offer only (backdated) or on the Confirm,
/// the last optionally on the one before.
fn around_a_transfer() -> Vec<Step> {
    vec![
        Step::Plain(B, A, Action::Remove),
        Step::Plain(B, A, Action::SetRole(Role::Viewer)),
        Step::Plain(B, D, Action::Grant(Role::Editor)),
        Step::Plain(B, C, Action::OfferOwnership(Generation::Initial)),
        Step::Plain(A, B, Action::Remove),
        Step::Plain(A, C, Action::Remove),
        Step::Plain(A, S, Action::Grant(Role::Viewer)),
        Step::Plain(A, C, Action::OfferOwnership(Generation::Initial)),
        Step::Plain(A, A, Action::SetAppearance),
        Step::Withdraw(A, 0),
        Step::Plain(C, B, Action::Remove),
        Step::Plain(B, B, Action::Leave),
        Step::Accept(C, 3),
        Step::Confirm(A, 3),
        Step::Plain(C, C, Action::Leave),
    ]
}

#[test]
fn finite_five_fact_histories_around_a_completed_transfer() {
    let model = team(Role::Editor, Role::Admin);
    let ids = [10, 20, 30, 15, 5];
    let alphabet = around_a_transfer();
    let deps_choices: [&[usize]; 3] = [&[], &[0], &[2]];
    let mut cases = 0;
    for x in &alphabet {
        for y in &alphabet {
            for dx in deps_choices {
                for dy in deps_choices {
                    for chained in [false, true] {
                        let steps = [
                            Step::Plain(A, B, Action::OfferOwnership(Generation::Initial)),
                            Step::Accept(B, 0),
                            Step::Confirm(A, 1),
                            *x,
                            *y,
                        ];
                        let mut facts = materialize(&steps, &ids, edge(1, 0) | edge(2, 1));
                        facts[3].dependencies = dx.iter().map(|s| FactId(ids[*s])).collect();
                        facts[4].dependencies = dy.iter().map(|s| FactId(ids[*s])).collect();
                        if chained {
                            facts[4].dependencies.insert(FactId(ids[3]));
                        }
                        author(&model, &mut facts);
                        verify(&model, &facts);
                        cases += 1;
                    }
                }
            }
        }
    }
    assert_eq!(cases, alphabet.len().pow(2) * 9 * 2);
}

/// P5: a member without management authority acting alone — any of its own
/// backdated facts, any dependencies, its current or a closed generation —
/// changes nothing about the Owner, other members' roles or the applied
/// status of other members' facts. The single exemption: a former Owner's
/// second Confirm opening a dispute; then only the dispute, the former
/// Owner's own role and the claimants' suspended Owner-level facts may
/// differ, and nothing else.
#[test]
fn p5_a_member_without_authority_acting_alone_changes_nothing_else() {
    let model = team(Role::Editor, Role::Admin);
    let honest: Vec<(Profile, Vec<Fact>)> = vec![
        // A Admin removed by the Owner.
        (
            C,
            vec![
                fact(1, A, C, Action::Remove),
                grant(2, A, D, Role::Editor, &[1]),
            ],
        ),
        // A demoted Admin.
        (
            C,
            vec![
                fact(1, A, C, Action::SetRole(Role::Editor)),
                grant(2, C, D, Role::Editor, &[]),
            ],
        ),
        // A removed-then-regranted member, acting from the closed generation.
        (
            C,
            vec![
                fact(1, A, C, Action::Remove),
                after(fact(2, A, C, Action::Grant(Role::Viewer)), &[1], Some(1)),
            ],
        ),
        // The former Owner removed by the new Owner.
        (A, {
            let mut facts = transfer(1, B, &[]).to_vec();
            facts.push(after(fact(4, B, A, Action::Remove), &[3], Some(3)));
            facts
        }),
        // The former Owner demoted to Viewer, with an old acceptance standing.
        (A, {
            let mut facts = vec![
                offer(1, C, &[]),
                accept(2, C, 1, &[1]),
                withdraw(3, A, 1, &[2]),
            ];
            facts.extend(transfer(4, B, &[3]));
            facts.push(after(
                fact(7, B, A, Action::SetRole(Role::Viewer)),
                &[6],
                Some(6),
            ));
            facts
        }),
    ];
    let mut cases = 0;
    let mut exempt = 0;
    for (attacker, base) in &honest {
        let reference = model.project(base).unwrap();
        assert!(
            reference
                .members
                .get(attacker)
                .and_then(|m| m.role)
                .is_none_or(|r| !can_manage_invitations(r)),
            "the attacker holds no management authority"
        );
        let actions: Vec<(Profile, Action)> = vec![
            (B, Action::Remove),
            (B, Action::SetRole(Role::Viewer)),
            (D, Action::Remove),
            (E, Action::Grant(Role::Editor)),
            (E, Action::Grant(Role::Admin)),
            (*attacker, Action::Issue(I, Role::Editor)),
            (*attacker, Action::SetAppearance),
            (C, Action::OfferOwnership(Generation::Initial)),
            (*attacker, Action::ConfirmOwnership(FactId(2))),
            (*attacker, Action::WithdrawOwnership(FactId(1))),
            (*attacker, Action::Leave),
        ];
        let ids: Vec<u64> = base.iter().map(|f| f.id.0).collect();
        for (target, action) in &actions {
            for mask in 0..(1u32 << ids.len()) {
                for generation in [Generation::Initial, Generation::Granted(FactId(2))] {
                    let deps: Vec<u64> = ids
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| mask & (1 << i) != 0)
                        .map(|(_, id)| *id)
                        .collect();
                    let mut forged = on(fact(50, *attacker, *target, *action), &deps);
                    forged.issuer_generation = generation;
                    // The forger names what its chosen basis shows.
                    let seen = model.project(&ancestor_facts(base, &forged)).unwrap();
                    let held = seen.members.get(target).copied();
                    match forged.action {
                        Action::Grant(_) | Action::SetRole(_) | Action::Remove | Action::Leave => {
                            forged.expected = held.map(|m| Expected {
                                generation: m.generation,
                                predecessor: m.predecessor,
                            });
                        }
                        Action::OfferOwnership(_) => {
                            forged.action = Action::OfferOwnership(
                                held.map_or(Generation::Initial, |m| m.generation),
                            );
                        }
                        _ => {}
                    }
                    let mut facts = base.clone();
                    facts.push(forged);
                    let result = model.project(&facts).unwrap();
                    let mut reversed = facts.clone();
                    reversed.reverse();
                    assert_eq!(result, model.project(&reversed).unwrap());
                    cases += 1;
                    let others_applied = |p: &Projection| -> BTreeSet<FactId> {
                        applied(p)
                            .into_iter()
                            .filter(|id| base.iter().any(|f| f.id == *id && f.issuer != *attacker))
                            .collect()
                    };
                    let opened = result.dispute.is_some()
                        && matches!(action, Action::ConfirmOwnership(_))
                        && outcome(&result, 50) == SUSPENDED;
                    if !opened {
                        assert_eq!(result.owner(), reference.owner(), "{facts:?}");
                        assert!(result.dispute.is_none(), "{facts:?}");
                        for (who, member) in &reference.members {
                            if who != attacker {
                                assert_eq!(role(&result, *who), member.role, "{facts:?}");
                            }
                        }
                        assert_eq!(
                            others_applied(&result),
                            others_applied(&reference),
                            "{facts:?}"
                        );
                        continue;
                    }
                    // The exemption, narrowly: the only facts of others that
                    // stop applying are claimants' acts issued after a claim
                    // (suspended), nothing newly applies, and the only roles
                    // that move are the claimants' and those such suspended
                    // acts had changed.
                    exempt += 1;
                    let dispute = result.dispute.as_ref().unwrap();
                    let now = others_applied(&result);
                    let before = others_applied(&reference);
                    assert!(
                        now.is_subset(&before),
                        "the dispute applied something: {facts:?}"
                    );
                    let mut touched = dispute.claimants.clone();
                    for id in before.difference(&now) {
                        let f = base.iter().find(|f| f.id == *id).unwrap();
                        assert!(
                            dispute.claimants.contains(&f.issuer)
                                && past(&facts, f).iter().any(|p| dispute.claims.contains(p)),
                            "the dispute cancelled {f:?}: {facts:?}"
                        );
                        touched.insert(f.target);
                    }
                    for (who, member) in &reference.members {
                        if who != attacker && !touched.contains(who) {
                            assert_eq!(role(&result, *who), member.role, "{facts:?}");
                        }
                    }
                }
            }
        }
    }
    assert!(cases > 0);
    println!("P5: {cases} forged histories, {exempt} opened a dispute by a second Confirm");
}
