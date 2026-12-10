// SPDX-License-Identifier: MPL-2.0

//! Local invitation mutations carry digests only. Bearer secrets never cross
//! this HTTP contract or enter retained governance.
use crate::MemberRole;
use koru_store_core::{ProfileId, collaboration::FactBody, ids::AdmissionInvitationId};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, JsonSchema)]
pub enum InvitationMode {
    OneOff,
    Open,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", deny_unknown_fields)]
pub enum PrepareInvitation {
    Issue {
        expected_profile: ProfileId,
        instance: AdmissionInvitationId,
        mode: InvitationMode,
        role: MemberRole,
        history: bool,
        trash: bool,
        expires_at_ms: i64,
        secret_digest: [u8; 32],
    },
    Cancel {
        expected_profile: ProfileId,
        instance: AdmissionInvitationId,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommitInvitation {
    pub expected_profile: ProfileId,
    /// Exact body returned by prepare, retained through uncertain replies.
    pub body: FactBody,
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PreparedInvitation {
    pub attempt: CommitInvitation,
    /// No code can be delivered until the designated endpoint is available.
    /// This never changes which roles may issue invitations.
    pub redeemer_available: bool,
    pub redeemer: Option<InvitationRedeemer>,
}

#[derive(Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InvitationRedeemer {
    pub endpoint: [u8; 32],
    pub relay_url: Option<String>,
    #[schemars(with = "Vec<String>")]
    pub direct_addresses: Vec<std::net::SocketAddr>,
}
impl std::fmt::Debug for InvitationRedeemer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InvitationRedeemer(<redacted routes>)")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceInvitation {
    pub instance: AdmissionInvitationId,
    pub cancelled: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub consumed: bool,
    pub conflicted: bool,
    /// Exact retained definitions, visible only to a current workspace member.
    pub definitions: Vec<FactBody>,
}
