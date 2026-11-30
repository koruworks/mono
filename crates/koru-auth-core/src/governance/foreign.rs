// SPDX-License-Identifier: MPL-2.0

//! Governance another member's device sent on an authenticated session,
//! judged by the conservative live rule (Q49), over the values a holder keeps:
//! the genesis, the reference map and the fact map. Internal builds only;
//! the host enforces that.
//!
//! A fact the holder does not hold is accepted only if:
//!
//! - its actor and membership generation are exactly the session's peer
//!   (the original Actor of a freshly authenticated member);
//! - every dependency is held or arrives in the same transfer;
//! - the peer's role in the governance **as it stands before the candidate**
//!   permits exactly that action on that target now. Membership alone is not
//!   enough: a fact signed when the peer held a higher role is refused once
//!   that role is gone. A fact in the transfer never authorizes another, nor
//!   its own sender: every fact is judged against the same pre-candidate
//!   state;
//! - a reference the holder does not hold arrives with the Grant in the same
//!   transfer that pins it, and that Grant passes the rule above;
//! - a Grant only from the Owner (see below);
//! - every new fact is applied by the membership model in the candidate,
//!   exactly as the local write path requires (`applied_all`);
//! - the candidate (what is held plus everything new) is a valid history
//!   ([`super::set::verify_set`]: structure, pins, signatures), stays under
//!   the write watermark, keeps the reserve past `RESERVE_LIMIT` for the
//!   Owner's removals and members' own Leaves (`reserve_allows`), and keeps
//!   every member within its name statements (`NAMES_PER_MEMBER`): the rules
//!   the local write path applies.
//!
//! **Narrower than the model, on purpose: a Grant only from the Owner.** The
//! model lets an Admin grant, but no write path lets an Admin write a Grant:
//! every admission is redeemed at the Owner's device, the workspace's
//! redemption authority, which signs the Grant itself. Over a session an
//! Admin's bare Grant could bind any Profile (a member the Owner removed
//! included) to a key the Admin holds, with no invitation and no claim; it is
//! refused.
//!
//! A fact already held is idempotent only if it is byte-identical. Nothing
//! here writes: the holder persists what [`judge`] answers under its own
//! fences (the Store with a compare-and-swap on its unit, auth through its
//! union).
//!
//! **A removal or a Leave carries its history** (a terminal transfer; an
//! amendment of Q49 for terminal transfers only). A loss fact depends on
//! every fact its author held when making it, and some of those may be
//! signed by a third member the receiver never heard from: refusing them
//! refused the removal itself whenever anyone had joined meanwhile. So in a
//! terminal transfer the loss alone is judged by the rule above; every other
//! new fact is history, taken only with it, and only:
//!
//! - when it is the loss or one of the facts the loss depends on (anything
//!   else refuses the transfer as invalid);
//! - all or nothing: the loss itself must be new and accepted in the same
//!   candidate, or nothing is;
//! - with its own scope, pin and signature checks, and the same Grant, pin,
//!   watermark, reserve, name and size rules as any new fact;
//! - judged by replaying the candidate under the membership model, never by
//!   what its sender may do now: every history fact must take effect there
//!   ([`valid_history`]). A fact its author had no right to make, made after
//!   leaving or being removed, or signed late at an old position, never
//!   rides in, and neither is it stored.
//!
//! History never authorizes anything: the loss is judged against the
//! governance as it stood before the transfer, exactly as before.
//!
//! This lived in the Store's governance unit while only the Store's Live
//! sessions carried membership; the Store now calls it and keeps only what
//! is its own (building and auditing its Loro candidate).

use std::collections::{BTreeMap, BTreeSet};

use super::projection::{GovernanceProjection, project};
use super::{
    Action, Actor, FactId, Generation, Outcome, Role, SignedFact, SignedGenesis,
    can_manage_invitations, can_offer_role, history, pins, set,
};
use crate::binding::BindingReference;
use crate::{BindingEvidenceId, ProfileId};

/// Why a foreign transfer was not accepted. None of these is an
/// acknowledgement; the sender keeps what it sent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ForeignRefusal {
    /// A new fact not authored by the peer at its generation: only a current
    /// witness (its own author) may bring it.
    NoCurrentWitness,
    /// A dependency neither held nor in the transfer.
    MissingAncestors,
    /// The peer's current role does not permit the action on its target, a
    /// reference arrived without its authorized Grant, a Grant not from the
    /// Owner, or the model would not apply a new fact.
    NotPermitted,
    /// The candidate would pass the write watermark, the Owner's reserve, a
    /// member's name statements or a bound.
    HistoryFull,
    /// Something an honest device never sends: a genesis that is not the
    /// holder's, a held fact id with different bytes, a fact outside this
    /// governance, or a structural, pin or signature failure.
    Invalid,
}

/// What a foreign transfer adds to what the holder holds: the new facts, in
/// id order, and the new references they pin.
pub struct Accepted {
    pub added: Vec<FactId>,
    pub facts: Vec<SignedFact>,
    pub references: Vec<BindingReference>,
}

