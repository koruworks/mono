// SPDX-License-Identifier: MPL-2.0

//! Original placed local identity for a separately scoped Live exchange.
use super::*;
use crate::collaboration::{
    Actor, Authority, FactId, Generation, Governance, Role, check_actor_reference,
};
use crate::profile_units::binding::BindingReference;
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

/// One other member as the captured governance cut states it: the generation
/// it holds, its role and the reference its membership is pinned to. Read
/// from the cut alone; it says nothing about who is at the other end of a
/// connection until a proof made with the reference's key says so.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CollaboratorMember {
    pub generation: Generation,
    pub role: Role,
    pub reference: BindingReference,
}

impl CollaboratorIdentity {
    /// `profile` as an active member of exactly this captured cut, pinned to a
    /// reference the cut's own map holds. The local Actor's own Profile is
    /// never another member: a session with oneself is refused. Format 3
    /// only; earlier formats carry no pins and can hold no other person.
    pub fn member(
        &self,
        profile: crate::ProfileId,
        authority: &dyn Authority,
    ) -> Result<CollaboratorMember> {
        let refused = || Error::bare(Code::Forbidden);
        if profile == self.actor.profile || !self.governance.is_pinned() {
            return Err(refused());
        }
        let projection = self.governance.project(authority)?;
        let (generation, _, role) = projection.members.get(&profile).ok_or_else(refused)?;
        let role = role.ok_or_else(refused)?;
        let pin = projection.pin(profile).ok_or_else(refused)?;
        let reference = self
            .governance
            .references()?
            .remove(&pin)
            .ok_or_else(refused)?;
        let actor = Actor {
            profile,
            device: reference.actor().device,
            binding: pin,
        };
        check_actor_reference(&reference, &actor).map_err(|_| refused())?;
        Ok(CollaboratorMember {
            generation: *generation,
            role,
            reference,
        })
    }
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

    /// `actor` must be exactly the member the captured cut pins: its Profile
    /// active at `generation`, its binding the pin and its device the one the
    /// pinned reference names. Never the local Actor's own Profile.
    pub fn prepare_collaborator_read(
        &mut self,
        identity: Arc<CollaboratorIdentity>,
        actor: Actor,
        generation: Generation,
        authority: &dyn Authority,
    ) -> Result<CollaboratorRead> {
        authority.check_current(identity.workspace, &actor)?;
        let member = identity.member(actor.profile, authority)?;
        check_actor_reference(&member.reference, &actor)
            .map_err(|_| Error::bare(Code::Forbidden))?;
        if member.generation != generation {
            return Err(Error::bare(Code::Forbidden));
        }
        // Validation cannot fresh-admit an obsolete captured cut.
        self.publish_local_read_frame(&identity.manifest, &mut || Ok(()))?;
        Ok(CollaboratorRead {
            identity,
            actor,
            generation,
            role: member.role,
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
