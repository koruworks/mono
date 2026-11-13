// SPDX-License-Identifier: MPL-2.0

//! Original placed local identity for a separately scoped Live exchange.
use super::*;
use crate::collaboration::{Actor, Authority, FactId, Generation, Governance, Role};
use std::sync::Arc;

/// Captured before handshake bytes are derived. Reference signatures and the
/// remote endpoint proof remain the host's responsibility; this is not a peer
/// capability and cannot be constructed from a network body.
pub struct CollaboratorIdentity {
    pub workspace: WorkspaceId,
    pub genesis: FactId,
    pub actor: Actor,
    pub generation: Generation,
    manifest: LocalReadPublication,
    governance: Governance,
}

/// Peer reader at precisely the original placed reader's governance cut.
/// The host supplies this only after endpoint-bound mutual proof; its Authority
/// must describe that original peer session, not impersonate a local Actor.
pub struct CollaboratorRead {
    identity: Arc<CollaboratorIdentity>,
    actor: Actor,
    generation: Generation,
    role: Role,
}
impl CollaboratorRead {
    pub fn actor(&self) -> &Actor {
        &self.actor
    }
    pub fn generation(&self) -> Generation {
        self.generation
    }
    pub fn role(&self) -> Role {
        self.role
    }
    /// Worker-only derivation; no network publication is authorized here.
    pub fn governance(&self) -> &Governance {
        &self.identity.governance
    }
}

impl<C: Catalog, B: Backend> Store<C, B> {
    pub fn prepare_collaborator_identity(
        &mut self,
        workspace: WorkspaceId,
    ) -> Result<CollaboratorIdentity> {
        let mut local = self.local_client();
        let document = local.manifest_id(workspace)?;
        let admitted = local.admit_local(workspace, shared_local::Access::Read)?;
        let manifest = local.prepare_local_read_publication(workspace, document)?;
        let (receipt, governance) =
            local.read_shared_governance_unit(workspace, admitted.authority.as_ref())?;
        if manifest.actor() != Some(&admitted.actor) {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        if receipt.genesis_id != admitted.genesis
            || governance.version() != admitted.governance_version
        {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        Ok(CollaboratorIdentity {
            workspace,
            genesis: admitted.genesis,
            actor: admitted.actor,
            generation: admitted.generation,
            manifest,
            governance,
        })
    }

    pub fn prepare_collaborator_read(
        &mut self,
        identity: Arc<CollaboratorIdentity>,
        actor: Actor,
        generation: Generation,
        authority: &dyn Authority,
    ) -> Result<CollaboratorRead> {
        authority.check_current(identity.workspace, &actor)?;
        let projection = identity.governance.project(authority)?;
        let (current, _, role) = projection
            .members
            .get(&actor.profile)
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        let role = role.ok_or_else(|| Error::bare(Code::Forbidden))?;
        if *current != generation || projection.pin(actor.profile) != Some(actor.binding) {
            return Err(Error::bare(Code::Forbidden));
        }
        // Validation cannot fresh-admit an obsolete captured cut.
        self.publish_local_read_frame(&identity.manifest, &mut || Ok(()))?;
        Ok(CollaboratorRead {
            identity,
            actor,
            generation,
            role,
        })
    }

    /// Governance/read-request metadata only, after one async slot reserve.
    /// The original Manifest permit pins the exact projected peer membership;
    /// current session/peer authority surrounds its workspace/catalog effect.
    pub fn publish_collaborator_read(
        &mut self,
        read: &CollaboratorRead,
        authority: &dyn Authority,
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        authority.with_current(read.identity.workspace, &read.actor, &mut || {
            self.publish_local_read_frame(&read.identity.manifest, &mut || {
                authority.check_current(read.identity.workspace, &read.actor)?;
                publish()
            })
        })
    }

    /// Handshake/control metadata only. The caller must reserve its exact
    /// transport slot first and recheck the original Lifetime inside publish.
    /// This never authorizes Content or foreign governance bytes.
    pub fn publish_collaborator_identity(
        &mut self,
        identity: &CollaboratorIdentity,
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.publish_local_read_frame(&identity.manifest, publish)
    }
}
