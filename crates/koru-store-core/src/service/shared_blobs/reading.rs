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
        let (parent, _) = self.prepare_local_attachment_interest(target, hash)?;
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
