// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::scoped_content::{AccessFence, Carrier, Ceiling, Context, Target};
use crate::shared_blobs::{
    AttachmentFileIntent, AttachmentUploadPlan, AttachmentWriteCheck, FileCreation,
    PreparedAttachmentUpload, SuppliedAttachmentFile, VerifiedAttachmentFile,
    VerifiedAttachmentUpload,
};

impl<C: Catalog, B: Backend> Store<C, B> {
    pub fn prepare_local_attachment_file(
        &mut self,
        workspace: WorkspaceId,
        genesis: FactId,
        intent: AttachmentFileIntent,
        expected: Option<&crate::local_pending::LocalPublicationBasisV1>,
    ) -> Result<AttachmentUploadPlan<B::Blobs>> {
        if intent.name.trim().is_empty()
            || intent.name.len() > 4096
            || intent.mime.is_empty()
            || intent.mime.len() > 1024
            || intent.idempotency_key.is_empty()
            || intent.idempotency_key.len() > 128
        {
            return Err(Error::bare(Code::InvalidRequest));
        }
        let admitted = self
            .ensure_member_open(workspace, shared_local::Access::Write)?
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        if admitted.genesis != genesis
            || expected.is_some_and(|basis| basis != &admitted.publication_basis(workspace))
        {
            return Err(Error::bare(Code::Forbidden));
        }
        let resource = self.open[&workspace].manifest_id;
        let permit = self.prepare_local_read_publication(workspace, resource)?;
        let target = Target {
            workspace,
            resource,
            genesis,
        };
        let context = Context {
            target,
            actor: admitted.actor,
            generation: admitted.generation,
            ceiling: Ceiling::Write,
            carrier: Carrier::Store {},
            fence: AccessFence::default(),
        };
        let (descriptor, governance, governance_version) = self.scoped_basis(
            target,
            &context,
            admitted.authority.as_ref(),
            true,
            ResourceKind::Manifest,
        )?;
        let open = &self.open[&workspace];
        let manifest_cut = open.repo.attachment_position(resource)?;
        if manifest_cut.version.version()? != open.manifest.version() {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        Ok(AttachmentUploadPlan {
            prepared: PreparedAttachmentUpload {
                permit,
                context,
                check: AttachmentWriteCheck {
                    descriptor,
                    governance,
                    governance_version,
                    manifest_cut,
                },
                file: Some(FileCreation {
                    document: DocumentId::new(),
                    intent,
                }),
            },
            objects: self.backend.objects()?,
        })
    }

    pub fn commit_local_attachment_file(
        &mut self,
        file: VerifiedAttachmentFile,
        at: Timestamp,
    ) -> Result<SuppliedAttachmentFile> {
        let VerifiedAttachmentFile {
            upload,
            initial,
            validation,
        } = file;
        let VerifiedAttachmentUpload {
            prepared,
            hash,
            size,
            materialized,
        } = upload;
        let PreparedAttachmentUpload {
            permit,
            context,
            check,
            file: Some(file),
        } = prepared
        else {
            return Err(Error::bare(Code::Forbidden));
        };
        let target = context.target;
        let admitted = self.confirm_attachment_writer(&context, &check)?;
        self.refresh_local_read_publication(&permit)?;
        let intent = file.intent;
        let fingerprint = serde_json::to_vec(&(
            &intent.name,
            &intent.mime,
            intent.parent,
            intent.index,
            hash.as_str(),
            size,
        ))
        .map_err(|_| Error::bare(Code::Internal))?;
        let blob = Blob {
            hash,
            size,
            mime: intent.mime,
            filename: Some(intent.name.clone()),
            created_at: at,
            attributes: Default::default(),
        };
        let attachment = crate::shared_local::NewFileAttachment {
            blob: blob.clone(),
            manifest_cut: check.manifest_cut,
            actor: context.actor.clone(),
            generation: context.generation,
            genesis: target.genesis,
            governance_version: check.governance_version,
        };
        let creation = self.create_local_seeded(
            target.workspace,
            admitted,
            &intent.name,
            "file",
            intent.parent,
            intent.index,
            crate::shared_local::CreationRecord {
                scope: format!("shared-file-v1:{}", context.actor.profile.to_storage()),
                key: intent.idempotency_key,
                request_hash: blake3::hash(&fingerprint).to_hex().to_string(),
                expires_before: Timestamp::from_millis(
                    at.millis().saturating_sub(7 * 24 * 60 * 60 * 1000),
                ),
            },
            file.document,
            false,
            validation,
            initial,
            None,
            Some(attachment),
            at,
        )?;
        let became_available = !creation.replayed || materialized;
        Ok(SuppliedAttachmentFile {
            workspace: target.workspace,
            creation,
            blob,
            genesis: target.genesis,
            became_available,
        })
    }
}
