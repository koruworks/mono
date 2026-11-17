// SPDX-License-Identifier: MPL-2.0

//! Store-side Join consumer. Network exchanges return verified evidence only;
//! durable job/stage effects belong to separate exact fenced worker turns.
mod connection;
mod host;
mod transfer;
/// The developer detail of the last bootstrap refusal of a sharer's data, so
/// a native test asserts the reason and not only the coarse Join status.
#[cfg(test)]
pub(in crate::daemon) static LAST_BOOTSTRAP_REFUSAL: std::sync::Mutex<Option<String>> =
    std::sync::Mutex::new(None);
#[cfg(test)]
pub(in crate::daemon) use host::CompletionObserver;
pub(super) use host::{Queue, Work, execute};
#[cfg(test)]
pub(in crate::daemon) use transfer::REJOIN_STOP_AFTER_MERGE;

pub(in crate::daemon) use crate::daemon::foreign_governance::require_internal_foreign_governance;
