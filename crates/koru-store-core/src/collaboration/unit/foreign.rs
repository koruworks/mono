// SPDX-License-Identifier: MPL-2.0

//! Governance another member's device sent on an authenticated live session,
//! accepted only by the conservative live rule (Q49) for internal builds.
//!
//! The rule is auth's, over the values a holder keeps
//! (`koru_auth_core::governance::foreign`, which documents it in full): who
//! may bring a fact, a Grant only from the Owner, references only with their
//! Grant, the watermark, reserve and name rules, a terminal's history, and a
//! candidate that is a valid history whose new facts all apply. What stays
//! here is the Store's own: building the candidate unit from the accepted
//! values, the unit's size bound, and its audit.
//!
//! A fact already held is idempotent only if it is byte-identical. Nothing
//! here writes: the caller persists the candidate with a compare-and-swap on
//! the stored position, under its own fences.
use super::*;

pub use koru_auth_core::governance::foreign::ForeignRefusal;

/// What a foreign transfer adds: the candidate unit, the facts that are new,
/// and the position it was built on, for the compare-and-swap.
pub struct ForeignCandidate {
    pub unit: Governance,
    pub added: Vec<FactId>,
    pub expected: VersionVector,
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
        self.judged(
            genesis, references, facts, peer, generation, None, authority,
        )
    }

    /// [`Self::foreign_candidate`] for a terminal transfer whose loss fact is
    /// `loss` (a removal of the receiver, or the peer's own Leave): the loss
    /// is judged exactly as a foreign fact is, and every other new fact as
    /// history (see the module documentation). The caller has already checked
    /// that `facts` are exactly the loss's dependency closure.
    #[allow(clippy::too_many_arguments)]
    pub fn foreign_terminal_candidate(
        &self,
        genesis: &SignedGenesis,
        references: &[BindingReference],
        facts: &[SignedFact],
        peer: &Actor,
        generation: Generation,
        loss: FactId,
        authority: &dyn Authority,
    ) -> std::result::Result<Option<ForeignCandidate>, ForeignRefusal> {
        self.judged(
            genesis,
            references,
            facts,
            peer,
            generation,
            Some(loss),
            authority,
        )
    }

    /// The judgement behind both: auth's rule over this unit's values, then
    /// the candidate unit built from what it accepted.
    #[allow(clippy::too_many_arguments)]
    fn judged(
        &self,
        genesis: &SignedGenesis,
        references: &[BindingReference],
        facts: &[SignedFact],
        peer: &Actor,
        generation: Generation,
        loss: Option<FactId>,
        authority: &dyn Authority,
    ) -> std::result::Result<Option<ForeignCandidate>, ForeignRefusal> {
        let not_permitted = |_| ForeignRefusal::NotPermitted;
        let invalid = |_| ForeignRefusal::Invalid;
        if !self.is_pinned() || self.genesis().map_err(not_permitted)? != *genesis {
            return Err(ForeignRefusal::Invalid);
        }
        let held = self.facts().map_err(not_permitted)?;
        let held_references = self.references().map_err(not_permitted)?;
        let Some(accepted) = koru_auth_core::governance::foreign::judge(
            genesis,
            &held_references,
            &held,
            references,
            facts,
            peer,
            generation,
            loss,
        )?
        else {
            return Ok(None);
        };
        let receipt = ActivationReceipt {
            genesis: genesis.clone(),
            genesis_id: self.inner.scope().genesis,
        };
        let candidate = Self::from_snapshot(
            &self.snapshot().map_err(not_permitted)?,
            &receipt,
            authority,
        )
        .map_err(not_permitted)?;
        candidate
            .set_peer_id(self.inner.peer_id())
            .map_err(not_permitted)?;
        for fact in &accepted.facts {
            candidate
                .inner
                .insert_fact(fact)
                .map_err(|_| ForeignRefusal::NotPermitted)?;
        }
        for reference in &accepted.references {
            candidate
                .inner
                .insert_reference(reference)
                .map_err(|_| ForeignRefusal::NotPermitted)?;
        }
        candidate.inner.commit();
        if candidate.snapshot().map_err(not_permitted)?.len() > history::MAX_UNIT_BYTES {
            return Err(ForeignRefusal::HistoryFull);
        }
        // The unit's own audit: what the values verified as, the document
        // holds exactly.
        candidate.verify(authority).map_err(invalid)?;
        Ok(Some(ForeignCandidate {
            unit: candidate,
            added: accepted.added,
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
