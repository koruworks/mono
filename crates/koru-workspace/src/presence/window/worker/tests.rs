// SPDX-License-Identifier: MPL-2.0

use super::*;
use std::sync::{atomic::AtomicUsize, mpsc};

fn blocked_worker(wake: Arc<dyn Fn() + Send + Sync>) -> (Worker, mpsc::Sender<()>) {
    let shared = Arc::new(Shared {
        commands: Mutex::new(Commands::default()),
        signal: Condvar::new(),
        output: Mutex::new(Batch::default()),
        abort: Mutex::new(None),
        stop: AtomicBool::new(false),
        stopped: AtomicBool::new(false),
        ui_retry: AtomicBool::new(false),
        wake,
    });
    let (release, wait) = mpsc::channel();
    let completion = std::thread::spawn(move || {
        let _ = wait.recv();
    });
    (Worker { shared, completion }, release)
}

fn scope() -> PresenceScope {
    PresenceScope {
        workspace: PresenceId::new_v4(),
        document: PresenceId::new_v4(),
    }
}

#[test]
fn contention_then_empty_wake_flushes_deferred_demand() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let counter = wakes.clone();
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        counter.fetch_add(1, Ordering::Relaxed);
    });
    let (worker, release) = blocked_worker(wake.clone());
    let shared = worker.shared.clone();
    let mut owner = WindowPresence::new(PresenceId::new_v4(), wake);
    owner.worker = Some(worker);
    let requested = scope();
    owner.desired.insert(requested);
    owner.desired_dirty = true;
    let held = shared.commands.lock().unwrap();
    owner.flush();
    assert!(owner.desired_dirty);
    drop(held);
    shared.take().unwrap();
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    assert!(!owner.poll()); // No delivery or reset accompanied this wake.
    assert!(!owner.desired_dirty);
    assert!(shared.commands.lock().unwrap().desired.contains(&requested));
    release.send(()).unwrap();
}

#[test]
fn repeated_attach_reuses_owner_and_replacement_waits_for_discovery_completion() {
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let id = PresenceId::new_v4();
    let mut slot = None;
    WindowPresence::attach(&mut slot, id, wake.clone());
    let first = slot.as_ref().unwrap().witness();
    let (worker, release) = blocked_worker(wake.clone());
    let shared = worker.shared.clone();
    slot.as_mut().unwrap().worker = Some(worker);
    WindowPresence::attach(&mut slot, id, wake.clone());
    assert!(first.same_owner(&slot.as_ref().unwrap().witness()));
    for _ in 0..8 {
        WindowPresence::attach(&mut slot, PresenceId::new_v4(), wake.clone());
        let next = slot.as_ref().unwrap();
        assert!(!first.is_current());
        assert!(Arc::ptr_eq(&next.worker.as_ref().unwrap().shared, &shared));
        assert!(next.worker.as_ref().unwrap().stopping());
        assert!(!next.worker.as_ref().unwrap().stopped());
        assert!(next.maintenance_deadline().is_some());
    }
    release.send(()).unwrap();
    // Wait on this test-owned thread, never from the production UI path.
    let worker = slot.as_mut().unwrap().worker.take().unwrap();
    let deadline = Instant::now() + Duration::from_secs(1);
    while !worker.completion.is_finished() {
        assert!(
            Instant::now() < deadline,
            "test-owned predecessor did not finish"
        );
        std::thread::yield_now();
    }
    slot.as_mut().unwrap().worker = Some(worker);
    assert!(slot.as_mut().unwrap().poll());
    assert!(slot.as_ref().unwrap().worker.is_none());
}

#[test]
fn room_refusal_isolated_and_transient_backoff_survives_reconnect() {
    let now = Instant::now();
    let denied = scope();
    let valid = scope();
    let transient = scope();
    let mut refusals = Refusals::default();
    refusals.refused(denied, true, now);
    assert!(!refusals.may_join(&denied, now + Duration::from_secs(100)));
    assert!(refusals.may_join(&valid, now));
    refusals.refused(transient, false, now);
    assert!(!refusals.may_join(&transient, now));
    assert!(refusals.may_join(&transient, now + Duration::from_secs(1)));
    refusals.refused(transient, false, now + Duration::from_secs(1));
    assert!(!refusals.may_join(&transient, now + Duration::from_secs(2)));
    refusals.demand(&HashSet::from([valid, transient]), HashSet::new());
    assert!(refusals.may_join(&denied, now)); // A real demand removal resets it.
}

#[test]
fn coalesced_remove_readd_resets_only_reentered_room_refusal() {
    let (worker, release) = blocked_worker(Arc::new(|| {}));
    let first = scope();
    let unrelated = scope();
    let desired = HashSet::from([first, unrelated]);
    let mut pending = HashMap::new();
    let mut reentered = HashSet::from([first]);
    assert!(worker.submit(Some(&desired), &mut pending, &mut reentered));
    assert!(reentered.is_empty());
    let (desired, _, reentered) = worker.shared.take().unwrap();
    assert_eq!(reentered, HashSet::from([first]));
    let now = Instant::now();
    let mut refusals = Refusals::default();
    refusals.refused(first, true, now);
    refusals.refused(unrelated, true, now);
    refusals.demand(&desired, reentered);
    assert!(refusals.may_join(&first, now));
    assert!(!refusals.may_join(&unrelated, now));
    release.send(()).unwrap();
}

