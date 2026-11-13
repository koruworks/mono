// SPDX-License-Identifier: MPL-2.0

use super::*;

mod captures;

#[test]
fn a_capture_starting_after_the_unsaved_snapshot_still_defers_close() {
    assert_eq!(
        work(&koru_workspace::Unconfirmed::default(), true),
        Work::Preserving
    );
}

#[test]
fn a_canceled_close_does_not_resume_when_the_worker_finishes() {
    let window = Arc::new(());
    let mut pending = PendingCloses::default();
    pending.request(7u64, &window, false);
    pending.cancel(&7);
    assert!(pending.take_ready(false).unwrap().next().is_none());
}

#[test]
fn a_reused_window_id_does_not_inherit_the_previous_windows_close() {
    let original = Arc::new(());
    let mut pending = PendingCloses::default();
    pending.request(7u64, &original, true);
    drop(original);
    let replacement = Arc::new(());
    let (_, intent) = pending.take_ready(false).unwrap().next().unwrap();
    assert!(!intent.matches(&replacement));
}

#[test]
fn repeated_close_requests_keep_one_current_intent_and_consume_it_once() {
    let window = Arc::new(());
    let mut pending = PendingCloses::default();
    pending.request(7u64, &window, true);
    pending.request(7u64, &window, false);
    let ready: Vec<_> = pending.take_ready(false).unwrap().collect();
    assert_eq!(ready.len(), 1);
    assert!(ready[0].1.matches(&window));
    assert!(!ready[0].1.for_update);
    assert!(pending.is_empty());
}

#[test]
fn retry_consumes_a_veto_and_rechecks_the_current_unsaved_frontier() {
    let window = Arc::new(());
    let mut pending = PendingCloses::default();
    pending.request(7u64, &window, false);
    let mut current = koru_workspace::Unconfirmed {
        documents: 1,
        document_list: false,
        not_buffered: Some("capture in flight".into()),
    };
    assert_eq!(work(&current, true), Work::Preserving);
    assert!(pending.take_ready(true).is_none());
    assert!(!pending.is_empty());
    // The first capture completed, but typing advanced the frontier before
    // retry: the actual host gate must wait for the newly started capture.
    current.not_buffered = Some("newer frontier is being saved".into());
    assert_eq!(work(&current, true), Work::Preserving);
    assert!(pending.take_ready(true).is_none());
    current.not_buffered = Some("capture failed".into());
    assert_eq!(work(&current, false), Work::AskLoss);
    let attempted: Vec<_> = pending.take_ready(false).unwrap().collect();
    assert_eq!(attempted.len(), 1);
    // The host's existing failure/cancel dialog vetoes this consumed attempt.
    // Another worker wake cannot turn that veto into an automatic close.
    assert!(pending.take_ready(false).unwrap().next().is_none());
    current.not_buffered = None;
    assert_eq!(work(&current, false), Work::AskUnsent);
}
