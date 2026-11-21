// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::collaboration::{Actor, Authority, ResourceKind};
use crate::local_read_publication::{CatalogObservation, RepositoryReadBasis, SharedReadBasis};
use std::sync::{Arc, Mutex};

/// An original successful room read, shared across subscribers at the same
/// resource/basis. This value has no wire representation and grants no writes.
#[derive(Clone)]
pub struct LocalReadPublication(Arc<ReadBasis>);

impl LocalReadPublication {
    /// Only Store-owned adapters may derive the actual placed actor from this
    /// original read. It is never an actor selected by an incoming payload.
    pub(super) fn actor(&self) -> Option<&Actor> {
        self.0.actor.as_ref()
    }

    /// Whether this permit is a former member's read of their own copy
    /// ([`Store::prepare_own_copy_read`]). Such a room is served its join's
    /// catch-up and nothing else: it is never sent another connection's
    /// update, and it has no actor, so no collaborator path can use it.
    pub fn is_own_copy(&self) -> bool {
        self.0.own_copy
    }

    /// Whether `other` is a read of the same document by the same placed
    /// member (or the same own-copy read): what a presence room keeps when
    /// its read is taken again after the governance moved.
    pub fn same_reader(&self, other: &Self) -> bool {
        self.0.actor == other.0.actor
            && self.0.own_copy == other.0.own_copy
            && self.0.repository.workspace == other.0.repository.workspace
            && self.0.repository.document == other.0.repository.document
    }
}

pub(super) struct ReadBasis {
    repository: RepositoryReadBasis,
    actor: Option<Actor>,
    placement: ProfileId,
    member: Option<Arc<dyn crate::shared_local::LocalMember>>,
    authority: Option<Arc<dyn Authority + Send + Sync>>,
    /// A former member's own-copy read: no actor, never reused for an
    /// ordinary read, and an ordinary permit is never reused for it.
    own_copy: bool,
    epoch: u64,
    catalog: Vec<u8>,
    state: Mutex<ReadState>,
}

struct ReadState {
    observation: CatalogObservation,
    retired: bool,
}

fn check_placed_reader(basis: &ReadBasis) -> Result<()> {
    match (&basis.actor, &basis.authority) {
        (None, None) => Ok(()),
        (Some(actor), Some(authority)) => {
            let workspace = basis.repository.workspace;
            authority.check_current(workspace, actor)?;
            if basis
                .member
                .as_ref()
                .ok_or_else(stale)?
                .acting(workspace, basis.placement)?
                != *actor
            {
                return Err(stale());
            }
            Ok(())
        }
        _ => Err(stale()),
    }
}

fn stale() -> Error {
    Error::bare(Code::IdempotencyConflict)
}

impl LocalReadPublication {
    /// Exact authority captured for work that may wait before starting.
    pub fn same_original_shared_reader(&self, other: &Self) -> bool {
        self.0.repository.shared.is_some()
            && self.same_reader(other)
            && self.0.repository == other.0.repository
            && self.0.placement == other.0.placement
            && self.0.epoch == other.0.epoch
    }

    pub(super) fn repository_basis(&self) -> &RepositoryReadBasis {
        &self.0.repository
    }

    pub fn workspace(&self) -> WorkspaceId {
        self.0.repository.workspace
    }

    pub(super) fn matches_blob(
        &self,
        check: &crate::shared_blobs::BlobCheck,
        context: &crate::scoped_content::Context,
    ) -> Result<()> {
        let basis = &self.0;
        let shared = basis.repository.shared.as_ref().ok_or_else(stale)?;
        if basis.actor.as_ref() != Some(&context.actor)
            || shared.descriptor != check.descriptor
            || shared.governance != check.governance
            || shared.genesis != check.descriptor.genesis
            || basis.repository.document != check.descriptor.resource
            || basis.repository.workspace != check.descriptor.workspace
        {
            return Err(stale());
        }
        context.check_target(crate::scoped_content::Target {
            workspace: basis.repository.workspace,
            resource: basis.repository.document,
            genesis: shared.genesis,
        })?;
        let original =
            loro::VersionVector::decode(&shared.governance_version).map_err(|_| stale())?;
        if original != check.governance_version {
            return Err(stale());
        }
        Ok(())
    }
}

