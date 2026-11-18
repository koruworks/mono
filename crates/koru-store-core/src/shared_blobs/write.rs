// SPDX-License-Identifier: MPL-2.0

use super::StorageCut;
use crate::collaboration::ResourceDescriptor;
use crate::ports::{BLOB_UPLOAD_BODY_LIMIT, BlobStore, PendingBlobUpload};
use crate::scoped_content::Context;
use crate::service::LocalReadPublication;
use crate::{Blob, BlobHash, Code, DocumentId, Error, Result};
use loro::VersionVector;

/// Repository compare-and-swap for a writer supplying an attachment. The
/// target need not name the new hash yet. Authority and the listed kind
/// still come from the original durable Manifest and governance cut.
pub struct AttachmentWriteCheck {
    pub descriptor: ResourceDescriptor,
    pub governance: DocumentId,
    pub governance_version: VersionVector,
    pub manifest_cut: StorageCut,
}

#[derive(Clone, Copy)]
pub enum SuppliedFrom {
    Upload,
    Copy,
}

impl SuppliedFrom {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Upload => "uploaded",
            Self::Copy => "copied",
        }
    }
}

pub(crate) struct PreparedAttachmentUpload {
    pub(crate) permit: LocalReadPublication,
    pub(crate) check: AttachmentWriteCheck,
    pub(crate) context: Context,
}

/// Incremental, target-bound stage. The HTTP request cannot supply the
/// completion or relabel the target after streaming the body.
pub struct AttachmentUpload {
    prepared: PreparedAttachmentUpload,
    stage: Box<dyn PendingBlobUpload>,
    hasher: blake3::Hasher,
    size: u64,
    present: Box<dyn FnOnce(&BlobHash) -> Result<bool> + Send>,
}

pub struct VerifiedAttachmentUpload {
    pub(crate) prepared: PreparedAttachmentUpload,
    pub(crate) hash: BlobHash,
    pub(crate) size: u64,
    pub(crate) materialized: bool,
}

/// The Store gives the worker this backend-owned object handle. Only it can
/// create a stage whose completion is trusted by the attachment commit.
pub struct AttachmentUploadPlan<O> {
    pub(crate) prepared: PreparedAttachmentUpload,
    pub(crate) objects: O,
}

impl<O: BlobStore + Send + 'static> AttachmentUploadPlan<O> {
    pub fn start(self) -> Result<AttachmentUpload> {
        let stage = self.objects.begin_scoped_attachment_upload()?;
        Ok(AttachmentUpload {
            prepared: self.prepared,
            stage,
            hasher: blake3::Hasher::new(),
            size: 0,
            present: Box::new(move |hash| self.objects.has(hash)),
        })
    }
}

impl AttachmentUpload {
    pub fn write(mut self, bytes: &[u8]) -> Result<Self> {
        let size = self
            .size
            .checked_add(bytes.len() as u64)
            .filter(|size| *size <= BLOB_UPLOAD_BODY_LIMIT)
            .ok_or_else(|| Error::bare(Code::PayloadTooLarge))?;
        self.stage.write_chunk(bytes)?;
        self.hasher.update(bytes);
        self.size = size;
        Ok(self)
    }

    pub fn finish(self) -> Result<VerifiedAttachmentUpload> {
        let digest = self.hasher.finalize();
        let expected = BlobHash::from_digest(BlobHash::BLAKE3, digest.to_hex().as_str())?;
        let materialized = !(self.present)(&expected)?;
        let complete = self.stage.finish()?;
        if complete.size != self.size || complete.hash != expected {
            return Err(Error::bare(Code::BlobChecksumMismatch));
        }
        Ok(VerifiedAttachmentUpload {
            prepared: self.prepared,
            hash: complete.hash,
            size: complete.size,
            materialized,
        })
    }
}

pub struct SuppliedAttachment {
    pub target: crate::scoped_content::Target,
    pub blob: Blob,
    pub became_available: bool,
}
