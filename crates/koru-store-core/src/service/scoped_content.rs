// SPDX-License-Identifier: MPL-2.0

//! Internal scoped path. Legacy paths stay refused; no shared bytes enter
//! unfiltered rooms, generic exports, or the ordinary commit notification drain.
use super::*;
use crate::collaboration::{Authority, ResourceDescriptor, ResourceKind, can_write_content};
use crate::scoped_content::{Ceiling, Commit, ContentBatch, Context, Delivery, Snapshot, Target};

impl<C: Catalog, B: Backend> Store<C, B> {
    pub(super) fn scoped_content_basis(
        &mut self,
        target: Target,
        context: &Context,
        authority: &dyn Authority,
        write: bool,
    ) -> Result<(ResourceDescriptor, DocumentId, loro::VersionVector)> {
        self.scoped_basis(target, context, authority, write, ResourceKind::Content)
    }

    /// [`Self::scoped_content_basis`] for `kind`: a content resource, or the
    /// workspace's own shared Manifest (its list of documents), which is
    /// admitted on exactly the same membership terms. Governance is never a
    /// scoped resource.
    pub(super) fn scoped_basis(
        &mut self,
        target: Target,
        context: &Context,
        authority: &dyn Authority,
        write: bool,
        kind: ResourceKind,
    ) -> Result<(ResourceDescriptor, DocumentId, loro::VersionVector)> {
        if kind == ResourceKind::Governance {
            return Err(Error::bare(Code::Forbidden));
        }
        context.check_target(target)?;
        if matches!(
            context.carrier,
            crate::scoped_content::Carrier::Cloud { .. }
        ) {
            return Err(Error::bare(Code::Forbidden));
        }
        context
            .fence
            .with_current(|| authority.check_current(target.workspace, &context.actor))?;
        if write && context.ceiling != Ceiling::Write {
            return Err(Error::bare(Code::Forbidden));
        }
        self.workspace(target.workspace).map_err(hide_absence)?;
        let governance = self
            .load_governance(target.workspace, authority)
            .map_err(hide_absence)?;
        let projection = governance.project(authority)?;
        let (generation, _, role) = projection
            .members
            .get(&context.actor.profile)
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        // Any active member reads; writers are Editor, Admin and Owner. In
        // governance format 3 only the device the membership is pinned to
        // acts as that member.
        if *generation != context.generation
            || role.is_none()
            || (write && !role.is_some_and(can_write_content))
            || projection
                .pin(context.actor.profile)
                .is_some_and(|pin| pin != context.actor.binding)
        {
            return Err(Error::bare(Code::Forbidden));
        }
        if write {
            // Bytes delivered into this device's copy are accepted only while
            // this device's own member is still a member: a former member's
            // copy stops at the moment access ended, whoever sends.
            self.refuse_into_an_ended_copy(target.workspace, &projection)?;
        }
        let open = &self.open[&target.workspace];
        let receipt = open
            .repo
            .shared_activation()?
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        if receipt.genesis_id != target.genesis {
            return Err(Error::bare(Code::Forbidden));
        }
        let descriptor = open
            .repo
            .resource_descriptor(target.resource)?
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        if descriptor.workspace != target.workspace
            || descriptor.genesis != target.genesis
            || descriptor.kind != kind
            || (kind == ResourceKind::Manifest
                && descriptor.resource != receipt.genesis.body.manifest)
        {
            return Err(Error::bare(Code::Forbidden));
        }
        let format = match kind {
            ResourceKind::Manifest => crate::collaboration::SHARED_MANIFEST_FORMAT,
            _ => 1,
        };
        if descriptor.format != format {
            return Err(Error::bare(Code::SchemaTooNew));
        }
        Ok((
            descriptor,
            receipt.genesis.body.governance,
            governance.version(),
        ))
    }

    /// Publish a scoped snapshot synchronously under both current fences. The
    /// callback is the publication boundary, not permission to enqueue output
    /// for later unguarded delivery. No callback may reenter Store or a fence.
    /// Replay/export occurs before the fence and is history-dependent: worker
    /// only, with production performance acceptance still outstanding.
    pub fn with_shared_content_snapshot<T>(
        &mut self,
        target: Target,
        context: &Context,
        authority: &dyn Authority,
        publish: impl FnOnce(Snapshot) -> Result<T>,
    ) -> Result<T> {
        let (descriptor, governance, governance_version) =
            self.scoped_content_basis(target, context, authority, false)?;
        let live = self.load_scoped_content(target)?;
        let version = live.version();
        let snapshot = Snapshot {
            bytes: live.export_snapshot()?,
            version: version.clone(),
        };
        let check = Commit {
            descriptor,
            governance,
            governance_version,
            content_version: version.clone(),
            batch: crate::ports::UpdateBatch {
                document: target.resource,
                updates: vec![],
                version_vector: version.encode(),
                frontiers: live.encoded_frontiers(),
                received_at: Timestamp::from_millis(0),
                origins: vec![],
            },
        };
        let mut publish = Some(publish);
        let mut snapshot = Some(snapshot);
        let mut result = None;
        context.fence.with_current(|| {
            authority.with_current(target.workspace, &context.actor, &mut || {
                context.check_target(target)?;
                authority.check_current(target.workspace, &context.actor)?;
                self.workspace(target.workspace).map_err(hide_absence)?;
                self.open
                    .get_mut(&target.workspace)
                    .expect("opened")
                    .repo
                    .publish_shared_content(&check, &mut || {
                        result = Some(publish
                            .take()
                            .ok_or_else(|| Error::bare(Code::Internal))?(
                            snapshot.take().ok_or_else(|| Error::bare(Code::Internal))?,
                        )?);
                        Ok(())
                    })
            })
        })?;
        result.ok_or_else(|| Error::bare(Code::Internal))
    }

