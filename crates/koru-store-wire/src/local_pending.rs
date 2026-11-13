// SPDX-License-Identifier: MPL-2.0

//! Local branch registration and standing observation. No pending bytes cross
//! this management request; retained payloads carry LocalPublicationV1.
use crate::{Failure, SharedStanding};
pub use koru_store_core::local_pending::{
    LocalPendingAuthV1, LocalPendingBranchId, LocalPendingBranchState, LocalPendingHoldReason,
    LocalPendingRegistration, LocalPendingResourceKind, LocalPendingStatus,
    LocalPublicationBasisV1, LocalPublicationV1,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LocalPendingProbeRequest {
    pub branches: Vec<LocalPendingRegistration>,
}

/// Denial is returned as data only after the affected branches are durably
/// Held; persistence/identity failures instead fail the whole request.
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema)]
pub struct LocalPendingProbeReply {
    pub sharing: Option<SharedStanding>,
    pub branches: Vec<LocalPendingBranchState>,
    pub refusal: Option<Failure>,
}
