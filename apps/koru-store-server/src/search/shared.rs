// SPDX-License-Identifier: MPL-2.0

//! Named-workspace searches over current authorized snapshots. Shared content
//! never enters the legacy private index or its remembered query history.
use super::*;
use koru_projection::model::ListedDocument;
use koru_store_core::{WorkspaceId, service::LocalReadPublication};

pub(super) fn search(
    state: &AppState,
    request: &SearchRequest,
    named: &[WorkspaceId],
    before_publication: impl FnOnce(),
) -> Result<SearchResponse, Error> {
    let mut index = SearchIndex::in_memory().map_err(failed)?;
    let mut permits: Vec<LocalReadPublication> = Vec::new();
    let mut private = std::collections::BTreeSet::new();
    for &workspace in named {
        let (name, entries, shared) = {
            let mut store = state
                .store
                .lock()
                .map_err(|_| Error::bare(Code::Internal))?;
            let name = store.workspace(workspace)?.name;
            let shared = store.has_shared_authority(workspace)?;
            let entries = if shared {
                let mut local = store.local_client();
                let manifest = local.manifest_id(workspace)?;
                permits.push(local.prepare_local_read_publication(workspace, manifest)?);
                local.documents(workspace)?
            } else {
                private.insert(workspace);
                store.documents(workspace)?
            };
            (name, entries, shared)
        };
        let listed: Vec<_> = entries
            .into_iter()
            .map(|entry| ListedDocument {
                document: entry.id,
                parent: entry.parent,
                ordinal: entry.ordinal,
                title: entry.title,
                kind: entry.kind,
                mime: entry.mime,
                trashed_at: entry.trashed_at.map(|at| at.millis()),
                trashed_by: entry.trashed_by,
            })
            .collect();
        index
            .set_listing(&workspace.to_storage(), &name, b"accepted-query", &listed)
            .map_err(failed)?;
        for entry in &listed {
            if !koru_store_core::bootstrap::is_shared_task_content_kind(&entry.kind) {
                continue;
            }
            let (fork, modified_at) = {
                let mut store = state
                    .store
                    .lock()
                    .map_err(|_| Error::bare(Code::Internal))?;
                if shared {
                    let (fork, permit, modified_at) = store
                        .local_client()
                        .fork_shared_task_document(workspace, entry.document)?;
                    permits.push(permit);
                    (fork, modified_at.map_or(0, |at| at.millis()))
                } else {
                    (store.fork_document(workspace, entry.document)?, 0)
                }
            };
            let revision = fork.oplog_vv().encode();
            let document = koru_core::WorkspaceDoc::adopt(fork)
                .map_err(|error| Error::new(Code::Internal, error.to_string()))?;
            let projection =
                koru_projection::walk::project(&document, workspace, entry.document, revision)
                    .map_err(|error| Error::new(Code::Internal, error))?;
            let fragments = koru_search::fragments::fragments(&projection, &entry.title, None);
            let values = koru_search::fragments::attr_values(
                &workspace.to_storage(),
                &entry.document.to_storage(),
                &projection,
            );
            index
                .replace_document(
                    &workspace.to_storage(),
                    &entry.document.to_storage(),
                    &fragments,
                    &values,
                    &projection.source_revision,
                    modified_at,
                )
                .map_err(failed)?;
        }
    }
    index.warm_fuzzy_vocabulary().map_err(failed)?;
    let response = SearchResponse {
        page: index.query(&request.query, &[]).map_err(failed)?,
        facets: request
            .include_facets
            .then(|| index.facets())
            .transpose()
            .map_err(failed)?,
        recent_queries: None,
    };
    before_publication();
    let mut store = state
        .store
        .lock()
        .map_err(|_| Error::bare(Code::Internal))?;
    crate::legacy_private::validate(&store, &private)?;
    for permit in permits {
        let mut local = store.local_client();
        local.refresh_local_read_publication(&permit)?;
        local.publish_local_read_frame(&permit, &mut || Ok(()))?;
    }
    Ok(response)
}
