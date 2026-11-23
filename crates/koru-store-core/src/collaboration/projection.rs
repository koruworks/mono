// SPDX-License-Identifier: MPL-2.0

//! The projection is the neutral core's
//! (`koru_auth_core::governance::projection`); Store verifies its unit and
//! hands the projection exactly the genesis, facts and reference map the unit
//! holds.

use super::*;

pub use koru_auth_core::governance::projection::{
    GovernanceProjection, InvitationState, IssuedInvitation, MemberView,
};

impl Governance {
    /// Every fact that verifies goes to the membership model, which alone
    /// decides what applies. The one exception is a member-profile fact, which
    /// the model never sees: a membership fact that depends on one sees its
    /// dependencies through it, so causal order among membership facts is
    /// exactly what it was.
    pub fn project(&self, authority: &dyn Authority) -> Result<GovernanceProjection> {
        self.project_except(authority, None)
    }

    /// [`Self::project`] of a unit holding [`Self::would_apply`]'s trial
    /// candidate `unsigned`, whose signature is not checked.
    pub(super) fn project_except(
        &self,
        authority: &dyn Authority,
        unsigned: Option<FactId>,
    ) -> Result<GovernanceProjection> {
        self.verify_except(authority, unsigned)?;
        Ok(koru_auth_core::governance::projection::project(
            &self.genesis()?,
            &self.facts()?,
            &self.references()?,
        )?)
    }
}
