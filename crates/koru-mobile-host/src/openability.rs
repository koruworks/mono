// SPDX-License-Identifier: MPL-2.0

//! Local mobile compatibility, never membership or proof of remote capability delivery.

use koru_store_core::{
    WorkspaceId,
    ports::Catalog,
    service::{Backend, Store},
};
use serde::Serialize;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WorkspaceOpenability {
    PrivateCompatible,
    SharedUnsupported,
    Unavailable,
}

impl WorkspaceOpenability {
    pub(crate) fn inspect<C: Catalog, B: Backend>(
        store: &Store<C, B>,
        workspace: WorkspaceId,
    ) -> Self {
        match store.has_shared_authority(workspace) {
            Ok(false) => Self::PrivateCompatible,
            Ok(true) => Self::SharedUnsupported,
            Err(_) => Self::Unavailable,
        }
    }

    pub(crate) fn require_open(self) -> Result<(), String> {
        match self {
            Self::PrivateCompatible => Ok(()),
            Self::SharedUnsupported => Err("workspace_update_needed".to_owned()),
            Self::Unavailable => Err("workspace_unavailable".to_owned()),
        }
    }
}

pub(crate) fn require_private<C: Catalog, B: Backend>(
    store: &Store<C, B>,
    workspace: WorkspaceId,
) -> Result<(), String> {
    WorkspaceOpenability::inspect(store, workspace).require_open()
}

use super::{
    HashMap, InventoryDocument, InventoryProfile, InventoryResult, InventoryWorkspace, RUN_KIND,
    SCHEDULE_KIND, profile_avatar_color,
};

