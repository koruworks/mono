// SPDX-License-Identifier: MPL-2.0

//! The identity bridge's rules, with no Store, no control host and no
//! runtime: publications are plain values and the device identity is handed
//! in. Every wait is bounded by [`BOUND`]; the bound is a liveness guard and
//! never orders two events.

use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use koru_auth_core::governance::fixtures::{identity, pinned, profile, reference};

use super::*;

const BOUND: Duration = Duration::from_secs(10);
const EVIDENCE: [u8; 32] = [1; 32];
const CHANGED: [u8; 32] = [2; 32];
const SESSION: SessionId = SessionId([9; 16]);

/// Member `n`'s device: the fixtures give it device id `[n; 16]`.
fn device(n: u8) -> [u8; 16] {
    [n; 16]
}

fn snapshot(session: SessionId, sequence: u64, fingerprint: [u8; 32]) -> Authorization {
    Authorization {
        session,
        sequence,
        fingerprint,
        local_device: device(1),
    }
}

fn list(session: SessionId, sequence: u64, members: &[u128]) -> BindingList {
    let encoded: Vec<(ProfileId, Vec<u8>)> = members
        .iter()
        .map(|n| (profile(*n), reference(*n).encode().unwrap()))
        .collect();
    BindingList {
        session,
        sequence,
        local_device: device(1),
        bindings: Arc::new(decode_bindings(
            encoded.iter().map(|(p, bytes)| (*p, bytes.as_slice())),
        )),
    }
}

/// A session with its snapshot, the device identity confirmed, and member
/// 1's own binding published: the state in which member 1 is bound.
fn bound() -> Identity {
    let state = Identity::new();
    state.begin(SESSION);
    assert!(state.authorized(&snapshot(SESSION, 1, EVIDENCE)).applied);
    let waiting = state.waiting().unwrap();
    assert!(state.install_identity(&waiting, identity(1)));
    assert!(state.bindings_replaced(&list(SESSION, 2, &[1])).applied);
    state
}

/// Whether a writer is queued on the barrier: a thread blocked in
/// `RwLock::write` cannot announce it, so watch for the lock refusing a new
/// reader.
fn writer_queued(state: &Identity) -> bool {
    let deadline = Instant::now() + BOUND;
    while Instant::now() < deadline {
        if state.barrier().try_read().is_err() {
            return true;
        }
        thread::sleep(Duration::from_millis(2));
    }
    false
}

#[test]
fn nothing_is_bound_until_a_session_its_evidence_an_identity_and_a_list() {
    let state = Identity::new();
    let actor = pinned(1);
    assert_eq!(state.current(&actor), Err(Denied::Unavailable));
    // A publication with no session is ignored.
    assert!(!state.authorized(&snapshot(SESSION, 1, EVIDENCE)).applied);
    assert!(!state.bindings_replaced(&list(SESSION, 2, &[1])).applied);
    state.begin(SESSION);
    assert!(state.live().is_none());
    // A list before the session's evidence is ignored too.
    assert!(!state.bindings_replaced(&list(SESSION, 1, &[1])).applied);
    let signals = state.authorized(&snapshot(SESSION, 2, EVIDENCE));
    assert!(signals.applied);
    assert!(signals.refresh.is_some(), "the identity is asked for");
    assert_eq!(state.current(&actor), Err(Denied::Unavailable));
    // The list without a confirmed identity binds nothing.
    assert!(state.bindings_replaced(&list(SESSION, 3, &[1])).applied);
    assert_eq!(state.current(&actor), Err(Denied::Unavailable));
    assert!(state.member_reference(profile(1)).is_err());
    let waiting = state.waiting().unwrap();
    assert!(state.install_identity(&waiting, identity(1)));
    assert_eq!(state.current(&actor), Ok(()));
    assert_eq!(state.member_reference(profile(1)), Ok(reference(1)));
    assert_eq!(state.bound_references(), vec![reference(1)]);
}

#[test]
fn a_publication_from_another_session_installs_nothing() {
    let state = bound();
    let old = SessionId([8; 16]);
    // A link that was replaced: its late list and snapshot change nothing,
    // however new their sequence.
    assert!(!state.bindings_replaced(&list(old, 100, &[1, 2])).applied);
    assert!(!state.authorized(&snapshot(old, 101, CHANGED)).applied);
    assert_eq!(state.current(&pinned(1)), Ok(()));
    assert_eq!(state.live().unwrap().fingerprint, EVIDENCE);
    // Its late end does not revoke the live session either.
    state.end(old);
    assert_eq!(state.current(&pinned(1)), Ok(()));
    // A new session starts with nothing, and the previous session's list is
    // not carried into it.
    let next = SessionId([7; 16]);
    state.begin(next);
    assert_eq!(state.current(&pinned(1)), Err(Denied::Unavailable));
    assert!(!state.bindings_replaced(&list(SESSION, 200, &[1])).applied);
    assert!(state.live().is_none());
    state.end(next);
    assert!(state.load().unwrap().session.is_none());
}

