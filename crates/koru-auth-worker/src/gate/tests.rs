// SPDX-License-Identifier: MPL-2.0

//! The gate's ordering rules, with consumers played by the test: no thread
//! is needed to show an order, because the gate never waits.

use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;

fn gate() -> Gate {
    Gate::new(Incarnation::from_bytes([1; 16]))
}

fn workspace(n: u128) -> WorkspaceId {
    WorkspaceId::from_uuid(uuid::Uuid::from_u128(n))
}

/// Close `workspace` and install a view for the new generation.
fn changed(gate: &Gate, workspace: WorkspaceId, revision: u64) -> u64 {
    let generation = gate.close(workspace).unwrap();
    assert!(gate.open(workspace, generation, revision).unwrap());
    generation
}

#[test]
fn a_workspace_is_closed_until_a_view_is_installed_for_its_generation() {
    let gate = gate();
    let store = gate.register("store", None).unwrap();
    let w = workspace(1);
    assert_eq!(gate.cut(w).unwrap(), None);
    assert_eq!(gate.admit(&store, w, 1), Err(Refused::Closed));
    let generation = gate.close(w).unwrap();
    assert_eq!(generation, 1);
    assert_eq!(gate.admit(&store, w, 1), Err(Refused::Closed));
    assert!(gate.open(w, 1, 7).unwrap());
    assert_eq!(
        gate.cut(w).unwrap(),
        Some(Cut {
            generation: 1,
            revision: Some(7)
        })
    );
    assert_eq!(gate.admit(&store, w, 1), Ok(()));
    // Another workspace is not opened by this one.
    assert_eq!(gate.admit(&store, workspace(2), 1), Err(Refused::Closed));
}

#[test]
fn closing_refuses_new_effects_at_once_and_the_old_generation_for_good() {
    let gate = gate();
    let store = gate.register("store", None).unwrap();
    let w = workspace(1);
    let first = changed(&gate, w, 1);
    assert_eq!(gate.admit(&store, w, first), Ok(()));
    // A removal is being committed: closed before anything is queued or
    // written, so no new effect is admitted under the old view.
    let second = gate.close(w).unwrap();
    assert_eq!(
        gate.admit(&store, w, first),
        Err(Refused::Stale { current: second })
    );
    assert_eq!(gate.admit(&store, w, second), Err(Refused::Closed));
    assert_eq!(
        gate.publish(w, first, || unreachable!()),
        Err::<(), _>(Refused::Stale { current: second })
    );
    assert!(gate.open(w, second, 2).unwrap());
    // The old generation never passes again, though the workspace is open.
    assert_eq!(
        gate.admit(&store, w, first),
        Err(Refused::Stale { current: second })
    );
    assert_eq!(gate.admit(&store, w, second), Ok(()));
}

#[test]
fn a_view_committed_for_a_generation_that_was_closed_again_does_not_open() {
    let gate = gate();
    let store = gate.register("store", None).unwrap();
    let w = workspace(1);
    let first = gate.close(w).unwrap();
    // A second change arrives while the first is still being committed.
    let second = gate.close(w).unwrap();
    assert!(!gate.open(w, first, 1).unwrap());
    assert_eq!(gate.admit(&store, w, second), Err(Refused::Closed));
    assert!(gate.open(w, second, 2).unwrap());
    assert_eq!(gate.admit(&store, w, second), Ok(()));
}

#[test]
fn a_removal_is_enforced_only_when_every_consumer_acknowledged_it() {
    let gate = gate();
    let store = gate.register("store", None).unwrap();
    let chat = gate.register("chat", None).unwrap();
    let w = workspace(1);
    let first = changed(&gate, w, 1);
    for consumer in [&store, &chat] {
        gate.acknowledge(consumer, w, first, Installed::View)
            .unwrap();
    }
    assert!(gate.enforced(w, first).unwrap());
    // The removal: durable at `second`. The Store drains and installs it;
    // Chat is hung.
    let second = changed(&gate, w, 2);
    gate.acknowledge(&store, w, second, Installed::View)
        .unwrap();
    assert!(!gate.enforced(w, second).unwrap());
    assert_eq!(gate.outstanding(w, second).unwrap(), vec!["chat"]);
    // Hung or not, nothing of Chat's passes under the view it still holds.
    assert_eq!(
        gate.admit(&chat, w, first),
        Err(Refused::Stale { current: second })
    );
    // A closed installation is enough for enforcement.
    gate.acknowledge(&chat, w, second, Installed::Closed)
        .unwrap();
    assert!(gate.enforced(w, second).unwrap());
    // A consumer whose worker stopped no longer holds anything up.
    let third = changed(&gate, w, 3);
    gate.acknowledge(&store, w, third, Installed::View).unwrap();
    assert!(!gate.enforced(w, third).unwrap());
    gate.deregister(&chat).unwrap();
    assert!(gate.enforced(w, third).unwrap());
    assert_eq!(gate.admit(&chat, w, third), Err(Refused::Unregistered));
}

