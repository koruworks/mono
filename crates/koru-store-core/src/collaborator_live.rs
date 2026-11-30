// SPDX-License-Identifier: MPL-2.0

//! Reversible Live1 payload codecs. Parsing is not authority, adoption,
//! persistence, a local-pending acknowledgement, or permission to publish.
//! Foreign consumers must enforce the host's internal-build gate and their
//! separately authenticated current source AND local/remote reader audiences.

use crate::{Code, Error, Result};

pub mod content;
pub mod governance;
pub mod manifest;
mod reader;
pub mod version;

/// The governance cut and transfer digest are auth's now, beside the
/// material they are computed over (`koru_auth_core::governance::material`).
pub use koru_auth_core::governance::material::{GovernanceCut, TransferId};

pub(super) fn invalid() -> Error {
    Error::bare(Code::InvalidRequest)
}

pub(super) fn oversized() -> Error {
    Error::bare(Code::PayloadTooLarge)
}