#[test]
fn a_sequence_that_is_not_newer_is_ignored() {
    let state = bound();
    assert!(!state.bindings_replaced(&list(SESSION, 2, &[])).applied);
    assert!(!state.authorized(&snapshot(SESSION, 1, CHANGED)).applied);
    assert_eq!(state.current(&pinned(1)), Ok(()));
}

#[test]
fn changed_evidence_revokes_and_unchanged_evidence_does_not() {
    let state = bound();
    // Only the sequence moved: the list and the identity stay.
    let signals = state.authorized(&snapshot(SESSION, 3, EVIDENCE));
    assert!(signals.applied);
    assert_eq!(signals.refresh, None);
    assert_eq!(state.current(&pinned(1)), Ok(()));
    // The fingerprint moved: the list and the identity are dropped, and the
    // identity is asked for again.
    let signals = state.authorized(&snapshot(SESSION, 4, CHANGED));
    assert!(signals.applied);
    assert!(signals.refresh.is_some());
    assert_eq!(state.current(&pinned(1)), Err(Denied::Unavailable));
    let inputs = state.live().unwrap();
    assert!(inputs.bindings.is_empty());
    assert_eq!(inputs.identity, None);
    // Nothing is bound again until both come back.
    assert!(state.bindings_replaced(&list(SESSION, 5, &[1])).applied);
    assert_eq!(state.current(&pinned(1)), Err(Denied::Unavailable));
    let waiting = state.waiting().unwrap();
    assert!(state.install_identity(&waiting, identity(1)));
    assert_eq!(state.current(&pinned(1)), Ok(()));
}

#[test]
fn an_identity_fetched_for_superseded_evidence_is_not_installed() {
    let state = Identity::new();
    state.begin(SESSION);
    state.authorized(&snapshot(SESSION, 1, EVIDENCE));
    let stale = state.waiting().unwrap();
    // The evidence moved while the fetch was in flight.
    state.authorized(&snapshot(SESSION, 2, CHANGED));
    assert!(!state.install_identity(&stale, identity(1)));
    assert!(state.waiting().is_some());
    // An identity of another device than the snapshot names never installs.
    let waiting = state.waiting().unwrap();
    assert!(!state.install_identity(&waiting, identity(2)));
    assert!(state.install_identity(&waiting, identity(1)));
    // And an installed identity is not replaced in place.
    assert!(!state.install_identity(&waiting, identity(1)));
}

#[test]
fn only_the_published_origin_binding_of_this_device_binds() {
    let state = bound();
    // Another Profile: nothing published for it.
    assert_eq!(state.current(&pinned(2)), Err(Denied::Unavailable));
    // This Profile under another binding: a positive mismatch.
    let mut other = pinned(1);
    other.binding = reference(2).id().unwrap();
    assert_eq!(state.current(&other), Err(Denied::NotThisActor));
    // This Profile from another device.
    let mut elsewhere = pinned(1);
    elsewhere.device = device(2);
    assert_eq!(state.current(&elsewhere), Err(Denied::NotThisActor));
    // A reference that is another device's origin claim binds nothing here,
    // though it decodes and names its own Profile.
    assert!(state.bindings_replaced(&list(SESSION, 3, &[1, 2])).applied);
    assert_eq!(state.current(&pinned(1)), Ok(()));
    assert_eq!(state.current(&pinned(2)), Err(Denied::NotThisActor));
    assert_eq!(state.bound_references(), vec![reference(1)]);
    assert_eq!(
        state.member_reference(profile(2)),
        Err(Denied::NotThisActor)
    );
}

#[test]
fn a_list_that_does_not_decode_whole_is_empty() {
    let good = reference(1).encode().unwrap();
    // An entry filed under another Profile than its reference names.
    assert!(decode_bindings([(profile(2), good.as_slice())]).is_empty());
    // A Profile listed twice.
    assert!(
        decode_bindings([(profile(1), good.as_slice()), (profile(1), good.as_slice())]).is_empty()
    );
    // One bad entry empties the rest.
    assert!(
        decode_bindings([(profile(1), good.as_slice()), (profile(3), &b"junk"[..])]).is_empty()
    );
    assert_eq!(decode_bindings([(profile(1), good.as_slice())]).len(), 1);
}

