// SPDX-License-Identifier: MPL-2.0

use super::{
    CapturedDocument, ObjectReader, PreparedAttachmentUpload, ReferenceExtractor, StorageCut,
};
use crate::collaboration::FactId;
use crate::ports::BlobStore;
use crate::service::LocalReadPublication;
use crate::{Blob, BlobHash, Code, DocumentId, Error, Result, WorkspaceId};

#[derive(Clone, Copy)]
pub struct AttachmentCopyLocation {
    pub workspace: WorkspaceId,
    pub document: DocumentId,
    pub genesis: Option<FactId>,
}

/// A durable source cut and the exact locally associated bytes it names.
pub struct AttachmentCopyCheck {
    pub reference_cut: StorageCut,
    pub manifest_cut: StorageCut,
    pub hash: BlobHash,
    pub size: u64,
}

pub(crate) enum CopyDestination {
    Shared(PreparedAttachmentUpload),
    Private(LocalReadPublication),
}

pub struct AttachmentCopyPlan<O> {
    pub(crate) source: LocalReadPublication,
    pub(crate) check: AttachmentCopyCheck,
    pub(crate) destination: CopyDestination,
    pub(crate) blob: Blob,
    pub(crate) kind: String,
    pub(crate) references: CapturedDocument,
    pub(crate) objects: O,
}

/// Only a complete source verification can produce the final copy value.
pub struct VerifiedAttachmentCopy {
    pub(crate) source: LocalReadPublication,
    pub(crate) check: AttachmentCopyCheck,
    pub(crate) destination: CopyDestination,
    pub(crate) blob: Blob,
}

struct CopyObjects<O>(O);
impl<O: BlobStore + Send + Sync> ObjectReader for CopyObjects<O> {
    fn has(&self, hash: &BlobHash) -> Result<bool> {
        self.0.has(hash)
    }
    fn read_range(&self, hash: &BlobHash, offset: u64, length: usize) -> Result<Vec<u8>> {
        self.0.read_range(hash, offset, length)
    }
}

impl<O: BlobStore + Send + Sync> AttachmentCopyPlan<O> {
    pub fn verify(self, extractor: &dyn ReferenceExtractor) -> Result<VerifiedAttachmentCopy> {
        let (cut, document) = self.references.decode()?;
        if cut != self.check.reference_cut
            || !extractor
                .extract(&self.kind, document)?
                .iter()
                .any(|hash| hash == self.blob.hash.as_str())
        {
            return Err(Error::bare(Code::Forbidden));
        }
        if !super::activation::verify_complete(
            &CopyObjects(self.objects),
            &self.blob.hash,
            self.blob.size,
        )? {
            return Err(Error::bare(Code::BlobChecksumMismatch));
        }
        Ok(VerifiedAttachmentCopy {
            source: self.source,
            check: self.check,
            destination: self.destination,
            blob: self.blob,
        })
    }
}

pub struct CopiedAttachment {
    pub target: Option<crate::scoped_content::Target>,
    pub blob: Blob,
    pub became_available: bool,
}
