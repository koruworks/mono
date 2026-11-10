// SPDX-License-Identifier: MPL-2.0

//! Local management orchestration. Agent awaits never hold the Store mutex;
//! the final synchronous Store effect uses the host's exact attempt fence.
use super::*;
use koru_store_core::creation::{Intent, Mode, Published, Request, Retry};
use koru_store_wire::CreationAttempt;

fn require_issued(state: &AppState, attempt: Option<&CreationAttempt>) -> ApiResult<()> {
    if state.creation.mode() != Mode::RequiredIssuer
        || !matches!(attempt, Some(CreationAttempt::RequiredIssuer { .. }))
    {
        return Err(Error::bare(Code::CreationUnavailable).into());
    }
    Ok(())
}

/// Protected path: an old permissive body decoder never gets this request.
pub async fn issued_workspace(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Json(body): Json<NewWorkspace>,
) -> ApiResult<Json<Workspace>> {
    caller.require(Scope::ManageWorkspaces)?;
    require_issued(&state, body.creation.as_ref())?;
    super::create_workspace(State(state), Extension(caller), Json(body)).await
}

pub async fn issued_profile_workspace(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
    Json(body): Json<koru_store_wire::CreateProfileWithWorkspace>,
) -> ApiResult<Json<koru_store_wire::CreatedProfile>> {
    caller.require(Scope::ManageWorkspaces)?;
    require_issued(&state, body.creation.as_ref())?;
    super::create_profile_with_workspace(State(state), Extension(caller), Json(body)).await
}

pub async fn context(
    State(state): State<Arc<AppState>>,
    Extension(caller): Extension<Caller>,
) -> ApiResult<Json<koru_store_wire::WorkspaceCreationContext>> {
    caller.require(Scope::ManageWorkspaces)?;
    Ok(Json(state.creation.context().await?))
}

/// Explicit mode mismatch refuses before either legacy publication or issuance.
pub(super) fn required(state: &AppState, attempt: Option<&CreationAttempt>) -> ApiResult<bool> {
    match (state.creation.mode(), attempt) {
        (Mode::LegacyUnsealed, None | Some(CreationAttempt::LegacyUnsealed)) => Ok(false),
        (Mode::RequiredIssuer, None | Some(CreationAttempt::RequiredIssuer { .. })) => Ok(true),
        _ => Err(Error::bare(Code::CreationUnavailable).into()),
    }
}

pub(super) async fn publish(
    state: Arc<AppState>,
    intent: Intent,
    attempt: Option<CreationAttempt>,
) -> ApiResult<Published> {
    let intent = intent.normalized()?;
    let basis = lock(&state)?.begin_workspace_creation(&intent)?;
    let retry = match attempt {
        Some(CreationAttempt::RequiredIssuer { retry }) => retry,
        None => Retry::fresh(
            state
                .creation
                .context()
                .await?
                .issuer
                .ok_or_else(|| Error::bare(Code::CreationUnavailable))?,
        ),
        Some(CreationAttempt::LegacyUnsealed) => {
            return Err(Error::bare(Code::CreationUnavailable).into());
        }
    };
    let request = Request { retry, intent };
    let issued = state.creation.issue(request.clone()).await?;
    tokio::task::spawn_blocking(move || -> ApiResult<_> {
        Ok(lock(&state)?.complete_workspace_creation(
            basis,
            &request,
            &issued.seal,
            issued.publication.as_ref(),
        )?)
    })
    .await
    .map_err(|_| ApiError::new(Code::Internal, "workspace creation worker did not finish"))?
}

#[cfg(test)]
mod tests;
