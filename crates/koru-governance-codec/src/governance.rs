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
//! through Store's write paths an entry is added only together with a Grant
//! the membership model applies, so the map never holds more than one entry
//! per applied Grant plus the Owner's. History from elsewhere may hold entries
//! pinned by Grants the model refused (their signers held their generations
//! by structure, see `koru_auth_core::governance::history`); they are inert,
//! and the map, like the facts, is bounded by the unit's size bounds.
//!
//! **Decoding is not authority.** [`GovernanceUnit::decode`] runs the complete
//! source-history audit ([`Scope::audit`]) and nothing else: the genesis and
//! fact signatures, pins and causal history are the neutral core's
//! (`koru_auth_core::governance::history::verify_pinned_history`), reached
//! through [`GovernanceUnit::verify_pins`]; formats 1 and 2 carry no
//! references and are verified by the host that holds their keys (Store's
//! `Authority`). Bytes another device sent take [`open_received`], which
//! passes them through `koru_loro_unit::gate` first; raw peer bytes never reach a
//! Loro decode here.

use koru_auth_core::binding::{BindingReference, evidence_key};
use koru_auth_core::governance::history::{
    MAX_DEPENDENCIES, MAX_FACTS, MAX_MEMBER_PROFILES, MAX_UNIT_BYTES, verify_pinned_history,
};
use koru_auth_core::governance::pins::{PinError, check_pin_reference};
use koru_auth_core::governance::{Action, FactId, GovernanceError, SignedFact, SignedGenesis};
use koru_auth_core::{BindingEvidenceId, DocumentId, WorkspaceId};
use koru_loro_unit::gate::{self, GateError};
use koru_loro_unit::unit_doc::{
    Staged, UnitAddress, UnitDoc, UnitFailure, Writable, entries, integer, string,
};
use loro::{
    ContainerID, ContainerType, JsonMapOp, JsonOpContent, LoroDoc, LoroValue, ValueOrContainer,
    VersionVector,
};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// Why the codec refused a governance unit. Store maps each to the code and
/// detail its callers saw while the codec lived in Store: `Refused` to a bare
/// `Forbidden`, `TooLarge` to `PayloadTooLarge` "the governance unit exceeds
/// its size bounds", `Governance` through Store's `GovernanceError` mapping
/// and `Unit` through its unit-failure mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CodecError {
    /// The document breaks the unit's contract: a header, root, key, value
    /// or history shape the format does not allow, a shallow document, or a
    /// Loro operation the codec needed that failed.
    Refused,
    /// The unit exceeds its size bounds (format 3), checked before any
    /// signature.
    TooLarge,
    /// A signed value refuses: its canonical id, its own contract, a pin
    /// rule, or the causal history and signatures.
    Governance(GovernanceError),
    /// The staging mechanism refused: bytes that do not decode, history with
    /// missing ancestors.
    Unit(UnitFailure),
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused => f.write_str("the governance unit breaks its format"),
            Self::TooLarge => f.write_str("the governance unit exceeds its size bounds"),
            Self::Governance(error) => fmt::Display::fmt(error, f),
            Self::Unit(failure) => write!(f, "the governance unit cannot be staged: {failure:?}"),
        }
    }
}

impl std::error::Error for CodecError {}

impl From<GovernanceError> for CodecError {
    fn from(error: GovernanceError) -> Self {
        Self::Governance(error)
    }
}

impl From<PinError> for CodecError {
    fn from(error: PinError) -> Self {
        Self::Governance(GovernanceError::Pin(error))
    }
}

impl From<UnitFailure> for CodecError {
    fn from(failure: UnitFailure) -> Self {
        Self::Unit(failure)
    }
}

fn refusal() -> CodecError {
    CodecError::Refused
}

/// Which unit a document must be: the workspace, governance document and
/// genesis it belongs to, and whether it is format 3.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scope {
    pub workspace: WorkspaceId,
    pub governance: DocumentId,
    pub genesis: FactId,
    /// Format 3: invitations, the Admin role, pins and the reference map,
    /// member profiles. Fixed by the immutable genesis, never by a header
    /// write.
    pub invitations: bool,
}

