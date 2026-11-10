// SPDX-License-Identifier: MPL-2.0

//! Disposable, device-local directory search. No native document identities,
//! projection feeds, query history, synchronization or Store schema participate.
//! The caller owns filesystem inclusion and validates every returned path again.
//! All calls are blocking and belong on the gateway's background worker.

mod paths;
mod query;
mod storage;
mod types;

pub use storage::DirectoryIndex;
pub use types::*;

#[cfg(test)]
mod tests;
