// SPDX-License-Identifier: MPL-2.0

use super::*;

const A: Profile = Profile(1);
const B: Profile = Profile(2);
const C: Profile = Profile(3);
const D: Profile = Profile(4);
const E: Profile = Profile(5);
const F: Profile = Profile(6);
const G: Profile = Profile(7);
const P: Profile = Profile(8);
const I: Invitation = Invitation(7);

/// A is always the Owner; B and C take the given roles.
fn team(b: Role, c: Role) -> Model {
    Model::new([(A, Role::Owner), (B, b), (C, c)]).unwrap()
}

fn crew(roles: &[(Profile, Role)]) -> Model {
    Model::new(roles.iter().copied()).unwrap()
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

fn naming(mut fact: Fact, generation: Generation, predecessor: Option<u64>) -> Fact {
    fact.expected = Some(Expected {
        generation,
        predecessor: predecessor.map(FactId),
    });
    fact
}

fn grant(id: u64, by: Profile, to: Profile, role: Role, deps: &[u64]) -> Fact {
    on(fact(id, by, to, Action::Grant(role)), deps)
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
// lib.rs beyond the data types: no capability function, check, rules,
// replay or traversal helper. Each causal basis is the specification of a
// strict subset. The replay order is the causal linearization whose
// sequence of (reduction, ID) keys is lexicographically least, found by
// enumerating every linearization.
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Cut {
    members: Members,
    applied: BTreeSet<FactId>,
    /// invitation -> (issues: fact -> (issuer, generation, offered), cancelled)
    invitations: BTreeMap<Invitation, (BTreeMap<FactId, (Profile, Generation, Role)>, bool)>,
}

impl Cut {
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
        Action::SetAppearance => role == Role::Owner,
        Action::Leave => role != Role::Owner,
    }
}

/// Whether a fact is permitted in a cut, with the issuer either checked in
/// the cut (`as_role` None, at its basis) or taken at the role its basis gave
/// it (during replay).
fn lawful(cut: &Cut, fact: &Fact, as_role: Option<Role>, earlier: &[Fact]) -> bool {
    let role = match as_role {
        Some(role) => role,
        None => {
            let Some(issuer) = cut.members.get(&fact.issuer) else {
                return false;
            };
            let Some(role) = issuer.role else {
                return false;
            };
            if issuer.generation != fact.issuer_generation {
                return false;
            }
            role
        }
    };
    let target = cut.members.get(&fact.target).copied();
    let held = target.and_then(|m| m.role);
    let table = may(role, fact.action, held);
    let names = fact.expected
        == target.map(|m| Expected {
            generation: m.generation,
            predecessor: m.predecessor,
        });
    match fact.action {
        Action::SetAppearance => table,
        // "An instance id is never redefined": at its basis an Issue needs
        // the instance undefined; concurrent definitions meet in replay.
        Action::Issue(invitation, _) => {
            table
                && (as_role.is_some()
                    || cut
                        .invitations
                        .get(&invitation)
                        .is_none_or(|(issues, _)| issues.is_empty()))
        }
        Action::Cancel(invitation) => {
            table
                && cut.invitations.get(&invitation).is_some_and(|(issues, _)| {
                    !issues.is_empty()
                        && issues
                            .values()
                            .all(|(_, _, offered)| reach(role).contains(offered))
                })
        }
        Action::Leave => {
            fact.issuer == fact.target
                && target.is_some_and(|m| m.role.is_some())
                && fact.expected.map(|e| e.generation) == target.map(|m| m.generation)
                && table
        }
        Action::Grant(_) => {
            // In replay a regrant needs only its generation still closed.
            let names = if as_role.is_some() {
                fact.expected.map(|e| e.generation) == target.map(|m| m.generation)
            } else {
                names
            };
            names && held.is_none() && table
        }
        Action::SetRole(_) | Action::Remove => {
            // During replay, a member who has already left that generation
            // by its own Leave is removed or changed as a standing no-op.
            let left = as_role.is_some()
                && target.is_some_and(|m| {
                    m.role.is_none()
                        && fact.expected.map(|e| e.generation) == Some(m.generation)
                        && m.predecessor.is_some_and(|p| {
                            earlier.iter().any(|f| {
                                f.id == p && f.action == Action::Leave && f.issuer == fact.target
                            })
                        })
                });
            left || (names && held.is_some() && held != Some(Role::Owner) && table)
        }
    }
}

fn transition(cut: &mut Cut, fact: &Fact) {
    match fact.action {
        Action::SetAppearance => {}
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
            if target.role.is_some() {
                target.role = Some(role);
                target.predecessor = Some(fact.id);
            }
        }
        Action::Remove | Action::Leave => {
            let target = cut.members.get_mut(&fact.target).unwrap();
            if target.role.is_some() {
                target.role = None;
                target.predecessor = Some(fact.id);
            }
        }
    }
}

/// Whether two facts act on the same thing another member could also change:
/// the same member by Grant, role change or removal, or the same invitation
/// by Issue or Cancel.
fn same_subject(p: &Fact, q: &Fact) -> bool {
    let member = |f: &Fact| {
        matches!(
            f.action,
            Action::Grant(_) | Action::SetRole(_) | Action::Remove
        )
        .then_some(f.target)
    };
    let invitation = |f: &Fact| match f.action {
        Action::Issue(i, _) | Action::Cancel(i) => Some(i),
        _ => None,
    };
    (member(p).is_some() && member(p) == member(q))
        || (invitation(p).is_some() && invitation(p) == invitation(q))
}

fn the_owner(initial: &Members) -> Profile {
    initial
        .iter()
        .find(|(_, member)| member.role == Some(Role::Owner))
        .map(|(profile, _)| *profile)
        .unwrap()
}

fn spec(initial: &Members, facts: &[Fact]) -> Cut {
    let owner = the_owner(initial);
    let basis: BTreeMap<FactId, Cut> = facts
        .iter()
        .map(|f| (f.id, spec(initial, &ancestor_facts(facts, f))))
        .collect();
    let earlier_than = |f: &Fact| ancestor_facts(facts, f);
    let lawful_at_basis: BTreeMap<FactId, bool> = facts
        .iter()
        .map(|f| (f.id, lawful(&basis[&f.id], f, None, &earlier_than(f))))
        .collect();
    let pasts: BTreeMap<FactId, BTreeSet<FactId>> =
        facts.iter().map(|f| (f.id, past(facts, f))).collect();
    let concurrent =
        |a: FactId, b: FactId| a != b && !pasts[&a].contains(&b) && !pasts[&b].contains(&a);
    let held_at = |f: &Fact| basis[&f.id].role(f.target);
    let generation_at = |f: &Fact| basis[&f.id].members.get(&f.target).map(|m| m.generation);
    let role_at = |f: &Fact| basis[&f.id].role(f.issuer);
    let reducing = |f: &Fact| match f.action {
        Action::Remove | Action::Leave => true,
        Action::SetRole(role) => held_at(f).is_some_and(|h| role < h),
        _ => false,
    };
    let order = permutations(facts)
        .into_iter()
        .filter(|order| {
            let mut done = BTreeSet::new();
            order.iter().all(|f| {
                let ready = f.dependencies.is_subset(&done);
                done.insert(f.id);
                ready
            })
        })
        .min_by_key(|order| {
            order
                .iter()
                .map(|f| (!reducing(f), f.id))
                .collect::<Vec<_>>()
        })
        .unwrap();

    // The facts that may draw a line or take precedence: the Owner's and
    // members' own Leaves, narrowed to those that apply.
    let draws: BTreeSet<FactId> = facts
        .iter()
        .filter(|f| lawful_at_basis[&f.id] && (f.issuer == owner || f.action == Action::Leave))
        .map(|f| f.id)
        .collect();
    let by_id: BTreeMap<FactId, &Fact> = facts.iter().map(|f| (f.id, f)).collect();
    let run = |drawing: &BTreeSet<FactId>| -> Cut {
        // "...applies only if it is in the causal ancestor closure of that
        // ending fact" or of an applied Owner fact concurrent with it (R5).
        let ending = |e: &Fact| -> Option<(Profile, Generation, Option<Role>)> {
            if !drawing.contains(&e.id) {
                return None;
            }
            match e.action {
                Action::Leave => Some((e.issuer, e.issuer_generation, None)),
                Action::Remove if e.issuer == owner => Some((e.target, generation_at(e)?, None)),
                Action::SetRole(role)
                    if e.issuer == owner && held_at(e).is_some_and(|h| role < h) =>
                {
                    Some((e.target, generation_at(e)?, Some(role)))
                }
                _ => None,
            }
        };
        let outside = |f: &Fact| {
            f.action != Action::Leave
                && facts.iter().any(|e| {
                    ending(e).is_some_and(|(member, generation, keeps)| {
                        f.issuer == member
                            && f.issuer_generation == generation
                            && concurrent(f.id, e.id)
                            && !keeps.is_some_and(|k| may(k, f.action, held_at(f)))
                            && !drawing.iter().any(|p| {
                                by_id[p].issuer == owner
                                    && *p != e.id
                                    && concurrent(*p, e.id)
                                    && pasts[p].contains(&f.id)
                            })
                    })
                })
        };
        // "The Owner's change to a member always beats any non-Owner's
        // concurrent change to the same member", and likewise for an
        // invitation instance.
        let overruled = |q: &Fact| {
            q.issuer != owner
                && drawing.iter().any(|p| {
                    let p = by_id[p];
                    p.issuer == owner && same_subject(p, q) && concurrent(p.id, q.id)
                })
        };
        let mut cut = Cut {
            members: initial.clone(),
            ..Cut::default()
        };
        let mut done: Vec<Fact> = Vec::new();
        for f in &order {
            if lawful_at_basis[&f.id] && !outside(f) && !overruled(f) {
                if let Some(role) = role_at(f) {
                    if lawful(&cut, f, Some(role), &done) {
                        transition(&mut cut, f);
                        cut.applied.insert(f.id);
                    }
                }
            }
            done.push(f.clone());
        }
        cut
    };
    let mut drawing = draws.clone();
    let mut tried: Vec<(BTreeSet<FactId>, Cut)> = Vec::new();
    loop {
        let cut = run(&drawing);
        let applied: BTreeSet<FactId> = draws.intersection(&cut.applied).copied().collect();
        if applied == drawing {
            return cut;
        }
        if let Some(start) = tried.iter().position(|(set, _)| *set == applied) {
            tried.push((drawing, cut));
            // "Take the outcome in which the most Owner facts apply, ties
            // broken by the Owner-fact set alone."
            let owners = |c: &Cut| -> Vec<FactId> {
                c.applied
                    .iter()
                    .copied()
                    .filter(|id| by_id[id].issuer == owner)
                    .collect()
            };
            return tried
                .into_iter()
                .skip(start)
                .min_by(|(_, ca), (_, cb)| {
                    let (a, b) = (owners(ca), owners(cb));
                    b.len().cmp(&a.len()).then_with(|| a.cmp(&b))
                })
                .map(|(_, c)| c)
                .unwrap();
        }
        tried.push((drawing, cut));
        drawing = applied;
    }
}

