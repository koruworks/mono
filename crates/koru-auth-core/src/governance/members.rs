// SPDX-License-Identifier: MPL-2.0

//! Managing members from the acting device: a role change, a removal, or the
//! actor's own Leave, planned as the one fact that would make it, or refused
//! with the reason a person can read. The Owner's change of the workspace's
//! name, icon and color is planned the same way.
//!
//! The membership model decides; this asks it. Every refusal below names a
//! rule of `koru_collab_governance` (through the role wrappers in the parent
//! module), checked against the projection the fact would be judged at. The
//! planned body is then put to the holder's apply path (Store's
//! `Governance::would_apply`), the same question that path asks before it
//! takes a signed fact; that trial needs the stored unit, so it stays with
//! the holder. Nothing here assumes the projection was written on this
//! device: a member removed by a fact that arrived from another device is
//! refused as a non-member exactly as one removed here.

use super::history::bounded_dependencies;
use super::projection::GovernanceProjection;
use super::{
    Action, Actor, Appearance, Expected, FactBody, FactId, Generation, GovernanceError,
    MemberProfile, Outcome, Role, SignedFact, SignedGenesis, can_leave, can_manage_member,
    can_offer_role, can_set_appearance,
};
use crate::ProfileId;
use crate::name::validate_name;
use std::collections::{BTreeMap, BTreeSet};

/// What the acting member asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemberChange {
    /// Give `target` the role `role`.
    SetRole { target: ProfileId, role: Role },
    /// End `target`'s membership.
    Remove { target: ProfileId },
    /// End the actor's own membership.
    Leave,
}

/// Why a change is refused. Each is a rule a person can be told.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemberRefusal {
    /// The actor holds no current membership here (never admitted, removed,
    /// or left), or acts from a device its membership is not pinned to.
    NotMember,
    /// The actor's role may not take this action on this member or give
    /// this role: a Viewer or Editor manages nobody, an Admin manages only
    /// Editors and Viewers and gives only those roles, nobody gives Owner.
    NotPermitted,
    /// Nobody changes or removes the Owner.
    OwnerProtected,
    /// The Owner cannot Leave.
    OwnerCannotLeave,
    /// The target was never a member of this workspace.
    TargetNotMember,
    /// The workspace's membership record has reached the size at which this
    /// device stops adding to it (`FACT_WATERMARK`). Membership can change
    /// again only in a copy of the workspace.
    MembershipFull,
}

/// What the Owner asks of a shared workspace's appearance: one part of it,
/// the rest staying exactly what governance projects when it is planned.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AppearanceChange {
    /// A new name, as the person typed it (trimmed here, as any name is).
    Name(String),
    /// A new icon and color, both sent whole, as the appearance route takes
    /// them.
    Look {
        icon: Option<String>,
        color: Option<String>,
    },
}

impl AppearanceChange {
    /// `current` with this part changed. A name that `validate_name` would
    /// refuse is refused here, with its words.
    pub fn applied_to(self, current: &Appearance) -> Result<Appearance, GovernanceError> {
        let mut next = current.clone();
        match self {
            Self::Name(name) => next.name = validate_name(name, "workspace name")?,
            Self::Look { icon, color } => {
                next.icon = icon;
                next.color = color;
            }
        }
        Ok(next)
    }
}

/// How many membership facts a unit may hold before this device stops
/// signing appearance changes into it: half the reserve's start, so renames
/// can never use the room admissions, invitations and role changes need. A
/// sending rule only: what a receiver accepts is unchanged.
pub const APPEARANCE_LIMIT: usize = super::history::RESERVE_LIMIT / 2;

/// What to do about a change that is not refused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MemberPlan {
    /// Sign this body and apply it: exactly one fact.
    Sign(FactBody),
    /// Nothing to sign: the target already holds the role, or is already
    /// not a member. A retry of a change that applied lands here.
    AlreadyInEffect,
}

/// A plan, or the refusal a person reads. `Err(_)` is a failure: a value
/// outside its contract.
pub type Planned = Result<Result<MemberPlan, MemberRefusal>, GovernanceError>;

