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

/// Names the Join step a wordless refusal came from, so the log line for a
/// stopped attempt says where it stopped. The code is unchanged and a
/// refusal that already explains itself keeps its own words.
fn at(step: &'static str) -> impl FnOnce(koru_store_core::Error) -> koru_store_core::Error {
    move |error| {
        if !error.message().is_empty() {
            return error;
        }
        koru_store_core::Error::new(error.code(), step)
            .with_waiting_on(error.waiting_on().to_vec())
            .with_hold(error.hold().map(str::to_owned))
            .with_standing(error.standing().map(str::to_owned))
    }
}
