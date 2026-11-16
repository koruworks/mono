// SPDX-License-Identifier: MPL-2.0

//! First-share orchestration belongs to the host's bounded worker port.
use super::*;
use koru_store_wire::{ChangeMember, MemberChanged, ShareWorkspace, WorkspaceSharing};
use std::{future::Future, pin::Pin};

pub type SharingFuture<'a> =
    Pin<Box<dyn Future<Output = koru_store_core::Result<WorkspaceSharing>> + Send + 'a>>;
pub type MemberFuture<'a> =
    Pin<Box<dyn Future<Output = koru_store_core::Result<MemberChanged>> + Send + 'a>>;
pub trait SharingService: Send + Sync {
    fn status(&self, workspace: WorkspaceId) -> SharingFuture<'_>;
    fn share(&self, workspace: WorkspaceId, attempt: ShareWorkspace) -> SharingFuture<'_>;
    /// A role change, a removal or the local member's Leave: planned against
    /// governance as it stands, signed by this device and applied as one
    /// fact, or refused with the rule. A service that cannot manage members
    /// refuses.
    fn change_member(&self, workspace: WorkspaceId, change: ChangeMember) -> MemberFuture<'_> {
        let _ = (workspace, change);
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }
}

pub async fn status(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(workspace): Path<WorkspaceId>,
) -> ApiResult<Json<WorkspaceSharing>> {
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .sharing_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    Ok(Json(service.status(workspace).await?))
}

/// How this device's work in a shared workspace stands with the other
/// members now. A read, on `read_documents` like the status beside it; the
/// live sessions it reports on belong to the invitation host.
pub async fn delivery(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(workspace): Path<WorkspaceId>,
) -> ApiResult<Json<koru_store_wire::WorkspaceDelivery>> {
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .invitation_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    Ok(Json(service.delivery(workspace).await?))
}

/// Take this device offline in one shared workspace, or bring it back,
/// without stopping the app or the Store (the hand test's switch: two copies
/// on one machine cannot unplug a cable). On `manage_workspaces`, as pausing
/// a workspace's file transfers is; answers the delivery as it then stands.
pub async fn set_working_offline(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(workspace): Path<WorkspaceId>,
    Json(body): Json<koru_store_wire::SetWorkingOffline>,
) -> ApiResult<Json<koru_store_wire::WorkspaceDelivery>> {
    caller.require(Scope::ManageWorkspaces)?;
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .invitation_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    Ok(Json(
        service.set_working_offline(workspace, body.offline).await?,
    ))
}

pub async fn share(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(workspace): Path<WorkspaceId>,
    Json(attempt): Json<ShareWorkspace>,
) -> ApiResult<Json<WorkspaceSharing>> {
    // Sharing takes its own scope, which no ordinary token holds: it lets
    // another person reach this workspace.
    caller.require(Scope::ManageSharing)?;
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .sharing_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    Ok(Json(service.share(workspace, attempt).await?))
}

pub async fn change_member(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(workspace): Path<WorkspaceId>,
    Json(change): Json<ChangeMember>,
) -> ApiResult<Json<MemberChanged>> {
    // The sharing scope, which no ordinary token holds: taking a person's
    // access away, or giving up one's own, is not what renaming a workspace
    // licenses.
    caller.require(Scope::ManageSharing)?;
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .sharing_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    Ok(Json(service.change_member(workspace, change).await?))
}

#[cfg(test)]
mod tests;