#[test]
fn a_list_for_another_device_binds_nothing() {
    let state = bound();
    let mut foreign = list(SESSION, 3, &[1]);
    foreign.local_device = device(2);
    assert!(state.bindings_replaced(&foreign).applied);
    assert!(state.live().unwrap().bindings.is_empty());
    assert_eq!(state.current(&pinned(1)), Err(Denied::Unavailable));
}

#[test]
fn a_refused_list_is_withdrawn_for_its_session_only() {
    let state = bound();
    state.withdraw_bindings(SessionId([8; 16]));
    assert_eq!(state.current(&pinned(1)), Ok(()));
    state.withdraw_bindings(SESSION);
    assert_eq!(state.current(&pinned(1)), Err(Denied::Unavailable));
    assert!(state.live().is_some(), "the session's evidence stays");
}

#[test]
fn an_effect_is_admitted_whole_or_not_at_all() {
    let state = bound();
    assert_eq!(state.with_current(&pinned(1), || 7), Ok(7));
    assert_eq!(
        state.with_current(&pinned(2), || unreachable!()),
        Err::<(), _>(Denied::Unavailable)
    );
    state.end(SESSION);
    assert_eq!(
        state.with_current(&pinned(1), || unreachable!()),
        Err::<(), _>(Denied::Unavailable)
    );
}

/// A changed list waits for the effect admitted before it, refuses new
/// effects while it waits, and is installed only afterwards.
#[test]
fn a_changed_list_drains_what_was_admitted_first() {
    let state = Arc::new(bound());
    let admitted = state.admit().unwrap();
    assert_eq!(state.current(&pinned(1)), Ok(()));
    let (done, finished) = mpsc::channel();
    let revoker = {
        let state = Arc::clone(&state);
        thread::spawn(move || {
            let signals = state.bindings_replaced(&list(SESSION, 3, &[]));
            let _ = done.send(signals);
        })
    };
    assert!(
        writer_queued(&state),
        "the revocation never reached the barrier"
    );
    // Refused before it drained: no new effect is admitted under the old
    // list, and the old one is still running.
    assert!(state.live().is_none());
    assert_eq!(state.current(&pinned(1)), Err(Denied::Unavailable));
    assert!(finished.try_recv().is_err());
    drop(admitted);
    let signals = finished.recv_timeout(BOUND).unwrap();
    assert!(signals.applied && signals.published);
    revoker.join().unwrap();
    assert!(state.live().unwrap().bindings.is_empty());
}

/// Re-arming with the list a revoking snapshot dropped, and an unchanged
/// list, take no drain: they complete while an effect is still held.
#[test]
fn rearming_the_dropped_list_and_an_unchanged_list_do_not_drain() {
    let state = bound();
    state.authorized(&snapshot(SESSION, 3, CHANGED));
    let waiting = state.waiting().unwrap();
    assert!(state.install_identity(&waiting, identity(1)));
    let admitted = state.admit().unwrap();
    // The same list again: covered by the snapshot's own drain.
    let signals = state.bindings_replaced(&list(SESSION, 4, &[1]));
    assert!(signals.applied && signals.published);
    assert_eq!(state.current(&pinned(1)), Ok(()));
    // Unchanged: only the sequence advances.
    let signals = state.bindings_replaced(&list(SESSION, 5, &[1]));
    assert!(signals.applied && !signals.published);
    assert_eq!(state.live().unwrap().sequence, 5);
    drop(admitted);
}

#[test]
fn a_poisoned_fence_refuses_for_good() {
    let state = Arc::new(bound());
    let poisoner = Arc::clone(&state);
    let _ = thread::spawn(move || {
        let _write = poisoner.barrier().write().unwrap();
        panic!("poison the barrier");
    })
    .join();
    assert!(state.admit().is_none());
    assert_eq!(
        state.with_current(&pinned(1), || unreachable!()),
        Err::<(), _>(Denied::Unavailable)
    );
    // Later publications install nothing.
    state.begin(SessionId([6; 16]));
    assert!(
        !state
            .authorized(&snapshot(SessionId([6; 16]), 1, EVIDENCE))
            .applied
    );
    assert!(state.live().is_none());
}