/// Plan `change` by `actor` against `projection`, the projection of exactly
/// `genesis` and `facts`. A planned body still goes to the holder's apply
/// path before it is signed.
pub fn plan_member_change(
    genesis: &SignedGenesis,
    facts: &BTreeMap<FactId, SignedFact>,
    projection: &GovernanceProjection,
    actor: &Actor,
    change: MemberChange,
) -> Planned {
    // Format 3: the actor's signatures count only from its pinned device.
    let pinned_here = !genesis.body.issues_invitations()
        || projection.pins.get(&actor.profile).map(|pin| pin.0) == Some(actor.binding);
    let (actor_generation, actor_role) = match projection.members.get(&actor.profile).copied() {
        Some((generation, _, Some(role))) if pinned_here => (generation, role),
        // A retried Leave: the membership ended by this member's own
        // Leave, from this device. Asking again is the reply that was
        // lost, not a refusal. Ended any other way, or on another
        // device, the actor is simply not a member.
        Some((_, Some(ended_by), None))
            if change == MemberChange::Leave && pinned_here && left_by(facts, ended_by, actor) =>
        {
            return Ok(Ok(MemberPlan::AlreadyInEffect));
        }
        _ => return Ok(Err(MemberRefusal::NotMember)),
    };
    let (target, action) = match change {
        MemberChange::Leave => {
            if !can_leave(actor_role) {
                return Ok(Err(MemberRefusal::OwnerCannotLeave));
            }
            (actor.profile, None)
        }
        MemberChange::SetRole { target, role } => (target, Some(Some(role))),
        MemberChange::Remove { target } => (target, Some(None)),
    };
    let Some((target_generation, target_predecessor, target_role)) =
        projection.members.get(&target).copied()
    else {
        return Ok(Err(MemberRefusal::TargetNotMember));
    };
    let expected = Expected {
        generation: target_generation,
        predecessor: target_predecessor,
    };
    let action = match action {
        None => Action::Leave { expected },
        Some(wanted) => {
            let Some(held) = target_role else {
                // Already not a member: a removal is in effect, and a
                // role change has nobody to change.
                return Ok(match wanted {
                    None => Ok(MemberPlan::AlreadyInEffect),
                    Some(_) => Err(MemberRefusal::TargetNotMember),
                });
            };
            if held == Role::Owner {
                return Ok(Err(MemberRefusal::OwnerProtected));
            }
            if !can_manage_member(actor_role, held) {
                return Ok(Err(MemberRefusal::NotPermitted));
            }
            match wanted {
                None => Action::Remove { target, expected },
                Some(role) if !can_offer_role(actor_role, role) => {
                    return Ok(Err(MemberRefusal::NotPermitted));
                }
                Some(role) if role == held => return Ok(Ok(MemberPlan::AlreadyInEffect)),
                Some(role) => Action::SetRole {
                    target,
                    expected,
                    role,
                },
            }
        }
    };
    // What the fact's own basis check reads is always named: the actor's
    // generation Grant and the target's generation and predecessor. The
    // rest are heads, applied ones first, as the admission Grant does, so
    // refused junk cannot crowd out what the fact observes.
    let granted = |generation: Generation| match generation {
        Generation::Granted(id) => Some(id),
        Generation::Initial => None,
    };
    let required = granted(actor_generation)
        .into_iter()
        .chain(granted(expected.generation))
        .chain(expected.predecessor);
    sign(
        genesis,
        facts,
        projection,
        actor,
        actor_generation,
        required,
        action,
    )
}

/// Publish this member's own public appearance without changing membership.
/// Viewers may update themselves too; an absent or differently pinned actor
/// cannot. Equal values spend no fact budget.
pub fn plan_member_profile(
    genesis: &SignedGenesis,
    facts: &BTreeMap<FactId, SignedFact>,
    projection: &GovernanceProjection,
    actor: &Actor,
    member: MemberProfile,
) -> Planned {
    let generation = match projection.members.get(&actor.profile) {
        Some((generation, _, Some(_)))
            if genesis.body.issues_invitations()
                && projection.pin(actor.profile) == Some(actor.binding) =>
        {
            *generation
        }
        _ => return Ok(Err(MemberRefusal::NotMember)),
    };
    member.validate()?;
    if projection.profiles.get(&actor.profile) == Some(&member) {
        return Ok(Ok(MemberPlan::AlreadyInEffect));
    }
    let required = match generation {
        Generation::Granted(id) => Some(id),
        Generation::Initial => None,
    };
    sign(
        genesis,
        facts,
        projection,
        actor,
        generation,
        required,
        Action::SetMemberProfile(member),
    )
}

