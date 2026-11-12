// SPDX-License-Identifier: MPL-2.0

//! Agent issuance is awaited by the host between capture and completion. This
//! module performs no IPC, signs nothing and never deletes issued preparation.

use super::*;
use crate::creation::{
    self, Basis, Disposition, Intent, NewProfile, Preparation, Publication, PublicationAuthority,
    Published, Request, RootBasis, Seal,
};
use crate::ports::{RootCatalogUnitCommit, UpdateBatch, UpdateOrigin};
use crate::root_catalog::{CatalogUnitRef, ProfileCatalogUnit, WorkspaceCatalogUnit};

impl<C: Catalog, B: Backend> Store<C, B> {
    fn creation_root(&self, unit: CatalogUnitRef) -> Result<RootBasis> {
        let scope = self.catalog.local_user_scope()?;
        Ok(RootBasis {
            unit,
            durable: self.catalog.root_catalog_unit(scope, unit)?,
            overlay: self.catalog.root_catalog_overlay(scope, unit)?,
        })
    }

    /// The creation seal `workspace`'s root catalog unit carries, read from
    /// this Store's own catalog: immutable birth evidence for an activation
    /// check, never custody or authority by itself. `None` when the workspace
    /// has no root unit or an unsealed one. A unit that does not validate
    /// refuses.
    pub fn workspace_creation_seal(&self, workspace: WorkspaceId) -> Result<Option<Seal>> {
        let root = self.creation_root(CatalogUnitRef::Workspace { workspace })?;
        let Some(unit) = super::root_move::effective_unit::<WorkspaceCatalogUnit>(
            root.unit,
            root.durable.as_ref(),
            root.overlay.as_ref(),
            self.peer_id,
        )?
        else {
            return Ok(None);
        };
        let seal = unit.creation_seal()?;
        if seal
            .as_ref()
            .is_some_and(|seal| seal.allocation.workspace != workspace)
        {
            return Err(Error::bare(Code::CorruptState));
        }
        Ok(seal)
    }

    /// What an activation check is told about `workspace`, read from this
    /// Store's own catalog: the creation seal of its root unit, and its current
    /// placement Profile when the root unit and the `workspaces.owner`
    /// projection agree on one (a Holder placement reads as unassigned).
    pub fn workspace_activation_evidence(
        &self,
        workspace: WorkspaceId,
    ) -> Result<crate::collaboration::ActivationEvidence> {
        let seal = self.workspace_creation_seal(workspace)?;
        let root = self
            .root_placement(workspace)?
            .and_then(|placement| placement.profile);
        let owner = self.catalog.workspace(workspace)?.map(|row| row.owner);
        Ok(crate::collaboration::ActivationEvidence {
            seal,
            placement: root.filter(|profile| Some(*profile) == owner),
        })
    }

    /// Capture before awaiting Agent. This is private local management, not a
    /// public Profile binding; unknown/deleted lifecycle never becomes live.
    pub fn begin_workspace_creation(&mut self, intent: &Intent) -> Result<Basis> {
        let request_digest = intent.digest()?;
        self.refuse_profile_removal(intent.profile)?;
        let state = self.catalog.profile_catalog_state(intent.profile)?;
        if state.is_some_and(|state| state != ProfileCatalogState::Active) {
            return Err(Error::bare(Code::ProfileRemoved));
        }
        if intent.welcome.is_none() && state.is_none() {
            return Err(Error::bare(Code::ProfileNotFound));
        }
        if let Some(fields) = &intent.welcome {
            let locale =
                Locale::parse(&fields.locale).ok_or_else(|| Error::bare(Code::InvalidRequest))?;
            if locale.as_str() != fields.locale {
                return Err(Error::bare(Code::InvalidRequest));
            }
        }
        let root = self.creation_root(CatalogUnitRef::Profile {
            profile: intent.profile,
        })?;
        if let Some(unit) = super::root_move::effective_unit::<ProfileCatalogUnit>(
            root.unit,
            root.durable.as_ref(),
            root.overlay.as_ref(),
            self.peer_id,
        )? {
            if unit.is_read_only() || !unit.is_live() || state.is_none() {
                return Err(Error::bare(Code::ProfileRemoved));
            }
        }
        Ok(Basis {
            profile: intent.profile,
            request_digest,
            scope: self.catalog.local_user_scope()?,
            root,
            profile_present: state.is_some(),
        })
    }

