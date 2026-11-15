// SPDX-License-Identifier: MPL-2.0

//! Governance another member's device sent on an authenticated live session,
//! accepted only by the conservative live rule (Q49) for internal builds.
//!
//! A fact this unit does not hold is accepted only if:
//!
//! - its actor and membership generation are exactly the session's peer
//!   (the original Actor of a freshly authenticated member);
//! - every dependency is held or arrives in the same transfer;
//! - the peer's role in this unit **as it stands before the candidate**
//!   permits exactly that action on that target now. Membership alone is not
//!   enough: a fact signed when the peer held a higher role is refused once
//!   that role is gone. A fact in the transfer never authorizes another, nor
//!   its own sender: every fact is judged against the same pre-candidate
//!   state;
//! - a reference the unit does not hold arrives with the Grant in the same
//!   transfer that pins it, and that Grant passes the rule above;
//! - a Grant only from the Owner (see below);
//! - every new fact is applied by the membership model in the candidate,
//!   exactly as the local write path requires (`applied_all`);
//! - the candidate (this unit plus everything new) satisfies every rule a
//!   unit must (structure, pins, signatures), stays under the Store's write
//!   watermark, leaves the Owner's reserve (`OWNER_RESERVE`) to the Owner's
//!   own facts, removals and Leaves, and keeps every member within its name
//!   statements (`NAMES_PER_MEMBER`), the rule its own device applies.
//!
//! **Narrower than the model, on purpose: a Grant only from the Owner.** The
//! model lets an Admin grant, but no write path of a Store lets an Admin
//! write a Grant: every admission is redeemed at the Owner's device, the
//! workspace's redemption authority, which signs the Grant itself. Over a
//! live session an Admin's bare Grant could bind any Profile (a member the
//! Owner removed included) to a key the Admin holds, with no invitation and
//! no claim; it is refused.
//!
//! A fact already held is idempotent only if it is byte-identical. Nothing
//! here writes: the caller persists the candidate with a compare-and-swap on
//! the stored position, under its own fences.
use super::*;
use crate::collaboration::GovernanceProjection;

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
    /// The candidate would pass the Store's write watermark, the Owner's
    /// reserve, a member's name statements or a bound.
    HistoryFull,
    /// Something an honest device never sends: a genesis that is not this
    /// unit's, a held fact id with different bytes, a fact outside this
    /// unit's scope, or a structural, pin or signature failure.
    Invalid,
}

/// What a foreign transfer adds: the candidate unit, the facts that are new,
/// and the position it was built on, for the compare-and-swap.
pub struct ForeignCandidate {
    pub unit: Governance,
    pub added: Vec<FactId>,
    pub expected: VersionVector,
}

/// The peer's current authority, on `projection` (the receiver's unit as it
/// stands before any fact of the transfer): the peer is active at exactly
/// the fact's generation, and its role now permits the action on the target's
/// role now.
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

