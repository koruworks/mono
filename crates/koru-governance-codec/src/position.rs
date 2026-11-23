// SPDX-License-Identifier: MPL-2.0

//! Whether a decoded governance unit is the exact cut its bootstrap entry
//! names. The semantic position itself is generic Loro machinery
//! (`koru_loro_unit::position`); what is governance's here is that only a
//! format 3 unit can be a bootstrap cut, and that the entries the position
//! hashes obey the signed format's canonical rule
//! (`koru_auth_core::governance::check_semantic_version`).

use koru_auth_core::admission::Digest;
use koru_auth_core::governance::{GovernanceError, check_semantic_version};
use koru_loro_unit::position::{position_of_entries, semantic_entries};
use std::fmt;

use crate::governance::GovernanceUnit;

/// Why a governance unit is not at the cut its entry names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PositionError {
    /// Not a format 3 unit, or at another position: not this cut. Store
    /// reports it as a bare `VersionUnavailable`.
    Unavailable,
    /// The unit's version is not a canonical semantic version.
    Governance(GovernanceError),
}

impl fmt::Display for PositionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable => f.write_str("the governance unit is not at the expected position"),
            Self::Governance(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl std::error::Error for PositionError {}

/// Whether `unit` is the exact cut `expected` names: a format 3 unit whose
/// version is at that semantic position. A unit of another format refuses
/// before its position is computed.
pub fn check_governance_position(
    unit: &GovernanceUnit,
    expected: Digest,
) -> Result<(), PositionError> {
    if !unit.is_pinned() {
        return Err(PositionError::Unavailable);
    }
    let entries = semantic_entries(&unit.version());
    let position = position_of_entries(&entries);
    check_semantic_version(&entries).map_err(PositionError::Governance)?;
    if Digest(position) != expected {
        return Err(PositionError::Unavailable);
    }
    Ok(())
}
