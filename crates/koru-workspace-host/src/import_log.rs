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

/// How much memory the window's process holds now, in megabytes, for a stage
/// line; zero where the system does not say.
///
/// **On every stage line, always.** An import builds every converted document
/// before it stores the first, so how much the process holds after converting
/// and after storing is the number a report about memory needs, and it could
/// not be read from anything a person sent.
pub(crate) fn memory_mb() -> u64 {
    koru_process_stats::process().resident_bytes.unwrap_or(0) / (1024 * 1024)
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

/// How many reason lines one import may write. Reasons are counted by
/// their shape, so a flaw in every one of thirty thousand notes is one line,
/// and so is a note left out by number; the bound is for an import whose
/// reasons really are that many kinds.
const WARNING_LINES: usize = 400;

/// One kind of reason an import gave: the warning's code, the reason with its
/// numbers taken out, how many times it was given, and the first one as it
/// was written when the numbers were part of it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Reason {
    code: &'static str,
    shape: String,
    count: usize,
    example: Option<String>,
}

/// Writes what an import warned about: one line with the count of each kind,
/// then every distinct reason the importer gave with how many times it gave
/// it, most frequent first.
///
/// **Every reason, not the first few.** This used to write the first forty
/// warnings. An import with 504 then showed thirty-one copies of one sentence
/// and left 464 unexplained, and what to build next could not be read off it.
///
/// **Reasons that differ only in a number are one reason.** "note 345 was
/// left out" and "note 9,812 was left out" for the same cause used to be two
/// lines, and an import that left out 875 notes spent the whole limit on them
/// and cut off 579 other reasons. Each is now counted under its shape, with
/// the first one written out in full as `example`.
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
    for reason in reasons.iter().take(WARNING_LINES) {
        match &reason.example {
            Some(example) => tracing::warn!(
                format,
                code = reason.code,
                count = reason.count,
                reason = %reason.shape,
                example = %example,
                "import warning"
            ),
            None => tracing::warn!(
                format,
                code = reason.code,
                count = reason.count,
                reason = %reason.shape,
                "import warning"
            ),
        }
    }
    if reasons.len() > WARNING_LINES {
        tracing::warn!(
            format,
            unwritten = reasons.len() - WARNING_LINES,
            "import warning reasons past the limit were not written"
        );
    }
}

/// A reason with every number that stands alone replaced by `N`.
///
/// A number that is part of a word is kept: `<h1>`, `.mp3` and `utf-8` name
/// a kind of thing, while "note 345" and "pos is 93" name one instance.
fn shape(message: &str) -> String {
    let chars: Vec<char> = message.chars().collect();
    let mut shaped = String::with_capacity(message.len());
    let mut at = 0;
    while at < chars.len() {
        if !chars[at].is_ascii_digit() {
            shaped.push(chars[at]);
            at += 1;
            continue;
        }
        let start = at;
        while at < chars.len()
            && (chars[at].is_ascii_digit()
                || (matches!(chars[at], ',' | '.')
                    && chars.get(at + 1).is_some_and(char::is_ascii_digit)))
        {
            at += 1;
        }
        let joined_before = start > 0
            && (chars[start - 1].is_alphanumeric() || matches!(chars[start - 1], '-' | '.' | '/'));
        let joined_after = chars.get(at).is_some_and(|next| next.is_alphabetic());
        if joined_before || joined_after {
            shaped.extend(&chars[start..at]);
        } else {
            shaped.push('N');
        }
    }
    shaped
}

/// Each kind of reason of each coded warning with its count, most frequent
/// first; reasons that tie keep the order they first appeared in.
fn reasons(warnings: &[koru_import::ImportWarning]) -> Vec<Reason> {
    let mut reasons: Vec<Reason> = Vec::new();
    let mut index = std::collections::HashMap::new();
    for warning in warnings {
        let Some(code) = warning.code else { continue };
        let shape = shape(&warning.message);
        match index.get(&(code.as_str(), shape.clone())) {
            Some(at) => {
                let entry: &mut Reason = &mut reasons[*at];
                entry.count += 1;
            }
            None => {
                index.insert((code.as_str(), shape.clone()), reasons.len());
                let example = (shape != warning.message).then(|| warning.message.clone());
                reasons.push(Reason {
                    code: code.as_str(),
                    shape,
                    count: 1,
                    example,
                });
            }
        }
    }
    reasons.sort_by_key(|reason| std::cmp::Reverse(reason.count));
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
