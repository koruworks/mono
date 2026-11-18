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
    fn request_attachment(
        &self,
        _: koru_store_wire::RequestAttachment,
    ) -> InvitationFuture<'_, koru_store_wire::AttachmentStatusUpdate> {
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }
    fn wait_attachment_status(
        &self,
        _: koru_store_wire::WaitAttachmentStatus,
    ) -> InvitationFuture<'_, koru_store_wire::AttachmentStatusUpdate> {
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }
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
    /// Take this device offline in `workspace`, or bring it back: the host
    /// ends its sessions with the workspace's other members and opens none
    /// while it lasts. In memory only. Answered, like [`Self::delivery`],
    /// only to the current local member, with the delivery as it then
    /// stands; a host without live sessions refuses.
    fn set_working_offline(
        &self,
        workspace: WorkspaceId,
        offline: bool,
    ) -> InvitationFuture<'_, koru_store_wire::WorkspaceDelivery> {
        let _ = (workspace, offline);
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

pub async fn request_attachment(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Json(request): Json<koru_store_wire::RequestAttachment>,
) -> ApiResult<Json<koru_store_wire::AttachmentStatusUpdate>> {
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .invitation_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    Ok(Json(service.request_attachment(request).await?))
}

pub async fn wait_attachment_status(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Json(request): Json<koru_store_wire::WaitAttachmentStatus>,
) -> ApiResult<Json<koru_store_wire::AttachmentStatusUpdate>> {
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .invitation_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    Ok(Json(service.wait_attachment_status(request).await?))
}
