// SPDX-License-Identifier: MPL-2.0

//! Refusal-only compatibility boundary for existing local derived readers.
//! This never authorizes shared data. Requested filters cannot turn an unknown
//! or activated workspace into a private workspace, and an empty set stays empty.
use koru_store_api::AppState;
use koru_store_core::{Code, Error, Result, WorkspaceId};
use std::collections::BTreeSet;

pub(crate) fn resolve(
    state: &AppState,
    requested: Option<&BTreeSet<WorkspaceId>>,
) -> Result<BTreeSet<WorkspaceId>> {
    let store = state
        .store
        .lock()
        .map_err(|_| Error::bare(Code::Internal))?;
    let mut allowed = BTreeSet::new();
    for workspace in store.workspaces()? {
        if requested.is_none_or(|ids| ids.contains(&workspace.id))
            && matches!(store.has_shared_authority(workspace.id), Ok(false))
        {
            allowed.insert(workspace.id);
        }
    }
    Ok(allowed)
}

pub(crate) fn requested(
    state: &AppState,
    workspaces: &[WorkspaceId],
) -> Result<BTreeSet<WorkspaceId>> {
    let ids: BTreeSet<WorkspaceId> = workspaces.iter().copied().collect();
    let allowed = resolve(state, (!workspaces.is_empty()).then_some(&ids))?;
    // An explicit query promises an answer about its entire requested scope.
    // Silently dropping an unavailable member would turn "cannot answer" into
    // a complete-looking empty result. Global queries may still omit it.
    if !workspaces.is_empty() && ids != allowed {
        // After the authorization above: only when every member left out is
        // a live workspace of this store that is shared does the answer name
        // the closed feature; anything unknown stays a plain refusal, so a
        // caller learns nothing about what it may not see.
        let store = state
            .store
            .lock()
            .map_err(|_| Error::bare(Code::Internal))?;
        let live: BTreeSet<WorkspaceId> = store
            .workspaces()?
            .into_iter()
            .map(|workspace| workspace.id)
            .collect();
        let only_shared = ids.difference(&allowed).all(|workspace| {
            live.contains(workspace) && matches!(store.has_shared_authority(*workspace), Ok(true))
        });
        if only_shared {
            return Err(Error::new(
                Code::SharedWorkspaceUnsupported,
                "a requested workspace is shared",
            ));
        }
        return Err(Error::bare(Code::Forbidden));
    }
    Ok(allowed)
}

/// Recheck after deriving an answer, never hold Store while waiting on its
/// projector. Receipt and document-type metadata reads never decode history.
pub(crate) fn validate(store: &crate::WorkerStore, allowed: &BTreeSet<WorkspaceId>) -> Result<()> {
    for workspace in allowed {
        store.workspace(*workspace)?;
        if store.has_shared_authority(*workspace)? {
            return Err(Error::bare(Code::ReadOnly));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
