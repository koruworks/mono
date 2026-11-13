// SPDX-License-Identifier: MPL-2.0

//! Internal authority entry points only. No public route calls these before
//! scoped ingress, unique activation custody and Profile bindings are supplied.

use super::*;
use crate::collaboration::*;

/// Store-created authorization for publication of one immutable governance
/// response. Private fields prevent caller-supplied cuts from becoming an allow.
/// Every queued frame must recheck it; any governance change refuses cheaply.
pub struct GovernancePublication {
    workspace: WorkspaceId,
    genesis: FactId,
    governance: DocumentId,
    row_version: Vec<u8>,
    custodian: Actor,
    lifecycle: ActivationLifecycleBasis,
    pub(super) admission: crate::admission::Coordinator,
    expires_at_ms: Option<i64>,
}

#[derive(PartialEq)]
pub(crate) struct ActivationLifecycleBasis {
    scope: crate::ids::UserScopeId,
    workspace: WorkspaceId,
    root: Option<(
        BTreeMap<crate::ids::DeletionId, crate::root_catalog::DeletionRecord>,
        BTreeMap<crate::ids::RestoreId, crate::root_catalog::RestoreRecord>,
        BTreeMap<crate::ids::DeletionId, crate::root_catalog::PurgeRecord>,
    )>,
}

pub(crate) fn activation_lifecycle<C: Catalog>(
    catalog: &C,
    workspace: WorkspaceId,
    peer: u64,
) -> Result<ActivationLifecycleBasis> {
    let row = catalog
        .workspace(workspace)?
        .ok_or_else(|| Error::bare(Code::WorkspaceNotFound))?;
    if row.deleted_at.is_some() {
        return Err(Error::bare(Code::WorkspaceNotFound));
    }
    let scope = catalog.local_user_scope()?;
    let address = crate::root_catalog::CatalogUnitRef::Workspace { workspace };
    let unit = super::root_move::effective_unit::<crate::root_catalog::WorkspaceCatalogUnit>(
        address,
        catalog.root_catalog_unit(scope, address)?.as_ref(),
        catalog.root_catalog_overlay(scope, address)?.as_ref(),
        peer,
    )?;
    let root = unit
        .map(|unit| {
            if !unit.is_live() || !unit.compatibility().writable() {
                return Err(Error::bare(Code::WorkspaceNotFound));
            }
            Ok((unit.deletions(), unit.restores(), unit.purged()))
        })
        .transpose()?;
    Ok(ActivationLifecycleBasis {
        scope,
        workspace,
        root,
    })
}

impl<C: Catalog, B: Backend> Store<C, B> {
    /// Internal admitted-response capture. Host must authenticate the remote
    /// claimant separately; current pinned membership is required here.
    pub fn prepare_governance_publication(
        &mut self,
        workspace: WorkspaceId,
        claimant: &Actor,
        host: &crate::admission::workspace::Host,
        authority: &dyn Authority,
    ) -> Result<(ActivationReceipt, Vec<u8>, GovernancePublication)> {
        let custodian = self.workspace_admission_custodian(workspace, host)?;
        let (receipt, held) = self.read_shared_governance_unit(workspace, authority)?;
        let projection = held.project(authority)?;
        if projection.active_role(claimant.profile).is_none()
            || projection.pin(claimant.profile) != Some(claimant.binding)
            || projection.owner() != custodian.profile
            || projection.pin(custodian.profile) != Some(custodian.binding)
        {
            return Err(refusal());
        }
        let token = self.governance_publication(workspace, &receipt, &held, custodian, None)?;
        Ok((receipt, held.snapshot()?, token))
    }