/// The peer's current authority, on `projection` (the receiver's governance
/// as it stands before any fact of the transfer): the peer is active at
/// exactly the fact's generation, and its role now permits the action on the
/// target's role now.
fn permits_now(projection: &GovernanceProjection, fact: &SignedFact) -> bool {
    let Some((generation, _, Some(role))) = projection.members.get(&fact.body.actor.profile) else {
        return false;
    };
    if *generation != fact.body.issuer_generation {
        return false;
    }
    let held = |target: &ProfileId| {
        projection
            .members
            .get(target)
            .and_then(|(_, _, role)| *role)
    };
    match &fact.body.action {
        Action::Grant {
            target,
            role: offered,
            ..
        } => held(target).is_none() && can_offer_role(*role, *offered),
        Action::SetRole {
            target,
            role: offered,
            ..
        } => {
            held(target).is_some_and(|current| can_offer_role(*role, current))
                && can_offer_role(*role, *offered)
        }
        Action::Remove { target, .. } => {
            held(target).is_some_and(|current| can_offer_role(*role, current))
        }
        Action::Leave { .. } => *role != Role::Owner,
        Action::SetAppearance(_) => *role == Role::Owner,
        Action::Issue(policy) => can_offer_role(*role, policy.role),
        Action::Cancel { invitation } => {
            can_manage_invitations(*role)
                && projection.invitations.get(invitation).is_some_and(|state| {
                    state
                        .issued
                        .iter()
                        .all(|issued| can_offer_role(*role, issued.policy.role))
                })
        }
        Action::SetMemberProfile(_) => true,
    }
}

/// Whether `id`, a history fact of a terminal transfer, may be taken in:
/// only if the membership model, replaying the whole candidate, applies it.
///
/// Accepted outcomes, by kind of fact: a membership fact (Grant, SetRole,
/// Remove, Leave, appearance, invitation policy) only `Outcome::Applied`; a
/// name statement only `Outcome::Applied` too, which the projection gives
/// only while its author holds, in the candidate, the generation it names (a
/// generation ended anywhere in the candidate, by a removal or a Leave,
/// refuses it). Nothing refused at its basis, at projection (a late fact by a
/// removed or demoted Admin at an old position is
/// `RejectedAtProjection(OutsideRemovalLine)`), pending or malformed is ever
/// stored: such facts take no effect, and taking them would let one member
/// fill every other device's record to its reserve.
///
/// The cost, accepted in the fail-safe direction: a rare honest terminal
/// whose closure holds a fact the model now refuses (for example the name of
/// a member removed since) is refused whole, and that member is not told.
fn valid_history(projection: &GovernanceProjection, id: FactId) -> bool {
    projection.outcomes.get(&id) == Some(&Outcome::Applied)
}

