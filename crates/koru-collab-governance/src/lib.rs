// SPDX-License-Identifier: MPL-2.0

//! Executable collaboration governance model, not a signed-fact ingress API.
//!
//! Inputs stand for immutable, content-identified facts whose resource, Profile,
//! device binding and signatures have already been verified. Numeric identities
//! are finite-model symbols, not a wire encoding. See the crate README for the
//! rules, the finite evidence and the production limits.

use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Profile(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct FactId(pub u64);

/// Finite-model symbol for one signed invitation instance. Never a bearer
/// token, wire identifier or claim slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Invitation(pub u64);

/// Ordered by authority. A workspace has exactly one Owner, the Profile named
/// at genesis, for its whole life.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Role {
    Viewer,
    Editor,
    Admin,
    Owner,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Generation {
    Initial,
    Granted(FactId),
}

/// A role change preserves generation; removal preserves it in a tombstone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Membership {
    pub generation: Generation,
    pub predecessor: Option<FactId>,
    pub role: Option<Role>,
}

pub type Members = BTreeMap<Profile, Membership>;

/// None means never admitted, not removed. Regrant must name the tombstone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Expected {
    pub generation: Generation,
    pub predecessor: Option<FactId>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    /// Owner-only nonmembership action. Payload and appearance projection live
    /// with the production domain; this never advances a member predecessor.
    SetAppearance,
    /// Invitation policy; never advances a member predecessor or generation.
    /// Carries the role the invitation offers; see [`can_offer_role`].
    Issue(Invitation, Role),
    /// Terminal for the instance; judged against the Issues it has seen.
    Cancel(Invitation),
    Grant(Role),
    SetRole(Role),
    Remove,
    Leave,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Fact {
    pub id: FactId,
    pub issuer: Profile,
    pub issuer_generation: Generation,
    pub target: Profile,
    pub expected: Option<Expected>,
    pub action: Action,
    /// A causal frontier; its transitive closure is the fact's observed basis.
    pub dependencies: BTreeSet<FactId>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    IssuerGeneration,
    IssuerInactive,
    /// The issuer's role may not take this action on this target or role.
    NotPermitted,
    /// Leave names someone else.
    LeaveOtherMember,
    TargetGeneration,
    TargetPredecessor,
    TargetAlreadyActive,
    TargetInactive,
    /// Nobody grants, promotes to, changes, demotes or removes the Owner.
    OwnerProtected,
    /// The Owner cannot Leave.
    OwnerCannotLeave,
    InvitationUnknown,
    /// More than one distinct applied definition of one instance; or, at a
    /// fact's basis, an Issue of an instance already defined there.
    InvitationConflict,
    InvitationCancelled,
    /// Issued under authority that an applied removal or demotion by the
    /// Owner, or the member's own applied Leave, concurrent with it, ended or
    /// reduced, and seen by no applied Owner fact concurrent with that ending.
    OutsideRemovalLine,
    /// A grant, role change or removal of a member, or an Issue or Cancel of
    /// an invitation, by anyone but the Owner, concurrent with the Owner's
    /// applied fact on the same member or invitation.
    OwnerPrecedence,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    Applied,
    PendingDependencies(BTreeSet<FactId>),
    /// Includes descendants whose basis contains a cycle.
    MalformedCausalCycle,
    RejectedAtBasis(Refusal),
    RejectedAtProjection(Refusal),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Projection {
    pub members: Members,
    pub outcomes: BTreeMap<FactId, Outcome>,
    /// The deterministic traversal, including refused facts.
    pub order: Vec<FactId>,
    /// Derived from applied Issue/Cancel facts only.
    pub invitations: BTreeMap<Invitation, InvitationState>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InvitationState {
    /// Every applied Issue fact for this instance, with its issuer and that
    /// issuer's membership generation. Both records of a conflict remain.
    pub issued: BTreeMap<FactId, (Profile, Generation, Role)>,
    /// Every applied Cancel. Any one is terminal for the instance.
    pub cancelled: BTreeSet<FactId>,
}

impl Projection {
    /// The Owner: the Profile named at genesis, always.
    pub fn owner(&self) -> Profile {
        let mut owners = self
            .members
            .iter()
            .filter(|(_, member)| member.role == Some(Role::Owner))
            .map(|(profile, _)| *profile);
        let owner = owners.next().expect("a workspace always has its Owner");
        debug_assert!(owners.next().is_none(), "a workspace has one Owner");
        owner
    }

    /// New-redemption eligibility at this projection's cut. Exact replay of an
    /// already durable result never asks this question again.
    pub fn redeemable(&self, invitation: Invitation) -> Result<FactId, Refusal> {
        let state = self
            .invitations
            .get(&invitation)
            .ok_or(Refusal::InvitationUnknown)?;
        if !state.cancelled.is_empty() {
            return Err(Refusal::InvitationCancelled);
        }
        let mut issued = state.issued.iter();
        let (fact, (issuer, generation, offered)) =
            issued.next().ok_or(Refusal::InvitationUnknown)?;
        if issued.next().is_some() {
            return Err(Refusal::InvitationConflict);
        }
        let member = self.members.get(issuer).ok_or(Refusal::IssuerInactive)?;
        if member.generation != *generation {
            return Err(Refusal::IssuerGeneration);
        }
        match member.role {
            None => Err(Refusal::IssuerInactive),
            Some(role) if can_offer_role(role, *offered) => Ok(*fact),
            Some(_) => Err(Refusal::NotPermitted),
        }
    }
}

// ---------------------------------------------------------------------------
// The role rules. Every authorization decision in this crate, and in the Store
// that adopts it, goes through these functions; nothing compares roles inline.
// ---------------------------------------------------------------------------

/// Who may issue or cancel an invitation, and sign a redeeming Grant within
/// [`can_offer_role`].
pub fn can_manage_invitations(role: Role) -> bool {
    matches!(role, Role::Owner | Role::Admin)
}

/// Which role a member may give someone else: by invitation, by Grant, or by
/// a role change. The Owner gives Viewer, Editor or Admin; an Admin gives
/// Viewer or Editor; nobody gives Owner.
pub fn can_offer_role(issuer: Role, offered: Role) -> bool {
    match issuer {
        Role::Owner => matches!(offered, Role::Viewer | Role::Editor | Role::Admin),
        Role::Admin => matches!(offered, Role::Viewer | Role::Editor),
        Role::Editor | Role::Viewer => false,
    }
}

/// Whether a member may change or remove someone who holds `target`. A role
/// a member may give is exactly a role it may manage; nobody manages the
/// Owner, and an Admin does not manage another Admin.
pub fn can_manage_member(issuer: Role, target: Role) -> bool {
    can_offer_role(issuer, target)
}

/// Open product question (Q41, R6): which invitations a member may cancel.
/// Default: one offering a role the canceller may itself offer, so the Owner
/// cancels any and an Admin only Editor and Viewer invitations.
pub fn can_cancel_invitation(canceller: Role, offered: Role) -> bool {
    can_offer_role(canceller, offered)
}

pub fn can_set_appearance(role: Role) -> bool {
    matches!(role, Role::Owner)
}

pub fn can_leave(role: Role) -> bool {
    !matches!(role, Role::Owner)
}

/// Who may write shared content. Not used by the reducer itself; it is here
/// so every role rule lives in one place.
pub fn can_write_content(role: Role) -> bool {
    matches!(role, Role::Editor | Role::Admin | Role::Owner)
}

/// Open product question (Q41, R5): whether "seen by the Owner" means seen by
/// any applied Owner fact concurrent with a removal, not only by the removing
/// fact. Default: yes.
pub fn owner_sight_spans_devices() -> bool {
    true
}

/// What a fact acts on, for Owner precedence: a member (Grant, role change,
/// removal) or an invitation instance (Issue, Cancel). Appearance and a
/// member's own Leave act on nothing another member could also change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Subject {
    Member(Profile),
    Invitation(Invitation),
}

fn subject(fact: &Fact) -> Option<Subject> {
    match fact.action {
        Action::Grant(_) | Action::SetRole(_) | Action::Remove => {
            Some(Subject::Member(fact.target))
        }
        Action::Issue(invitation, _) | Action::Cancel(invitation) => {
            Some(Subject::Invitation(invitation))
        }
        Action::SetAppearance | Action::Leave => None,
    }
}

/// The permission matrix alone, from the issuer's role and the target's role
/// at the time: no generation, predecessor or invitation state.
fn permits(role: Role, action: Action, target: Option<Role>) -> bool {
    match action {
        Action::SetAppearance => can_set_appearance(role),
        Action::Issue(_, offered) => can_offer_role(role, offered),
        Action::Cancel(_) => can_manage_invitations(role),
        Action::Grant(offered) => target.is_none() && can_offer_role(role, offered),
        Action::SetRole(offered) => {
            target.is_some_and(|held| can_manage_member(role, held))
                && can_offer_role(role, offered)
        }
        Action::Remove => target.is_some_and(|held| can_manage_member(role, held)),
        Action::Leave => can_leave(role),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputError {
    NoInitialOwner,
    SeveralInitialOwners,
    DuplicateInitialProfile(Profile),
    ConflictingFactId(FactId),
}

/// Trusted initial cut with exactly one Owner. This is not an API for minting
/// production genesis.
#[derive(Clone, Debug)]
pub struct Model {
    initial: Members,
    owner: Profile,
}

/// What a fact's own causal basis says about it. Everything here depends only
/// on the fact's ancestors, so it never changes when concurrent facts arrive.
struct Basis {
    ancestors: BTreeSet<FactId>,
    outcome: Result<(), Refusal>,
    reducing: bool,
    issuer_role: Option<Role>,
    target_role: Option<Role>,
    target_generation: Option<Generation>,
}

impl Model {
    pub fn new(initial: impl IntoIterator<Item = (Profile, Role)>) -> Result<Self, InputError> {
        let mut members = Members::new();
        for (profile, role) in initial {
            if members
                .insert(
                    profile,
                    Membership {
                        generation: Generation::Initial,
                        predecessor: None,
                        role: Some(role),
                    },
                )
                .is_some()
            {
                return Err(InputError::DuplicateInitialProfile(profile));
            }
        }
        let owners: Vec<Profile> = members
            .iter()
            .filter(|(_, member)| member.role == Some(Role::Owner))
            .map(|(profile, _)| *profile)
            .collect();
        match owners.as_slice() {
            [] => Err(InputError::NoInitialOwner),
            [owner] => Ok(Self {
                owner: *owner,
                initial: members,
            }),
            _ => Err(InputError::SeveralInitialOwners),
        }
    }

    pub fn initial(&self) -> &Members {
        &self.initial
    }

    /// Recompute from the complete known set. Never append to an old projection:
    /// a late branch can change earlier outcomes while keeping the facts intact.
    pub fn project(&self, facts: &[Fact]) -> Result<Projection, InputError> {
        let mut index = BTreeMap::new();
        for fact in facts {
            if let Some(previous) = index.insert(fact.id, fact) {
                if previous != fact {
                    return Err(InputError::ConflictingFactId(fact.id));
                }
            }
        }
        let mut outcomes = BTreeMap::new();
        let mut closures = BTreeMap::new();
        for id in index.keys() {
            let mut ancestors = BTreeSet::new();
            let mut missing = BTreeSet::new();
            let mut active = BTreeSet::new();
            let mut complete = BTreeSet::new();
            let cyclic = collect(
                *id,
                &index,
                &mut ancestors,
                &mut missing,
                &mut active,
                &mut complete,
            );
            if cyclic {
                outcomes.insert(*id, Outcome::MalformedCausalCycle);
            } else if !missing.is_empty() {
                outcomes.insert(*id, Outcome::PendingDependencies(missing));
            } else {
                ancestors.remove(id);
                closures.insert(*id, ancestors);
            }
        }

        // Ancestor count gives a topological order for computing basis metadata.
        let mut ids: Vec<_> = closures.keys().copied().collect();
        ids.sort_by_key(|id| (closures[id].len(), *id));
        let mut bases = BTreeMap::new();
        for id in ids {
            let ancestors = closures.remove(&id).expect("known closure");
            let view = self.evaluate(&ancestors, &index, &bases);
            let fact = index[&id];
            let outcome = check(&view, fact, &index, None);
            let issuer_role = view
                .members
                .get(&fact.issuer)
                .and_then(|member| member.role);
            let target = view.members.get(&fact.target);
            let target_role = target.and_then(|member| member.role);
            let reducing = match fact.action {
                Action::Remove | Action::Leave => true,
                Action::SetRole(role) => target_role.is_some_and(|old| role < old),
                _ => false,
            };
            bases.insert(
                id,
                Basis {
                    ancestors,
                    outcome,
                    reducing,
                    issuer_role,
                    target_role,
                    target_generation: target.map(|member| member.generation),
                },
            );
        }
        let all = bases.keys().copied().collect();
        let mut projection = self.evaluate(&all, &index, &bases);
        projection.outcomes.extend(outcomes);
        Ok(projection)
    }

    /// The projection of a complete, dependency-closed subset whose members
    /// all have a computed basis.
    ///
    /// The removal line and Owner precedence are drawn only by facts that
    /// apply: the Owner's facts and members' own Leaves. Which of them apply
    /// depends on those rules, so the set is found as a fixpoint: start from
    /// every basis-lawful one, replay, keep the ones that applied, and repeat
    /// until the set is stable. If the sequence cycles instead, the outcome
    /// in the cycle in which the most Owner facts apply is taken, ties broken
    /// by the set of applied Owner facts: the choice depends only on facts no
    /// member can sign.
    fn evaluate(
        &self,
        included: &BTreeSet<FactId>,
        index: &BTreeMap<FactId, &Fact>,
        bases: &BTreeMap<FactId, Basis>,
    ) -> Projection {
        // The facts that may draw: the Owner's, and every member's own Leave.
        let owner_facts: BTreeSet<FactId> = included
            .iter()
            .copied()
            .filter(|id| {
                bases[id].outcome.is_ok()
                    && (index[id].issuer == self.owner || index[id].action == Action::Leave)
            })
            .collect();
        let mut drawing = owner_facts.clone();
        let mut tried: Vec<(BTreeSet<FactId>, Projection)> = Vec::new();
        loop {
            let (outside, blocked) = self.rules(included, index, bases, &drawing);
            let projection = replay(
                self.initial.clone(),
                included,
                index,
                bases,
                &outside,
                &blocked,
            );
            let applied: BTreeSet<FactId> = owner_facts
                .iter()
                .copied()
                .filter(|id| projection.outcomes.get(id) == Some(&Outcome::Applied))
                .collect();
            if applied == drawing {
                return projection;
            }
            if let Some(start) = tried.iter().position(|(set, _)| *set == applied) {
                tried.push((drawing, projection));
                let owners = |projection: &Projection| -> BTreeSet<FactId> {
                    projection
                        .outcomes
                        .iter()
                        .filter(|(id, outcome)| {
                            **outcome == Outcome::Applied && index[id].issuer == self.owner
                        })
                        .map(|(id, _)| *id)
                        .collect()
                };
                let cycle: Vec<_> = tried.into_iter().skip(start).collect();
                #[cfg(test)]
                record_cycle(&cycle, &owners, &|id| index[id].issuer == self.owner);
                return cycle
                    .into_iter()
                    .min_by(|(_, pa), (_, pb)| {
                        let (a, b) = (owners(pa), owners(pb));
                        b.len().cmp(&a.len()).then_with(|| a.iter().cmp(b.iter()))
                    })
                    .map(|(_, projection)| projection)
                    .expect("a cycle has members");
            }
            tried.push((drawing, projection));
            drawing = applied;
        }
    }

    /// The removal line and Owner precedence, drawn by the given facts.
    ///
    /// - Removal line: an Owner removal or demotion of a member, or the
    ///   member's own Leave, at the member's generation, makes every fact of
    ///   that member at that generation concurrent with it, other than a
    ///   Leave, that needs more than the role it keeps, outside the line,
    ///   unless an Owner fact of the set concurrent with that ending fact has
    ///   it in its causal closure (R5). Each ending's line is judged on its
    ///   own; a fact must survive every line that covers it.
    /// - Owner precedence: a grant, role change or removal of a member, or an
    ///   Issue or Cancel of an invitation, by anyone but the Owner, is
    ///   blocked when an Owner fact of the set, concurrent with it, acts on
    ///   the same member (at any generation) or the same invitation.
    fn rules(
        &self,
        included: &BTreeSet<FactId>,
        index: &BTreeMap<FactId, &Fact>,
        bases: &BTreeMap<FactId, Basis>,
        drawing: &BTreeSet<FactId>,
    ) -> (BTreeSet<FactId>, BTreeSet<FactId>) {
        let concurrent = |a: &FactId, b: &FactId| {
            a != b && !bases[a].ancestors.contains(b) && !bases[b].ancestors.contains(a)
        };
        let mut outside = BTreeSet::new();
        let mut blocked = BTreeSet::new();
        for ending in drawing {
            let fact = index[ending];
            let basis = &bases[ending];
            let (member, generation, keeps) = match fact.action {
                Action::Leave => (fact.issuer, fact.issuer_generation, None),
                Action::Remove if fact.issuer == self.owner => {
                    let Some(generation) = basis.target_generation else {
                        continue;
                    };
                    (fact.target, generation, None)
                }
                Action::SetRole(role)
                    if fact.issuer == self.owner
                        && basis.target_role.is_some_and(|old| role < old) =>
                {
                    let Some(generation) = basis.target_generation else {
                        continue;
                    };
                    (fact.target, generation, Some(role))
                }
                _ => continue,
            };
            for id in included {
                let fact = index[id];
                if fact.issuer != member
                    || fact.issuer_generation != generation
                    || fact.action == Action::Leave
                    || !concurrent(id, ending)
                    || keeps.is_some_and(|role| permits(role, fact.action, bases[id].target_role))
                {
                    continue;
                }
                let seen = owner_sight_spans_devices()
                    && drawing.iter().any(|other| {
                        other != ending
                            && index[other].issuer == self.owner
                            && concurrent(other, ending)
                            && bases[other].ancestors.contains(id)
                    });
                if !seen {
                    outside.insert(*id);
                }
            }
        }
        for id in included {
            let fact = index[id];
            let Some(acts_on) = subject(fact).filter(|_| fact.issuer != self.owner) else {
                continue;
            };
            if drawing.iter().any(|other| {
                index[other].issuer == self.owner
                    && subject(index[other]) == Some(acts_on)
                    && concurrent(other, id)
            }) {
                blocked.insert(*id);
            }
        }
        (outside, blocked)
    }
}

/// Test instrumentation for the fixpoint's cycles.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Cycles {
    /// Cycles met.
    met: usize,
    /// Cycles in which two outcomes applied the same Owner facts: a tie the
    /// Owner-fact rule alone does not break.
    ties: usize,
    /// Cycles in which some member's fact (not the Owner's) changes outcome
    /// between the alternatives, rather than only the Owner's own facts.
    involving_members: usize,
}

#[cfg(test)]
thread_local! {
    static CYCLES: std::cell::Cell<Cycles> = const {
        std::cell::Cell::new(Cycles { met: 0, ties: 0, involving_members: 0 })
    };
}

#[cfg(test)]
fn record_cycle(
    cycle: &[(BTreeSet<FactId>, Projection)],
    owners: &dyn Fn(&Projection) -> BTreeSet<FactId>,
    is_owner: &dyn Fn(&FactId) -> bool,
) {
    let mut tie = false;
    let mut members = false;
    for (i, (_, a)) in cycle.iter().enumerate() {
        for (_, b) in &cycle[i + 1..] {
            tie |= owners(a) == owners(b) && a != b;
            members |= a
                .outcomes
                .iter()
                .any(|(id, outcome)| !is_owner(id) && b.outcomes.get(id) != Some(outcome));
        }
    }
    CYCLES.with(|cell| {
        let mut seen = cell.get();
        seen.met += 1;
        seen.ties += usize::from(tie);
        seen.involving_members += usize::from(members);
        cell.set(seen);
    });
}

#[cfg(test)]
fn take_cycles() -> Cycles {
    CYCLES.with(|cell| cell.replace(Cycles::default()))
}

/// Dependency-ready replay, one fact at a time: reductions first, then
/// stable fact ID. Issuer authority was judged at each fact's causal basis;
/// the removal line and Owner precedence were decided beforehand, so the
/// Owner's facts need no place of their own in the order; here each fact
/// meets the replayed target state.
fn replay(
    initial: Members,
    included: &BTreeSet<FactId>,
    index: &BTreeMap<FactId, &Fact>,
    bases: &BTreeMap<FactId, Basis>,
    outside: &BTreeSet<FactId>,
    blocked: &BTreeSet<FactId>,
) -> Projection {
    let mut result = Projection {
        members: initial,
        outcomes: BTreeMap::new(),
        order: Vec::new(),
        invitations: BTreeMap::new(),
    };
    let mut remaining = included.clone();
    while !remaining.is_empty() {
        let id = *remaining
            .iter()
            .filter(|id| {
                bases[id]
                    .ancestors
                    .iter()
                    .all(|ancestor| result.outcomes.contains_key(ancestor))
            })
            .min_by_key(|id| (!bases[id].reducing, **id))
            .expect("complete acyclic closure has a ready fact");
        let fact = index[&id];
        let outcome = if let Err(reason) = bases[&id].outcome {
            Outcome::RejectedAtBasis(reason)
        } else if outside.contains(&id) {
            Outcome::RejectedAtProjection(Refusal::OutsideRemovalLine)
        } else if blocked.contains(&id) {
            Outcome::RejectedAtProjection(Refusal::OwnerPrecedence)
        } else {
            match check(&result, fact, index, bases[&id].issuer_role) {
                Ok(()) => {
                    apply(&mut result, fact);
                    Outcome::Applied
                }
                Err(reason) => Outcome::RejectedAtProjection(reason),
            }
        };
        result.order.push(id);
        result.outcomes.insert(id, outcome);
        remaining.remove(&id);
    }
    result
}

/// Iterative traversal keeps deep malicious dependency chains off the call stack.
fn collect(
    id: FactId,
    index: &BTreeMap<FactId, &Fact>,
    ancestors: &mut BTreeSet<FactId>,
    missing: &mut BTreeSet<FactId>,
    active: &mut BTreeSet<FactId>,
    complete: &mut BTreeSet<FactId>,
) -> bool {
    let mut stack = vec![(id, false)];
    let mut cyclic = false;
    while let Some((id, leaving)) = stack.pop() {
        if leaving {
            active.remove(&id);
            complete.insert(id);
        } else if active.contains(&id) {
            cyclic = true;
        } else if !complete.contains(&id) {
            ancestors.insert(id);
            if let Some(fact) = index.get(&id) {
                active.insert(id);
                stack.push((id, true));
                stack.extend(
                    fact.dependencies
                        .iter()
                        .rev()
                        .map(|dependency| (*dependency, false)),
                );
            } else {
                missing.insert(id);
            }
        }
    }
    cyclic
}

/// Authorization against one view. At a fact's causal basis (`judged_as`
/// None) the issuer's exact membership and role are checked. During replay
/// the issuer is judged with the role its basis gave it, because the
/// removal line already decided which facts issued under lost authority
/// apply; the target is always met as it stands in the view.
fn check(
    view: &Projection,
    fact: &Fact,
    index: &BTreeMap<FactId, &Fact>,
    judged_as: Option<Role>,
) -> Result<(), Refusal> {
    let members = &view.members;
    let role = match judged_as {
        Some(role) => role,
        None => {
            let issuer = members.get(&fact.issuer).ok_or(Refusal::IssuerInactive)?;
            if issuer.generation != fact.issuer_generation {
                return Err(Refusal::IssuerGeneration);
            }
            issuer.role.ok_or(Refusal::IssuerInactive)?
        }
    };
    let target = members.get(&fact.target);
    let target_role = target.and_then(|member| member.role);
    let allowed = |refusal| {
        if permits(role, fact.action, target_role) {
            Ok(())
        } else {
            Err(refusal)
        }
    };
    match fact.action {
        Action::SetAppearance => return allowed(Refusal::NotPermitted),
        Action::Issue(invitation, _) => {
            allowed(Refusal::NotPermitted)?;
            // An instance is defined once: an Issue is refused at its basis
            // when the instance already has an applied definition there,
            // cancelled or not. Only concurrent definitions conflict.
            let defined = view
                .invitations
                .get(&invitation)
                .is_some_and(|state| !state.issued.is_empty());
            return if judged_as.is_none() && defined {
                Err(Refusal::InvitationConflict)
            } else {
                Ok(())
            };
        }
        Action::Cancel(invitation) => {
            allowed(Refusal::NotPermitted)?;
            // R6: judged against the Issues it has seen.
            let issued = view
                .invitations
                .get(&invitation)
                .map(|state| &state.issued)
                .filter(|issued| !issued.is_empty())
                .ok_or(Refusal::InvitationUnknown)?;
            return if issued
                .values()
                .all(|(_, _, offered)| can_cancel_invitation(role, *offered))
            {
                Ok(())
            } else {
                Err(Refusal::NotPermitted)
            };
        }
        Action::Leave if fact.issuer != fact.target => return Err(Refusal::LeaveOtherMember),
        Action::Grant(_) | Action::SetRole(_) | Action::Remove | Action::Leave => {}
    }
    // A removal or demotion of a member who has already left that generation
    // by its own Leave still stands, as a no-op: leaving never dodges it.
    let left = |member: &Membership| {
        member.role.is_none()
            && member
                .predecessor
                .and_then(|id| index.get(&id))
                .is_some_and(|by| by.action == Action::Leave && by.issuer == fact.target)
    };
    match (target, fact.expected) {
        (None, None) => {}
        (Some(member), Some(expected)) if member.generation == expected.generation => {
            if judged_as.is_some()
                && matches!(fact.action, Action::Remove | Action::SetRole(_))
                && left(member)
            {
                return Ok(());
            }
            // A member's own Leave names only its generation: a concurrent
            // role change never keeps it in. A regrant names the closed
            // generation and, at its basis, the fact that closed it; in
            // replay it needs only that generation still closed, so which
            // of a removal and a concurrent Leave closed it is immaterial.
            let regrant = judged_as.is_some() && matches!(fact.action, Action::Grant(_));
            if member.predecessor != expected.predecessor
                && fact.action != Action::Leave
                && !regrant
            {
                return Err(Refusal::TargetPredecessor);
            }
        }
        _ => return Err(Refusal::TargetGeneration),
    }
    match fact.action {
        Action::Grant(_) if target_role.is_some() => Err(Refusal::TargetAlreadyActive),
        Action::SetRole(_) | Action::Remove | Action::Leave if target_role.is_none() => {
            Err(Refusal::TargetInactive)
        }
        Action::SetRole(_) | Action::Remove if target_role == Some(Role::Owner) => {
            Err(Refusal::OwnerProtected)
        }
        Action::Leave => allowed(Refusal::OwnerCannotLeave),
        _ => allowed(Refusal::NotPermitted),
    }
}

fn apply(result: &mut Projection, fact: &Fact) {
    let members = &mut result.members;
    match fact.action {
        Action::SetAppearance => {}
        Action::Issue(invitation, offered) => {
            result
                .invitations
                .entry(invitation)
                .or_default()
                .issued
                .insert(fact.id, (fact.issuer, fact.issuer_generation, offered));
        }
        Action::Cancel(invitation) => {
            result
                .invitations
                .entry(invitation)
                .or_default()
                .cancelled
                .insert(fact.id);
        }
        Action::Grant(role) => {
            members.insert(
                fact.target,
                Membership {
                    generation: Generation::Granted(fact.id),
                    predecessor: Some(fact.id),
                    role: Some(role),
                },
            );
        }
        Action::SetRole(role) => {
            let member = members.get_mut(&fact.target).expect("checked member");
            // Changing a member who already left is a standing no-op.
            if member.role.is_some() {
                member.role = Some(role);
                member.predecessor = Some(fact.id);
            }
        }
        Action::Remove | Action::Leave => {
            let member = members.get_mut(&fact.target).expect("checked member");
            if member.role.is_some() {
                member.role = None;
                member.predecessor = Some(fact.id);
            }
        }
    }
}

#[cfg(test)]
mod tests;
