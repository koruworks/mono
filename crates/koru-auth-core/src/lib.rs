// SPDX-License-Identifier: MPL-2.0

//! Neutral identity values and canonical binding, vouch and withdrawal codecs.
//!
//! This first extraction contains claims, not authority decisions. Signature
//! verification remains in device adapters, and Store still audits complete
//! Profile-unit history. Governance fact evaluation and the permanent guarded
//! Loro snapshot codec have not moved yet.
//!
//! No Store, Loro, persistence, transport or host dependency belongs here.

pub mod binding;
pub mod ids;
pub mod vouch;

pub use ids::{BindingEvidenceId, ProfileId};
