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
