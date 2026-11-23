// SPDX-License-Identifier: MPL-2.0

//! The Loro machinery every independently stored Loro document shares,
//! whatever it holds:
//!
//! - [`gate`]: the snapshot gate every received Loro document passes — a
//!   shared workspace's content, manifest and governance snapshots, a private
//!   backup and a collaborator's live edits: bounds, header clocks, nesting
//!   and size, a rebuild from the changes, and containment of Loro panics.
//! - [`unit_doc`]: the validated staging mechanism every independently
//!   addressed Loro unit uses (Store's Profile and root-catalog units, the
//!   governance unit).
//! - [`position`]: the semantic position of a version vector, the digest a
//!   bootstrap index entry names for one exact cut.
//!
//! What a valid document of a given kind holds is its owner's: Store's
//! auditors, and `koru-governance-codec` for the governance unit. This crate
//! depends on `loro` and `blake3` only — no Store, auth, governance, async
//! runtime or host crate — so Store's content safety never needs the auth
//! side, and the auth side reuses the same gate rather than a second one.

pub mod gate;
pub mod position;
pub mod unit_doc;

pub use gate::GateError;
pub use unit_doc::Staged;
