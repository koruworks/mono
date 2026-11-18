// SPDX-License-Identifier: MPL-2.0

//! A private duplicate can stage into its detached repository, without
//! retaining the Store writer while reading the archive or installing objects.

use super::*;
use crate::{
    bundle::BundleManifest,
    ids::UserScopeId,
    ports::{UpdateBatch, UpdateOrigin},
};

/// Typed entries in the index's order. Only the receiving composition owns a
/// source; no offsets, paths or claimed content addresses confer authority.
pub trait DuplicateBundleInput {
    fn snapshot(&mut self, document: &BundleDocument) -> Result<Vec<u8>>;
    fn blob(&mut self, blob: &Blob, objects: &dyn BlobStore) -> Result<()>;
    fn history(&mut self, version: &BundleHistoryVersion) -> Result<Vec<u8>>;
    fn finish(self) -> Result<()>;
}

/// Application-owned placement metadata for a new private backup copy.
pub trait DuplicatePlacement: Send + Sync {
    fn supports(&self, kind: &str) -> bool;
    fn assign(
        &self,
        doc: &loro::LoroDoc,
        workspace: WorkspaceId,
        resource: DocumentId,
    ) -> Result<()>;
}

/// A fresh repository that has never been published. Dropped before the
/// catalog transaction. The separately retained attempt is used for cleanup.
pub struct DuplicateBundleStage<W, O> {
    repo: W,
    objects: Option<O>,
    workspace: WorkspaceId,
    index: BundleManifest,
    placement: Option<std::sync::Arc<dyn DuplicatePlacement>>,
}

pub struct DuplicateBundleIndex(BundleManifest);

impl DuplicateBundleIndex {
    pub fn checked(manifest: BundleManifest) -> Result<Self> {
        manifest.validate_index()?;
        Ok(Self(manifest))
    }
}

pub struct DuplicateBundleAttempt {
    workspace: WorkspaceId,
    scope: UserScopeId,
    owner: ProfileId,
    origin: WorkspaceId,
}

pub struct StagedDuplicateBundle {
    workspace: WorkspaceId,
    name: String,
    created_at: Timestamp,
    locations: Vec<DocumentId>,
}

impl<W: WorkspaceRepo + DocumentIndex, O: BlobStore> DuplicateBundleStage<W, O> {
    pub fn stage(
        mut self,
        mut input: impl DuplicateBundleInput,
        at: Timestamp,
    ) -> Result<StagedDuplicateBundle> {
        let index = &self.index;
        let remap: HashMap<_, _> = index
            .documents
            .iter()
            .map(|document| (document.id, DocumentId::new()))
            .collect();
        let mut ready_index = None;
        let mut locations = Vec::with_capacity(index.documents.len());
        for entry in &index.documents {
            let source = input.snapshot(entry)?;
            let admitted = checked_snapshot(&source, &entry.checksum)?;
            let id = remap[&entry.id];
            let (snapshot, version_vector, frontiers) = if entry.kind == DocumentKind::Manifest {
                let manifest =
                    duplicate_manifest(&admitted.snapshot, index, self.workspace, &remap)?;
                ready_index = Some(manifest.entries());
                (
                    manifest.export_snapshot()?,
                    manifest.version().encode(),
                    manifest.frontiers().encode(),
                )
            } else {
                (
                    admitted.snapshot,
                    admitted.doc.oplog_vv().encode(),
                    admitted.doc.oplog_frontiers().encode(),
                )
            };
            self.repo.create_document(id, entry.kind, at)?;
            self.repo.commit_updates(&UpdateBatch {
                document: id,
                updates: vec![snapshot],
                version_vector,
                frontiers,
                received_at: at,
                origins: vec![UpdateOrigin::Store],
            })?;
            locations.push(id);
        }
        let ready_index = ready_index.ok_or_else(|| Error::bare(Code::CorruptState))?;
        let application_kinds: HashMap<_, _> = ready_index
            .iter()
            .map(|entry| (entry.id, entry.kind.as_str()))
            .collect();
        if let Some(placement) = &self.placement {
            // Archive order is independent of the manifest position. Replay
            // each eligible staged snapshot only after the manifest proved
            // its application kind, and save the placement change detached.
            for (resource, kind) in &application_kinds {
                if !placement.supports(kind) {
                    continue;
                }
                let Opened::Normal(live) = open_document(&self.repo, *resource)? else {
                    return Err(Error::bare(Code::CorruptState));
                };
                let before = live.version();
                placement.assign(live.doc(), self.workspace, *resource)?;
                self.repo.commit_updates(&UpdateBatch {
                    document: *resource,
                    updates: vec![live.export_updates_since(&before)?],
                    version_vector: live.encoded_version(),
                    frontiers: live.encoded_frontiers(),
                    received_at: at,
                    origins: vec![UpdateOrigin::Store],
                })?;
            }
        }
        if let Some(objects) = &self.objects {
            for blob in &index.blobs {
                input.blob(blob, objects)?;
                self.repo.put_blob(blob)?;
            }
        }

        // The index's stored entry collection is newest first. Preserve the
        // same oldest-first capture for each version as a buffered Restore.
        let mut history = HashMap::<DocumentVersionId, Vec<&BundleHistoryEntry>>::new();
        for entry in index.history_entries.iter().rev() {
            history.entry(entry.version).or_default().push(entry);
        }
        for item in &index.history_versions {
            let source = input.history(item)?;
            let admitted = checked_snapshot(&source, &item.checksum)?;
            let document = remap[&item.document];
            let snapshot = match self
                .placement
                .as_ref()
                .zip(application_kinds.get(&document))
            {
                Some((placement, kind)) if placement.supports(kind) => {
                    placement.assign(&admitted.doc, self.workspace, document)?;
                    admitted
                        .doc
                        .export(loro::ExportMode::Snapshot)
                        .map_err(|error| Error::new(Code::StorageFailed, error.to_string()))?
                }
                _ => admitted.snapshot,
            };
            let actual_vector = admitted.doc.oplog_vv().encode();
            let actual_frontiers = admitted.doc.oplog_frontiers().encode();
            let checksum = crate::lifecycle::checksum(&snapshot);
            for entry in history.remove(&item.id).unwrap_or_default() {
                self.repo.capture_history(&HistoryCapture {
                    document: remap[&entry.document],
                    snapshot: &snapshot,
                    version_vector: &actual_vector,
                    frontiers: &actual_frontiers,
                    checksum: &checksum,
                    reason: entry.reason,
                    recorded_at: entry.recorded_at,
                    label: entry.label.as_deref(),
                    message: entry.message.as_deref(),
                    boundary: entry.boundary.as_deref(),
                })?;
            }
        }
        input.finish()?;
        self.repo.reindex(&ready_index)?;
        Ok(StagedDuplicateBundle {
            workspace: self.workspace,
            name: index.name.clone(),
            created_at: index.created_at,
            locations,
        })
    }
}

