// SPDX-License-Identifier: MPL-2.0

//! The governance unit: a Loro document of three root maps.
//!
//! | Root | Key | Value | Formats |
//! | --- | --- | --- | --- |
//! | `meta` | `schema_version`, `workspace_id`, `governance_id`, `genesis` | the header; `genesis` is the signed genesis as canonical JSON | all |
//! | `facts` | lowercase hex of the fact id | the signed fact as canonical JSON | all |
//! | `references` | lowercase hex of a binding evidence id | lowercase hex of that binding reference's canonical bytes (`BindingReference::storage`) | 3 |
//!
//! Every root is append-only and audited over the whole history, including
//! values a later write hides: one key keeps one value forever and nothing is
//! deleted. In format 3 a reference is in the map only because a signed fact
//! pins it — the genesis pins the Owner's, each Grant the admitted member's —
//! and a map entry that no fact pins refuses the unit. Today an entry is
//! always a zero-edge device chain, exactly 206 bytes (412 hex characters);
//! through the Store's write paths an entry is added only together with a
//! Grant the membership model applies, so the map never holds more than one
//! entry per applied Grant plus the Owner's. History from elsewhere may hold
//! entries pinned by Grants the model refused (their signers held their
//! generations by structure, see [`Governance::verify_pins`]); they are inert,
//! and the map, like the facts, is bounded by the unit's size bounds
//! (`history`).

use super::history::{self, HistoryFull, Past};
use super::pins::{self, PinError};
use super::*;
use crate::profile_units::binding::{BindingReference, evidence_key};
use crate::unit_doc::{Staged, UnitAddress, UnitDoc, integer, string};
use crate::version::Compatibility;
use loro::{
    ContainerID, ContainerType, JsonMapOp, JsonOpContent, LoroDoc, LoroValue, VersionVector,
};

#[derive(Clone, Copy, Debug)]
struct Scope {
    workspace: WorkspaceId,
    governance: DocumentId,
    genesis: FactId,
    /// Format 3: invitations, the Admin role, pins and the reference map,
    /// member profiles. Fixed by the immutable genesis, never by a header
    /// write.
    invitations: bool,
}

