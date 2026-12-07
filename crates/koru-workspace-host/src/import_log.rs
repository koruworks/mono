// SPDX-License-Identifier: MPL-2.0

//! What a content import leaves in the process log, and what happens when its
//! worker dies.
//!
//! An import runs on its own thread and answers the window with one message.
//! Two things about that were invisible in a report from the field:
//!
//! - **Nothing reached the log.** Every line the worker wrote went to stdout,
//!   which an installed app does not have. The log a person sends showed an
//!   import neither starting nor failing, and the reason it gave was only in a
//!   collapsed dialog on their screen.
//! - **A worker that panicked answered nobody.** The window kept its progress
//!   notice up and its `import_busy` set for the rest of the session, and the
//!   Stop button waited for the same thread.
//!
//! Lines here carry counts, sizes, stages and the error text. A path appears
//! only inside an error an importer worded, which is the same text the dialog
//! shows.

use std::any::Any;
use std::path::PathBuf;
use std::sync::Mutex;

use koru_import::{ImportError, ImportStage};

/// Total size on disk of the picked sources, for the start line. A path that
/// cannot be read counts as nothing; the importer reports it in its own words.
pub(crate) fn source_bytes(paths: &[PathBuf]) -> u64 {
    paths
        .iter()
        .filter_map(|path| path.metadata().ok())
        .filter(|meta| meta.is_file())
        .map(|meta| meta.len())
        .sum()
}

/// Logs a stage once, when the import enters it.
///
/// Progress arrives per note or per file, and a large export has tens of
/// thousands of them; a line each would bury the log the next report needs.
/// The stage a stalled import was *in* is the useful fact, and it is one line.
pub(crate) struct StageLog {
    format: &'static str,
    last: Mutex<Option<ImportStage>>,
}

impl StageLog {
    pub(crate) fn new(format: &'static str) -> Self {
        Self {
            format,
            last: Mutex::new(None),
        }
    }

    /// Whether `stage` is new, recording it. Split from the logging so the
    /// rule is tested without a subscriber.
    fn entered(&self, stage: ImportStage) -> bool {
        let mut last = self
            .last
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *last == Some(stage) {
            return false;
        }
        *last = Some(stage);
        true
    }

    pub(crate) fn note(&self, stage: ImportStage, total: Option<usize>) {
        if self.entered(stage) {
            tracing::info!(format = self.format, stage = ?stage, total = ?total, "import stage");
        }
    }
}

/// Run an import worker's body so that a panic is an answer.
///
/// The panic hook has already written the panic and its backtrace to the log
/// by the time this returns; what this adds is the `Err` the window is waiting
/// for, so the notice comes down, the dialog says what happened and the next
/// import can start.
pub(crate) fn guarded<T>(work: impl FnOnce() -> Result<T, ImportError>) -> Result<T, ImportError> {
    // The closure owns everything it touches or reaches it through channels
    // and a cancellation flag, none of which a panic leaves half-written.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).unwrap_or_else(|payload| {
        Err(ImportError::new(format!(
            "the import stopped unexpectedly: {}",
            panic_message(payload.as_ref())
        )))
    })
}

fn panic_message(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "no reason was given".to_owned())
}

/// How many reason lines one import may write. Reasons are counted, not
/// repeated, so a flaw in every one of thirty thousand notes is one line; the
/// bound is for reasons that differ every time, such as a note left out by
/// number.
const WARNING_LINES: usize = 400;

/// Writes what an import warned about: one line with the count of each kind,
/// then every distinct reason the importer gave with how many times it gave
/// it, most frequent first.
///
/// **Every reason, not the first few.** This used to write the first forty
/// warnings. An import with 504 then showed thirty-one copies of one sentence
/// and left 464 unexplained, and what to build next could not be read off it.
///
/// **The reason is the part a person never sees.** What they read is the
/// localized sentence for the warning's code, which says what happened and
/// never why. A refused export said it held unsafe XML and nothing, anywhere,
/// said which rule it broke. Only warnings with a code are written out: their
/// reasons are composed by the importer from rule names, counts and positions,
/// while a warning without a code may carry a file name or a title.
pub(crate) fn warnings(format: &'static str, warnings: &[koru_import::ImportWarning]) {
    if warnings.is_empty() {
        return;
    }
    for (code, count) in tally(warnings) {
        tracing::warn!(format, code, count, "import warnings");
    }
    let reasons = reasons(warnings);
    for (code, reason, count) in reasons.iter().take(WARNING_LINES) {
        tracing::warn!(format, code, count, reason = %reason, "import warning");
    }
    if reasons.len() > WARNING_LINES {
        tracing::warn!(
            format,
            unwritten = reasons.len() - WARNING_LINES,
            "import warning reasons past the limit were not written"
        );
    }
}

/// Each distinct reason of each coded warning with its count, most frequent
/// first; reasons that tie keep the order they first appeared in.
fn reasons(warnings: &[koru_import::ImportWarning]) -> Vec<(&'static str, &str, usize)> {
    let mut reasons: Vec<(&'static str, &str, usize)> = Vec::new();
    let mut index = std::collections::HashMap::new();
    for warning in warnings {
        let Some(code) = warning.code else { continue };
        let key = (code.as_str(), warning.message.as_str());
        match index.get(&key) {
            Some(at) => {
                let entry: &mut (&'static str, &str, usize) = &mut reasons[*at];
                entry.2 += 1;
            }
            None => {
                index.insert(key, reasons.len());
                reasons.push((key.0, key.1, 1));
            }
        }
    }
    reasons.sort_by(|a, b| b.2.cmp(&a.2));
    reasons
}

/// The count of each kind of warning, in the order each kind first appeared.
/// A warning without a code counts under `uncoded`.
fn tally(warnings: &[koru_import::ImportWarning]) -> Vec<(&'static str, usize)> {
    let mut counts: Vec<(&'static str, usize)> = Vec::new();
    for warning in warnings {
        let code = warning.code.map_or("uncoded", |code| code.as_str());
        match counts.iter_mut().find(|(known, _)| *known == code) {
            Some((_, count)) => *count += 1,
            None => counts.push((code, 1)),
        }
    }
    counts
}

#[cfg(test)]
mod tests;
