// SPDX-License-Identifier: MPL-2.0

//! First-share orchestration belongs to the host's bounded worker port.
use super::*;
use koru_store_wire::{ShareWorkspace, WorkspaceSharing};
use std::{future::Future, pin::Pin};

pub type SharingFuture<'a> =
    Pin<Box<dyn Future<Output = koru_store_core::Result<WorkspaceSharing>> + Send + 'a>>;
pub trait SharingService: Send + Sync {
    fn status(&self, workspace: WorkspaceId) -> SharingFuture<'_>;
    fn share(&self, workspace: WorkspaceId, attempt: ShareWorkspace) -> SharingFuture<'_>;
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

pub async fn share(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(workspace): Path<WorkspaceId>,
    Json(attempt): Json<ShareWorkspace>,
) -> ApiResult<Json<WorkspaceSharing>> {
    caller.require(Scope::ManageWorkspaces)?;
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .sharing_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    Ok(Json(service.share(workspace, attempt).await?))
}

#[cfg(test)]
mod tests;