impl UnitAddress for Scope {
    type Refusal = Error;
    fn validate(&self, doc: &LoroDoc) -> Result<Compatibility> {
        if doc.is_shallow() {
            return Err(refusal());
        }
        let meta = doc.get_map("meta");
        if string(&meta, "workspace_id") != Some(self.workspace.to_storage())
            || string(&meta, "governance_id") != Some(self.governance.to_storage())
        {
            return Err(refusal());
        }
        let genesis_text = string(&meta, "genesis").ok_or_else(refusal)?;
        let genesis: SignedGenesis = serde_json::from_str(&genesis_text).map_err(|_| refusal())?;
        if serde_json::to_string(&genesis).map_err(|_| refusal())? != genesis_text {
            return Err(refusal());
        }
        if integer(&meta, "schema_version") != Some(genesis.body.governance_format())
            || genesis.body.basis.workspace != self.workspace
            || genesis.body.governance != self.governance
            || genesis.id()? != self.genesis
            || genesis.signature.len() != 64
            || genesis.body.manifest == self.governance
            || genesis.body.issues_invitations() != self.invitations
        {
            return Err(refusal());
        }
        genesis.body.appearance.validate()?;
        let LoroValue::Map(roots) = doc.get_deep_value() else {
            return Err(refusal());
        };
        if roots.iter().any(|(key, value)| {
            !(["meta", "facts"].contains(&key.as_str())
                || (self.invitations && key.as_str() == "references"))
                || !matches!(value, LoroValue::Map(_))
        }) {
            return Err(refusal());
        }
        // Inspect ALL history, including values hidden by later LWW writes.
        // A deletion followed by a restoration is still a forbidden deletion.
        let history = doc.export_json_updates_without_peer_compression(
            &VersionVector::default(),
            &doc.oplog_vv(),
        );
        if self.invitations {
            // The fact count first, from keys alone, before any value is read.
            let mut keys = BTreeSet::new();
            for change in &history.changes {
                for op in &change.ops {
                    if let (
                        ContainerID::Root { name, .. },
                        JsonOpContent::Map(JsonMapOp::Insert { key, .. }),
                    ) = (&op.container, &op.content)
                    {
                        if name.as_str() == "facts"
                            && keys.insert(key.as_str())
                            && keys.len() > history::MAX_FACTS + history::MAX_MEMBER_PROFILES
                        {
                            return Err(history::too_large());
                        }
                    }
                }
            }
        }
        let mut immutable = BTreeMap::new();
        let mut references = BTreeMap::new();
        // Format 3's size bounds, checked as history is read and before any
        // signature (`history`): a unit beyond them is invalid everywhere.
        let (mut profiles, mut membership) = (0usize, 0usize);
        for change in history.changes {
            for op in change.ops {
                let ContainerID::Root {
                    name,
                    container_type: ContainerType::Map,
                } = op.container
                else {
                    return Err(refusal());
                };
                let JsonOpContent::Map(JsonMapOp::Insert { key, value }) = op.content else {
                    return Err(refusal());
                };
                if name.as_str() == "meta" {
                    let expected = match key.as_str() {
                        "schema_version" => LoroValue::I64(genesis.body.governance_format()),
                        "workspace_id" => LoroValue::String(self.workspace.to_storage().into()),
                        "governance_id" => LoroValue::String(self.governance.to_storage().into()),
                        "genesis" => LoroValue::String(genesis_text.clone().into()),
                        _ => return Err(refusal()),
                    };
                    if value != expected {
                        return Err(refusal());
                    }
                } else if name.as_str() == "facts" {
                    let LoroValue::String(encoded) = value else {
                        return Err(refusal());
                    };
                    let earlier = immutable.insert(key.to_string(), encoded.clone());
                    if earlier.as_ref().is_some_and(|old| *old != encoded) {
                        return Err(refusal());
                    }
                    let fact: SignedFact =
                        serde_json::from_str(encoded.as_str()).map_err(|_| refusal())?;
                    if self.invitations {
                        if fact.body.dependencies.len() > history::MAX_DEPENDENCIES {
                            return Err(history::too_large());
                        }
                        if earlier.is_none() {
                            let (count, bound) = if fact.body.action.is_member_profile() {
                                (&mut profiles, history::MAX_MEMBER_PROFILES)
                            } else {
                                (&mut membership, history::MAX_FACTS)
                            };
                            *count += 1;
                            if *count > bound {
                                return Err(history::too_large());
                            }
                        }
                    }
                    self.check_fact(&fact)?;
                    if key.as_str() != fact.id()?.key()
                        || serde_json::to_string(&fact).map_err(|_| refusal())? != encoded.as_str()
                    {
                        return Err(refusal());
                    }
                } else if name.as_str() == "references" && self.invitations {
                    // Same id, same bytes, forever; the id is the blake3 hash
                    // of the bytes, which decode as a reference that can be a
                    // pin. Whether a fact pins it is `Governance::verify`'s.
                    let LoroValue::String(text) = value else {
                        return Err(refusal());
                    };
                    if references
                        .insert(key.to_string(), text.clone())
                        .is_some_and(|old| old != text)
                    {
                        return Err(refusal());
                    }
                    // Each entry needs a pinning Grant or the genesis.
                    if references.len() > history::MAX_FACTS + 1 {
                        return Err(history::too_large());
                    }
                    let reference =
                        BindingReference::from_storage(text.as_str()).map_err(|_| refusal())?;
                    if evidence_key(reference.id().map_err(|_| refusal())?) != key.as_str() {
                        return Err(refusal());
                    }
                    pins::check_pin_reference(&reference)?;
                } else {
                    return Err(refusal());
                }
            }
        }
        Ok(Compatibility::Writable)
    }
}

impl Scope {
    fn check_fact(&self, fact: &SignedFact) -> Result<()> {
        if fact.body.workspace != self.workspace
            || fact.body.governance != self.governance
            || fact.body.genesis != self.genesis
            || fact.signature.len() != 64
        {
            return Err(refusal());
        }
        // Formats 1 and 2 stay readable but can never carry invitation
        // policy, the Admin role, a pin or a member profile: those exist only
        // in format 3, the invitation-capable genesis.
        if (fact.body.action.is_invitation_policy() || fact.body.action.needs_format_three())
            && !self.invitations
        {
            return Err(refusal());
        }
        // Format 3: every Grant pins the member it admits.
        if self.invitations && matches!(fact.body.action, Action::Grant { pin: None, .. }) {
            return Err(PinError::PinRequired.into());
        }
        match &fact.body.action {
            Action::SetAppearance(appearance) => appearance.validate()?,
            Action::Issue(policy) => policy.validate()?,
            Action::SetMemberProfile(profile) => profile.validate()?,
            _ => {}
        }
        Ok(())
    }
}

