// SPDX-License-Identifier: MPL-2.0

use super::collaboration::activation_lifecycle;
use super::*;
use crate::collaboration::{ActivationBasis, ActivationReceipt, Authority, ResourceKind};
use crate::shared_blobs::{ActivationStart, CapturedDocument, SealedActivation};

impl<C: Catalog, B: Backend> Store<C, B> {
    /// Which references this workspace would be unable to read after sharing.
    /// Require the workspace association before checking the object store used
    /// by shared reads. A legacy file counts as absent until a private read
    /// promotes it; this observation never reads or promotes its bytes.
    pub fn absent_private_blobs(
        &mut self,
        workspace: WorkspaceId,
        hashes: Vec<BlobHash>,
    ) -> Result<Vec<BlobHash>> {
        self.ensure_open(workspace)
            .map_err(|error| self.refused_if_shared(workspace, Refused::Blobs, error))?;
        Ok(hashes
            .into_iter()
            .filter(|hash| {
                let associated = self.open[&workspace]
                    .repo
                    .blob(hash)
                    .is_ok_and(|row| row.is_some());
                !associated || !self.object_present(hash).unwrap_or(false)
            })
            .collect())
    }

    /// App-facing local read only. The host must take `local_client`; request
    /// fields supply target/hash/range, never an Actor or authority context.
    pub fn prepare_local_shared_blob(
        &mut self,
        workspace: WorkspaceId,
        resource: DocumentId,
        hash: BlobHash,
        request: crate::shared_blobs::BlobRequest,
    ) -> Result<crate::shared_blobs::PreparedLocalBlobRead> {
        use crate::scoped_content::{AccessFence, Carrier, Ceiling, Context, Target};
        let permit = self.prepare_local_read_publication(workspace, resource)?;
        let admitted = self
            .ensure_member_open(workspace, shared_local::Access::Read)?
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        let target = Target {
            workspace,
            resource,
            genesis: admitted.genesis,
        };
        let context = Context {
            target,
            actor: admitted.actor,
            generation: admitted.generation,
            ceiling: Ceiling::Read,
            carrier: Carrier::Store {},
            fence: AccessFence::default(),
        };
        let read =
            self.prepare_shared_blob(target, context, hash, request, admitted.authority.as_ref())?;
        permit.matches_blob(&read.check, &read.context)?;
        Ok(crate::shared_blobs::PreparedLocalBlobRead { permit, read })
    }

    /// One original local read gate and one combined workspace writer. All
    /// observations, including object absence/read errors, stay behind it.
    pub fn publish_local_shared_blob<T>(
        &mut self,
        prepared: crate::shared_blobs::PreparedLocalBlobPublication,
        publish: impl FnOnce(Result<crate::shared_blobs::BlobValue>) -> Result<T>,
    ) -> Result<T> {
        let permit = prepared.permit;
        let read = prepared.read;
        permit.matches_blob(&read.check, &read.context)?;
        // Worker-only original-basis refresh, never fresh admission for these
        // bytes. Routine unrelated catalog DML need not force range retries.
        self.refresh_local_read_publication(&permit)?;
        let mut value = Some(read.value);
        let mut publish = Some(publish);
        let mut result = None;
        read.context.fence.with_current(|| {
            self.publish_local_blob_checked(&permit, &read.check, &mut || {
                result = Some(publish
                    .take()
                    .ok_or_else(|| Error::bare(Code::Internal))?(
                    value.take().ok_or_else(|| Error::bare(Code::Internal))?,
                )?);
                Ok(())
            })
        })?;
        result.ok_or_else(|| Error::bare(Code::Internal))
    }

