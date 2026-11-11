// SPDX-License-Identifier: MPL-2.0

use super::*;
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
    /// Format 3: invitations, Admin and transfer. Fixed by the immutable
    /// genesis, never by a header write.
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
            !["meta", "facts"].contains(&key.as_str()) || !matches!(value, LoroValue::Map(_))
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
        // policy, the Admin role or ownership transfer: those exist only in
        // format 3, the invitation-capable genesis.
        if (fact.body.action.is_invitation_policy() || fact.body.action.needs_format_three())
            && !self.invitations
        {
            return Err(refusal());
        }
        match &fact.body.action {
            Action::SetAppearance(appearance) => appearance.validate()?,
            Action::Issue(policy) => policy.validate()?,
            _ => {}
        }
        Ok(())
    }
}

pub struct Governance {
    inner: UnitDoc<Scope>,
}

impl Governance {
    pub fn create(genesis: &SignedGenesis, peer: u64, authority: &dyn Authority) -> Result<Self> {
        authority.verify_history(
            genesis.body.basis.workspace,
            &genesis.body.basis.actor,
            &SignedGenesis::signing_bytes(&genesis.body)?,
            &genesis.signature,
        )?;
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
            Ok(())
        })?;
        scope.validate(&inner.doc)?;
        Ok(Self { inner })
    }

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

    pub fn verify(&self, authority: &dyn Authority) -> Result<()> {
        // Validation requires every historical insertion for one key to be
        // byte-identical and forbids deletion. Authenticating the visible value
        // therefore authenticates every retained historical copy as well.
        self.inner.unit.validate(&self.inner.doc)?;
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

    pub fn with_fact(&self, fact: &SignedFact, authority: &dyn Authority) -> Result<Self> {
        authority.check_current(fact.body.workspace, &fact.body.actor)?;
        self.inner.unit.check_fact(fact)?;
        authority.verify_history(
            fact.body.workspace,
            &fact.body.actor,
            &SignedFact::signing_bytes(&fact.body)?,
            &fact.signature,
        )?;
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
