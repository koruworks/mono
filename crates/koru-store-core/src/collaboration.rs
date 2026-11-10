// SPDX-License-Identifier: MPL-2.0

//! Internal shared-authority cut. No public activation or shared content ingress
//! is enabled. ActivationBasis is supplied by trusted host authority, never
//! inferred from root placement, a caller's Profile ID or an empty database.

use crate::{Code, DocumentId, Error, ProfileId, Result, WorkspaceId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

mod projection;
mod unit;
pub use projection::GovernanceProjection;
pub use unit::Governance;

pub const GOVERNANCE_FORMAT: i64 = 1;
pub const SEALED_GOVERNANCE_FORMAT: i64 = 2;
pub const SHARED_MANIFEST_FORMAT: i64 = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub struct FactId(pub [u8; 32]);

impl FactId {
    pub fn key(self) -> String {
        self.0.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Role {
    Viewer,
    Editor,
    Owner,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Generation {
    Initial,
    Granted(FactId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Expected {
    pub generation: Generation,
    pub predecessor: Option<FactId>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Appearance {
    pub name: String,
    pub icon: Option<String>,
    pub color: Option<String>,
}

impl Appearance {
    pub fn validate(&self) -> Result<()> {
        if crate::model::validate_name(self.name.clone(), "workspace name")? != self.name {
            return Err(Error::bare(Code::InvalidRequest));
        }
        // Shared authority fields remain opaque forward-compatible tokens.
        // This shared-only bound does not change private appearance storage.
        if self.icon.as_ref().is_some_and(|value| value.len() > 4096)
            || self.color.as_ref().is_some_and(|value| value.len() > 4096)
        {
            return Err(Error::bare(Code::PayloadTooLarge));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Action {
    Grant {
        target: ProfileId,
        expected: Option<Expected>,
        role: Role,
    },
    SetRole {
        target: ProfileId,
        expected: Expected,
        role: Role,
    },
    Remove {
        target: ProfileId,
        expected: Expected,
    },
    Leave {
        expected: Expected,
    },
    SetAppearance(Appearance),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Actor {
    pub profile: ProfileId,
    pub device: [u8; 16],
    pub binding: BindingEvidenceId,
}

/// Full immutable locator for retained authenticated binding evidence. Existing
/// relationship/grant IDs and verified trust paths can underlie this locator;
/// its production resolver belongs to P03a. Never a local trust revision, new
/// participant identity, or a claim that workspace custody proves Profile trust.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub struct BindingEvidenceId(pub [u8; 32]);

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FactBody {
    pub workspace: WorkspaceId,
    pub governance: DocumentId,
    pub genesis: FactId,
    pub actor: Actor,
    pub issuer_generation: Generation,
    pub dependencies: BTreeSet<FactId>,
    pub action: Action,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedFact {
    pub body: FactBody,
    pub signature: Vec<u8>,
}

impl SignedFact {
    pub fn signing_bytes(body: &FactBody) -> Result<Vec<u8>> {
        if let Action::SetAppearance(value) = &body.action {
            value.validate()?;
        }
        canonical(b"koru:workspace-governance:fact:v1\0", body)
    }
    pub fn id(&self) -> Result<FactId> {
        Ok(FactId(
            *blake3::hash(&Self::signing_bytes(&self.body)?).as_bytes(),
        ))
    }
}

/// Unique resource activation authority is an explicit external assumption of
/// this internal cut. It is not established by a local CAS or mutable placement.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationBasis {
    pub workspace: WorkspaceId,
    pub authority_id: [u8; 32],
    pub actor: Actor,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GenesisBody {
    pub basis: ActivationBasis,
    pub request_id: [u8; 16],
    pub manifest: DocumentId,
    pub governance: DocumentId,
    /// Exact prepared encoding is signed; commit compares decoded semantics.
    pub manifest_version: Vec<u8>,
    pub appearance: Appearance,
    /// Absent is the immutable legacy v1 body. Present selects v2 signing and
    /// governance format 2; old readers reject the unknown field/version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_attachments: Option<crate::shared_blobs::Commitment>,
}

impl GenesisBody {
    pub fn governance_format(&self) -> i64 {
        if self.initial_attachments.is_some() {
            SEALED_GOVERNANCE_FORMAT
        } else {
            GOVERNANCE_FORMAT
        }
    }
    pub fn manifest_head(&self) -> Result<loro::VersionVector> {
        if self.initial_attachments.is_some() {
            crate::shared_blobs::SemanticVersion::from_bytes(&self.manifest_version)?.version()
        } else {
            loro::VersionVector::decode(&self.manifest_version)
                .map_err(|_| Error::bare(Code::InvalidRequest))
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedGenesis {
    pub body: GenesisBody,
    pub signature: Vec<u8>,
}

impl SignedGenesis {
    pub fn signing_bytes(body: &GenesisBody) -> Result<Vec<u8>> {
        body.appearance.validate()?;
        if body.initial_attachments.is_some() {
            body.manifest_head()?;
            canonical(b"koru:workspace-governance:genesis:v2\0", body)
        } else {
            canonical(b"koru:workspace-governance:genesis:v1\0", body)
        }
    }
    pub fn id(&self) -> Result<FactId> {
        Ok(FactId(
            *blake3::hash(&Self::signing_bytes(&self.body)?).as_bytes(),
        ))
    }
}

/// Host-injected authority. Historical verification must retain authenticated
/// keys after revocation; current command checks are separate and fail closed.
pub trait Authority {
    fn verify_history(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        message: &[u8],
        signature: &[u8],
    ) -> Result<()>;
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> Result<()>;
    fn check_activation(&self, basis: &ActivationBasis) -> Result<()>;
    /// Execute exactly once while holding the local current-authority fence.
    /// No Agent/network/vault wait is allowed here. Revocation cannot interleave
    /// with this bounded local durable commit; historical verification is separate.
    fn with_current(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum ResourceKind {
    Content,
    Manifest,
    Governance,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceDescriptor {
    pub workspace: WorkspaceId,
    pub resource: DocumentId,
    pub kind: ResourceKind,
    pub format: i64,
    pub genesis: FactId,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivationReceipt {
    pub genesis: SignedGenesis,
    pub genesis_id: FactId,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    Applied,
    PendingDependencies(BTreeSet<FactId>),
    MalformedCausalCycle,
    RejectedAtBasis(koru_collab_governance::Refusal),
    RejectedAtProjection(koru_collab_governance::Refusal),
}

/// All changes belong to one WorkspaceRepo transaction. The manifest base is
/// compared semantically under that same transaction before any row changes.
pub struct ActivationCommit {
    pub sealed: Option<crate::shared_blobs::SealedCommit>,
    pub receipt: ActivationReceipt,
    pub descriptors: Vec<ResourceDescriptor>,
    pub manifest_update: crate::ports::UpdateBatch,
    pub governance_update: crate::ports::UpdateBatch,
}

/// Exact authoritative resource set, sorted by full resource identity. Physical
/// rows retained after a move are deliberately not shared by their presence.
pub fn descriptors_for(
    manifest: &crate::Manifest,
    receipt: &ActivationReceipt,
) -> Result<Vec<ResourceDescriptor>> {
    if !manifest.matches_shared(receipt) {
        return Err(Error::bare(Code::CorruptState));
    }
    let body = &receipt.genesis.body;
    let mut kinds = BTreeMap::from([
        (
            body.manifest,
            (ResourceKind::Manifest, SHARED_MANIFEST_FORMAT),
        ),
        (
            body.governance,
            (ResourceKind::Governance, body.governance_format()),
        ),
    ]);
    for entry in manifest.entries() {
        for id in std::iter::once(entry.id).chain(entry.note) {
            if id == body.manifest || id == body.governance {
                return Err(refusal());
            }
            // Content classification v1 is independent of the opaque body's
            // application-owned schema; this is not a claim that every body is v1.
            kinds.insert(id, (ResourceKind::Content, 1));
        }
    }
    Ok(kinds
        .into_iter()
        .map(|(resource, (kind, format))| ResourceDescriptor {
            workspace: body.basis.workspace,
            resource,
            kind,
            format,
            genesis: receipt.genesis_id,
        })
        .collect())
}

pub(crate) fn canonical(domain: &[u8], value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = domain.to_vec();
    // These are closed structs/enums plus sorted sets, never JSON object maps.
    bytes.extend(serde_json::to_vec(value).map_err(|_| Error::bare(Code::InvalidRequest))?);
    Ok(bytes)
}

pub(crate) fn refusal() -> Error {
    Error::bare(Code::Forbidden)
}

#[cfg(test)]
mod tests;
