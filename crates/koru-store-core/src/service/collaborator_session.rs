// SPDX-License-Identifier: MPL-2.0

//! Original placed local identity for a separately scoped Live exchange.
use super::*;
use crate::collaboration::{
    Actor, Authority, FactId, Generation, Governance, Role, check_actor_reference,
};
use crate::profile_units::binding::BindingReference;
use std::collections::BTreeMap;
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
    /// Every other active member of this cut, derived from one projection
    /// the first time anyone asks and reused afterwards: the cut is fixed, so
    /// a second projection could only repeat the first. Projected by the
    /// first caller, which is never inside the Store mutex in the host.
    members: std::sync::OnceLock<BTreeMap<crate::ProfileId, CollaboratorMember>>,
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
        if profile == self.actor.profile {
            return Err(Error::bare(Code::Forbidden));
        }
        self.members(authority)?
            .get(&profile)
            .cloned()
            .ok_or_else(|| Error::bare(Code::Forbidden))
    }

    /// Every other active member of exactly this captured cut, each pinned
    /// to a reference the cut's own map holds; never the local Actor's own
    /// Profile. A member whose pin or reference is missing or does not match
    /// is left out. Projected once per identity (see the field); format 3
    /// only, and format 3 verifies from the unit alone, so `authority` cannot
    /// change the answer.
    pub fn members(
        &self,
        authority: &dyn Authority,
    ) -> Result<&BTreeMap<crate::ProfileId, CollaboratorMember>> {
        if let Some(members) = self.members.get() {
            return Ok(members);
        }
        if !self.governance.is_pinned() {
            return Err(Error::bare(Code::Forbidden));
        }
        let projection = self.governance.project(authority)?;
        let mut references = self.governance.references()?;
        let mut members = BTreeMap::new();
        for (profile, (generation, _, role)) in &projection.members {
            let (Some(role), Some(pin)) = (role, projection.pin(*profile)) else {
                continue;
            };
            if *profile == self.actor.profile {
                continue;
            }
            let Some(reference) = references.remove(&pin) else {
                continue;
            };
            let actor = Actor {
                profile: *profile,
                device: reference.actor().device,
                binding: pin,
            };
            if check_actor_reference(&reference, &actor).is_err() {
                continue;
            }
            members.insert(
                *profile,
                CollaboratorMember {
                    generation: *generation,
                    role: *role,
                    reference,
                },
            );
        }
        // A racing first caller may have set it; both computed the same cut.
        let _ = self.members.set(members);
        self.members
            .get()
            .ok_or_else(|| Error::bare(Code::Internal))
    }

    /// The governance position this identity was captured at.
    pub fn version(&self) -> loro::VersionVector {
        self.governance.version()
    }

    /// The captured unit. Worker-only derivation, to build what this side
    /// sends; it reaches the network only through a fence.
    pub fn governance(&self) -> &Governance {
        &self.governance
    }

    fn genesis_governance(&self) -> Result<DocumentId> {
        Ok(self.governance.genesis()?.body.governance)
    }

    /// What this cut's `GovernanceHave` names: the cut over its full signed
    /// material and the id of every fact it holds, in order. For the caller
    /// to compute once per capture, off the Store mutex; it grants nothing,
    /// and it reaches the network only through the read fence.
    pub fn have(&self) -> Result<(crate::collaborator_live::GovernanceCut, Vec<FactId>)> {
        Ok((
            crate::collaborator_live::GovernanceCut::of_governance(&self.governance)?,
            self.governance.facts()?.into_keys().collect(),
        ))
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
    pub(super) fn manifest_permit(&self) -> &LocalReadPublication {
        &self.identity.manifest
    }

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

    /// What the peer of this read sent, judged by the conservative live rule
    /// against this read's own cut (`Governance::foreign_candidate`): the
    /// peer's Actor and generation as the proofs established them. Pure; call
    /// it outside the Store mutex. `authority` only feeds the projection.
    pub fn foreign_candidate(
        &self,
        material: &crate::collaborator_live::governance::Material,
        authority: &dyn Authority,
    ) -> std::result::Result<
        Option<crate::collaboration::ForeignCandidate>,
        crate::collaboration::ForeignRefusal,
    > {
        self.identity.governance.foreign_candidate(
            &material.genesis,
            &material.references,
            &material.facts,
            &self.actor,
            self.generation,
            authority,
        )
    }

    /// [`Self::foreign_candidate`] for a terminal transfer whose loss fact is
    /// `loss`: the loss judged as the peer's own, the rest of its closure as
    /// history (`Governance::foreign_terminal_candidate`).
    pub fn foreign_terminal_candidate(
        &self,
        material: &crate::collaborator_live::governance::Material,
        loss: FactId,
        authority: &dyn Authority,
    ) -> std::result::Result<
        Option<crate::collaboration::ForeignCandidate>,
        crate::collaboration::ForeignRefusal,
    > {
        self.identity.governance.foreign_terminal_candidate(
            &material.genesis,
            &material.references,
            &material.facts,
            &self.actor,
            self.generation,
            loss,
            authority,
        )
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
            members: std::sync::OnceLock::new(),
        })
    }

    /// The governance position the placed local member is admitted at now,
    /// to tell whether an identity captured earlier is still current. Reads
    /// the stored position; it projects only when that position moved since
    /// the last local admission, as every local read does. Refuses when the
    /// local member is not a current member of a shared workspace.
    pub fn collaborator_version(&mut self, workspace: WorkspaceId) -> Result<loro::VersionVector> {
        let mut local = self.local_client();
        Ok(local
            .ensure_member_open(workspace, shared_local::Access::Read)?
            .ok_or_else(|| Error::bare(Code::Forbidden))?
            .governance_version)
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
        // Validation cannot fresh-admit an obsolete captured cut. Unrelated
        // catalog writes since the capture only refresh the original basis.
        self.refresh_local_read_publication(&identity.manifest)?;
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
        // Worker-only refresh of the original basis, never fresh admission:
        // unrelated catalog writes need not end a long-lived session.
        self.refresh_local_read_publication(&read.identity.manifest)?;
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
        self.refresh_local_read_publication(&identity.manifest)?;
        self.publish_local_read_frame(&identity.manifest, publish)
    }

    /// Whether `workspace` is shared, answered only if the Store already
    /// holds it open: no file is opened. `None` when it is not open. A
    /// private workspace can be activated only through the Store, which opens
    /// it, so a workspace the Store has never opened has not been activated
    /// in this process.
    pub fn shared_if_open(&self, workspace: WorkspaceId) -> Option<bool> {
        let open = self.open.get(&workspace)?;
        Some(open.shared.is_some() || matches!(open.repo.shared_activation(), Ok(Some(_))))
    }

    /// Persist what the peer of `read` sent, as `candidate` built on `read`'s
    /// own cut (`CollaboratorRead::foreign_candidate`, computed outside the
    /// Store mutex and every fence). One write: a compare-and-swap of the
    /// stored governance position from exactly that cut to the candidate,
    /// inside the session's peer authority and the original placed local
    /// reader's fence, so a cut that moved meanwhile, a session that ended or
    /// a local reader that lost its standing refuses with nothing written.
    pub fn commit_collaborator_governance(
        &mut self,
        read: &CollaboratorRead,
        candidate: &crate::collaboration::ForeignCandidate,
        authority: &dyn Authority,
        at: Timestamp,
    ) -> Result<()> {
        if candidate.expected != read.identity.version() {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let batch = super::collaboration::authority_batch(
            read.identity.genesis_governance()?,
            candidate.unit.updates_since(&candidate.expected)?,
            candidate.unit.version().encode(),
            candidate.unit.frontiers(),
            at,
        );
        self.refresh_local_read_publication(&read.identity.manifest)?;
        let manifest = read.identity.manifest.clone();
        let decision = crate::collaboration::Decision::of(
            self.ledger.as_ref(),
            &candidate.unit,
            crate::collaboration::DecisionKind::Addition,
        )?;
        let committed = authority.with_current(read.identity.workspace, &read.actor, &mut || {
            authority.check_current(read.identity.workspace, &read.actor)?;
            self.with_original_local_read(&manifest, |repo, _, _, _| {
                repo.commit_governance(&batch, &candidate.expected, &mut || decision.run())
                    .map(|_| ())
            })
        });
        if committed.is_err() && decision.accepted() {
            // The ledger holds the facts and the copy does not: nothing
            // cached of the copy may stand; the next load reconciles them.
            self.open.remove(&read.identity.workspace);
        }
        committed?;
        // What the local apply path does after its commit: the catalog's
        // name, icon and colour follow the governance appearance.
        self.shared_governance_projection(read.identity.workspace, authority)
            .map(|_| ())
    }

    /// Whether an identity captured earlier can still publish: its original
    /// local read basis refreshed over unrelated catalog writes. Refuses when
    /// that basis is retired (the workspace's placement or incarnation
    /// changed, or the local member was replaced): capture again.
    pub fn refresh_collaborator_identity(&mut self, identity: &CollaboratorIdentity) -> Result<()> {
        self.refresh_local_read_publication(&identity.manifest)
    }
}