/// `root` is the device root final document removals are reconciled under;
/// `pending_document_removals` is the host's count of removals still being
/// written (both from main's durable document deletion).
pub(crate) fn inventory(
    store: &mut koru_store_server::WorkerStore,
    root: &std::path::Path,
    pending_document_removals: u32,
) -> Result<InventoryResult, String> {
    let profiles = store
        .profiles()
        .map_err(|error| error.code().as_str().to_owned())?
        .into_iter()
        .map(|profile| {
            let (name_emoji, display) = koru_title::split_leading_emoji(&profile.name);
            let avatar_emoji = profile.avatar.as_deref().and_then(|avatar| {
                let (emoji, rest) = koru_title::split_leading_emoji(avatar);
                rest.is_empty().then_some(emoji).flatten()
            });
            let icon = profile
                .icon
                .clone()
                .or_else(|| avatar_emoji.map(str::to_owned));
            let color = profile
                .color
                .clone()
                .or_else(|| profile_avatar_color(profile.avatar.as_deref()).map(str::to_owned));
            InventoryProfile {
                id: profile.id.to_storage(),
                name: profile.name.clone(),
                locale: profile.locale.to_string(),
                icon: icon.clone(),
                leading_emoji: icon.or_else(|| name_emoji.map(str::to_owned)),
                display_name: display.to_owned(),
                color,
                account_binding: profile.account.clone().unwrap_or_default(),
            }
        })
        .collect();
    let workspace_records = store
        .workspaces_including_deleted()
        .map_err(|error| error.code().as_str().to_owned())?
        .into_iter()
        .collect::<Vec<_>>();
    let mut workspaces = Vec::with_capacity(workspace_records.len());
    for workspace in &workspace_records {
        let openability = WorkspaceOpenability::inspect(store, workspace.id);
        // A workspace with no documents yields no modified time; that is
        // its creation, not a reason to fail the whole inventory.
        let modified_at_millis = match workspace.deleted_at {
            Some(deleted_at) => deleted_at.millis().max(workspace.created_at.millis()),
            None if openability == WorkspaceOpenability::PrivateCompatible => store
                .workspace_modified_at(workspace.id)
                .map(|at| at.millis())
                .unwrap_or_else(|_| workspace.created_at.millis()),
            None => workspace.created_at.millis(),
        };
        let (leading, display) = koru_title::split_leading_emoji(&workspace.name);
        workspaces.push(InventoryWorkspace {
            id: workspace.id.to_storage(),
            profile_id: workspace.owner.to_storage(),
            name: workspace.name.clone(),
            icon: workspace.icon.clone(),
            color: workspace.color.clone(),
            leading_emoji: leading.map(str::to_owned),
            display_name: display.to_owned(),
            archived: workspace.archived,
            deleted_at_millis: workspace.deleted_at.map(|at| at.millis()),
            modified_at_millis,
            openability,
        });
    }
    let mut documents = Vec::new();
    let mut document_removals = Vec::new();
    let mut purged_document_ids = Vec::new();
    let mut deleted_workspaces = 0usize;
    let mut trashed_documents = 0usize;
    let mut failed_workspaces = 0usize;
    let mut hidden_runs = 0usize;
    for (index, workspace) in workspace_records.into_iter().enumerate() {
        if workspace.deleted_at.is_some() {
            // Counted, not just skipped: an oscillating lifecycle flag is
            // invisible in a list that silently loses rows.
            deleted_workspaces += 1;
            continue;
        }
        if workspaces[index].openability != WorkspaceOpenability::PrivateCompatible {
            failed_workspaces += 1;
            continue;
        }
        match super::document_removal::reconcile(
            root,
            store,
            workspace.id,
            super::Timestamp::from_millis(super::now_millis()),
        ) {
            Ok((prompts, tombstones)) => {
                document_removals.extend(prompts);
                purged_document_ids.extend(tombstones);
            }
            Err(_) => {
                failed_workspaces += 1;
            }
        }
        // One read per Workspace, not one per document: recency is a
        // repository record and joining it here keeps the listing a
        // single pass.
        let updates = store
            .document_updates(workspace.id)
            .map(|rows| rows.into_iter().collect::<HashMap<_, _>>())
            .unwrap_or_default();
        let workspace_documents = match store.documents(workspace.id) {
            Ok(documents) => documents,
            Err(_) => {
                // One broken workspace must not take every other
                // workspace's inventory down with it.
                failed_workspaces += 1;
                continue;
            }
        };
        for document in workspace_documents {
            if document.trashed_at.is_some() {
                trashed_documents += 1;
                continue;
            }
            if !koru_core::explore::listed(&document.kind) {
                // The desktop's rule, not a list of our own: only the
                // kinds a person browses are rows. This used to name
                // runs, schedules and notes by hand and nothing else,
                // so the system document and the tasks document went
                // out as rows nobody could make sense of; a reading
                // document per file would have joined them.
                //
                // A run is reached through its pill and the Run
                // screen, a schedule through its own surface (M2);
                // those two are still counted (proposal F6), so a run
                // that "disappeared" can be told from one that never
                // arrived.
                if document.kind == RUN_KIND || document.kind == SCHEDULE_KIND {
                    hidden_runs += 1;
                }
                continue;
            }
            if document.kind == koru_core::explore::KIND_NOTE {
                // Listed, and drawn by no surface as a row of its own:
                // a note is reached through its file's `note_id`
                // (ADR-277-filenote).
                continue;
            }
            let (leading, display) = koru_title::split_leading_emoji(&document.title);
            let leading_emoji = leading.map(str::to_owned);
            let display_title = display.to_owned();
            documents.push(InventoryDocument {
                id: document.id.to_storage(),
                workspace_id: workspace.id.to_storage(),
                title: document.title,
                display_title,
                leading_emoji,
                kind: document.kind,
                mime: document.mime,
                note_id: document.note.map(|note| note.to_storage()),
                updated_at_millis: updates
                    .get(&document.id)
                    .map(|at| at.millis())
                    .unwrap_or_default(),
            });
        }
    }
    Ok(InventoryResult {
        document_removals,
        purged_document_ids,
        pending_document_removals,
        profiles,
        workspaces,
        documents,
        deleted_workspaces,
        trashed_documents,
        failed_workspaces,
        hidden_runs,
        error_code: None,
    })
}
