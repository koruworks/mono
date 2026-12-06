// SPDX-License-Identifier: MPL-2.0

//! Separately scoped Live1 exchange. The authenticated session reaches Ready,
//! is kept alive, and carries edits to documents both members hold
//! (`content`), changes to the workspace's list of documents (`manifest`),
//! and presence: who has a shared document open and where their caret is
//! (`presence`). Membership facts are not Live's: auth's own membership
//! session carries them (`koru_auth_server::peer`), and the Store follows
//! auth's gate. Live states only its governance cut, so content made at a
//! cut the receiver has not reached waits until auth delivers it.
//! Consumers must pass the internal-build host gate and enforce both current
//! source and reader authority.

mod content;
mod manifest;
pub(in crate::daemon) mod presence;
pub(in crate::daemon) mod protocol;
pub(in crate::daemon) mod session;
mod transfer;