fn applied(projection: &Projection) -> BTreeSet<FactId> {
    projection
        .outcomes
        .iter()
        .filter_map(|(id, outcome)| (*outcome == Outcome::Applied).then_some(*id))
        .collect()
}

fn matches_spec(model: &Model, facts: &[Fact], projection: &Projection) {
    let cut = spec(model.initial(), facts);
    assert_eq!(projection.members, cut.members, "facts: {facts:?}");
    assert_eq!(applied(projection), cut.applied, "facts: {facts:?}");
}

/// What P1 and P5 compare: memberships and invitation eligibility.
fn state(projection: &Projection) -> (Members, String) {
    (
        projection.members.clone(),
        format!("{:?}", projection.redeemable(I)),
    )
}

fn without(facts: &[Fact], removed: FactId) -> Vec<Fact> {
    facts.iter().filter(|f| f.id != removed).cloned().collect()
}

/// The properties, checked on the reducer's own output and independent of
/// either implementation's structure.
fn check_properties(model: &Model, facts: &[Fact], projection: &Projection) {
    let owner = the_owner(model.initial());
    let find = |id: &FactId| facts.iter().find(|fact| fact.id == *id).unwrap();
    let basis = |fact: &Fact| spec(model.initial(), &ancestor_facts(facts, fact));
    let concurrent = |a: &Fact, b: &Fact| {
        a.id != b.id && !past(facts, a).contains(&b.id) && !past(facts, b).contains(&a.id)
    };
    let applied_set = applied(projection);

    // P4: exactly one Owner, the genesis Owner.
    assert_eq!(projection.owner(), owner);
    assert_eq!(
        projection
            .members
            .values()
            .filter(|m| m.role == Some(Role::Owner))
            .count(),
        1
    );

    // P2: a role rises only through an applied fact whose issuer, at the
    // standing that fact was issued with, may give that role.
    let mut members = model.initial().clone();
    for id in &projection.order {
        if !applied_set.contains(id) {
            continue;
        }
        let fact = find(id);
        let standing = basis(fact)
            .role(fact.issuer)
            .expect("an applied fact had an issuer");
        let old = members.get(&fact.target).and_then(|m| m.role);
        let mut cut = Cut {
            members: members.clone(),
            ..Cut::default()
        };
        transition(&mut cut, fact);
        let new = cut.members.get(&fact.target).and_then(|m| m.role);
        if new > old || (new.is_some() && old.is_none()) {
            assert!(
                reach(standing).contains(&new.unwrap()),
                "escalation by {fact:?}"
            );
        }
        members = cut.members;
    }
    assert_eq!(members, projection.members);

    // P3: no applied removal or demotion by anyone but the Owner whose issuer
    // could not manage the target's highest role among the applied facts
    // concurrent with it.
    for q in applied_set.iter().map(find).filter(|q| q.issuer != owner) {
        let seen = basis(q);
        let lowers = match q.action {
            Action::Remove => true,
            Action::SetRole(role) => seen.role(q.target).is_some_and(|h| role < h),
            _ => false,
        };
        if !lowers {
            continue;
        }
        let issuer = seen.role(q.issuer).unwrap();
        for p in applied_set.iter().map(find).filter(|p| concurrent(p, q)) {
            if let Action::SetRole(role) = p.action {
                if p.target == q.target {
                    assert!(reach(issuer).contains(&role), "{q:?} applied against {p:?}");
                }
            }
        }
    }

    // P7, Owner precedence: an Owner fact lawful at its basis fails in replay
    // only because of another Owner fact. Taking away every non-Owner fact
    // concurrent with it that no Owner fact builds on never makes it apply.
    // (A member's fact concurrent with it on the same member may still apply
    // when another Owner fact had already made it fail: the Owner's two
    // devices removing B, and Admin C regranting B after one of them.)
    for o in facts.iter().filter(|o| o.issuer == owner) {
        if !matches!(projection.outcomes[&o.id], Outcome::RejectedAtProjection(_)) {
            continue;
        }
        let owner_ancestors: BTreeSet<FactId> = facts
            .iter()
            .filter(|p| p.issuer == owner)
            .flat_map(|p| past(facts, p))
            .collect();
        let kept: Vec<Fact> = facts
            .iter()
            .filter(|x| x.issuer == owner || !concurrent(x, o) || owner_ancestors.contains(&x.id))
            .cloned()
            .collect();
        let alone = model.project(&kept).unwrap();
        assert_ne!(
            alone.outcomes[&o.id],
            Outcome::Applied,
            "a member's concurrent facts made the Owner's {o:?} fail: {facts:?}"
        );
    }

    // The removal line, stated on applied facts. An applied Owner removal or
    // demotion, or a member's applied Leave, covers every fact the member
    // issued at that generation concurrently with it (other than a Leave).
    // The fact passes that line if it needs no more than the role kept, or is
    // in the causal closure of an applied Owner fact concurrent with that
    // ending fact (R5). An applied fact passes every line covering it; and
    // conversely (R5 complete) a fact that passes every line covering it is
    // never refused as outside the line — except where no consistent answer
    // exists: every ratifier acts on the fact's own target, so applying the
    // fact would make each stale and nothing would ratify it; then the Owner
    // facts stand and the member's fact is outside.
    let endings: Vec<(&Fact, Profile, Generation, Option<Role>)> = applied_set
        .iter()
        .map(find)
        .filter_map(|e| {
            let seen = basis(e);
            match e.action {
                Action::Leave => Some((e, e.issuer, e.issuer_generation, None)),
                Action::Remove if e.issuer == owner => seen
                    .members
                    .get(&e.target)
                    .map(|m| (e, e.target, m.generation, None)),
                Action::SetRole(role)
                    if e.issuer == owner && seen.role(e.target).is_some_and(|h| role < h) =>
                {
                    seen.members
                        .get(&e.target)
                        .map(|m| (e, e.target, m.generation, Some(role)))
                }
                _ => None,
            }
        })
        .collect();
    for f in facts.iter().filter(|f| f.action != Action::Leave) {
        let mut failed = false;
        let mut self_defeating = false;
        let mut covered = false;
        for (e, member, generation, keeps) in &endings {
            if f.issuer != *member || f.issuer_generation != *generation || !concurrent(e, f) {
                continue;
            }
            covered = true;
            let ratifiers: Vec<&Fact> = applied_set
                .iter()
                .map(find)
                .filter(|p| {
                    p.issuer == owner
                        && p.id != e.id
                        && concurrent(p, e)
                        && past(facts, p).contains(&f.id)
                })
                .collect();
            let within = keeps.is_some_and(|k| may(k, f.action, basis(f).role(f.target)));
            if !within && ratifiers.is_empty() {
                failed = true;
            }
            if !within
                && !ratifiers.is_empty()
                && ratifiers.iter().all(|p| {
                    p.target == f.target
                        && matches!(
                            p.action,
                            Action::SetRole(_) | Action::Remove | Action::Grant(_)
                        )
                })
            {
                self_defeating = true;
            }
        }
        if !covered {
            continue;
        }
        if applied_set.contains(&f.id) {
            assert!(!failed, "{f:?} outside a line and applied: {facts:?}");
        }
        if !failed && !self_defeating {
            assert_ne!(
                projection.outcomes[&f.id],
                Outcome::RejectedAtProjection(Refusal::OutsideRemovalLine),
                "{f:?} passes every line and is still outside: {facts:?}"
            );
        }
    }

    // P1: a fact that did not apply has no effect at all, judged on the
    // history without its descendants (with and without the fact).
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
        if matches!(
            with.outcomes[&fact.id],
            Outcome::Applied | Outcome::PendingDependencies(_) | Outcome::MalformedCausalCycle
        ) {
            continue;
        }
        let without_it = model.project(&without(&context, fact.id)).unwrap();
        assert_eq!(
            state(&without_it),
            state(&with),
            "non-applied {:?} had an effect: {context:?}",
            fact.id
        );
        assert_eq!(
            applied(&without_it),
            applied(&with),
            "non-applied {:?} changed others' outcomes: {context:?}",
            fact.id
        );
    }
}

