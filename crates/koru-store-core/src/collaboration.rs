// SPDX-License-Identifier: MPL-2.0

//! Internal shared-authority cut. No public activation or shared content ingress
//! is enabled. ActivationBasis is supplied by trusted host authority, never
//! inferred from root placement, a caller's Profile ID or an empty database.

use crate::{Code, DocumentId, Error, ProfileId, Result, WorkspaceId};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

mod history;
mod ledger;
mod members;
mod pins;
mod projection;
mod unit;
pub use history::{
    FACT_WATERMARK, HistoryFull, MAX_DEPENDENCIES, MAX_FACTS, MAX_MEMBER_PROFILES, MAX_UNIT_BYTES,
    MEMBER_PROFILE_WATERMARK, NAMES_PER_MEMBER, OWNER_RESERVE, RESERVE_LIMIT, bounded_dependencies,
    names_fit, names_full, reserve_allows,
};
pub(crate) use ledger::{Decision, Kind as DecisionKind};
pub use ledger::{GovernanceLedger, Held, Missing};
pub use members::{APPEARANCE_LIMIT, AppearanceChange, MemberChange, MemberPlan, MemberRefusal};
pub use pins::{PinError, PinKind, check_actor_reference, check_pin_reference};
pub use projection::{GovernanceProjection, InvitationState, IssuedInvitation, MemberView};
#[cfg(test)]
pub use unit::{ForeignCandidate, ForeignRefusal};
pub use unit::{Governance, RejoinRecordRefusal};

// The signed-fact representation, its canonical bytes and the role rules are
// the neutral auth core's; these are the same nominal types at their
// existing Store paths. Storage, activation and resources stay below.
pub use koru_auth_core::BindingEvidenceId;
pub use koru_auth_core::governance::{
    Action, ActivationBasis, Actor, Appearance, Designation, Disclosure, Expected, FactBody,
    FactId, GOVERNANCE_FORMAT, Generation, GenesisBody, GovernanceError,
    INVITATION_GOVERNANCE_FORMAT, InvitationPolicy, InvitationRules, MemberProfile, Outcome, Role,
    SEALED_GOVERNANCE_FORMAT, SignedFact, SignedGenesis, can_leave, can_manage_invitations,
    can_manage_member, can_offer_role, can_set_appearance, can_write_content, effect_digest,
};

pub const SHARED_MANIFEST_FORMAT: i64 = 3;

/// To a Store caller a governance refusal keeps the code and detail it had
/// while these values lived here: a malformed value or an unsupported shape
/// is `InvalidRequest`, a name keeps `validate_name`'s words, an oversized
/// token is `PayloadTooLarge`, and every evaluation or pin refusal is
/// `Forbidden`.
impl From<GovernanceError> for Error {
    fn from(error: GovernanceError) -> Self {
        match error {
            GovernanceError::Invalid => Error::bare(Code::InvalidRequest),
            GovernanceError::Name(name) => Error::new(Code::InvalidRequest, name.to_string()),
            GovernanceError::TooLarge => Error::bare(Code::PayloadTooLarge),
            GovernanceError::Refused => refusal(),
            GovernanceError::Pin(pin) => pin.into(),
            GovernanceError::MissingDependency => Error::new(Code::Forbidden, error.to_string()),
        }
    }
}

/// To a Store caller the governance snapshot codec's refusals keep the codes
/// and details they had while the codec lived here: a unit breaking its
/// format is a bare `Forbidden`, one past its size bounds `PayloadTooLarge`
/// with the bound's words, and the signed-value and staging refusals map as
/// those always have.
impl From<koru_governance_codec::CodecError> for Error {
    fn from(error: koru_governance_codec::CodecError) -> Self {
        match error {
            koru_governance_codec::CodecError::Refused => refusal(),
            koru_governance_codec::CodecError::TooLarge => history::too_large(),
            koru_governance_codec::CodecError::Governance(error) => error.into(),
            koru_governance_codec::CodecError::Unit(failure) => failure.into(),
        }
    }
}

/// The manifest version a genesis signs, as a Loro version vector: the
/// canonical semantic encoding for a sealed genesis (formats 2 and 3), Loro's
/// own encoding for the legacy format 1 body.
pub fn manifest_head(body: &GenesisBody) -> Result<loro::VersionVector> {
    if body.initial_attachments.is_some() {
        crate::shared_blobs::SemanticVersion::from_bytes(&body.manifest_version)?.version()
    } else {
        loro::VersionVector::decode(&body.manifest_version)
            .map_err(|_| Error::bare(Code::InvalidRequest))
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

/// The neutral canonical signed encoding (a domain, then the value's JSON),
/// for Store's own signed and hashed records.
pub(crate) fn canonical(domain: &[u8], value: &impl Serialize) -> Result<Vec<u8>> {
    Ok(koru_auth_core::governance::canonical(domain, value)?)
}

pub(crate) fn refusal() -> Error {
    Error::bare(Code::Forbidden)
}

#[cfg(test)]
mod tests;