/// Plan the Owner's change of the workspace's name, icon and color by
/// `actor`: one `SetAppearance` fact of the projected appearance with
/// `change` applied, or nothing when that is what is projected already.
/// Anyone but the Owner is refused (`NotPermitted`), a non-member as
/// `NotMember`, both before the bounds are looked at; a unit at
/// [`APPEARANCE_LIMIT`] membership facts is `MembershipFull`. `Err(_)` is a
/// name or an appearance outside Q9's bounds (`Appearance::validate`).
pub fn plan_appearance(
    genesis: &SignedGenesis,
    facts: &BTreeMap<FactId, SignedFact>,
    projection: &GovernanceProjection,
    actor: &Actor,
    change: AppearanceChange,
) -> Planned {
    let pinned_here = !genesis.body.issues_invitations()
        || projection.pins.get(&actor.profile).map(|pin| pin.0) == Some(actor.binding);
    let (actor_generation, actor_role) = match projection.members.get(&actor.profile).copied() {
        Some((generation, _, Some(role))) if pinned_here => (generation, role),
        _ => return Ok(Err(MemberRefusal::NotMember)),
    };
    if !can_set_appearance(actor_role) {
        return Ok(Err(MemberRefusal::NotPermitted));
    }
    let appearance = change.applied_to(&projection.appearance)?;
    appearance.validate()?;
    if projection.appearance == appearance {
        return Ok(Ok(MemberPlan::AlreadyInEffect));
    }
    let membership = facts
        .values()
        .filter(|fact| !fact.body.action.is_member_profile())
        .count();
    if membership >= APPEARANCE_LIMIT {
        return Ok(Err(MemberRefusal::MembershipFull));
    }
    let required = match actor_generation {
        Generation::Granted(id) => Some(id),
        Generation::Initial => None,
    };
    sign(
        genesis,
        facts,
        projection,
        actor,
        actor_generation,
        required,
        Action::SetAppearance(appearance),
    )
}

/// The one body `actor` would sign for `action`: what its basis check reads
/// is always named (`required`), then the heads, applied ones first, as the
/// admission Grant does, so refused junk cannot crowd out what the fact
/// observes.
fn sign(
    genesis: &SignedGenesis,
    facts: &BTreeMap<FactId, SignedFact>,
    projection: &GovernanceProjection,
    actor: &Actor,
    actor_generation: Generation,
    required: impl IntoIterator<Item = FactId>,
    action: Action,
) -> Planned {
    let mut heads: BTreeSet<FactId> = facts.keys().copied().collect();
    for fact in facts.values() {
        for dependency in &fact.body.dependencies {
            heads.remove(dependency);
        }
    }
    let mut heads: Vec<_> = heads.into_iter().collect();
    heads.sort_by_key(|id| (projection.outcomes.get(id) != Some(&Outcome::Applied), *id));
    Ok(Ok(MemberPlan::Sign(FactBody {
        workspace: genesis.body.basis.workspace,
        governance: genesis.body.governance,
        genesis: genesis.id()?,
        actor: actor.clone(),
        issuer_generation: actor_generation,
        dependencies: bounded_dependencies(required, heads),
        action,
    })))
}

/// Whether `fact`, the one that ended a membership, is `actor`'s own
/// Leave: signed by the same Profile on the same binding.
fn left_by(facts: &BTreeMap<FactId, SignedFact>, fact: FactId, actor: &Actor) -> bool {
    facts.get(&fact).is_some_and(|fact| {
        matches!(fact.body.action, Action::Leave { .. })
            && fact.body.actor.profile == actor.profile
            && fact.body.actor.binding == actor.binding
    })
}

#[cfg(test)]
mod tests;