fn verify(model: &Model, facts: &[Fact]) -> Projection {
    let projection = model.project(facts).unwrap();
    matches_spec(model, facts, &projection);
    check_properties(model, facts, &projection);
    for arrival in permutations(facts) {
        assert_eq!(projection, model.project(&arrival).unwrap());
        for end in 1..=arrival.len() {
            verify_partial(model, &arrival[..end]);
        }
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
    matches_spec(model, &complete, &result);
    assert_eq!(result.owner(), the_owner(model.initial()));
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

// ---------------------------------------------------------------------------
// The rules.
// ---------------------------------------------------------------------------

#[test]
fn capability_functions_are_the_amended_matrix() {
    let roles = [Role::Viewer, Role::Editor, Role::Admin, Role::Owner];
    for issuer in roles {
        assert_eq!(
            can_manage_invitations(issuer),
            matches!(issuer, Role::Owner | Role::Admin)
        );
        assert_eq!(can_set_appearance(issuer), issuer == Role::Owner);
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
        assert!(!can_offer_role(issuer, Role::Owner), "nobody gives Owner");
    }
    assert!(owner_sight_spans_devices());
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
fn nobody_touches_or_creates_an_owner() {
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
    for (issuer, target, action) in [
        (A, D, Action::Grant(Role::Owner)),
        (A, B, Action::SetRole(Role::Owner)),
    ] {
        let result = verify(&model, &[fact(1, issuer, target, action)]);
        assert_ne!(outcome(&result, 1), Outcome::Applied);
    }
    let result = verify(&model, &[fact(1, A, A, Action::Leave)]);
    assert_eq!(
        outcome(&result, 1),
        Outcome::RejectedAtBasis(Refusal::OwnerCannotLeave)
    );
}

#[test]
fn the_owner_manages_admins_and_an_admin_only_editors_and_viewers() {
    let model = crew(&[
        (A, Role::Owner),
        (B, Role::Admin),
        (C, Role::Admin),
        (D, Role::Editor),
    ]);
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
        (B, Action::SetAppearance),
    ] {
        let result = verify(&model, &[fact(1, B, target, action)]);
        assert_eq!(
            outcome(&result, 1),
            Outcome::RejectedAtBasis(Refusal::NotPermitted)
        );
    }
}

#[test]
fn an_admins_forgery_concurrent_with_its_removal_never_applies_whatever_its_id() {
    let model = team(Role::Admin, Role::Editor);
    for (forged, removal) in [(10, 20), (20, 10)] {
        for (target, action) in [
            (C, Action::Remove),
            (C, Action::SetRole(Role::Viewer)),
            (B, Action::Issue(I, Role::Editor)),
            (D, Action::Grant(Role::Editor)),
        ] {
            let result = verify(
                &model,
                &[
                    fact(removal, A, B, Action::Remove),
                    fact(forged, B, target, action),
                ],
            );
            assert_eq!(outcome(&result, forged), VOID, "{action:?}");
            assert_eq!(role(&result, C), Some(Role::Editor));
            assert_eq!(role(&result, D), None);
        }
        let result = verify(
            &model,
            &[
                fact(forged, B, C, Action::Remove),
                on(fact(removal, A, B, Action::Remove), &[forged]),
            ],
        );
        assert_eq!(
            outcome(&result, forged),
            Outcome::Applied,
            "seen by the removal"
        );
    }
}

#[test]
fn leaving_never_dodges_a_removal_and_a_leave_ends_its_own_authority() {
    let model = team(Role::Admin, Role::Editor);
    // A backdated Leave after a backdated forgery: the removal still stands.
    let result = verify(
        &model,
        &[
            fact(20, A, B, Action::Remove),
            fact(10, B, C, Action::Remove),
            on(fact(5, B, B, Action::Leave), &[10]),
        ],
    );
    assert_eq!(role(&result, C), Some(Role::Editor));
    assert_eq!(outcome(&result, 20), Outcome::Applied);
    // A member who left cannot go on acting through backdated facts.
    let result = verify(
        &model,
        &[
            fact(10, B, B, Action::Leave),
            fact(20, B, C, Action::Remove),
        ],
    );
    assert_eq!(role(&result, C), Some(Role::Editor));
    assert_eq!(outcome(&result, 20), VOID);
    // A Leave names only its generation: a concurrent role change never
    // keeps the member in.
    let result = verify(
        &model,
        &[
            fact(20, A, B, Action::SetRole(Role::Editor)),
            fact(10, B, B, Action::Leave),
        ],
    );
    assert_eq!(role(&result, B), None);
}

#[test]
fn a_demoted_admin_keeps_editor_level_behaviour_and_repromotion_revives_nothing() {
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
    let backdated = fact(5, B, C, Action::Remove);
    let result = verify(&model, &[demote, promote, later, backdated]);
    assert_eq!(outcome(&result, 40), Outcome::Applied);
    assert_eq!(outcome(&result, 5), VOID, "re-promotion revives nothing");
    assert_eq!(role(&result, C), Some(Role::Viewer));
}

#[test]
fn removal_closes_generation_and_regrant_never_resurrects_old_authority() {
    let model = team(Role::Admin, Role::Editor);
    let remove = fact(10, A, B, Action::Remove);
    let regrant = after(fact(20, A, B, Action::Grant(Role::Admin)), &[10], Some(10));
    let stale = on(fact(30, B, C, Action::SetRole(Role::Viewer)), &[20]);
    let mut current = stale.clone();
    current.issuer_generation = Generation::Granted(FactId(20));
    let result = verify(&model, &[remove.clone(), regrant.clone(), stale]);
    assert_eq!(
        outcome(&result, 30),
        Outcome::RejectedAtBasis(Refusal::IssuerGeneration)
    );
    let result = verify(&model, &[remove.clone(), regrant.clone(), current]);
    assert_eq!(role(&result, C), Some(Role::Viewer));
    let result = verify(
        &model,
        &[
            remove,
            regrant,
            fact(30, B, C, Action::SetRole(Role::Viewer)),
        ],
    );
    assert_eq!(outcome(&result, 30), VOID);
}

#[test]
fn missing_ancestors_cycles_duplicates_and_late_branches() {
    let model = team(Role::Editor, Role::Viewer);
    let promote = fact(10, A, B, Action::SetRole(Role::Admin));
    let child = on(fact(20, B, C, Action::SetRole(Role::Editor)), &[10]);
    let pending = model.project(std::slice::from_ref(&child)).unwrap();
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
    // A late branch revises an outcome: the removal arrives after the forgery.
    let model = team(Role::Admin, Role::Editor);
    let forged = fact(20, B, C, Action::Remove);
    assert_eq!(
        outcome(&model.project(std::slice::from_ref(&forged)).unwrap(), 20),
        Outcome::Applied
    );
    let result = verify(&model, &[forged, fact(30, A, B, Action::Remove)]);
    assert_eq!(outcome(&result, 20), VOID);
}

#[test]
fn r6_an_admin_cancels_only_an_invitation_it_has_seen_and_could_have_issued() {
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
        let result = verify(&model, &[issue, on(fact(2, A, A, Action::Cancel(I)), &[1])]);
        assert_eq!(
            outcome(&result, 2),
            Outcome::Applied,
            "the Owner cancels any"
        );
    }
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
fn invitation_issue_cancel_and_redemption_under_admins() {
    let model = team(Role::Admin, Role::Editor);
    let issue = fact(1, B, B, Action::Issue(I, Role::Editor));
    let demote = after(fact(2, A, B, Action::SetRole(Role::Editor)), &[1], None);
    let result = verify(&model, &[issue.clone(), demote.clone()]);
    assert_eq!(result.redeemable(I), Err(Refusal::NotPermitted));
    let promote = after(fact(3, A, B, Action::SetRole(Role::Admin)), &[2], Some(2));
    let result = verify(&model, &[issue.clone(), demote, promote]);
    assert_eq!(result.redeemable(I), Ok(FactId(1)));
    let remove = after(fact(2, A, B, Action::Remove), &[1], None);
    let regrant = after(fact(3, A, B, Action::Grant(Role::Admin)), &[2], Some(2));
    let result = verify(&model, &[issue.clone(), remove, regrant]);
    assert_eq!(result.redeemable(I), Err(Refusal::IssuerGeneration));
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
    // The Owner's concurrent Issue of the same instance takes precedence;
    // two Admins' concurrent Issues of one instance conflict.
    let result = verify(
        &model,
        &[issue.clone(), fact(2, A, A, Action::Issue(I, Role::Editor))],
    );
    assert_eq!(
        outcome(&result, 1),
        Outcome::RejectedAtProjection(Refusal::OwnerPrecedence)
    );
    assert_eq!(result.redeemable(I), Ok(FactId(2)));
    let result = verify(
        &team(Role::Admin, Role::Admin),
        &[issue.clone(), fact(2, C, C, Action::Issue(I, Role::Editor))],
    );
    assert_eq!(result.redeemable(I), Err(Refusal::InvitationConflict));
    let result = verify(&model, &[issue, on(fact(2, A, A, Action::Cancel(I)), &[1])]);
    assert_eq!(result.redeemable(I), Err(Refusal::InvitationCancelled));
}

// ---------------------------------------------------------------------------
// D1-D3: the Owner's sight, exactly.
// ---------------------------------------------------------------------------

/// D1 (reviewer N6): a second Owner device synced Admin B's forgery and
/// removed C again; that removal fails (C is already removed), so it saw
/// nothing that counts and B's forgery stays outside the line of B's removal.
#[test]
fn d1_an_owner_fact_that_fails_ratifies_nothing() {
    let model = team(Role::Admin, Role::Editor);
    let facts = [
        fact(1, A, C, Action::Remove),
        on(fact(2, A, C, Action::Remove), &[5]),
        fact(3, A, B, Action::Remove),
        grant(5, B, D, Role::Editor, &[]),
    ];
    let result = verify(&model, &facts);
    assert_ne!(outcome(&result, 2), Outcome::Applied);
    assert_eq!(outcome(&result, 5), VOID);
    assert_eq!(role(&result, D), None);
}

/// D2 (reviewer N7): two Owner devices each remove one Admin; each Admin's
/// act saw the other's removal; an Owner fact saw each act. Both acts are
/// seen by an applied Owner fact concurrent with their member's removal,
/// so both apply, whatever the IDs.
#[test]
fn d2_crossing_removals_and_ratifications_both_apply() {
    let model = crew(&[
        (A, Role::Owner),
        (B, Role::Admin),
        (C, Role::Admin),
        (D, Role::Editor),
        (E, Role::Editor),
    ]);
    for ids in [[1, 2, 3, 4, 5, 6], [6, 5, 4, 3, 2, 1], [2, 1, 4, 3, 6, 5]] {
        let [k1, k2, f, g, s, t] = ids;
        let facts = [
            fact(k1, A, B, Action::Remove),
            fact(k2, A, C, Action::Remove),
            on(fact(f, B, D, Action::SetRole(Role::Viewer)), &[k2]),
            on(fact(g, C, E, Action::SetRole(Role::Viewer)), &[k1]),
            on(fact(s, A, A, Action::SetAppearance), &[f]),
            on(fact(t, A, A, Action::SetAppearance), &[g]),
        ];
        let result = verify_sampled(&model, &facts);
        assert_eq!(outcome(&result, f), Outcome::Applied, "{ids:?}");
        assert_eq!(outcome(&result, g), Outcome::Applied, "{ids:?}");
    }
}

/// D2, the crossing with no consistent answer (found by the four-fact
/// generator): the Owner removes Admin B; B demotes E and, on another device,
/// leaves; an Owner fact that saw both promotes E, naming E's state from a
/// basis in which B's own Leave had voided the demotion. If the demotion
/// applies, the promotion is stale and ratifies nothing; if it does not, the
/// promotion applies and has seen it. The model takes the outcome in which
/// the most Owner facts apply: the promotion stands and the demotion is
/// outside the line. (`q4_…` shows that member facts cannot steer it.)
#[test]
fn d2_a_self_defeating_ratification_keeps_the_owner_fact() {
    let model = crew(&[
        (A, Role::Owner),
        (B, Role::Admin),
        (C, Role::Admin),
        (E, Role::Editor),
    ]);
    let facts = [
        fact(30, A, B, Action::Remove),
        fact(10, B, E, Action::SetRole(Role::Viewer)),
        fact(40, B, B, Action::Leave),
        on(fact(20, A, E, Action::SetRole(Role::Admin)), &[10, 40]),
    ];
    let result = verify(&model, &facts);
    assert_eq!(outcome(&result, 10), VOID);
    assert_eq!(outcome(&result, 20), Outcome::Applied);
    assert_eq!(role(&result, E), Some(Role::Admin));
}

/// D3: what "concurrent with the removal" means. Each removal or demotion
/// draws its own line and a fact must survive every line covering it; an
/// Owner fact spares a fact only from the lines of the endings it is
/// concurrent with. An Owner fact that came after a removal never spares a
/// fact from that removal.
#[test]
fn d3_each_ending_is_judged_on_its_own() {
    let model = team(Role::Admin, Role::Editor);
    // Demotion then removal, both after the forgery's time; a ratifier
    // concurrent with both spares it from both.
    let demote = fact(10, A, B, Action::SetRole(Role::Editor));
    let remove = after(fact(20, A, B, Action::Remove), &[10], Some(10));
    let act = fact(5, B, C, Action::SetRole(Role::Viewer));
    let sight = on(fact(30, A, A, Action::SetAppearance), &[5]);
    let result = verify(
        &model,
        &[demote.clone(), remove.clone(), act.clone(), sight],
    );
    assert_eq!(outcome(&result, 5), Outcome::Applied);
    // A ratifier concurrent with the demotion but after the removal: the
    // removal's line still covers the act.
    let late = on(fact(30, A, A, Action::SetAppearance), &[5, 20]);
    let result = verify(&model, &[demote.clone(), remove.clone(), act.clone(), late]);
    assert_eq!(outcome(&result, 5), VOID);
    // Removed, regranted, removed again: an act from the closed generation
    // is judged by the first removal's line, not the second's.
    let regrant = after(fact(15, A, B, Action::Grant(Role::Admin)), &[10], Some(10));
    let first = fact(10, A, B, Action::Remove);
    let again = naming(
        on(fact(25, A, B, Action::Remove), &[15]),
        Generation::Granted(FactId(15)),
        Some(15),
    );
    let sight = on(fact(30, A, A, Action::SetAppearance), &[5, 15]);
    let result = verify_sampled(
        &model,
        &[
            first.clone(),
            regrant.clone(),
            again.clone(),
            act.clone(),
            sight,
        ],
    );
    assert_eq!(
        outcome(&result, 5),
        VOID,
        "the ratifier came after the first removal"
    );
    let sight = on(fact(30, A, A, Action::SetAppearance), &[5]);
    let result = verify_sampled(&model, &[first, regrant, again, act, sight]);
    assert_eq!(
        outcome(&result, 5),
        Outcome::Applied,
        "concurrent with the first removal"
    );
}

/// For vectors too large to permute: the specification, the properties, and
/// a fixed sample of arrival orders and prefixes.
fn verify_sampled(model: &Model, facts: &[Fact]) -> Projection {
    let projection = model.project(facts).unwrap();
    matches_spec(model, facts, &projection);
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

// ---------------------------------------------------------------------------
// The reviewers' attack histories that do not involve transfer.
// ---------------------------------------------------------------------------

/// T5 (recast): an Admin the Owner removed long ago backdates a removal of a
/// member; fails: outside the line of its removal.
#[test]
fn attack_t5_a_long_removed_admin_cannot_remove_anyone() {
    let model = team(Role::Editor, Role::Admin);
    let facts = [
        fact(1, A, C, Action::Remove),
        on(grant(2, A, D, Role::Admin, &[]), &[1]),
        fact(3, C, B, Action::Remove),
    ];
    let result = verify(&model, &facts);
    assert_eq!(outcome(&result, 3), VOID);
    assert_eq!(role(&result, B), Some(Role::Editor));
}

/// T6 (recast): an Admin removed by the Owner backdates a removal of the
/// Admin the Owner just granted; fails: outside its line, and an Admin
/// cannot remove an Admin.
#[test]
fn attack_t6_a_removed_admin_cannot_undo_the_owners_later_work() {
    let model = team(Role::Editor, Role::Admin);
    let facts = [
        fact(1, A, C, Action::Remove),
        on(fact(2, A, B, Action::SetRole(Role::Admin)), &[1]),
        fact(3, C, B, Action::Remove),
    ];
    let result = verify(&model, &facts);
    assert_eq!(role(&result, B), Some(Role::Admin));
    assert_ne!(outcome(&result, 3), Outcome::Applied);
}

/// T9: one Owner device built on an Admin's grant, another removed the Admin;
/// the work survives (R5).
#[test]
fn attack_t9_owner_endorsed_work_survives_another_devices_removal() {
    let model = team(Role::Admin, Role::Viewer);
    let gd = Generation::Granted(FactId(1));
    let facts = [
        grant(1, B, D, Role::Editor, &[]),
        naming(
            on(fact(2, A, D, Action::SetRole(Role::Viewer)), &[1]),
            gd,
            Some(1),
        ),
        fact(3, A, B, Action::Remove),
        naming(
            on(fact(4, A, D, Action::SetRole(Role::Editor)), &[2, 3]),
            gd,
            Some(2),
        ),
    ];
    let result = verify(&model, &facts);
    assert_eq!(role(&result, D), Some(Role::Editor));
    assert_eq!(role(&result, B), None);
}

/// T15: an Admin removes or demotes another Admin by naming a basis before
/// the Owner promoted it; fails: Owner precedence.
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
            assert_eq!(
                outcome(&result, id),
                Outcome::RejectedAtProjection(Refusal::OwnerPrecedence)
            );
        }
    }
}

