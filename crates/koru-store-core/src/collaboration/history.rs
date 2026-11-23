// SPDX-License-Identifier: MPL-2.0

//! Governance format 3's size bounds and causal history are the neutral
//! core's (`koru_auth_core::governance::history`, which documents what the
//! bounds guard and what they do not); this module is Store's view of them:
//! the same constants and rules at their existing paths, and the Store
//! errors its unit codec and write paths refuse with.

use super::*;

pub use koru_auth_core::governance::history::{
    FACT_WATERMARK, HistoryFull, MAX_DEPENDENCIES, MAX_FACTS, MAX_MEMBER_PROFILES, MAX_UNIT_BYTES,
    MEMBER_PROFILE_WATERMARK, NAMES_PER_MEMBER, OWNER_RESERVE, RESERVE_LIMIT, bounded_dependencies,
    names_fit, reserve_allows,
};

/// A name statement past [`NAMES_PER_MEMBER`].
pub fn names_full() -> Error {
    Error::new(
        Code::PayloadTooLarge,
        format!("a member can state its name at most {NAMES_PER_MEMBER} times in a workspace"),
    )
}

impl From<HistoryFull> for Error {
    fn from(error: HistoryFull) -> Self {
        Error::new(Code::PayloadTooLarge, error.to_string())
    }
}

pub(super) fn too_large() -> Error {
    Error::new(
        Code::PayloadTooLarge,
        "the governance unit exceeds its size bounds",
    )
}
