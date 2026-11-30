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
    /// Fresh foreign proof subject, authoritative only while row_version still
    /// names the exact verified projection. Never an own-Profile substitution.
    claimant: Option<(Actor, Generation)>,
    pub(super) preview_slot: Option<(crate::admission::ClaimKey, Option<crate::admission::Claim>)>,
}

/// Only the closed tag17 candidate check uses this adapter. The enclosing
/// method has verified this exact format3 member/pin/generation at token VV;
/// the actual effect still uses the local custodian's barrier and that same
/// governance writer CAS. A's own-Profile authority cannot attest B's local
/// binding readiness. This adapter grants neither an effect nor activation.
struct BootstrapMemberCandidate<'a> {
    history: &'a dyn Authority,
    workspace: WorkspaceId,
    actor: &'a Actor,
}
impl Authority for BootstrapMemberCandidate<'_> {
    fn verify_history(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        message: &[u8],
        signature: &[u8],
    ) -> Result<()> {
        self.history
            .verify_history(workspace, actor, message, signature)
    }
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> Result<()> {
        if workspace == self.workspace && actor == self.actor {
            Ok(())
        } else {
            Err(refusal())
        }
    }
    fn check_activation(&self, _: &ActivationBasis) -> Result<()> {
        Err(refusal())
    }
    fn with_current(
        &self,
        _: WorkspaceId,
        _: &Actor,
        _: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        Err(refusal())
    }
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
    /// Tag17's sole foreign effect: a fresh authenticated current member's
    /// own exact signed profile. No reference insertion, Grant or role edit.
    /// The returned token is A's exact post-name VV, not B's replica VV.
    pub fn commit_bootstrap_member_profile(
        &mut self,
        token: &GovernancePublication,
        claimant: &Actor,
        generation: Generation,
        fact: &SignedFact,
        host: &crate::admission::workspace::Host,
        authority: &dyn Authority,
        check_session: &mut dyn FnMut() -> Result<()>,
    ) -> Result<GovernancePublication> {
        if fact.body.workspace != token.workspace
            || fact.body.governance != token.governance
            || fact.body.genesis != token.genesis
            || fact.body.actor != *claimant
            || fact.body.issuer_generation != generation
            || !matches!(fact.body.action, Action::SetMemberProfile(_))
            || token.claimant.as_ref() != Some(&(claimant.clone(), generation))
        {
            return Err(refusal());
        }
        check_session()?;
        let (receipt, held) = self.read_shared_governance_unit(token.workspace, authority)?;
        if receipt.genesis_id != token.genesis
            || held.version()
                != loro::VersionVector::decode(&token.row_version).map_err(|_| refusal())?
        {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let projection = held.project(authority)?;
        if !held.is_pinned()
            || projection.active_role(claimant.profile).is_none()
            || projection.pin(claimant.profile) != Some(claimant.binding)
            || projection.members.get(&claimant.profile).map(|m| m.0) != Some(generation)
        {
            return Err(refusal());
        }
        let candidate = if let Some(existing) = held.facts()?.get(&fact.id()?) {
            if existing != fact {
                return Err(refusal());
            }
            self.publish_governance_response(token, host, authority, check_session)?;
            held
        } else {
            let member = BootstrapMemberCandidate {
                history: authority,
                workspace: token.workspace,
                actor: claimant,
            };
            let candidate = held.with_fact(fact, &member)?;
            if candidate.project(&member)?.outcomes.get(&fact.id()?) != Some(&Outcome::Applied) {
                return Err(refusal());
            }
            let batch = authority_batch(
                token.governance,
                candidate.updates_since(&held.version())?,
                candidate.version().encode(),
                candidate.frontiers(),
                Timestamp::now(),
            );
            let decision = crate::collaboration::Decision::of(
                self.ledger.as_ref(),
                &candidate,
                crate::collaboration::DecisionKind::Addition,
            )?;
            let catalog = &self.catalog;
            let peer = self.peer_id;
            let repo = &mut self
                .open
                .get_mut(&token.workspace)
                .ok_or_else(refusal)?
                .repo;
            authority.with_current(token.workspace, &token.custodian, &mut || {
                repo.commit_member_profile(
                    &batch,
                    &held.version(),
                    &token.admission,
                    &mut || {
                        check_session()?;
                        authority.check_current(token.workspace, &token.custodian)?;
                        if activation_lifecycle(catalog, token.workspace, peer)? != token.lifecycle
                            || catalog
                                .admission_coordinator(token.admission.target)?
                                .as_ref()
                                != Some(&token.admission)
                        {
                            return Err(refusal());
                        }
                        let placement = super::workspace_admission::custodian_placement(
                            catalog,
                            token.workspace,
                            peer,
                        )?;
                        if host.custodian.acting(token.workspace, placement)? != token.custodian {
                            return Err(refusal());
                        }
                        Ok(())
                    },
                    &mut || decision.run(),
                )?;
                Ok(())
            })?;
            candidate
        };
        // If an independent supported writer changes governance after commit,
        // token construction refuses rather than blessing its later VV.
        let mut post = self.governance_publication(
            token.workspace,
            &receipt,
            &candidate,
            token.custodian.clone(),
            None,
        )?;
        post.claimant = token.claimant.clone();
        Ok(post)
    }
    /// Exact closed evidence discloses no governance. AlreadyMember may name
    /// only the authenticated holder of that exact historical generation's
    /// immutable pin; a newly self-signed reference for its Profile UUID is
    /// insufficient. Current read membership is not needed to recover one's
    /// own retained closure after removal, and no membership is created here.
    pub fn prepare_closed_admission_publication(
        &mut self,
        workspace: WorkspaceId,
        claimant: &Actor,
        result: &crate::admission::workspace::WorkspaceResult,
        host: &crate::admission::workspace::Host,
        authority: &dyn Authority,
    ) -> Result<GovernancePublication> {
        use crate::admission::workspace::{Closure, Decision};
        if result.request.claimant != claimant.profile
            || result.request.invitation.target != crate::admission::Target::Workspace(workspace)
        {
            return Err(refusal());
        }
        let custodian = self.workspace_admission_custodian(workspace, host)?;
        let (receipt, held) = self.read_shared_governance_unit(workspace, authority)?;
        let projection = held.project(authority)?;
        if projection.owner() != custodian.profile
            || projection.pin(custodian.profile) != Some(custodian.binding)
        {
            return Err(refusal());
        }
        match &result.decision {
            Decision::Closed {
                reason: Closure::AlreadyMember,
                membership: Some(generation),
            } => {
                let pin = match generation {
                    Generation::Initial
                        if receipt.genesis.body.basis.actor.profile == claimant.profile =>
                    {
                        Some(receipt.genesis.body.basis.actor.binding)
                    }
                    Generation::Granted(id) => {
                        held.facts()?
                            .get(id)
                            .and_then(|fact| match fact.body.action {
                                Action::Grant { target, pin, .. } if target == claimant.profile => {
                                    pin
                                }
                                _ => None,
                            })
                    }
                    _ => None,
                };
                if pin != Some(claimant.binding) {
                    return Err(refusal());
                }
            }
            Decision::Closed {
                reason: Closure::Expired | Closure::Cancelled,
                membership: None,
            } => {}
            _ => return Err(refusal()),
        }
        self.governance_publication(workspace, &receipt, &held, custodian, None)
    }
    /// Host authenticates the closed Bootstrap proof first. Capture uses the
    /// returned detached existing-only reader after releasing Store; the token
    /// is rechecked for every bounded queue publication, not a bearer grant.
    pub fn prepare_bootstrap_source(
        &mut self,
        workspace: WorkspaceId,
        claimant: &Actor,
        generation: Generation,
        host: &crate::admission::workspace::Host,
        authority: &dyn Authority,
    ) -> Result<(B::Workspace, ActivationReceipt, GovernancePublication)> {
        let custodian = self.workspace_admission_custodian(workspace, host)?;
        let (receipt, held) = self.read_shared_governance_unit(workspace, authority)?;
        let projection = held.project(authority)?;
        if projection.active_role(claimant.profile).is_none()
            || projection
                .members
                .get(&claimant.profile)
                .map(|member| member.0)
                != Some(generation)
            || projection.pin(claimant.profile) != Some(claimant.binding)
            || projection.owner() != custodian.profile
            || projection.pin(custodian.profile) != Some(custodian.binding)
        {
            return Err(refusal());
        }
        let mut token = self.governance_publication(workspace, &receipt, &held, custodian, None)?;
        token.claimant = Some((claimant.clone(), generation));
        let source = self.backend.prepare_bootstrap_source(workspace)?;
        Ok((source, receipt, token))
    }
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
            claimant: None,
            preview_slot: None,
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
        self.publish_governance_resources(token, host, authority, &[], publish)
    }
    pub fn publish_bootstrap_response(
        &mut self,
        token: &GovernancePublication,
        host: &crate::admission::workspace::Host,
        authority: &dyn Authority,
        resources: &[crate::bootstrap::ReadResource],
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        if token.claimant.is_none() {
            return Err(refusal());
        }
        self.publish_governance_resources(token, host, authority, resources, publish)
    }
    fn publish_governance_resources(
        &mut self,
        token: &GovernancePublication,
        host: &crate::admission::workspace::Host,
        authority: &dyn Authority,
        resources: &[crate::bootstrap::ReadResource],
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
            let mut recheck = || {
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
                // Admission writes share this Store serialization. The SQL
                // publication reservation independently fences governance.
                if let Some((key, observed)) = &token.preview_slot {
                    if catalog.admission_read(key)? != *observed {
                        return Err(refusal());
                    }
                }
                let placement =
                    super::workspace_admission::custodian_placement(catalog, workspace, peer)?;
                if host.custodian.acting(workspace, placement)? != token.custodian {
                    return Err(refusal());
                }
                Ok(())
            };
            if resources.is_empty() {
                repo.publish_governance(
                    token.genesis,
                    token.governance,
                    &token.row_version,
                    &token.admission,
                    &mut recheck,
                    publish,
                )
            } else {
                repo.publish_bootstrap(
                    token.genesis,
                    token.governance,
                    &token.row_version,
                    &token.admission,
                    resources,
                    &mut recheck,
                    publish,
                )
            }
        })
    }
    /// Internal legacy-adapter fence. Only the durable authority receipt marks
    /// sharing; private header text never does. This grants no reader access.
    pub fn has_shared_authority(&self, workspace: WorkspaceId) -> Result<bool> {
        self.workspace_including_deleted(workspace)?;
        self.backend.inspect_workspace_authority(workspace)
    }

    /// [`Self::has_shared_authority`], detached, for a workspace the caller
    /// just listed from the catalog in the same turn: this only names the
    /// storage; call the returned look outside every Store turn, so looking
    /// at many files never holds the Store. A workspace without storage
    /// fails when looked at, never here.
    pub fn prepare_shared_authority_look(
        &self,
        workspace: WorkspaceId,
    ) -> Result<super::PreparedAuthorityLook> {
        self.backend.prepare_workspace_authority_look(workspace)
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
            let before = crate::collaboration::manifest_head(&genesis.body)?;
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
                    .activate_shared(
                        &commit,
                        &mut || {
                            // Fresh catalog reads after SQLite owns the workspace
                            // write reservation. No Store mutex re-entry or catalog
                            // writer. Cosmetic placement is not authority input.
                            if activation_lifecycle(catalog, workspace, peer)? != lifecycle {
                                return Err(Error::bare(Code::IdempotencyConflict));
                            }
                            Ok(())
                        },
                        &mut || Ok(()),
                    )?,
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
        self.load_governance_opened(workspace, authority, false)
    }

    /// [`Self::load_governance`] for a caller that has already opened the
    /// workspace under its own lifecycle rule. The local admission is one: a
    /// live-only caller has refused a trashed workspace before it asks, and
    /// a former member's copy in the Trash (Remove copy's purge) must still
    /// be admitted to be purged.
    pub(super) fn load_governance_opened(
        &mut self,
        workspace: WorkspaceId,
        authority: &dyn Authority,
        include_deleted: bool,
    ) -> Result<Governance> {
        self.open_workspace_state(workspace, include_deleted)?;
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
        // The ledger owns format 3 governance: offer it this copy, and take
        // what it holds beyond it (see `collaboration::ledger`).
        let Some(ledger) = self.ledger.clone().filter(|_| governance.is_pinned()) else {
            return Ok(governance);
        };
        let genesis = receipt.genesis.clone();
        let document = genesis.body.governance;
        let missing = ledger.reconcile(&genesis, &governance.held()?)?;
        if missing.is_empty() {
            return Ok(governance);
        }
        let expected = governance.version();
        let candidate = governance.with_missing(&missing, authority)?;
        let batch = authority_batch(
            document,
            candidate.updates_since(&expected)?,
            candidate.version().encode(),
            candidate.frontiers(),
            Timestamp::now(),
        );
        // Already decided by the ledger: this installs it in the copy.
        self.open
            .get_mut(&workspace)
            .expect("opened above")
            .repo
            .commit_governance(&batch, &expected, &mut || Ok(()))?;
        tracing::info!(
            workspace = %workspace,
            facts = missing.facts.len(),
            "governance: the Store's copy took what the ledger held beyond it"
        );
        Ok(candidate)
    }

    /// The ledger says `workspace`'s governance changed (auth's gate): load
    /// the committed copy, which reconciles it with the ledger and installs
    /// whatever the ledger holds beyond it into the open copy, then follow
    /// the governance appearance onto the catalog row. A change made
    /// elsewhere reaches the copy this way. The cached open state is kept:
    /// the change also fires for this Store's own writes, and a flow that
    /// holds a prepared read of the open state (an admission, a publication)
    /// must not lose it underneath.
    pub fn refresh_shared_governance(
        &mut self,
        workspace: WorkspaceId,
        authority: &dyn Authority,
    ) -> Result<()> {
        self.shared_governance_projection(workspace, authority)
            .map(|_| ())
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
        self.follow_governance_appearance(workspace, &projection.appearance)?;
        Ok(projection)
    }

    /// Put governance's name, icon and color on the workspace's catalog row
    /// (trashed rows included), which is what every switcher, list and window
    /// title reads. Answers whether the row changed. Called after every
    /// governance commit; also a repair for a row left behind by a crash
    /// between a governance commit and this write.
    pub fn follow_governance_appearance(
        &mut self,
        workspace: WorkspaceId,
        appearance: &Appearance,
    ) -> Result<bool> {
        let mut row = self
            .catalog
            .workspace(workspace)?
            .ok_or_else(|| Error::bare(Code::WorkspaceNotFound))?;
        let same = row.name == appearance.name
            && row.icon == appearance.icon
            && row.color == appearance.color;
        if same {
            return Ok(false);
        }
        row.rename(&appearance.name)?;
        row.icon = appearance.icon.clone();
        row.color = appearance.color.clone();
        self.catalog.put_workspace(&row)?;
        Ok(true)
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

    /// Plan a member change by `actor` against the workspace's governance as
    /// it stands, whichever device wrote it: the one fact to sign, nothing
    /// (already in effect), or a refusal a person reads. Never writes. The
    /// signed fact is committed, and checked again, by
    /// [`Self::apply_governance_fact`].
    pub fn plan_member_change(
        &mut self,
        workspace: WorkspaceId,
        actor: &crate::collaboration::Actor,
        change: crate::collaboration::MemberChange,
        authority: &dyn Authority,
    ) -> Result<
        std::result::Result<crate::collaboration::MemberPlan, crate::collaboration::MemberRefusal>,
    > {
        self.workspace(workspace)?;
        self.load_governance(workspace, authority)?
            .plan_member_change(actor, change, authority)
    }

    /// Plan the Owner's change of a shared workspace's name, icon and color
    /// by `actor` (`Governance::plan_appearance`): the one `SetAppearance`
    /// fact to sign, nothing (already the projected appearance), or a
    /// refusal. Never writes. The signed fact is committed, and checked
    /// again, by [`Self::apply_governance_fact`], whose catalog repair is
    /// what every switcher row and window title then shows.
    pub fn plan_appearance_change(
        &mut self,
        workspace: WorkspaceId,
        actor: &crate::collaboration::Actor,
        change: crate::collaboration::AppearanceChange,
        authority: &dyn Authority,
    ) -> Result<
        std::result::Result<crate::collaboration::MemberPlan, crate::collaboration::MemberRefusal>,
    > {
        self.workspace(workspace)?;
        self.load_governance(workspace, authority)?
            .plan_appearance(actor, change, authority)
    }

    /// Plan the current placement Profile's shared appearance. After name
    /// confirmation, participant labels follow its current Profile name.
    pub fn plan_member_profile_refresh(
        &mut self,
        workspace: WorkspaceId,
        actor: &Actor,
        authority: &dyn Authority,
    ) -> Result<std::result::Result<MemberPlan, MemberRefusal>> {
        if self.workspace(workspace)?.owner != actor.profile {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let crate::profile_units::PublicIdentityState::Ready(identity) =
            self.profile_public_identity(actor.profile)?
        else {
            return Err(Error::bare(Code::InvalidRequest));
        };
        let member = MemberProfile {
            icon: identity.icon().map(str::to_owned),
            name: identity.display_name().to_owned(),
            color: identity.color().map(str::to_owned),
        };
        self.load_governance(workspace, authority)?
            .plan_member_profile(actor, member, authority)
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
            if !candidate.project(authority)?.applied_all([fact.id()?]) {
                return Err(Error::bare(Code::Forbidden));
            }
            Some((
                authority_batch(
                    fact.body.governance,
                    candidate.updates_since(&expected)?,
                    candidate.version().encode(),
                    candidate.frontiers(),
                    at,
                ),
                crate::collaboration::Decision::of(
                    self.ledger.as_ref(),
                    &candidate,
                    crate::collaboration::DecisionKind::Addition,
                )?,
            ))
        };
        let committed = authority.with_current(workspace, &fact.body.actor, &mut || {
            authority.check_current(workspace, &fact.body.actor)?;
            self.workspace(workspace)?;
            if let Some((batch, decision)) = &batch {
                self.open
                    .get_mut(&workspace)
                    .expect("opened")
                    .repo
                    .commit_governance(batch, &expected, &mut || decision.run())?;
            }
            Ok(())
        });
        if committed.is_err()
            && batch
                .as_ref()
                .is_some_and(|(_, decision)| decision.accepted())
        {
            // The ledger holds the fact and the copy does not: nothing cached
            // of the copy may stand, and the next load reconciles them.
            self.open.remove(&workspace);
        }
        committed?;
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
