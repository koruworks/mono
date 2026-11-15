// SPDX-License-Identifier: MPL-2.0

//! Host-owned Join consumer. Preview never mutates admission; status is a read.
use super::*;
use koru_store_core::ids::WorkspaceAdoptionId;
use koru_store_wire::{
    AcceptWorkspaceJoin, PreviewWorkspaceJoin, SupersedeWorkspaceJoin, WorkspaceJoinPage,
    WorkspaceJoinPreview, WorkspaceJoinQuery, WorkspaceJoinStatus,
};
use std::{future::Future, pin::Pin};

pub type JoinFuture<'a, T> = Pin<Box<dyn Future<Output = koru_store_core::Result<T>> + Send + 'a>>;
pub trait JoinService: Send + Sync {
    fn preview(
        &self,
        profile: ProfileId,
        request: PreviewWorkspaceJoin,
    ) -> JoinFuture<'_, WorkspaceJoinPreview>;
    fn accept(
        &self,
        profile: ProfileId,
        operation: WorkspaceAdoptionId,
        request: AcceptWorkspaceJoin,
    ) -> JoinFuture<'_, WorkspaceJoinStatus>;
    /// Authorize current actual actor before disclosing retained local intent.
    /// This must never initiate/recover a mutation as a side effect of GET.
    fn status(
        &self,
        profile: ProfileId,
        operation: WorkspaceAdoptionId,
    ) -> JoinFuture<'_, WorkspaceJoinStatus>;
    fn list(
        &self,
        profile: ProfileId,
        query: WorkspaceJoinQuery,
    ) -> JoinFuture<'_, WorkspaceJoinPage>;
    /// Explicit local retention/supersession, never remote leave or a silent
    /// new Request. Uncertain admission and any published root must refuse.
    fn supersede(
        &self,
        profile: ProfileId,
        operation: WorkspaceAdoptionId,
        request: SupersedeWorkspaceJoin,
    ) -> JoinFuture<'_, WorkspaceJoinStatus>;
}
pub async fn preview(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(profile): Path<ProfileId>,
    Json(request): Json<PreviewWorkspaceJoin>,
) -> ApiResult<Json<WorkspaceJoinPreview>> {
    // The sharing scope, which no ordinary token holds: a preview redeems an
    // invitation's secret against another person's device.
    caller.require(Scope::ManageSharing)?;
    caller.require(Scope::ReadDocuments)?;
    if request.expected_profile != profile {
        return Err(Error::bare(Code::Forbidden).into());
    }
    let Some(service) = state.join_service() else {
        return Ok(Json(WorkspaceJoinPreview::Refused {
            reason: koru_store_wire::WorkspaceJoinProblem::LocalUnavailable,
        }));
    };
    Ok(Json(service.preview(profile, request).await?))
}
pub async fn accept(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path((profile, operation)): Path<(ProfileId, WorkspaceAdoptionId)>,
    Json(request): Json<AcceptWorkspaceJoin>,
) -> ApiResult<Json<WorkspaceJoinStatus>> {
    // Accepting signs a claim with this person's identity and brings another
    // person's documents onto this device: the sharing scope. It also adds a
    // workspace to this device's catalog, which is what `manage_workspaces`
    // is about, so it keeps that too.
    caller.require(Scope::ManageSharing)?;
    caller.require(Scope::ManageWorkspaces)?;
    caller.require(Scope::ReadDocuments)?;
    if request.expected_profile() != profile {
        return Err(Error::bare(Code::Forbidden).into());
    }
    let service = state
        .join_service()
        .ok_or_else(|| Error::bare(Code::ProjectionUnavailable))?;
    Ok(Json(service.accept(profile, operation, request).await?))
}
pub async fn status(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path((profile, operation)): Path<(ProfileId, WorkspaceAdoptionId)>,
) -> ApiResult<Json<WorkspaceJoinStatus>> {
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .join_service()
        .ok_or_else(|| Error::bare(Code::ProjectionUnavailable))?;
    Ok(Json(service.status(profile, operation).await?))
}
pub async fn list(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(profile): Path<ProfileId>,
    Query(query): Query<WorkspaceJoinQuery>,
) -> ApiResult<Json<WorkspaceJoinPage>> {
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .join_service()
        .ok_or_else(|| Error::bare(Code::ProjectionUnavailable))?;
    Ok(Json(service.list(profile, query).await?))
}
pub async fn supersede(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path((profile, operation)): Path<(ProfileId, WorkspaceAdoptionId)>,
    Json(request): Json<SupersedeWorkspaceJoin>,
) -> ApiResult<Json<WorkspaceJoinStatus>> {
    caller.require(Scope::ManageSharing)?;
    caller.require(Scope::ReadDocuments)?;
    if request.expected_profile != profile {
        return Err(Error::bare(Code::Forbidden).into());
    }
    let service = state
        .join_service()
        .ok_or_else(|| Error::bare(Code::ProjectionUnavailable))?;
    Ok(Json(service.supersede(profile, operation, request).await?))
}

#[cfg(test)]
mod tests;
