// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_wire::{CollaborationDisplayName, ConfirmCollaborationDisplayName};

pub async fn get_name(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(profile): Path<ProfileId>,
) -> ApiResult<Json<CollaborationDisplayName>> {
    caller.require(Scope::ManageWorkspaces)?;
    let display_name = lock(&state)?.profile_collaboration_display_name(profile)?;
    Ok(Json(CollaborationDisplayName { display_name }))
}

pub async fn confirm_name(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(profile): Path<ProfileId>,
    Json(body): Json<ConfirmCollaborationDisplayName>,
) -> ApiResult<Json<CollaborationDisplayName>> {
    caller.require(Scope::ManageWorkspaces)?;
    let shared = member_workspaces(&state, &caller, profile)?;
    let display_name =
        lock(&state)?.set_profile_collaboration_display_name(profile, &body.display_name)?;
    state.notify_replication();
    state.notify_catalog_change();
    refresh_members(&state, profile, shared).await?;
    Ok(Json(CollaborationDisplayName {
        display_name: Some(display_name),
    }))
}

#[cfg(test)]
mod tests;

/// Capture the intended Profile's shared copies before an appearance mutation.
/// Spending signed member facts requires the same scope as other sharing edits.
pub(super) fn member_workspaces(
    state: &Arc<AppState>,
    caller: &Caller,
    profile: ProfileId,
) -> ApiResult<Vec<WorkspaceId>> {
    let store = lock(state)?;
    let mut shared = Vec::new();
    for row in store
        .workspaces()?
        .into_iter()
        .filter(|row| row.owner == profile)
    {
        if store.has_shared_authority(row.id)? {
            shared.push(row.id);
        }
    }
    if !shared.is_empty() {
        caller.require(Scope::ManageSharing)?;
    }
    Ok(shared)
}

pub(super) async fn refresh_members(
    state: &Arc<AppState>,
    profile: ProfileId,
    workspaces: Vec<WorkspaceId>,
) -> ApiResult<()> {
    if workspaces.is_empty() {
        return Ok(());
    }
    let service = state
        .sharing_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    let mut failure = None;
    for workspace in workspaces {
        if let Err(error) = service.refresh_member_profile(workspace, profile).await {
            tracing::warn!(%workspace, %profile, code = error.code().as_str(), "member appearance refresh failed");
            failure.get_or_insert(error);
        }
    }
    match failure {
        Some(error) => Err(error.into()),
        None => Ok(()),
    }
}
