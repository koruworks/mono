// SPDX-License-Identifier: MPL-2.0

//! Managing members from the acting device. The rules are the neutral
//! core's (`koru_auth_core::governance::members`): a role change, a removal,
//! the actor's own Leave, a member's own public profile and the Owner's
//! appearance change, each planned as the one fact that would make it or
//! refused with the reason a person can read. Store adds what needs its unit
//! and host: the actor's current authority before planning, and
//! [`Governance::would_apply`] on the planned body, the same question the
//! apply path asks.

use super::{Actor, Authority, FactId, Governance, Role};
use crate::{Code, Result};
use koru_auth_core::governance::members as plan;

pub use plan::{APPEARANCE_LIMIT, AppearanceChange, MemberChange, MemberPlan, MemberRefusal};

impl Governance {
    /// Plan `change` by `actor` against this unit as it stands. `Ok(Err(_))`
    /// is a refusal a person reads; `Err(_)` is a failure (the actor's
    /// authority is not current, the unit cannot be read).
    pub fn plan_member_change(
        &self,
        actor: &Actor,
        change: MemberChange,
        authority: &dyn Authority,
    ) -> Result<std::result::Result<MemberPlan, MemberRefusal>> {
        authority.check_current(self.genesis()?.body.basis.workspace, actor)?;
        let projection = self.project(authority)?;
        let planned =
            plan::plan_member_change(&self.genesis()?, &self.facts()?, &projection, actor, change)?;
        self.confirm(planned, authority)
    }

    /// Publish this member's own public appearance without changing membership.
    /// Viewers may update themselves too; an absent or differently pinned actor
    /// cannot. Equal values spend no fact budget.
    pub fn plan_member_profile(
        &self,
        actor: &Actor,
        member: super::MemberProfile,
        authority: &dyn Authority,
    ) -> Result<std::result::Result<MemberPlan, MemberRefusal>> {
        authority.check_current(self.genesis()?.body.basis.workspace, actor)?;
        let projection = self.project(authority)?;
        let planned = plan::plan_member_profile(
            &self.genesis()?,
            &self.facts()?,
            &projection,
            actor,
            member,
        )?;
        self.confirm(planned, authority)
    }

    /// Plan the Owner's change of the workspace's name, icon and color by
    /// `actor` against this unit as it stands: one `SetAppearance` fact of
    /// the projected appearance with `change` applied, or nothing when that
    /// is what is projected already. Anyone but the Owner is refused
    /// (`NotPermitted`), a non-member as `NotMember`, both before the bounds
    /// are looked at; a unit at [`APPEARANCE_LIMIT`] membership facts is
    /// `MembershipFull`. `Err(_)` is a name or an appearance outside Q9's
    /// bounds (`Appearance::validate`) or a failure.
    pub fn plan_appearance(
        &self,
        actor: &Actor,
        change: AppearanceChange,
        authority: &dyn Authority,
    ) -> Result<std::result::Result<MemberPlan, MemberRefusal>> {
        authority.check_current(self.genesis()?.body.basis.workspace, actor)?;
        let projection = self.project(authority)?;
        let planned =
            plan::plan_appearance(&self.genesis()?, &self.facts()?, &projection, actor, change)?;
        self.confirm(planned, authority)
    }

    /// A planned body goes out only if [`Governance::would_apply`] says the
    /// apply path would take it.
    fn confirm(
        &self,
        planned: std::result::Result<MemberPlan, MemberRefusal>,
        authority: &dyn Authority,
    ) -> Result<std::result::Result<MemberPlan, MemberRefusal>> {
        let Ok(MemberPlan::Sign(body)) = planned else {
            return Ok(planned);
        };
        match self.would_apply(&body, None, authority) {
            Ok(()) => Ok(Ok(MemberPlan::Sign(body))),
            // The write watermark (`HistoryFull`).
            Err(error) if error.code() == Code::PayloadTooLarge => {
                Ok(Err(MemberRefusal::MembershipFull))
            }
            // The model refused what the rules above allowed: a concurrent
            // fact (the Owner's precedence, a removal line) decides.
            Err(error) if error.code() == Code::Forbidden => Ok(Err(MemberRefusal::NotPermitted)),
            Err(error) => Err(error),
        }
    }

    /// **How the membership `ended_by` closed, and the role held then.**
    ///
    /// `ended_by` is the fact a projection names as an ended member's
    /// predecessor. It is `actor`'s own Leave (signed by the same Profile on
    /// the same binding) or a Remove of `actor`'s Profile. The role is the
    /// one the closing fact's own `expected` names: its predecessor is the
    /// generation's last Grant or SetRole, which carries the role. `None`
    /// when the closing fact is neither, or that predecessor carries no role,
    /// which a valid unit does not produce.
    pub fn ended_membership(
        &self,
        ended_by: FactId,
        actor: &Actor,
    ) -> Result<Option<(crate::shared_local::MembershipEnded, Role)>> {
        use super::Action;
        use crate::shared_local::MembershipEnded;
        let facts = self.facts()?;
        let Some(fact) = facts.get(&ended_by) else {
            return Ok(None);
        };
        let (ended, expected) = match &fact.body.action {
            Action::Leave { expected }
                if fact.body.actor.profile == actor.profile
                    && fact.body.actor.binding == actor.binding =>
            {
                (MembershipEnded::Left, expected)
            }
            Action::Remove { target, expected } if *target == actor.profile => {
                (MembershipEnded::Removed, expected)
            }
            _ => return Ok(None),
        };
        let role = expected
            .predecessor
            .and_then(|last| facts.get(&last))
            .and_then(|last| match &last.body.action {
                Action::Grant { role, .. } | Action::SetRole { role, .. } => Some(*role),
                _ => None,
            });
        Ok(role.map(|role| (ended, role)))
    }
}
