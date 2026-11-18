// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::scoped_content::Target;
use crate::service::LocalReadPublication;
use crate::shared_blobs::{
    AttachmentReferenceCache, BlobCheck, BlobRequest, ObjectReader, PreparedBlobRead,
    ReferenceExtractor, ReferenceInput, canonical_hash,
};
use std::sync::Arc;

/// An actorless read of the local bytes of one former-member copy.
pub struct PreparedOwnCopyBlob {
    blob: OwnCopyBlob,
    references: ReferenceInput,
    cache: AttachmentReferenceCache,
    kind: String,
}

/// Audited local-only authority. The original member/placement and durable
/// document cuts hold for an entire range/stream. This cannot start Attach.
#[derive(Clone)]
pub struct OwnCopyBlob {
    permit: LocalReadPublication,
    check: Arc<BlobCheck>,
    metadata: Arc<Blob>,
}

impl PreparedOwnCopyBlob {
    pub fn check(self, extractor: &dyn ReferenceExtractor) -> Result<OwnCopyBlob> {
        PreparedBlobRead::audit(
            self.references,
            &self.cache,
            &self.blob.check,
            &self.kind,
            extractor,
        )?;
        Ok(self.blob)
    }
}

impl OwnCopyBlob {
    pub(super) fn check(&self) -> &BlobCheck {
        &self.check
    }

    pub fn metadata(&self) -> &Blob {
        &self.metadata
    }

    pub fn read_range(
        &self,
        objects: &dyn ObjectReader,
        offset: u64,
        length: usize,
    ) -> Result<Option<Vec<u8>>> {
        BlobRequest::Range { offset, length }.validate()?;
        if !objects.has(&self.check.hash)? {
            return Ok(None);
        }
        if offset > self.metadata.size {
            return Ok(Some(Vec::new()));
        }
        let length = (self.metadata.size - offset).min(length as u64) as usize;
        if length == 0 {
            return Ok(Some(Vec::new()));
        }
        match objects.read_range(&self.check.hash, offset, length) {
            Ok(bytes) if bytes.len() == length => Ok(Some(bytes)),
            Ok(_) => Err(Error::bare(Code::BlobChecksumMismatch)),
            Err(error) if error.code() == Code::BlobNotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    pub fn eof(&self, objects: &dyn ObjectReader) -> Result<bool> {
        Ok(objects
            .read_range(&self.check.hash, self.metadata.size, 1)?
            .is_empty())
    }

    pub fn verify_complete(
        &self,
        objects: &dyn ObjectReader,
        current: impl FnMut() -> Result<()>,
    ) -> Result<bool> {
        crate::shared_blobs::verify_complete_while(
            objects,
            &self.check.hash,
            self.metadata.size,
            current,
        )
    }
}

impl<C: Catalog, B: Backend> Store<C, B> {
    pub fn prepare_own_copy_blob(
        &mut self,
        target: Target,
        hash: BlobHash,
        expected: Option<&crate::local_read_publication::OwnCopyBasisV1>,
    ) -> Result<PreparedOwnCopyBlob> {
        canonical_hash(hash.as_str())?;
        let permit =
            self.prepare_bound_own_copy_read(target.workspace, target.resource, expected)?;
        let shared = permit
            .repository_basis()
            .shared
            .as_ref()
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        if shared.genesis != target.genesis || shared.descriptor.kind != ResourceKind::Content {
            return Err(Error::bare(Code::Forbidden));
        }
        let open = &self.open[&target.workspace];
        let manifest_cut = open.repo.attachment_position(open.manifest_id)?;
        if manifest_cut.version.version()? != open.manifest.version() {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let kind = self.attachment_application_kind(target.workspace, target.resource)?;
        let check = BlobCheck {
            descriptor: shared.descriptor.clone(),
            governance: shared.governance,
            governance_version: loro::VersionVector::decode(&shared.governance_version)
                .map_err(|_| Error::bare(Code::CorruptState))?,
            reference_cut: open.repo.attachment_position(target.resource)?,
            manifest_cut,
            hash,
        };
        open.repo.check_shared_blob(&check)?;
        let size = open.repo.shared_attachment_size(&check)?;
        if size > crate::ports::BLOB_UPLOAD_BODY_LIMIT {
            return Err(Error::bare(Code::PayloadTooLarge));
        }
        let metadata = open
            .repo
            .blob(&check.hash)?
            .filter(|metadata| metadata.size == size)
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        let references = match self.attachment_references.lookup(&check, &kind) {
            Some(names) => ReferenceInput::Cached(names),
            None => {
                ReferenceInput::Capture(open.repo.capture_activation_document(target.resource)?)
            }
        };
        Ok(PreparedOwnCopyBlob {
            blob: OwnCopyBlob {
                permit,
                check: Arc::new(check),
                metadata: Arc::new(metadata),
            },
            references,
            kind,
            cache: self.attachment_references.clone(),
        })
    }

    /// Range, body part, or complete EOF. This is the original former-copy
    /// permit, and the repository rechecks the exact local proof in its slot.
    pub fn publish_own_copy_blob(
        &mut self,
        blob: &OwnCopyBlob,
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.refresh_local_read_publication(&blob.permit)?;
        self.publish_local_blob_checked(&blob.permit, &blob.check, publish)
    }
}
