// SPDX-License-Identifier: MPL-2.0

//! Hard caps on the facts a governance projection accepts (Q43).
//!
//! Projecting membership costs about the fourth power of the number of
//! membership facts (the governance crate's README, "Known limitations"), so
//! until an incremental projection exists only a bounded set of facts is fed
//! to the model. A fact beyond a cap stays in the unit — it is signed history
//! and cannot be removed — and is projected exactly as if it were absent
//! ([`Outcome::OverCap`]).
//!
//! **Which facts are over the cap is a function of the fact set alone.** Facts
//! are taken in one canonical order: a topological order of their causal
//! dependencies in which, among the facts whose dependencies present in the
//! unit have all been taken, the smallest fact id goes first. Two devices
//! holding the same facts therefore take them in the same order and accept the
//! same ones, whatever order the facts arrived in. A device that holds fewer
//! facts may accept a fact that a fuller one refuses; like every projection of
//! a prefix, that answer is revisable.
//!
//! **The Owner cannot be locked out.** The Owner's membership facts count only
//! against the Owner's own allowance; every other member's count against
//! their own and against one pool that all non-Owners share. A hostile member,
//! or several, can fill the pool, but never the Owner's allowance, so the
//! Owner can always still remove them. A fact over a cap does not stop a later
//! fact that depends on it: the model sees that fact's dependencies through
//! the refused one, so an Owner fact that happened to observe hostile junk
//! still applies.
//!
//! Member-profile facts have their own allowances, so a chatty member never
//! crowds out a membership change.

use super::*;

/// The caps. [`Caps::DEFAULT`] is what every Store projection uses.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Caps {
    /// Membership facts (everything but a member-profile fact) by the Owner.
    pub owner_membership: usize,
    /// Membership facts by one non-Owner Profile.
    pub member_membership: usize,
    /// Membership facts by all non-Owners together.
    pub membership_pool: usize,
    /// Member-profile facts by the Owner.
    pub owner_profile: usize,
    /// Member-profile facts by one non-Owner Profile.
    pub member_profile: usize,
    /// Member-profile facts by all non-Owners together.
    pub profile_pool: usize,
}

impl Caps {
    /// At most 64 + 64 = 128 membership facts reach the model. Measured on
    /// the authoring machine in a release build, a fully causal chain of 128
    /// membership facts (the worst shape found: every fact's basis is every
    /// earlier fact) projects in about 55 ms; 192 took 255 ms and 256 took
    /// 800 ms. Member-profile facts never reach the model; their cost is one
    /// signature check each.
    pub const DEFAULT: Self = Self {
        owner_membership: 64,
        member_membership: 16,
        membership_pool: 64,
        owner_profile: 16,
        member_profile: 16,
        profile_pool: 256,
    };
}

/// The facts within the caps, in the canonical order.
pub(super) fn accepted(
    caps: Caps,
    owner: ProfileId,
    facts: &BTreeMap<FactId, SignedFact>,
) -> BTreeSet<FactId> {
    let mut waiting: BTreeMap<FactId, usize> = BTreeMap::new();
    let mut children: BTreeMap<FactId, Vec<FactId>> = BTreeMap::new();
    for (id, fact) in facts {
        let present: Vec<_> = fact
            .body
            .dependencies
            .iter()
            .filter(|dependency| facts.contains_key(dependency))
            .collect();
        waiting.insert(*id, present.len());
        for dependency in present {
            children.entry(*dependency).or_default().push(*id);
        }
    }
    let mut ready: BTreeSet<FactId> = waiting
        .iter()
        .filter(|(_, count)| **count == 0)
        .map(|(id, _)| *id)
        .collect();
    let mut taken = BTreeSet::new();
    let (mut owner_membership, mut owner_profile, mut membership_pool, mut profile_pool) =
        (0, 0, 0, 0);
    let mut members: BTreeMap<ProfileId, (usize, usize)> = BTreeMap::new();
    while let Some(id) = ready.pop_first() {
        let fact = &facts[&id];
        let profile = fact.body.actor.profile;
        let member_profile = fact.body.action.is_member_profile();
        let fits = if profile == owner {
            let (used, limit) = if member_profile {
                (&mut owner_profile, caps.owner_profile)
            } else {
                (&mut owner_membership, caps.owner_membership)
            };
            if *used < limit {
                *used += 1;
                true
            } else {
                false
            }
        } else {
            let counts = members.entry(profile).or_default();
            let (used, limit, pool, pool_limit) = if member_profile {
                (
                    &mut counts.1,
                    caps.member_profile,
                    &mut profile_pool,
                    caps.profile_pool,
                )
            } else {
                (
                    &mut counts.0,
                    caps.member_membership,
                    &mut membership_pool,
                    caps.membership_pool,
                )
            };
            if *used < limit && *pool < pool_limit {
                *used += 1;
                *pool += 1;
                true
            } else {
                false
            }
        };
        if fits {
            taken.insert(id);
        }
        for child in children.get(&id).into_iter().flatten() {
            let count = waiting.get_mut(child).expect("every fact waits");
            *count -= 1;
            if *count == 0 {
                ready.insert(*child);
            }
        }
    }
    // Facts left waiting are on a dependency cycle, which content-derived ids
    // cannot form; they are never accepted.
    taken
}

/// `id`'s dependencies as the model sees them: a dependency that is not an
/// accepted membership fact (a member-profile fact, or one over a cap) is
/// replaced by its own dependencies, recursively, so the causal order among
/// the accepted facts is exactly what it was. A dependency absent from the
/// unit is kept, and the model reports it pending.
pub(super) fn model_dependencies(
    id: FactId,
    facts: &BTreeMap<FactId, SignedFact>,
    membership: &BTreeSet<FactId>,
) -> BTreeSet<FactId> {
    let mut found = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut stack: Vec<FactId> = facts[&id].body.dependencies.iter().copied().collect();
    while let Some(dependency) = stack.pop() {
        if !seen.insert(dependency) {
            continue;
        }
        match facts.get(&dependency) {
            Some(_) if membership.contains(&dependency) => {
                found.insert(dependency);
            }
            Some(fact) => stack.extend(fact.body.dependencies.iter().copied()),
            None => {
                found.insert(dependency);
            }
        }
    }
    found
}
