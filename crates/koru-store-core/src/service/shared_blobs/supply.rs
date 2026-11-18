// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::scoped_content::{AccessFence, Carrier, Ceiling, Context, Target};
use crate::shared_blobs::{
    AttachmentUploadPlan, AttachmentWriteCheck, PreparedAttachmentUpload, SuppliedAttachment,
    SuppliedFrom, VerifiedAttachmentUpload,
};

impl<C: Catalog, B: Backend> Store<C, B> {
    /// Obtain the writer gate before opening any shared upload stage.
    pub fn prepare_local_attachment_upload(
        &mut self,
        target: Target,
    ) -> Result<AttachmentUploadPlan<B::Blobs>> {
        let permit = self.prepare_local_read_publication(target.workspace, target.resource)?;
        let admitted = self
            .ensure_member_open(target.workspace, shared_local::Access::Write)?
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        if admitted.genesis != target.genesis {
            return Err(Error::bare(Code::Forbidden));
        }
        let context = Context {
            target,
            actor: admitted.actor,
            generation: admitted.generation,
            ceiling: Ceiling::Write,
            carrier: Carrier::Store {},
            fence: AccessFence::default(),
        };
        let (descriptor, governance, governance_version) =
            self.scoped_content_basis(target, &context, admitted.authority.as_ref(), true)?;
        let open = &self.open[&target.workspace];
        let manifest_cut = open.repo.attachment_position(open.manifest_id)?;
        if manifest_cut.version.version()? != open.manifest.version() {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        self.attachment_application_kind(target)?;
        Ok(AttachmentUploadPlan {
            prepared: PreparedAttachmentUpload {
                permit,
                check: AttachmentWriteCheck {
                    descriptor,
                    governance,
                    governance_version,
                    manifest_cut,
                },
                context,
            },
            objects: self.backend.objects()?,
        })
    }

    /// Publish the association and verified local completion before returning
    /// the hash the application can put in its target document.
    pub fn commit_local_attachment_upload(
        &mut self,
        receipt: VerifiedAttachmentUpload,
        mime: &str,
        filename: Option<&str>,
        at: Timestamp,
    ) -> Result<SuppliedAttachment> {
        let VerifiedAttachmentUpload {
            prepared,
            hash,
            size,
            materialized,
        } = receipt;
        let PreparedAttachmentUpload {
            permit,
            check,
            context,
        } = prepared;
        let target = context.target;
        let admitted = self
            .ensure_member_open(target.workspace, shared_local::Access::Write)?
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        if admitted.actor != context.actor
            || admitted.generation != context.generation
            || admitted.genesis != target.genesis
            || admitted.governance_version != check.governance_version
        {
            return Err(Error::bare(Code::Forbidden));
        }
        self.refresh_local_read_publication(&permit)?;
        let blob = Blob {
            hash,
            size,
            mime: mime.to_owned(),
            filename: filename.map(str::to_owned),
            created_at: at,
            attributes: Default::default(),
        };
        let mut inserted = None;
        context.fence.with_current(|| {
            admitted
                .authority
                .with_current(target.workspace, &context.actor, &mut || {
                    inserted = Some(self.with_original_local_read(
                        &permit,
                        |repo, catalog, local, observation| {
                            repo.commit_supplied_attachment(
                                local,
                                &check,
                                &blob,
                                SuppliedFrom::Upload,
                                &mut |commit| {
                                    catalog.publish_local_read(observation, &mut || {
                                        admitted
                                            .authority
                                            .check_current(target.workspace, &context.actor)?;
                                        commit()
                                    })
                                },
                            )
                        },
                    )?);
                    Ok(())
                })
        })?;
        Ok(SuppliedAttachment {
            workspace: target.workspace,
            blob,
            became_available: inserted.ok_or_else(|| Error::bare(Code::Internal))? || materialized,
        })
    }
}
