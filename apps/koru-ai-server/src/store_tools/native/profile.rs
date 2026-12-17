// SPDX-License-Identifier: MPL-2.0
//! One serialized Store effect, including both restore markers. Recovery
//! after an acknowledged drain is read-only and never replays the update.
use super::*;
use koru_core::{Kind, NodeId, Parent, WorkspaceDoc};
use koru_mcp_server::{
    VerifiedImage,
    native::{NativeWriteEvidence, NativeWriteKind, PreparedPageEdit},
};
use uuid::Uuid;

fn scoped(client: StoreWorkerClient, authority: NativeStoreAuthority) -> NativeStore {
    NativeStore {
        client,
        authority,
        task_writes: None,
    }
}

fn title(entry: &DocumentEntry) -> Result<String, ToolError> {
    let mut end = entry.title.len().min(256);
    while !entry.title.is_char_boundary(end) {
        end -= 1;
    }
    let title = &entry.title[..end];
    if title.trim().is_empty() {
        return Err(invalid("native result requires a title"));
    }
    Ok(title.to_owned())
}

fn evidence(
    workspace: WorkspaceId,
    title: String,
    version: DocumentVersion,
    document_kind: String,
) -> NativeWriteEvidence {
    NativeWriteEvidence {
        changed: true,
        document_kind,
        kind: NativeWriteKind::Edited,
        workspace,
        document: version.document,
        version: version.version_vector,
        title,
        confirmed_at_ms: version.captured_at.millis(),
        version_id: Some(version.id),
    }
}

pub fn apply_page_edit(
    client: StoreWorkerClient,
    authority: NativeStoreAuthority,
    binding: NativeEffectBinding,
    prepared: &PreparedPageEdit,
    mark: Uuid,
    image: Option<&VerifiedImage>,
) -> Result<NativeWriteEvidence, NativeWriteError> {
    use NativeWriteError::{Refused, Unconfirmed};
    let native = scoped(client, authority);
    let workspace = binding.workspace;
    let document = binding.document;
    let intent = prepared.description();
    if intent.workspace != workspace
        || intent.document != Some(document)
        || binding.kind != NativeEffectKind::EditDocument
        || binding.user_scope != native.authority.owner_scope
        || blake3::Hash::from_bytes(binding.request_fingerprint)
            .to_hex()
            .as_str()
            != intent.fingerprint
    {
        return Err(denied().into());
    }
    let expected = intent.expected_revision.clone().ok_or_else(denied)?;
    let marker = prepared.entry();
    let (snapshot, target) = native.read(workspace, move |store| {
        live_entry(store, workspace, document, true)?;
        let target = marker
            .map(|id| {
                let version = store
                    .history_version(workspace, id)
                    .map_err(ToolError::from)?;
                if version.document != document {
                    return Err(denied());
                }
                Ok(version.snapshot)
            })
            .transpose()?;
        Ok((
            store
                .snapshot(workspace, document)
                .map_err(ToolError::from)?,
            target,
        ))
    })?;
    let update = prepared.update(&snapshot, mark, target.as_deref(), image)?;
    let restore = marker.is_some();
    let label = mark.to_string();
    native.effect(binding.clone(), move |store, announcements| {
        let entry = live_entry(store, workspace, document, true)?;
        let title = title(&entry)?;
        // Reject stale requests before even a RestoreBefore marker.
        let current = store
            .version(workspace, document)
            .map_err(ToolError::from)?
            .encode();
        if !koru_store_core::native_effect::same_native_edit_revision(&expected, &current)
            .map_err(ToolError::from)?
        {
            return Err(Refused(ToolError {
                code: "revision_conflict".into(),
                message: "The page changed.".into(),
                details: None,
            }));
        }
        if restore {
            store
                .capture_history(
                    workspace,
                    document,
                    None,
                    HistoryReason::RestoreBefore,
                    Timestamp::now(),
                    None,
                    None,
                    Some(&label),
                )
                .map_err(|e| Unconfirmed(e.into()))?;
        }
        let version = store
            .apply_native_update_at_version(
                &binding,
                &expected,
                update.clone(),
                Timestamp::now(),
                koru_store_core::ports::UpdateOrigin::Store,
            )
            .map_err(|e| match (restore, native_update_error(e)) {
                (true, Refused(error)) => Unconfirmed(error),
                (_, other) => other,
            })?;
        announcements.document(document, update);
        if restore {
            store
                .capture_history(
                    workspace,
                    document,
                    None,
                    HistoryReason::RestoreAfter,
                    Timestamp::now(),
                    Some(&label),
                    None,
                    Some(&label),
                )
                .map_err(|e| Unconfirmed(e.into()))?;
        }
        Ok(evidence(workspace, title, version, entry.kind))
    })
}

