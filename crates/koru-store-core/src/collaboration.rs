// SPDX-License-Identifier: MPL-2.0

//! Internal shared-authority cut. No public activation or shared content ingress
//! is enabled. ActivationBasis is supplied by trusted host authority, never
//! inferred from root placement, a caller's Profile ID or an empty database.

use crate::ids::{AdmissionInvitationId, AdmissionTransferId};
use crate::{Code, DocumentId, Error, ProfileId, Result, WorkspaceId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

mod projection;
mod unit;
pub use projection::{GovernanceProjection, InvitationState, IssuedInvitation};
pub use unit::Governance;

pub const GOVERNANCE_FORMAT: i64 = 1;
pub const SEALED_GOVERNANCE_FORMAT: i64 = 2;
/// Fresh sealed, invitation-capable genesis (Q34). Formats 1 and 2 stay
/// readable, are never rewritten, and can neither issue nor redeem.
pub const INVITATION_GOVERNANCE_FORMAT: i64 = 3;
pub const SHARED_MANIFEST_FORMAT: i64 = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub struct FactId(pub [u8; 32]);

impl FactId {
    pub fn key(self) -> String {
        self.0.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

/// Serialized by name. Declaration order is not authority order (that lives
/// in `koru_collab_governance::Role`); Admin is appended so no existing
/// encoding moves. Admin exists only in governance format 3.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Role {
    Viewer,
    Editor,
    Owner,
    Admin,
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

/// The exact history and Trash disclosure a claimant explicitly accepts.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Disclosure {
    pub history: bool,
    pub trash: bool,
}

/// The resource authority an invitation designates as its redeemer: the
/// workspace admission fence's activated generation and transfer. A new write
/// needs that exact fence; it is neither a participant nor a claim slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Designation {
    pub generation: i64,
    pub transfer: AdmissionTransferId,
}

/// One immutable signed invitation definition. The issuer Actor and its
/// membership generation are the fact's own signed fields; the workspace,
/// governance and genesis are bound by the fact body. Its policy basis is the
/// fact's causal dependencies. No bearer secret, only its digest.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvitationPolicy {
    pub instance: AdmissionInvitationId,
    pub mode: crate::admission::Mode,
    pub role: Role,
    pub disclosure: Disclosure,
    pub expires_at_ms: i64,
    pub secret_digest: [u8; 32],
    pub redeemer: Designation,
}

impl InvitationPolicy {
    pub fn validate(&self) -> Result<()> {
        // Finite: a real authority deadline, never an open-ended sentinel.
        if self.expires_at_ms <= 0
            || self.expires_at_ms == i64::MAX
            || self.redeemer.generation <= 0
        {
            return Err(Error::bare(Code::InvalidRequest));
        }
        Ok(())
    }
    /// Digest of the complete canonical definition; the `Invitation.digest`
    /// that every claim/result pins. Not possession proof.
    pub fn digest(&self) -> Result<crate::admission::Digest> {
        self.validate()?;
        Ok(crate::admission::Digest(
            *blake3::hash(&canonical(b"koru:workspace-invitation:v1\0", self)?).as_bytes(),
        ))
    }
    /// The exact offered effect a claimant must explicitly accept.
    pub fn effect(&self) -> Result<crate::admission::Digest> {
        effect_digest(self.role, self.disclosure)
    }
}

/// Store-role view of the governance model's invitation capability rule:
/// who may issue or cancel (Owner and Admin). The signer of a redeeming Grant
/// is bounded by [`can_offer_role`] for the role the invitation offers.
/// Never compare a role inline for these.
pub fn can_manage_invitations(role: Role) -> bool {
    koru_collab_governance::can_manage_invitations(projection::to_role(role))
}

/// Store-role view of the model's rule for which role a member may give:
/// what an invitation may offer and what a Grant may grant. The reducer
/// applies it at the Issue's basis, at redemption and to the Grant itself.
pub fn can_offer_role(issuer: Role, offered: Role) -> bool {
    koru_collab_governance::can_offer_role(
        projection::to_role(issuer),
        projection::to_role(offered),
    )
}

/// Who may write shared content: Editor, Admin and Owner. Every content
/// write permission decision goes through this.
pub fn can_write_content(role: Role) -> bool {
    koru_collab_governance::can_write_content(projection::to_role(role))
}