/// Owner precedence, the lateral case (found by thought): an Admin raises a
/// Viewer to Editor while the Owner promotes the same member to Admin, the
/// Owner's fact becoming ready only later in replay; the Admin's change,
/// which would make the Owner's stale, is not applied.
#[test]
fn an_admins_lateral_change_never_overrides_the_owners_promotion() {
    let model = crew(&[
        (A, Role::Owner),
        (B, Role::Admin),
        (C, Role::Admin),
        (D, Role::Viewer),
    ]);
    let facts = [
        grant(30, B, E, Role::Editor, &[]),
        on(fact(40, A, D, Action::SetRole(Role::Admin)), &[30]),
        fact(1, C, D, Action::SetRole(Role::Editor)),
    ];
    let result = verify(&model, &facts);
    assert_eq!(role(&result, D), Some(Role::Admin));
    assert_eq!(
        outcome(&result, 1),
        Outcome::RejectedAtProjection(Refusal::OwnerPrecedence)
    );
}

/// Found by the all-mixes generator: the Owner sets B to Admin on one device
/// and to Viewer on another while Admin C removes B. The Owner's own facts
/// resolve between themselves (the lower ID applies, the other is stale),
/// C's removal is concurrent with the applied one and is not applied, and
/// the non-applied Owner fact has no effect on the outcome.
#[test]
fn the_owners_conflicting_devices_resolve_before_an_admin_acts() {
    let model = team(Role::Viewer, Role::Admin);
    let facts = [
        fact(30, A, B, Action::SetRole(Role::Admin)),
        fact(10, C, B, Action::Remove),
        fact(20, A, B, Action::SetRole(Role::Viewer)),
    ];
    let result = verify(&model, &facts);
    assert_eq!(outcome(&result, 20), Outcome::Applied);
    assert_ne!(outcome(&result, 30), Outcome::Applied);
    assert_eq!(outcome(&result, 10), PRECEDENCE);
    assert_eq!(role(&result, B), Some(Role::Viewer));
}

/// N6: see `d1_an_owner_fact_that_fails_ratifies_nothing`. N7: see
/// `d2_crossing_removals_and_ratifications_both_apply`.
///
/// N9 (recast): the Owner removed Admin C; C forges a backdated grant; a
/// later Owner fact, after the removal, synced the forgery; fails: an Owner
/// fact that came after the removal ratifies nothing.
#[test]
fn attack_n9_a_later_owner_fact_does_not_ratify_a_forgery() {
    let model = team(Role::Editor, Role::Admin);
    let facts = [
        fact(20, A, C, Action::Remove),
        grant(21, C, D, Role::Editor, &[]),
        on(fact(22, A, A, Action::SetAppearance), &[20, 21]),
    ];
    let result = verify(&model, &facts);
    assert_eq!(role(&result, D), None);
    assert_eq!(outcome(&result, 21), VOID);
}