impl<C: Catalog, B: Backend> Store<C, B> {
    /// Capture BEFORE deriving the Join response's bytes, under the same
    /// Store turn. A later admission must never relabel already queued bytes.
    /// No caller-supplied Actor or authority basis is accepted.
    pub fn prepare_local_read_publication(
        &mut self,
        workspace: WorkspaceId,
        document: DocumentId,
    ) -> Result<LocalReadPublication> {
        self.prepare_read_permit(workspace, document, false, None)
    }

    /// **A former member's room read of their own copy**, and nothing more.
    ///
    /// Admitted through [`shared_local::Access::OwnCopy`] and only for a
    /// former member: a current member, a private workspace, a never-member,
    /// another device and a non-local caller are all refused. The permit has
    /// no actor, so the collaborator content paths (which refuse a permit
    /// without one) cannot use it, and the cache never hands it to an
    /// ordinary read or the reverse. Its shared basis pins the governance
    /// position it was taken at: a later fact (being admitted again) makes
    /// it stale, and the room's next frame asks the client to rejoin, which
    /// then takes the ordinary path. Only the sync route's JoinRequest asks
    /// for it, after the ordinary permit refused as no longer a member.
    pub fn prepare_own_copy_read(
        &mut self,
        workspace: WorkspaceId,
        document: DocumentId,
    ) -> Result<LocalReadPublication> {
        self.prepare_bound_own_copy_read(workspace, document, None)
    }

    pub(super) fn prepare_bound_own_copy_read(
        &mut self,
        workspace: WorkspaceId,
        document: DocumentId,
        expected: Option<&crate::local_read_publication::OwnCopyBasisV1>,
    ) -> Result<LocalReadPublication> {
        self.prepare_read_permit(workspace, document, true, expected)
    }

    pub(super) fn own_copy_basis_of(
        &mut self,
        workspace: WorkspaceId,
        admitted: &shared_local::Admitted,
    ) -> Result<crate::local_read_publication::OwnCopyBasisV1> {
        let ended_by = admitted
            .predecessor
            .filter(|_| admitted.is_former_member())
            .ok_or_else(stale)?;
        let manifest = self.open.get(&workspace).ok_or_else(stale)?.manifest_id;
        let (observation, placement) = self.catalog.local_read_basis(workspace, manifest)?;
        let mut digest =
            blake3::Hasher::new_derive_key("Koru former local attachment read basis v1");
        digest.update(workspace.as_uuid().as_bytes());
        digest.update(&admitted.genesis.0);
        digest.update(&ended_by.0);
        digest.update(admitted.actor.profile.as_uuid().as_bytes());
        digest.update(&admitted.actor.binding.0);
        digest.update(&observation.incarnation.to_le_bytes());
        digest.update(&self.local_epoch.to_le_bytes());
        let governance = admitted.governance_version.encode();
        digest.update(&(governance.len() as u64).to_le_bytes());
        digest.update(&governance);
        digest.update(&placement);
        Ok(crate::local_read_publication::OwnCopyBasisV1::from_bytes(
            *digest.finalize().as_bytes(),
        ))
    }

