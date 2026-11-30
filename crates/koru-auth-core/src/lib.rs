// SPDX-License-Identifier: MPL-2.0

//! Neutral identity values, canonical binding, vouch and withdrawal codecs,
//! and a shared workspace's signed governance facts with their pure
//! evaluation: canonical hashing and ids, format 3's pins and the zero-edge
//! origin check, history verification over facts, projection through the
//! `koru_collab_governance` reducer, and member planning; and the local API
//! session table with its scope rules, over a catalog the host hands in; and
//! the port auth's durable governance sits behind ([`repository`]), which is a
//! trait and its values only.
//!
//! These values describe claims. Device adapters still verify device chains
//! and account statements against their trust views and keys, the
//! governance unit's Loro history is audited by the permanent snapshot codec
//! (`koru-governance-codec`, which calls this crate's history verification
//! rather than copying it) behind the generic hostile-input gate
//! (`koru-loro-unit`), Store still audits
//! its Profile units, and the host's `Authority` still answers formats 1 and
//! 2 and current authority.
//!
//! No Store, Loro, SQLite, transport, async runtime or host dependency
//! belongs here: the codec and the SQLite adapter (`koru-auth-sqlite`) depend
//! on this crate, never the reverse.

pub mod admission;
pub mod binding;
pub mod governance;
pub mod ids;
pub mod member_proof;
pub mod name;
pub mod origin;
pub mod repository;
pub mod session;
pub mod vouch;

pub use ids::{
    AdmissionInvitationId, AdmissionTransferId, BindingEvidenceId, DocumentId, ProfileId,
    WorkspaceId,
};
