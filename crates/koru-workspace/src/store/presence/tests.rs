// SPDX-License-Identifier: MPL-2.0
use super::*;
use crate::store::{link::fake::FakeLink, seed::SeededCandidate};
use koru_core::{DocumentId, Node, Parent, WorkspaceId};
use loro_protocol::UpdateStatusCode;

fn fixture() -> (StoreSession, Arc<FakeLink>, WorkspaceDoc, koru_core::NodeId) {
    let workspace = WorkspaceId::new();
    let document = DocumentId::new();
    let mut doc = WorkspaceDoc::create(workspace, "accepted positions").unwrap();
    doc.stamp_document_id(document).unwrap();
    let node = doc
        .insert(Parent::Root, Node::paragraph("accepted").unwrap())
        .unwrap();
    let (session, link) = StoreSession::for_system_test(
        StoreWorkspaceId::from_uuid(workspace.as_uuid()),
        StoreDocumentId::from_uuid(document.as_uuid()),
    );
    (session, link, doc, node)
}

fn install_snapshot(session: &mut StoreSession, doc: &WorkspaceDoc) {
    session.accept_source_frame(&doc.export_snapshot().unwrap());
    session.bind_source_replica(doc);
}

#[test]
fn clean_startup_viewer_has_accepted_positions_without_a_write_basis_or_durable_ack() {
    let (mut session, _, doc, _) = fixture();
    install_snapshot(&mut session, &doc);
    session.configure_shared(None, true);
    session.hold(&doc);
    assert!(session.needs_clean_restore());
    assert!(session.acked().is_none());
    assert!(
        !session.accepted(&doc),
        "durability is deliberately unchanged"
    );
    let source = session
        .accepted_replica(&doc)
        .expect("trusted readable snapshot");
    assert_eq!(source.document().version(), doc.version());
    assert!(
        source
            .lease()
            .is_current_for(session.workspace, session.document)
    );
}

#[test]
fn unacknowledged_writer_positions_wait_for_a_real_recognized_durable_ack() {
    let (mut session, _, mut doc, node) = fixture();
    install_snapshot(&mut session, &doc);
    doc.insert_text(node, 0, "local ").unwrap();
    assert!(session.accepted_replica(&doc).is_none());
    let batch = session.publish(&doc).unwrap().unwrap();
    session.record(koru_api_client::Ack {
        batch: loro_protocol::BatchId(999u64.to_le_bytes()),
        durable: true,
        status: UpdateStatusCode::Ok,
    });
    assert!(
        session.accepted_replica(&doc).is_none(),
        "foreign/late batch does not accept content"
    );
    session.record(koru_api_client::Ack {
        batch,
        durable: true,
        status: UpdateStatusCode::Ok,
    });
    assert!(session.accepted_replica(&doc).is_some());
    assert!(session.acked().unwrap().includes_vv(&doc.version()));
}

#[test]
fn accepted_seed_is_bound_to_its_actual_resource() {
    let (mut session, link, doc, _) = fixture();
    session.bind_source_replica(&doc);
    let mut seed = SeededCandidate::for_test(link.clone(), Some(doc.version()));
    seed.accepted_source = Some(AcceptedFrontier {
        workspace: session.workspace,
        document: StoreDocumentId::new(),
        version: doc.version(),
    });
    session.seed_accepted(seed);
    assert!(
        session.accepted_replica(&doc).is_none(),
        "foreign page seed is not source evidence"
    );
    let mut seed = SeededCandidate::for_test(link, Some(doc.version()));
    seed.accepted_source = Some(AcceptedFrontier {
        workspace: session.workspace,
        document: session.document,
        version: doc.version(),
    });
    session.seed_accepted(seed);
    assert!(session.accepted_replica(&doc).is_some());
}

#[test]
fn held_original_extras_remain_ineligible_even_if_release_clears_stranded() {
    let (mut session, _, mut doc, node) = fixture();
    install_snapshot(&mut session, &doc);
    doc.insert_text(node, 0, "refused ").unwrap();
    session.configure_shared(None, false);
    session.observe_denied();
    session.hold(&doc);
    assert!(session.is_stranded());
    assert!(session.accepted_replica(&doc).is_none());
    session.release();
    assert!(!session.is_stranded());
    assert!(
        session.accepted_replica(&doc).is_none(),
        "a boolean cannot grant accepted provenance"
    );
}

