// SPDX-License-Identifier: MPL-2.0

//! Local first-share management. Retain the complete attempt after any
//! uncertain response; the immutable activation receipt is its retry ledger.
use crate::MemberRole;
use koru_store_core::{DocumentId, ProfileId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShareWorkspace {
    /// Compare-only context, never authority. A workspace moved while this
    /// attempt was pending must not silently share as a different person.
    pub expected_profile: ProfileId,
    #[schemars(with = "String")]
    pub request_id: uuid::Uuid,
    pub governance: DocumentId,
}
impl ShareWorkspace {
    pub fn fresh(expected_profile: ProfileId) -> Self {
        Self {
            expected_profile,
            request_id: uuid::Uuid::new_v4(),
            governance: DocumentId::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SharingEligibility {
    Ready,
    Shared,
    NeedsName,
    PendingAuthority,
    CreationSealMissing,
    NotLocalOrigin,
    UnsupportedContent,
    NotMember,
    AdmissionRecoveryRequired,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceMember {
    pub profile: ProfileId,
    pub role: MemberRole,
    pub display_name: Option<String>,
    pub color: Option<String>,
}
impl std::fmt::Debug for WorkspaceMember {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceMember")
            .field("profile", &self.profile)
            .field("role", &self.role)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceSharing {
    pub eligibility: SharingEligibility,
    pub shared: bool,
    pub local_profile: Option<ProfileId>,
    pub local_role: Option<MemberRole>,
    pub may_manage: bool,
    /// False after activation until the recoverable name and admission-fence
    /// steps finish. Retry the same attempt; the genesis is already durable.
    pub complete: bool,
    /// The current Owner's exact durable attempt, for an authorized management
    /// client to resume explicitly. Reading this never changes the Store.
    pub pending_attempt: Option<ShareWorkspace>,
    pub members: Vec<WorkspaceMember>,
}
