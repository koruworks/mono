// SPDX-License-Identifier: MPL-2.0

use super::collaboration::activation_lifecycle;
use super::*;
use crate::collaboration::{ActivationBasis, ActivationReceipt, Authority, FactId, ResourceKind};
use crate::shared_blobs::{ActivationStart, CapturedDocument, SealedActivation};

mod copy;
mod file;
mod own_copy;
mod own_copy_bundle;
mod reading;
mod supply;

pub use own_copy::{OwnCopyBlob, PreparedOwnCopyBlob};
pub use own_copy_bundle::{OwnCopyExport, OwnCopyExportPiece};
pub use reading::{
    CheckedSharedReading, PreparedSharedReading, PreparedSharedReadingJob, ScopedReadingInput,
    SharedReadingJob,
};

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
        let permit = self.prepare_local_read_publication(workspace, resource)?;
        self.prepare_local_blob_under(&permit, workspace, resource, None, hash, request)
    }

    /// Every range and the terminal stream observation reuse the original
    /// read. Current content cuts may move, but the original authority cannot.
    pub fn prepare_original_local_shared_blob(
        &mut self,
        permit: &super::LocalReadPublication,
        target: crate::scoped_content::Target,
        hash: BlobHash,
        request: crate::shared_blobs::BlobRequest,
    ) -> Result<crate::shared_blobs::PreparedLocalBlobRead> {
        self.prepare_local_blob_under(
            permit,
            target.workspace,
            target.resource,
            Some(target.genesis),
            hash,
            request,
        )
    }

    fn prepare_local_blob_under(
        &mut self,
        permit: &super::LocalReadPublication,
        workspace: WorkspaceId,
        resource: DocumentId,
        genesis: Option<FactId>,
        hash: BlobHash,
        request: crate::shared_blobs::BlobRequest,
    ) -> Result<crate::shared_blobs::PreparedLocalBlobRead> {
        use crate::scoped_content::{AccessFence, Carrier, Ceiling, Context, Target};
        let admitted = self
            .ensure_member_open(workspace, shared_local::Access::Read)?
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        if genesis.is_some_and(|expected| expected != admitted.genesis) {
            return Err(Error::bare(Code::Forbidden));
        }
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
        Ok(crate::shared_blobs::PreparedLocalBlobRead {
            permit: permit.clone(),
            read,
        })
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
        self.prepare_attachment(target, context, hash, request, authority, false)
    }

    pub fn prepare_local_attachment_interest(
        &mut self,
        target: crate::scoped_content::Target,
        hash: BlobHash,
    ) -> Result<(crate::shared_blobs::PreparedAttachmentReceive, Option<u64>)> {
        use crate::scoped_content::{AccessFence, Carrier, Ceiling, Context};
        let admitted = self
            .ensure_member_open(target.workspace, shared_local::Access::Read)?
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        if admitted.genesis != target.genesis {
            return Err(Error::bare(Code::Forbidden));
        }
        let context = Context {
            target,
            actor: admitted.actor,
            generation: admitted.generation,
            ceiling: Ceiling::Read,
            carrier: Carrier::Store {},
            fence: AccessFence::default(),
        };
        let prepared =
            self.prepare_attachment_receive(target, context, hash, admitted.authority.as_ref())?;
        let local_size = match self.open[&target.workspace]
            .repo
            .shared_attachment_size(&prepared.0.check)
        {
            Ok(size) => Some(size),
            Err(error) if error.code() == Code::Forbidden => None,
            Err(error) => return Err(error),
        };
        Ok((prepared, local_size))
    }

    pub fn publish_local_attachment_interest<T>(
        &mut self,
        permit: &super::LocalReadPublication,
        checked: crate::shared_blobs::CheckedAttachmentInterest,
        available_size: Option<u64>,
        publish: impl FnOnce(String, Option<u64>) -> T,
    ) -> Result<T> {
        permit.matches_blob(&checked.check, &checked.context)?;
        self.refresh_local_read_publication(permit)?;
        let mut value = Some((publish, checked.kind));
        let mut result = None;
        self.with_original_local_read(permit, |repo, catalog, repository, observation| {
            repo.publish_local_attachment_interest(
                repository,
                &checked.check,
                available_size,
                &mut || {
                    catalog.publish_local_read(observation, &mut || {
                        let (publish, kind) =
                            value.take().ok_or_else(|| Error::bare(Code::Internal))?;
                        result = Some(publish(kind, available_size));
                        Ok(())
                    })
                },
            )
        })?;
        result.ok_or_else(|| Error::bare(Code::Internal))
    }

    pub fn local_attachment_candidates(
        &mut self,
        workspace: WorkspaceId,
        document: Option<DocumentId>,
        limit: usize,
    ) -> Result<(FactId, Vec<DocumentId>)> {
        let admitted = self
            .ensure_member_open(workspace, shared_local::Access::Read)?
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        let open = &self.open[&workspace];
        let mut selected = std::collections::BTreeSet::new();
        for entry in open.manifest.entries() {
            if document.is_none_or(|id| id == entry.id)
                && crate::bootstrap::is_locally_visible_shared_kind(&entry.kind)
                && entry.kind != "file"
            {
                selected.insert(entry.id);
            }
            if let Some(note) = entry.note
                && document.is_none_or(|id| id == note)
            {
                selected.insert(note);
            }
            if selected.len() >= limit {
                break;
            }
        }
        Ok((admitted.genesis, selected.into_iter().take(limit).collect()))
    }

    /// Owned current picture input for an event-triggered local scan. No raw
    /// snapshot or candidate names are returned to the app.
    pub fn capture_local_attachment_candidate(
        &mut self,
        target: crate::scoped_content::Target,
    ) -> Result<(String, CapturedDocument)> {
        let admitted = self
            .ensure_member_open(target.workspace, shared_local::Access::Read)?
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        if admitted.genesis != target.genesis {
            return Err(Error::bare(Code::Forbidden));
        }
        let open = &self.open[&target.workspace];
        let manifest = open.repo.attachment_position(open.manifest_id)?;
        if manifest.version.version()? != open.manifest.version() {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let kind = self.attachment_application_kind(target.workspace, target.resource)?;
        if kind == "file" {
            return Err(Error::bare(Code::Forbidden));
        }
        Ok((
            kind,
            open.repo.capture_activation_document(target.resource)?,
        ))
    }

    pub fn prepare_attachment_receive(
        &mut self,
        target: crate::scoped_content::Target,
        context: crate::scoped_content::Context,
        hash: BlobHash,
        authority: &dyn Authority,
    ) -> Result<crate::shared_blobs::PreparedAttachmentReceive> {
        self.prepare_attachment(
            target,
            context,
            hash,
            crate::shared_blobs::BlobRequest::Presence,
            authority,
            true,
        )
        .map(crate::shared_blobs::PreparedAttachmentReceive)
    }

    fn attachment_application_kind(
        &self,
        workspace: WorkspaceId,
        resource: DocumentId,
    ) -> Result<String> {
        let open = &self.open[&workspace];
        open.manifest
            .kind_of(resource)
            .or_else(|| {
                open.manifest
                    .entries()
                    .iter()
                    .any(|entry| entry.note == Some(resource))
                    .then(|| "note".to_owned())
            })
            .filter(|kind| crate::bootstrap::is_locally_visible_shared_kind(kind))
            .ok_or_else(|| Error::bare(Code::Forbidden))
    }

    fn prepare_attachment(
        &mut self,
        target: crate::scoped_content::Target,
        context: crate::scoped_content::Context,
        hash: BlobHash,
        request: crate::shared_blobs::BlobRequest,
        authority: &dyn Authority,
        receiving: bool,
    ) -> Result<crate::shared_blobs::PreparedBlobRead> {
        use crate::shared_blobs::*;
        canonical_hash(hash.as_str())?;
        request.validate()?;
        let (descriptor, governance, governance_version) =
            self.scoped_content_basis(target, &context, authority, false)?;
        let open = &self.open[&target.workspace];
        let manifest_cut = open.repo.attachment_position(open.manifest_id)?;
        if manifest_cut.version.version()? != open.manifest.version() {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let application_kind =
            self.attachment_application_kind(target.workspace, target.resource)?;
        let check = BlobCheck {
            descriptor,
            governance,
            governance_version,
            manifest_cut,
            reference_cut: open.repo.attachment_position(target.resource)?,
            hash,
        };
        let verified_size = if receiving {
            open.repo.check_shared_attachment_receive(&check)?;
            0
        } else {
            open.repo.check_shared_blob(&check)?;
            open.repo.shared_attachment_size(&check)?
        };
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
            verified_size,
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
    /// Publish an already reserved attachment frame against both original
    /// participants and the audited resource in one workspace reservation.
    pub fn publish_peer_attachment(
        &mut self,
        read: &super::CollaboratorRead,
        prepared: crate::shared_blobs::PreparedBlobPublication,
        authority: &dyn Authority,
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        let check = prepared.check;
        let context = prepared.context;
        prepared.value?;
        let permit = read.manifest_permit();
        if permit.workspace() != check.descriptor.workspace
            || read.actor() != &context.actor
            || read.generation() != context.generation
            || read.governance().version() != check.governance_version
        {
            return Err(Error::bare(Code::Forbidden));
        }
        self.refresh_local_read_publication(permit)?;
        context.fence.with_current(|| {
            authority.with_current(permit.workspace(), read.actor(), &mut || {
                authority.check_current(permit.workspace(), read.actor())?;
                self.publish_local_blob_checked(permit, &check, &mut || {
                    authority.check_current(permit.workspace(), read.actor())?;
                    publish()
                })
            })
        })
    }

    /// Bounded durable accounting plus an owned object handle. The backend
    /// operations run on the caller’s I/O worker after the Store turn.
    pub fn attachment_receive_objects(&self, workspace: WorkspaceId) -> Result<B::Blobs> {
        if !self.open.contains_key(&workspace) {
            return Err(Error::bare(Code::Forbidden));
        }
        self.backend.objects()
    }

    pub fn attachment_downloaded_bytes(&self, workspace: WorkspaceId) -> Result<u64> {
        self.open
            .get(&workspace)
            .ok_or_else(|| Error::bare(Code::Forbidden))?
            .repo
            .shared_downloaded_bytes()
    }

    pub fn commit_received_attachment(
        &mut self,
        read: &super::CollaboratorRead,
        receipt: &crate::shared_blobs::ReceivedAttachment,
        authority: &dyn Authority,
        at: Timestamp,
    ) -> Result<bool> {
        let check = &receipt.check;
        let context = &receipt.context;
        let permit = read.manifest_permit();
        if permit.workspace() != check.descriptor.workspace
            || read.actor() != &context.actor
            || read.generation() != context.generation
            || read.governance().version() != check.governance_version
        {
            return Err(Error::bare(Code::Forbidden));
        }
        self.refresh_local_read_publication(permit)?;
        let mut installed = None;
        context.fence.with_current(|| {
            authority.with_current(permit.workspace(), read.actor(), &mut || {
                authority.check_current(permit.workspace(), read.actor())?;
                installed = Some(self.with_original_local_read(
                    permit,
                    |repo, catalog, repository, observation| {
                        repo.commit_received_attachment(
                            repository,
                            check,
                            receipt.size,
                            at,
                            &mut |commit| {
                                catalog.publish_local_read(observation, &mut || {
                                    authority.check_current(permit.workspace(), read.actor())?;
                                    commit()
                                })
                            },
                        )
                    },
                )?);
                Ok(())
            })
        })?;
        installed.ok_or_else(|| Error::bare(Code::Internal))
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
        // The governance this activation creates, for the ledger: stored
        // there as a first share until the committed copy is reconciled.
        let decision = match (
            self.ledger.as_ref(),
            commit.governance_update.updates.as_slice(),
        ) {
            (Some(_), [fresh]) if commit.receipt.genesis.body.issues_invitations() => {
                let unit = crate::collaboration::Governance::from_snapshot(
                    fresh,
                    &commit.receipt,
                    authority,
                )?;
                crate::collaboration::Decision::of(
                    self.ledger.as_ref(),
                    &unit,
                    crate::collaboration::DecisionKind::FirstShare,
                )?
            }
            (Some(_), _) if commit.receipt.genesis.body.issues_invitations() => {
                return Err(Error::bare(Code::InvalidRequest));
            }
            _ => crate::collaboration::Decision::none(),
        };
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
                    .activate_shared(
                        commit,
                        &mut || {
                            if activation_lifecycle(catalog, workspace, peer)? != prepared.lifecycle
                            {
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
                        },
                        &mut || decision.run(),
                    )?,
            );
            Ok(())
        })?;
        // The initial appearance is unchanged from the captured private state.
        // Ordinary reopen derives/reconciles signed governance when needed.
        self.open.remove(&workspace);
        result.ok_or_else(|| Error::bare(Code::Internal))
    }
}