pub struct Governance {
    inner: UnitDoc<Scope>,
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
        let scope = Scope {
            workspace: genesis.body.basis.workspace,
            governance: genesis.body.governance,
            genesis: genesis.id()?,
            invitations: genesis.body.issues_invitations(),
        };
        let inner = UnitDoc::fresh(scope, |doc| {
            doc.set_peer_id(peer).map_err(|_| refusal())?;
            let meta = doc.get_map("meta");
            for (key, value) in [
                (
                    "schema_version",
                    LoroValue::I64(genesis.body.governance_format()),
                ),
                (
                    "workspace_id",
                    LoroValue::String(scope.workspace.to_storage().into()),
                ),
                (
                    "governance_id",
                    LoroValue::String(scope.governance.to_storage().into()),
                ),
                (
                    "genesis",
                    LoroValue::String(
                        serde_json::to_string(genesis)
                            .map_err(|_| refusal())?
                            .into(),
                    ),
                ),
            ] {
                meta.insert(key, value).map_err(|_| refusal())?;
            }
            if let Some(owner) = owner {
                insert_reference(doc, owner)?;
            }
            Ok(())
        })?;
        let unit = Self { inner };
        unit.inner.unit.validate(&unit.inner.doc)?;
        if owner.is_some() {
            unit.verify_pins()?;
        }
        Ok(unit)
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
    pub fn from_snapshot(
        bytes: &[u8],
        receipt: &ActivationReceipt,
        authority: &dyn Authority,
    ) -> Result<Self> {
        if receipt.genesis.id()? != receipt.genesis_id {
            return Err(refusal());
        }
        if receipt.genesis.body.issues_invitations() && bytes.len() > history::MAX_UNIT_BYTES {
            return Err(history::too_large());
        }
        let scope = Scope {
            workspace: receipt.genesis.body.basis.workspace,
            governance: receipt.genesis.body.governance,
            genesis: receipt.genesis_id,
            invitations: receipt.genesis.body.issues_invitations(),
        };
        let result = Self {
            inner: UnitDoc::load(bytes, scope)?,
        };
        if result.genesis()? != receipt.genesis {
            return Err(refusal());
        }
        result.verify(authority)?;
        Ok(result)
    }

    pub fn genesis(&self) -> Result<SignedGenesis> {
        serde_json::from_str(
            &string(&self.inner.doc.get_map("meta"), "genesis").ok_or_else(refusal)?,
        )
        .map_err(|_| refusal())
    }

    /// Whether this is format 3: pins, references and member profiles.
    pub fn is_pinned(&self) -> bool {
        self.inner.unit.invitations
    }

    pub fn facts(&self) -> Result<BTreeMap<FactId, SignedFact>> {
        let mut facts = BTreeMap::new();
        for (_, value) in crate::unit_doc::entries(&self.inner.doc.get_map("facts")) {
            let loro::ValueOrContainer::Value(LoroValue::String(encoded)) = value else {
                return Err(refusal());
            };
            let fact: SignedFact = serde_json::from_str(encoded.as_str()).map_err(|_| refusal())?;
            facts.insert(fact.id()?, fact);
        }
        Ok(facts)
    }

