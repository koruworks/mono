// SPDX-License-Identifier: MPL-2.0

use super::*;

/// The field report: the worker panicked opening its Store client and the
/// window waited on it for the rest of the session.
#[test]
fn a_worker_that_panics_answers_with_an_error_that_says_why() {
    let result: Result<(), ImportError> =
        guarded(|| panic!("build the gateway client: Too many open files"));
    let error = result.unwrap_err().to_string();
    assert!(error.contains("stopped unexpectedly"), "{error}");
    assert!(error.contains("Too many open files"), "{error}");

    let formatted: Result<(), ImportError> = guarded(|| panic!("{} of {}", 3, 9));
    assert!(formatted.unwrap_err().to_string().contains("3 of 9"));
}

#[test]
fn a_worker_that_returns_is_passed_through_untouched() {
    assert_eq!(guarded(|| Ok(7)).unwrap(), 7);
    let refused: Result<(), ImportError> = guarded(|| Err(ImportError::new("not a notebook")));
    assert_eq!(refused.unwrap_err().to_string(), "not a notebook");
    let cancelled: Result<(), ImportError> = guarded(|| Err(ImportError::cancelled()));
    assert!(cancelled.is_err());
}

/// One line per stage, however many notes report progress inside it.
#[test]
fn a_stage_is_noted_once_when_it_is_entered() {
    let log = StageLog::new("test");
    assert!(log.entered(ImportStage::Inspecting));
    assert!(!log.entered(ImportStage::Inspecting));
    assert!(log.entered(ImportStage::Converting));
    assert!(!log.entered(ImportStage::Converting));
    // A second source goes back through the stages; that is news again.
    assert!(log.entered(ImportStage::Inspecting));
}

#[test]
fn warnings_are_counted_by_kind_in_the_order_they_first_appear() {
    let warning = |code| koru_import::ImportWarning {
        source: PathBuf::from("source"),
        code,
        arguments: Vec::new(),
        message: String::new(),
    };
    let omitted = Some(koru_import::ImportWarningCode::EvernoteNoteOmitted);
    let rejected = Some(koru_import::ImportWarningCode::EnexSecurityRejected);

    assert_eq!(
        tally(&[
            warning(omitted),
            warning(None),
            warning(rejected),
            warning(omitted),
        ]),
        [
            ("evernote_note_omitted", 2),
            ("uncoded", 1),
            ("enex_security_rejected", 1),
        ]
    );
    assert!(tally(&[]).is_empty());
}

/// Every distinct reason is written once with its count, the commonest first,
/// so an import with hundreds of warnings reads as a short list of what to
/// build. A warning without a code is not written: its text may name a file.
#[test]
fn reasons_are_counted_per_distinct_reason_most_frequent_first() {
    let warning = |code, message: &str| koru_import::ImportWarning {
        source: PathBuf::from("source"),
        code,
        arguments: Vec::new(),
        message: message.to_owned(),
    };
    let unknown = Some(koru_import::ImportWarningCode::EvernoteUnknownElement);
    let mismatch = Some(koru_import::ImportWarningCode::EvernoteMimeMismatch);

    assert_eq!(
        reasons(&[
            warning(unknown, "<sup>"),
            warning(unknown, "<cite>"),
            warning(None, "a file name"),
            warning(mismatch, "<cite>"),
            warning(unknown, "<cite>"),
            warning(unknown, "<cite>"),
        ]),
        [
            ("evernote_unknown_element", "<cite>", 3),
            ("evernote_unknown_element", "<sup>", 1),
            ("evernote_mime_mismatch", "<cite>", 1),
        ]
    );
}