#[test]
fn an_acknowledgement_must_be_for_something_the_gate_gave_this_consumer() {
    let gate = gate();
    let store = gate.register("store", None).unwrap();
    let w = workspace(1);
    // A workspace the gate has never closed.
    assert_eq!(
        gate.acknowledge(&store, w, 1, Installed::View),
        Err(Refused::Closed)
    );
    let first = changed(&gate, w, 1);
    // A generation that has not happened.
    assert_eq!(
        gate.acknowledge(&store, w, first + 1, Installed::View),
        Err(Refused::Stale { current: first })
    );
    let second = changed(&gate, w, 2);
    gate.acknowledge(&store, w, second, Installed::View)
        .unwrap();
    // A late acknowledgement of the older generation lowers nothing.
    gate.acknowledge(&store, w, first, Installed::Closed)
        .unwrap();
    assert!(gate.enforced(w, second).unwrap());
    // A registration of another run of auth, or of a run that ended.
    let other = Gate::new(Incarnation::from_bytes([2; 16]));
    let foreign = other.register("store", None).unwrap();
    assert_eq!(
        gate.acknowledge(&foreign, w, second, Installed::View),
        Err(Refused::Unregistered)
    );
    gate.deregister(&store).unwrap();
    assert_eq!(
        gate.acknowledge(&store, w, second, Installed::View),
        Err(Refused::Unregistered)
    );
}

#[test]
fn a_consumer_that_registers_starts_closed_at_what_is_current() {
    let gate = gate();
    let store = gate.register("store", None).unwrap();
    let w = workspace(1);
    let first = changed(&gate, w, 1);
    gate.acknowledge(&store, w, first, Installed::View).unwrap();
    // The removal was closed before Chat registered: Chat never served
    // under an older view, so it does not hold this removal up...
    let second = gate.close(w).unwrap();
    let chat = gate.register("chat", None).unwrap();
    gate.acknowledge(&store, w, second, Installed::View)
        .unwrap();
    assert!(gate.enforced(w, second).unwrap());
    // ...and it serves nothing until it installs a view itself.
    assert!(gate.open(w, second, 2).unwrap());
    assert_eq!(gate.pending(&chat).unwrap(), Pending::Changes(vec![]));
    // Every later change waits for it.
    let third = changed(&gate, w, 3);
    gate.acknowledge(&store, w, third, Installed::View).unwrap();
    assert_eq!(gate.outstanding(w, third).unwrap(), vec!["chat"]);
    assert_eq!(
        gate.pending(&chat).unwrap(),
        Pending::Changes(vec![(w, third)])
    );
}

#[test]
fn a_full_queue_becomes_a_gap_and_the_cuts_are_read_again() {
    let gate = gate();
    let chat = gate.register("chat", None).unwrap();
    for n in 0..=QUEUE_BOUND as u128 {
        changed(&gate, workspace(n), 1);
    }
    assert_eq!(gate.pending(&chat).unwrap(), Pending::Gap);
    // After a gap the consumer reads every cut, and the queue works again.
    assert_eq!(gate.cuts().unwrap().len(), QUEUE_BOUND + 1);
    assert_eq!(gate.pending(&chat).unwrap(), Pending::Changes(vec![]));
    let generation = changed(&gate, workspace(0), 2);
    assert_eq!(
        gate.pending(&chat).unwrap(),
        Pending::Changes(vec![(workspace(0), generation)])
    );
}

#[test]
fn the_final_handoff_never_waits_and_never_passes_a_closed_workspace() {
    let gate = gate();
    let store = gate.register("store", None).unwrap();
    let w = workspace(1);
    let first = changed(&gate, w, 1);
    assert_eq!(gate.publish(w, first, || 5), Ok(5));
    {
        // Somebody holds the gate: contention is Busy, not a wait.
        let _held = gate.state.lock().unwrap();
        assert_eq!(
            gate.publish(w, first, || unreachable!()),
            Err::<(), _>(Refused::Busy)
        );
        assert_eq!(gate.admit(&store, w, first), Err(Refused::Busy));
    }
    // Ordered before the transfer: refused, and the transfer never runs.
    gate.close(w).unwrap();
    assert!(matches!(
        gate.publish(w, first, || unreachable!()),
        Err::<(), _>(Refused::Stale { .. })
    ));
}

#[test]
fn a_consumer_is_woken_outside_the_gate() {
    let gate = Arc::new(gate());
    let woken = Arc::new(AtomicUsize::new(0));
    let wake = {
        let (gate, woken) = (Arc::downgrade(&gate), Arc::clone(&woken));
        Arc::new(move || {
            // Reading the gate from the callback would deadlock if it were
            // called under the gate's lock.
            let gate = gate.upgrade().unwrap();
            assert!(gate.cuts().is_ok());
            woken.fetch_add(1, Ordering::SeqCst);
        })
    };
    let chat = gate.register("chat", Some(wake)).unwrap();
    let w = workspace(1);
    let generation = gate.close(w).unwrap();
    assert_eq!(woken.load(Ordering::SeqCst), 1);
    assert_eq!(
        gate.pending(&chat).unwrap(),
        Pending::Changes(vec![(w, generation)])
    );
}