    pub fn prepare_shared_blob(
        &mut self,
        target: crate::scoped_content::Target,
        context: crate::scoped_content::Context,
        hash: BlobHash,
        request: crate::shared_blobs::BlobRequest,
        authority: &dyn Authority,
    ) -> Result<crate::shared_blobs::PreparedBlobRead> {
        use crate::shared_blobs::*;
        canonical_hash(hash.as_str())?;
        request.validate()?;
        let (descriptor, governance, governance_version) =
            self.scoped_content_basis(target, &context, authority, false)?;
        let receipt = self.open[&target.workspace]
            .repo
            .shared_activation()?
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        let commitment = receipt
            .genesis
            .body
            .initial_attachments
            .as_ref()
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        let open = &self.open[&target.workspace];
        let manifest_cut = open.repo.attachment_position(open.manifest_id)?;
        if manifest_cut.version.version()? != open.manifest.version() {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let application_kind = open
            .manifest
            .kind_of(target.resource)
            .or_else(|| {
                open.manifest
                    .entries()
                    .iter()
                    .any(|entry| entry.note == Some(target.resource))
                    .then(|| "note".to_owned())
            })
            .filter(|kind| crate::bootstrap::is_shared_kind(kind))
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        let check = BlobCheck {
            descriptor,
            governance,
            governance_version,
            seal: commitment.digest,
            manifest_cut,
            reference_cut: open.repo.attachment_position(target.resource)?,
            hash,
        };
        open.repo.check_shared_blob(&check)?;
        let references = match self.attachment_references.lookup(&check, &application_kind) {
            Some(names) => ReferenceInput::Cached(names),
            None => {
                ReferenceInput::Capture(open.repo.capture_activation_document(target.resource)?)
            }
        };
        Ok(PreparedBlobRead {
            check,
            context,
            request,
            references,
            cache: self.attachment_references.clone(),
            application_kind,
        })
    }

    pub fn publish_shared_blob<T>(
        &mut self,
        prepared: crate::shared_blobs::PreparedBlobPublication,
        authority: &dyn Authority,
        publish: impl FnOnce(crate::shared_blobs::BlobValue) -> Result<T>,
    ) -> Result<T> {
        let check = prepared.check;
        let context = prepared.context;
        let target = crate::scoped_content::Target {
            workspace: check.descriptor.workspace,
            resource: check.descriptor.resource,
            genesis: check.descriptor.genesis,
        };
        let mut value = Some(prepared.value);
        let mut publish = Some(publish);
        let mut result = None;
        context.fence.with_current(|| {
            authority.with_current(target.workspace, &context.actor, &mut || {
                context.check_target(target)?;
                authority.check_current(target.workspace, &context.actor)?;
                self.workspace(target.workspace)?;
                self.open
                    .get_mut(&target.workspace)
                    .ok_or_else(|| Error::bare(Code::Forbidden))?
                    .repo
                    .publish_shared_blob(&check, &mut || {
                        result = Some(publish
                            .take()
                            .ok_or_else(|| Error::bare(Code::Internal))?(
                            value.take().ok_or_else(|| Error::bare(Code::Internal))??,
                        )?);
                        Ok(())
                    })
            })
        })?;
        result.ok_or_else(|| Error::bare(Code::Internal))
    }
    /// Capture manifest input, never a caller-provided reference set. Subsequent
    /// reconstruction/extraction happens outside Store, one Content resource at
    /// a time, and every captured position is compared at the final transaction.
    pub fn begin_sealed_activation(
        &mut self,
        basis: ActivationBasis,
        request: [u8; 16],
        governance: DocumentId,
        authority: &dyn Authority,
        at: Timestamp,
    ) -> Result<ActivationStart> {
        let evidence = self.workspace_activation_evidence(basis.workspace)?;
        authority.check_sealed_activation(&basis, &evidence)?;
        authority.check_current(basis.workspace, &basis.actor)?;
        self.workspace(basis.workspace)?;
        self.ensure_open(basis.workspace)?;
        let pending: Vec<_> = self.open[&basis.workspace]
            .windows
            .keys()
            .copied()
            .collect();
        for document in pending {
            self.flush(basis.workspace, document, at)?;
        }
        let lifecycle = activation_lifecycle(&self.catalog, basis.workspace, self.peer_id)?;
        let open = &self.open[&basis.workspace];
        if open.repo.shared_activation()?.is_some() {
            return Err(Error::bare(Code::Forbidden));
        }
        if governance == open.manifest_id || open.repo.document(governance)?.is_some() {
            return Err(Error::bare(Code::DocumentExists));
        }
        let manifest = open.repo.capture_activation_document(open.manifest_id)?;
        Ok(ActivationStart {
            basis,
            request,
            governance,
            peer: self.peer_id,
            manifest,
            at,
            lifecycle,
        })
    }

    pub fn capture_sealed_content(
        &mut self,
        basis: &ActivationBasis,
        document: DocumentId,
        authority: &dyn Authority,
    ) -> Result<CapturedDocument> {
        let evidence = self.workspace_activation_evidence(basis.workspace)?;
        authority.check_sealed_activation(basis, &evidence)?;
        authority.check_current(basis.workspace, &basis.actor)?;
        self.workspace(basis.workspace)?;
        self.ensure_open(basis.workspace)?;
        let open = &self.open[&basis.workspace];
        if open.repo.shared_activation()?.is_some()
            || !open
                .manifest
                .entries()
                .iter()
                .any(|entry| entry.id == document || entry.note == Some(document))
        {
            return Err(Error::bare(Code::Forbidden));
        }
        open.repo.capture_activation_document(document)
    }

    /// Capture bounded association candidates for the original private activation.
    pub fn capture_initial_attachment_sources(
        &mut self,
        basis: &ActivationBasis,
        hashes: &[BlobHash],
        authority: &dyn Authority,
    ) -> Result<crate::shared_blobs::InitialAttachmentSources> {
        if hashes.len() > 32 {
            return Err(Error::bare(Code::InvalidRequest));
        }
        let evidence = self.workspace_activation_evidence(basis.workspace)?;
        authority.check_sealed_activation(basis, &evidence)?;
        authority.check_current(basis.workspace, &basis.actor)?;
        self.ensure_open(basis.workspace)?;
        let repo = &self.open[&basis.workspace].repo;
        if repo.shared_activation()?.is_some() {
            return Err(Error::bare(Code::Forbidden));
        }
        let mut associated = Vec::new();
        for hash in hashes {
            if let Some(blob) = repo.blob(hash)? {
                associated.push((hash.clone(), blob.size));
            }
        }
        Ok(crate::shared_blobs::InitialAttachmentSources {
            basis: basis.clone(),
            associated,
        })
    }

    /// **One document of a private workspace, as durably stored**, for the
    /// count the Share panel shows before sharing: which pictures and files
    /// the workspace names whose bytes are not on this device. The same read
    /// [`capture_sealed_content`](Self::capture_sealed_content) takes, so the
    /// references extracted from it are the ones sharing would seal; without
    /// an activation basis, because nothing is being sealed.
    ///
    /// Trusted host composition only: no route hands its content out. Never
    /// for a shared workspace (refused as blobs are), and only for a document
    /// the workspace's manifest lists, as itself or as a file's note.
    pub fn capture_private_content(
        &mut self,
        workspace: WorkspaceId,
        document: DocumentId,
    ) -> Result<CapturedDocument> {
        self.ensure_open(workspace)
            .map_err(|error| self.refused_if_shared(workspace, Refused::Blobs, error))?;
        let open = &self.open[&workspace];
        if open.shared.is_some() || open.repo.shared_activation()?.is_some() {
            return Err(Refused::Blobs.error());
        }
        if !open
            .manifest
            .entries()
            .iter()
            .any(|entry| entry.id == document || entry.note == Some(document))
        {
            return Err(Error::bare(Code::Forbidden));
        }
        open.repo.capture_activation_document(document)
    }

    pub fn commit_sealed_activation(
        &mut self,
        prepared: &SealedActivation,
        authority: &dyn Authority,
    ) -> Result<ActivationReceipt> {
        let commit = &prepared.commit;
        let basis = &commit.receipt.genesis.body.basis;
        let workspace = basis.workspace;
        // Ensure only repository access is needed under the final fence.
        self.workspace(workspace)?;
        let sealed = commit
            .sealed
            .as_ref()
            .ok_or_else(|| Error::bare(Code::InvalidRequest))?;
        self.open_workspace_state_with_sealed_retry(
            workspace,
            false,
            Some((&commit.receipt, sealed)),
        )?;
        if let Some(existing) = self.open[&workspace].repo.shared_activation()? {
            if existing != commit.receipt {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
            // Immutable seal/grant set validation is outside the final fence.
            self.open[&workspace]
                .repo
                .validate_attachment_seal(&existing, commit.sealed.as_ref())?;
        }
        let mut result = None;
        authority.with_current(workspace, &basis.actor, &mut || {
            // Read again inside the fence: a move since the begin refuses.
            let evidence = self.workspace_activation_evidence(workspace)?;
            authority.check_sealed_activation(basis, &evidence)?;
            authority.check_current(workspace, &basis.actor)?;
            self.workspace(workspace)?;
            if activation_lifecycle(&self.catalog, workspace, self.peer_id)? != prepared.lifecycle
                || self.open[&workspace]
                    .windows
                    .values()
                    .any(|window| !window.is_empty())
            {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
            for descriptor in &commit.descriptors {
                if descriptor.kind == ResourceKind::Content
                    && self
                        .catalog
                        .locate(descriptor.resource)?
                        .is_some_and(|owner| owner != workspace)
                {
                    return Err(Error::bare(Code::Forbidden));
                }
            }
            let catalog = &self.catalog;
            let peer = self.peer_id;
            result = Some(
                self.open
                    .get_mut(&workspace)
                    .expect("opened")
                    .repo
                    .activate_shared(commit, &mut || {
                        if activation_lifecycle(catalog, workspace, peer)? != prepared.lifecycle {
                            return Err(Error::bare(Code::IdempotencyConflict));
                        }
                        for seed in sealed.reading_seeds() {
                            if catalog
                                .locate(seed.batch().document)?
                                .is_some_and(|owner| owner != workspace)
                            {
                                return Err(Error::bare(Code::DocumentExists));
                            }
                        }
                        Ok(())
                    })?,
            );
            Ok(())
        })?;
        // The initial appearance is unchanged from the captured private state.
        // Ordinary reopen derives/reconciles signed governance when needed.
        self.open.remove(&workspace);
        result.ok_or_else(|| Error::bare(Code::Internal))
    }
}