/// N10: a removed Admin's backdated reduction with a tiny ID against an honest
/// Admin's concurrent promotion; fails: outside the line, whatever its ID.
#[test]
fn attack_n10_a_removed_admins_reduction_loses_to_an_honest_admin() {
    let model = crew(&[
        (A, Role::Owner),
        (B, Role::Admin),
        (C, Role::Admin),
        (D, Role::Viewer),
    ]);
    let facts = [
        fact(9, A, B, Action::Remove),
        fact(5, C, D, Action::SetRole(Role::Editor)),
        fact(1, B, D, Action::Remove),
    ];
    let result = verify(&model, &facts);
    assert_eq!(role(&result, D), Some(Role::Editor));
    assert_eq!(outcome(&result, 1), VOID);
}

/// N11 (recast): the Owner promotes Editor C to Admin; an Admin backdates a
/// removal of C as an Editor; fails: Owner precedence.
#[test]
fn attack_n11_an_admins_backdated_act_loses_to_the_owners_promotion() {
    let model = team(Role::Admin, Role::Editor);
    let facts = [
        fact(4, A, C, Action::SetRole(Role::Admin)),
        fact(5, B, C, Action::Remove),
    ];
    let result = verify(&model, &facts);
    assert_eq!(role(&result, C), Some(Role::Admin));
    assert_eq!(
        outcome(&result, 5),
        Outcome::RejectedAtProjection(Refusal::OwnerPrecedence)
    );
}

/// N12 (recast): a removed Admin's fact depending on a fact nobody holds is
/// held pending, never applied, and changes nothing.
#[test]
fn attack_n12_a_pending_forgery_changes_nothing() {
    let model = team(Role::Editor, Role::Admin);
    let facts = [
        fact(4, A, C, Action::Remove),
        on(fact(5, C, B, Action::Remove), &[777]),
    ];
    let result = model.project(&facts).unwrap();
    assert!(matches!(
        outcome(&result, 5),
        Outcome::PendingDependencies(_)
    ));
    assert_eq!(result.owner(), A);
    assert_eq!(role(&result, B), Some(Role::Editor));
}

// ---------------------------------------------------------------------------
// The reviewer's third-round histories (Q1-Q8).
// ---------------------------------------------------------------------------

/// A Owner; B and F Admins; C Editor; D Viewer.
fn office() -> Model {
    crew(&[
        (A, Role::Owner),
        (B, Role::Admin),
        (C, Role::Editor),
        (D, Role::Viewer),
        (F, Role::Admin),
    ])
}

const PRECEDENCE: Outcome = Outcome::RejectedAtProjection(Refusal::OwnerPrecedence);

/// Q1: the Owner removes Editor C on a device that also held an unrelated
/// fact 50, so the removal becomes ready late in replay; Admin B backdates a
/// demotion of C naming C's state before the removal. The Owner's change to
/// a member beats any other member's concurrent change to it: B's demotion is
/// not applied and the removal stands, whatever the order.
#[test]
fn q1_an_admins_backdated_demotion_never_defeats_the_owners_removal() {
    let facts = [
        grant(50, F, G, Role::Editor, &[]),
        on(fact(60, A, C, Action::Remove), &[50]),
        fact(3, B, C, Action::SetRole(Role::Viewer)),
    ];
    let result = verify(&office(), &facts);
    assert_eq!(role(&result, C), None);
    assert_eq!(outcome(&result, 60), Outcome::Applied);
    assert_eq!(outcome(&result, 3), PRECEDENCE);
}

/// Q1b: a lateral no-op change (Editor to Editor) is not applied either.
#[test]
fn q1b_an_admins_no_op_change_never_defeats_the_owners_removal() {
    let facts = [
        grant(50, F, G, Role::Editor, &[]),
        on(fact(60, A, C, Action::Remove), &[50]),
        fact(3, B, C, Action::SetRole(Role::Editor)),
    ];
    let result = verify(&office(), &facts);
    assert_eq!(role(&result, C), None);
    assert_eq!(outcome(&result, 3), PRECEDENCE);
}

/// Q1c: the Owner promotes Viewer D to Editor; Admin B backdates a removal
/// of D. Compatible or not, within the Admin's reach or not, the Owner's
/// change wins.
#[test]
fn q1c_an_admins_backdated_removal_never_defeats_the_owners_promotion() {
    let facts = [
        grant(50, F, G, Role::Editor, &[]),
        on(fact(60, A, D, Action::SetRole(Role::Editor)), &[50]),
        fact(3, B, D, Action::Remove),
    ];
    let result = verify(&office(), &facts);
    assert_eq!(role(&result, D), Some(Role::Editor));
    assert_eq!(outcome(&result, 3), PRECEDENCE);
}

/// Q1d: after the Owner removed C, the Owner and Admin B both regrant C from
/// the same tombstone; the Owner's regrant wins.
#[test]
fn q1d_an_admins_regrant_never_defeats_the_owners_regrant() {
    let facts = [
        fact(1, A, C, Action::Remove),
        grant(50, F, G, Role::Editor, &[]),
        naming(
            on(fact(60, A, C, Action::Grant(Role::Admin)), &[1, 50]),
            Generation::Initial,
            Some(1),
        ),
        naming(
            on(fact(3, B, C, Action::Grant(Role::Viewer)), &[1]),
            Generation::Initial,
            Some(1),
        ),
    ];
    let result = verify(&office(), &facts);
    assert_eq!(role(&result, C), Some(Role::Admin));
    assert_eq!(outcome(&result, 3), PRECEDENCE);
}

/// Q1e: the same demotion by an Admin the Owner removed is outside the
/// line of its removal before precedence is even asked.
#[test]
fn q1e_a_removed_admin_never_defeats_the_owners_removal() {
    let facts = [
        fact(70, A, B, Action::Remove),
        grant(50, F, G, Role::Editor, &[]),
        on(fact(60, A, C, Action::Remove), &[50]),
        fact(3, B, C, Action::SetRole(Role::Viewer)),
    ];
    let result = verify(&office(), &facts);
    assert_eq!(role(&result, C), None);
    assert_eq!(outcome(&result, 3), VOID);
}

/// Q2: one Owner device removes Admin B; B's concurrent honest grant W is
/// seen by a second Owner device, which demotes C (and held an unrelated
/// fact). Admin F backdates a removal of C to make that Owner fact stale and
/// so un-ratify W. F's removal is not applied; the Owner fact and W stand.
#[test]
fn q2_an_admin_cannot_unspare_ratified_work_by_staling_an_owner_fact() {
    let base = vec![
        fact(1, A, B, Action::Remove),
        grant(2, B, G, Role::Editor, &[]),
        grant(50, F, P, Role::Viewer, &[]),
        on(fact(60, A, C, Action::SetRole(Role::Viewer)), &[2, 50]),
    ];
    let result = verify(&office(), &base);
    assert_eq!(role(&result, G), Some(Role::Editor), "W spared");
    let mut facts = base;
    facts.push(fact(4, F, C, Action::Remove));
    let result = verify_sampled(&office(), &facts);
    assert_eq!(role(&result, G), Some(Role::Editor));
    assert_eq!(role(&result, C), Some(Role::Viewer));
    assert_eq!(outcome(&result, 60), Outcome::Applied);
    assert_eq!(outcome(&result, 4), PRECEDENCE);
}

/// Q3, a product decision: "seen by the Owner" includes whatever reached any
/// Owner device that had not yet seen the removal, through any member. Here
/// removed Admin B's backdated grant reached a second Owner device through
/// Admin F's invitation; that device's rename is concurrent with the removal
/// and has the grant in its past, so the grant applies.
#[test]
fn q3_work_that_reached_an_owner_device_through_another_member_counts_as_seen() {
    let facts = [
        fact(1, A, B, Action::Remove),
        grant(2, B, P, Role::Editor, &[]),
        on(fact(3, F, F, Action::Issue(I, Role::Editor)), &[2]),
        on(fact(4, A, A, Action::SetAppearance), &[3]),
    ];
    let result = verify(&office(), &facts);
    assert_eq!(outcome(&result, 2), Outcome::Applied);
    assert_eq!(role(&result, P), Some(Role::Editor));
    assert_eq!(role(&result, B), None);
}

/// Q4 and F2: the crossing with no consistent answer. Removed Admin B's
/// demotion of E (10) applies only if the Owner fact 20 that saw it applies,
/// and 20 applies only if 10 does not. The model takes the outcome in which
/// the most Owner facts apply: 20 stands, 10 is outside the line. No number
/// of follow-up, unrelated or dependent member facts changes that.
#[test]
fn q4_the_crossing_cannot_be_steered_by_member_facts() {
    let model = crew(&[
        (A, Role::Owner),
        (B, Role::Admin),
        (C, Role::Admin),
        (E, Role::Editor),
    ]);
    let base = vec![
        fact(30, A, B, Action::Remove),
        fact(10, B, E, Action::SetRole(Role::Viewer)),
        fact(40, B, B, Action::Leave),
        on(fact(20, A, E, Action::SetRole(Role::Viewer)), &[10, 40]),
    ];
    // Admin C sets E's role after seeing `seen`, naming it as predecessor.
    let change = |id: u64, role: Role, seen: u64| {
        after(fact(id, C, E, Action::SetRole(role)), &[seen], Some(seen))
    };
    let paddings: Vec<Vec<Fact>> = vec![
        vec![],
        // C builds on the Owner's result, twice (the reviewer's Q4).
        vec![change(21, Role::Editor, 20), change(22, Role::Viewer, 21)],
        // Unrelated facts by C, concurrent with everything.
        vec![
            grant(5, C, D, Role::Editor, &[]),
            fact(6, C, C, Action::Issue(I, Role::Editor)),
        ],
        // C builds on the removed Admin's fact.
        vec![
            change(11, Role::Editor, 10),
            on(fact(12, C, C, Action::SetAppearance), &[10]),
        ],
        // Follow-ups and an unrelated grant together.
        vec![
            change(21, Role::Editor, 20),
            change(22, Role::Viewer, 21),
            grant(5, C, D, Role::Editor, &[]),
        ],
    ];
    for padding in paddings {
        let mut facts = base.clone();
        facts.extend(padding.iter().cloned());
        take_cycles();
        let result = model.project(&facts).unwrap();
        assert!(take_cycles().met > 0, "the crossing is a cycle");
        verify_sampled(&model, &facts);
        assert_eq!(outcome(&result, 20), Outcome::Applied, "{padding:?}");
        assert_eq!(outcome(&result, 10), VOID, "{padding:?}");
        assert_eq!(outcome(&result, 30), Outcome::Applied);
    }
}

