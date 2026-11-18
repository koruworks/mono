// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::scoped_content::Target;
use crate::shared_blobs::{
    CheckedAttachmentInterest, PreparedAttachmentReceive, ReferenceExtractor, StorageCut,
};

/// The held shared member and the durable inputs for a single parent/hash read.
pub struct PreparedSharedReading {
    permit: super::super::LocalReadPublication,
    parent: PreparedAttachmentReceive,
    reading: Option<CapturedDocument>,
    leaf: DocumentId,
    local_size: Option<u64>,
}

/// Decoding is off the Store lock. The returned leaf still needs publication.
pub struct CheckedSharedReading {
    permit: super::super::LocalReadPublication,
    parent: CheckedAttachmentInterest,
    reading: Option<StorageCut>,
}

impl PreparedSharedReading {
    pub fn decode(
        self,
        extractor: &dyn ReferenceExtractor,
    ) -> Result<(CheckedSharedReading, Option<loro::LoroDoc>)> {
        let parent = self.parent.check_interest(extractor)?;
        let decoded = self.reading.map(CapturedDocument::decode).transpose()?;
        let (reading, document) = match decoded {
            Some((cut, document)) => (Some(cut), Some(document)),
            None => (None, None),
        };
        Ok((
            CheckedSharedReading {
                permit: self.permit,
                parent,
                reading,
            },
            document,
        ))
    }
}

impl<C: Catalog, B: Backend> Store<C, B> {
    /// A Viewer can read a replicated leaf even if this device lacks the file.
    pub fn prepare_shared_reading(
        &mut self,
        target: Target,
        hash: BlobHash,
    ) -> Result<PreparedSharedReading> {
        let permit = self.prepare_local_read_publication(target.workspace, target.resource)?;
        let (parent, local_size) = self.prepare_local_attachment_interest(target, hash)?;
        if !matches!(
            self.attachment_application_kind(target.workspace, target.resource)?
                .as_str(),
            "page" | "file"
        ) {
            return Err(Error::bare(Code::Forbidden));
        }
        let open = &self.open[&target.workspace];
        let receipt = open
            .shared
            .as_ref()
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        let body = &receipt.genesis.body;
        let reading =
            crate::ids::shared_reading_document_id(&body.basis, body.request_id, target.resource);
        let leaf = reading;
        let listed = open.manifest.entries().iter().any(|entry| {
            entry.id == reading
                && entry.parent == Some(target.resource)
                && entry.kind == crate::shared_blobs::READING_KIND
        });
        let reading = if listed {
            let descriptor = open
                .repo
                .resource_descriptor(reading)?
                .ok_or_else(|| Error::bare(Code::Forbidden))?;
            if descriptor.kind != ResourceKind::Content
                || descriptor.workspace != target.workspace
                || descriptor.genesis != target.genesis
                || descriptor.format != 1
            {
                return Err(Error::bare(Code::Forbidden));
            }
            Some(open.repo.capture_activation_document(reading)?)
        } else {
            None
        };
        Ok(PreparedSharedReading {
            permit,
            parent,
            reading,
            leaf,
            local_size,
        })
    }

    /// All durable Store writes serialize through this Store turn. Check the
    /// captured hidden leaf before the original parent's reserved publication.
    pub fn publish_shared_reading<T>(
        &mut self,
        checked: CheckedSharedReading,
        publish: impl FnOnce() -> T,
    ) -> Result<T> {
        if let Some(cut) = checked.reading {
            let open = self
                .open
                .get(&checked.parent.context.target.workspace)
                .ok_or_else(|| Error::bare(Code::Forbidden))?;
            let repo = &open.repo;
            if repo.attachment_position(cut.resource)? != cut {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
        }
        self.publish_local_attachment_interest(&checked.permit, checked.parent, None, |_, _| {
            publish()
        })
    }
}

pub struct PreparedSharedReadingJob {
    typed_parent: CapturedDocument,
    prepared: PreparedSharedReading,
    basis: crate::local_pending::LocalPublicationBasisV1,
}

pub struct SharedReadingJob {
    permit: super::super::LocalReadPublication,
    leaf: DocumentId,
    check: crate::shared_local::ReadingCommitCheck,
}

impl SharedReadingJob {
    pub fn document(&self) -> DocumentId {
        self.leaf
    }
    pub fn has_leaf(&self) -> bool {
        self.check.leaf.is_some()
    }
}

pub struct ScopedReadingInput(SharedReadingJob);

impl ScopedReadingInput {
    /// Verify the canonical object completely before giving its path to the worker.
    pub fn verify(
        self,
        objects: &dyn crate::shared_blobs::ObjectReader,
    ) -> Result<SharedReadingJob> {
        let check = &self.0.check;
        if !crate::shared_blobs::verify_complete(objects, &check.parent.hash, check.size)? {
            return Err(Error::bare(Code::BlobNotFound));
        }
        Ok(self.0)
    }
}

impl PreparedSharedReadingJob {
    pub fn decode(
        self,
        extractor: &dyn ReferenceExtractor,
        mime: impl FnOnce(loro::LoroDoc, &BlobHash) -> Result<String>,
    ) -> Result<(ScopedReadingInput, String, Option<loro::LoroDoc>)> {
        let leaf = self.prepared.leaf;
        let size = self
            .prepared
            .local_size
            .ok_or_else(|| Error::bare(Code::BlobNotFound))?;
        let (checked, doc) = self.prepared.decode(extractor)?;
        let (cut, parent) = self.typed_parent.decode()?;
        if cut != checked.parent.check.reference_cut {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let mime = mime(parent, &checked.parent.check.hash)?;
        Ok((
            ScopedReadingInput(SharedReadingJob {
                permit: checked.permit,
                leaf,
                check: crate::shared_local::ReadingCommitCheck {
                    basis: self.basis,
                    parent: checked.parent.check,
                    size,
                    leaf: checked.reading,
                },
            }),
            mime,
            doc,
        ))
    }
}

impl<C: Catalog, B: Backend> Store<C, B> {
    pub fn shared_reading_candidates(
        &mut self,
        workspace: WorkspaceId,
        parent: Option<DocumentId>,
        after: Option<&(DocumentId, BlobHash)>,
        limit: usize,
    ) -> Result<(
        crate::local_pending::LocalPublicationBasisV1,
        Vec<(DocumentId, BlobHash)>,
    )> {
        let admitted = self
            .ensure_member_open(workspace, shared_local::Access::Write)?
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        let pairs = self.open[&workspace].repo.local_attachment_pairs(
            admitted.genesis,
            parent,
            after,
            limit,
        )?;
        Ok((admitted.publication_basis(workspace), pairs))
    }

