// SPDX-License-Identifier: MPL-2.0

//! Process-local observations used by local room read publication.
//!
//! An observation detects catalog writes; it is not an authority decision.
//! When it changes, the original semantic read basis must be checked by a
//! worker before another frame can be published. Unrelated catalog writes
//! must not turn into a new room admission or relabel already queued bytes.

/// Bound to one concrete catalog connection. Never serialized or sent to a
/// client, and never sufficient without the original verified read basis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CatalogObservation {
    pub incarnation: u64,
    pub data_version: i64,
    pub total_changes: u64,
}

/// Exact repository authority captured by a successful local room read.
/// Content position is deliberately absent: later accepted edits do not
/// change who may read an earlier queued frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepositoryReadBasis {
    pub workspace: crate::WorkspaceId,
    pub document: crate::DocumentId,
    pub shared: Option<SharedReadBasis>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedReadBasis {
    pub genesis: crate::collaboration::FactId,
    pub governance: crate::DocumentId,
    pub governance_version: Vec<u8>,
    pub descriptor: crate::collaboration::ResourceDescriptor,
}
