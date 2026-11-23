// SPDX-License-Identifier: MPL-2.0

//! The one validated staging boundary every independently addressed Loro unit
//! shares: Profile identity/private/personal units, the root-catalog units and
//! the governance unit.
//!
//! The mechanism — fresh lineage, load, the compatibility gate and the staged
//! import that never touches the held unit — is
//! `koru_loro_unit::unit_doc`, the generic Loro unit crate's (the
//! governance codec stages the governance unit with it too); these are the
//! same items at their existing Store paths. What stays here is Store's: the codes its
//! callers see for the mechanism's failures, its [`Compatibility`] as the
//! write gate, and the typed JSON history helpers only Store's walkers use.

use loro::{ContainerID, JsonOpContent};

use crate::errors::{Code, Error};
use crate::version::Compatibility;

pub use koru_loro_unit::unit_doc::Staged;
pub(crate) use koru_loro_unit::unit_doc::{
    UnitAddress, UnitDoc, UnitFailure, entries, integer, string,
};

impl From<UnitFailure> for Error {
    fn from(failure: UnitFailure) -> Self {
        match failure {
            UnitFailure::UndecodableSnapshot => {
                Error::new(Code::CorruptState, "invalid unit snapshot")
            }
            UnitFailure::SnapshotMissingAncestors => Error::new(
                Code::CorruptState,
                "unit snapshot has missing causal ancestors",
            ),
            UnitFailure::UndecodableFrame => Error::new(Code::CrdtRejected, "unit frame rejected"),
            UnitFailure::FrameMissingAncestors => Error::new(
                Code::CrdtRejected,
                "unit frame has missing causal ancestors",
            ),
            UnitFailure::ReadOnly { .. } => Error::new(
                Code::SchemaTooNew,
                "Profile unit format is newer than this build",
            ),
            UnitFailure::IncomingTooNew { .. } => Error::new(
                Code::SchemaTooNew,
                "incoming unit format is newer than this build",
            ),
            UnitFailure::Crdt => Error::new(Code::StorageFailed, "unit CRDT operation failed"),
        }
    }
}

/// Store's units gate writes on the document schema [`Compatibility`].
impl koru_loro_unit::unit_doc::Writability for Compatibility {
    const WRITABLE: Self = Compatibility::Writable;
    fn too_new(self) -> Option<(i64, i64)> {
        match self {
            Compatibility::Writable => None,
            Compatibility::TooNew { found, understood } => Some((found, understood)),
        }
    }
}

// ------------------------------------------------- typed JSON history helpers
//
// Shared by every walker of Loro's typed JSON history (the personal
// migration's namespace transcoder and the root-catalog export redaction),
// so each refuses the same shapes by the same names.

/// The kind of an operation, for a refusal message. A unit built of maps
/// holds only `map` operations; every other name here is a refusal.
pub(crate) fn op_kind(content: &JsonOpContent) -> &'static str {
    match content {
        JsonOpContent::Map(_) => "map",
        JsonOpContent::List(_) => "list",
        JsonOpContent::MovableList(_) => "movable list",
        JsonOpContent::Text(_) => "text",
        JsonOpContent::Tree(_) => "tree",
        JsonOpContent::Future(_) => "future",
    }
}

/// The nearest non-mergeable ancestor of a container: a named root for a
/// root or for a chain of `ensure_mergeable_map` children under one, or the
/// ordinary (op-id) container the chain hangs from. A mergeable id encodes
/// its parent and key, so this needs no document.
pub(crate) fn non_mergeable_ancestor(container: &ContainerID) -> ContainerID {
    let mut current = container.clone();
    while let Some((parent, _, _)) = current.parse_mergeable() {
        current = parent;
    }
    current
}
