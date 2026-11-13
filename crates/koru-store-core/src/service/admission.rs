// SPDX-License-Identifier: MPL-2.0

//! Bounded local journal effects. Resource/signing waits belong to the host
//! coordinator, outside these Store calls and outside the current fence.
use super::*;
use crate::admission::{self, Authority, Change, Claim, Coordinator, Outcome, Request, Target};
use crate::collaboration::Actor;

/// Before any current fence or catalog transaction: a resource-observed
/// outcome is compared exactly with its committed-read observation; anything
/// else goes through the host's own outcome verification.
fn verify(
    outcome: &Outcome,
    observation: Option<&admission::workspace::Observation>,
    authority: &dyn Authority,
) -> Result<()> {
    match observation {
        Some(observation) if observation.matches(outcome) => {
            authority.verify_observation(outcome, observation)
        }
        Some(_) => Err(admission::refused()),
        // A workspace result is only ever accepted from its committed read.
        None if matches!(
            outcome.request.invitation.target,
            admission::Target::Workspace(_)
        ) =>
        {
            Err(admission::refused())
        }
        None => authority.verify_outcome(outcome),
    }
}

impl<C: Catalog, B: Backend> Store<C, B> {
    /// Trusted host recovery read; public callers need current member authority.
    pub fn admission_coordinator(&self, target: Target) -> Result<Option<Coordinator>> {
        self.catalog.admission_coordinator(target)
    }
    /// Resource outbox/Pending reconciliation by an authenticated coordinator
    /// administrator, even when the original claimant is offline or revoked.
    /// This does not impersonate that claimant or return content access.
    pub fn recover_admission(
        &mut self,
        outcome: &Outcome,
        administrator: &Actor,
        expected: &Coordinator,
        observation: Option<&admission::workspace::Observation>,
        authority: &dyn Authority,
    ) -> Result<Claim> {
        if outcome.request.invitation.target != expected.target {
            return Err(admission::refused());
        }
        outcome.validate()?;
        verify(outcome, observation, authority)?;
        let mut result = None;
        authority.with_current(expected.target, administrator, &mut || {
            authority.verify_recovery(expected.target, administrator)?;
            result = Some(self.catalog.admission_finish(outcome, expected)?);
            Ok(())
        })?;
        result.ok_or_else(admission::refused)
    }

    pub fn pending_admissions(
        &self,
        target: Target,
        actor: &Actor,
        after: Option<&admission::ClaimKey>,
        limit: u16,
        authority: &dyn Authority,
    ) -> Result<Vec<Claim>> {
        admission::validate_page(target, after, limit)?;
        let mut result = None;
        authority.with_current(target, actor, &mut || {
            authority.verify_recovery(target, actor)?;
            result = Some(self.catalog.admission_pending(target, after, limit)?);
            Ok(())
        })?;
        result.ok_or_else(admission::refused)
    }

    pub fn initialize_admission(
        &mut self,
        target: Target,
        actor: &Actor,
        authority: &dyn Authority,
    ) -> Result<Coordinator> {
        let mut result = None;
        authority.with_current(target, actor, &mut || {
            authority.verify_recovery(target, actor)?;
            result = Some(self.catalog.admission_initialize(target)?);
            Ok(())
        })?;
        result.ok_or_else(admission::refused)
    }

    pub fn change_admission(
        &mut self,
        change: &Change,
        actor: &Actor,
        authority: &dyn Authority,
    ) -> Result<Coordinator> {
        authority.verify_change(change)?;
        let mut result = None;
        authority.with_current(change.expected().target, actor, &mut || {
            authority.verify_recovery(change.expected().target, actor)?;
            // A verified transition must remain current through its effect.
            authority.verify_change(change)?;
            result = Some(self.catalog.admission_change(change)?);
            Ok(())
        })?;
        result.ok_or_else(admission::refused)
    }

    pub fn reserve_admission(
        &mut self,
        request: &Request,
        actor: &Actor,
        expected: &Coordinator,
        authority: &dyn Authority,
    ) -> Result<Claim> {
        if request.claimant != actor.profile || request.invitation.target != expected.target {
            return Err(admission::refused());
        }
        authority.verify_request(request)?;
        let mut result = None;
        authority.with_current(expected.target, actor, &mut || {
            result = Some(self.catalog.admission_reserve(request, actor, expected)?);
            Ok(())
        })?;
        result.ok_or_else(admission::refused)
    }

    pub fn finish_admission(
        &mut self,
        outcome: &Outcome,
        actor: &Actor,
        expected: &Coordinator,
        observation: Option<&admission::workspace::Observation>,
        authority: &dyn Authority,
    ) -> Result<Claim> {
        if outcome.request.claimant != actor.profile
            || outcome.request.invitation.target != expected.target
        {
            return Err(admission::refused());
        }
        outcome.validate()?;
        verify(outcome, observation, authority)?;
        let mut result = None;
        authority.with_current(expected.target, actor, &mut || {
            result = Some(self.catalog.admission_finish(outcome, expected)?);
            Ok(())
        })?;
        result.ok_or_else(admission::refused)
    }

    pub fn read_admission(
        &self,
        request: &Request,
        actor: &Actor,
        authority: &dyn Authority,
    ) -> Result<Option<Claim>> {
        if request.claimant != actor.profile {
            return Err(admission::refused());
        }
        authority.verify_request(request)?;
        let mut result = None;
        authority.with_current(request.invitation.target, actor, &mut || {
            let row = self.catalog.admission_read(&request.key())?;
            if row.as_ref().is_some_and(|row| row.request != *request) {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
            result = Some(row);
            Ok(())
        })?;
        result.ok_or_else(admission::refused)
    }
}