#[test]
fn accepted_incoming_frames_never_accept_the_whole_mixed_local_replica() {
    let (mut session, link, mut doc, node) = fixture();
    let snapshot = doc.export_snapshot().unwrap();
    session.accept_source_frame(&snapshot);
    session.bind_source_replica(&doc);
    let mut peer = WorkspaceDoc::from_snapshot(&snapshot).unwrap();
    doc.insert_text(node, 0, "private local ").unwrap();
    peer.insert_text(node, 0, "accepted peer ").unwrap();
    link.push(koru_api_client::Event::Updates {
        room: session.room.clone(),
        updates: vec![peer.export_all_updates().unwrap()],
    });
    assert!(session.drain(&mut doc).unwrap());
    assert!(
        session
            .accepted_source
            .as_ref()
            .unwrap()
            .includes_vv(&peer.version())
    );
    assert!(
        !session
            .accepted_source
            .as_ref()
            .unwrap()
            .includes_vv(&doc.version())
    );
    assert!(session.accepted_replica(&doc).is_none());
    assert!(
        session.acked().is_none(),
        "read provenance is not a durable batch acknowledgement"
    );
}

#[test]
fn clean_restore_is_eligible_before_join_and_retires_the_old_owner_lease() {
    let (mut session, _, mut doc, node) = fixture();
    let snapshot = doc.export_snapshot().unwrap();
    session.accept_source_frame(&snapshot);
    session.bind_source_replica(&doc);
    let old = session.accepted_replica(&doc).unwrap().lease();
    doc.insert_text(node, 0, "held ").unwrap();
    session.configure_shared(None, false);
    session.observe_denied();
    session.hold(&doc);
    assert!(session.accepted_replica(&doc).is_none());
    let clean = WorkspaceDoc::from_snapshot(&snapshot).unwrap();
    session.accept_restored_snapshot(&clean, true);
    assert!(session.acked().is_none());
    assert!(
        session.needs_clean_restore(),
        "Viewer branch state is not a position permission"
    );
    assert!(!old.is_current_for(session.workspace, session.document));
    let current = session.accepted_replica(&clean).unwrap().lease();
    assert!(current.is_current_for(session.workspace, session.document));
    assert!(!current.is_current_for(session.workspace, StoreDocumentId::new()));
    drop(session);
    assert!(!current.live.load(Ordering::Acquire));
}

#[test]
fn reconnecting_retained_work_is_not_a_seed_ack_or_a_rebase_of_its_extras() {
    let (mut session, link, mut doc, node) = fixture();
    let accepted = doc.version();
    doc.insert_text(node, 0, "retained original ").unwrap();
    session.configure_shared(None, false);
    let mut attachment = SeededCandidate::for_test(link, None);
    attachment.accepted_source = Some(AcceptedFrontier {
        workspace: session.workspace,
        document: session.document,
        version: accepted,
    });
    session.seed_accepted(attachment);
    assert!(session.acked().is_none());
    assert!(session.accepted_replica(&doc).is_none());
    assert!(session.needs_clean_restore());
}

#[test]
fn wrong_document_identity_and_malformed_source_never_establish_position_provenance() {
    let (mut session, _, doc, _) = fixture();
    session.accept_source_frame(&[255, 0, 255]);
    assert!(session.accepted_replica(&doc).is_none());
    install_snapshot(&mut session, &doc);
    let mut foreign = WorkspaceDoc::from_snapshot(&doc.export_snapshot().unwrap()).unwrap();
    foreign.stamp_document_id(DocumentId::new()).unwrap();
    // Even identical or covered causal state would not bypass resource identity.
    session.accepted_source = Some(foreign.version());
    assert!(session.accepted_replica(&foreign).is_none());
}

#[test]
fn another_room_cannot_establish_source_coverage_even_if_content_import_succeeds() {
    let (mut session, link, mut doc, node) = fixture();
    let snapshot = doc.export_snapshot().unwrap();
    session.accept_source_frame(&snapshot);
    let mut peer = WorkspaceDoc::from_snapshot(&snapshot).unwrap();
    peer.insert_text(node, 0, "other resource envelope ")
        .unwrap();
    link.push(koru_api_client::Event::Updates {
        room: super::super::document_room(StoreDocumentId::new()),
        updates: vec![peer.export_all_updates().unwrap()],
    });
    session.drain(&mut doc).unwrap();
    assert!(session.accepted_replica(&doc).is_none());
}