    /// Current-writer admission with one durable transaction for the supplied
    /// bounded batch. A Viewer cannot relay bytes, regardless of claimed author.
    /// Missing ancestors or rejected bytes never enter the live cache/journal.
    pub fn commit_shared_content(
        &mut self,
        target: Target,
        context: &Context,
        request: ContentBatch,
        authority: &dyn Authority,
        at: Timestamp,
    ) -> Result<u64> {
        request.validate()?;
        let (descriptor, governance, governance_version) =
            self.scoped_content_basis(target, context, authority, true)?;
        let live = self.load_scoped_content(target)?;
        let content_version = live.version();
        // Loro fork is a complete snapshot copy, not O(1). This new internal
        // path is deliberately not a production/UI performance acceptance.
        let staged = live.doc().fork();
        let mut frames = Vec::new();
        for frame in request.frames {
            let before = staged.oplog_vv();
            let status = staged
                .import(&frame)
                .map_err(|_| Error::bare(Code::CrdtRejected))?;
            if status.pending.is_some() || staged.is_shallow() {
                return Err(Error::bare(Code::CrdtRejected));
            }
            if staged.oplog_vv() != before {
                frames.push(frame);
            }
        }
        let delivery = Delivery {
            content_origin: crate::scoped_content::ContentOrigin::Opaque,
            actor: context.actor.clone(),
            generation: context.generation,
            carrier: context.carrier.clone(),
            reported_author: request.reported_author,
        };
        delivery.validate()?;
        let origins = vec![crate::ports::UpdateOrigin::SharedContentV1 { delivery }; frames.len()];
        let commit = Commit {
            descriptor,
            governance,
            governance_version,
            content_version,
            batch: crate::ports::UpdateBatch {
                document: target.resource,
                updates: frames,
                version_vector: staged.oplog_vv().encode(),
                frontiers: staged.oplog_frontiers().encode(),
                received_at: at,
                origins,
            },
        };
        let mut sequence = None;
        context.fence.with_current(|| {
            authority.with_current(target.workspace, &context.actor, &mut || {
                context.check_target(target)?;
                authority.check_current(target.workspace, &context.actor)?;
                self.workspace(target.workspace).map_err(hide_absence)?;
                sequence = Some(
                    self.open
                        .get_mut(&target.workspace)
                        .expect("opened")
                        .repo
                        .commit_shared_content(&commit)?,
                );
                Ok(())
            })
        })?;
        // No unfiltered room/event/sync publication. A later scoped adapter
        // owns its delivery fences. Existing private caches remain inaccessible.
        sequence.ok_or_else(|| Error::bare(Code::Internal))
    }

    pub(super) fn load_scoped_content(&self, target: Target) -> Result<LiveDocument> {
        let repo = &self.open[&target.workspace].repo;
        let state = repo
            .document(target.resource)?
            .ok_or_else(|| Error::bare(Code::VersionUnavailable))?;
        if state.kind != DocumentKind::Document {
            return Err(Error::bare(Code::Forbidden));
        }
        // The open document, as the local edit path uses it, when it holds
        // exactly the accepted history (no unflushed local window): no
        // rebuild from storage inside this Store turn.
        let durable = if state.version_vector.is_empty() {
            loro::VersionVector::default()
        } else {
            loro::VersionVector::decode(&state.version_vector)
                .map_err(|_| Error::bare(Code::CorruptState))?
        };
        if let Some(cached) = self.open[&target.workspace].documents.get(&target.resource)
            && cached.version() == durable
        {
            return Ok(cached.share());
        }
        match open_document(repo, target.resource)? {
            Opened::Normal(live) => Ok(live),
            _ => Err(Error::bare(Code::CorruptState)),
        }
    }
}

fn hide_absence(error: Error) -> Error {
    match error.code() {
        Code::WorkspaceNotFound | Code::ProfileNotFound | Code::DocumentNotFound => {
            Error::bare(Code::Forbidden)
        }
        _ => error,
    }
}