/// Who a local presence source is, as the Store derives it for a window
/// that joined a shared document's presence room: never a field the window
/// sends. The name and color are the member's own signed member profile in
/// the accepted governance, or none.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresenceIdentity {
    pub actor: Actor,
    pub generation: Generation,
    /// This device's endpoint, as the member's pinned reference names it.
    pub endpoint: [u8; 32],
    pub member: Option<crate::collaboration::MemberProfile>,
}

impl<C: Catalog, B: Backend> Store<C, B> {
    /// The placed local member behind `permit` (an original room read of a
    /// shared document), at the governance cut it is admitted at now. Refuses
    /// for a private workspace, a former member's own-copy read and a member
    /// whose pinned reference the cut does not hold. Reads the governance
    /// unit and projects it once: call per presence Join, never per frame.
    pub fn local_presence_identity(
        &mut self,
        permit: &LocalReadPublication,
        authority: &dyn Authority,
    ) -> Result<PresenceIdentity> {
        let actor = permit
            .actor()
            .cloned()
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        let identity = self.prepare_collaborator_identity(permit.workspace())?;
        if identity.actor != actor {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let references = identity.governance.references()?;
        let reference = references
            .get(&actor.binding)
            .ok_or_else(|| Error::bare(Code::Forbidden))?;
        check_actor_reference(reference, &actor).map_err(|_| Error::bare(Code::Forbidden))?;
        let member = identity
            .governance
            .project(authority)?
            .member_views()
            .into_iter()
            .find(|view| view.profile == actor.profile)
            .and_then(|view| {
                Some(crate::collaboration::MemberProfile {
                    icon: view.icon,
                    name: view.name?,
                    color: view.color,
                })
            })
            .filter(|member| member.validate().is_ok());
        Ok(PresenceIdentity {
            actor,
            generation: identity.generation,
            endpoint: reference.actor().endpoint,
            member,
        })
    }
}
