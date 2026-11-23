// SPDX-License-Identifier: MPL-2.0

//! Neutral identity values, canonical binding, vouch and withdrawal codecs,
//! and a shared workspace's signed governance facts with their pure
//! evaluation: canonical hashing and ids, format 3's pins and the zero-edge
//! origin check, history verification over facts, projection through the
//! `koru_collab_governance` reducer, and member planning.
//!
//! These values describe claims. Device adapters still verify device chains
//! and account statements against their trust views and keys, Store still
//! audits complete Profile- and governance-unit Loro history behind its
//! hostile-input gate, and the host's `Authority` still answers formats 1 and
//! 2 and current authority. The permanent guarded Loro snapshot codec has not
//! moved yet.
//!
//! No Store, Loro, persistence, transport, async runtime or host dependency
//! belongs here.

pub mod admission;
pub mod binding;
pub mod governance;
pub mod ids;
pub mod name;
pub mod origin;
pub mod vouch;

pub use ids::{
    AdmissionInvitationId, AdmissionTransferId, BindingEvidenceId, DocumentId, ProfileId,
    WorkspaceId,
};