fn checked_snapshot(source: &[u8], checksum: &str) -> Result<crate::bootstrap::snapshot::Admitted> {
    if crate::lifecycle::checksum(source) != checksum {
        return Err(Error::new(
            Code::CorruptState,
            "a bundle snapshot does not match its checksum",
        ));
    }
    crate::bootstrap::snapshot::admit_private_backup(source)
}

impl<C: Catalog, B: Backend> Store<C, B> {
    /// Install the owning application's typed placement transformer before
    /// accepting backup requests. The backend keeps snapshots opaque.
    pub fn set_duplicate_placement(&mut self, placement: std::sync::Arc<dyn DuplicatePlacement>) {
        self.duplicate_placement = Some(placement);
    }

    /// Capture the destination Profile and local root's scope and claim a
    /// fresh unpublished repository. No archive bytes are read on this turn.
    pub fn prepare_bundle_duplicate(
        &self,
        index: DuplicateBundleIndex,
        owner: ProfileId,
    ) -> Result<(
        DuplicateBundleAttempt,
        DuplicateBundleStage<B::Workspace, B::Blobs>,
    )> {
        let DuplicateBundleIndex(index) = index;
        let scope = self.catalog.local_user_scope()?;
        self.check_bundle_owner(owner)?;
        let workspace = WorkspaceId::new();
        let objects = (!index.blobs.is_empty())
            .then(|| self.backend.objects())
            .transpose()?;
        let repo = self.backend.create_workspace(workspace)?;
        Ok((
            DuplicateBundleAttempt {
                workspace,
                owner,
                scope,
                origin: index.workspace,
            },
            DuplicateBundleStage {
                repo,
                objects,
                workspace,
                index,
                placement: self.duplicate_placement.clone(),
            },
        ))
    }

