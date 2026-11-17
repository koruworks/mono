// SPDX-License-Identifier: MPL-2.0

//! **A rejoin's membership record** (Q66): the incoming (staged) record, plus
//! every fact the person's copy held that the incoming record lacks and that
//! still takes effect when the whole candidate is replayed.
//!
//! The copy may hold facts the sharer has not heard of yet: an Admin's
//! removal of an Editor, a member's Leave, that reached this device and not
//! yet the sharer. Dropping them would make this device count that person a
//! member again. They are valid history their own authors signed, so they
//! are kept, exactly when the membership model applies them on top of the
//! incoming record: the judgement a terminal's history takes
//! ([`super::foreign`], `valid_history`). A fact that does not take effect
//! there (the person's own facts at the generation that ended, a late fact
//! outside a removal line, a name whose author no longer holds the generation
//! it names) is dropped, as are facts that depended on it.
//!
//! What the copy held that the person's later facts depend on is then held
//! by this device and not yet by the sharer: such a fact of the person's is
//! accepted by the sharer once it has the dependency from its author, the
//! ordinary leaderless condition. A terminal (the person's own Leave)
//! carries its history and goes through at once.
//!
//! **An incoming record older than the copy cannot un-remove or re-promote
//! anyone here**: the candidate is judged with every fact both records hold,
//! so what is dropped is exactly what every device drops once it holds both
//! (a removal by an Admin whom the Owner removed concurrently, for example).
//! As a guard, someone else's removal, Leave or role change that still takes
//! effect with everything both hold and yet did not make it into the merged
//! record refuses the rejoin; no honest pair of records reaches it.

use super::*;

/// Why a rejoin's merged record could not be made.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RejoinRefusal {
    /// The two records disagree about one fact's bytes, or are of different
    /// workspaces: not the same membership record.
    Mismatched,
    /// The incoming record would undo a removal, a Leave or a role change
    /// this device holds and applied.
    WouldUndo(FactId),
}

impl RejoinRefusal {
    pub fn error(&self) -> Error {
        match self {
            Self::Mismatched => Error::new(
                Code::Forbidden,
                "the incoming membership record is not this copy's",
            ),
            Self::WouldUndo(_) => Error::new(
                Code::IdempotencyConflict,
                "the incoming membership record would undo a removal or role change this device holds; rejoin once the sharer has caught up",
            ),
        }
    }
}

fn undoes(fact: &SignedFact, rejoining: ProfileId) -> bool {
    fact.body.actor.profile != rejoining
        && matches!(
            fact.body.action,
            Action::Remove { .. } | Action::Leave { .. } | Action::SetRole { .. }
        )
}

impl Governance {
    /// This unit (the staged record) plus every fact of `copy` it lacks that
    /// still takes effect replayed on top of it. `rejoining` is the person
    /// rejoining: their own facts that no longer take effect are dropped
    /// without refusing; anyone else's removal, Leave or role change that the
    /// copy applied and that would no longer take effect refuses.
    pub fn rejoin_union(
        &self,
        copy: &Governance,
        rejoining: ProfileId,
        authority: &dyn Authority,
    ) -> std::result::Result<Governance, RejoinRefusal> {
        let mismatched = |_| RejoinRefusal::Mismatched;
        if self.genesis().map_err(mismatched)? != copy.genesis().map_err(mismatched)? {
            return Err(RejoinRefusal::Mismatched);
        }
        let held = self.facts().map_err(mismatched)?;
        let theirs = copy.facts().map_err(mismatched)?;
        let mut extra: BTreeMap<FactId, SignedFact> = BTreeMap::new();
        for (id, fact) in theirs {
            match held.get(&id) {
                Some(known) if *known == fact => {}
                Some(_) => return Err(RejoinRefusal::Mismatched),
                None => {
                    extra.insert(id, fact);
                }
            }
        }
        let held_references = self.references().map_err(mismatched)?;
        let copy_references = copy.references().map_err(mismatched)?;
        let receipt = ActivationReceipt {
            genesis: self.genesis().map_err(mismatched)?,
            genesis_id: self.inner.unit.genesis,
        };
        let mut kept: BTreeSet<FactId> = extra.keys().copied().collect();
        // The outcomes with every fact both records hold that can stand in
        // the candidate: the verdict every device reaches once it holds
        // both. What is dropped is what they drop too.
        let mut everything: Option<BTreeMap<FactId, Outcome>> = None;
        loop {
            // A fact whose dependency is not in the candidate cannot be in it.
            loop {
                let before = kept.len();
                let present = kept.clone();
                kept.retain(|id| {
                    extra[id].body.dependencies.iter().all(|dependency| {
                        held.contains_key(dependency) || present.contains(dependency)
                    })
                });
                if kept.len() == before {
                    break;
                }
            }
            // A Grant only with the reference it pins.
            kept.retain(|id| match &extra[id].body.action {
                Action::Grant { pin: Some(pin), .. } => {
                    held_references.contains_key(pin) || copy_references.contains_key(pin)
                }
                _ => true,
            });
            let candidate =
                Self::from_snapshot(&self.snapshot().map_err(mismatched)?, &receipt, authority)
                    .map_err(mismatched)?;
            candidate
                .set_peer_id(self.inner.doc.peer_id())
                .map_err(mismatched)?;
            if kept.is_empty() {
                self.refuse_undone(&extra, &kept, everything.as_ref(), rejoining)?;
                return Ok(candidate);
            }
            let map = candidate.inner.doc.get_map("facts");
            for id in &kept {
                map.insert(
                    &id.key(),
                    serde_json::to_string(&extra[id]).map_err(|_| RejoinRefusal::Mismatched)?,
                )
                .map_err(|_| RejoinRefusal::Mismatched)?;
                if let Action::Grant { pin: Some(pin), .. } = &extra[id].body.action
                    && !held_references.contains_key(pin)
                    && let Some(reference) = copy_references.get(pin)
                {
                    insert_reference(&candidate.inner.doc, reference).map_err(mismatched)?;
                }
            }
            candidate.inner.doc.commit();
            candidate.verify(authority).map_err(mismatched)?;
            let projection = candidate.project(authority).map_err(mismatched)?;
            if everything.is_none() {
                everything = Some(projection.outcomes.clone());
            }
            let not_applied: Vec<FactId> = kept
                .iter()
                .copied()
                .filter(|id| projection.outcomes.get(id) != Some(&Outcome::Applied))
                .collect();
            if not_applied.is_empty() {
                self.refuse_undone(&extra, &kept, everything.as_ref(), rejoining)?;
                return Ok(candidate);
            }
            for id in not_applied {
                kept.remove(&id);
            }
        }
    }

    /// Refuse when someone else's removal, Leave or role change that the
    /// copy applied, and that still takes effect with every fact both
    /// records hold, did not make it into the merged record: the merge would
    /// then undo, on this device, what every device keeps. A fact that takes
    /// no effect with everything both records hold is one every device drops
    /// once it has both, and dropping it here undoes nothing.
    fn refuse_undone(
        &self,
        extra: &BTreeMap<FactId, SignedFact>,
        kept: &BTreeSet<FactId>,
        everything: Option<&BTreeMap<FactId, Outcome>>,
        rejoining: ProfileId,
    ) -> std::result::Result<(), RejoinRefusal> {
        let Some(everything) = everything else {
            return Ok(());
        };
        for (id, fact) in extra {
            if !kept.contains(id)
                && everything.get(id) == Some(&Outcome::Applied)
                && undoes(fact, rejoining)
            {
                return Err(RejoinRefusal::WouldUndo(*id));
            }
        }
        Ok(())
    }
}