/// Judge what `peer`, at `generation`, sent for `genesis`'s governance
/// against what the holder holds (`held_references`, `held_facts`). With
/// `loss`, a terminal transfer whose loss fact is `loss` (a removal of the
/// receiver, or the peer's own Leave): the loss is judged as any foreign
/// fact, every other new fact as history (see the module documentation); the
/// caller has already checked that `facts` are exactly the loss's dependency
/// closure. `Ok(None)`: everything sent is already held, byte for byte.
#[allow(clippy::too_many_arguments)]
pub fn judge(
    genesis: &SignedGenesis,
    held_references: &BTreeMap<BindingEvidenceId, BindingReference>,
    held_facts: &BTreeMap<FactId, SignedFact>,
    references: &[BindingReference],
    facts: &[SignedFact],
    peer: &Actor,
    generation: Generation,
    loss: Option<FactId>,
) -> Result<Option<Accepted>, ForeignRefusal> {
    let genesis_id = genesis.id().map_err(|_| ForeignRefusal::Invalid)?;
    let mut new = Vec::new();
    for fact in facts {
        let id = fact.id().map_err(|_| ForeignRefusal::Invalid)?;
        match held_facts.get(&id) {
            Some(known) if known == fact => {}
            Some(_) => return Err(ForeignRefusal::Invalid),
            None => new.push((id, fact)),
        }
    }
    if new.is_empty() {
        // Nothing new: any reference must already be held, exactly.
        for reference in references {
            let id = reference.id().map_err(|_| ForeignRefusal::NotPermitted)?;
            if held_references.get(&id) != Some(reference) {
                return Err(ForeignRefusal::NotPermitted);
            }
        }
        return Ok(None);
    }
    let new_ids: BTreeSet<FactId> = new.iter().map(|(id, _)| *id).collect();
    // A terminal: nothing rides a loss that is not itself new, and every new
    // fact is the loss or one it depends on.
    if let Some(loss) = loss {
        if !new_ids.contains(&loss) {
            return Err(ForeignRefusal::NoCurrentWitness);
        }
        let sent: BTreeMap<FactId, &SignedFact> =
            new.iter().map(|(id, fact)| (*id, *fact)).collect();
        let mut reached = BTreeSet::new();
        let mut pending = vec![loss];
        while let Some(id) = pending.pop() {
            if !reached.insert(id) {
                continue;
            }
            if let Some(fact) = sent.get(&id).copied().or_else(|| held_facts.get(&id)) {
                pending.extend(fact.body.dependencies.iter().copied());
            }
        }
        if !new_ids.is_subset(&reached) {
            return Err(ForeignRefusal::Invalid);
        }
    }
    // The facts judged as the peer's own: every new fact, or in a terminal
    // the loss alone; the rest is history.
    let witnessed = |id: &FactId| loss.is_none_or(|loss| loss == *id);
    for (id, fact) in &new {
        if witnessed(id) && (fact.body.actor != *peer || fact.body.issuer_generation != generation)
        {
            return Err(ForeignRefusal::NoCurrentWitness);
        }
        set::check_fact(
            genesis.body.basis.workspace,
            genesis.body.governance,
            genesis_id,
            genesis.body.issues_invitations(),
            fact,
        )
        .map_err(|_| ForeignRefusal::Invalid)?;
        if fact
            .body
            .dependencies
            .iter()
            .any(|dependency| !held_facts.contains_key(dependency) && !new_ids.contains(dependency))
        {
            return Err(ForeignRefusal::MissingAncestors);
        }
    }
    // Judged against the governance before the candidate, every fact alike.
    let before =
        project(genesis, held_facts, held_references).map_err(|_| ForeignRefusal::NotPermitted)?;
    if !new
        .iter()
        .filter(|(id, _)| witnessed(id))
        .all(|(_, fact)| permits_now(&before, fact))
    {
        return Err(ForeignRefusal::NotPermitted);
    }
    // A Grant only from the Owner (see the module documentation).
    let owner = before.owner();
    if new.iter().any(|(_, fact)| {
        matches!(fact.body.action, Action::Grant { .. }) && fact.body.actor.profile != owner
    }) {
        return Err(ForeignRefusal::NotPermitted);
    }
    // A new reference only with its authorized Grant in this transfer.
    let mut adding = BTreeMap::new();
    for reference in references {
        let id = reference.id().map_err(|_| ForeignRefusal::NotPermitted)?;
        if let Some(known) = held_references.get(&id) {
            if known != reference {
                return Err(ForeignRefusal::NotPermitted);
            }
            continue;
        }
        let pinned = new.iter().any(|(_, fact)| match &fact.body.action {
            Action::Grant {
                target,
                pin: Some(pin),
                ..
            } => *pin == id && pins::check_offered(reference, *target, *pin).is_ok(),
            _ => false,
        });
        if !pinned {
            return Err(ForeignRefusal::NotPermitted);
        }
        adding.insert(id, reference.clone());
    }
    // The write watermark, on the whole candidate.
    let (membership, profile) = held_facts
        .values()
        .chain(new.iter().map(|(_, fact)| *fact))
        .fold((0usize, 0usize), |(membership, profile), fact| {
            if fact.body.action.is_member_profile() {
                (membership, profile + 1)
            } else {
                (membership + 1, profile)
            }
        });
    if membership > history::FACT_WATERMARK || profile > history::MEMBER_PROFILE_WATERMARK {
        return Err(ForeignRefusal::HistoryFull);
    }
    // The reserve, the same rule as the local write path: past its start,
    // only the Owner's removals and members' own Leaves. From a member that
    // is not the Owner, that is its own Leave alone.
    if membership > history::RESERVE_LIMIT
        && !new
            .iter()
            .all(|(_, fact)| history::reserve_allows(owner, fact))
    {
        return Err(ForeignRefusal::HistoryFull);
    }
    // Each member's name statements, the rule its own device applies.
    let stated: Vec<&SignedFact> = new.iter().map(|(_, fact)| *fact).collect();
    if !history::names_fit(held_facts.values(), &stated) {
        return Err(ForeignRefusal::HistoryFull);
    }
    // The candidate: a valid history as a whole.
    let mut candidate_facts = held_facts.clone();
    for (id, fact) in &new {
        candidate_facts.insert(*id, (*fact).clone());
    }
    let mut candidate_references = held_references.clone();
    candidate_references.extend(
        adding
            .iter()
            .map(|(id, reference)| (*id, reference.clone())),
    );
    set::verify_set(genesis, &candidate_facts, &candidate_references)
        .map_err(|_| ForeignRefusal::Invalid)?;
    // Every new fact of the peer's own applied, exactly as the local write
    // path requires; history as its own author made it.
    let projection = project(genesis, &candidate_facts, &candidate_references)
        .map_err(|_| ForeignRefusal::NotPermitted)?;
    if !projection.applied_all(new_ids.iter().copied().filter(|id| witnessed(id))) {
        return Err(ForeignRefusal::NotPermitted);
    }
    if loss.is_some()
        && !new_ids
            .iter()
            .filter(|id| !witnessed(id))
            .all(|id| valid_history(&projection, *id))
    {
        return Err(ForeignRefusal::NotPermitted);
    }
    Ok(Some(Accepted {
        facts: new_ids
            .iter()
            .filter_map(|id| candidate_facts.get(id).cloned())
            .collect(),
        added: new_ids.into_iter().collect(),
        references: adding.into_values().collect(),
    }))
}

#[cfg(test)]
mod tests;