impl Governance {
    /// The candidate this unit becomes with what `peer`, at `generation`,
    /// sent: `facts` and `references` under this unit's own `genesis`. See
    /// the module documentation for the rule. `Ok(None)`: everything sent is
    /// already held, byte for byte. `authority` only stands in for the
    /// membership model's projection; format 3 never asks it anything.
    pub fn foreign_candidate(
        &self,
        genesis: &SignedGenesis,
        references: &[BindingReference],
        facts: &[SignedFact],
        peer: &Actor,
        generation: Generation,
        authority: &dyn Authority,
    ) -> std::result::Result<Option<ForeignCandidate>, ForeignRefusal> {
        let not_permitted = |_| ForeignRefusal::NotPermitted;
        let invalid = |_| ForeignRefusal::Invalid;
        if !self.is_pinned() || self.genesis().map_err(not_permitted)? != *genesis {
            return Err(ForeignRefusal::Invalid);
        }
        let held = self.facts().map_err(not_permitted)?;
        let mut new = Vec::new();
        for fact in facts {
            let id = fact.id().map_err(invalid)?;
            match held.get(&id) {
                Some(known) if known == fact => {}
                Some(_) => return Err(ForeignRefusal::Invalid),
                None => new.push((id, fact)),
            }
        }
        let held_references = self.references().map_err(not_permitted)?;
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
        for (_, fact) in &new {
            if fact.body.actor != *peer || fact.body.issuer_generation != generation {
                return Err(ForeignRefusal::NoCurrentWitness);
            }
            self.inner.unit.check_fact(fact).map_err(invalid)?;
            if fact
                .body
                .dependencies
                .iter()
                .any(|dependency| !held.contains_key(dependency) && !new_ids.contains(dependency))
            {
                return Err(ForeignRefusal::MissingAncestors);
            }
        }
        // Judged against the unit before the candidate, every fact alike.
        let before = self.project(authority).map_err(not_permitted)?;
        if !new.iter().all(|(_, fact)| permits_now(&before, fact)) {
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
        let mut adding = Vec::new();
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
            adding.push(reference);
        }
        // The Store's write watermark, on the whole candidate.
        let profiles = |facts: &mut dyn Iterator<Item = &SignedFact>| {
            facts.fold((0usize, 0usize), |(membership, profile), fact| {
                if fact.body.action.is_member_profile() {
                    (membership, profile + 1)
                } else {
                    (membership + 1, profile)
                }
            })
        };
        let (membership, profile) =
            profiles(&mut held.values().chain(new.iter().map(|(_, fact)| *fact)));
        if membership > history::FACT_WATERMARK || profile > history::MEMBER_PROFILE_WATERMARK {
            return Err(ForeignRefusal::HistoryFull);
        }
        // The Owner's reserve: past the watermark minus it, only the Owner's
        // own facts, a removal and a Leave.
        let reserved = peer.profile != owner
            && new.iter().any(|(_, fact)| {
                !fact.body.action.is_member_profile()
                    && !matches!(
                        fact.body.action,
                        Action::Remove { .. } | Action::Leave { .. }
                    )
            });
        if reserved && membership > history::FACT_WATERMARK - history::OWNER_RESERVE {
            return Err(ForeignRefusal::HistoryFull);
        }
        // Each member's name statements, the rule its own device applies.
        let stated: Vec<&SignedFact> = new.iter().map(|(_, fact)| *fact).collect();
        if !history::names_fit(held.values(), &stated) {
            return Err(ForeignRefusal::HistoryFull);
        }
        let receipt = ActivationReceipt {
            genesis: genesis.clone(),
            genesis_id: self.inner.unit.genesis,
        };
        let candidate = Self::from_snapshot(
            &self.snapshot().map_err(not_permitted)?,
            &receipt,
            authority,
        )
        .map_err(not_permitted)?;
        candidate
            .set_peer_id(self.inner.doc.peer_id())
            .map_err(not_permitted)?;
        let map = candidate.inner.doc.get_map("facts");
        for (id, fact) in &new {
            map.insert(
                &id.key(),
                serde_json::to_string(fact).map_err(|_| ForeignRefusal::NotPermitted)?,
            )
            .map_err(|_| ForeignRefusal::NotPermitted)?;
        }
        for reference in adding {
            insert_reference(&candidate.inner.doc, reference).map_err(not_permitted)?;
        }
        candidate.inner.doc.commit();
        if candidate.snapshot().map_err(not_permitted)?.len() > history::MAX_UNIT_BYTES {
            return Err(ForeignRefusal::HistoryFull);
        }
        candidate.verify(authority).map_err(invalid)?;
        // Every new fact applied, exactly as the local write path requires.
        if !candidate
            .project(authority)
            .map_err(not_permitted)?
            .applied_all(new_ids.iter().copied())
        {
            return Err(ForeignRefusal::NotPermitted);
        }
        Ok(Some(ForeignCandidate {
            unit: candidate,
            added: new_ids.into_iter().collect(),
            expected: self.version(),
        }))
    }

    /// What a terminal transfer for `loss` carries: the loss fact, its whole
    /// dependency closure, and exactly the references the closure's Grants
    /// pin (with the genesis pin's), nothing else.
    pub fn loss_closure(&self, loss: FactId) -> Result<(Vec<SignedFact>, Vec<BindingReference>)> {
        let facts = self.facts()?;
        let mut closure = BTreeMap::new();
        let mut pending = vec![loss];
        while let Some(id) = pending.pop() {
            if closure.contains_key(&id) {
                continue;
            }
            let fact = facts.get(&id).ok_or_else(refusal)?;
            pending.extend(fact.body.dependencies.iter().copied());
            closure.insert(id, fact.clone());
        }
        let references = self.references()?;
        let mut pins: BTreeSet<BindingEvidenceId> = closure
            .values()
            .filter_map(|fact| match &fact.body.action {
                Action::Grant { pin: Some(pin), .. } => Some(*pin),
                _ => None,
            })
            .collect();
        pins.insert(self.genesis()?.body.basis.actor.binding);
        let needed = pins
            .into_iter()
            .map(|pin| references.get(&pin).cloned().ok_or_else(refusal))
            .collect::<Result<Vec<_>>>()?;
        Ok((closure.into_values().collect(), needed))
    }
}