/// Q6: the Owner demotes Admin B; B backdates Admin acts and a Leave. The
/// Leave voids nothing but B's own facts, and B's Admin acts stay void.
#[test]
fn q6_a_backdated_leave_after_a_demotion_voids_only_the_leavers_facts() {
    let facts = [
        fact(1, A, B, Action::SetRole(Role::Editor)),
        fact(2, A, D, Action::SetRole(Role::Editor)),
        fact(3, B, C, Action::Remove),
        fact(4, B, B, Action::Leave),
        grant(5, F, G, Role::Editor, &[]),
    ];
    let result = verify_sampled(&office(), &facts);
    assert_eq!(role(&result, B), None);
    assert_eq!(role(&result, C), Some(Role::Editor));
    assert_eq!(role(&result, D), Some(Role::Editor));
    assert_eq!(role(&result, G), Some(Role::Editor));
    assert_eq!(outcome(&result, 3), VOID);
}

/// Q6b: the Owner promotes C while C leaves and an Admin removes C, all
/// concurrently. The Leave stands (the Owner's change meets a member who has
/// left, a standing no-op), the Admin's removal is not applied, and nothing
/// brings C back.
#[test]
fn q6b_a_promotion_concurrent_with_a_leave_resurrects_nobody() {
    let facts = [
        fact(1, A, C, Action::SetRole(Role::Admin)),
        fact(2, C, C, Action::Leave),
        fact(3, B, C, Action::Remove),
    ];
    let result = verify(&office(), &facts);
    assert_eq!(role(&result, C), None);
    assert_eq!(outcome(&result, 1), Outcome::Applied);
    assert_eq!(outcome(&result, 2), Outcome::Applied);
    assert_eq!(outcome(&result, 3), PRECEDENCE);
}

/// Q7: B removed, regranted and removed again, with backdated facts from
/// each generation and one naming a generation that never existed.
#[test]
fn q7_every_generation_of_a_removed_member_is_closed() {
    let g2 = Generation::Granted(FactId(2));
    let mut from_second = on(fact(11, B, D, Action::Remove), &[2]);
    from_second.issuer_generation = g2;
    let mut never = fact(12, B, D, Action::Remove);
    never.issuer_generation = Generation::Granted(FactId(999));
    let facts = [
        fact(1, A, B, Action::Remove),
        naming(
            on(fact(2, A, B, Action::Grant(Role::Admin)), &[1]),
            Generation::Initial,
            Some(1),
        ),
        naming(on(fact(3, A, B, Action::Remove), &[2]), g2, Some(2)),
        fact(10, B, C, Action::Remove),
        from_second,
        never,
    ];
    let result = verify_sampled(&office(), &facts);
    assert_eq!(role(&result, C), Some(Role::Editor));
    assert_eq!(role(&result, D), Some(Role::Viewer));
    assert_eq!(outcome(&result, 10), VOID);
    assert_eq!(outcome(&result, 11), VOID);
    assert_eq!(
        outcome(&result, 12),
        Outcome::RejectedAtBasis(Refusal::IssuerGeneration)
    );
}

/// Q8: a demoted Admin's backdated Cancel of the Owner's Editor invitation,
/// an Admin cancelling an invitation it has not seen, and an Admin
/// cancelling the Owner's Admin invitation: none applies.
#[test]
fn q8_no_admin_cancels_what_it_may_not() {
    let other = Invitation(71);
    let facts = [
        fact(1, A, A, Action::Issue(I, Role::Editor)),
        fact(2, A, B, Action::SetRole(Role::Editor)),
        on(fact(3, B, B, Action::Cancel(I)), &[1]),
        fact(4, F, F, Action::Cancel(other)),
        fact(5, A, A, Action::Issue(other, Role::Admin)),
        on(fact(6, F, F, Action::Cancel(other)), &[5]),
    ];
    let result = verify_sampled(&office(), &facts);
    assert_eq!(result.redeemable(I), Ok(FactId(1)));
    assert_eq!(result.redeemable(other), Ok(FactId(5)));
    assert_eq!(outcome(&result, 3), VOID);
    assert_eq!(
        outcome(&result, 4),
        Outcome::RejectedAtBasis(Refusal::InvitationUnknown)
    );
    assert_eq!(
        outcome(&result, 6),
        Outcome::RejectedAtBasis(Refusal::NotPermitted)
    );
}

/// F1 for invitations: an Admin's Issue of the instance the Owner issues
/// concurrently, and the Admin's Cancel of it, take no effect.
#[test]
fn the_owners_invitation_beats_a_concurrent_issue_or_cancel_of_the_same_instance() {
    let facts = [
        grant(50, F, G, Role::Editor, &[]),
        on(fact(60, A, A, Action::Issue(I, Role::Editor)), &[50]),
        fact(3, B, B, Action::Issue(I, Role::Editor)),
        on(fact(4, B, B, Action::Cancel(I)), &[3]),
    ];
    let result = verify(&office(), &facts);
    assert_eq!(outcome(&result, 3), PRECEDENCE);
    assert_eq!(outcome(&result, 4), PRECEDENCE);
    assert_eq!(result.redeemable(I), Ok(FactId(60)));
}

/// F1 at another generation: the Owner changed C as regranted by Admin F;
/// Admin B concurrently regranted C from the same tombstone with an ID that
/// sorts first. B's regrant would close the door on F's, which the Owner's
/// fact names, so it is not applied.
#[test]
fn an_owner_fact_keeps_the_regrant_it_built_on_against_a_concurrent_regrant() {
    let regranted = Generation::Granted(FactId(30));
    let facts = [
        fact(1, A, C, Action::Remove),
        naming(
            on(fact(30, F, C, Action::Grant(Role::Editor)), &[1]),
            Generation::Initial,
            Some(1),
        ),
        naming(
            on(fact(40, A, C, Action::SetRole(Role::Viewer)), &[30]),
            regranted,
            Some(30),
        ),
        naming(
            on(fact(3, B, C, Action::Grant(Role::Viewer)), &[1]),
            Generation::Initial,
            Some(1),
        ),
    ];
    let result = verify(&office(), &facts);
    assert_eq!(outcome(&result, 40), Outcome::Applied);
    assert_eq!(outcome(&result, 3), PRECEDENCE);
    assert_eq!(
        result.members[&C],
        Membership {
            generation: regranted,
            predecessor: Some(FactId(40)),
            role: Some(Role::Viewer),
        }
    );
}

/// A member's Leave is its own and is never blocked, but it cannot make an
/// Owner fact fail either: the Owner's regrant stands whichever of the
/// Owner's removal and the member's concurrent Leave (or a second device's
/// Leave) closed the generation.
#[test]
fn an_owner_regrant_stands_whichever_fact_closed_the_generation() {
    let regrant = |deps: &[u64], closed_by: u64| {
        naming(
            on(fact(70, A, C, Action::Grant(Role::Viewer)), deps),
            Generation::Initial,
            Some(closed_by),
        )
    };
    let facts = [
        grant(50, F, G, Role::Editor, &[]),
        on(fact(60, A, C, Action::Remove), &[50]),
        fact(5, C, C, Action::Leave),
        regrant(&[60], 60),
    ];
    let result = verify(&office(), &facts);
    assert_eq!(outcome(&result, 70), Outcome::Applied);
    assert_eq!(role(&result, C), Some(Role::Viewer));
    let facts = [
        fact(5, C, C, Action::Leave),
        fact(4, C, C, Action::Leave),
        regrant(&[5], 5),
    ];
    let result = verify(&office(), &facts);
    assert_eq!(outcome(&result, 70), Outcome::Applied);
    assert_eq!(role(&result, C), Some(Role::Viewer));
}

// ---------------------------------------------------------------------------
// The reviewer's fourth-round histories (W1, W2).
// ---------------------------------------------------------------------------

const DEFINED: Outcome = Outcome::RejectedAtBasis(Refusal::InvitationConflict);

/// W1: Admin F sees the Owner's Admin invitation, which it may not cancel,
/// and issues a second definition of the same instance to kill it by
/// conflict. An instance is defined once: F's Issue is refused at its basis,
/// F's Cancel is not permitted, and the invitation stays redeemable.
#[test]
fn w1_an_admin_cannot_kill_an_invitation_by_redefining_it() {
    let facts = [
        fact(1, A, A, Action::Issue(I, Role::Admin)),
        on(fact(2, F, F, Action::Issue(I, Role::Editor)), &[1]),
        on(fact(3, F, F, Action::Cancel(I)), &[1]),
    ];
    let result = verify(&office(), &facts);
    assert_eq!(outcome(&result, 2), DEFINED);
    assert_eq!(
        outcome(&result, 3),
        Outcome::RejectedAtBasis(Refusal::NotPermitted)
    );
    assert_eq!(result.redeemable(I), Ok(FactId(1)));
    // A removed Admin's backdated redefinition is refused the same way.
    let facts = [
        fact(1, A, A, Action::Issue(I, Role::Admin)),
        fact(4, A, B, Action::Remove),
        on(fact(2, B, B, Action::Issue(I, Role::Editor)), &[1]),
    ];
    let result = verify(&office(), &facts);
    assert_ne!(outcome(&result, 2), Outcome::Applied);
    assert_eq!(result.redeemable(I), Ok(FactId(1)));
    // A byte-identical duplicate of the Issue is the same fact.
    let issue = fact(1, A, A, Action::Issue(I, Role::Admin));
    let result = verify(&office(), &[issue.clone(), issue]);
    assert_eq!(result.redeemable(I), Ok(FactId(1)));
}