#[test]
fn ambiguous_authority_or_missing_seed_refusal_can_later_join() {
    use koru_store_core::Code;
    use loro_protocol::protocol::JoinErrorCode;
    let target = scope();
    let now = Instant::now();
    let mut refusals = Refusals::default();
    for code in [Code::Forbidden, Code::ReadOnly, Code::DocumentNotFound] {
        let terminal = terminal_refusal(JoinErrorCode::AppError, Some(code.as_str()));
        assert!(!terminal);
        refusals.refused(target, terminal, now);
    }
    assert!(!terminal_refusal(JoinErrorCode::AuthFailed, None));
    assert!(terminal_refusal(
        JoinErrorCode::AppError,
        Some(Code::InvalidRequest.as_str())
    ));
    assert!(!refusals.may_join(&target, now));
    assert!(refusals.may_join(&target, now + Duration::from_secs(16)));
    refusals.accepted(&target); // Same successful-Joined transition as worker.
    assert!(refusals.may_join(&target, now));
    refusals.refused(target, false, now);
    assert!(refusals.may_join(&target, now + Duration::from_secs(1)));
}

/// A window that switches workspace or Profile in place gets a new Store
/// client. The owner whose worker connected with the old one is retired,
/// every context it handed out goes stale, and nothing starts again until
/// the old worker has finished.
#[test]
fn a_changed_store_client_retires_the_owner_and_waits_for_the_old_worker() {
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let (worker, release) = blocked_worker(wake.clone());
    let shared = worker.shared.clone();
    let workspace = crate::Workspace::new(
        koru_core::WorkspaceDoc::create(koru_core::WorkspaceId::new(), "window").unwrap(),
    );
    let mut owner = WindowPresence::new(PresenceId::new_v4(), wake);
    owner.worker = Some(worker);

    // The same client: nothing happens.
    owner.client_epoch = Some(workspace.store_client_epoch());
    let first = owner.witness();
    owner.reconcile(&workspace, []).unwrap();
    assert!(first.is_current());
    assert!(!owner.worker.as_ref().unwrap().stopping());

    // Another client (here: another Workspace value, as a Profile switch
    // builds): the old owner is retired and its worker told to stop.
    let switched = crate::Workspace::new(
        koru_core::WorkspaceDoc::create(koru_core::WorkspaceId::new(), "other").unwrap(),
    );
    assert_ne!(
        switched.store_client_epoch(),
        workspace.store_client_epoch()
    );
    owner.reconcile(&switched, []).unwrap();
    assert!(
        !first.is_current(),
        "contexts from the old connection are stale"
    );
    assert!(owner.witness().is_current());
    let predecessor = owner.worker.as_ref().expect("kept until it finishes");
    assert!(Arc::ptr_eq(&predecessor.shared, &shared));
    assert!(predecessor.stopping());
    assert_eq!(owner.client_epoch, None);
    assert!(owner.maintenance_deadline().is_some());
    release.send(()).unwrap();
}

#[test]
fn attaching_a_new_window_id_carries_the_stop_rechecks_over() {
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let (worker, release) = blocked_worker(wake.clone());
    let mut slot = None;
    WindowPresence::attach(&mut slot, PresenceId::new_v4(), wake.clone());
    slot.as_mut().unwrap().worker = Some(worker);
    WindowPresence::attach(&mut slot, PresenceId::new_v4(), wake.clone());
    let first = slot.as_ref().unwrap().stop_recheck.expect("started");
    WindowPresence::attach(&mut slot, PresenceId::new_v4(), wake);
    assert_eq!(
        slot.as_ref().unwrap().stop_recheck,
        Some(first),
        "a further replacement does not restart the backoff"
    );
    release.send(()).unwrap();
}

/// **A joined room resets the reconnect wait.** Failures in a row double it
/// to 16 s; a successful join on the next connection brings it back to 1 s,
/// so the connection's next end (a membership change, say) is retried after
/// a second, not after the 16 s the earlier failures had grown it to.
#[test]
fn a_joined_room_resets_the_reconnect_wait() {
    let now = Instant::now();
    let mut reconnect = Reconnect::new();
    let waits: Vec<Duration> = (0..6)
        .map(|_| reconnect.failed(now).duration_since(now))
        .collect();
    assert_eq!(
        waits,
        [1, 2, 4, 8, 16, 16].map(Duration::from_secs),
        "the wait doubles to 16 s"
    );
    reconnect.joined();
    assert_eq!(
        reconnect.failed(now).duration_since(now),
        Duration::from_secs(1),
        "after a join the next failure waited as long as before it"
    );
}

#[cfg(feature = "test-support")]
fn lives(privacy: u64) -> Lifetimes {
    Lifetimes {
        closed: Arc::new(AtomicBool::new(false)),
        privacy: Arc::new(AtomicU64::new(privacy)),
        pointer_shared: Arc::new(AtomicBool::new(true)),
        pointer_epochs: Arc::new(AtomicU64::new(0)),
    }
}