fn visible_image(doc: &WorkspaceDoc, mark: Uuid) -> bool {
    let mut node = NodeId::from_uuid(mark);
    if doc.kind_of(node) != Some(Kind::Image) {
        return false;
    }
    // An ancestor may be the item that was moved into Trash.
    loop {
        if doc.kind_of(node) == Some(Kind::Trash) {
            return false;
        }
        match doc.parent(node) {
            Ok(Parent::Root) => return true,
            Ok(Parent::Node(parent)) => node = parent,
            Err(_) => return false,
        }
    }
}

/// None means that the exact proof is absent. A similar snapshot or an
/// earlier version containing a now-deleted image cannot prove a request.
pub fn prove_page_edit(
    client: StoreWorkerClient,
    authority: NativeStoreAuthority,
    document: DocumentId,
    mark: Uuid,
    restore: bool,
) -> Result<Option<NativeWriteEvidence>, ToolError> {
    let workspace = authority.workspace;
    let native = scoped(client, authority);
    if !restore {
        let (title, document_kind, snapshot) = native.read(workspace, move |store| {
            let entry = live_entry(store, workspace, document, true)?;
            Ok((
                title(&entry)?,
                entry.kind,
                store
                    .snapshot(workspace, document)
                    .map_err(ToolError::from)?,
            ))
        })?;
        let doc = WorkspaceDoc::from_snapshot(&snapshot)?;
        // A later edit may have changed the page. Never attribute a later
        // immutable version to this write or offer it as a pinned handover.
        return Ok(visible_image(&doc, mark).then(|| NativeWriteEvidence {
            changed: true,
            document_kind,
            kind: NativeWriteKind::Edited,
            workspace,
            document,
            title,
            version: doc.version().encode(),
            confirmed_at_ms: Timestamp::now().millis(),
            version_id: None,
        }));
    }
    let label = mark.to_string();
    let mut before = None;
    loop {
        let key = label.clone();
        let (found, next) = native.read(workspace, move |store| {
            let entry = live_entry(store, workspace, document, true)?;
            let markers = store
                .history_entries(workspace, document, before, 128)
                .map_err(ToolError::from)?;
            for m in &markers {
                if m.reason == HistoryReason::RestoreAfter
                    && m.label.as_deref() == Some(&key)
                    && m.boundary.as_deref() == Some(&key)
                {
                    let version = store
                        .history_version(workspace, m.id)
                        .map_err(ToolError::from)?;
                    if version.document != document {
                        return Err(denied());
                    }
                    return Ok((
                        Some(evidence(workspace, title(&entry)?, version, entry.kind)),
                        None,
                    ));
                }
            }
            Ok((None, markers.last().map(|m| (m.recorded_at, m.id))))
        })?;
        if next.is_none() || next == before {
            return Ok(found);
        }
        before = next;
    }
}

/// A failed read is deliberately distinct from a confirmed deletion.
pub fn page_present(
    client: StoreWorkerClient,
    authority: NativeStoreAuthority,
    document: DocumentId,
    image: Option<Uuid>,
) -> Result<bool, ToolError> {
    let workspace = authority.workspace;
    let native = scoped(client, authority);
    let live = native.read(workspace, move |store| {
        match store
            .document_entry_live(workspace, document)
            .map_err(ToolError::from)?
        {
            Some(entry) if entry.kind == "page" => Ok(true),
            Some(_) => Err(denied()),
            None => Ok(false),
        }
    })?;
    if live && let Some(id) = image {
        let doc = WorkspaceDoc::from_snapshot(&native.snapshot(workspace, document)?)?;
        return Ok(visible_image(&doc, id));
    }
    Ok(live)
}