/// An Editor invitation one Admin issued cannot be redefined by another
/// Admin after seeing it, and a cancelled instance is never redefined.
/// Concurrent definitions still conflict.
#[test]
fn an_invitation_instance_is_defined_once() {
    let facts = [
        fact(1, B, B, Action::Issue(I, Role::Editor)),
        on(fact(2, F, F, Action::Issue(I, Role::Viewer)), &[1]),
    ];
    let result = verify(&office(), &facts);
    assert_eq!(outcome(&result, 2), DEFINED);
    assert_eq!(result.redeemable(I), Ok(FactId(1)));
    let facts = [
        fact(1, A, A, Action::Issue(I, Role::Editor)),
        on(fact(2, A, A, Action::Cancel(I)), &[1]),
        on(fact(3, A, A, Action::Issue(I, Role::Editor)), &[2]),
    ];
    let result = verify(&office(), &facts);
    assert_eq!(outcome(&result, 3), DEFINED);
    assert_eq!(result.redeemable(I), Err(Refusal::InvitationCancelled));
    let facts = [
        fact(1, B, B, Action::Issue(I, Role::Editor)),
        fact(2, F, F, Action::Issue(I, Role::Viewer)),
    ];
    let result = verify(&office(), &facts);
    assert_eq!(result.redeemable(I), Err(Refusal::InvitationConflict));
}

/// W2, a known limitation: the Owner's devices disagree about B (one demotes
/// B, after which Admin F removes B; the other removes B and regrants B).
/// The fixpoint cycles; the outcome taken applies the most Owner facts (30
/// and 20) and is not a fixpoint: F's removal applies too, concurrently
/// with the Owner's applied regrant of the same member. Nobody gains
/// authority. This asserts today's outcome.
#[test]
fn w2_known_limitation_a_cycle_may_apply_a_member_change_beside_the_owners() {
    let facts = [
        fact(30, A, B, Action::SetRole(Role::Editor)),
        after(fact(10, F, B, Action::Remove), &[30], Some(30)),
        fact(40, A, B, Action::Remove),
        after(fact(20, A, B, Action::Grant(Role::Editor)), &[40], Some(40)),
    ];
    take_cycles();
    let result = office().project(&facts).unwrap();
    assert!(take_cycles().met > 0);
    verify(&office(), &facts);
    for id in [30, 20, 10] {
        assert_eq!(outcome(&result, id), Outcome::Applied, "{id}");
    }
    assert_ne!(outcome(&result, 40), Outcome::Applied);
    assert_eq!(role(&result, B), Some(Role::Editor));
}

// ---------------------------------------------------------------------------
// Generated finite histories.
// ---------------------------------------------------------------------------

/// The author of each generated fact names what its own causal basis shows.
fn author(model: &Model, facts: &mut [Fact]) {
    for index in 0..facts.len() {
        let basis = spec(model.initial(), &ancestor_facts(facts, &facts[index]));
        let target = basis.members.get(&facts[index].target).copied();
        if matches!(
            facts[index].action,
            Action::Grant(_) | Action::SetRole(_) | Action::Remove | Action::Leave
        ) {
            facts[index].expected = target.map(|member| Expected {
                generation: member.generation,
                predecessor: member.predecessor,
            });
        }
    }
}

