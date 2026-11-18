// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::scoped_content::Target;
use crate::shared_blobs::{
    AttachmentCopyCheck, AttachmentCopyLocation, AttachmentCopyPlan, CopiedAttachment,
    CopyDestination, VerifiedAttachmentCopy, canonical_hash,
};

impl<C: Catalog, B: Backend> Store<C, B> {
    /// Capture both scopes before reading the canonical object. A private
    /// source declaration cannot make an installed shared workspace private.
    pub fn prepare_local_attachment_copy(
        &mut self,
        source: AttachmentCopyLocation,
        destination: AttachmentCopyLocation,
        hash: BlobHash,
        expected_target: Option<&crate::local_pending::LocalPublicationBasisV1>,
    ) -> Result<AttachmentCopyPlan<B::Blobs>> {
        canonical_hash(hash.as_str())?;
        if source.genesis.is_none() && destination.genesis.is_none() {
            return Err(Error::bare(Code::Forbidden));
        }
        let source_permit = self.prepare_copy_location(source)?;
        let (blob, kind, references, check) = {
            let open = &self.open[&source.workspace];
            let kind = self.attachment_application_kind(source.workspace, source.document)?;
            let manifest_cut = open.repo.attachment_position(open.manifest_id)?;
            if manifest_cut.version.version()? != open.manifest.version() {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
            let blob = open
                .repo
                .blob(&hash)?
                .ok_or_else(|| Error::bare(Code::Forbidden))?;
            if blob.size > crate::ports::BLOB_UPLOAD_BODY_LIMIT {
                return Err(Error::bare(Code::PayloadTooLarge));
            }
            let references = open.repo.capture_activation_document(source.document)?;
            let check = AttachmentCopyCheck {
                reference_cut: references.position().clone(),
                manifest_cut,
                hash,
                size: blob.size,
            };
            open.repo
                .check_attachment_copy_source(source_permit.repository_basis(), &check)?;
            (blob, kind, references, check)
        };
        let destination = match destination.genesis {
            Some(genesis) => CopyDestination::Shared(
                self.prepare_local_attachment_upload(
                    Target {
                        workspace: destination.workspace,
                        resource: destination.document,
                        genesis,
                    },
                    expected_target,
                )?
                .prepared,
            ),
            None if expected_target.is_none() => {
                CopyDestination::Private(self.prepare_copy_location(destination)?)
            }
            None => return Err(Error::bare(Code::Forbidden)),
        };
        Ok(AttachmentCopyPlan {
            source: source_permit,
            check,
            destination,
            blob,
            kind,
            references,
            objects: self.backend.objects()?,
        })
    }

    fn prepare_copy_location(
        &mut self,
        location: AttachmentCopyLocation,
    ) -> Result<crate::service::LocalReadPublication> {
        let permit = self.prepare_local_read_publication(location.workspace, location.document)?;
        if permit.is_own_copy()
            || permit
                .repository_basis()
                .shared
                .as_ref()
                .map(|basis| basis.genesis)
                != location.genesis
        {
            return Err(Error::bare(Code::Forbidden));
        }
        Ok(permit)
    }

    /// Source bytes were verified outside Store. Keep their current reference
    /// and both original local actors through the target association commit.
    pub fn commit_local_attachment_copy(
        &mut self,
        copy: VerifiedAttachmentCopy,
        at: Timestamp,
    ) -> Result<CopiedAttachment> {
        let VerifiedAttachmentCopy {
            source,
            check,
            destination,
            mut blob,
        } = copy;
        let (permit, writer, target) = match &destination {
            CopyDestination::Shared(prepared) => {
                self.confirm_attachment_writer(&prepared.context, &prepared.check)?;
                (
                    &prepared.permit,
                    Some(&prepared.check),
                    Some(prepared.context.target),
                )
            }
            CopyDestination::Private(permit) => (permit, None, None),
        };
        blob.created_at = at;
        blob.attributes.clear();
        let became_available = self.with_original_attachment_copy(
            &source,
            permit,
            &check,
            |repo, catalog, local, observation, same_repository, recheck| {
                repo.commit_attachment_copy(local, writer, same_repository, &blob, &mut |commit| {
                    catalog.publish_local_read(observation, &mut || {
                        recheck()?;
                        commit()
                    })
                })
            },
        )?;
        Ok(CopiedAttachment {
            target,
            blob,
            became_available,
        })
    }
}
