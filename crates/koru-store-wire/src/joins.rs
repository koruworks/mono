// SPDX-License-Identifier: MPL-2.0

//! Local Join intent and observation. Profile/name/consent inputs are comparison
//! pins, never caller-supplied authority. No result/route or code is returned.
use crate::{InvitationMode, MemberRole};
use koru_store_core::{
    ProfileId, WorkspaceId,
    admission::Digest,
    admission::code::InvitationCodeText,
    collaboration::{FactId, MemberProfile},
    ids::{AdmissionInvitationId, WorkspaceAdoptionId},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewWorkspaceJoin {
    pub expected_profile: ProfileId,
    pub code: InvitationCodeText,
}

/// Exact semantic preview consent retained through uncertain Accept replies.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceJoinConsent {
    pub workspace: WorkspaceId,
    pub genesis: FactId,
    pub instance: AdmissionInvitationId,
    pub policy: FactId,
    pub policy_digest: Digest,
    pub inviter: ProfileId,
    pub role: MemberRole,
    pub mode: InvitationMode,
    pub history: bool,
    pub trash: bool,
    pub expires_at_ms: i64,
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkspaceJoinPreview {
    Ready {
        consent: WorkspaceJoinConsent,
        workspace_name: String,
        inviter_name: Option<String>,
        inviter_color: Option<String>,
        /// This device's already confirmed public identity, local-only until
        /// Accept. Initialize it through the existing public identity API.
        member: Option<MemberProfile>,
        blocker: Option<WorkspaceJoinProblem>,
    },
    Refused {
        reason: WorkspaceJoinProblem,
    },
}
impl std::fmt::Debug for WorkspaceJoinPreview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WorkspaceJoinPreview(<redacted display>)")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum AcceptWorkspaceJoin {
    Start {
        expected_profile: ProfileId,
        code: InvitationCodeText,
        consent: WorkspaceJoinConsent,
        confirmed_member: MemberProfile,
    },
    /// Load the exact existing Request/consent/name intent after restart; the
    /// new connection challenge is fresh and no secret is read from storage.
    Resume {
        expected_profile: ProfileId,
        code: InvitationCodeText,
    },
    /// Finish an already verified, name-acknowledged owned local installation.
    /// The service rechecks eligibility; this carries no bearer credential.
    ResumeLocal { expected_profile: ProfileId },
}
impl AcceptWorkspaceJoin {
    pub fn expected_profile(&self) -> ProfileId {
        match self {
            Self::Start {
                expected_profile, ..
            }
            | Self::ResumeLocal { expected_profile }
            | Self::Resume {
                expected_profile, ..
            } => *expected_profile,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceJoinProblem {
    InvalidCode,
    Expired,
    Cancelled,
    Consumed,
    UnsupportedPolicy,
    UnsupportedBuild,
    NameRequired,
    LocalUnavailable,
    RedeemerUnavailable,
    MembershipChanged,
    ResourceUnavailable,
    StorageConflict,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum WorkspaceJoinStep {
    Admission,
    Bootstrap,
    Verifying,
    Publishing,
    MemberName,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceJoinProgress {
    pub complete_resources: u64,
    pub total_resources: Option<u64>,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum WorkspaceJoinState {
    Pending {
        step: WorkspaceJoinStep,
        progress: WorkspaceJoinProgress,
    },
    NeedsCode {
        step: WorkspaceJoinStep,
        progress: WorkspaceJoinProgress,
    },
    RetryLocal {
        step: WorkspaceJoinStep,
        reason: WorkspaceJoinProblem,
        progress: WorkspaceJoinProgress,
    },
    NeedsSupersession {
        reason: WorkspaceJoinProblem,
        /// Authorized retained work for this same Profile/target. The caller's
        /// outer operation identity stays unchanged; supersede this ID only
        /// after the user explicitly confirms the separate local action.
        retained_operation: WorkspaceAdoptionId,
    },
    Refused {
        reason: WorkspaceJoinProblem,
    },
    Cancelled,
    Superseded,
    /// Never returned before atomic catalog publication and member-name ack.
    Complete {
        workspace: WorkspaceId,
    },
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceJoinStatus {
    pub operation: WorkspaceAdoptionId,
    pub expected_profile: ProfileId,
    /// Retained intent identifiers for code-first recovery after restart.
    /// They do not claim that a Workspace has been adopted or published.
    pub target_workspace: WorkspaceId,
    pub invitation_instance: AdmissionInvitationId,
    /// Read-only durable job eligibility, never an authorization capability.
    #[serde(default)]
    pub may_resume_locally: bool,
    /// Display-only name from the exact owned staged governance cut. Not the
    /// original preview label, a published Workspace, or continuing authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_workspace_name: Option<String>,
    pub state: WorkspaceJoinState,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SupersedeWorkspaceJoin {
    pub expected_profile: ProfileId,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceJoinQuery {
    pub after: Option<WorkspaceAdoptionId>,
    pub limit: Option<u16>,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceJoinPage {
    pub joins: Vec<WorkspaceJoinStatus>,
    pub next: Option<WorkspaceAdoptionId>,
}