    /// The imported rows have all landed and the original archive ended
    /// cleanly. Only now may the private copy enter the catalog.
    pub fn finish_bundle_duplicate(
        &mut self,
        attempt: &DuplicateBundleAttempt,
        staged: StagedDuplicateBundle,
        at: Timestamp,
    ) -> Result<Workspace> {
        if staged.workspace != attempt.workspace
            || self.catalog.local_user_scope()? != attempt.scope
        {
            return Err(Error::bare(Code::Forbidden));
        }
        self.check_bundle_owner(attempt.owner)?;
        let record = Workspace {
            id: attempt.workspace,
            owner: attempt.owner,
            name: staged.name,
            created_at: staged.created_at,
            last_opened_at: None,
            icon: None,
            color: None,
            pinned: false,
            archived: false,
            deleted_at: None,
            position: self.next_workspace_position(attempt.owner)?,
        };
        let unit =
            crate::root_catalog::WorkspaceCatalogUnit::create(attempt.workspace, self.peer_id)?;
        unit.set_placement(Some(attempt.owner), uuid::Uuid::new_v4())?;
        let commit = crate::ports::RootCatalogUnitCommit {
            unit: crate::root_catalog::CatalogUnitRef::Workspace {
                workspace: attempt.workspace,
            },
            snapshot: unit.snapshot()?,
            expected_revision: None,
        };
        let receipt = Lineage {
            workspace: attempt.workspace,
            derived_from: attempt.origin,
            kind: crate::model::LineageKind::Duplicate,
            at,
        };
        self.catalog.publish_imported_workspace(
            attempt.scope,
            &commit,
            &record,
            &staged.locations,
            &receipt,
        )?;
        Ok(record)
    }

    pub fn discard_bundle_duplicate(&self, attempt: DuplicateBundleAttempt) {
        // Even an uncertain publication must never delete a listed Workspace.
        if self
            .catalog
            .workspace(attempt.workspace)
            .is_ok_and(|value| value.is_none())
        {
            self.cleanup_fresh_repository(attempt.workspace);
        }
    }

    fn check_bundle_owner(&self, owner: ProfileId) -> Result<()> {
        if !self
            .catalog
            .profile(owner)?
            .is_some_and(|profile| !profile.is_holder())
        {
            return Err(Error::bare(Code::ProfileNotFound));
        }
        Ok(())
    }
}

fn duplicate_manifest(
    source_bytes: &[u8],
    index: &BundleManifest,
    workspace: WorkspaceId,
    remap: &HashMap<DocumentId, DocumentId>,
) -> Result<Manifest> {
    let source = Manifest::from_snapshot(source_bytes)?;
    if source.workspace_id() != Some(index.workspace) {
        return Err(Error::new(
            Code::InvalidRequest,
            "the manifest names a different workspace",
        ));
    }
    let declared: BTreeSet<_> = index
        .documents
        .iter()
        .filter(|entry| entry.kind == DocumentKind::Document)
        .map(|entry| entry.id)
        .collect();
    let listed: BTreeSet<_> = source.entries().into_iter().map(|entry| entry.id).collect();
    if declared != listed {
        return Err(Error::new(
            Code::InvalidRequest,
            "the manifest and carried documents disagree",
        ));
    }
    let mut target = Manifest::create(
        workspace,
        source.name().as_deref().unwrap_or(&index.name),
        source.created_at().unwrap_or(index.created_at),
    )?;
    for entry in source.entries() {
        let id = *remap.get(&entry.id).ok_or_else(|| {
            Error::new(
                Code::InvalidRequest,
                "the manifest names an unknown document",
            )
        })?;
        let parent = entry
            .parent
            .map(|parent| {
                remap.get(&parent).copied().ok_or_else(|| {
                    Error::new(Code::InvalidRequest, "the manifest names an unknown parent")
                })
            })
            .transpose()?;
        target.add_document_at_with_mime(
            id,
            &entry.title,
            &entry.kind,
            entry.mime.as_deref(),
            parent,
            None,
        )?;
        if let Some(at) = entry.trashed_at {
            target.trash_document(id, at, entry.trashed_by.as_deref())?;
        }
    }
    Ok(target)
}

pub(super) struct BufferedBundle<'a>(pub &'a Bundle);

impl DuplicateBundleInput for BufferedBundle<'_> {
    fn snapshot(&mut self, document: &BundleDocument) -> Result<Vec<u8>> {
        self.0
            .snapshot_of(document.id)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| Error::bare(Code::CorruptState))
    }

    fn blob(&mut self, meta: &Blob, objects: &dyn BlobStore) -> Result<()> {
        let (_, bytes) = self
            .0
            .blobs
            .iter()
            .find(|(hash, _)| hash == &meta.hash)
            .ok_or_else(|| Error::bare(Code::BlobNotFound))?;
        if objects.put(bytes)? != meta.hash {
            return Err(Error::bare(Code::BlobChecksumMismatch));
        }
        Ok(())
    }

    fn history(&mut self, version: &BundleHistoryVersion) -> Result<Vec<u8>> {
        self.0
            .history_snapshot_of(version.id)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| Error::bare(Code::CorruptState))
    }

    fn finish(self) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
