// SPDX-License-Identifier: MPL-2.0

//! The capture shortcut against a lease that stops being current.
use super::*;
use crate::store::StoreSession;
use koru_core::{DocumentId, Node, Parent, WorkspaceId};

/// A clean writer's replica and the lease a captured position holds.
fn writer() -> (StoreSession, PresenceScope, ReplicaLease) {
    use koru_store_core::collaboration::{Actor, BindingEvidenceId, Expected, FactId, Generation};
    let workspace = WorkspaceId::new();
    let document = DocumentId::new();
    let mut doc = WorkspaceDoc::create(workspace, "captured").unwrap();
    doc.stamp_document_id(document).unwrap();
    doc.insert(Parent::Root, Node::paragraph("text").unwrap())
        .unwrap();
    let (mut session, _link) = StoreSession::for_system_test(
        koru_store_core::WorkspaceId::from_uuid(workspace.as_uuid()),
        koru_store_core::DocumentId::from_uuid(document.as_uuid()),
    );
    let basis = koru_store_core::local_pending::LocalPublicationBasisV1 {
        workspace: session.workspace(),
        genesis: FactId([7; 32]),
        actor: Actor {
            profile: koru_store_core::ProfileId::new(),
            device: [3; 16],
            binding: BindingEvidenceId([4; 32]),
        },
        membership: Expected {
            generation: Generation::Initial,
            predecessor: None,
        },
    };
    session.configure_shared(Some(&basis), true);
    // The trusted installation seam: frontier, replica and a writer branch.
    session.accept_restored_snapshot(&doc, true);
    let lease = session.accepted_replica(&doc).expect("accepted").lease();
    let scope = PresenceScope {
        workspace: workspace.as_uuid(),
        document: document.as_uuid(),
    };
    (session, scope, lease)
}

fn key(scope: PresenceScope, lease: Option<ReplicaLease>) -> CaptureKey<u8> {
    CaptureKey {
        source: 1,
        privacy: 4,
        version: vec![1, 2, 3],
        selection: LocalSelection::Unavailable,
        lease: lease.map(|lease| (scope, lease)),
    }
}

#[test]
fn an_unchanged_capture_is_withdrawn_once_its_lease_is_retired() {
    let (mut session, scope, lease) = writer();
    let captured = key(scope, Some(lease));
    let same = |key: &CaptureKey<u8>| key.reuse(&1, 4, &[1, 2, 3], &LocalSelection::Unavailable);
    assert_eq!(same(&captured), Reuse::Unchanged);
    assert_eq!(
        captured.reuse(&1, 5, &[1, 2, 3], &LocalSelection::Unavailable),
        Reuse::Changed
    );

    // The writer's work is denied. Nothing about the caret changed, but the
    // position it published is no longer vouched for: it must be cleared.
    session.observe_denied();
    assert_eq!(same(&captured), Reuse::Retired);
    assert_eq!(
        captured.reuse(&1, 5, &[9], &LocalSelection::Unavailable),
        Reuse::Retired,
        "retirement wins over changed inputs too"
    );

    // A payload that claimed no position has nothing to withdraw.
    assert_eq!(same(&key(scope, None)), Reuse::Unchanged);
}

#[test]
fn a_dropped_editor_retires_the_capture_as_well() {
    let (session, scope, lease) = writer();
    let captured = key(scope, Some(lease));
    drop(session);
    assert_eq!(
        captured.reuse(&1, 4, &[1, 2, 3], &LocalSelection::Unavailable),
        Reuse::Retired
    );
}

fn refusal(stamp: Option<u64>) -> Refusal<u8> {
    Refusal {
        source: 1,
        privacy: 4,
        version: vec![1, 2, 3],
        selection: LocalSelection::Unavailable,
        stamp,
        document: None,
    }
}

#[test]
fn a_refused_capture_is_not_retried_until_its_inputs_or_the_replica_change() {
    let (mut session, _, _) = writer();
    let stamp = Some(session.presence_stamp());
    let refused = refusal(stamp);
    let holds = |refused: &Refusal<u8>, stamp| {
        refused.holds(&1, 4, &[1, 2, 3], &LocalSelection::Unavailable, stamp)
    };
    // Every later frame with the same inputs is refused without vector work.
    assert!(holds(&refused, stamp));
    assert!(!refused.holds(&1, 4, &[9], &LocalSelection::Unavailable, stamp));
    assert!(!refused.holds(&2, 4, &[1, 2, 3], &LocalSelection::Unavailable, stamp));
    // A writer's hold changes what the replica answers: try again.
    session.observe_denied();
    assert!(!holds(&refused, Some(session.presence_stamp())));
    // A document no session owns stays refused under the same inputs.
    assert!(refusal(None).holds(&1, 4, &[1, 2, 3], &LocalSelection::Unavailable, None));
}

#[test]
fn a_stopping_worker_is_rechecked_less_and_less_often_and_then_not_at_all() {
    let start = std::time::Instant::now();
    let mut recheck = StopRecheck::start(start);
    assert_eq!(recheck.deadline(), Some(start + StopRecheck::FIRST));
    // Advancing before the look is due changes nothing.
    recheck.advance(start);
    assert_eq!(recheck.next, start + StopRecheck::FIRST);
    let mut now = start;
    let mut intervals = Vec::new();
    while let Some(next) = recheck.deadline() {
        now = next;
        recheck.advance(now);
        intervals.push(recheck.interval);
        assert!(intervals.len() < 100, "rechecks never stopped");
    }
    assert!(
        intervals.windows(2).all(|pair| pair[0] <= pair[1]),
        "{intervals:?}"
    );
    assert_eq!(*intervals.last().unwrap(), StopRecheck::LONGEST);
    assert!(now.duration_since(start) <= StopRecheck::GIVE_UP + StopRecheck::LONGEST);
    assert!(
        intervals.len() < 30,
        "{} wakes for one stuck worker",
        intervals.len()
    );
}