#[cfg(feature = "test-support")]
fn source(room: PresenceScope) -> PublicationSource {
    PublicationSource::fixture(
        StoreWorkspaceId::from_uuid(room.workspace),
        StoreDocumentId::from_uuid(room.document),
        PresenceId::new_v4(),
    )
}

/// **The window's Clear after a join is not offered a second time.** The
/// worker clears at the window's privacy as it joins; the window, seeing a
/// fresh source, queues a Clear at that same privacy. The client refuses a
/// Clear no newer than the room's as stale, which was the "no longer
/// matched the room" line on every page opening. It is skipped; a newer
/// Clear, a location, another source and a room told nothing yet are not.
#[cfg(feature = "test-support")]
#[test]
fn a_clear_the_room_was_already_told_is_not_offered_again() {
    let lives = lives(3);
    let room = scope();
    let joined = source(room);
    // What the worker records once its Clear on joining went out.
    let last = Pending::online(joined, 3, &lives);
    assert!(Pending::clear(joined, 3, &lives).already_said(Some(&last)));
    assert!(Pending::clear(joined, 2, &lives).already_said(Some(&last)));
    assert!(
        !Pending::clear(joined, 4, &lives).already_said(Some(&last)),
        "a newer boundary is said"
    );
    assert!(
        !Pending::state(joined, 3, Presence::online(), &lives).already_said(Some(&last)),
        "a location is never skipped"
    );
    assert!(
        !Pending::clear(source(room), 3, &lives).already_said(Some(&last)),
        "a rejoined room is told again"
    );
    assert!(!Pending::clear(joined, 3, &lives).already_said(None));
}

/// Each reason a queued packet may no longer leave is named, so the log
/// says which one a missing caret was dropped for.
#[cfg(feature = "test-support")]
#[test]
fn a_packet_that_may_no_longer_leave_says_why() {
    let lives = lives(3);
    let packet = Pending::state(source(scope()), 3, Presence::online(), &lives);
    assert_eq!(packet.stale_because(), None);
    lives.privacy.store(4, Ordering::Release);
    assert_eq!(
        packet.stale_because(),
        Some("a presence publication was dropped: a newer one replaced it")
    );
    lives.closed.store(true, Ordering::Release);
    assert_eq!(
        packet.stale_because(),
        Some("a presence publication was dropped: its window closed")
    );
}

/// The first of a reason is written at once; the rest of its minute are
/// counted into its next line, and another reason has a minute of its own.
#[test]
fn each_reason_is_written_once_a_minute_with_how_often_it_happened() {
    let mut tally = Tally(Vec::new());
    let start = Instant::now();
    assert_eq!(tally.note("dropped", start), Some(1));
    for second in 1..=5 {
        assert_eq!(
            tally.note("dropped", start + Duration::from_secs(second)),
            None
        );
    }
    assert_eq!(
        tally.note("refused", start + Duration::from_secs(5)),
        Some(1),
        "another reason is not held back by the first"
    );
    assert_eq!(
        tally.note("dropped", start + Duration::from_secs(61)),
        Some(6),
        "five held back and this one"
    );
    assert_eq!(tally.note("dropped", start + Duration::from_secs(62)), None);
}

/// The workspace room survives tab changes, but its transport generation must
/// advance just like every document room. Previously only the latest state was
/// queued, so the client rejected it for lacking the preceding Clear.
#[cfg(feature = "test-support")]
#[test]
fn workspace_navigation_queues_clear_before_the_destination_at_the_same_generation() {
    let mut owner = WindowPresence::new(PresenceId::new_v4(), Arc::new(|| {}));
    let room = scope();
    let page = PresenceScope {
        document: PresenceId::new_v4(),
        ..room
    };
    owner.workspace_room = Some(room);
    owner.rooms.insert(
        room,
        super::super::Room {
            ready: Some(Ready {
                source: source(room),
                metadata: crate::testing::presence_member(room, 1, 2, None),
            }),
            snapshot: DocumentSnapshot::empty(room),
            fixture_own: None,
        },
    );
    for destination in [Some(page), None, Some(page)] {
        owner.focus(
            1,
            None,
            destination,
            Some(7),
            if destination.is_some() {
                ViewDisposition::AcceptedDocument
            } else {
                ViewDisposition::Unsupported
            },
        );
        let packets: Vec<_> = owner.deferred.remove(&room).unwrap().take().collect();
        assert_eq!(
            packets.len(),
            2,
            "a retained room needs a reset before its new state"
        );
        assert!(packets[0].outgoing().is_none());
        assert_eq!(packets[0].privacy, packets[1].privacy);
        assert_eq!(packets[1].privacy, owner.privacy.load(Ordering::Acquire));
        assert_eq!(
            packets[1].outgoing().unwrap().view,
            destination.map_or(View::Away, |page| View::Elsewhere {
                document: page.document
            })
        );
        assert!(packets.iter().all(Pending::current));
    }
}
