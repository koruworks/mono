// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::scoped_content::Target;
use crate::service::LocalReadPublication;
use crate::shared_blobs::{ReferenceExtractor, StorageCut};

pub enum OwnCopyExportPiece<'a> {
    Snapshot,
    Attachment(&'a super::own_copy::OwnCopyBlob),
    End(&'a [super::own_copy::OwnCopyBlob]),
}

pub struct OwnCopyExport {
    permit: LocalReadPublication,
    manifest: StorageCut,
    resources: Vec<(StorageCut, String)>,
    bundle: crate::bundle::Bundle,
}

impl OwnCopyExport {
    pub fn bundle(&self) -> &crate::bundle::Bundle {
        &self.bundle
    }

    /// The snapshots already captured for the private bundle are the same
    /// durable input as the original source document. Audit them off Store.
    pub fn attachment_references(
        &self,
        extractor: &dyn ReferenceExtractor,
    ) -> Result<Vec<(Target, BlobHash)>> {
        let shared = self
            .permit
            .repository_basis()
            .shared
            .as_ref()
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        if self.bundle.snapshots.len() != self.resources.len() + 1 {
            return Err(Error::bare(Code::CorruptState));
        }
        let mut references = Vec::new();
        for ((cut, kind), (_, snapshot)) in self
            .resources
            .iter()
            .zip(self.bundle.snapshots.iter().skip(1))
        {
            let doc = loro::LoroDoc::new();
            doc.import(snapshot)
                .map_err(|_| Error::bare(Code::CorruptState))?;
            if doc.oplog_vv() != cut.version.version()? {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
            for hash in extractor.extract(kind, doc)? {
                references.push((
                    Target {
                        workspace: self.permit.workspace(),
                        resource: cut.resource,
                        genesis: shared.genesis,
                    },
                    BlobHash::parse(&hash)?,
                ));
            }
        }
        Ok(references)
    }
}

impl<C: Catalog, B: Backend> Store<C, B> {
    pub fn prepare_own_copy_export(
        &mut self,
        workspace: WorkspaceId,
        at: Timestamp,
        expected: Option<&crate::local_read_publication::OwnCopyBasisV1>,
    ) -> Result<OwnCopyExport> {
        self.ensure_member_open(workspace, shared_local::Access::OwnCopy)?
            .filter(shared_local::Admitted::is_former_member)
            .ok_or_else(|| crate::shared_local::Refused::Export.error())?;
        let manifest_id = self.open[&workspace].manifest_id;
        let permit = self.prepare_bound_own_copy_read(workspace, manifest_id, expected)?;
        let (bundle, exported) = self.export_own_copy_snapshot(workspace, at)?;
        bundle.validate()?;
        let open = &self.open[&workspace];
        let manifest = open.repo.attachment_position(manifest_id)?;
        if manifest.version.version()? != open.manifest.version() {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let resources = exported
            .into_iter()
            .map(|resource| {
                let cut = open.repo.attachment_position(resource)?;
                let kind = self.attachment_application_kind(workspace, resource)?;
                Ok((cut, kind))
            })
            .collect::<Result<_>>()?;
        Ok(OwnCopyExport {
            permit,
            manifest,
            resources,
            bundle,
        })
    }

    pub fn prepare_own_copy_export_blob(
        &mut self,
        export: &OwnCopyExport,
        target: Target,
        hash: BlobHash,
    ) -> Result<super::own_copy::PreparedOwnCopyBlob> {
        self.publish_own_copy_export(export, OwnCopyExportPiece::Snapshot, &mut || Ok(()))?;
        if target.workspace != export.permit.workspace() {
            return Err(Error::bare(Code::Forbidden));
        }
        self.prepare_own_copy_blob(target, hash, None)
    }

    /// On every output piece and the final EOF, keep the captured original
    /// actorless Manifest permit. EOF additionally checks every exported
    /// source cut and the actual verified source pairs selected by the worker.
    pub fn publish_own_copy_export(
        &mut self,
        export: &OwnCopyExport,
        piece: OwnCopyExportPiece<'_>,
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.refresh_local_read_publication(&export.permit)?;
        self.with_original_local_read(&export.permit, |repo, catalog, repository, observation| {
            let (resources, checks) = match piece {
                OwnCopyExportPiece::Snapshot => (None, Vec::new()),
                OwnCopyExportPiece::Attachment(blob) => (None, vec![blob.check()]),
                OwnCopyExportPiece::End(blobs) => (
                    Some(export.resources.as_slice()),
                    blobs.iter().map(|blob| blob.check()).collect(),
                ),
            };
            let mut slot = || catalog.publish_local_read(observation, publish);
            repo.publish_own_copy_export(
                repository,
                &export.manifest,
                resources,
                &checks,
                &mut slot,
            )
        })
    }
}
