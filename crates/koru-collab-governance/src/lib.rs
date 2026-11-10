// SPDX-License-Identifier: MPL-2.0

//! Executable collaboration governance model, not a signed-fact ingress API.
//!
//! Inputs stand for immutable, content-identified facts whose resource, Profile,
//! device binding and signatures have already been verified. Numeric identities
//! are finite-model symbols, not a wire encoding. See the crate README for the
//! assumptions, ordering contract, finite evidence and production limitations.

use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct Profile(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct FactId(pub u64);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Role {
    Viewer,
    Editor,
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
    OwnerRequired,
    LeaveOtherMember,
    TargetGeneration,
    TargetPredecessor,
    TargetAlreadyActive,
    TargetInactive,
    LastOwner,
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
    /// Dependency-ready deterministic traversal, including refused facts.
    pub order: Vec<FactId>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InputError {
    NoInitialOwner,
    DuplicateInitialProfile(Profile),
    ConflictingFactId(FactId),
}

/// Trusted initial cut. This is not an API for minting production genesis.
#[derive(Clone, Debug)]
pub struct Model {
    initial: Members,
}

struct Basis {
    ancestors: BTreeSet<FactId>,
    outcome: Result<(), Refusal>,
    reducing: bool,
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
        if !members
            .values()
            .any(|member| member.role == Some(Role::Owner))
        {
            return Err(InputError::NoInitialOwner);
        }
        Ok(Self { initial: members })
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
        // It does NOT determine the actual governance traversal below.
        let mut ids: Vec<_> = closures.keys().copied().collect();
        ids.sort_by_key(|id| (closures[id].len(), *id));
        let mut bases = BTreeMap::new();
        for id in ids {
            let ancestors = closures.remove(&id).expect("known closure");
            let basis = self.replay(&ancestors, &index, &bases);
            let fact = index[&id];
            let outcome = check(&basis.members, fact);
            let reducing = match fact.action {
                Action::Remove | Action::Leave => true,
                Action::SetRole(role) => basis
                    .members
                    .get(&fact.target)
                    .and_then(|member| member.role)
                    .is_some_and(|old| role < old),
                Action::Grant(_) | Action::SetAppearance => false,
            };
            bases.insert(
                id,
                Basis {
                    ancestors,
                    outcome,
                    reducing,
                },
            );
        }
        let mut projection = self.replay(&bases.keys().copied().collect(), &index, &bases);
        projection.outcomes.extend(outcomes);
        Ok(projection)
    }

    fn replay(
        &self,
        included: &BTreeSet<FactId>,
        index: &BTreeMap<FactId, &Fact>,
        bases: &BTreeMap<FactId, Basis>,
    ) -> Projection {
        let mut result = Projection {
            members: self.initial.clone(),
            outcomes: BTreeMap::new(),
            order: Vec::new(),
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
            } else if let Err(reason) = check(&result.members, fact) {
                Outcome::RejectedAtProjection(reason)
            } else {
                apply(&mut result.members, fact);
                Outcome::Applied
            };
            result.order.push(id);
            result.outcomes.insert(id, outcome);
            remaining.remove(&id);
        }
        result
    }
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

fn check(members: &Members, fact: &Fact) -> Result<(), Refusal> {
    let issuer = members.get(&fact.issuer).ok_or(Refusal::IssuerInactive)?;
    if issuer.generation != fact.issuer_generation {
        return Err(Refusal::IssuerGeneration);
    }
    let issuer_role = issuer.role.ok_or(Refusal::IssuerInactive)?;
    if fact.action == Action::Leave {
        if fact.issuer != fact.target {
            return Err(Refusal::LeaveOtherMember);
        }
    } else if issuer_role != Role::Owner {
        return Err(Refusal::OwnerRequired);
    }
    if fact.action == Action::SetAppearance {
        return Ok(());
    }
    let target = members.get(&fact.target);
    match (target, fact.expected) {
        (None, None) => {}
        (Some(member), Some(expected)) if member.generation == expected.generation => {
            if member.predecessor != expected.predecessor {
                return Err(Refusal::TargetPredecessor);
            }
        }
        _ => return Err(Refusal::TargetGeneration),
    }
    let old_role = target.and_then(|member| member.role);
    let new_role = match fact.action {
        Action::SetAppearance => unreachable!("handled before membership checks"),
        Action::Grant(role) => {
            if old_role.is_some() {
                return Err(Refusal::TargetAlreadyActive);
            }
            Some(role)
        }
        Action::SetRole(role) => {
            if old_role.is_none() {
                return Err(Refusal::TargetInactive);
            }
            Some(role)
        }
        Action::Remove | Action::Leave => {
            if old_role.is_none() {
                return Err(Refusal::TargetInactive);
            }
            None
        }
    };
    if old_role == Some(Role::Owner)
        && new_role != Some(Role::Owner)
        && members
            .values()
            .filter(|member| member.role == Some(Role::Owner))
            .count()
            == 1
    {
        return Err(Refusal::LastOwner);
    }
    Ok(())
}

fn apply(members: &mut Members, fact: &Fact) {
    if fact.action == Action::SetAppearance {
        return;
    }
    let generation = match fact.action {
        Action::Grant(_) => Generation::Granted(fact.id),
        _ => members[&fact.target].generation,
    };
    let role = match fact.action {
        Action::SetAppearance => unreachable!("handled before membership mutation"),
        Action::Grant(role) | Action::SetRole(role) => Some(role),
        Action::Remove | Action::Leave => None,
    };
    members.insert(
        fact.target,
        Membership {
            generation,
            predecessor: Some(fact.id),
            role,
        },
    );
}

#[cfg(test)]
mod tests;