#[test]
fn same_resource_and_version_in_a_separate_replica_never_receive_this_owners_lease() {
    let (mut session, _, doc, _) = fixture();
    install_snapshot(&mut session, &doc);
    let private_copy = WorkspaceDoc::from_snapshot(&doc.export_snapshot().unwrap()).unwrap();
    assert_eq!(doc.id(), private_copy.id());
    assert_eq!(doc.own_document_id(), private_copy.own_document_id());
    assert_eq!(doc.version(), private_copy.version());
    assert_ne!(doc.peer_id(), private_copy.peer_id());
    assert!(session.accepted_replica(&doc).is_some());
    assert!(session.accepted_replica(&private_copy).is_none());
    assert_eq!(
        session.source_replica,
        Some(doc.peer_id()),
        "query cannot rebind ownership"
    );
}

#[test]
fn resumed_original_requires_pending_and_actual_acceptance_but_terminal_hold_stays_private() {
    use koru_store_core::collaboration::{Actor, BindingEvidenceId, Expected, FactId, Generation};
    use koru_store_core::local_pending::{LocalPendingStatus, LocalPublicationBasisV1};
    let (mut session, _, mut doc, node) = fixture();
    install_snapshot(&mut session, &doc);
    let basis = LocalPublicationBasisV1 {
        workspace: session.workspace,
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
    session.pending.as_mut().unwrap().recovered = true;
    assert!(
        session.accepted_replica(&doc).is_none(),
        "unconfirmed recovered original is not a clean snapshot owner"
    );
    doc.insert_text(node, 0, "resumed original ").unwrap();
    session
        .pending
        .as_mut()
        .unwrap()
        .observe_status(LocalPendingStatus::Pending);
    assert!(
        session.accepted_replica(&doc).is_none(),
        "handshake is not content acceptance"
    );
    let batch = session.publish(&doc).unwrap().unwrap();
    session.record(koru_api_client::Ack {
        batch,
        durable: true,
        status: UpdateStatusCode::Ok,
    });
    assert!(
        session.accepted_replica(&doc).is_some(),
        "a legitimately accepted resumed original works"
    );
    session.observe_denied();
    session.hold(&doc);
    session.release();
    assert!(
        session.accepted_replica(&doc).is_none(),
        "terminal original does not revive through a boolean release"
    );
}

#[test]
fn fresh_page_seed_persists_both_identities_before_the_viewer_installs_its_snapshot() {
    let workspace = WorkspaceId::new();
    let document = DocumentId::new();
    // The production page seed path uses this pinned genesis before capture.
    let seed = WorkspaceDoc::page_genesis(workspace, document).unwrap();
    let snapshot = seed.export_snapshot().unwrap();
    let mut loaded = WorkspaceDoc::from_snapshot(&snapshot).unwrap();
    assert_eq!(loaded.id(), Some(workspace));
    assert_eq!(loaded.own_document_id(), Some(document));
    let (mut session, _) = StoreSession::for_system_test(
        StoreWorkspaceId::from_uuid(workspace.as_uuid()),
        StoreDocumentId::from_uuid(document.as_uuid()),
    );
    session.accept_source_frame(&snapshot);
    session.set_read_only();
    session.replay_buffered(&mut loaded);
    session.configure_shared(None, true);
    assert!(session.acked().is_none());
    assert!(session.accepted_replica(&loaded).is_some());
}

#[test]
fn unstamped_legacy_snapshot_does_not_bless_local_identity_overlay_ops() {
    let (mut session, _, _, _) = fixture();
    let workspace = WorkspaceId::from_uuid(session.workspace.as_uuid());
    let document = DocumentId::from_uuid(session.document.as_uuid());
    let mut legacy = WorkspaceDoc::create(workspace, "legacy").unwrap();
    legacy
        .insert(Parent::Root, Node::paragraph("old accepted text").unwrap())
        .unwrap();
    session.accept_source_frame(&legacy.export_snapshot().unwrap());
    session.set_read_only();
    session.replay_buffered(&mut legacy);
    assert!(session.accepted_replica(&legacy).is_none());
    legacy.stamp_document_id(document).unwrap();
    assert!(
        session.accepted_replica(&legacy).is_none(),
        "synthetic local identity ops were not accepted"
    );
    assert!(session.acked().is_none());
}

// ---------------------------------------------------------------- Hold fix
//
// The position token beside the physical `live`: a writer's first hold
// retires the positions its replica vouched for, a Viewer's held branch does
// not, and only a trusted clean restore issues a new one.

fn writer_basis(session: &StoreSession) -> koru_store_core::local_pending::LocalPublicationBasisV1 {
    use koru_store_core::collaboration::{Actor, BindingEvidenceId, Expected, FactId, Generation};
    koru_store_core::local_pending::LocalPublicationBasisV1 {
        workspace: session.workspace,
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
    }
}

fn held_by_probe() -> koru_store_core::local_pending::LocalPendingStatus {
    koru_store_core::local_pending::LocalPendingStatus::Held(
        koru_store_core::local_pending::LocalPendingHoldReason::ObservedDenied,
    )
}

fn current(session: &StoreSession, lease: &ReplicaLease) -> bool {
    lease.is_current_for(session.workspace, session.document)
}

#[test]
fn a_clean_viewer_keeps_its_positions_through_refresh_and_a_held_probe() {
    let (mut session, _, doc, _) = fixture();
    install_snapshot(&mut session, &doc);
    session.configure_shared(None, true);
    session.hold(&doc);
    let lease = session.accepted_replica(&doc).unwrap().lease();
    // A normal Viewer refresh: the standing pass configures and denies.
    session.configure_shared(None, false);
    session.observe_denied();
    // Its initial no-basis branch then hears Held from a probe.
    session
        .pending
        .as_mut()
        .unwrap()
        .observe_status(held_by_probe());
    assert!(session.needs_clean_restore(), "the branch is held");
    assert!(
        current(&session, &lease),
        "a held Viewer branch is no position verdict"
    );
    assert!(session.accepted_replica(&doc).is_some());
}

#[test]
fn a_writers_first_hold_retires_its_positions_but_not_the_physical_editor() {
    let (mut session, _, doc, _) = fixture();
    install_snapshot(&mut session, &doc);
    let basis = writer_basis(&session);
    session.configure_shared(Some(&basis), true);
    let lease = session.accepted_replica(&doc).unwrap().lease();
    let template = session.recovery_template();
    assert!(current(&session, &lease));

    session.observe_denied();
    assert!(
        !current(&session, &lease),
        "the writer's hold retires the lease"
    );
    assert!(session.accepted_replica(&doc).is_none());
    assert!(
        session.live.load(Ordering::Acquire),
        "the editor still exists"
    );
    assert!(
        template.live.load(Ordering::Acquire),
        "recovery still sees the original editor owning its delivery"
    );
}

#[test]
fn a_held_probe_answer_alone_retires_a_writers_positions() {
    let (mut session, _, doc, _) = fixture();
    install_snapshot(&mut session, &doc);
    let basis = writer_basis(&session);
    session.configure_shared(Some(&basis), true);
    let lease = session.accepted_replica(&doc).unwrap().lease();
    session
        .pending
        .as_mut()
        .unwrap()
        .observe_status(held_by_probe());
    assert!(!current(&session, &lease));
}

#[test]
fn ack_frontier_and_release_never_turn_a_retired_position_back_on() {
    let (mut session, _, mut doc, node) = fixture();
    install_snapshot(&mut session, &doc);
    let basis = writer_basis(&session);
    session.configure_shared(Some(&basis), true);
    let lease = session.accepted_replica(&doc).unwrap().lease();
    doc.insert_text(node, 0, "sent before the denial ").unwrap();
    // The Store acknowledged the branch, so its queued bytes may be sent.
    session
        .pending
        .as_mut()
        .unwrap()
        .observe_status(koru_store_core::local_pending::LocalPendingStatus::Pending);
    let batch = session.publish(&doc).unwrap().unwrap();
    session.observe_denied();

    // Everything that used to make a replica accepted arrives afterwards.
    session.record(koru_api_client::Ack {
        batch,
        durable: true,
        status: UpdateStatusCode::Ok,
    });
    assert!(session.acked().unwrap().includes_vv(&doc.version()));
    session.accept_source_frame(&doc.export_snapshot().unwrap());
    session.release();
    assert!(!current(&session, &lease));
    assert!(
        session.accepted_replica(&doc).is_none(),
        "ACK, frontier and release are not a clean restore"
    );
}

#[test]
fn a_clean_restore_issues_a_new_lease_and_the_old_one_stays_retired() {
    let (mut session, _, mut doc, node) = fixture();
    let snapshot = doc.export_snapshot().unwrap();
    session.accept_source_frame(&snapshot);
    session.bind_source_replica(&doc);
    let basis = writer_basis(&session);
    session.configure_shared(Some(&basis), true);
    let old = session.accepted_replica(&doc).unwrap().lease();
    doc.insert_text(node, 0, "denied ").unwrap();
    session.observe_denied();
    session.hold(&doc);
    assert!(!current(&session, &old));

    let clean = WorkspaceDoc::from_snapshot(&snapshot).unwrap();
    session.accept_restored_snapshot(&clean, true);
    let new = session.accepted_replica(&clean).unwrap().lease();
    assert!(!current(&session, &old), "the old lease is never revived");
    assert!(current(&session, &new));
    // The new clean branch is a writer's again: its own hold retires it.
    session.observe_denied();
    assert!(!current(&session, &new));
}

#[test]
fn a_retained_branch_cannot_retire_the_restored_replicas_positions() {
    let (mut session, _, doc, _) = fixture();
    let snapshot = doc.export_snapshot().unwrap();
    session.accept_source_frame(&snapshot);
    session.bind_source_replica(&doc);
    let basis = writer_basis(&session);
    // An original writer branch that is not held yet when it is retained.
    session.configure_shared(Some(&basis), true);
    let clean = WorkspaceDoc::from_snapshot(&snapshot).unwrap();
    session.accept_restored_snapshot(&clean, true);
    let new = session.accepted_replica(&clean).unwrap().lease();

    let retained = session.retained.last_mut().expect("the original branch");
    assert!(!retained.is_held());
    retained.observe_status(held_by_probe());
    assert!(retained.is_held());
    assert!(
        current(&session, &new),
        "the retained branch observes only its own, retired token"
    );
}

#[test]
fn a_recovery_template_has_its_own_position_token() {
    let (mut session, _, doc, _) = fixture();
    install_snapshot(&mut session, &doc);
    let basis = writer_basis(&session);
    session.configure_shared(Some(&basis), true);
    let lease = session.accepted_replica(&doc).unwrap().lease();
    let mut template = session.recovery_template();
    assert!(Arc::ptr_eq(&template.live, &session.live));
    template.observe_denied();
    assert!(!template.position.load(Ordering::Acquire));
    assert!(
        current(&session, &lease),
        "a template's branch never reaches the editor's positions"
    );
}

#[test]
fn unprovenanced_creation_and_a_recovered_held_branch_start_retired() {
    let (mut session, _, doc, _) = fixture();
    install_snapshot(&mut session, &doc);
    // Work found when an unknown workspace proves shared is unprovenanced,
    // even with nothing of its own on top of the snapshot.
    session.configure_shared(None, false);
    assert!(session.accepted_replica(&doc).is_none());
    assert!(!session.position.load(Ordering::Acquire));

    let (clean, _, _, _) = fixture();
    let preserved = |observed_held| crate::store::revisions::shared::Preserved {
        name: crate::store::revisions::RevisionName { replica: 1, rev: 1 },
        directory: std::path::PathBuf::from("virtual"),
        record: crate::store::revisions::shared::Record {
            format: crate::store::revisions::shared::FORMAT,
            workspace: clean.workspace,
            registration: koru_store_core::local_pending::LocalPendingRegistration {
                branch_id: koru_store_core::local_pending::LocalPendingBranchId::new(),
                document: clean.document,
                kind: koru_store_core::local_pending::LocalPendingResourceKind::Content,
                basis: None,
                observed_held,
            },
            version: loro::VersionVector::new().encode(),
            blobs: Vec::new(),
            page: None,
        },
    };
    let held = clean.candidate_from_revision(preserved(true)).unwrap();
    assert!(!held.position.load(Ordering::Acquire));
    assert!(
        clean.position.load(Ordering::Acquire),
        "the candidate's token is its own"
    );
}

#[test]
fn the_acceptance_stamp_moves_with_every_input_but_not_with_a_query() {
    let (mut session, _, mut doc, node) = fixture();
    fn moved(stamp: &mut u64, session: &StoreSession, what: &str) {
        let now = session.presence_stamp();
        assert_ne!(now, *stamp, "{what} left the stamp unchanged");
        *stamp = now;
    }
    let mut stamp = session.presence_stamp();
    install_snapshot(&mut session, &doc);
    moved(
        &mut stamp,
        &session,
        "a snapshot frontier and a bound replica",
    );
    let basis = writer_basis(&session);
    session.configure_shared(Some(&basis), true);
    moved(&mut stamp, &session, "configuring the branch");
    let before = session.presence_stamp();
    let _ = session.accepted_replica(&doc);
    let _ = session.clean_restore_due(true, true);
    assert_eq!(session.presence_stamp(), before, "asking changes nothing");

    doc.insert_text(node, 0, "typed ").unwrap();
    session
        .pending
        .as_mut()
        .unwrap()
        .observe_status(koru_store_core::local_pending::LocalPendingStatus::Pending);
    let batch = session.publish(&doc).unwrap().unwrap();
    let stamp_before_ack = session.presence_stamp();
    session.record(koru_api_client::Ack {
        batch,
        durable: true,
        status: UpdateStatusCode::Ok,
    });
    assert_ne!(
        session.presence_stamp(),
        stamp_before_ack,
        "an ACK that accepts the replica must invalidate a refusal"
    );
    stamp = session.presence_stamp();
    session.observe_denied();
    moved(&mut stamp, &session, "a denial");
    let clean = WorkspaceDoc::from_snapshot(&doc.export_snapshot().unwrap()).unwrap();
    session.accept_restored_snapshot(&clean, true);
    moved(&mut stamp, &session, "a clean restore");
}

/// A writer demoted to Viewer while the document is open, with nothing
/// unconfirmed, is restored from the Store; the restore is what lets it show
/// a caret again. A clean Viewer is never restored for its own held branch,
/// and a member who may not read is never restored this way.
#[test]
fn a_writer_demoted_to_viewer_is_restored_and_gets_its_positions_back() {
    let (mut session, link, doc, _) = fixture();
    let snapshot = doc.export_snapshot().unwrap();
    session.bind_source_replica(&doc);
    // Joined from the Store's copy: accepted, and confirmed up to it.
    let mut joined = SeededCandidate::for_test(link, Some(doc.version()));
    joined.accepted_source = Some(AcceptedFrontier {
        workspace: session.workspace,
        document: session.document,
        version: doc.version(),
    });
    session.seed_accepted(joined);
    let basis = writer_basis(&session);
    session.configure_shared(Some(&basis), true);
    let writer = session.accepted_replica(&doc).unwrap().lease();
    assert!(!session.clean_restore_due(true, true), "nothing held yet");

    // The standing pass after the role change: a Viewer's statement carries
    // no basis, and ReadOnly is a stated denial.
    session.configure_shared(None, false);
    session.observe_denied();
    session.hold(&doc);
    assert!(!session.is_stranded(), "the replica is clean");
    assert!(!current(&session, &writer));
    assert!(
        session.clean_restore_due(false, true),
        "a clean demoted replica asks for the restore that rotates its token"
    );
    assert!(!session.clean_restore_due(false, false), "not without read");

    let clean = WorkspaceDoc::from_snapshot(&snapshot).unwrap();
    // The swap restores with the member's current write permission: none.
    session.accept_restored_snapshot(&clean, false);
    session.hold(&clean);
    let viewer = session
        .accepted_replica(&clean)
        .expect("the restored replica vouches for positions")
        .lease();
    assert!(current(&session, &viewer));
    // The next standing passes leave it alone: no restore loop.
    session.configure_shared(None, false);
    session.observe_denied();
    assert!(session.needs_clean_restore(), "a Viewer's branch is held");
    assert!(!session.clean_restore_due(false, true));
    assert!(current(&session, &viewer));
}

// ------------------------------------------- restores, stamps and standing passes

/// A read-only statement can still carry a writer's basis (role Unknown with
/// write permission is read-only here, and the Store strips the basis only
/// when write permission is absent). The restore it asks for installs a
/// branch with no basis, so no later standing pass can retire its positions
/// and ask again: one restore per cause, however many passes follow.
#[test]
fn a_read_only_statement_with_a_basis_is_restored_once_not_in_a_loop() {
    let (mut session, link, doc, _) = fixture();
    session.bind_source_replica(&doc);
    let mut joined = SeededCandidate::for_test(link, Some(doc.version()));
    joined.accepted_source = Some(AcceptedFrontier {
        workspace: session.workspace,
        document: session.document,
        version: doc.version(),
    });
    session.seed_accepted(joined);
    let basis = writer_basis(&session);
    session.configure_shared(Some(&basis), true);

    // ReadOnly, still carrying the basis: the reconcile pass.
    let pass = |session: &mut StoreSession, doc: &WorkspaceDoc| {
        session.configure_shared(Some(&basis), false);
        session.observe_denied();
        session.hold(doc);
        session.clean_restore_due(false, true)
    };
    assert!(pass(&mut session, &doc), "the first restore is due");
    let clean = WorkspaceDoc::from_snapshot(&doc.export_snapshot().unwrap()).unwrap();
    // The swap restores with the member's current write permission: none.
    session.accept_restored_snapshot(&clean, false);
    let lease = session
        .accepted_replica(&clean)
        .expect("positions again")
        .lease();
    for round in 0..5 {
        assert!(
            !pass(&mut session, &clean),
            "standing pass {round} after the restore asked for another"
        );
    }
    assert!(current(&session, &lease), "and the caret stays");
}

/// The refusal memo trusts "equal stamp, equal answer", so no two sessions
/// (a page whose session is replaced under the same replica) may ever show
/// the same stamp.
#[test]
fn two_sessions_never_show_the_same_acceptance_stamp() {
    let (mut first, _, doc, _) = fixture();
    let (mut second, _, other, _) = fixture();
    install_snapshot(&mut first, &doc);
    install_snapshot(&mut second, &other);
    assert_ne!(
        first.presence_stamp(),
        second.presence_stamp(),
        "two different sessions present the same acceptance stamp"
    );
}

/// The standing pass configures every shared document twice per store tick.
/// An unchanged statement, and a repeated denial, leave the stamp alone, so
/// refused captures stay remembered between ticks.
#[test]
fn an_unchanged_standing_pass_leaves_the_stamp_alone() {
    let (mut session, _, doc, _) = fixture();
    install_snapshot(&mut session, &doc);
    let basis = writer_basis(&session);
    session.configure_shared(Some(&basis), true);
    let before = session.presence_stamp();
    session.configure_shared(Some(&basis), false);
    assert_eq!(
        session.presence_stamp(),
        before,
        "an idle standing pass invalidates every refused capture"
    );
    // A denial is a change once; restated, it is not.
    session.observe_denied();
    let denied = session.presence_stamp();
    assert_ne!(denied, before);
    session.configure_shared(Some(&basis), false);
    session.observe_denied();
    assert_eq!(session.presence_stamp(), denied);
}

/// A demoted writer with typing the Store never confirmed: the restore is
/// requested (stranded), but nothing may be swapped until the branch's
/// exact frontier is preserved and the Store has said Held. `poll_restores`
/// asks `ready_to_restore` again at the swap.
#[test]
fn unconfirmed_typing_is_never_swapped_away_unpreserved() {
    let (mut session, _, mut doc, node) = fixture();
    install_snapshot(&mut session, &doc);
    let basis = writer_basis(&session);
    session.configure_shared(Some(&basis), true);
    doc.insert_text(node, 0, "typed, never confirmed ").unwrap();
    session.configure_shared(None, false);
    session.observe_denied();
    session.hold(&doc);
    assert!(session.is_stranded());
    assert!(session.clean_restore_due(false, true));
    assert!(
        !session.ready_to_restore(&doc),
        "a swap would discard typing that was never preserved"
    );
}

// ------------------------------------------------- what is held back (owed)

/// A copy of the Store's own snapshot with nothing typed holds nothing back
/// while its room is deferred (every workspace whose standing is not yet
/// known, private ones included), however long that lasts: held-back work is
/// measured against what the Store already holds, not against what this
/// session happened to send.
#[test]
fn a_deferred_room_holding_only_the_stores_copy_holds_nothing_back() {
    let (mut session, _, doc, _) = fixture();
    install_snapshot(&mut session, &doc);
    session.set_deferred(true);
    for _ in 0..3 {
        assert_eq!(session.publish(&doc).unwrap(), None);
        assert!(
            !session.holds_back(),
            "an untouched copy of the Store's snapshot reads as owed"
        );
    }
}

/// The same for a shared document waiting for its branch to be registered:
/// nothing typed, nothing held back, however long the registration takes.
#[test]
fn an_unregistered_branch_holding_only_the_stores_copy_holds_nothing_back() {
    let (mut session, _, doc, _) = fixture();
    install_snapshot(&mut session, &doc);
    let basis = writer_basis(&session);
    session.configure_shared(Some(&basis), true);
    assert_eq!(session.publish(&doc).unwrap(), None);
    assert!(
        !session.holds_back(),
        "an untouched copy waiting for its branch reads as owed"
    );
}

/// **A real first edit held back counts until it is sent, and then until it
/// is acknowledged.** Deferred, it is held back; once the room may send, it
/// leaves as a batch and is counted as unacknowledged instead; the Store's
/// durable answer leaves nothing owed.
#[test]
fn a_held_back_first_edit_counts_until_it_is_sent_and_acknowledged() {
    let (mut session, link, mut doc, node) = fixture();
    install_snapshot(&mut session, &doc);
    session.set_deferred(true);
    doc.insert_text(node, 0, "typed ").unwrap();
    assert_eq!(session.publish(&doc).unwrap(), None);
    assert!(session.holds_back(), "a typed edit held back reads as safe");
    assert_eq!(session.unacknowledged(), 0);
    session.set_deferred(false);
    let batch = session.publish(&doc).unwrap().expect("the edit is sent");
    assert!(!session.holds_back());
    assert_eq!(session.unacknowledged(), 1);
    link.acks(batch, UpdateStatusCode::Ok);
    session.drain(&mut doc).unwrap();
    assert_eq!(session.unacknowledged(), 0);
    assert!(!session.holds_back());
}

/// **What closing asks: an untouched copy of the Store's snapshot owes
/// nothing.** The first publish sends nothing for it (it is the Store's own
/// copy), so no acknowledgement ever comes; `owes` — what the close prompt
/// counts, the manifest of every open workspace first — must measure what the
/// Store holds, not what it acknowledged. Typed work is owed until the Store
/// acknowledges it. Held as a reader, an untouched copy strands nothing; a
/// typed one does.
#[test]
fn an_untouched_copy_of_the_stores_snapshot_owes_nothing_when_closing() {
    let (mut session, link, mut doc, node) = fixture();
    install_snapshot(&mut session, &doc);
    for _ in 0..3 {
        assert_eq!(session.publish(&doc).unwrap(), None);
        assert!(
            !session.owes(&doc),
            "an untouched copy of the Store's snapshot is owed for ever"
        );
    }
    doc.insert_text(node, 0, "typed ").unwrap();
    assert!(session.owes(&doc), "a typed edit read as confirmed");
    let batch = session.publish(&doc).unwrap().expect("the edit is sent");
    assert!(session.owes(&doc), "a sent edit read as confirmed");
    link.acks(batch, UpdateStatusCode::Ok);
    session.drain(&mut doc).unwrap();
    assert!(!session.owes(&doc));

    let (mut untouched, _, doc, _) = fixture();
    install_snapshot(&mut untouched, &doc);
    untouched.hold(&doc);
    assert!(!untouched.is_stranded() && !untouched.owes(&doc));
    let (mut typed, _, mut doc, node) = fixture();
    install_snapshot(&mut typed, &doc);
    doc.insert_text(node, 0, "typed ").unwrap();
    typed.hold(&doc);
    assert!(typed.is_stranded() && typed.owes(&doc));
}

/// **A held session holds nothing back**, typed work included: its work is
/// preserved, never sent, so it is not owed.
#[test]
fn a_held_session_holds_nothing_back() {
    let (mut session, _, mut doc, node) = fixture();
    install_snapshot(&mut session, &doc);
    session.set_deferred(true);
    doc.insert_text(node, 0, "typed ").unwrap();
    let _ = session.publish(&doc);
    assert!(session.holds_back());
    session.hold(&doc);
    assert!(!session.holds_back());
}

#[test]
fn renewed_access_and_accepted_content_issue_a_fresh_presence_lease() {
    let (mut session, _, doc, _) = fixture();
    install_snapshot(&mut session, &doc);
    let basis = writer_basis(&session);
    session.configure_shared(Some(&basis), true);
    let old = session.accepted_replica(&doc).unwrap().lease();
    session.observe_denied();
    assert!(!current(&session, &old));
    session.configure_shared(Some(&basis), false);
    session
        .pending
        .as_mut()
        .unwrap()
        .observe_status(koru_store_core::local_pending::LocalPendingStatus::Pending);
    assert!(session.accepted_replica(&doc).is_none());
    session.accept_source_frame(&doc.export_snapshot().unwrap());
    let fresh = session.accepted_replica(&doc).unwrap().lease();
    assert!(current(&session, &fresh));
    assert!(!current(&session, &old));
    session.observe_denied();
    assert!(!current(&session, &fresh));
}