    /// The reference map: empty for formats 1 and 2.
    pub fn references(&self) -> Result<BTreeMap<BindingEvidenceId, BindingReference>> {
        let mut references = BTreeMap::new();
        if !self.is_pinned() {
            return Ok(references);
        }
        for (_, value) in crate::unit_doc::entries(&self.inner.doc.get_map("references")) {
            let loro::ValueOrContainer::Value(LoroValue::String(text)) = value else {
                return Err(refusal());
            };
            let reference = BindingReference::from_storage(text.as_str()).map_err(|_| refusal())?;
            references.insert(reference.id().map_err(|_| refusal())?, reference);
        }
        Ok(references)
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
        // Validation requires every historical insertion for one key to be
        // byte-identical and forbids deletion. Authenticating the visible value
        // therefore authenticates every retained historical copy as well.
        self.inner.unit.validate(&self.inner.doc)?;
        if self.is_pinned() {
            return self.verify_pins_except(unsigned);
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
    pub fn verify_pins(&self) -> Result<()> {
        self.verify_pins_except(None)
    }

    fn verify_pins_except(&self, unsigned: Option<FactId>) -> Result<()> {
        let genesis = self.genesis()?;
        let facts = self.facts()?;
        let references = self.references()?;
        let owner = &genesis.body.basis.actor;
        let order = history::causal_order(&facts).ok_or_else(|| {
            Error::new(
                Code::Forbidden,
                "a fact depends on one this governance unit lacks",
            )
        })?;
        let past = Past::of(&order, &facts);
        let mut checked = Vec::with_capacity(facts.len());
        let mut pinned = BTreeSet::from([owner.binding]);
        for fact in facts.values() {
            let id = fact.id()?;
            if let Action::Grant {
                target,
                pin: Some(pin),
                ..
            } = &fact.body.action
            {
                if *target == owner.profile {
                    return Err(PinError::OwnerTarget.into());
                }
                let reference = references.get(pin).ok_or(PinError::MissingReference)?;
                if reference.profile() != *target {
                    return Err(PinError::ProfileMismatch.into());
                }
                pinned.insert(*pin);
            }
            if let Generation::Granted(grant) = fact.body.issuer_generation {
                if !past.contains(id, grant) {
                    return Err(PinError::GenerationNotInPast.into());
                }
            }
            let pin = pins::pin_of(
                &genesis,
                &facts,
                fact.body.actor.profile,
                fact.body.issuer_generation,
            )?;
            if fact.body.actor.binding != pin {
                return Err(PinError::NotThePin.into());
            }
            checked.push((fact, pin));
        }
        if references.keys().any(|id| !pinned.contains(id)) {
            return Err(PinError::Unpinned.into());
        }
        pins::verify_pinned(
            &references,
            owner,
            owner.binding,
            &SignedGenesis::signing_bytes(&genesis.body)?,
            &genesis.signature,
        )?;
        for (fact, pin) in checked {
            if Some(fact.id()?) == unsigned {
                continue;
            }
            pins::verify_pinned(
                &references,
                &fact.body.actor,
                pin,
                &SignedFact::signing_bytes(&fact.body)?,
                &fact.signature,
            )?;
        }
        Ok(())
    }

    pub fn snapshot(&self) -> Result<Vec<u8>> {
        self.inner.snapshot()
    }
    pub fn updates_since(&self, version: &VersionVector) -> Result<Vec<u8>> {
        self.inner
            .doc
            .export(loro::ExportMode::updates(version))
            .map_err(|_| refusal())
    }
    pub fn set_peer_id(&self, peer: u64) -> Result<()> {
        self.inner.doc.set_peer_id(peer).map_err(|_| refusal())
    }
    pub fn version(&self) -> VersionVector {
        self.inner.version()
    }
    pub fn frontiers(&self) -> Vec<u8> {
        self.inner.doc.oplog_frontiers().encode()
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
        self.inner.unit.check_fact(fact)?;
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
            genesis_id: self.inner.unit.genesis,
        };
        let candidate = Self::from_snapshot(&self.snapshot()?, &receipt, authority)?;
        candidate.set_peer_id(self.inner.doc.peer_id())?;
        candidate
            .inner
            .doc
            .get_map("facts")
            .insert(
                &fact.id()?.key(),
                serde_json::to_string(fact).map_err(|_| refusal())?,
            )
            .map_err(|_| refusal())?;
        if let Some(reference) = reference {
            insert_reference(&candidate.inner.doc, reference)?;
        }
        candidate.inner.doc.commit();
        let trial = if unsigned { Some(fact.id()?) } else { None };
        candidate.verify_except(authority, trial)?;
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

/// One map entry, written only if absent: a regrant may pin a reference the
/// map already holds, and rewriting the same bytes would add an operation
/// for nothing.
fn insert_reference(doc: &LoroDoc, reference: &BindingReference) -> Result<()> {
    let key = evidence_key(reference.id().map_err(|_| refusal())?);
    let map = doc.get_map("references");
    if map.get(&key).is_none() {
        map.insert(&key, reference.storage().map_err(|_| refusal())?)
            .map_err(|_| refusal())?;
    }
    Ok(())
}

mod foreign;
pub use foreign::{ForeignCandidate, ForeignRefusal};
mod rejoin;
pub use rejoin::RejoinRefusal as RejoinRecordRefusal;
