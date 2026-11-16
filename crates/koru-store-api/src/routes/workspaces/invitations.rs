// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::ids::AdmissionInvitationId;
use koru_store_wire::{
    CommitInvitation, PrepareInvitation, PreparedInvitation, WorkspaceInvitation,
};
use std::{future::Future, pin::Pin};

pub type InvitationFuture<'a, T> =
    Pin<Box<dyn Future<Output = koru_store_core::Result<T>> + Send + 'a>>;
pub trait InvitationService: Send + Sync {
    /// Explicit daemon-owned registration task, after providers and dispatcher.
    fn start_listener(&self) -> Option<tokio::task::JoinHandle<()>> {
        None
    }
    fn stop_listener(&self) {}
    fn prepare(
        &self,
        workspace: WorkspaceId,
        request: PrepareInvitation,
    ) -> InvitationFuture<'_, PreparedInvitation>;
    fn commit(
        &self,
        workspace: WorkspaceId,
        request: CommitInvitation,
    ) -> InvitationFuture<'_, WorkspaceInvitation>;
    fn read(
        &self,
        workspace: WorkspaceId,
        instance: AdmissionInvitationId,
    ) -> InvitationFuture<'_, WorkspaceInvitation>;
    /// How this device's work in `workspace` stands with the other members:
    /// the host owns the live sessions between members, so it is the one
    /// that knows. Only the workspace's current local member is answered; a
    /// host without live sessions refuses.
    fn delivery(
        &self,
        workspace: WorkspaceId,
    ) -> InvitationFuture<'_, koru_store_wire::WorkspaceDelivery> {
        let _ = workspace;
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }
}

pub async fn prepare(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(workspace): Path<WorkspaceId>,
    Json(request): Json<PrepareInvitation>,
) -> ApiResult<Json<PreparedInvitation>> {
    // The sharing scope, which no ordinary token holds: an invitation lets
    // another person in, and a cancellation is the same authority.
    caller.require(Scope::ManageSharing)?;
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .invitation_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    Ok(Json(service.prepare(workspace, request).await?))
}
pub async fn commit(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(workspace): Path<WorkspaceId>,
    Json(request): Json<CommitInvitation>,
) -> ApiResult<Json<WorkspaceInvitation>> {
    caller.require(Scope::ManageSharing)?;
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .invitation_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    Ok(Json(service.commit(workspace, request).await?))
}
pub async fn read(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path((workspace, instance)): Path<(WorkspaceId, AdmissionInvitationId)>,
) -> ApiResult<Json<WorkspaceInvitation>> {
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .invitation_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    Ok(Json(service.read(workspace, instance).await?))
}

#[cfg(test)]
mod tests;
