// SPDX-License-Identifier: MPL-2.0

use super::{BlobCheck, PreparedBlobRead, ReferenceExtractor};
use crate::ports::{BLOB_UPLOAD_BODY_LIMIT, PendingBlobUpload};
use crate::scoped_content::Context;
use crate::{Code, Error, Result};

/// Keeps the original authenticated peer context alongside the complete-byte
/// check. No public constructor accepts a claimed completion hash or size.
pub struct AttachmentReceive {
    check: BlobCheck,
    context: Context,
    size: u64,
    written: u64,
    hash: blake3::Hasher,
    stage: Box<dyn PendingBlobUpload>,
}

pub struct ReceivedAttachment {
    pub(crate) check: BlobCheck,
    pub(crate) context: Context,
    pub(crate) size: u64,
}

pub struct PreparedAttachmentReceive(pub(crate) PreparedBlobRead);

pub struct CheckedAttachmentInterest {
    pub(crate) check: BlobCheck,
    pub(crate) context: Context,
    pub(crate) kind: String,
}

impl PreparedAttachmentReceive {
    pub fn check_interest(
        self,
        extractor: &dyn ReferenceExtractor,
    ) -> Result<CheckedAttachmentInterest> {
        let Self(prepared) = self;
        PreparedBlobRead::audit(
            prepared.references,
            &prepared.cache,
            &prepared.check,
            &prepared.application_kind,
            extractor,
        )?;
        Ok(CheckedAttachmentInterest {
            check: prepared.check,
            context: prepared.context,
            kind: prepared.application_kind,
        })
    }

    pub fn start_attachment_receive(
        self,
        expected_size: u64,
        stage: Box<dyn PendingBlobUpload>,
        extractor: &dyn ReferenceExtractor,
    ) -> Result<AttachmentReceive> {
        if expected_size > BLOB_UPLOAD_BODY_LIMIT {
            return Err(Error::bare(Code::PayloadTooLarge));
        }
        let Self(prepared) = self;
        PreparedBlobRead::audit(
            prepared.references,
            &prepared.cache,
            &prepared.check,
            &prepared.application_kind,
            extractor,
        )?;
        Ok(AttachmentReceive {
            check: prepared.check,
            context: prepared.context,
            size: expected_size,
            written: 0,
            hash: blake3::Hasher::new(),
            stage,
        })
    }

    /// Re-audit the content while retaining the original membership permit.
    pub fn refresh_received_reference(
        self,
        receipt: &mut ReceivedAttachment,
        extractor: &dyn ReferenceExtractor,
    ) -> Result<()> {
        let Self(prepared) = self;
        if prepared.check.descriptor != receipt.check.descriptor
            || prepared.check.hash != receipt.check.hash
            || prepared.check.governance_version != receipt.check.governance_version
            || prepared.context.actor != receipt.context.actor
            || prepared.context.generation != receipt.context.generation
        {
            return Err(Error::bare(Code::Forbidden));
        }
        PreparedBlobRead::audit(
            prepared.references,
            &prepared.cache,
            &prepared.check,
            &prepared.application_kind,
            extractor,
        )?;
        receipt.check = prepared.check;
        Ok(())
    }
}

impl AttachmentReceive {
    pub fn write(mut self, offset: u64, bytes: &[u8]) -> Result<Self> {
        let next = offset
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| Error::bare(Code::InvalidRequest))?;
        if offset != self.written || bytes.is_empty() || next > self.size {
            return Err(Error::bare(Code::InvalidRequest));
        }
        self.stage.write_chunk(bytes)?;
        self.hash.update(bytes);
        self.written = next;
        Ok(self)
    }

    pub fn finish(self) -> Result<ReceivedAttachment> {
        if self.written != self.size
            || self.hash.finalize().to_hex().as_str() != self.check.hash.digest()
        {
            return Err(Error::bare(Code::BlobChecksumMismatch));
        }
        let complete = self.stage.finish()?;
        if complete.hash != self.check.hash || complete.size != self.size {
            return Err(Error::bare(Code::BlobChecksumMismatch));
        }
        Ok(ReceivedAttachment {
            check: self.check,
            context: self.context,
            size: self.size,
        })
    }
}

#[cfg(test)]
mod tests;
