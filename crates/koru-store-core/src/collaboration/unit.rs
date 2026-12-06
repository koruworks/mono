// SPDX-License-Identifier: MPL-2.0

//! The governance unit, as Store holds and writes it.
//!
//! Its Loro encoding (`meta`, `facts`, `references`), the complete
//! source-history audit that runs before any signature, and format 3's
//! verification of a unit from its own bytes are the permanent snapshot
//! codec's (`koru_governance_codec::governance`, which documents the roots
//! and their append-only rules) and the neutral core's
//! (`koru_auth_core::governance::history`). [`Governance`] wraps that one
//! implementation with what needs Store: the host [`Authority`] for formats
//! 1 and 2 and for whether an actor is current, the activation receipt that
//! says where trust starts, the write-path watermarks and reserve, and the
//! apply-path trial. Its errors keep the codes and details Store's callers
//! saw before the codec moved (`From<CodecError> for Error`).

use super::history::{self, HistoryFull};
use super::pins::{self, PinError};
use super::*;
use crate::profile_units::binding::BindingReference;
use crate::unit_doc::Staged;
use koru_governance_codec::GovernanceUnit;
use loro::VersionVector;

pub struct Governance {
    inner: GovernanceUnit,
}

impl Governance {
    /// A fresh unit for a format 1 or 2 genesis, whose signature the host's
    /// retained key verifies ([`Authority::verify_history`]). A format 3
    /// genesis refuses here: it needs the Owner's reference
    /// ([`Self::create_pinned`]).
    pub fn create(genesis: &SignedGenesis, peer: u64, authority: &dyn Authority) -> Result<Self> {
        if genesis.body.issues_invitations() {
            return Err(PinError::MissingReference.into());
        }
        authority.verify_history(
            genesis.body.basis.workspace,
            &genesis.body.basis.actor,
            &SignedGenesis::signing_bytes(&genesis.body)?,
            &genesis.signature,
        )?;
        Self::fresh(genesis, None, peer)
    }

    /// A fresh unit for a format 3 genesis. `owner` is the reference the
    /// genesis pins — its activating actor's `binding` — and goes into the
    /// reference map in the unit's first change, so the unit verifies its
    /// own genesis with no host: the reference must be a zero-edge origin
    /// for the actor's Profile and device, and its key must have signed the
    /// genesis.
    pub fn create_pinned(
        genesis: &SignedGenesis,
        owner: &BindingReference,
        peer: u64,
    ) -> Result<Self> {
        if !genesis.body.issues_invitations() {
            return Err(PinError::Unpinned.into());
        }
        pins::check_actor_reference(owner, &genesis.body.basis.actor)?;
        Self::fresh(genesis, Some(owner), peer)
    }

    fn fresh(genesis: &SignedGenesis, owner: Option<&BindingReference>, peer: u64) -> Result<Self> {
        Ok(Self {
            inner: GovernanceUnit::fresh(genesis, owner, peer)?,
        })
    }

    /// Load stored bytes for the workspace whose activation receipt this
    /// device holds.
    ///
    /// **Where trust starts.** A genesis verifying is internal consistency
    /// only: anyone can sign a genesis naming any workspace with their own
    /// key. What makes this device believe this unit is that its genesis is
    /// exactly the one in `receipt`, the durable activation receipt the Store
    /// keeps for the workspace. Today only this device's own activation
    /// writes that receipt, after the host's activation check (this device
    /// sealed the workspace, it is placed in the acting Profile, and the
    /// actor is current); a later join writes it only for a genesis an
    /// invitation's claim named.
    ///
    /// Bytes this Store holds, or the snapshot gate's rebuild of bytes
    /// another device sent (`bootstrap::rebuild_received_snapshot`); the
    /// codec decodes them ([`GovernanceUnit::decode`]: format 3's byte bound,
    /// the complete-history audit, the receipt's genesis) and this verifies
    /// them.
    pub fn from_snapshot(
        bytes: &[u8],
        receipt: &ActivationReceipt,
        authority: &dyn Authority,
    ) -> Result<Self> {
        if receipt.genesis.id()? != receipt.genesis_id {
            return Err(refusal());
        }
        let result = Self {
            inner: GovernanceUnit::decode(bytes, &receipt.genesis)?,
        };
        result.verify(authority)?;
        Ok(result)
    }

    pub fn genesis(&self) -> Result<SignedGenesis> {
        Ok(self.inner.genesis()?)
    }

    /// Whether this is format 3: pins, references and member profiles.
    pub fn is_pinned(&self) -> bool {
        self.inner.is_pinned()
    }

    pub fn facts(&self) -> Result<BTreeMap<FactId, SignedFact>> {
        Ok(self.inner.facts()?)
    }