    fn prepare_read_permit(
        &mut self,
        workspace: WorkspaceId,
        document: DocumentId,
        own_copy: bool,
        expected: Option<&crate::local_read_publication::OwnCopyBasisV1>,
    ) -> Result<LocalReadPublication> {
        let before = self.catalog.local_read_observation()?;
        let admitted = if own_copy {
            let admitted = self.ensure_member_open(workspace, shared_local::Access::OwnCopy)?;
            if !admitted
                .as_ref()
                .is_some_and(shared_local::Admitted::is_former_member)
            {
                return Err(Error::bare(Code::Forbidden));
            }
            admitted
        } else {
            self.ensure_member_open(workspace, shared_local::Access::Read)?
        };
        if let Some(expected) = expected {
            let current =
                self.own_copy_basis_of(workspace, admitted.as_ref().ok_or_else(stale)?)?;
            if &current != expected {
                return Err(stale());
            }
        }
        let placement = self.catalog.workspace(workspace)?.ok_or_else(stale)?.owner;
        let repo = &self.open[&workspace].repo;
        let shared = match &admitted {
            None => None,
            Some(admitted) => {
                let receipt = repo.shared_activation()?.ok_or_else(stale)?;
                let governance = receipt.genesis.body.governance;
                if repo.shared_resource_unavailable(admitted.genesis, document)? {
                    return Err(shared_local::unavailable_resource());
                }
                let descriptor = repo.resource_descriptor(document)?.ok_or_else(stale)?;
                let supported_format = match descriptor.kind {
                    ResourceKind::Content => 1,
                    ResourceKind::Manifest => crate::collaboration::SHARED_MANIFEST_FORMAT,
                    _ => return Err(Error::bare(Code::Forbidden)),
                };
                if descriptor.workspace != workspace
                    || descriptor.resource != document
                    || descriptor.genesis != admitted.genesis
                    || descriptor.format != supported_format
                {
                    return Err(Error::bare(Code::Forbidden));
                }
                let governance_version =
                    repo.document(governance)?.ok_or_else(stale)?.version_vector;
                let version = if governance_version.is_empty() {
                    loro::VersionVector::default()
                } else {
                    loro::VersionVector::decode(&governance_version).map_err(|_| stale())?
                };
                if version != admitted.governance_version {
                    return Err(stale());
                }
                Some(SharedReadBasis {
                    genesis: admitted.genesis,
                    governance,
                    governance_version,
                    descriptor,
                })
            }
        };
        let repository = RepositoryReadBasis {
            workspace,
            document,
            shared,
        };
        let (observation, catalog) = self.catalog.local_read_basis(workspace, document)?;
        if observation != before {
            return Err(stale());
        }
        let actor = admitted
            .as_ref()
            .filter(|_| !own_copy)
            .map(|admitted| admitted.actor.clone());
        let key = (workspace, document);
        if let Some(old) = self
            .local_read_permits
            .get(&key)
            .and_then(std::sync::Weak::upgrade)
        {
            let mut state = old.state.lock().map_err(|_| stale())?;
            if !state.retired
                && old.repository == repository
                && old.epoch == self.local_epoch
                && old.own_copy == own_copy
                && old.actor == actor
                && old.catalog == catalog
                && state.observation.incarnation == observation.incarnation
            {
                state.observation = observation;
                drop(state);
                return Ok(LocalReadPublication(old));
            }
        }
        // Only live permits own snapshots. Weak cache entries disappear on
        // the next Join; it is not a history or timer-driven document walk.
        self.local_read_permits
            .retain(|_, permit| permit.strong_count() != 0);
        let basis = Arc::new(ReadBasis {
            repository,
            actor,
            placement,
            member: admitted
                .as_ref()
                .filter(|_| !own_copy)
                .and_then(|_| self.local_access.as_ref().map(|local| local.member.clone())),
            authority: admitted
                .filter(|_| !own_copy)
                .map(|admitted| admitted.authority),
            own_copy,
            epoch: self.local_epoch,
            catalog,
            state: Mutex::new(ReadState {
                observation,
                retired: false,
            }),
        });
        self.local_read_permits.insert(key, Arc::downgrade(&basis));
        Ok(LocalReadPublication(basis))
    }

    /// Worker-only refresh of the ORIGINAL basis, coalesced through its shared
    /// state. It does not project governance, import bytes or issue a new permit.
    pub fn refresh_local_read_publication(&mut self, permit: &LocalReadPublication) -> Result<()> {
        let basis = &permit.0;
        let mut state = basis.state.lock().map_err(|_| stale())?;
        if state.retired || basis.epoch != self.local_epoch {
            return Err(stale());
        }
        let current = self.catalog.local_read_observation()?;
        if current == state.observation {
            return Ok(());
        }
        let (observation, catalog) = self
            .catalog
            .local_read_basis(basis.repository.workspace, basis.repository.document)?;
        if observation.incarnation != state.observation.incarnation || catalog != basis.catalog {
            state.retired = true;
            return Err(stale());
        }
        state.observation = observation;
        Ok(())
    }

    /// Final synchronous admission to ONE already-ready writer slot. Any
    /// flush/network wait must happen after this returns and all guards drop.
    pub fn publish_local_read_frame(
        &mut self,
        permit: &LocalReadPublication,
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.publish_local_read_checked(permit, None, publish)
    }

    pub(super) fn publish_local_blob_checked(
        &mut self,
        permit: &LocalReadPublication,
        check: &crate::shared_blobs::BlobCheck,
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.publish_local_read_checked(permit, Some(check), publish)
    }

    fn publish_local_read_checked(
        &mut self,
        permit: &LocalReadPublication,
        blob: Option<&crate::shared_blobs::BlobCheck>,
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.with_original_local_read(permit, |repo, catalog, repository, observation| {
            let mut slot = || catalog.publish_local_read(observation, publish);
            match blob {
                Some(check) => repo.publish_local_blob(repository, check, &mut slot),
                None => repo.publish_local_read(repository, &mut slot),
            }
        })
    }

