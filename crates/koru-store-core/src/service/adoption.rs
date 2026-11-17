// SPDX-License-Identifier: MPL-2.0

//! Own-Profile preparation and exact durable Join turns. Network/signing work
//! belongs between these turns; no caller Profile/Actor is an authority grant.
use super::*;
use crate::adoption::{Job, active_key, job_prefix};
use crate::collaboration::{Actor, MemberProfile};
use crate::ids::{UserScopeId, WorkspaceAdoptionId};
use crate::root_catalog::{CatalogUnitRef, ProfileCatalogUnit};

pub struct AdoptionContext {
    actor: Actor,
    scope: UserScopeId,
    member: Option<MemberProfile>,
}
impl AdoptionContext {
    pub fn actor(&self) -> &Actor {
        &self.actor
    }
    pub fn scope(&self) -> UserScopeId {
        self.scope
    }
    pub fn member(&self) -> Option<&MemberProfile> {
        self.member.as_ref()
    }
}
fn forbidden() -> Error {
    Error::bare(Code::Forbidden)
}

impl<C: Catalog, B: Backend> Store<C, B> {
    /// Published foreign replicas have receipt custody, not a local creation
    /// seal. Every ordinary reopen remains existing-only; missing storage must
    /// never initialize a replacement database beneath a Complete listing.
    pub(super) fn open_workspace_storage(&self, workspace: WorkspaceId) -> Result<B::Workspace> {
        if let Some(key) = self.catalog.state(&active_key(workspace))? {
            if let Some(row) = self.catalog.workspace(workspace)? {
                let prefix = job_prefix(row.owner);
                let tail = key
                    .strip_prefix(&prefix)
                    .ok_or_else(|| Error::bare(Code::CorruptState))?;
                let id = WorkspaceAdoptionId::parse(tail)
                    .ok_or_else(|| Error::bare(Code::CorruptState))?;
                let job = self
                    .catalog
                    .adoption_job(row.owner, id)?
                    .ok_or_else(|| Error::bare(Code::CorruptState))?;
                if job.intent.consent.workspace != workspace {
                    return Err(Error::bare(Code::CorruptState));
                }
                if matches!(job.phase, crate::adoption::Phase::Complete { .. }) {
                    return self.backend.open_adopted_workspace(&job);
                }
            }
        }
        self.backend.open_workspace(workspace)
    }
    fn adoption_profile(&self, profile: ProfileId) -> Result<()> {
        if self.profile(profile)?.is_holder() {
            return Err(forbidden());
        }
        self.refuse_profile_removal(profile)?;
        let scope = self.catalog.local_user_scope()?;
        let address = CatalogUnitRef::Profile { profile };
        if super::root_move::effective_unit::<ProfileCatalogUnit>(
            address,
            self.catalog.root_catalog_unit(scope, address)?.as_ref(),
            self.catalog.root_catalog_overlay(scope, address)?.as_ref(),
            self.peer_id,
        )?
        .is_some_and(|unit| !unit.is_live() || !unit.compatibility().writable())
        {
            return Err(forbidden());
        }
        Ok(())
    }
    fn adoption_actor(&self, profile: ProfileId, workspace: WorkspaceId) -> Result<Actor> {
        self.adoption_profile(profile)?;
        let local = self.local_access.as_ref().ok_or_else(forbidden)?;
        // For unpublished foreign storage, this is the explicitly chosen live
        // local Profile, not an inferred foreign workspace placement. The same
        // existing published LocalMember seam resolves its actual device actor.
        let actor = local.member.acting(workspace, profile)?;
        if actor.profile != profile {
            return Err(forbidden());
        }
        local.authority.check_current(workspace, &actor)?;
        Ok(actor)
    }
    pub(super) fn check_adoption_job_actor(&self, job: &Job) -> Result<()> {
        if self.adoption_actor(job.intent.expected_profile, job.intent.consent.workspace)?
            != job.intent.actor
        {
            return Err(forbidden());
        }
        Ok(())
    }
    /// Read-only public identity extraction. Unlike own-Profile upgrade paths,
    /// preview never seeds a missing CRDT/identity or writes a name on GET/POST.
    pub fn prepare_adoption_context(
        &self,
        profile: ProfileId,
        workspace: WorkspaceId,
    ) -> Result<AdoptionContext> {
        let actor = self.adoption_actor(profile, workspace)?;
        let member = match self
            .catalog
            .profile_unit(crate::profile_units::ProfileUnitRef::Identity { profile })?
        {
            None => None,
            Some(row) => {
                let identity = IdentityManifest::from_snapshot(&row.snapshot)?;
                if identity.profile()?.id != profile {
                    return Err(Error::bare(Code::CorruptState));
                }
                match identity.public_identity()? {
                    crate::profile_units::PublicIdentityState::NeedsName => None,
                    crate::profile_units::PublicIdentityState::Ready(value) => {
                        Some(MemberProfile {
                            name: value.display_name().to_owned(),
                            color: value.color().map(str::to_owned),
                        })
                    }
                }
            }
        };
        Ok(AdoptionContext {
            actor,
            scope: self.catalog.local_user_scope()?,
            member,
        })
    }
    pub fn adoption_job(&self, profile: ProfileId, id: WorkspaceAdoptionId) -> Result<Option<Job>> {
        self.adoption_profile(profile)?;
        let job = self.catalog.adoption_job(profile, id)?;
        if let Some(job) = &job {
            self.check_adoption_job_actor(job)?;
        }
        Ok(job)
    }
    pub fn adoption_jobs(
        &self,
        profile: ProfileId,
        after: Option<WorkspaceAdoptionId>,
        limit: u16,
    ) -> Result<Vec<Job>> {
        self.adoption_profile(profile)?;
        let jobs = self.catalog.adoption_jobs(profile, after, limit)?;
        for job in &jobs {
            self.check_adoption_job_actor(job)?;
        }
        Ok(jobs)
    }
    /// Only an authorized same-Profile/actor conflict may disclose a retained
    /// operation ID. Another Profile's active work remains a generic conflict.
    pub fn active_adoption(
        &self,
        profile: ProfileId,
        workspace: WorkspaceId,
    ) -> Result<Option<Job>> {
        self.adoption_actor(profile, workspace)?;
        let Some(key) = self.catalog.state(&active_key(workspace))? else {
            return Ok(None);
        };
        let prefix = job_prefix(profile);
        let Some(tail) = key.strip_prefix(&prefix) else {
            return Err(Error::bare(Code::IdempotencyConflict));
        };
        let id = WorkspaceAdoptionId::parse(tail).ok_or_else(|| Error::bare(Code::CorruptState))?;
        let job = self
            .adoption_job(profile, id)?
            .ok_or_else(|| Error::bare(Code::CorruptState))?;
        if job.intent.consent.workspace != workspace {
            return Err(Error::bare(Code::CorruptState));
        }
        Ok(Some(job))
    }
    /// Synchronous exact worker effect. The final local check executes after
    /// catalog writer acquisition; a bridge drain cannot release stale work.
    /// Callback may only perform owned local effects, never await/reenter Store.
    pub fn transition_adoption(
        &mut self,
        expected: Option<&Job>,
        next: &Job,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.check_adoption_job_actor(next)?;
        let local = self.local_access.clone().ok_or_else(forbidden)?;
        let workspace = next.intent.consent.workspace;
        let actor = next.intent.actor.clone();
        local.authority.with_current(workspace, &actor, &mut || {
            self.catalog.transition_adoption(expected, next, &mut || {
                local.authority.check_current(workspace, &actor)?;
                effect()
            })
        })
    }
    fn current_adoption(&self, job: &Job) -> Result<()> {
        if self
            .adoption_job(job.intent.expected_profile, job.intent.id)?
            .as_ref()
            != Some(job)
        {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        Ok(())
    }
    pub fn prepare_adoption_display(
        &self,
        job: &Job,
    ) -> Result<Option<crate::bootstrap::PreparedAdoptionDisplay>> {
        self.current_adoption(job)?;
        if !matches!(job.phase, crate::adoption::Phase::Ready { cut, .. } | crate::adoption::Phase::Promoted { cut, .. }
            if job.member_name.as_ref().is_some_and(|name| name.committed.is_some() && name.acknowledged_cut == Some(cut)))
        {
            return Ok(None);
        }
        self.backend.prepare_adoption_display(job)
    }
    /// Final display-only reply construction. The callback is synchronous and
    /// must not await, perform I/O, or reenter Store. No journal write occurs.
    pub fn publish_adoption_display(
        &self,
        job: &Job,
        publish: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        let local = self.local_access.as_ref().ok_or_else(forbidden)?;
        local
            .authority
            .with_current(job.intent.consent.workspace, &job.intent.actor, &mut || {
                self.current_adoption(job)?;
                publish()
            })
    }
    /// The returned leased stage is owned work; reconstruction, streaming and
    /// media verification happen after the caller releases the Store guard.
    pub fn allocate_adoption(
        &self,
        job: &Job,
    ) -> Result<Box<dyn crate::adoption::OwnedStage<B::Workspace>>> {
        self.current_adoption(job)?;
        self.backend.allocate_adoption(job)
    }
    pub fn recover_adoption_promotion(
        &self,
        job: &Job,
    ) -> Result<Box<dyn crate::adoption::OwnedPromotion>> {
        self.current_adoption(job)?;
        self.backend.recover_adoption_promotion(job)
    }
    pub fn prepare_adoption_retirement(
        &self,
        job: &Job,
    ) -> Result<Option<Box<dyn crate::adoption::OwnedPromotion>>> {
        self.current_adoption(job)?;
        if !job.phase.may_supersede() {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        self.backend.prepare_adoption_retirement(job)
    }
    pub fn adoption_objects(&self, job: &Job) -> Result<B::Blobs> {
        self.current_adoption(job)?;
        self.backend.objects()
    }
    pub fn prepare_adoption_publication(
        &self,
        complete: &Job,
        installation: &crate::bootstrap::VerifiedInstallation,
        promotion: &dyn crate::adoption::OwnedPromotion,
    ) -> Result<crate::adoption::Publication> {
        self.check_adoption_job_actor(complete)?;
        installation.allocation().check_job(complete)?;
        let appearance = installation.appearance();
        let mut workspace = Workspace::new(
            complete.intent.expected_profile,
            appearance.name.clone(),
            Timestamp::now(),
        )?;
        workspace.id = complete.intent.consent.workspace;
        workspace.icon = appearance.icon.clone();
        workspace.color = appearance.color.clone();
        workspace.position = self
            .catalog
            .workspaces()?
            .iter()
            .filter(|row| row.owner == workspace.owner)
            .map(|row| row.position)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        let unit = crate::root_catalog::WorkspaceCatalogUnit::create(workspace.id, self.peer_id)?;
        unit.set_placement(Some(workspace.owner), complete.intent.id.as_uuid())?;
        crate::adoption::Publication::new(
            complete,
            workspace,
            unit.snapshot()?,
            installation.index(),
            promotion,
        )
    }
    /// Final visibility boundary. All owned bytes/name acknowledgement precede
    /// this turn; catalog publication and Complete are one transaction.
    pub fn publish_adoption(
        &mut self,
        expected: &Job,
        complete: &Job,
        publication: &crate::adoption::Publication,
        installation: &crate::bootstrap::VerifiedInstallation,
        check_session: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.check_adoption_job_actor(complete)?;
        complete.follows(expected)?;
        installation.allocation().check_job(complete)?;
        let mut routes: Vec<_> = installation
            .index()
            .index()
            .entries
            .iter()
            .filter_map(|entry| match entry.identity {
                crate::bootstrap::Identity::Current { document } => Some(document),
                _ => None,
            })
            .collect();
        routes.sort_unstable();
        if publication.locations() != routes.as_slice()
            || installation.receipt().genesis_id != complete.intent.consent.genesis
            || !matches!(complete.phase, crate::adoption::Phase::Complete { cut, .. } if cut == installation.index().digest())
        {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        let local = self.local_access.clone().ok_or_else(forbidden)?;
        let workspace = complete.intent.consent.workspace;
        let actor = complete.intent.actor.clone();
        local.authority.with_current(workspace, &actor, &mut || {
            self.catalog
                .publish_adoption(expected, complete, publication, &mut || {
                    local.authority.check_current(workspace, &actor)?;
                    check_session()
                })
        })
    }
}
