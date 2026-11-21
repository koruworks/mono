// SPDX-License-Identifier: MPL-2.0

//! First-share orchestration belongs to the host's bounded worker port.
use super::*;
use koru_store_core::collaboration::AppearanceChange;
use koru_store_wire::{
    ChangeMember, MemberChanged, ShareWorkspace, SharingAbsentFiles, WorkspaceSharing,
};
use std::{future::Future, pin::Pin};

pub type SharingFuture<'a> =
    Pin<Box<dyn Future<Output = koru_store_core::Result<WorkspaceSharing>> + Send + 'a>>;
pub type MemberFuture<'a> =
    Pin<Box<dyn Future<Output = koru_store_core::Result<MemberChanged>> + Send + 'a>>;
pub type AppearanceFuture<'a> =
    Pin<Box<dyn Future<Output = koru_store_core::Result<()>> + Send + 'a>>;
pub type AbsentFilesFuture<'a> =
    Pin<Box<dyn Future<Output = koru_store_core::Result<SharingAbsentFiles>> + Send + 'a>>;
pub trait SharingService: Send + Sync {
    fn status(&self, workspace: WorkspaceId) -> SharingFuture<'_>;
    fn share(&self, workspace: WorkspaceId, attempt: ShareWorkspace) -> SharingFuture<'_>;
    /// Refresh only this Profile's signed public appearance in its memberships.
    fn refresh_member_profile(
        &self,
        workspace: WorkspaceId,
        profile: ProfileId,
    ) -> AppearanceFuture<'_> {
        let _ = (workspace, profile);
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }
    /// A role change, a removal or the local member's Leave: planned against
    /// governance as it stands, signed by this device and applied as one
    /// fact, or refused with the rule. A service that cannot manage members
    /// refuses.
    fn change_member(&self, workspace: WorkspaceId, change: ChangeMember) -> MemberFuture<'_> {
        let _ = (workspace, change);
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }
    /// The Owner's change of a shared workspace's name, or of its icon and
    /// color: planned against governance as it stands (the part not changed
    /// stays what governance projects), signed by this device as one
    /// `SetAppearance` fact and applied, or nothing when it is already in
    /// effect. Anyone else is refused with the shared appearance refusal,
    /// and so is everything by a service that cannot sign.
    fn set_appearance(
        &self,
        workspace: WorkspaceId,
        change: AppearanceChange,
    ) -> AppearanceFuture<'_> {
        let _ = (workspace, change);
        Box::pin(async { Err(koru_store_core::shared_local::Refused::Appearance.error()) })
    }
    /// The pictures and files a private workspace names whose bytes are not
    /// on this device: what the Share panel offers to fetch before sharing.
    /// Read from the same references sharing seals, so the count is the
    /// seal's. A service that cannot read them refuses, as does a shared
    /// workspace.
    fn absent_files(&self, workspace: WorkspaceId) -> AbsentFilesFuture<'_> {
        let _ = workspace;
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }
}

/// A shared workspace's name, icon and color, asked for through the ordinary
/// rename and appearance routes. They belong to governance once shared, so
/// the change is the Owner's signed `SetAppearance`, made by the sharing
/// service, and the catalog row the route answers with is governance's
/// projection. `None` for a private workspace, which the caller handles as
/// before.
///
/// **The sharing scope, once shared.** Each change is a fact in the
/// membership record, which is bounded; `manage_workspaces`, which every
/// ordinary token holds, must not be able to spend it. A window that shares
/// holds `manage_sharing`; any other caller is refused before anything else.
///
/// `change` reads the current row and answers the change asked for, or
/// `None` when the body also moves a lifecycle flag (pinned, archived): those
/// are not governance's, and stay closed exactly as before.
pub(super) async fn shared_appearance(
    state: &Arc<AppState>,
    caller: &Caller,
    id: WorkspaceId,
    change: impl FnOnce(&Workspace) -> Option<AppearanceChange>,
) -> ApiResult<Option<Workspace>> {
    use koru_store_core::shared_local::Refused;
    let change = {
        let store = lock(state)?;
        if !store.has_shared_authority(id)? {
            return Ok(None);
        }
        caller.require(Scope::ManageSharing)?;
        change(&store.workspace(id)?).ok_or_else(|| Refused::Appearance.error())?
    };
    match &change {
        AppearanceChange::Name(name) => shared_name_is_plain(name)?,
        // An uploaded picture is a blob, and blobs do not cross to the other
        // members yet: only an emoji or a color token is a shared icon.
        AppearanceChange::Look { icon, .. } => {
            if icon
                .as_deref()
                .is_some_and(|icon| icon.starts_with("blob:"))
            {
                return Err(Refused::Blobs.error().into());
            }
        }
    }
    // Asked even when nothing changes: only the Owner is told it is already
    // in effect, and anyone else is refused whatever they send.
    let service = state
        .sharing_service()
        .ok_or_else(|| Refused::Appearance.error())?;
    service.set_appearance(id, change).await?;
    state.notify_catalog_change();
    Ok(Some(lock(state)?.workspace(id)?))
}

/// A shared workspace's name is shown to every member, so this device does
/// not send one that can hide or reorder what is shown: control characters,
/// bidirectional marks, overrides and isolates, and zero-width characters
/// (the emoji joiner among them). A rule for what this Store signs only:
/// what a receiver accepts is `Appearance::validate`, unchanged, so two
/// Stores never judge a fact that already exists differently.
fn shared_name_is_plain(name: &str) -> koru_store_core::Result<()> {
    let hidden = |c: char| {
        c.is_control()
            || matches!(
                c,
                '\u{061C}'
                    | '\u{200B}'..='\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2060}'..='\u{2064}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{FEFF}'
            )
    };
    if name.chars().any(hidden) {
        return Err(Error::new(
            Code::InvalidRequest,
            "a shared workspace name cannot hold control, direction or zero-width characters",
        ));
    }
    Ok(())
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

/// The pictures and files a private workspace names whose bytes are not on
/// this device, asked by the Share panel before sharing. A read, on
/// `read_documents` like the status beside it; nothing is fetched by it.
pub async fn absent_files(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Path(workspace): Path<WorkspaceId>,
) -> ApiResult<Json<SharingAbsentFiles>> {
    caller.require(Scope::ReadDocuments)?;
    let service = state
        .sharing_service()
        .ok_or_else(|| Error::bare(Code::Forbidden))?;
    Ok(Json(service.absent_files(workspace).await?))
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
