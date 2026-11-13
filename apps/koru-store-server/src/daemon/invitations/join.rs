// SPDX-License-Identifier: MPL-2.0

//! Store-side Join consumer. Network exchanges return verified evidence only;
//! durable job/stage effects belong to separate exact fenced worker turns.
mod connection;
mod host;
mod transfer;
#[cfg(test)]
pub(in crate::daemon) use host::CompletionObserver;
pub(super) use host::{Queue, Work, execute};

pub(in crate::daemon) use crate::daemon::foreign_governance::require_internal_foreign_governance;
