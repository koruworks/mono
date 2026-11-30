// SPDX-License-Identifier: MPL-2.0

//! Canonical immutable material, NOT a verified foreign-authority token. The
//! codec is auth's (`koru_auth_core::governance::material`), so auth can
//! carry membership with no Store; what is the Store's is reading it out of
//! a governance unit.

use super::*;
use crate::collaboration::Governance;

pub use koru_auth_core::governance::material::Material;

/// The complete material `unit` holds.
pub fn material_of(unit: &Governance) -> Result<Material> {
    Ok(Material {
        genesis: unit.genesis()?,
        references: unit.references()?.into_values().collect(),
        facts: unit.facts()?.into_values().collect(),
    })
}

/// The cut of everything `unit` holds. Material must come from the COMPLETE
/// held unit, never a selected delta or terminal closure.
pub fn cut_of(unit: &Governance) -> Result<GovernanceCut> {
    Ok(GovernanceCut::of_material(&material_of(unit)?)?)
}

#[cfg(test)]
mod tests;
