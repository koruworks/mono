// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::{SetTransportMode, TransportMode, TransportSubject};
use koru_store_wire::{
    ProfileTransportSettings, SetWorkspaceTransportMode, WorkspaceTransportSettings,
};

/// Which listed workspaces are shared, still to be looked at: each row's
/// index with the look at its storage's metadata.
type SharedLooks = Vec<(usize, koru_store_core::service::PreparedAuthorityLook)>;

/// The Profile's sync choices, every row read as not shared. What every
/// write answers, the Agent's Cloud loop's included: it looks at no
/// workspace's storage.
fn settings(
    store: &crate::state::KoruStore,
    id: ProfileId,
) -> koru_store_core::errors::Result<ProfileTransportSettings> {
    let group = store.transport_mode_group(id)?;
    let workspaces = store.workspaces()?;
    Ok(ProfileTransportSettings {
        mode: group.profile.mode.as_storage().into(),
        explicit_choice: group.profile.explicit_choice,
        revision: group.profile.revision,
        workspaces: group
            .children
            .iter()
            .filter_map(|row| {
                let id = row.subject.workspace()?;
                let workspace = workspaces.iter().find(|workspace| workspace.id == id)?;
                Some(WorkspaceTransportSettings {
                    id: id.to_storage(),
                    name: workspace.name.clone(),
                    mode: row.mode.as_storage().into(),
                    explicit_choice: row.explicit_choice,
                    revision: row.revision,
                    shared: false,
                })
            })
            .collect(),
    })
}

/// [`settings`] for the sync settings page (Q64), with the looks that say
/// which of its workspaces are shared, named in the same Store turn and run
/// outside it ([`mark_shared`]): looking at each workspace's storage never
/// holds the Store. Only the page's own read and its per-workspace write
/// ask for this; nothing on a timer does.
fn settings_for_page(
    store: &crate::state::KoruStore,
    id: ProfileId,
) -> koru_store_core::errors::Result<(ProfileTransportSettings, SharedLooks)> {
    let settings = settings(store, id)?;
    let looks = settings
        .workspaces
        .iter()
        .enumerate()
        .filter_map(|(index, row)| {
            let workspace = WorkspaceId::parse(&row.id)?;
            Some((index, store.prepare_shared_authority_look(workspace).ok()?))
        })
        .collect();
    Ok((settings, looks))
}

/// Run the looks [`settings`] named and mark each shared workspace. A look
/// that fails (storage that cannot be read) marks nothing: the row reads as
/// before.
fn mark_shared(settings: &mut ProfileTransportSettings, looks: SharedLooks) {
    for (index, look) in looks {
        if let Some(row) = settings.workspaces.get_mut(index) {
            row.shared = look().unwrap_or(false);
        }
    }
}

/// [`mark_shared`] off the async runtime, as reading files is.
async fn finish(
    (mut settings, looks): (ProfileTransportSettings, SharedLooks),
) -> ApiResult<ProfileTransportSettings> {
    if looks.is_empty() {
        return Ok(settings);
    }
    tokio::task::spawn_blocking(move || {
        mark_shared(&mut settings, looks);
        settings
    })
    .await
    .map_err(|_| ApiError::new(Code::Internal, "the sync settings read stopped"))
}

pub async fn get_profile_transport_mode(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
) -> ApiResult<Json<ProfileTransportSettings>> {
    caller.require(Scope::ManageWorkspaces)?;
    let id = ProfileId::parse(&id).ok_or_else(invalid_id)?;
    let read = settings_for_page(&*lock(&state)?, id)?;
    Ok(Json(finish(read).await?))
}

pub async fn initialize_profile_transport_mode(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
    Json(body): Json<SetProfileTransportMode>,
) -> ApiResult<Json<ProfileTransportSettings>> {
    caller.require(Scope::ManageWorkspaces)?;
    let id = ProfileId::parse(&id).ok_or_else(invalid_id)?;
    let mode = parse_mode(&body.mode)?;
    let (result, changed) = {
        let mut store = lock(&state)?;
        let changed = store
            .initialize_profile_transport_mode(id, mode)?
            .iter()
            .any(|outcome| outcome.wrote());
        (settings(&store, id)?, changed)
    };
    if changed {
        state.notify_catalog_change();
        state.notify_replication();
    }
    // Asked by the Agent's Cloud loop: no workspace's storage is looked at.
    Ok(Json(result))
}

pub async fn set_workspace_transport_mode(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(id): Path<String>,
    Json(body): Json<SetWorkspaceTransportMode>,
) -> ApiResult<Json<ProfileTransportSettings>> {
    caller.require(Scope::ManageWorkspaces)?;
    let id = WorkspaceId::parse(&id).ok_or_else(invalid_id)?;
    let mode = parse_mode(&body.mode)?;
    let result = {
        let mut store = lock(&state)?;
        let subject = TransportSubject::Workspace(id);
        let owner = store.transport_mode(subject)?.owner;
        let outcome = store.set_transport_mode(SetTransportMode {
            subject,
            mode,
            expected_revision: body.expected_revision,
        })?;
        if matches!(outcome, koru_store_core::TransportModeCommit::Superseded(_)) {
            return Err(ApiError::new(
                Code::InvalidRequest,
                "sync settings changed; read them again",
            ));
        }
        settings_for_page(&store, owner)?
    };
    state.notify_catalog_change();
    state.notify_replication();
    if mode.allows_cloud()
        && let Some(blobs) = state.blob_transfer_status_service()
    {
        blobs.enabled(id);
    }
    Ok(Json(finish(result).await?))
}

fn parse_mode(value: &str) -> ApiResult<TransportMode> {
    TransportMode::parse(value).map_err(|_| {
        ApiError::new(
            Code::InvalidRequest,
            "mode is not one of local_only, p2p, cloud",
        )
    })
}

#[cfg(test)]
mod tests;
