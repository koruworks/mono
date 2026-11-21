// SPDX-License-Identifier: MPL-2.0

//! Root-local publication status, never replicated content or authorship proof.
//! Immutable revision artifacts own bytes. Stored status records past observations;
//! publication and probe eligibility use current write access.

use crate::collaboration::{Actor, Expected, FactId};
pub use crate::ids::LocalPendingBranchId;
use crate::{DocumentId, WorkspaceId};
use serde::{Deserialize, Serialize};

pub const CAPABILITY: &str = "local_publication_fence:1";
pub const AUTH_VERSION: u32 = 1;
pub const MAX_PROBE_BRANCHES: usize = 128;

/// A trusted provider has positive evidence of current authority rejection.
/// Missing/unpublished identity and reconnect gaps must never use this token.
pub const AUTHORITATIVE_DENIAL: &str = "local_publication_authority_denied";

pub fn authoritative_denial(detail: impl Into<String>) -> crate::Error {
    crate::Error::new(crate::Code::Forbidden, detail)
        .with_standing(Some(AUTHORITATIVE_DENIAL.to_owned()))
}

pub fn states_authoritative_denial(error: &crate::Error) -> bool {
    crate::shared_local::states_no_standing(error)
        || (error.code() == crate::Code::Forbidden
            && error.standing() == Some(AUTHORITATIVE_DENIAL))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct LocalPublicationBasisV1 {
    pub workspace: WorkspaceId,
    pub genesis: FactId,
    pub actor: Actor,
    pub membership: Expected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LocalPendingResourceKind {
    Content,
    Manifest,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct LocalPublicationV1 {
    pub branch_id: LocalPendingBranchId,
    pub basis: LocalPublicationBasisV1,
}

/// Versioned standard Loro JoinRequest.auth application payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct LocalPendingAuthV1 {
    pub version: u32,
    pub publication: LocalPublicationV1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LocalPendingHoldReason {
    Unprovenanced,
    ObservedDenied,
    BasisChanged,
    ScopeDenied,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "status", content = "reason", rename_all = "snake_case")]
pub enum LocalPendingStatus {
    Pending,
    Held(LocalPendingHoldReason),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct LocalPendingRegistration {
    pub branch_id: LocalPendingBranchId,
    pub document: DocumentId,
    pub kind: LocalPendingResourceKind,
    /// Absent only for retained unprovenanced work, which is always Held.
    pub basis: Option<LocalPublicationBasisV1>,
    pub observed_held: bool,
}

/// Stored immutable capture identity and historical status; contains no branch bytes.
/// A stored Held observation does not override current publication permission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalPendingBranch {
    pub branch_id: LocalPendingBranchId,
    pub workspace: WorkspaceId,
    pub document: DocumentId,
    pub kind: LocalPendingResourceKind,
    /// Resolved by Store from local placement, even for unprovenanced work.
    pub actor: Actor,
    pub basis: Option<LocalPublicationBasisV1>,
    pub status: LocalPendingStatus,
}

impl LocalPendingBranch {
    pub fn same_identity(&self, other: &Self) -> bool {
        self.branch_id == other.branch_id
            && self.workspace == other.workspace
            && self.document == other.document
            && self.kind == other.kind
            && self.actor == other.actor
            && self.basis == other.basis
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct LocalPendingBranchState {
    pub branch_id: LocalPendingBranchId,
    pub status: LocalPendingStatus,
}