/// `Request.effect` for a Workspace target: requested role plus explicit
/// history/Trash disclosure, in a fixed domain.
pub fn effect_digest(role: Role, disclosure: Disclosure) -> Result<crate::admission::Digest> {
    #[derive(Serialize)]
    struct Effect {
        role: Role,
        disclosure: Disclosure,
    }
    Ok(crate::admission::Digest(
        *blake3::hash(&canonical(
            b"koru:workspace-admission-effect:v1\0",
            &Effect { role, disclosure },
        )?)
        .as_bytes(),
    ))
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
    /// Invitation policy by an Owner or Admin; invitation-capable governance
    /// only. Never a membership change, never a predecessor or generation step.
    Issue(InvitationPolicy),
    /// Owner or Admin; terminal for the instance; invitation-capable only.
    Cancel {
        invitation: AdmissionInvitationId,
    },
}

impl Action {
    pub fn is_invitation_policy(&self) -> bool {
        matches!(self, Self::Issue(_) | Self::Cancel { .. })
    }
    /// The Admin role exists only in governance format 3, which is
    /// unreleased and extended in place; formats 1 and 2 refuse it. A format
    /// gate on the encoded role, not an authorization rule.
    pub fn needs_format_three(&self) -> bool {
        match self {
            Self::Grant { role, .. } | Self::SetRole { role, .. } => matches!(role, Role::Admin),
            Self::Issue(policy) => matches!(policy.role, Role::Admin),
            Self::Remove { .. }
            | Self::Leave { .. }
            | Self::SetAppearance(_)
            | Self::Cancel { .. } => false,
        }
    }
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
        match &body.action {
            Action::SetAppearance(value) => value.validate()?,
            Action::Issue(policy) => policy.validate()?,
            _ => {}
        }
        // One fact domain: an added enum variant is tagged in the JSON, so
        // earlier facts' canonical bytes are unchanged.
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
    /// Absent for formats 1 and 2, whose bytes are unchanged. Present selects
    /// v3 signing and governance format 3, which also requires the sealed
    /// attachment commitment. Only a fresh activation can carry it: an
    /// existing unit's header and genesis are immutable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invitations: Option<InvitationRules>,
}

/// The invitation reducer and redemption rule a format-3 genesis adopts.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvitationRules {
    pub version: u32,
}

impl InvitationRules {
    pub const V1: Self = Self { version: 1 };
}

impl GenesisBody {
    pub fn governance_format(&self) -> i64 {
        if self.invitations.is_some() {
            INVITATION_GOVERNANCE_FORMAT
        } else if self.initial_attachments.is_some() {
            SEALED_GOVERNANCE_FORMAT
        } else {
            GOVERNANCE_FORMAT
        }
    }
    /// Only fresh format-3 governance can issue or redeem invitations.
    pub fn issues_invitations(&self) -> bool {
        self.invitations.is_some()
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
        if let Some(rules) = body.invitations {
            if rules != InvitationRules::V1 || body.initial_attachments.is_none() {
                return Err(Error::bare(Code::InvalidRequest));
            }
            body.manifest_head()?;
            canonical(b"koru:workspace-governance:genesis:v3\0", body)
        } else if body.initial_attachments.is_some() {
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

/// What the Store reads about a workspace for an activation check, from its
/// own catalog, never from a caller.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivationEvidence {
    /// The creation seal the workspace's root catalog unit carries: immutable
    /// birth evidence. `None` for a workspace without one.
    pub seal: Option<crate::creation::Seal>,
    /// The Profile the workspace is placed in now: the root unit's current
    /// placement, and only when the `workspaces.owner` projection agrees.
    /// `None` when it is unassigned, pending, under a Holder, or the two
    /// disagree. The seal names no Profile and outlives a move, so this is
    /// what ties an activation to the acting Profile.
    pub placement: Option<ProfileId>,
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
    /// [`Self::check_activation`] with what the Store read about the
    /// workspace from its own catalog ([`ActivationEvidence`]): its creation
    /// seal and its current placement. The Store calls this form, reading the
    /// evidence again inside the fence before it commits; an authority that
    /// decides on it (the host's local authority permits only a workspace this
    /// device sealed, placed in the actor's own Profile) overrides it. The
    /// default ignores the evidence, which only an authority that never needed
    /// it can do.
    fn check_sealed_activation(
        &self,
        basis: &ActivationBasis,
        _evidence: &ActivationEvidence,
    ) -> Result<()> {
        self.check_activation(basis)
    }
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
