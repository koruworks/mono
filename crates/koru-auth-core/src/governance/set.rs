// SPDX-License-Identifier: MPL-2.0

//! A format 3 governance held as values: the rules every unit must satisfy,
//! checked on the genesis, the fact map and the reference map directly.
//!
//! The Loro codec audits the same rules while it reads a document's history
//! (`koru-governance-codec`), because a document can hide an overwrite or a
//! deletion that a map cannot. A holder with no document — auth, which keeps
//! the signed values themselves — has only the values to check, and checks
//! them here. The per-fact rule is one function ([`check_fact`]) that both
//! call; the bounds are the same constants ([`super::history`]).
//!
//! [`verify_set`] is the whole check, in the order that keeps a hostile set
//! cheap to refuse: shape and size before any signature, signatures and the
//! pin tree last ([`super::history::verify_pinned_history`]). It says a set
//! is a valid history. Whether a fact in it takes effect is the membership
//! model's, in [`super::projection::project`].

use std::collections::BTreeMap;
use std::fmt;

use super::history::{MAX_DEPENDENCIES, MAX_FACTS, MAX_MEMBER_PROFILES, verify_pinned_history};
use super::pins::{PinError, check_pin_reference};
use super::{Action, FactId, GovernanceError, SignedFact, SignedGenesis};
use crate::binding::BindingReference;
use crate::{BindingEvidenceId, DocumentId, WorkspaceId};

/// Why a held governance is not a valid format 3 history.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetError {
    /// Beyond format 3's size bounds, found before any signature is checked.
    TooLarge,
    /// A value, a pin, the causal history or a signature refuses.
    Governance(GovernanceError),
}

impl fmt::Display for SetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => f.write_str("the governance exceeds its size bounds"),
            Self::Governance(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl std::error::Error for SetError {}

impl From<GovernanceError> for SetError {
    fn from(error: GovernanceError) -> Self {
        Self::Governance(error)
    }
}

impl From<PinError> for SetError {
    fn from(error: PinError) -> Self {
        Self::Governance(GovernanceError::Pin(error))
    }
}

/// Whether one fact fits the governance it names and that governance's
/// format, before its signature. `invitations` is format 3.
///
/// A fact for another workspace, governance document or genesis, or with a
/// signature that is not 64 bytes, is [`GovernanceError::Refused`]; so is a
/// format 3 action (invitation policy, the Admin role, a pin, a member
/// profile) outside format 3. In format 3 every Grant pins the member it
/// admits.
pub fn check_fact(
    workspace: WorkspaceId,
    governance: DocumentId,
    genesis: FactId,
    invitations: bool,
    fact: &SignedFact,
) -> Result<(), GovernanceError> {
    if fact.body.workspace != workspace
        || fact.body.governance != governance
        || fact.body.genesis != genesis
        || fact.signature.len() != 64
    {
        return Err(GovernanceError::Refused);
    }
    if (fact.body.action.is_invitation_policy() || fact.body.action.needs_format_three())
        && !invitations
    {
        return Err(GovernanceError::Refused);
    }
    if invitations && matches!(fact.body.action, Action::Grant { pin: None, .. }) {
        return Err(PinError::PinRequired.into());
    }
    match &fact.body.action {
        Action::SetAppearance(appearance) => appearance.validate()?,
        Action::Issue(policy) => policy.validate()?,
        Action::SetMemberProfile(profile) => profile.validate()?,
        _ => {}
    }
    Ok(())
}

/// The whole verification of a format 3 governance from its values.
///
/// 1. The genesis is format 3, carries a 64-byte signature, and its manifest
///    is not its governance document.
/// 2. Size, from counts alone: references, membership facts, member-profile
///    facts, and each fact's dependencies.
/// 3. Every fact is stored under its own id and fits this governance
///    ([`check_fact`]); every reference is stored under its own id and can be
///    a pin.
/// 4. The causal history, the pin tree and every signature
///    ([`verify_pinned_history`]).
///
/// Formats 1 and 2 cannot verify themselves and refuse with
/// [`PinError::Unpinned`]: only a host that retains their keys can.
pub fn verify_set(
    genesis: &SignedGenesis,
    facts: &BTreeMap<FactId, SignedFact>,
    references: &BTreeMap<BindingEvidenceId, BindingReference>,
) -> Result<(), SetError> {
    if !genesis.body.issues_invitations() {
        return Err(PinError::Unpinned.into());
    }
    if genesis.signature.len() != 64 || genesis.body.manifest == genesis.body.governance {
        return Err(GovernanceError::Refused.into());
    }
    let genesis_id = genesis.id()?;
    if references.len() > MAX_FACTS + 1 {
        return Err(SetError::TooLarge);
    }
    let (mut membership, mut profiles) = (0usize, 0usize);
    for fact in facts.values() {
        if fact.body.dependencies.len() > MAX_DEPENDENCIES {
            return Err(SetError::TooLarge);
        }
        if fact.body.action.is_member_profile() {
            profiles += 1;
        } else {
            membership += 1;
        }
    }
    if membership > MAX_FACTS || profiles > MAX_MEMBER_PROFILES {
        return Err(SetError::TooLarge);
    }
    for (id, fact) in facts {
        check_fact(
            genesis.body.basis.workspace,
            genesis.body.governance,
            genesis_id,
            true,
            fact,
        )?;
        if fact.id()? != *id {
            return Err(GovernanceError::Refused.into());
        }
    }
    for (id, reference) in references {
        check_pin_reference(reference)?;
        if reference.id().ok() != Some(*id) {
            return Err(GovernanceError::Refused.into());
        }
    }
    verify_pinned_history(genesis, facts, references, None)?;
    Ok(())
}

#[cfg(test)]
mod tests;
