// SPDX-License-Identifier: MPL-2.0

//! Separately scoped Live1 exchange. The authenticated session reaches Ready,
//! is kept alive, and carries membership facts between the two members
//! (`exchange`), edits to documents both hold (`content`) and changes to the
//! workspace's list of documents (`manifest`); no presence crosses it yet.
//! Consumers must pass the internal-build host gate and enforce both current
//! source and reader authority.

mod content;
mod exchange;
mod manifest;
pub(in crate::daemon) mod protocol;
pub(in crate::daemon) mod session;
mod transfer;