    /// Keep the original local actor/root/placement barrier around one final
    /// repository effect. The caller reserves ONE workspace writer before
    /// entering the supplied catalog observation; it must not nest writers,
    /// await, reenter Store, or replace this permit with fresh admission.
    pub(super) fn with_original_local_read<T>(
        &mut self,
        permit: &LocalReadPublication,
        effect: impl FnOnce(
            &mut B::Workspace,
            &mut C,
            &RepositoryReadBasis,
            CatalogObservation,
        ) -> Result<T>,
    ) -> Result<T> {
        let basis = &permit.0;
        let state = basis.state.lock().map_err(|_| stale())?;
        if state.retired || basis.epoch != self.local_epoch {
            return Err(stale());
        }
        let workspace = basis.repository.workspace;
        let catalog = &mut self.catalog;
        let repo = &mut self.open.get_mut(&workspace).ok_or_else(stale)?.repo;
        let mut effect = Some(effect);
        let mut result = None;
        let mut run = || {
            result = Some(effect.take().ok_or_else(stale)?(
                repo,
                catalog,
                &basis.repository,
                state.observation,
            )?);
            Ok(())
        };
        match (&basis.actor, &basis.authority) {
            (None, None) => run()?,
            (Some(actor), Some(authority)) => {
                authority.with_current(workspace, actor, &mut || {
                    check_placed_reader(basis)?;
                    run()
                })?
            }
            _ => return Err(stale()),
        };
        result.ok_or_else(stale)
    }

    /// The Store already serializes document writers. Observe the source cut
    /// on its own repository and retain ONE local binding barrier until the
    /// target transaction's guarded catalog publication. A same-workspace
    /// source is also checked inside that target SQL transaction.
    pub(super) fn with_original_attachment_copy<T>(
        &mut self,
        source: &LocalReadPublication,
        destination: &LocalReadPublication,
        check: &crate::shared_blobs::AttachmentCopyCheck,
        effect: impl FnOnce(
            &mut B::Workspace,
            &mut C,
            &RepositoryReadBasis,
            CatalogObservation,
            Option<(
                &RepositoryReadBasis,
                &crate::shared_blobs::AttachmentCopyCheck,
            )>,
            &mut dyn FnMut() -> Result<()>,
        ) -> Result<T>,
    ) -> Result<T> {
        self.refresh_local_read_publication(source)?;
        self.refresh_local_read_publication(destination)?;
        let source = &source.0;
        let destination = &destination.0;
        let observation = |basis: &ReadBasis| -> Result<CatalogObservation> {
            let state = basis.state.lock().map_err(|_| stale())?;
            if state.retired || basis.own_copy || basis.epoch != self.local_epoch {
                return Err(stale());
            }
            Ok(state.observation)
        };
        let target_observation = observation(destination)?;
        if observation(source)? != target_observation {
            return Err(stale());
        }
        if let (Some(source), Some(destination)) = (&source.authority, &destination.authority)
            && !Arc::ptr_eq(source, destination)
        {
            return Err(stale());
        }
        let guarded = if destination.authority.is_some() {
            destination
        } else {
            source
        };
        let authority = guarded.authority.as_ref().ok_or_else(stale)?;
        let actor = guarded.actor.as_ref().ok_or_else(stale)?;
        let open = &mut self.open;
        let catalog = &mut self.catalog;
        let source_workspace = source.repository.workspace;
        let target_workspace = destination.repository.workspace;
        let same_repository =
            (source_workspace == target_workspace).then_some((&source.repository, check));
        let mut effect = Some(effect);
        let mut result = None;
        authority.with_current(guarded.repository.workspace, actor, &mut || {
            let mut original_readers = || {
                check_placed_reader(source)?;
                check_placed_reader(destination)
            };
            original_readers()?;
            open.get(&source_workspace)
                .ok_or_else(stale)?
                .repo
                .check_attachment_copy_source(&source.repository, check)?;
            let repo = &mut open.get_mut(&target_workspace).ok_or_else(stale)?.repo;
            result = Some(effect.take().ok_or_else(stale)?(
                repo,
                catalog,
                &destination.repository,
                target_observation,
                same_repository,
                &mut original_readers,
            )?);
            Ok(())
        })?;
        result.ok_or_else(stale)
    }
}