    /// The reference map: empty for formats 1 and 2.
    pub fn references(&self) -> Result<BTreeMap<BindingEvidenceId, BindingReference>> {
        Ok(self.inner.references()?)
    }

    /// The whole history, verified.
    ///
    /// - **Format 3, from the unit alone.** The authority is not asked. The
    ///   genesis and every fact verify under the pin of the membership
    ///   generation they name ([`Self::verify_pins`]).
    /// - Formats 1 and 2, which carry no references: the host's retained key
    ///   for each actor ([`Authority::verify_history`]).
    pub fn verify(&self, authority: &dyn Authority) -> Result<()> {
        self.verify_except(authority, None)
    }

    /// [`Self::verify`], except that the signature of `unsigned` is not
    /// checked: only [`Self::would_apply`]'s trial candidate is ever named.
    /// Every structural rule still applies to it, including that its actor's
    /// binding is its generation's pin and that the map holds that pin.
    pub(super) fn verify_except(
        &self,
        authority: &dyn Authority,
        unsigned: Option<FactId>,
    ) -> Result<()> {
        // The audit requires every historical insertion for one key to be
        // byte-identical and forbids deletion. Authenticating the visible value
        // therefore authenticates every retained historical copy as well.
        self.inner.audit()?;
        if self.is_pinned() {
            return Ok(self.inner.verify_pins_except(unsigned)?);
        }
        let genesis = self.genesis()?;
        authority.verify_history(
            genesis.body.basis.workspace,
            &genesis.body.basis.actor,
            &SignedGenesis::signing_bytes(&genesis.body)?,
            &genesis.signature,
        )?;
        for fact in self.facts()?.values() {
            if Some(fact.id()?) == unsigned {
                continue;
            }
            authority.verify_history(
                fact.body.workspace,
                &fact.body.actor,
                &SignedFact::signing_bytes(&fact.body)?,
                &fact.signature,
            )?;
        }
        Ok(())
    }

    /// Format 3's history check, which needs nothing but the unit. Every
    /// rule is a function of the fact set alone; none asks the membership
    /// model. The structural rules run before any signature is checked.
    ///
    /// 1. **Causally complete.** Every dependency of every fact is a fact of
    ///    this unit (and so they form no cycle). A signer names only facts its
    ///    own unit held, and Loro delivers a fact's insertion only after
    ///    theirs, so a dependency the unit lacks was never a fact; refusing it
    ///    keeps a fabricated dependency from leaving honest facts that observe
    ///    it pending forever.
    /// 2. **No Grant names the Owner.** A Grant whose target is the genesis
    ///    Owner's Profile is refused outright: the model never applies one,
    ///    and as a pin source it would let anyone sign as the Owner.
    /// 3. **A generation is held only after it was granted.** A fact naming
    ///    `Granted(g)` must have `g` in its causal past (reachable through its
    ///    dependencies), and `g` must be a Grant of this unit admitting exactly
    ///    the fact's Profile. `Initial` is the genesis Owner's generation
    ///    alone; the genesis is the root of every causal past.
    /// 4. **Signed under that generation's pin.** The pin of `Initial` is the
    ///    genesis actor's binding; the pin of `Granted(g)` is `g`'s pin. The
    ///    actor's binding must be that pin, the map must hold its reference (a
    ///    zero-edge origin naming the actor's Profile and device), and that
    ///    reference's key must have signed the fact (strict Ed25519). The
    ///    genesis is checked the same way under its own pin.
    /// 5. **A pin source is valid only by these same rules.** Every Grant is
    ///    itself a fact checked by rules 1 to 4, at its own causal position:
    ///    its signer held, by structure, the generation it names, and signed
    ///    under that generation's pin. So the pins form a tree rooted at the
    ///    genesis, each link verified. Every Grant's pin must be in the map
    ///    for the Profile it admits, and every map entry must be pinned by the
    ///    genesis or a Grant.
    ///
    /// **What is left to the model.** "Valid" here means only that the signer
    /// held the generation by structure, not that its role permitted the
    /// Grant: a Viewer's Grant passes these rules, the model refuses it at its
    /// basis, and so does it refuse every fact its target signs under it.
    /// Those facts verify and cost projection time; they never change who is
    /// a member, a role, a pin or a name.
    ///
    /// The rules are the neutral core's
    /// (`koru_auth_core::governance::history::verify_pinned_history`), which
    /// the codec runs over exactly what this unit holds.
    pub fn verify_pins(&self) -> Result<()> {
        Ok(self.inner.verify_pins()?)
    }

