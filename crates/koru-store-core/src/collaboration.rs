// SPDX-License-Identifier: MPL-2.0

//! Internal shared-authority cut. No public activation or shared content ingress
//! is enabled. ActivationBasis is supplied by trusted host authority, never
//! inferred from root placement, a caller's Profile ID or an empty database.

use crate::ids::{AdmissionInvitationId, AdmissionTransferId};
use crate::{Code, DocumentId, Error, ProfileId, Result, WorkspaceId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

mod history;
mod members;
mod pins;
mod projection;
mod unit;
pub use history::{
    FACT_WATERMARK, HistoryFull, MAX_DEPENDENCIES, MAX_FACTS, MAX_MEMBER_PROFILES, MAX_UNIT_BYTES,
    MEMBER_PROFILE_WATERMARK, NAMES_PER_MEMBER, OWNER_RESERVE, RESERVE_LIMIT, bounded_dependencies,
    names_fit, names_full, reserve_allows,
};
pub use members::{APPEARANCE_LIMIT, AppearanceChange, MemberChange, MemberPlan, MemberRefusal};
pub use pins::{PinError, PinKind, check_actor_reference, check_pin_reference};
pub use projection::{GovernanceProjection, InvitationState, IssuedInvitation, MemberView};
pub use unit::{ForeignCandidate, ForeignRefusal, Governance, RejoinRecordRefusal};

pub const GOVERNANCE_FORMAT: i64 = 1;
pub const SEALED_GOVERNANCE_FORMAT: i64 = 2;
/// Fresh sealed, invitation-capable genesis (Q34). Formats 1 and 2 stay
/// readable, are never rewritten, and can neither issue nor redeem.
pub const INVITATION_GOVERNANCE_FORMAT: i64 = 3;
pub const SHARED_MANIFEST_FORMAT: i64 = 3;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct FactId(pub [u8; 32]);

impl FactId {
    pub fn parse_key(value: &str) -> Option<Self> {
        if value.len() != 64
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return None;
        }
        let mut bytes = [0; 32];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16).ok()?;
        }
        Some(Self(bytes))
    }

    pub fn key(self) -> String {
        self.0.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

/// Serialized by name. Declaration order is not authority order (that lives
/// in `koru_collab_governance::Role`); Admin is appended so no existing
/// encoding moves. Admin exists only in governance format 3.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Role {
    Viewer,
    Editor,
    Owner,
    Admin,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Generation {
    Initial,
    Granted(FactId),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Expected {
    pub generation: Generation,
    pub predecessor: Option<FactId>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Disclosure {
    pub history: bool,
    pub trash: bool,
}

/// The resource authority an invitation designates as its redeemer: the
/// workspace admission fence's activated generation and transfer. A new write
/// needs that exact fence; it is neither a participant nor a claim slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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

/// Store-role view of the model's rule for whom a member may change or
/// remove: the Owner manages Admins, Editors and Viewers; an Admin manages
/// Editors and Viewers; nobody manages the Owner.
pub fn can_manage_member(issuer: Role, target: Role) -> bool {
    koru_collab_governance::can_manage_member(
        projection::to_role(issuer),
        projection::to_role(target),
    )
}

/// Store-role view of the model's rule for a shared workspace's name, icon
/// and color (`SetAppearance`): the Owner alone.
pub fn can_set_appearance(role: Role) -> bool {
    koru_collab_governance::can_set_appearance(projection::to_role(role))
}

/// Store-role view of the model's Leave rule: everyone but the Owner.
pub fn can_leave(role: Role) -> bool {
    koru_collab_governance::can_leave(projection::to_role(role))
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

/// What a member states about themselves to the other members: the confirmed
/// person name and the Profile's color token and emoji, exactly what
/// `Store::profile_public_identity` projects, and nothing else of the Profile
/// (no picture, no organizational label). Governance format 3 only.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct MemberProfile {
    pub name: String,
    pub color: Option<String>,
    /// Optional public emoji; absent fields retain the original signed bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

// A person's name is not diagnostic output, and facts are logged with `?`.
impl std::fmt::Debug for MemberProfile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            name: _,
            color,
            icon: _,
        } = self;
        f.debug_struct("MemberProfile")
            .field("name", &format_args!("<redacted>"))
            .field("color", color)
            .finish()
    }
}

impl MemberProfile {
    /// The name exactly as `validate_name` would confirm it (trimmed, at most
    /// 200 characters, never empty), with color and public emoji each within
    /// Q9's 4 KiB bound. Uploaded picture references are not public emoji.
    pub fn validate(&self) -> Result<()> {
        if crate::model::validate_name(self.name.clone(), "member name")? != self.name {
            return Err(Error::bare(Code::InvalidRequest));
        }
        if self.color.as_ref().is_some_and(|value| value.len() > 4096)
            || self.icon.as_ref().is_some_and(|value| value.len() > 4096)
        {
            return Err(Error::bare(Code::PayloadTooLarge));
        }
        if self
            .icon
            .as_deref()
            .is_some_and(|icon| icon.starts_with("blob:"))
        {
            return Err(Error::bare(Code::InvalidRequest));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Action {
    /// `pin` is the admitted member's binding evidence id, the device whose
    /// signatures count for this membership generation: required in
    /// governance format 3, refused in formats 1 and 2, whose Grant bytes are
    /// unchanged because an absent pin is not encoded.
    Grant {
        target: ProfileId,
        expected: Option<Expected>,
        role: Role,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pin: Option<BindingEvidenceId>,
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
    /// A member's own public name and color, for the other members. Never a
    /// membership change: the membership model never sees it. It names no
    /// target, so it can only ever be about its signer. Format 3 only.
    SetMemberProfile(MemberProfile),
}

impl Action {
    pub fn is_invitation_policy(&self) -> bool {
        matches!(self, Self::Issue(_) | Self::Cancel { .. })
    }
    /// A member-profile fact: projected beside the membership model, never
    /// into it.
    pub fn is_member_profile(&self) -> bool {
        matches!(self, Self::SetMemberProfile(_))
    }
    /// The Admin role, a Grant's pin and the member-profile fact exist only in
    /// governance format 3, which is unreleased and extended in place;
    /// formats 1 and 2 refuse them. A format gate on the encoding, not an
    /// authorization rule.
    pub fn needs_format_three(&self) -> bool {
        match self {
            Self::Grant { role, pin, .. } => matches!(role, Role::Admin) || pin.is_some(),
            Self::SetRole { role, .. } => matches!(role, Role::Admin),
            Self::Issue(policy) => matches!(policy.role, Role::Admin),
            Self::SetMemberProfile(_) => true,
            Self::Remove { .. }
            | Self::Leave { .. }
            | Self::SetAppearance(_)
            | Self::Cancel { .. } => false,
        }
    }
    /// The evidence id this fact pins, if it is a Grant that carries one.
    pub fn pin(&self) -> Option<BindingEvidenceId> {
        match self {
            Self::Grant { pin, .. } => *pin,
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Actor {
    pub profile: ProfileId,
    pub device: [u8; 16],
    pub binding: BindingEvidenceId,
}

/// The blake3 hash of a binding reference's canonical bytes
/// (`profile_units::binding`). In governance format 3 the reference itself
/// travels in the unit's reference map under this id, and each membership
/// pins one. Never a local trust revision, new participant identity, or a
/// claim that workspace custody proves Profile trust.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BindingEvidenceId(pub [u8; 32]);

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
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
            Action::SetMemberProfile(profile) => profile.validate()?,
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

/// Host-injected authority: **whether an actor may act on this device now**.
/// Current command checks fail closed.
///
/// **History is not the host's question in governance format 3.** A format 3
/// unit carries every member's binding reference and pins each membership to
/// one of them, so it verifies its own history from its own bytes
/// ([`Governance::verify`]); [`Self::verify_history`] is never asked for it.
/// That is what lets any device holding the unit verify every fact in it,
/// this device's own facts included while its binding is not published, after
/// an identity reset, or for a Profile it no longer anchors.
pub trait Authority {
    /// **Formats 1 and 2 only**, which carry no binding references: the host's
    /// retained key for this actor must verify these bytes. Those formats can
    /// never issue or redeem an invitation, so no other person's fact can ever
    /// be in one; they stay readable for what was written in them.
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
