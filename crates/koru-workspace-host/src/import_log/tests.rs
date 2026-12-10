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
        subject: None,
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
        subject: None,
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
            reason("evernote_unknown_element", "<cite>", 3, None),
            reason("evernote_unknown_element", "<sup>", 1, None),
            reason("evernote_mime_mismatch", "<cite>", 1, None),
        ]
    );
}

fn reason(code: &'static str, shape: &str, count: usize, example: Option<&str>) -> Reason {
    Reason {
        code,
        shape: shape.to_owned(),
        count,
        example: example.map(str::to_owned),
    }
}

/// Reasons that differ only in a number are one line with the first written
/// out, so 875 notes left out by number cannot use up the limit. A number
/// that is part of a name stays, because it says which kind.
#[test]
fn reasons_that_differ_only_in_a_number_are_counted_together() {
    let omitted = |message: &str| koru_import::ImportWarning {
        subject: None,
        source: PathBuf::from("source"),
        code: Some(koru_import::ImportWarningCode::EvernoteNoteOmitted),
        arguments: Vec::new(),
        message: message.to_owned(),
    };
    assert_eq!(
        reasons(&[
            omitted("note 345 was left out: pos is 93, but the length is 4"),
            omitted("note 9,812 was left out: pos is 46, but the length is 3"),
            omitted("element <h1> in utf-8 named a.mp3"),
        ]),
        [
            reason(
                "evernote_note_omitted",
                "note N was left out: pos is N, but the length is N",
                2,
                Some("note 345 was left out: pos is 93, but the length is 4"),
            ),
            reason(
                "evernote_note_omitted",
                "element <h1> in utf-8 named a.mp3",
                1,
                None,
            ),
        ]
    );
}

struct OneBlob {
    fails: bool,
}

impl koru_import::BlobSink for OneBlob {
    fn put(
        &self,
        _bytes: Vec<u8>,
        mime: &str,
        _filename: Option<&str>,
    ) -> Result<koru_import::StoredBlob, ImportError> {
        if self.fails {
            return Err(ImportError::new("refused"));
        }
        Ok(koru_import::StoredBlob {
            hash: "hash".into(),
            mime: mime.to_owned(),
        })
    }
}

/// Every file handed to the Store is counted, a refused one as failed too,
/// and the time to the first is kept from the first only.
#[test]
fn files_handed_to_the_store_are_counted_and_timed() {
    use koru_import::BlobSink as _;

    let inner = OneBlob { fails: false };
    let sink = TimedBlobSink::new(&inner);
    assert_eq!(sink.times().first_after_ms, None);
    assert_eq!(sink.times().stored, 0);
    sink.put(vec![1], "image/png", None).expect("stored");
    let first = sink.times().first_after_ms;
    assert!(first.is_some());
    sink.put_from(
        &|| Box::new(std::io::Cursor::new(vec![2])),
        "image/png",
        None,
    )
    .expect("stored");
    let times = sink.times();
    assert_eq!((times.stored, times.failed), (2, 0));
    assert_eq!(times.first_after_ms, first);

    let inner = OneBlob { fails: true };
    let sink = TimedBlobSink::new(&inner);
    assert!(sink.put(vec![1], "image/png", None).is_err());
    assert_eq!((sink.times().stored, sink.times().failed), (1, 1));
}

/// A line is due thirty seconds after the last, and carries only what was
/// stored since then; the totals keep everything.
#[test]
fn the_store_pass_says_how_far_it_is_every_thirty_seconds() {
    let mut log = StoringLog::new("evernote", 3);
    let start = log.last_line;
    log.all.add(Duration::from_millis(200), false);
    log.since_line.add(Duration::from_millis(200), false);
    log.all.add(Duration::from_millis(900), true);
    log.since_line.add(Duration::from_millis(900), true);
    assert_eq!(log.due(start + Duration::from_secs(29)), None);
    assert_eq!(
        log.due(start + STORING_LINE_EVERY),
        Some(Span {
            calls: 2,
            micros: 1_100_000,
            slowest_micros: 900_000,
            asked_again: 1,
        })
    );
    assert_eq!(
        log.due(start + STORING_LINE_EVERY + Duration::from_secs(1)),
        None
    );
    assert_eq!(log.since_line, Span::default());
    let times = log.times();
    assert_eq!(
        (
            times.calls,
            times.store_ms,
            times.slowest_ms,
            times.asked_again
        ),
        (2, 1100, 900, 1)
    );
}