    pub fn snapshot(&self) -> Result<Vec<u8>> {
        Ok(self.inner.snapshot()?)
    }
    pub fn updates_since(&self, version: &VersionVector) -> Result<Vec<u8>> {
        Ok(self.inner.updates_since(version)?)
    }
    pub fn set_peer_id(&self, peer: u64) -> Result<()> {
        Ok(self.inner.set_peer_id(peer)?)
    }
    pub fn version(&self) -> VersionVector {
        self.inner.version()
    }
    pub fn frontiers(&self) -> Vec<u8> {
        self.inner.frontiers()
    }

    /// Whether this unit is exactly the cut `position` names: a format 3
    /// unit at that semantic position (the codec's
    /// `check_governance_position`). Any other unit is a bare
    /// `VersionUnavailable`: not this cut.
    pub fn check_position(&self, position: crate::admission::Digest) -> Result<()> {
        koru_governance_codec::check_governance_position(&self.inner, position).map_err(|error| {
            match error {
                koru_governance_codec::PositionError::Unavailable => {
                    Error::bare(Code::VersionUnavailable)
                }
                koru_governance_codec::PositionError::Governance(error) => error.into(),
            }
        })
    }

    /// A candidate with one more locally signed fact. The actor must be
    /// current on this device. In format 3 a Grant needs the reference it
    /// pins ([`Self::with_grant`]); every other fact carries none.
    pub fn with_fact(&self, fact: &SignedFact, authority: &dyn Authority) -> Result<Self> {
        self.appended(fact, None, authority, false)
    }

    /// [`Self::with_fact`] for a format 3 Grant: `reference` is the admitted
    /// member's binding reference, the one the Grant's pin names, and enters
    /// the reference map in the same change as the Grant. It must be a
    /// zero-edge origin for the Profile the Grant admits.
    pub fn with_grant(
        &self,
        fact: &SignedFact,
        reference: &BindingReference,
        authority: &dyn Authority,
    ) -> Result<Self> {
        self.appended(fact, Some(reference), authority, false)
    }

    /// Whether `body`, once its actor has signed it, would be applied to
    /// this unit: [`Self::with_fact`] (or [`Self::with_grant`] with
    /// `reference`) and then the membership model's outcome, exactly as the
    /// Store's own apply path asks, with one difference — the candidate's own
    /// signature, which only its signer can make, is not checked. Every other
    /// rule is: the actor is current, the fact fits this unit and its format,
    /// a format 3 Grant's pin and reference, the write watermark, every
    /// structural rule (dependencies present, the generation in its causal
    /// past, the actor's binding its generation's pin), every other fact's
    /// signature, and finally the model's `Applied`. Nothing is written and
    /// the trial unit is dropped: a signer asks this before signing, and the
    /// signed fact is then applied, and checked again, by the apply path.
    pub fn would_apply(
        &self,
        body: &FactBody,
        reference: Option<&BindingReference>,
        authority: &dyn Authority,
    ) -> Result<()> {
        let trial = SignedFact {
            body: body.clone(),
            signature: vec![0; 64],
        };
        let id = trial.id()?;
        if self.facts()?.contains_key(&id) {
            return Err(Error::new(
                Code::IdempotencyConflict,
                "this governance unit already holds the fact",
            ));
        }
        let candidate = self.appended(&trial, reference, authority, true)?;
        if !candidate
            .project_except(authority, Some(id))?
            .applied_all([id])
        {
            return Err(refusal());
        }
        Ok(())
    }