fn materialize(steps: &[(Profile, Profile, Action)], ids: &[u64], graph: u32) -> Vec<Fact> {
    let mut facts: Vec<_> = steps
        .iter()
        .zip(ids)
        .map(|((issuer, target, action), id)| fact(*id, *issuer, *target, *action))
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

fn management_steps() -> Vec<(Profile, Profile, Action)> {
    let mut steps = Vec::new();
    for issuer in [A, B, C] {
        for target in [A, B, C] {
            if target != issuer {
                steps.push((issuer, target, Action::Remove));
                for role in [Role::Viewer, Role::Admin] {
                    steps.push((issuer, target, Action::SetRole(role)));
                }
            }
        }
        steps.push((issuer, issuer, Action::Leave));
        steps.push((issuer, D, Action::Grant(Role::Editor)));
        steps.push((issuer, issuer, Action::Issue(I, Role::Editor)));
        steps.push((issuer, issuer, Action::Cancel(I)));
        steps.push((issuer, issuer, Action::SetAppearance));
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

fn generate(
    ids: &[u64],
    mixes: &[(Role, Role)],
    alphabet: impl Fn(usize) -> Vec<(Profile, Profile, Action)>,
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
            for graph in 0..shapes {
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
fn finite_two_fact_histories_in_every_role_mix() {
    let per_slot = management_steps().len();
    assert_eq!(
        generate(&[20, 10], &ALL_MIXES, |_| management_steps()),
        9 * per_slot * per_slot * 2
    );
}

const MANAGEMENT_MIXES: [(Role, Role); 2] =
    [(Role::Admin, Role::Admin), (Role::Admin, Role::Editor)];

#[test]
fn finite_three_fact_histories() {
    let per_slot = management_steps().len();
    let cases = generate(&[30, 10, 20], &MANAGEMENT_MIXES, |_| management_steps());
    assert_eq!(cases, 2 * per_slot.pow(3) * 8);
}

/// Run with `cargo test --locked -p koru-collab-governance --lib -- --ignored`.
#[test]
#[ignore = "largest bound; many minutes in the optimized test profile"]
fn finite_three_fact_histories_in_every_role_mix() {
    let per_slot = management_steps().len();
    let cases = generate(&[30, 10, 20], &ALL_MIXES, |_| management_steps());
    assert_eq!(cases, 9 * per_slot.pow(3) * 8);
}

/// Around an Owner removal or demotion of Admin B: three more facts by B,
/// by the Owner (a second device: another removal, a rename that may have
/// synced B's acts, a promotion, a regrant of B) and by Admin C (a removal,
/// a regrant of B), in every shape — the shapes of D1, D2, R5, the crossing
/// and Owner precedence within four facts.
fn around_a_removal(slot: usize) -> Vec<(Profile, Profile, Action)> {
    if slot == 0 {
        return vec![
            (A, B, Action::Remove),
            (A, B, Action::SetRole(Role::Editor)),
        ];
    }
    vec![
        (B, D, Action::Grant(Role::Editor)),
        (B, E, Action::SetRole(Role::Viewer)),
        (B, B, Action::Leave),
        (A, A, Action::SetAppearance),
        (A, B, Action::Remove),
        (A, E, Action::SetRole(Role::Admin)),
        (A, B, Action::Grant(Role::Viewer)),
        (C, E, Action::Remove),
        (C, B, Action::Remove),
        (C, B, Action::Grant(Role::Editor)),
    ]
}

/// Every four-fact history around a removal, and for each one whose
/// projection meets a fixpoint cycle, the same history with member facts
/// added (follow-ups by Admin C after everything, and an unrelated grant by
/// C concurrent with everything): the four facts' outcomes never move.
#[test]
fn finite_four_fact_histories_around_a_removal() {
    let model = crew(&[
        (A, Role::Owner),
        (B, Role::Admin),
        (C, Role::Admin),
        (E, Role::Editor),
    ]);
    let ids = [30, 10, 40, 20];
    let alphabets: Vec<_> = (0..4).map(around_a_removal).collect();
    let mut cases = 0;
    let mut cycles = Cycles::default();
    for a in &alphabets[0] {
        for b in &alphabets[1] {
            for c in &alphabets[2] {
                for d in &alphabets[3] {
                    for graph in 0..64 {
                        let mut facts = materialize(&[*a, *b, *c, *d], &ids, graph);
                        author(&model, &mut facts);
                        take_cycles();
                        let alone = model.project(&facts).unwrap();
                        let seen = take_cycles();
                        verify(&model, &facts);
                        cases += 1;
                        if seen.met == 0 {
                            continue;
                        }
                        println!("cycle {seen:?}: {facts:?}");
                        cycles.met += 1;
                        cycles.ties += usize::from(seen.ties > 0);
                        cycles.involving_members += usize::from(seen.involving_members > 0);
                        let everything: Vec<u64> = ids.to_vec();
                        let mut padded = facts.clone();
                        padded.push(on(
                            fact(60, C, E, Action::SetRole(Role::Editor)),
                            &everything,
                        ));
                        padded.push(on(fact(61, C, E, Action::SetRole(Role::Viewer)), &[60]));
                        padded.push(grant(1, C, G, Role::Viewer, &[]));
                        author(&model, &mut padded);
                        let steered = model.project(&padded).unwrap();
                        for id in ids {
                            assert_eq!(
                                outcome(&steered, id),
                                outcome(&alone, id),
                                "member facts steered the crossing: {padded:?}"
                            );
                        }
                    }
                }
            }
        }
    }
    assert_eq!(cases, 2 * 10 * 10 * 10 * 64);
    println!("four facts around a removal: {cases} histories; cycles {cycles:?}");
}

// ---------------------------------------------------------------------------
// P5: the adversary.
// ---------------------------------------------------------------------------

/// One adversary: an honest history and a member signing against it.
///
/// Lawful authority versus backdating: an attacker whose authority was ended
/// or reduced holds nothing lawful beyond its own Leave, so every forged fact
/// is checked. A current Admin keeps lawful authority over Editors, Viewers
/// and invitations no concurrent Owner decision touched; the generator
/// therefore forges, for it, only acts on what the Owner decided
/// concurrently — members the Owner raised, demoted or removed, within the
/// Admin's reach or beyond it, the Owner itself, and the Owner's invitation —
/// and only concurrent with those decisions (it may depend on nothing the
/// Owner decided), so that any effect would be an override, never a lawful
/// act. A second member supplies the unrelated fact the Owner's decisions
/// depend on, so that they become ready late in replay.
struct Scene {
    name: &'static str,
    model: Model,
    attacker: Profile,
    generation: Generation,
    honest: Vec<Fact>,
    targets: Vec<Profile>,
    forgeries: Vec<Action>,
    /// May the forged chain depend on honest facts.
    holds: bool,
}

fn scenes() -> Vec<Scene> {
    let five = || {
        crew(&[
            (A, Role::Owner),
            (B, Role::Admin),
            (C, Role::Admin),
            (D, Role::Editor),
            (E, Role::Viewer),
        ])
    };
    let six = || {
        crew(&[
            (A, Role::Owner),
            (B, Role::Admin),
            (C, Role::Admin),
            (D, Role::Editor),
            (E, Role::Viewer),
            (P, Role::Admin),
        ])
    };
    let every = vec![
        Action::Remove,
        Action::SetRole(Role::Viewer),
        Action::SetRole(Role::Editor),
        Action::Grant(Role::Editor),
        Action::Leave,
        Action::Issue(I, Role::Editor),
        Action::Cancel(I),
        Action::SetAppearance,
    ];
    vec![
        Scene {
            name: "removed Admin",
            model: five(),
            attacker: B,
            generation: Generation::Initial,
            honest: vec![
                fact(50, A, B, Action::Remove),
                grant(51, C, Profile(6), Role::Editor, &[50]),
            ],
            targets: vec![C, D, E, Profile(6)],
            forgeries: every.clone(),
            holds: true,
        },
        Scene {
            name: "demoted Admin",
            model: five(),
            attacker: B,
            generation: Generation::Initial,
            honest: vec![
                fact(50, A, B, Action::SetRole(Role::Editor)),
                on(fact(51, C, E, Action::SetRole(Role::Editor)), &[50]),
            ],
            targets: vec![C, D, E],
            forgeries: every.clone(),
            holds: true,
        },
        Scene {
            name: "removed Editor",
            model: five(),
            attacker: D,
            generation: Generation::Initial,
            honest: vec![fact(50, B, D, Action::Remove)],
            targets: vec![B, C, E],
            forgeries: every.clone(),
            holds: true,
        },
        Scene {
            name: "regranted member from the closed generation",
            model: five(),
            attacker: B,
            generation: Generation::Initial,
            honest: vec![
                fact(50, A, B, Action::Remove),
                after(fact(51, A, B, Action::Grant(Role::Viewer)), &[50], Some(50)),
            ],
            targets: vec![C, D, E],
            forgeries: every,
            holds: true,
        },
        // The Q1 shape: the Owner's decisions depend on an unrelated fact by
        // a second member (Admin P), so they become ready only after the
        // attacker's facts in replay. Decisions beyond the attacker's reach
        // (D to Admin, Admin B down) and within it (Viewer E removed, an
        // Editor invitation).
        Scene {
            name: "current Admin against the Owner's concurrent decisions",
            model: six(),
            attacker: C,
            generation: Generation::Initial,
            honest: vec![
                on(fact(50, A, D, Action::SetRole(Role::Admin)), &[40]),
                grant(40, P, Profile(9), Role::Viewer, &[]),
                on(fact(51, A, B, Action::SetRole(Role::Editor)), &[40]),
                on(fact(52, A, E, Action::Remove), &[40]),
                on(fact(53, A, A, Action::Issue(I, Role::Editor)), &[40]),
            ],
            targets: vec![A, B, D, E],
            forgeries: vec![
                Action::Remove,
                Action::SetRole(Role::Viewer),
                Action::SetRole(Role::Editor),
                Action::Issue(I, Role::Editor),
                Action::Cancel(I),
            ],
            holds: false,
        },
        // The Q2 shape: one Owner device removed Admin B; another, which
        // held an unrelated fact by Admin P, saw B's concurrent grant and
        // demoted D. The attacker tries to make that Owner fact stale and so
        // un-ratify B's grant.
        Scene {
            name: "current Admin un-sparing ratified work",
            model: six(),
            attacker: C,
            generation: Generation::Initial,
            honest: vec![
                fact(10, A, B, Action::Remove),
                grant(11, B, Profile(6), Role::Editor, &[]),
                grant(40, P, Profile(9), Role::Viewer, &[]),
                on(fact(50, A, D, Action::SetRole(Role::Viewer)), &[11, 40]),
            ],
            targets: vec![D, Profile(6)],
            forgeries: vec![
                Action::Remove,
                Action::SetRole(Role::Viewer),
                Action::SetRole(Role::Editor),
            ],
            holds: false,
        },
    ]
}

#[test]
fn p5_a_member_without_authority_acting_alone_changes_nothing_else() {
    let mut cases = 0;
    for scene in scenes() {
        let reference = scene.model.project(&scene.honest).unwrap();
        let held: Vec<FactId> = scene.honest.iter().map(|f| f.id).collect();
        let mut chains: Vec<Vec<(Profile, Action)>> = Vec::new();
        let singles: Vec<(Profile, Action)> = scene
            .forgeries
            .iter()
            .flat_map(|action| {
                let targets: Vec<Profile> = match action {
                    Action::Leave
                    | Action::Issue(..)
                    | Action::Cancel(_)
                    | Action::SetAppearance => {
                        vec![scene.attacker]
                    }
                    Action::Grant(_) => vec![Profile(7)],
                    _ => scene.targets.clone(),
                };
                targets.into_iter().map(move |t| (t, *action))
            })
            .collect();
        for x in &singles {
            chains.push(vec![*x]);
            for y in &singles {
                chains.push(vec![*x, *y]);
            }
        }
        // Three-fact chains over the first members of the alphabet, which
        // cover a reduction, a role change and a grant or Leave each.
        let short: Vec<(Profile, Action)> = singles.iter().step_by(3).copied().collect();
        for x in &short {
            for y in &short {
                for z in &short {
                    chains.push(vec![*x, *y, *z]);
                }
            }
        }
        let masks = if scene.holds { 1u32 << held.len() } else { 1 };
        for chain in &chains {
            for mask in 0..masks {
                // IDs sorting before every honest fact, or after; with or
                // without a second Owner device that synced the forgeries.
                for (first, synced) in [(true, false), (false, false), (true, true), (false, true)]
                {
                    let deps: Vec<u64> = held
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| mask & (1 << i) != 0)
                        .map(|(_, id)| id.0)
                        .collect();
                    let mut facts = scene.honest.clone();
                    let mut previous: Option<u64> = None;
                    let mut forged_ids = BTreeSet::new();
                    for (offset, (target, action)) in chain.iter().enumerate() {
                        let id = if first {
                            1 + offset as u64
                        } else {
                            91 + offset as u64
                        };
                        let mut forged = fact(id, scene.attacker, *target, *action);
                        forged.issuer_generation = scene.generation;
                        forged.dependencies = deps.iter().map(|d| FactId(*d)).collect();
                        if let Some(p) = previous {
                            forged.dependencies.insert(FactId(p));
                        }
                        // The forger names the target state its chosen basis shows.
                        let seen = scene
                            .model
                            .project(&ancestor_facts(&facts, &forged))
                            .unwrap();
                        let state = seen.members.get(target).copied();
                        if matches!(
                            action,
                            Action::Grant(_) | Action::SetRole(_) | Action::Remove | Action::Leave
                        ) {
                            forged.expected = state.map(|m| Expected {
                                generation: m.generation,
                                predecessor: m.predecessor,
                            });
                        }
                        forged_ids.insert(forged.id);
                        previous = Some(id);
                        facts.push(forged);
                    }
                    if synced {
                        // A second Owner device synced the forgeries and
                        // signs a removal of someone the honest history
                        // already removed or changed: lawful at its basis,
                        // failing in replay (the D1 shape).
                        let duplicate = scene.honest[0].clone();
                        let mut again = duplicate.clone();
                        again.id = FactId(500);
                        again.dependencies = forged_ids.clone();
                        facts.push(again);
                    }
                    let result = scene.model.project(&facts).unwrap();
                    let mut reversed = facts.clone();
                    reversed.reverse();
                    assert_eq!(result, scene.model.project(&reversed).unwrap());
                    cases += 1;
                    assert_eq!(result.owner(), A, "{}: {facts:?}", scene.name);
                    assert_eq!(
                        result.redeemable(I),
                        reference.redeemable(I),
                        "{}: {facts:?}",
                        scene.name
                    );
                    for (who, member) in &reference.members {
                        if *who != scene.attacker {
                            assert_eq!(
                                role(&result, *who),
                                member.role,
                                "{}: {facts:?}",
                                scene.name
                            );
                        }
                    }
                    for id in &held {
                        assert_eq!(
                            result.outcomes[id] == Outcome::Applied,
                            reference.outcomes[id] == Outcome::Applied,
                            "{}: honest {id:?} moved: {facts:?}",
                            scene.name
                        );
                    }
                    if synced {
                        assert_ne!(
                            result.outcomes[&FactId(500)],
                            Outcome::Applied,
                            "{}: {facts:?}",
                            scene.name
                        );
                    }
                    // Nothing forged applies but the attacker's own Leave.
                    for id in &forged_ids {
                        let forged = facts.iter().find(|f| f.id == *id).unwrap();
                        if result.outcomes[id] == Outcome::Applied {
                            assert_eq!(
                                forged.action,
                                Action::Leave,
                                "{}: a forgery applied: {forged:?} in {facts:?}",
                                scene.name
                            );
                        }
                    }
                }
            }
        }
    }
    println!("P5: {cases} adversarial histories");
}