    pub(super) fn governance_publication(
        &mut self,
        workspace: WorkspaceId,
        receipt: &ActivationReceipt,
        held: &Governance,
        custodian: Actor,
        expires_at_ms: Option<i64>,
    ) -> Result<GovernancePublication> {
        let governance = receipt.genesis.body.governance;
        let row_version = self.open[&workspace]
            .repo
            .document(governance)?
            .ok_or_else(refusal)?
            .version_vector;
        let current = if row_version.is_empty() {
            loro::VersionVector::default()
        } else {
            loro::VersionVector::decode(&row_version).map_err(|_| refusal())?
        };
        if current != held.version() {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let admission = self.admission_fence(workspace)?.ok_or_else(refusal)?;
        if admission.status != crate::admission::Status::Active
            || self.admission_coordinator(admission.target)?.as_ref() != Some(&admission)
        {
            return Err(refusal());
        }
        Ok(GovernancePublication {
            workspace,
            genesis: receipt.genesis_id,
            governance,
            row_version,
            custodian,
            lifecycle: activation_lifecycle(&self.catalog, workspace, self.peer_id)?,
            admission,
            expires_at_ms,
        })
    }

    /// The bounded queue-publication boundary, called with one already reserved
    /// frame slot. Callback must only synchronously enqueue; never wait, reenter
    /// Store, sign, or perform network I/O. No projection replay per frame.
    pub fn publish_governance_response(
        &mut self,
        token: &GovernancePublication,
        host: &crate::admission::workspace::Host,
        authority: &dyn Authority,
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        let workspace = token.workspace;
        if activation_lifecycle(&self.catalog, workspace, self.peer_id)? != token.lifecycle
            || self.workspace_admission_custodian(workspace, host)? != token.custodian
        {
            return Err(refusal());
        }
        self.open_workspace_state(workspace, false)?;
        let open = &self.open[&workspace];
        if open.shared.as_ref().map(|receipt| receipt.genesis_id) != Some(token.genesis)
            || open
                .repo
                .document(token.governance)?
                .ok_or_else(refusal)?
                .version_vector
                != token.row_version
        {
            return Err(refusal());
        }
        let catalog = &self.catalog;
        let peer = self.peer_id;
        let repo = &mut self.open.get_mut(&workspace).ok_or_else(refusal)?.repo;
        authority.with_current(workspace, &token.custodian, &mut || {
            authority.check_current(workspace, &token.custodian)?;
            repo.publish_governance(
                token.genesis,
                token.governance,
                &token.row_version,
                &token.admission,
                &mut || {
                    if catalog
                        .admission_coordinator(token.admission.target)?
                        .as_ref()
                        != Some(&token.admission)
                        || token.expires_at_ms.is_some_and(|expiry| {
                            host.evidence.now_ms().map_or(true, |now| now >= expiry)
                        })
                    {
                        return Err(refusal());
                    }
                    if activation_lifecycle(catalog, workspace, peer)? != token.lifecycle {
                        return Err(refusal());
                    }
                    let placement =
                        super::workspace_admission::custodian_placement(catalog, workspace, peer)?;
                    if host.custodian.acting(workspace, placement)? != token.custodian {
                        return Err(refusal());
                    }
                    Ok(())
                },
                publish,
            )
        })
    }
    /// Internal legacy-adapter fence. Only the durable authority receipt marks
    /// sharing; private header text never does. This grants no reader access.
    pub fn has_shared_authority(&self, workspace: WorkspaceId) -> Result<bool> {
        self.workspace_including_deleted(workspace)?;
        self.backend.inspect_workspace_authority(workspace)
    }

    /// Legacy private event publication only. Preparation captures a noncreating
    /// backend handle; callers acquire the returned reservation outside Store.
    pub fn prepare_private_workspace_read(
        &self,
        workspace: WorkspaceId,
    ) -> Result<PreparedWorkspaceRead> {
        self.workspace_including_deleted(workspace)?;
        let prepared = self.backend.prepare_private_workspace_read(workspace)?;
        // The reservation refuses with `read_only` when it finds the
        // workspace's authority metadata, which only a shared workspace has.
        Ok(Box::new(move || {
            prepared().map_err(|error| {
                if error.code() == Code::ReadOnly {
                    crate::shared_local::Refused::Events.error()
                } else {
                    error
                }
            })
        }))
    }

    /// Flush the existing manifest before asking the Agent to sign. Caller owns
    /// the request/resource IDs through retries; no durable half-activation.
    pub fn prepare_shared_activation(
        &mut self,
        basis: ActivationBasis,
        request_id: [u8; 16],
        governance: DocumentId,
        authority: &dyn Authority,
        at: Timestamp,
    ) -> Result<GenesisBody> {
        let evidence = self.workspace_activation_evidence(basis.workspace)?;
        authority.check_sealed_activation(&basis, &evidence)?;
        authority.check_current(basis.workspace, &basis.actor)?;
        self.workspace(basis.workspace)?;
        activation_lifecycle(&self.catalog, basis.workspace, self.peer_id)?;
        self.ensure_open(basis.workspace)?;
        let pending: Vec<_> = self.open[&basis.workspace]
            .windows
            .keys()
            .copied()
            .collect();
        for document in pending {
            self.flush(basis.workspace, document, at)?;
        }
        let open = &self.open[&basis.workspace];
        // Full history inspection occurs once at the private-to-shared boundary;
        // editor-writable headers never confer authority on ordinary imports.
        if open.manifest.has_shared_history() {
            return Err(Error::bare(Code::Forbidden));
        }
        require_complete_manifest(&open.repo, open.manifest_id, &open.manifest.version())?;
        if governance == open.manifest_id || open.repo.document(governance)?.is_some() {
            return Err(Error::bare(Code::DocumentExists));
        }
        let appearance = Appearance {
            name: open
                .manifest
                .name()
                .ok_or_else(|| Error::bare(Code::CorruptState))?,
            icon: open.manifest.icon(),
            color: open.manifest.color(),
        };
        appearance.validate()?;
        Ok(GenesisBody {
            initial_attachments: None,
            invitations: None,
            basis,
            request_id,
            manifest: open.manifest_id,
            governance,
            manifest_version: open.manifest.version().encode(),
            appearance,
        })
    }

    pub fn activate_shared_workspace(
        &mut self,
        genesis: &SignedGenesis,
        authority: &dyn Authority,
        at: Timestamp,
    ) -> Result<ActivationReceipt> {
        if genesis.body.initial_attachments.is_some() {
            return Err(Error::bare(Code::Forbidden));
        }
        let workspace = genesis.body.basis.workspace;
        let mut result = None;
        authority.with_current(workspace, &genesis.body.basis.actor, &mut || {
            // Read again inside the fence: a move since the prepare refuses.
            let evidence = self.workspace_activation_evidence(workspace)?;
            authority.check_sealed_activation(&genesis.body.basis, &evidence)?;
            // Recheck lifecycle after the signing wait, before returning a retry.
            self.workspace(workspace)?;
            activation_lifecycle(&self.catalog, workspace, self.peer_id)?;
            self.open_workspace_state(workspace, false)?;
            if let Some(existing) = self.open[&workspace].repo.shared_activation()? {
                if existing.genesis != *genesis {
                    return Err(Error::bare(Code::IdempotencyConflict));
                }
                result = Some(existing);
                return Ok(());
            }
            if self.open[&workspace]
                .windows
                .values()
                .any(|window| !window.is_empty())
            {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
            let before = genesis.body.manifest_head()?;
            let open = &self.open[&workspace];
            if open.manifest.has_shared_history() {
                return Err(Error::bare(Code::Forbidden));
            }
            require_complete_manifest(&open.repo, open.manifest_id, &open.manifest.version())?;
            if open.manifest_id != genesis.body.manifest || open.manifest.version() != before {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
            let appearance = Appearance {
                name: open
                    .manifest
                    .name()
                    .ok_or_else(|| Error::bare(Code::CorruptState))?,
                icon: open.manifest.icon(),
                color: open.manifest.color(),
            };
            if appearance != genesis.body.appearance {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
            let governance = Governance::create(genesis, self.peer_id, authority)?;
            let receipt = ActivationReceipt {
                genesis: genesis.clone(),
                genesis_id: genesis.id()?,
            };
            let manifest = Manifest::from_snapshot(&open.manifest.export_snapshot()?)?;
            manifest.set_peer_id(self.peer_id)?;
            manifest.stamp_shared(genesis.body.governance, receipt.genesis_id)?;
            let descriptors = descriptors_for(&manifest, &receipt)?;
            for descriptor in &descriptors {
                if descriptor.kind == ResourceKind::Content
                    && self
                        .catalog
                        .locate(descriptor.resource)?
                        .is_some_and(|owner| owner != workspace)
                {
                    return Err(Error::bare(Code::Forbidden));
                }
            }
            let commit = ActivationCommit {
                sealed: None,
                receipt,
                descriptors,
                manifest_update: authority_batch(
                    genesis.body.manifest,
                    manifest.export_snapshot()?,
                    manifest.version().encode(),
                    manifest.frontiers().encode(),
                    at,
                ),
                governance_update: authority_batch(
                    genesis.body.governance,
                    governance.snapshot()?,
                    governance.version().encode(),
                    governance.frontiers(),
                    at,
                ),
            };
            let lifecycle = activation_lifecycle(&self.catalog, workspace, self.peer_id)?;
            let catalog = &self.catalog;
            let peer = self.peer_id;
            result = Some(
                self.open
                    .get_mut(&workspace)
                    .expect("opened")
                    .repo
                    .activate_shared(&commit, &mut || {
                        // Fresh catalog reads after SQLite owns the workspace
                        // write reservation. No Store mutex re-entry or catalog
                        // writer. Cosmetic placement is not authority input.
                        if activation_lifecycle(catalog, workspace, peer)? != lifecycle {
                            return Err(Error::bare(Code::IdempotencyConflict));
                        }
                        Ok(())
                    })?,
            );
            Ok(())
        })?;
        let receipt = result.ok_or_else(|| Error::bare(Code::Internal))?;
        // Repair is after the atomic authority commit. If it fails, retry reads
        // the same receipt and repairs again; it never mints another genesis.
        self.open.remove(&workspace);
        self.shared_governance_projection(workspace, authority)?;
        Ok(receipt)
    }

    pub(super) fn load_governance(
        &mut self,
        workspace: WorkspaceId,
        authority: &dyn Authority,
    ) -> Result<Governance> {
        self.open_workspace_state(workspace, false)?;
        let open = &self.open[&workspace];
        let receipt = open
            .shared
            .as_ref()
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        let state = open
            .repo
            .document(receipt.genesis.body.governance)?
            .ok_or_else(|| Error::bare(Code::CorruptState))?;
        if state.kind != DocumentKind::Governance {
            return Err(Error::bare(Code::CorruptState));
        }
        let opened = open_document(&open.repo, receipt.genesis.body.governance)?;
        // A recovered authority cut cannot silently stand in for the committed
        // genesis/fact set. Retain recovery bytes and require explicit recovery.
        let crate::ports::Opened::Normal(live) = opened else {
            return Err(Error::bare(Code::CorruptState));
        };
        let governance = Governance::from_snapshot(&live.export_snapshot()?, receipt, authority)?;
        governance.set_peer_id(self.peer_id)?;
        Ok(governance)
    }

    /// Trusted internal projection. This is not a scoped reader API: P02b must
    /// authorize the requesting principal before exposing any of this data.
    pub fn shared_governance_projection(
        &mut self,
        workspace: WorkspaceId,
        authority: &dyn Authority,
    ) -> Result<GovernanceProjection> {
        let projection = self
            .load_governance(workspace, authority)?
            .project(authority)?;
        let mut row = self
            .catalog
            .workspace(workspace)?
            .ok_or_else(|| Error::bare(Code::WorkspaceNotFound))?;
        if row.name != projection.appearance.name
            || row.icon != projection.appearance.icon
            || row.color != projection.appearance.color
        {
            row.rename(&projection.appearance.name)?;
            row.icon = projection.appearance.icon.clone();
            row.color = projection.appearance.color.clone();
            self.catalog.put_workspace(&row)?;
        }
        Ok(projection)
    }

    /// Trusted host retry/recovery input, validated against the stored unit.
    /// This is not a public reader; authorize the current local member before
    /// disclosing either the receipt or its projection.
    pub fn shared_activation_receipt(
        &mut self,
        workspace: WorkspaceId,
        authority: &dyn Authority,
    ) -> Result<ActivationReceipt> {
        self.load_governance(workspace, authority)?;
        self.open[&workspace]
            .shared
            .clone()
            .ok_or_else(|| Error::bare(Code::Forbidden))
    }

    /// Read-only host projection: unlike appearance reconciliation, this
    /// never publishes a catalog repair or a governance operation.
    pub fn read_shared_governance(
        &mut self,
        workspace: WorkspaceId,
        authority: &dyn Authority,
    ) -> Result<(ActivationReceipt, GovernanceProjection)> {
        let held = self.load_governance(workspace, authority)?;
        let projection = held.project(authority)?;
        let receipt = self.open[&workspace]
            .shared
            .clone()
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        Ok((receipt, projection))
    }

    /// Host-internal verified immutable governance cut. This is not a reader
    /// authorization or a network preview: the host must authorize the caller
    /// before exposing any part of the unit. Invitation preparation needs the
    /// exact retained bodies for idempotent retries, not only their projection.
    pub fn read_shared_governance_unit(
        &mut self,
        workspace: WorkspaceId,
        authority: &dyn Authority,
    ) -> Result<(ActivationReceipt, Governance)> {
        let held = self.load_governance(workspace, authority)?;
        let receipt = self.open[&workspace]
            .shared
            .clone()
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        Ok((receipt, held))
    }

    /// The local signed authority path. Imported reader-carried facts will use
    /// the separate staged ingress contract in P02b; no ordinary route reaches it.
    ///
    /// Known seam, deliberately not guarded here: this also accepts the exact
    /// Grant body prepared for an invitation admission. Committed this way it
    /// creates a membership with no admission result, and that admission then
    /// closes as AlreadyMember, consuming a OneOff slot. There is no
    /// production caller; any future caller that carries admission Grants must
    /// go through `workspace_admission_commit` instead. Telling an admission
    /// Grant apart would need a marker in the signed fact, which this slice
    /// does not freeze.
    pub fn apply_governance_fact(
        &mut self,
        fact: &SignedFact,
        authority: &dyn Authority,
        at: Timestamp,
    ) -> Result<GovernanceProjection> {
        self.apply_governance(fact, None, authority, at)
    }

    /// [`Self::apply_governance_fact`] for a governance format 3 Grant, with
    /// the admitted member's binding reference, which the Grant pins and the
    /// unit then carries. Committed only if the Grant applies: a reference
    /// enters the map only with a Grant the membership model allows.
    pub fn apply_governance_grant(
        &mut self,
        fact: &SignedFact,
        reference: &crate::profile_units::binding::BindingReference,
        authority: &dyn Authority,
        at: Timestamp,
    ) -> Result<GovernanceProjection> {
        self.apply_governance(fact, Some(reference), authority, at)
    }

    /// Whether `body`, once its actor has signed it, would be applied now by
    /// [`Self::apply_governance_fact`], or by [`Self::apply_governance_grant`]
    /// with `reference` (a format 3 Grant's admitted member): the same
    /// workspace, governance unit and checks, except the candidate's own
    /// signature (`Governance::would_apply`). Never writes. For a signer that
    /// asks a device to sign only a fact the Store would apply; the signed
    /// fact is then committed, and checked again, by the apply path.
    pub fn check_governance_candidate(
        &mut self,
        body: &crate::collaboration::FactBody,
        reference: Option<&crate::profile_units::binding::BindingReference>,
        authority: &dyn Authority,
    ) -> Result<()> {
        self.workspace(body.workspace)?;
        self.load_governance(body.workspace, authority)?
            .would_apply(body, reference, authority)
    }

    fn apply_governance(
        &mut self,
        fact: &SignedFact,
        reference: Option<&crate::profile_units::binding::BindingReference>,
        authority: &dyn Authority,
        at: Timestamp,
    ) -> Result<GovernanceProjection> {
        let workspace = fact.body.workspace;
        self.workspace(workspace)?;
        let held = self.load_governance(workspace, authority)?;
        let expected = held.version();
        // Complete replay can grow with retained history. Prepare outside the
        // current-authority fence; the durable CAS below refuses any intervening
        // governance change instead of carrying a stale allow into the commit.
        let batch = if held.facts()?.get(&fact.id()?) == Some(fact) {
            None
        } else {
            let candidate = match reference {
                Some(reference) => held.with_grant(fact, reference, authority)?,
                None => held.with_fact(fact, authority)?,
            };
            if candidate.project(authority)?.outcomes.get(&fact.id()?) != Some(&Outcome::Applied) {
                return Err(Error::bare(Code::Forbidden));
            }
            Some(authority_batch(
                fact.body.governance,
                candidate.updates_since(&expected)?,
                candidate.version().encode(),
                candidate.frontiers(),
                at,
            ))
        };
        authority.with_current(workspace, &fact.body.actor, &mut || {
            authority.check_current(workspace, &fact.body.actor)?;
            self.workspace(workspace)?;
            if let Some(batch) = &batch {
                self.open
                    .get_mut(&workspace)
                    .expect("opened")
                    .repo
                    .commit_governance(batch, &expected)?;
            }
            Ok(())
        })?;
        self.shared_governance_projection(workspace, authority)
    }
}

pub(super) fn authority_batch(
    document: DocumentId,
    snapshot: Vec<u8>,
    version_vector: Vec<u8>,
    frontiers: Vec<u8>,
    at: Timestamp,
) -> crate::ports::UpdateBatch {
    crate::ports::UpdateBatch {
        document,
        updates: vec![snapshot],
        version_vector,
        frontiers,
        received_at: at,
        origins: vec![crate::ports::UpdateOrigin::Store],
    }
}

fn require_complete_manifest(
    repo: &impl WorkspaceRepo,
    manifest: DocumentId,
    version: &loro::VersionVector,
) -> Result<()> {
    // A successful private import can acknowledge bytes without applying them.
    // Sealing that journal must not strand causally pending metadata. Read the
    // retained raw frames only at this one-time authority transition.
    for frame in repo.updates_after(manifest, None)? {
        let metadata = loro::LoroDoc::decode_import_blob_meta(&frame.bytes, true)
            .map_err(|_| Error::bare(Code::CorruptState))?;
        if !version.includes_vv(&metadata.partial_end_vv) {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
    }
    Ok(())
}
