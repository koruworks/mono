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
//! entry per applied Grant plus the Owner's.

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
        let mut immutable = BTreeMap::new();
        let mut references = BTreeMap::new();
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
                    if immutable
                        .insert(key.to_string(), encoded.clone())
                        .is_some_and(|old| old != encoded)
                    {
                        return Err(refusal());
                    }
                    let fact: SignedFact =
                        serde_json::from_str(encoded.as_str()).map_err(|_| refusal())?;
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
        // Validation requires every historical insertion for one key to be
        // byte-identical and forbids deletion. Authenticating the visible value
        // therefore authenticates every retained historical copy as well.
        self.inner.unit.validate(&self.inner.doc)?;
        if self.is_pinned() {
            return self.verify_pins();
        }
        let genesis = self.genesis()?;
        authority.verify_history(
            genesis.body.basis.workspace,
            &genesis.body.basis.actor,
            &SignedGenesis::signing_bytes(&genesis.body)?,
            &genesis.signature,
        )?;
        for fact in self.facts()?.values() {
            authority.verify_history(
                fact.body.workspace,
                &fact.body.actor,
                &SignedFact::signing_bytes(&fact.body)?,
                &fact.signature,
            )?;
        }
        Ok(())
    }

    /// Format 3's history check, which needs nothing but the unit:
    ///
    /// 0. Every fact's dependencies are facts of this unit.
    /// 1. The genesis is signed under the Owner's pin, its actor's `binding`.
    /// 2. Every fact is signed under the pin of the membership generation it
    ///    names: the genesis pin for the Owner's `Initial`, otherwise the pin
    ///    on that generation's Grant, which must be in this unit and admit
    ///    exactly the fact's Profile. The pinned reference must be in the
    ///    map, name the actor's Profile and device, and its key must have
    ///    signed the fact.
    /// 3. Every Grant's pin is in the map, for the Profile it admits.
    /// 4. Every map entry is pinned by the genesis or by a Grant.
    ///
    /// Whether the Profile really held the generation it names at the fact's
    /// causal basis is the membership model's question; a fact naming a
    /// generation it did not hold is refused there and changes nothing.
    pub fn verify_pins(&self) -> Result<()> {
        let genesis = self.genesis()?;
        let facts = self.facts()?;
        let references = self.references()?;
        let owner = &genesis.body.basis.actor;
        pins::verify_pinned(
            &references,
            owner,
            owner.binding,
            &SignedGenesis::signing_bytes(&genesis.body)?,
            &genesis.signature,
        )?;
        let mut pinned = BTreeSet::from([owner.binding]);
        for fact in facts.values() {
            // Causally complete: a signer names only facts its own unit
            // held, and Loro delivers a fact's insertion only after theirs,
            // so a dependency this unit lacks was never a fact. Refusing it
            // keeps a fabricated dependency from leaving a fact — or every
            // honest fact that later observes it — pending forever.
            if fact
                .body
                .dependencies
                .iter()
                .any(|dependency| !facts.contains_key(dependency))
            {
                return Err(Error::new(
                    Code::Forbidden,
                    "a fact depends on one this governance unit lacks",
                ));
            }
            let pin = pins::pin_of(
                &genesis,
                &facts,
                fact.body.actor.profile,
                fact.body.issuer_generation,
            )?;
            pins::verify_pinned(
                &references,
                &fact.body.actor,
                pin,
                &SignedFact::signing_bytes(&fact.body)?,
                &fact.signature,
            )?;
            if let Action::Grant {
                target,
                pin: Some(pin),
                ..
            } = &fact.body.action
            {
                let reference = references.get(pin).ok_or(PinError::MissingReference)?;
                if reference.profile() != *target {
                    return Err(PinError::ProfileMismatch.into());
                }
                pinned.insert(*pin);
            }
        }
        if references.keys().any(|id| !pinned.contains(id)) {
            return Err(PinError::Unpinned.into());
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
        self.appended(fact, None, authority)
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
        self.appended(fact, Some(reference), authority)
    }

    fn appended(
        &self,
        fact: &SignedFact,
        reference: Option<&BindingReference>,
        authority: &dyn Authority,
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
        if !self.is_pinned() {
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
        candidate.verify(authority)?;
        Ok(candidate)
    }

    /// Cryptographic/shape staging only, not fresh foreign-fact admission.
    /// A retained historical key can verify bytes minted after revocation;
    /// P02b needs a separate reviewed ingress policy before exposing this port.
    /// Historical replay must not become invalid merely because a key revokes.
    pub fn staged_import(
        &self,
        frames: &[Vec<u8>],
        authority: &dyn Authority,
    ) -> Result<Staged<Self>> {
        match self.inner.staged_import(frames)? {
            Staged::Pending => Ok(Staged::Pending),
            Staged::Applied(inner) => {
                let candidate = Self { inner };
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
