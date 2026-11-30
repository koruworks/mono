// SPDX-License-Identifier: MPL-2.0

//! A shared workspace's signed governance facts, and their pure evaluation.
//!
//! The immutable signed genesis and facts, their canonical bytes and full
//! content-derived ids, the role rules (each a view of the
//! `koru_collab_governance` reducer, never a second policy), format 3's pins
//! ([`pins`]), the causal history and its bounds ([`history`]), the whole
//! check of a governance held as values ([`set`]), the projection
//! ([`projection`]) and member planning ([`members`]).
//!
//! **Values describe claims; evaluating them reads nothing else.** Storage —
//! Store's Loro governance unit, its hostile-input snapshot gate, activation
//! receipts and resource descriptors, and the host's `Authority` for formats 1
//! and 2 — stays with its owner and hands this module the genesis, facts and
//! binding references it holds. Store re-exports these same nominal types at
//! their old `koru_store_core::collaboration` paths and maps
//! [`GovernanceError`] to its own error codes.

use crate::admission::{Digest, Mode};
use crate::binding::BindingReference;
use crate::name::{NameError, validate_name};
use crate::{
    AdmissionInvitationId, AdmissionTransferId, BindingEvidenceId, DocumentId, ProfileId,
    WorkspaceId,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;

#[cfg(any(test, feature = "test-fixtures"))]
pub mod fixtures;
pub mod foreign;
pub mod history;
pub mod material;
pub mod members;
pub mod pins;
pub mod projection;
pub mod set;

use pins::PinError;

pub const GOVERNANCE_FORMAT: i64 = 1;
pub const SEALED_GOVERNANCE_FORMAT: i64 = 2;
/// Fresh sealed, invitation-capable genesis (Q34). Formats 1 and 2 stay
/// readable, are never rewritten, and can neither issue nor redeem.
pub const INVITATION_GOVERNANCE_FORMAT: i64 = 3;

/// Why a governance value or history is refused. Store maps each to the code
/// and detail its callers saw before the extraction: `Invalid` and `Name` to
/// `InvalidRequest`, `TooLarge` to `PayloadTooLarge`, and `Refused`, `Pin` and
/// `MissingDependency` to `Forbidden`; only `Name`, `Pin` and
/// `MissingDependency` carry their text as the detail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GovernanceError {
    /// Outside the value's contract: an unsupported genesis shape, a
    /// non-canonical manifest version, an open-ended deadline, a value that
    /// does not encode.
    Invalid,
    /// A workspace or member name the one name rule refuses.
    Name(NameError),
    /// An opaque shared-authority token beyond its 4 KiB bound.
    TooLarge,
    /// The history or the reducer refuses.
    Refused,
    /// A pin refusal: whose signatures a format 3 unit believes.
    Pin(PinError),
    /// A fact depends on one the history lacks (format 3 is causally
    /// complete).
    MissingDependency,
}

impl fmt::Display for GovernanceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => f.write_str("the governance value is outside its contract"),
            Self::Name(error) => fmt::Display::fmt(error, f),
            Self::TooLarge => f.write_str("a shared appearance or profile field is too large"),
            Self::Refused => f.write_str("governance refuses this"),
            Self::Pin(error) => fmt::Display::fmt(error, f),
            Self::MissingDependency => {
                f.write_str("a fact depends on one this governance unit lacks")
            }
        }
    }
}

impl std::error::Error for GovernanceError {}

impl From<PinError> for GovernanceError {
    fn from(error: PinError) -> Self {
        Self::Pin(error)
    }
}