    pub fn prepare_shared_reading_job(
        &mut self,
        target: Target,
        hash: BlobHash,
        expected: &crate::local_pending::LocalPublicationBasisV1,
    ) -> Result<PreparedSharedReadingJob> {
        let admitted = self
            .ensure_member_open(target.workspace, shared_local::Access::Write)?
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        if &admitted.publication_basis(target.workspace) != expected
            || self.open[&target.workspace]
                .manifest
                .is_trashed(target.resource)
        {
            return Err(Error::bare(Code::Forbidden));
        }
        let prepared = self.prepare_shared_reading(target, hash)?;
        let typed_parent = self.open[&target.workspace]
            .repo
            .capture_activation_document(target.resource)?;
        Ok(PreparedSharedReadingJob {
            typed_parent,
            prepared,
            basis: expected.clone(),
        })
    }

    /// Recheck the original actor/cuts just before handing verified bytes to the worker.
    pub fn authorize_shared_reading_job(&mut self, job: &SharedReadingJob) -> Result<()> {
        self.reading_writer(job)?;
        self.with_original_local_read(&job.permit, |repo, catalog, basis, observation| {
            repo.publish_local_attachment_interest(
                basis,
                &job.check.parent,
                Some(job.check.size),
                &mut || catalog.publish_local_read(observation, &mut || Ok(())),
            )
        })
    }

    fn reading_writer(&mut self, job: &SharedReadingJob) -> Result<shared_local::Admitted> {
        self.refresh_local_read_publication(&job.permit)?;
        let workspace = job.check.basis.workspace;
        let admitted = self
            .ensure_member_open(workspace, shared_local::Access::Write)?
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        if admitted.publication_basis(workspace) != job.check.basis
            || admitted.governance_version != job.check.parent.governance_version
            || self.open[&workspace]
                .manifest
                .is_trashed(job.check.parent.descriptor.resource)
        {
            return Err(Error::bare(Code::Forbidden));
        }
        Ok(admitted)
    }

    /// A bounded OCR batch from the daemon's existing worker. Creating the hidden
    /// leaf and writing its first words is one Manifest transaction.
    pub fn commit_shared_reading_job(
        &mut self,
        job: &mut SharedReadingJob,
        delta: Vec<u8>,
        version_vector: Vec<u8>,
        frontiers: Vec<u8>,
        at: Timestamp,
    ) -> Result<(DocumentId, DocumentId)> {
        use crate::ports::{UpdateBatch, UpdateOrigin};
        use crate::shared_local::{InitialContent, LocalCommit, LocalCommitted, NewDocument};
        let admitted = self.reading_writer(job)?;
        let workspace = job.check.basis.workspace;
        let parent = job.check.parent.descriptor.resource;
        let leaf = job.leaf;
        let manifest = job.check.parent.manifest_cut.resource;
        let origin = shared_local::local_origin(&admitted, &UpdateOrigin::Store)?;
        if job.check.leaf.is_none() {
            let new = NewDocument {
                id: leaf,
                initial: Some(InitialContent {
                    bytes: delta,
                    version_vector,
                    frontiers,
                    origin,
                }),
                creation: None,
                attachment: None,
            };
            self.edit_local_manifest(
                workspace,
                at,
                |manifest| {
                    manifest.add_document_at(
                        leaf,
                        "",
                        crate::shared_blobs::READING_KIND,
                        Some(parent),
                        None,
                    )
                },
                Some(new),
                Some(&job.check),
            )?;
            job.check.parent.manifest_cut =
                self.open[&workspace].repo.attachment_position(manifest)?;
        } else {
            let batch = UpdateBatch {
                document: leaf,
                updates: vec![delta],
                version_vector,
                frontiers,
                received_at: at,
                origins: vec![origin],
            };
            let catalog = &self.catalog;
            let open = self
                .open
                .get_mut(&workspace)
                .ok_or_else(|| Error::bare(Code::Forbidden))?;
            let commit = LocalCommit {
                publication: None,
                kind: ResourceKind::Content,
                receipt: open
                    .shared
                    .as_ref()
                    .ok_or_else(|| Error::bare(Code::Forbidden))?,
                governance_version: admitted.governance_version.clone(),
                batch: &batch,
                descriptors: Vec::new(),
                create: None,
                reading: Some(&job.check),
            };
            let mut recheck = || shared_local::owned_elsewhere(catalog, workspace, &[leaf]);
            let done = shared_local::commit_admitted(
                &admitted,
                workspace,
                &mut open.repo,
                &commit,
                &mut recheck,
            )?;
            if !matches!(done, LocalCommitted::Committed(_)) {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
            open.documents.remove(&leaf);
            open.windows.remove(&leaf);
        }
        job.check.leaf = Some(self.open[&workspace].repo.attachment_position(leaf)?);
        Ok((manifest, leaf))
    }
}