    /// `unsigned`: the fact is [`Self::would_apply`]'s trial, whose
    /// signature is not checked.
    fn appended(
        &self,
        fact: &SignedFact,
        reference: Option<&BindingReference>,
        authority: &dyn Authority,
        unsigned: bool,
    ) -> Result<Self> {
        authority.check_current(fact.body.workspace, &fact.body.actor)?;
        self.inner.scope().check_fact(fact)?;
        match (&fact.body.action, reference) {
            (
                Action::Grant {
                    target,
                    pin: Some(pin),
                    ..
                },
                Some(reference),
            ) if self.is_pinned() => pins::check_offered(reference, *target, *pin)?,
            (Action::Grant { pin: Some(_), .. }, None) => {
                return Err(PinError::MissingReference.into());
            }
            (_, Some(_)) => return Err(PinError::Unpinned.into()),
            (_, None) => {}
        }
        if self.is_pinned() {
            // The Store's own write paths stop at half the bound, so a merge
            // of two devices' additions still fits (`history`).
            let facts = self.facts()?;
            if !facts.contains_key(&fact.id()?) {
                let profile = fact.body.action.is_member_profile();
                let held = facts
                    .values()
                    .filter(|held| held.body.action.is_member_profile() == profile)
                    .count();
                let watermark = if profile {
                    history::MEMBER_PROFILE_WATERMARK
                } else {
                    history::FACT_WATERMARK
                };
                if held >= watermark {
                    return Err(HistoryFull.into());
                }
                // Past the reserve's start, only the Owner's removals and
                // members' own Leaves (the same rule as live acceptance).
                if !profile
                    && held >= history::RESERVE_LIMIT
                    && !history::reserve_allows(self.genesis()?.body.basis.actor.profile, fact)
                {
                    return Err(HistoryFull.into());
                }
                if !history::names_fit(facts.values(), &[fact]) {
                    return Err(history::names_full());
                }
            }
        } else if !unsigned {
            authority.verify_history(
                fact.body.workspace,
                &fact.body.actor,
                &SignedFact::signing_bytes(&fact.body)?,
                &fact.signature,
            )?;
        }
        let receipt = ActivationReceipt {
            genesis: self.genesis()?,
            genesis_id: self.inner.scope().genesis,
        };
        let candidate = Self::from_snapshot(&self.snapshot()?, &receipt, authority)?;
        candidate.set_peer_id(self.inner.peer_id())?;
        candidate.inner.insert_fact(fact)?;
        if let Some(reference) = reference {
            candidate.inner.insert_reference(reference)?;
        }
        candidate.inner.commit();
        let trial = if unsigned { Some(fact.id()?) } else { None };
        candidate.verify_except(authority, trial)?;
        Ok(candidate)
    }

    /// This unit plus what the governance ledger holds that it lacks
    /// ([`super::ledger`]). The ledger verified its own whole set; the
    /// candidate is verified again here, as one history, before it is
    /// returned. No write-path watermark applies: these are facts the ledger
    /// already accepted, not ones this device is adding.
    pub(crate) fn with_missing(
        &self,
        missing: &super::ledger::Missing,
        authority: &dyn Authority,
    ) -> Result<Self> {
        let receipt = ActivationReceipt {
            genesis: self.genesis()?,
            genesis_id: self.inner.scope().genesis,
        };
        let candidate = Self::from_snapshot(&self.snapshot()?, &receipt, authority)?;
        candidate.set_peer_id(self.inner.peer_id())?;
        for reference in &missing.references {
            candidate.inner.insert_reference(reference)?;
        }
        for fact in &missing.facts {
            candidate.inner.insert_fact(fact)?;
        }
        candidate.inner.commit();
        candidate.verify(authority)?;
        Ok(candidate)
    }

    /// Cryptographic/shape staging only, not fresh foreign-fact admission.
    /// A retained historical key can verify bytes minted after revocation;
    /// P02b needs a separate reviewed ingress policy before exposing this port.
    /// Historical replay must not become invalid merely because a key revokes.
    ///
    /// **Not enough for ingress on its own (recorded, review F6).** A member's
    /// device can write two different signed facts under the same Loro op ids
    /// and send one to each of two devices. Each unit verifies, their version
    /// vectors are equal, and a version-vector exchange between them then
    /// transfers nothing, so they keep different fact sets, and different
    /// members, for good. Ingress needs a fact-set exchange (ids, or a digest
    /// of them), not just a version vector, and must treat two values under
    /// one op id as a refusal of that peer.
    ///
    /// Format 3's byte bound is checked on the candidate, **only after the
    /// frames are imported**: a frame larger than the bound is decoded before
    /// it is refused. And identical re-insertions of one fact under its key
    /// from distinct Loro peers are each parsed by validation, bounded only by
    /// the 4 MiB limit. Ingress must bound frame sizes before calling this.
    pub fn staged_import(
        &self,
        frames: &[Vec<u8>],
        authority: &dyn Authority,
    ) -> Result<Staged<Self>> {
        match self.inner.staged_import(frames)? {
            Staged::Pending => Ok(Staged::Pending),
            Staged::Applied(inner) => {
                let candidate = Self { inner };
                if candidate.is_pinned() && candidate.snapshot()?.len() > history::MAX_UNIT_BYTES {
                    return Err(history::too_large());
                }
                candidate.verify(authority)?;
                Ok(Staged::Applied(candidate))
            }
        }
    }
}

// Membership from other devices arrives through auth's own session now, and
// auth judges it (`koru_auth_core::governance::foreign`). The Store's
// candidate builder over that judgement is kept for the Store's membership
// rule tests only, until they move to auth-core.
#[cfg(test)]
mod foreign;
#[cfg(test)]
pub use foreign::{ForeignCandidate, ForeignRefusal};
mod rejoin;
pub use rejoin::RejoinRefusal as RejoinRecordRefusal;