    /// Complete an already issued operation. All preparation survives a failed
    /// current-attempt/lifecycle/CAS/COMMIT check. Only durable publication can
    /// install a workspace in this Store or wake derived consumers.
    pub fn complete_workspace_creation(
        &mut self,
        mut basis: Basis,
        request: &Request,
        seal: &Seal,
        authority: &dyn PublicationAuthority,
    ) -> Result<Published> {
        seal.check_request(request)?;
        if basis.profile != request.intent.profile
            || basis.request_digest != request.intent.digest()?
        {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        for attempt in 0..2 {
            let (publication, prepared) =
                self.prepare_issued_creation(basis.clone(), request, seal)?;
            let result = creation::publish_once(authority, &seal.allocation, || {
                self.catalog.publish_creation(&publication)
            });
            match result {
                Ok(published) => {
                    if published.disposition == Disposition::Created {
                        let (repo, manifest, head) =
                            prepared.ok_or_else(|| Error::bare(Code::Internal))?;
                        let id = published.workspace.id;
                        let manifest_id = seal.allocation.manifest;
                        let version_vector = manifest.version().encode();
                        self.open.insert(
                            id,
                            Open {
                                repo,
                                manifest,
                                manifest_id,
                                shared: None,
                                documents: HashMap::new(),
                                windows: HashMap::new(),
                                local: Default::default(),
                            },
                        );
                        self.committed.insert(
                            (id, manifest_id),
                            Committed {
                                workspace: id,
                                document: manifest_id,
                                seq: head,
                                version_vector,
                                is_manifest: true,
                            },
                        );
                        self.sync_dirty.entry(id).or_default().insert(manifest_id);
                    }
                    return Ok(published);
                }
                Err(error)
                    if attempt == 0
                        && error.code == Code::IdempotencyConflict
                        && self.catalog.workspace(seal.allocation.workspace)?.is_some() =>
                {
                    // Another exact request may have published while we prepared.
                    // Revalidate its retained seal/lifecycle outside the fence;
                    // the next iteration can only replay an already live result.
                    basis = self.begin_workspace_creation(&request.intent)?;
                }
                Err(error) => return Err(error),
            }
        }
        Err(Error::bare(Code::IdempotencyConflict))
    }

    fn prepare_issued_creation(
        &mut self,
        basis: Basis,
        request: &Request,
        seal: &Seal,
    ) -> Result<(Publication, Option<(B::Workspace, Manifest, u64)>)> {
        if self.catalog.local_user_scope()? != basis.scope {
            return Err(Error::bare(Code::CreationUnavailable));
        }
        let allocation = &seal.allocation;
        let at = Timestamp::from_millis(allocation.created_at_ms);
        let old = self.catalog.workspace(allocation.workspace)?;
        let workspace_basis = self.creation_root(CatalogUnitRef::Workspace {
            workspace: allocation.workspace,
        })?;
        let effective = super::root_move::effective_unit::<WorkspaceCatalogUnit>(
            workspace_basis.unit,
            workspace_basis.durable.as_ref(),
            workspace_basis.overlay.as_ref(),
            self.peer_id,
        )?;
        let replay = match (&old, effective) {
            (Some(row), Some(unit))
                if row.deleted_at.is_none()
                    && !unit.is_read_only()
                    && unit.is_live()
                    && unit
                        .placement()
                        .is_some_and(|placement| placement.profile == Some(row.owner))
                    && unit.creation_seal()?.as_ref() == Some(seal) =>
            {
                true
            }
            (None, None) => false,
            _ => return Err(Error::bare(Code::CreationUnavailable)),
        };
        if !replay && request.intent.welcome.is_some() && basis.profile_present {
            return Err(Error::bare(Code::ProfileExists));
        }
        let fields = &request.intent.workspace;
        let candidate = Manifest::create(allocation.workspace, &fields.name, at)?;
        candidate.set_peer_id(self.peer_id)?;
        candidate.set_appearance(
            fields.icon.as_deref(),
            fields.color.as_deref(),
            false,
            false,
        )?;
        let preparation = Preparation {
            request: request.clone(),
            seal: seal.clone(),
            manifest: UpdateBatch {
                document: allocation.manifest,
                updates: vec![candidate.export_all_updates()?],
                version_vector: candidate.version().encode(),
                frontiers: candidate.frontiers().encode(),
                received_at: at,
                origins: vec![UpdateOrigin::Store],
            },
        };
        let mut repo = if replay {
            self.backend.open_existing_workspace(allocation.workspace)?
        } else {
            self.backend.open_issued_workspace(allocation.workspace)?
        };
        repo.prepare_creation(&preparation)?;
        let mut workspace = if let Some(row) = old {
            row
        } else {
            let mut row = Workspace::new(request.intent.profile, &fields.name, at)?;
            row.id = allocation.workspace;
            row.position = self.next_workspace_position(row.owner)?;
            row.icon = fields.icon.clone();
            row.color = fields.color.clone();
            row
        };
        let prepared = if replay {
            // A published retry may have real later documents, renamed fields
            // and checkpoints. Check its supported current durable health,
            // without substituting the original empty candidate or opening it.
            let live = match open_document(&repo, allocation.manifest)? {
                Opened::Normal(live) => live,
                _ => return Err(Error::bare(Code::CorruptState)),
            };
            let state = repo
                .document(allocation.manifest)?
                .ok_or_else(|| Error::bare(Code::CorruptState))?;
            if live.doc().is_shallow()
                || loro::VersionVector::decode(&state.version_vector)
                    .ok()
                    .as_ref()
                    != Some(&live.version())
                || loro::Frontiers::decode(&state.frontiers).ok().as_ref()
                    != Some(&live.frontiers())
            {
                return Err(Error::bare(Code::CorruptState));
            }
            if let Some(checkpoint) = repo.latest_sound_checkpoint(allocation.manifest)? {
                let metadata = loro::LoroDoc::decode_import_blob_meta(&checkpoint.snapshot, false)
                    .map_err(|_| Error::bare(Code::CorruptState))?;
                if !live.version().includes_vv(&metadata.partial_end_vv) {
                    return Err(Error::bare(Code::CorruptState));
                }
            }
            // Read the retained update envelopes too: ordinary recovery keeps
            // pending ancestors, which are not a healthy creation replay.
            for update in repo.updates_after(allocation.manifest, state.latest_checkpoint_seq)? {
                let metadata = loro::LoroDoc::decode_import_blob_meta(&update.bytes, false)
                    .map_err(|_| Error::bare(Code::CorruptState))?;
                if !live.version().includes_vv(&metadata.partial_end_vv) {
                    return Err(Error::bare(Code::CorruptState));
                }
            }
            let manifest = Manifest::from_activation_doc(live.doc().clone())?;
            if manifest.workspace_id() != Some(allocation.workspace)
                || manifest.schema_version() != Some(crate::version::CRDT_SCHEMA_VERSION)
                || manifest.workspace_deleted_at().is_some()
                || repo.shared_activation()?.is_some()
            {
                return Err(Error::bare(Code::CreationUnavailable));
            }
            None
        } else {
            // Before publication no editor, checkpoint worker or document
            // router owns this repository. Its one atomic initial journal is
            // the only supported preparation. Audit ACTUAL retained bytes and
            // their position; validating a fresh candidate cannot bless them.
            let state = repo
                .document(allocation.manifest)?
                .ok_or_else(|| Error::bare(Code::CorruptState))?;
            let updates = repo.updates_after(allocation.manifest, None)?;
            let head = repo.journal_since(allocation.manifest, None)?.head;
            if state.latest_checkpoint_seq.is_some()
                || !repo.checkpoints(allocation.manifest)?.is_empty()
                || repo.documents()?.len() != 1
                || updates.len() != 1
                || !repo.entries()?.is_empty()
                || repo.shared_activation()?.is_some()
                || head != updates.first().map(|update| update.seq)
            {
                return Err(Error::bare(Code::CorruptState));
            }
            let update = &updates[0];
            let stored = Preparation {
                request: request.clone(),
                seal: seal.clone(),
                manifest: UpdateBatch {
                    document: allocation.manifest,
                    updates: vec![update.bytes.clone()],
                    version_vector: state.version_vector,
                    frontiers: state.frontiers,
                    received_at: update.received_at,
                    origins: vec![update.origin.clone()],
                },
            };
            let manifest = stored
                .validated_manifest()
                .map_err(|_| Error::bare(Code::CorruptState))?;
            manifest.set_peer_id(self.peer_id)?;
            let head = head
                .filter(|head| *head > 0)
                .ok_or_else(|| Error::bare(Code::CorruptState))?;
            workspace.archived = false;
            Some((repo, manifest, head))
        };
        let root = WorkspaceCatalogUnit::create_sealed(seal, request.intent.profile, self.peer_id)?;
        let workspace_root = RootCatalogUnitCommit {
            unit: workspace_basis.unit,
            snapshot: root.snapshot()?,
            expected_revision: None,
        };
        let profile = if !replay {
            request
                .intent
                .welcome
                .as_ref()
                .map(|fields| -> Result<NewProfile> {
                    let locale = Locale::parse(&fields.locale)
                        .ok_or_else(|| Error::bare(Code::InvalidRequest))?;
                    let mut profile = Profile::new(&fields.name, locale, at)?
                        .with_purpose(fields.purpose.as_deref())
                        .with_avatar(fields.avatar.as_deref())
                        .with_appearance(fields.icon.as_deref(), fields.color.as_deref());
                    profile.id = request.intent.profile;
                    let identity = IdentityManifest::create(&profile)?;
                    if let Some(name) = &fields.collaboration_display_name {
                        identity.set_collaboration_display_name(name)?;
                    }
                    let private = PrivateManifest::create(profile.id)?;
                    identity.set_peer_id(self.peer_id)?;
                    private.set_peer_id(self.peer_id)?;
                    Ok(NewProfile {
                        root: self.fresh_profile_unit(profile.id)?,
                        origin: (profile_origin_key(profile.id), ORIGIN_CREATED_HERE.into()),
                        profile,
                        identity: identity.export_snapshot()?,
                        private: private.export_snapshot()?,
                    })
                })
                .transpose()?
        } else {
            None
        };
        Ok((
            Publication {
                basis,
                workspace,
                seal: seal.clone(),
                workspace_root,
                profile,
                replay_root: replay.then_some(workspace_basis),
                welcome: request.intent.welcome.is_some(),
            },
            prepared,
        ))
    }
}