impl Scope {
    /// The scope `genesis` defines.
    pub fn of(genesis: &SignedGenesis) -> Result<Self, CodecError> {
        Ok(Self {
            workspace: genesis.body.basis.workspace,
            governance: genesis.body.governance,
            genesis: genesis.id()?,
            invitations: genesis.body.issues_invitations(),
        })
    }

    /// The complete source-history audit, before any signature or pin: the
    /// header against this scope and the genesis it names, the allowed roots,
    /// and every operation the document ever held — values a later write
    /// hides included — against the format's append-only rules and, in
    /// format 3, its size bounds.
    pub fn audit(&self, doc: &LoroDoc) -> Result<(), CodecError> {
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
                            && keys.len() > MAX_FACTS + MAX_MEMBER_PROFILES
                        {
                            return Err(CodecError::TooLarge);
                        }
                    }
                }
            }
        }
        let mut immutable = BTreeMap::new();
        let mut references = BTreeMap::new();
        // Format 3's size bounds, checked as history is read and before any
        // signature (`koru_auth_core::governance::history`): a unit beyond
        // them is invalid everywhere.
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
                        if fact.body.dependencies.len() > MAX_DEPENDENCIES {
                            return Err(CodecError::TooLarge);
                        }
                        if earlier.is_none() {
                            let (count, bound) = if fact.body.action.is_member_profile() {
                                (&mut profiles, MAX_MEMBER_PROFILES)
                            } else {
                                (&mut membership, MAX_FACTS)
                            };
                            *count += 1;
                            if *count > bound {
                                return Err(CodecError::TooLarge);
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
                    // pin. Whether a fact pins it is the history check's.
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
                    if references.len() > MAX_FACTS + 1 {
                        return Err(CodecError::TooLarge);
                    }
                    let reference =
                        BindingReference::from_storage(text.as_str()).map_err(|_| refusal())?;
                    if evidence_key(reference.id().map_err(|_| refusal())?) != key.as_str() {
                        return Err(refusal());
                    }
                    check_pin_reference(&reference)?;
                } else {
                    return Err(refusal());
                }
            }
        }
        Ok(())
    }

    /// Whether one fact fits this unit and its format, before its signature.
    pub fn check_fact(&self, fact: &SignedFact) -> Result<(), CodecError> {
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

impl UnitAddress for Scope {
    type Refusal = CodecError;
    type Compatibility = Writable;
    fn validate(&self, doc: &LoroDoc) -> Result<Writable, CodecError> {
        self.audit(doc)?;
        Ok(Writable)
    }
}

/// One governance unit's document, audited against its [`Scope`]. Holding
/// one says its history has the unit's shape; it says nothing about whose
/// signatures it carries until [`Self::verify_pins`] (format 3) or the host
/// (formats 1 and 2) has checked them.
pub struct GovernanceUnit {
    inner: UnitDoc<Scope>,
}

impl GovernanceUnit {
    /// A fresh unit for `genesis`, written on `peer`: the header, and in
    /// format 3 the reference `owner` that the genesis pins, in the unit's
    /// first change. With `owner` the unit verifies its own genesis
    /// ([`Self::verify_pins`]); without it (formats 1 and 2) the caller has
    /// verified the genesis signature with the host.
    pub fn fresh(
        genesis: &SignedGenesis,
        owner: Option<&BindingReference>,
        peer: u64,
    ) -> Result<Self, CodecError> {
        let scope = Scope::of(genesis)?;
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
        unit.audit()?;
        if owner.is_some() {
            unit.verify_pins()?;
        }
        Ok(unit)
    }

    /// The unit `bytes` hold for `genesis`: format 3's byte bound before
    /// anything is decoded, then a complete snapshot (no missing ancestors),
    /// the complete-history audit, and the header's genesis equal to
    /// `genesis`. **No signature is checked here.**
    ///
    /// Bytes the holder wrote, or the gate's rebuild of bytes another device
    /// sent; never those bytes themselves ([`open_received`]).
    pub fn decode(bytes: &[u8], genesis: &SignedGenesis) -> Result<Self, CodecError> {
        let scope = Scope::of(genesis)?;
        if scope.invitations && bytes.len() > MAX_UNIT_BYTES {
            return Err(CodecError::TooLarge);
        }
        let unit = Self {
            inner: UnitDoc::load(bytes, scope)?,
        };
        if unit.genesis()? != *genesis {
            return Err(refusal());
        }
        Ok(unit)
    }

    /// [`Self::decode`] and then format 3's whole verification from the unit
    /// alone ([`Self::verify_pins`]). Formats 1 and 2 cannot verify
    /// themselves and refuse here (`PinError::Unpinned`): only the host that
    /// retains their keys can.
    pub fn open(bytes: &[u8], genesis: &SignedGenesis) -> Result<Self, CodecError> {
        if !genesis.body.issues_invitations() {
            return Err(PinError::Unpinned.into());
        }
        let unit = Self::decode(bytes, genesis)?;
        unit.verify_pins()?;
        Ok(unit)
    }

    /// The scope this unit was audited against.
    pub fn scope(&self) -> Scope {
        self.inner.unit
    }

    pub fn genesis(&self) -> Result<SignedGenesis, CodecError> {
        serde_json::from_str(
            &string(&self.inner.doc.get_map("meta"), "genesis").ok_or_else(refusal)?,
        )
        .map_err(|_| refusal())
    }

    /// Whether this is format 3: pins, references and member profiles.
    pub fn is_pinned(&self) -> bool {
        self.inner.unit.invitations
    }

    pub fn facts(&self) -> Result<BTreeMap<FactId, SignedFact>, CodecError> {
        let mut facts = BTreeMap::new();
        for (_, value) in entries(&self.inner.doc.get_map("facts")) {
            let ValueOrContainer::Value(LoroValue::String(encoded)) = value else {
                return Err(refusal());
            };
            let fact: SignedFact = serde_json::from_str(encoded.as_str()).map_err(|_| refusal())?;
            facts.insert(fact.id()?, fact);
        }
        Ok(facts)
    }

    /// The reference map: empty for formats 1 and 2.
    pub fn references(&self) -> Result<BTreeMap<BindingEvidenceId, BindingReference>, CodecError> {
        let mut references = BTreeMap::new();
        if !self.is_pinned() {
            return Ok(references);
        }
        for (_, value) in entries(&self.inner.doc.get_map("references")) {
            let ValueOrContainer::Value(LoroValue::String(text)) = value else {
                return Err(refusal());
            };
            let reference = BindingReference::from_storage(text.as_str()).map_err(|_| refusal())?;
            references.insert(reference.id().map_err(|_| refusal())?, reference);
        }
        Ok(references)
    }

    /// The complete-history audit again, on the document as it is now: every
    /// historical insertion for one key byte-identical, nothing deleted.
    /// Authenticating the visible values after it therefore authenticates
    /// every retained historical copy as well.
    pub fn audit(&self) -> Result<(), CodecError> {
        self.inner.unit.audit(&self.inner.doc)
    }

    /// Format 3's history check, which needs nothing but the unit: the
    /// neutral core's rules (causally complete, no Grant names the Owner, a
    /// generation held only after it was granted, every fact and the genesis
    /// signed under its generation's pin, every pin source valid by the same
    /// rules), over exactly what this unit holds.
    pub fn verify_pins(&self) -> Result<(), CodecError> {
        self.verify_pins_except(None)
    }

    /// [`Self::verify_pins`], except that the signature of `unsigned` is not
    /// checked: only a write-path trial candidate is ever named. Every
    /// structural rule still applies to it.
    pub fn verify_pins_except(&self, unsigned: Option<FactId>) -> Result<(), CodecError> {
        Ok(verify_pinned_history(
            &self.genesis()?,
            &self.facts()?,
            &self.references()?,
            unsigned,
        )?)
    }

    pub fn snapshot(&self) -> Result<Vec<u8>, CodecError> {
        self.inner.snapshot()
    }

    pub fn updates_since(&self, version: &VersionVector) -> Result<Vec<u8>, CodecError> {
        self.inner
            .doc
            .export(loro::ExportMode::updates(version))
            .map_err(|_| refusal())
    }

    pub fn set_peer_id(&self, peer: u64) -> Result<(), CodecError> {
        self.inner.doc.set_peer_id(peer).map_err(|_| refusal())
    }

    pub fn peer_id(&self) -> u64 {
        self.inner.doc.peer_id()
    }

    pub fn version(&self) -> VersionVector {
        self.inner.version()
    }

    pub fn frontiers(&self) -> Vec<u8> {
        self.inner.doc.oplog_frontiers().encode()
    }

    /// Write `fact` under its id. Pending until [`Self::commit`]; the caller
    /// audits and verifies the result before keeping it.
    pub fn insert_fact(&self, fact: &SignedFact) -> Result<(), CodecError> {
        let key = fact.id()?.key();
        let encoded = serde_json::to_string(fact).map_err(|_| refusal())?;
        self.inner
            .doc
            .get_map("facts")
            .insert(&key, encoded)
            .map_err(|_| refusal())
    }

    /// Write `reference` under its evidence id, only if absent: a regrant may
    /// pin a reference the map already holds, and rewriting the same bytes
    /// would add an operation for nothing.
    pub fn insert_reference(&self, reference: &BindingReference) -> Result<(), CodecError> {
        insert_reference(&self.inner.doc, reference)
    }

    /// Commit what [`Self::insert_fact`] and [`Self::insert_reference`] wrote
    /// as one change.
    pub fn commit(&self) {
        self.inner.doc.commit();
    }

    /// Stage `frames` on a fork of this unit and audit the complete
    /// candidate ([`UnitDoc::staged_import`]). Signatures are the caller's to
    /// check on what this returns.
    pub fn staged_import(&self, frames: &[Vec<u8>]) -> Result<Staged<Self>, CodecError> {
        Ok(self
            .inner
            .staged_import(frames)?
            .map(|inner| Self { inner }))
    }
}

fn insert_reference(doc: &LoroDoc, reference: &BindingReference) -> Result<(), CodecError> {
    let key = evidence_key(reference.id().map_err(|_| refusal())?);
    let map = doc.get_map("references");
    if map.get(&key).is_none() {
        map.insert(&key, reference.storage().map_err(|_| refusal())?)
            .map_err(|_| refusal())?;
    }
    Ok(())
}

/// Why [`open_received`] or [`open_own`] refused: the gate, or the unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadError {
    Gate(GateError),
    Codec(CodecError),
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Gate(error) => fmt::Display::fmt(error, f),
            Self::Codec(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl std::error::Error for ReadError {}

/// A format 3 unit another device sent, for `genesis`: the gate's rebuild
/// ([`gate::admit_received`]), then [`GovernanceUnit::open`] on that rebuild.
/// Returns the unit and the rebuilt bytes, the only bytes to keep. The input
/// bytes themselves are never decoded.
pub fn open_received(
    bytes: &[u8],
    genesis: &SignedGenesis,
) -> Result<(GovernanceUnit, Vec<u8>), ReadError> {
    let admitted = gate::admit_received(bytes).map_err(ReadError::Gate)?;
    drop(admitted.doc);
    let unit = GovernanceUnit::open(&admitted.snapshot, genesis).map_err(ReadError::Codec)?;
    Ok((unit, admitted.snapshot))
}

/// A format 3 unit whose bytes the holder wrote, for `genesis`: the
/// own-bytes gate ([`gate::read_own`]), then [`GovernanceUnit::open`].
pub fn open_own(bytes: &[u8], genesis: &SignedGenesis) -> Result<GovernanceUnit, ReadError> {
    drop(gate::read_own(bytes).map_err(ReadError::Gate)?);
    GovernanceUnit::open(bytes, genesis).map_err(ReadError::Codec)
}

#[cfg(test)]
mod tests;
