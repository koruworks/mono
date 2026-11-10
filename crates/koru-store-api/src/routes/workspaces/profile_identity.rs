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
    let display_name =
        lock(&state)?.set_profile_collaboration_display_name(profile, &body.display_name)?;
    state.notify_replication();
    state.notify_catalog_change();
    Ok(Json(CollaborationDisplayName {
        display_name: Some(display_name),
    }))
}

#[cfg(test)]
mod tests;