impl From<NameError> for GovernanceError {
    fn from(error: NameError) -> Self {
        Self::Name(error)
    }
}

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
    pub fn validate(&self) -> Result<(), GovernanceError> {
        if validate_name(self.name.clone(), "workspace name")? != self.name {
            return Err(GovernanceError::Invalid);
        }
        // Shared authority fields remain opaque forward-compatible tokens.
        // This shared-only bound does not change private appearance storage.
        if self.icon.as_ref().is_some_and(|value| value.len() > 4096)
            || self.color.as_ref().is_some_and(|value| value.len() > 4096)
        {
            return Err(GovernanceError::TooLarge);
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
    pub mode: Mode,
    pub role: Role,
    pub disclosure: Disclosure,
    pub expires_at_ms: i64,
    pub secret_digest: [u8; 32],
    pub redeemer: Designation,
}

impl InvitationPolicy {
    pub fn validate(&self) -> Result<(), GovernanceError> {
        // Finite: a real authority deadline, never an open-ended sentinel.
        if self.expires_at_ms <= 0
            || self.expires_at_ms == i64::MAX
            || self.redeemer.generation <= 0
        {
            return Err(GovernanceError::Invalid);
        }
        Ok(())
    }
    /// Digest of the complete canonical definition; the `Invitation.digest`
    /// that every claim/result pins. Not possession proof.
    pub fn digest(&self) -> Result<Digest, GovernanceError> {
        self.validate()?;
        Ok(Digest(
            *blake3::hash(&canonical(b"koru:workspace-invitation:v1\0", self)?).as_bytes(),
        ))
    }
    /// The exact offered effect a claimant must explicitly accept.
    pub fn effect(&self) -> Result<Digest, GovernanceError> {
        effect_digest(self.role, self.disclosure)
    }
}

/// Store-role view of the governance model's invitation capability rule:
/// who may issue or cancel (Owner and Admin). The signer of a redeeming Grant
/// is bounded by [`can_offer_role`] for the role the invitation offers.
/// Never compare a role inline for these.
pub fn can_manage_invitations(role: Role) -> bool {
    koru_collab_governance::can_manage_invitations(to_role(role))
}

/// Store-role view of the model's rule for which role a member may give:
/// what an invitation may offer and what a Grant may grant. The reducer
/// applies it at the Issue's basis, at redemption and to the Grant itself.
pub fn can_offer_role(issuer: Role, offered: Role) -> bool {
    koru_collab_governance::can_offer_role(to_role(issuer), to_role(offered))
}

/// Store-role view of the model's rule for whom a member may change or
/// remove: the Owner manages Admins, Editors and Viewers; an Admin manages
/// Editors and Viewers; nobody manages the Owner.
pub fn can_manage_member(issuer: Role, target: Role) -> bool {
    koru_collab_governance::can_manage_member(to_role(issuer), to_role(target))
}

/// Store-role view of the model's rule for a shared workspace's name, icon
/// and color (`SetAppearance`): the Owner alone.
pub fn can_set_appearance(role: Role) -> bool {
    koru_collab_governance::can_set_appearance(to_role(role))
}

/// Store-role view of the model's Leave rule: everyone but the Owner.
pub fn can_leave(role: Role) -> bool {
    koru_collab_governance::can_leave(to_role(role))
}

/// Who may write shared content: Editor, Admin and Owner. Every content
/// write permission decision goes through this.
pub fn can_write_content(role: Role) -> bool {
    koru_collab_governance::can_write_content(to_role(role))
}

/// `Request.effect` for a Workspace target: requested role plus explicit
/// history/Trash disclosure, in a fixed domain.
pub fn effect_digest(role: Role, disclosure: Disclosure) -> Result<Digest, GovernanceError> {
    #[derive(Serialize)]
    struct Effect {
        role: Role,
        disclosure: Disclosure,
    }
    Ok(Digest(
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
    pub fn validate(&self) -> Result<(), GovernanceError> {
        if validate_name(self.name.clone(), "member name")? != self.name {
            return Err(GovernanceError::Invalid);
        }
        if self.color.as_ref().is_some_and(|value| value.len() > 4096)
            || self.icon.as_ref().is_some_and(|value| value.len() > 4096)
        {
            return Err(GovernanceError::TooLarge);
        }
        if self
            .icon
            .as_deref()
            .is_some_and(|icon| icon.starts_with("blob:"))
        {
            return Err(GovernanceError::Invalid);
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
    pub fn signing_bytes(body: &FactBody) -> Result<Vec<u8>, GovernanceError> {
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
    pub fn id(&self) -> Result<FactId, GovernanceError> {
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

/// The signed initial attachment cut's mode. One mode exists.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum CutMode {
    #[serde(rename = "current_state_with_trash_v1")]
    CurrentStateWithTrashV1,
}

/// What a sealed genesis commits to about its initial attachments: the cut's
/// mode, the digest of the cut and its counts. Store computes and checks the
/// cut; the genesis signs only this.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Commitment {
    pub mode: CutMode,
    pub digest: FactId,
    pub resources: u64,
    pub hashes: u64,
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
    pub initial_attachments: Option<Commitment>,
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
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignedGenesis {
    pub body: GenesisBody,
    pub signature: Vec<u8>,
}

impl SignedGenesis {
    pub fn signing_bytes(body: &GenesisBody) -> Result<Vec<u8>, GovernanceError> {
        body.appearance.validate()?;
        if let Some(rules) = body.invitations {
            if rules != InvitationRules::V1 || body.initial_attachments.is_none() {
                return Err(GovernanceError::Invalid);
            }
            decode_semantic_version(&body.manifest_version)?;
            canonical(b"koru:workspace-governance:genesis:v3\0", body)
        } else if body.initial_attachments.is_some() {
            decode_semantic_version(&body.manifest_version)?;
            canonical(b"koru:workspace-governance:genesis:v2\0", body)
        } else {
            canonical(b"koru:workspace-governance:genesis:v1\0", body)
        }
    }
    pub fn id(&self) -> Result<FactId, GovernanceError> {
        Ok(FactId(
            *blake3::hash(&Self::signing_bytes(&self.body)?).as_bytes(),
        ))
    }
}

/// What the membership model decided about one fact.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Outcome {
    Applied,
    PendingDependencies(BTreeSet<FactId>),
    MalformedCausalCycle,
    RejectedAtBasis(koru_collab_governance::Refusal),
    RejectedAtProjection(koru_collab_governance::Refusal),
}

/// The canonical signed encoding of every governance value: a fixed domain
/// separator, then the value's JSON. These are closed structs/enums plus
/// sorted sets, never JSON object maps, so the bytes are a function of the
/// value.
pub fn canonical(domain: &[u8], value: &impl Serialize) -> Result<Vec<u8>, GovernanceError> {
    let mut bytes = domain.to_vec();
    // These are closed structs/enums plus sorted sets, never JSON object maps.
    bytes.extend(serde_json::to_vec(value).map_err(|_| GovernanceError::Invalid)?);
    Ok(bytes)
}

/// One canonical semantic version vector, as a sealed genesis signs its
/// `manifest_version`: `[peer, counter]` pairs, zero counters omitted, peers
/// strictly ascending. Store's `SemanticVersion` is this encoding plus its
/// Loro conversions; the rule has one implementation, here.
pub fn check_semantic_version(entries: &[(u64, i32)]) -> Result<(), GovernanceError> {
    if entries.iter().any(|(_, counter)| *counter <= 0)
        || entries.windows(2).any(|pair| pair[0].0 >= pair[1].0)
    {
        return Err(GovernanceError::Invalid);
    }
    Ok(())
}

/// [`check_semantic_version`]'s entries as their canonical bytes.
pub fn encode_semantic_version(entries: &[(u64, i32)]) -> Result<Vec<u8>, GovernanceError> {
    check_semantic_version(entries)?;
    serde_json::to_vec(entries).map_err(|_| GovernanceError::Invalid)
}

/// The entries of canonical semantic version bytes. Any other spelling of the
/// same entries refuses: the signed bytes are the only encoding.
pub fn decode_semantic_version(bytes: &[u8]) -> Result<Vec<(u64, i32)>, GovernanceError> {
    let entries: Vec<(u64, i32)> =
        serde_json::from_slice(bytes).map_err(|_| GovernanceError::Invalid)?;
    if encode_semantic_version(&entries)? != bytes {
        return Err(GovernanceError::Invalid);
    }
    Ok(entries)
}

/// The reducer's role for a fact role. Lossless both ways.
pub(crate) fn to_role(role: Role) -> koru_collab_governance::Role {
    match role {
        Role::Owner => koru_collab_governance::Role::Owner,
        Role::Admin => koru_collab_governance::Role::Admin,
        Role::Editor => koru_collab_governance::Role::Editor,
        Role::Viewer => koru_collab_governance::Role::Viewer,
    }
}

pub(crate) fn from_role(role: koru_collab_governance::Role) -> Role {
    match role {
        koru_collab_governance::Role::Owner => Role::Owner,
        koru_collab_governance::Role::Admin => Role::Admin,
        koru_collab_governance::Role::Editor => Role::Editor,
        koru_collab_governance::Role::Viewer => Role::Viewer,
    }
}

/// The reference map a format 3 unit carries: each pin's binding reference,
/// under its evidence id.
pub(crate) type References = std::collections::BTreeMap<BindingEvidenceId, BindingReference>;

#[cfg(test)]
mod tests;
