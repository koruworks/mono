// SPDX-License-Identifier: MPL-2.0

//! [`adopt`] on its own: the identity is accepted only from a statement, and
//! only when the manifest carries exactly what was stated. The end-to-end
//! cases against a real Store are in `koru-store-server`'s
//! `shared_workspace_client_tests`.

use super::*;
use koru_store_core::collaboration::FactId;
use koru_store_core::ids::{DocumentId, WorkspaceId};
use koru_store_core::model::Timestamp;

/// A manifest with one page, stamped the way activation stamps a shared one
/// — written straight into the Loro document, as a forger would.
fn stamped(governance: DocumentId, genesis: FactId) -> (Manifest, DocumentId) {
    let mut plain = Manifest::create(WorkspaceId::new(), "W", Timestamp::from_millis(1)).unwrap();
    let page = DocumentId::new();
    plain.add_document(page, "Page", "page", None).unwrap();
    let doc = loro::LoroDoc::new();
    doc.import(&plain.export_snapshot().unwrap()).unwrap();
    let meta = doc.get_map("meta");
    meta.insert(
        "schema_version",
        koru_store_core::collaboration::SHARED_MANIFEST_FORMAT,
    )
    .unwrap();
    meta.insert("shared_governance", governance.to_storage())
        .unwrap();
    meta.insert("shared_genesis", genesis.key()).unwrap();
    doc.commit();
    let manifest =
        Manifest::from_snapshot(&doc.export(loro::ExportMode::Snapshot).unwrap()).unwrap();
    (manifest, page)
}

fn standing(governance: DocumentId, genesis: FactId, may_write: bool) -> SharedStanding {
    SharedStanding {
        unavailable_resources: Vec::new(),
        governance,
        genesis: genesis.key(),
        role: if may_write {
            MemberRole::Editor
        } else {
            MemberRole::Viewer
        },
        may_write,
        own_copy_basis: None,
        publication_basis: None,
        ended: None,
    }
}

/// The statement a writer gets from today's Store: write permission comes
/// with the publication basis its new branches are written under. Without
/// one, a branch is unprovenanced and held, and a writable restore would
/// install a held replica.
fn with_basis(mut stated: SharedStanding, workspace: WorkspaceId) -> SharedStanding {
    use koru_store_core::collaboration::{Actor, BindingEvidenceId, Expected, Generation};
    stated.publication_basis = Some(koru_store_core::local_pending::LocalPublicationBasisV1 {
        workspace,
        genesis: FactId([7; 32]),
        actor: Actor {
            profile: koru_store_core::ProfileId::new(),
            device: [2; 16],
            binding: BindingEvidenceId([3; 32]),
        },
        membership: Expected {
            generation: Generation::Initial,
            predecessor: None,
        },
    });
    stated
}

/// What a restore waits for since refused branches are preserved first
/// (02dfdd07): the original branch's exact frontier at `doc` preserved, and
/// the Store's Held answer for that branch. A real window gets the first from
/// its revision worker and the second from the branch handshake; these tests
/// run neither, so they supply both here.
fn preserved_and_held<T: store::Synced + ?Sized>(session: &mut store::StoreSession, doc: &T) {
    use koru_store_core::local_pending::{
        LocalPendingBranchState, LocalPendingHoldReason, LocalPendingStatus,
    };
    let branch = session
        .pending_registration()
        .expect("the denial configured the original branch")
        .branch_id;
    session.observe_branch_states(&[LocalPendingBranchState {
        branch_id: branch,
        status: LocalPendingStatus::Held(LocalPendingHoldReason::ObservedDenied),
    }]);
    session.assume_branch_preserved(doc);
}

#[test]
fn a_stamp_with_no_statement_behind_it_stays_too_new() {
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let (mut manifest, page) = stamped(governance, genesis);
    assert_eq!(adopt(&mut manifest, None), None);
    assert!(!manifest.is_writable());
    assert_eq!(
        manifest.rename_document(page, "No").unwrap_err().code(),
        Code::SchemaTooNew
    );
}

#[test]
fn the_stated_identity_makes_a_writer_writable_and_a_viewer_read_only() {
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let (mut manifest, page) = stamped(governance, genesis);
    let shared = adopt(&mut manifest, Some(&standing(governance, genesis, true))).unwrap();
    assert_eq!(shared.state, SharedState::Writable);
    assert_eq!(shared.role, MemberRole::Editor);
    manifest.rename_document(page, "Yes").unwrap();

    let (mut manifest, _) = stamped(governance, genesis);
    let shared = adopt(&mut manifest, Some(&standing(governance, genesis, false))).unwrap();
    assert_eq!(shared.state, SharedState::ReadOnly);
    assert_eq!(shared.role, MemberRole::Viewer);
}

#[test]
fn a_statement_the_manifest_does_not_carry_leaves_it_unwritable() {
    let (governance, genesis) = (DocumentId::new(), FactId([0xab; 32]));
    for stated in [
        standing(DocumentId::new(), genesis, true),
        standing(governance, FactId([8; 32]), true),
        SharedStanding {
            genesis: "not a fact id".into(),
            ..standing(governance, genesis, true)
        },
        SharedStanding {
            genesis: genesis.key().to_uppercase(),
            ..standing(governance, genesis, true)
        },
    ] {
        let (mut manifest, page) = stamped(governance, genesis);
        let shared = adopt(&mut manifest, Some(&stated)).unwrap();
        assert_eq!(shared.state, SharedState::IdentityMismatch, "{stated:?}");
        assert!(!manifest.is_writable());
        assert_eq!(
            manifest.rename_document(page, "No").unwrap_err().code(),
            Code::SchemaTooNew
        );
    }
}

/// The identity cannot change under an open client today; if an imported
/// update ever changed the stamp, the accepted replica stops writing.
#[test]
fn a_stamp_that_changes_after_acceptance_stops_writes() {
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let (mut manifest, page) = stamped(governance, genesis);
    adopt(&mut manifest, Some(&standing(governance, genesis, true))).unwrap();
    assert!(manifest.is_writable());
    let other = loro::LoroDoc::new();
    other.import(&manifest.export_snapshot().unwrap()).unwrap();
    let before = other.oplog_vv();
    other
        .get_map("meta")
        .insert("shared_genesis", FactId([9; 32]).key())
        .unwrap();
    other.commit();
    manifest
        .import_frames(&[other.export(loro::ExportMode::updates(&before)).unwrap()])
        .unwrap();
    assert!(!manifest.is_writable());
    assert_eq!(
        manifest.rename_document(page, "No").unwrap_err().code(),
        Code::SchemaTooNew
    );
}

/// A role this build does not know reads as read-only, never writable, even
/// when the statement says it may write.
#[test]
fn an_unknown_role_reads_as_read_only() {
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let (mut manifest, page) = stamped(governance, genesis);
    let stated = SharedStanding {
        role: MemberRole::Unknown,
        ..standing(governance, genesis, true)
    };
    let shared = adopt(&mut manifest, Some(&stated)).unwrap();
    assert_eq!(shared.state, SharedState::ReadOnly);
    // The identity was accepted; only the standing withholds writes.
    manifest
        .rename_document(page, "Allowed by the manifest")
        .unwrap();
}

/// **A former member's copy opens read-only.** A statement that the
/// membership ended is accepted as the identity (so the stamped manifest
/// opens) and reads as `Refused`, the state that shows the copy is no longer
/// shared and keeps every document read-only. It reads so even if the
/// statement claimed write permission; an ending that a later Store names
/// reads the same way.
#[test]
fn a_statement_that_the_membership_ended_opens_the_copy_refused() {
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    for (ended, may_write) in [
        (koru_api_client::MembershipEnded::Left, false),
        (koru_api_client::MembershipEnded::Removed, false),
        (koru_api_client::MembershipEnded::Removed, true),
        (koru_api_client::MembershipEnded::Unknown, false),
    ] {
        let (mut manifest, _page) = stamped(governance, genesis);
        let stated = SharedStanding {
            ended: Some(ended),
            ..standing(governance, genesis, may_write)
        };
        let shared = adopt(&mut manifest, Some(&stated)).unwrap();
        assert!(
            matches!(shared.state, SharedState::Refused { .. }),
            "{ended:?}: {:?}",
            shared.state
        );
        assert!(!shared.state.is_writable());
    }
}

#[test]
fn a_handshake_hold_before_any_socket_send_refreshes_standing_once() {
    use koru_store_core::collaboration::{Actor, BindingEvidenceId, Expected, Generation};
    use koru_store_core::local_pending::{
        LocalPendingBranchState, LocalPendingHoldReason, LocalPendingStatus,
        LocalPublicationBasisV1,
    };
    for unprovenanced in [false, true] {
        let workspace = WorkspaceId::new();
        let document = DocumentId::new();
        let id = koru_core::DocumentId::from_uuid(document.as_uuid());
        let home = koru_core::WorkspaceId::from_uuid(workspace.as_uuid());
        let (mut session, socket) = store::StoreSession::for_system_test(workspace, document);
        let client = session.client().clone();
        let basis = LocalPublicationBasisV1 {
            workspace,
            genesis: FactId([7; 32]),
            actor: Actor {
                profile: koru_store_core::ProfileId::new(),
                device: [2; 16],
                binding: BindingEvidenceId([3; 32]),
            },
            membership: Expected {
                generation: Generation::Initial,
                predecessor: None,
            },
        };
        session.configure_shared((!unprovenanced).then_some(&basis), !unprovenanced);
        let original = session.pending_registration().unwrap();
        let refusal = koru_api_client::Failure {
            code: Code::Forbidden.as_str().into(),
            message: "membership removed".into(),
            waiting_on: Vec::new(),
            hold: None,
            standing: Some("no_longer_a_member".into()),
        };
        let reply = LocalPendingProbeReply {
            sharing: None,
            branches: vec![LocalPendingBranchState {
                branch_id: original.branch_id,
                status: LocalPendingStatus::Held(if unprovenanced {
                    LocalPendingHoldReason::Unprovenanced
                } else {
                    LocalPendingHoldReason::ObservedDenied
                }),
            }],
            refusal: Some(refusal),
        };
        session.inject_pending_handshake_reply(reply.clone());
        let mut window = Workspace::new(WorkspaceDoc::create(home, "local work").unwrap());
        window.current = Some(home);
        window.active = Some(id);
        window.doc_sessions.insert(id, session);
        let stated = SharedStanding {
            governance: DocumentId::new(),
            genesis: basis.genesis.key(),
            role: MemberRole::Editor,
            may_write: true,
            unavailable_resources: Vec::new(),
            own_copy_basis: None,
            publication_basis: Some(basis),
            ended: None,
        };
        window.record_standing(
            workspace,
            Some(Shared {
                role: stated.role,
                state: SharedState::Writable,
            }),
            Some(&stated),
            &client,
        );
        // Inject the workspace probe's result seam: no HTTP or disk is used.
        let (send, answer) = mpsc::channel();
        window.standings.get_mut(&workspace).unwrap().probe = Some(answer);
        window.reconcile_publications();
        window.notice_stopped_rooms();
        assert!(socket.sent().is_empty());
        assert!(window.doc_sessions[&id].stopped().is_none());
        assert!(
            window.standings[&workspace].notice.is_some(),
            "the handshake result never reached the workspace observer"
        );
        window.standings.get_mut(&workspace).unwrap().notice = None;
        window.reconcile_publications();
        window.notice_stopped_rooms();
        assert!(
            window.standings[&workspace].notice.is_none(),
            "capture bookkeeping repeated the standing hint"
        );
        // The probe installed above counts as asked after this notice.
        window.standings.get_mut(&workspace).unwrap().notice = Some(0);
        send.send(Ok(reply)).unwrap();
        window.tick_standing(workspace);
        assert!(matches!(
            window.standings[&workspace].shared().unwrap().state,
            SharedState::Refused { .. }
        ));
        assert!(window.ws.is_read_only());
        let retained = window.doc_sessions[&id].pending_registration().unwrap();
        assert_eq!(retained.branch_id, original.branch_id);
        assert_eq!(retained.basis, original.basis);
        assert!(socket.sent().is_empty());
    }
}

/// A stopped document is evidence about its room, not about membership.
/// Keep the standing reply pending to prove another document can still edit
/// and publish before the Store confirms the member's unchanged standing.
#[test]
fn a_stopped_room_only_probes_and_does_not_freeze_other_documents() {
    let workspace = WorkspaceId::new();
    let stopped = DocumentId::new();
    let healthy = DocumentId::new();
    let (mut stopped_session, stopped_link) =
        store::StoreSession::for_system_test(workspace, stopped);
    let (mut healthy_session, healthy_link) =
        store::StoreSession::for_system_test(workspace, healthy);
    let stopped_id = koru_core::DocumentId::from_uuid(stopped.as_uuid());
    let healthy_id = koru_core::DocumentId::from_uuid(healthy.as_uuid());
    let doc = WorkspaceDoc::create(koru_core::WorkspaceId::new(), "page").unwrap();
    healthy_session.publish(&doc).unwrap();
    let mut other = WorkspaceDoc::create(koru_core::WorkspaceId::new(), "other").unwrap();
    stopped_link.push(koru_api_client::Event::RoomProblem {
        room: stopped_session.room().to_owned(),
        code: loro_protocol::RoomErrorCode::Evicted,
        message: "only this document stopped".into(),
    });
    assert!(stopped_session.drain(&mut other).is_err());
    let client = stopped_session.client().clone();
    let room = stopped_session.room().to_owned();
    let mut window = Workspace::new(doc);
    window.active = Some(healthy_id);
    window.others.insert(stopped_id, other);
    window.doc_sessions.insert(healthy_id, healthy_session);
    window.doc_sessions.insert(stopped_id, stopped_session);
    let stated = standing(DocumentId::new(), FactId([7; 32]), true);
    window.record_standing(
        workspace,
        Some(Shared {
            role: stated.role,
            state: SharedState::Writable,
        }),
        Some(&stated),
        &client,
    );
    // An injected unanswered probe prevents any HTTP; tick must neither wait
    // for it nor infer a workspace-wide hold from the stopped room.
    let (reply, answer) = mpsc::channel();
    window.standings.get_mut(&workspace).unwrap().probe = Some(answer);
    window.notice_stopped_rooms();
    window.tick_standing(workspace);
    assert!(window.standings[&workspace].asked.contains(&room));
    assert_eq!(
        window.standings[&workspace].shared().unwrap().state,
        SharedState::Writable
    );
    assert!(window.may_edit(healthy_id));
    assert!(!window.doc_sessions[&healthy_id].is_held());
    window
        .ws
        .insert(
            koru_core::schema::Parent::Root,
            koru_core::node::Node::paragraph("still writes").unwrap(),
        )
        .unwrap();
    window
        .doc_sessions
        .get_mut(&healthy_id)
        .unwrap()
        .publish(&window.ws)
        .unwrap();
    let sent = healthy_link.sent();
    let mut received = WorkspaceDoc::create(koru_core::WorkspaceId::new(), "received").unwrap();
    received.import_frames(&sent).unwrap();
    assert!(
        received.walk().unwrap().into_iter().any(|(id, _)| received
            .read(id)
            .unwrap()
            .content
            .as_text()
            == Some("still writes"))
    );
    reply
        .send(Ok(LocalPendingProbeReply {
            sharing: Some(stated),
            branches: Vec::new(),
            refusal: None,
        }))
        .unwrap();
    window.tick_standing(workspace);
    assert!(window.doc_sessions[&stopped_id].stopped().is_none());
    assert_eq!(
        stopped_link.joins().len(),
        0,
        "resume requests rejoin on publish"
    );
    assert_eq!(
        window.standings[&workspace].shared().unwrap().state,
        SharedState::Writable
    );
}

/// An initial failed probe is deliberately permissive for ordinary private
/// documents. A later room refusal must still invalidate that cached answer,
/// just as it invalidates an earlier successful private answer.
#[test]
fn a_late_room_refusal_rediscovers_sharing_after_a_private_or_failed_probe() {
    for failed in [false, true] {
        let workspace = WorkspaceId::new();
        let document = DocumentId::new();
        let id = explore::koru_document(document);
        let (mut session, link) = store::StoreSession::for_system_test(workspace, document);
        let doc = WorkspaceDoc::create(koru_core::WorkspaceId::new(), "page").unwrap();
        session.set_deferred(true);
        let mut window = Workspace::new(doc);
        window.active = Some(id);
        window.standings.insert(
            workspace,
            Standing::new(Known::Pending, session.client().clone()),
        );
        window.doc_sessions.insert(id, session);
        let private = ManifestRef {
            document: DocumentId::new(),
            sharing: None,
        };
        window.apply_answer(
            workspace,
            if failed {
                Err(Error::bare(Code::Internal))
            } else {
                Ok(private)
            },
        );
        assert_eq!(window.standings[&workspace].known, Known::Private);
        // Healthy private sessions are never polled and have no retry timer.
        for _ in 0..20 {
            window.notice_stopped_rooms();
            assert!(window.standings[&workspace].next_probe.is_none());
            assert!(!window.tick_standing(workspace));
        }
        window
            .ws
            .insert(
                koru_core::schema::Parent::Root,
                koru_core::node::Node::paragraph("kept until confirmed").unwrap(),
            )
            .unwrap();
        let session = window.doc_sessions.get_mut(&id).unwrap();
        let batch = session.publish(&window.ws).unwrap().unwrap();
        link.acks(batch, loro_protocol::UpdateStatusCode::PermissionDenied);
        let _ = session.drain(&mut window.ws);
        assert!(session.stopped().is_some());
        assert!(
            session.owes(&window.ws),
            "a failed probe must not discard private edits"
        );
        window.notice_stopped_rooms();
        assert!(
            window.standings[&workspace].next_probe.is_some(),
            "failed={failed}: a late refusal never asks again"
        );
        window.standings.get_mut(&workspace).unwrap().next_probe = None;
        window.apply_answer(workspace, Err(Error::bare(Code::Internal)));
        assert!(
            window.standings[&workspace].next_probe.is_some(),
            "a transient failed rediscovery consumed its only retry"
        );
        // Inject the scheduled probe's reply without starting HTTP.
        window.standings.get_mut(&workspace).unwrap().next_probe = None;
        let (reply, answer) = mpsc::channel();
        window.standings.get_mut(&workspace).unwrap().probe = Some(answer);
        reply
            .send(Ok(LocalPendingProbeReply {
                sharing: Some(standing(DocumentId::new(), FactId([7; 32]), true)),
                branches: Vec::new(),
                refusal: None,
            }))
            .unwrap();
        window.tick_standing(workspace);
        assert_eq!(
            window.standings[&workspace].shared().unwrap().state,
            SharedState::Writable
        );
        assert!(
            window.doc_sessions[&id].stopped().is_none(),
            "rediscovered writer's room stayed stopped"
        );
        window
            .doc_sessions
            .get_mut(&id)
            .unwrap()
            .publish(&window.ws)
            .unwrap();
        assert_eq!(link.joins().len(), 1);
        assert!(
            window.ws.walk().unwrap().into_iter().any(|(id, _)| window
                .ws
                .read(id)
                .unwrap()
                .content
                .as_text()
                == Some("kept until confirmed"))
        );
    }
}

/// A denial needs no cached genesis to be authoritative. A later transient
/// answer cannot erase that denial and turn held edits into sendable work.
#[test]
fn an_initial_explicit_denial_survives_transient_answers_until_restore() {
    for transient in [false, true] {
        let workspace = WorkspaceId::new();
        let document = DocumentId::new();
        let id = explore::koru_document(document);
        let (mut session, link) = store::StoreSession::for_system_test(workspace, document);
        let clean = WorkspaceDoc::create(koru_core::WorkspaceId::new(), "page").unwrap();
        let mut local = WorkspaceDoc::from_snapshot(&clean.export_snapshot().unwrap()).unwrap();
        local
            .insert(
                koru_core::schema::Parent::Root,
                koru_core::Node::paragraph("must never be sent").unwrap(),
            )
            .unwrap();
        session.set_deferred(true);
        let mut window = Workspace::new(local);
        window.active = Some(id);
        window.standings.insert(
            workspace,
            Standing::new(Known::Pending, session.client().clone()),
        );
        window.doc_sessions.insert(id, session);
        window.apply_answer(
            workspace,
            Err(Error::bare(Code::Forbidden).with_standing(Some("no_longer_a_member".into()))),
        );
        assert!(matches!(
            window.standings[&workspace].shared().unwrap().state,
            SharedState::Refused { .. }
        ));
        assert!(!window.may_edit(id));
        assert!(window.doc_sessions[&id].is_held());
        if transient {
            window.apply_answer(workspace, Err(Error::bare(Code::Forbidden)));
            assert!(matches!(
                window.standings[&workspace].shared().unwrap().state,
                SharedState::Unconfirmed { .. }
            ));
        }
        // Supply the restore asynchronously, with the existing restore seam,
        // so this proof never starts HTTP or a Store.
        let (restored, answer) = mpsc::channel();
        window.restores.push(Restore {
            document: Some(id),
            workspace,
            release: true,
            answer,
            copy: None,
        });
        window.apply_answer(
            workspace,
            Ok(ManifestRef {
                document: DocumentId::new(),
                sharing: Some(with_basis(
                    standing(DocumentId::new(), FactId([7; 32]), true),
                    workspace,
                )),
            }),
        );
        assert!(
            !window.may_edit(id),
            "permission recovered before the denied work was replaced"
        );
        assert!(
            window
                .doc_sessions
                .get_mut(&id)
                .unwrap()
                .publish(&window.ws)
                .is_err()
        );
        assert!(link.sent().is_empty());
        // The scheduled snapshot has not arrived. A second uncertainty and
        // writable answer must not release the old denied replica meanwhile.
        window.apply_answer(workspace, Err(Error::bare(Code::Forbidden)));
        window.apply_answer(
            workspace,
            Ok(ManifestRef {
                document: DocumentId::new(),
                sharing: Some(with_basis(
                    standing(
                        window.standings[&workspace].identity.as_ref().unwrap().0,
                        FactId([7; 32]),
                        true,
                    ),
                    workspace,
                )),
            }),
        );
        assert!(
            !window.may_edit(id),
            "a pending restore was mistaken for completed recovery"
        );
        let mut clean = clean;
        clean.set_read_only(true);
        assert!(restored.send(Some(Restored::Document(clean))).is_ok());
        // The Store's copy has arrived, but the denied branch is neither
        // preserved nor answered Held yet: the copy waits.
        assert!(!window.poll_restores());
        assert!(
            !window.may_edit(id),
            "the restore replaced work that was not preserved"
        );
        preserved_and_held(window.doc_sessions.get_mut(&id).unwrap(), &window.ws);
        assert!(window.poll_restores());
        assert!(window.may_edit(id));
        window.clear_completed_recoveries();
        assert!(!window.standings[&workspace].discard_on_recovery);
        assert!(
            window.ws.walk().unwrap().is_empty(),
            "denied work survived restore"
        );
        window
            .doc_sessions
            .get_mut(&id)
            .unwrap()
            .publish(&window.ws)
            .unwrap();
        let mut received = WorkspaceDoc::create(koru_core::WorkspaceId::new(), "received").unwrap();
        received.import_frames(&link.sent()).unwrap();
        assert!(
            received.walk().unwrap().is_empty(),
            "denied work reached the receiver"
        );
    }
}

#[test]
fn a_restated_standing_reconciles_kept_tabs_in_both_directions() {
    let workspace = WorkspaceId::new();
    let document = DocumentId::new();
    let id = explore::koru_document(document);
    let (mut session, link) = store::StoreSession::for_system_test(workspace, document);
    let mut doc = WorkspaceDoc::create(koru_core::WorkspaceId::new(), "kept tab").unwrap();
    let batch = session.publish(&doc).unwrap().unwrap();
    link.acks(batch, loro_protocol::UpdateStatusCode::Ok);
    session.drain(&mut doc).unwrap();
    let client = session.client().clone();
    let mut window =
        Workspace::new(WorkspaceDoc::create(koru_core::WorkspaceId::new(), "window").unwrap());
    window.others.insert(id, doc);
    window.doc_sessions.insert(id, session);
    let stated = with_basis(
        standing(DocumentId::new(), FactId([7; 32]), true),
        workspace,
    );
    for state in [SharedState::Writable, SharedState::ReadOnly] {
        window.record_standing(
            workspace,
            Some(Shared {
                role: stated.role,
                state,
            }),
            Some(&stated),
            &client,
        );
    }
    assert!(
        !window.may_edit(id),
        "restating Viewer left a kept tab editable"
    );
    assert!(window.others[&id].is_read_only());
    let copy = WorkspaceDoc::from_snapshot(&window.others[&id].export_snapshot().unwrap()).unwrap();
    let (restored, answer) = mpsc::channel();
    window.restores.push(Restore {
        document: Some(id),
        workspace,
        release: true,
        answer,
        copy: None,
    });
    window.record_standing(
        workspace,
        Some(Shared {
            role: stated.role,
            state: SharedState::Writable,
        }),
        Some(&stated),
        &client,
    );
    assert!(
        !window.may_edit(id),
        "reopen released a held tab before restore"
    );
    assert!(restored.send(Some(Restored::Document(copy))).is_ok());
    assert!(
        !window.poll_restores(),
        "the copy replaced a branch that was not preserved"
    );
    preserved_and_held(
        window.doc_sessions.get_mut(&id).unwrap(),
        &window.others[&id],
    );
    assert!(window.poll_restores());
    assert!(
        window.may_edit(id),
        "restating writer stranded a kept tab read-only"
    );
    window
        .others
        .get_mut(&id)
        .unwrap()
        .insert(
            koru_core::schema::Parent::Root,
            koru_core::Node::paragraph("writes after reopen").unwrap(),
        )
        .unwrap();
}

#[test]
fn workspace_writes_wait_for_a_pending_manifest_restore() {
    let workspace = WorkspaceId::new();
    let (mut session, _) = store::StoreSession::for_system_test(workspace, DocumentId::new());
    let mut manifest = Manifest::create(workspace, "list", Timestamp::from_millis(1)).unwrap();
    let system = DocumentId::new();
    manifest
        .add_document(system, "System", koru_core::explore::KIND_SYSTEM, None)
        .unwrap();
    session.hold(&manifest);
    let mut window =
        Workspace::new(WorkspaceDoc::create(koru_core::WorkspaceId::new(), "window").unwrap());
    window.current = Some(koru_core::WorkspaceId::from_uuid(workspace.as_uuid()));
    window.manifest = Some(manifest);
    let client = session.client().clone();
    window.manifest_session = Some(session);
    let stated = with_basis(
        standing(DocumentId::new(), FactId([7; 32]), true),
        workspace,
    );
    window.record_standing(
        workspace,
        Some(Shared {
            role: stated.role,
            state: SharedState::Writable,
        }),
        Some(&stated),
        &client,
    );
    window
        .standings
        .get_mut(&workspace)
        .unwrap()
        .discard_on_recovery = true;
    // The system opens as the real opener opens it in a shared workspace:
    // a clean replica under the stated basis.
    window.system_store_for_tests = Some(std::sync::Arc::new(
        crate::system::tests::FakeStore::new([(
            explore::koru_document(system),
            koru_core::SystemDoc::create().unwrap(),
        )])
        .opening_clean_under(stated.publication_basis.clone().unwrap()),
    ));
    let until = Instant::now() + Duration::from_secs(5);
    while !window.ensure_system(false) {
        assert!(Instant::now() < until, "fake system open did not finish");
        std::thread::yield_now();
    }
    assert!(window.create_tag("must wait").is_none());
    assert!(!window.may_write());
    assert_eq!(
        window.require_writable().unwrap_err().code(),
        Code::Forbidden
    );
    // The standing pass gives the held manifest its branch and asks for the
    // restore. The restore completes the way the window completes one: the
    // Store's copy is swapped in once the held branch is preserved and the
    // Store has answered Held. A bare release no longer counts as recovery.
    window.tick_shared();
    assert!(!window.may_write());
    let copy =
        Manifest::from_snapshot(&window.manifest.as_ref().unwrap().export_snapshot().unwrap())
            .unwrap();
    let (_restored, answer) = mpsc::channel();
    window.restores.push(Restore {
        document: None,
        workspace,
        release: true,
        answer,
        copy: Some(Restored::Manifest(copy)),
    });
    window.poll_restores();
    assert_eq!(
        window.restores.len(),
        1,
        "the copy waits for the held branch"
    );
    assert!(
        !window.may_write(),
        "a restore that has not landed releases nothing"
    );
    preserved_and_held(
        window.manifest_session.as_mut().unwrap(),
        window.manifest.as_ref().unwrap(),
    );
    window.poll_restores();
    assert!(window.restores.is_empty(), "the restore landed");
    window.tick_shared();
    assert!(window.may_write());
    window.require_writable().unwrap();
    assert!(
        window.create_tag("allowed after restore").is_some(),
        "a lazy system opened during restore stayed held"
    );
}

#[test]
fn unconfirmed_standing_keeps_its_own_timer_and_edit_attempts_can_schedule_one() {
    let workspace = WorkspaceId::new();
    let (session, _) = store::StoreSession::for_system_test(workspace, DocumentId::new());
    let mut window =
        Workspace::new(WorkspaceDoc::create(koru_core::WorkspaceId::new(), "window").unwrap());
    window.current = Some(koru_core::WorkspaceId::from_uuid(workspace.as_uuid()));
    let stated = standing(DocumentId::new(), FactId([7; 32]), true);
    window.record_standing(
        workspace,
        Some(Shared {
            role: stated.role,
            state: SharedState::Writable,
        }),
        Some(&stated),
        session.client(),
    );
    for attempt in 0..PROBE_RETRIES + 2 {
        window.apply_answer(workspace, Err(Error::bare(Code::Forbidden)));
        assert!(
            window.next_shared_due().is_some(),
            "standing itself has no next probe after attempt {attempt}"
        );
    }
    // Exercise the independent edit-attempt path without starting HTTP:
    // spacing after a just-finished probe keeps the request in the future.
    let standing = window.standings.get_mut(&workspace).unwrap();
    standing.next_probe = None;
    standing.last_probe = Some(Instant::now());
    assert!(!window.may_edit(koru_core::DocumentId::new()));
    window.tick_standing(workspace);
    assert!(
        window.next_shared_due().is_some(),
        "a refused edit attempt never scheduled a probe"
    );
}

// ------------------------------- a standing changed while a document is open

type ProbeReply = Result<LocalPendingProbeReply, Error>;

/// The Store's side of the standing probe, in memory. Each question the
/// window starts (on the probe's real thread) waits here until the test
/// answers it, so a question can be open across any number of turns.
#[derive(Clone, Default)]
struct Questions(
    std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<mpsc::Sender<ProbeReply>>>>,
);

impl Questions {
    fn prober(&self) -> Prober {
        let waiting = self.0.clone();
        std::sync::Arc::new(move |_, _, _| {
            let (send, answer) = mpsc::channel();
            waiting.lock().unwrap().push_back(send);
            answer
                .recv()
                .unwrap_or_else(|_| Err(Error::new(Code::Internal, "the test ended")))
        })
    }

    /// Answer the oldest question the window asked, once it has asked one.
    fn answer(&self, reply: ProbeReply) {
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(question) = self.0.lock().unwrap().pop_front() {
                question.send(reply).unwrap();
                return;
            }
            assert!(Instant::now() < until, "the window never asked the Store");
            std::thread::yield_now();
        }
    }
}

/// One document of a shared workspace open as the active tab, opened the way
/// `open_document_in` opens it under `stated`: a clean replica of its
/// workspace, held and refusing edits at the source when the member may not
/// write. Its room is a fake link and its Store questions are [`Questions`];
/// nothing here reaches HTTP or a disk.
struct OpenTab {
    window: Workspace,
    workspace: WorkspaceId,
    id: koru_core::DocumentId,
    link: std::sync::Arc<store::link::fake::FakeLink>,
    questions: Questions,
}

fn open_under(workspace: WorkspaceId, stated: &SharedStanding) -> OpenTab {
    let document = DocumentId::new();
    let id = explore::koru_document(document);
    let home = koru_core::WorkspaceId::from_uuid(workspace.as_uuid());
    let (mut session, link) = store::StoreSession::for_system_test(workspace, document);
    let client = session.client().clone();
    let mut window = Workspace::new(WorkspaceDoc::create(home, "open page").unwrap());
    window.current = Some(home);
    let questions = Questions::default();
    window.probe_for_tests = Some(questions.prober());
    window.record_standing(
        workspace,
        Some(Shared {
            role: stated.role,
            state: standing_of(stated),
        }),
        Some(stated),
        &client,
    );
    let held = matches!(window.open_as(workspace, &client), OpenAs::Held);
    if held {
        session.set_read_only();
    }
    window.configure_opened_session(&mut session);
    if held {
        window.ws.set_read_only(true);
    }
    window.active = Some(id);
    window.doc_sessions.insert(id, session);
    OpenTab {
        window,
        workspace,
        id,
        link,
        questions,
    }
}

impl OpenTab {
    /// A writer's branch registered, as the branch handshake answers it, and
    /// everything the replica holds confirmed by the Store.
    fn settle_writer(&mut self) {
        let session = self.window.doc_sessions.get_mut(&self.id).unwrap();
        let branch = session.pending_registration().unwrap().branch_id;
        session.inject_pending_handshake_reply(LocalPendingProbeReply {
            sharing: None,
            branches: vec![koru_store_core::local_pending::LocalPendingBranchState {
                branch_id: branch,
                status: koru_store_core::local_pending::LocalPendingStatus::Pending,
            }],
            refusal: None,
        });
        let batch = session.publish(&self.window.ws).unwrap().unwrap();
        self.link.acks(batch, loro_protocol::UpdateStatusCode::Ok);
        self.window.tick();
        assert!(!self.window.doc_sessions[&self.id].owes(&self.window.ws));
    }

    /// The window's turns before anything happens: nothing asks the Store.
    fn settle(&mut self) {
        for _ in 0..3 {
            self.window.tick();
        }
        let standing = &self.window.standings[&self.workspace];
        assert!(
            standing.probe.is_none() && standing.next_probe.is_none(),
            "the fixture asked the Store before anything happened"
        );
    }

    /// The Store tells the open room to rejoin, and the window's next turn
    /// takes the notice in.
    fn told_to_rejoin(&mut self) {
        let room = self.window.doc_sessions[&self.id].room().to_owned();
        self.link.push(koru_api_client::Event::RoomProblem {
            room,
            code: loro_protocol::RoomErrorCode::RejoinSuggested,
            message: "room read authority changed; join again".into(),
        });
        self.window.tick();
    }

    /// The window asks the Store again, and `reply` is its answer. A probe
    /// the window already started is answered through [`Questions`]; one it
    /// has only scheduled is started here as `start_probe` would (its
    /// numbering included), with the reply supplied instead of a thread.
    /// Then the turns that collect it.
    fn answer_the_question(&mut self, reply: ProbeReply) {
        self.window.notice_stopped_rooms();
        if self.window.standings[&self.workspace].probe.is_some() {
            self.answer_started(reply);
            return;
        }
        let standing = self.window.standings.get_mut(&self.workspace).unwrap();
        assert!(
            standing.next_probe.is_some(),
            "the window did not ask the Store again"
        );
        let (send, answer) = mpsc::channel();
        standing.begin_probe(answer);
        send.send(reply).unwrap();
        self.window.tick();
    }

    /// Answer the probe the window started itself, and turn until the
    /// window has collected that answer.
    fn answer_started(&mut self, reply: ProbeReply) {
        let number = self.window.standings[&self.workspace].probe_number;
        self.questions.answer(reply);
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            self.window.tick();
            let standing = &self.window.standings[&self.workspace];
            if standing.probe.is_none() || standing.probe_number != number {
                return;
            }
            assert!(Instant::now() < until, "the answer was never collected");
            std::thread::yield_now();
        }
    }

    fn shows(&self, text: &str) -> bool {
        let ws = &self.window.ws;
        ws.walk()
            .unwrap()
            .into_iter()
            .any(|(id, _)| ws.read(id).unwrap().content.as_text() == Some(text))
    }

    fn sent_reaches(&self, text: &str) -> bool {
        let mut received = WorkspaceDoc::create(koru_core::WorkspaceId::new(), "received").unwrap();
        received.import_frames(&self.link.sent()).unwrap();
        received
            .walk()
            .unwrap()
            .into_iter()
            .any(|(id, _)| received.read(id).unwrap().content.as_text() == Some(text))
    }

    fn type_line(&mut self, text: &str) -> Result<(), koru_core::StoreError> {
        self.window
            .ws
            .insert(
                koru_core::schema::Parent::Root,
                koru_core::Node::paragraph(text).unwrap(),
            )
            .map(|_| ())
    }
}

fn stated(sharing: SharedStanding) -> Result<LocalPendingProbeReply, Error> {
    Ok(LocalPendingProbeReply {
        sharing: Some(sharing),
        branches: Vec::new(),
        refusal: None,
    })
}

/// **A Viewer promoted while a document is open can edit it** without
/// reopening the tab and without first being refused. The Store's rejoin
/// notice makes the window ask the Store's standing again; the answer, not
/// the notice, makes it writable; and the Viewer's replica is first put back
/// to the Store's copy, which rejoins the room, so it keeps following.
#[test]
fn a_viewer_promoted_while_a_document_is_open_can_edit_it_without_reopening() {
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let mut tab = open_under(workspace, &standing(governance, genesis, false));
    tab.settle();
    assert!(!tab.window.may_edit_quietly(tab.id));
    assert!(tab.window.ws.is_read_only());
    assert!(tab.type_line("a Viewer types").is_err());

    tab.told_to_rejoin();
    tab.answer_the_question(stated(with_basis(
        standing(governance, genesis, true),
        workspace,
    )));
    assert_eq!(
        tab.window.shared().unwrap(),
        &Shared {
            role: MemberRole::Editor,
            state: SharedState::Writable,
        }
    );
    // The way back to writable puts the Viewer's replica back to the Store's
    // copy first. The copy is fetched off the event loop; here it is supplied
    // through the restore seam, once the held branch is preserved as a
    // revision worker and the branch handshake would report it.
    let copy = WorkspaceDoc::from_snapshot(&tab.window.ws.export_snapshot().unwrap()).unwrap();
    let (restored, answer) = mpsc::channel();
    tab.window.restores.push(Restore {
        document: Some(tab.id),
        workspace,
        release: true,
        answer,
        copy: None,
    });
    preserved_and_held(
        tab.window.doc_sessions.get_mut(&tab.id).unwrap(),
        &tab.window.ws,
    );
    let joins = tab.link.joins().len();
    let mut copy = copy;
    copy.set_read_only(true);
    restored.send(Some(Restored::Document(copy))).unwrap();
    tab.window.tick();

    assert!(
        tab.window.may_edit_quietly(tab.id),
        "the promoted Viewer's open document stayed read-only"
    );
    assert!(!tab.window.ws.is_read_only());
    assert!(!tab.window.doc_sessions[&tab.id].is_held());
    tab.type_line("the promoted member writes").unwrap();
    assert!(
        tab.link.joins().len() > joins,
        "the restored replica did not rejoin its room"
    );
}

/// **A promoted member's open page is let write again even when no restore
/// comes for it.** The way back to writable lifts a hold when the Store's
/// copy is swapped in, and the copy is fetched only for a branch the Store
/// reports *held*. A replica with nothing of its own, whose branch the Store
/// answers *pending* under the new authority, gets no restore: the workspace
/// said writable while the page refused every edit until it was reopened.
/// Found in acceptance, 2026-11-27: a member made Viewer and then Admin with
/// a page open; the first key typed into that page crashed the window.
#[test]
fn a_promoted_members_open_page_is_released_when_no_restore_comes() {
    use koru_store_core::local_pending::{LocalPendingBranchState, LocalPendingStatus};
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let mut tab = open_under(workspace, &standing(governance, genesis, false));
    tab.settle();
    assert!(tab.window.ws.is_read_only());

    tab.told_to_rejoin();
    tab.answer_the_question(stated(with_basis(
        standing(governance, genesis, true),
        workspace,
    )));
    assert!(tab.window.shared().unwrap().state.is_writable());
    // No restore started, and the Store has not answered for the branch
    // yet: the page stays held rather than being let write on a guess.
    tab.window.tick();
    assert!(tab.window.restores.is_empty());
    assert!(tab.window.ws.is_read_only());
    assert!(!tab.window.may_edit_quietly(tab.id));

    // The Store answers that the branch may publish under the new authority.
    let branch = tab.window.doc_sessions[&tab.id]
        .pending_registration()
        .expect("the standing configured a branch")
        .branch_id;
    tab.window
        .doc_sessions
        .get_mut(&tab.id)
        .unwrap()
        .observe_branch_states(&[LocalPendingBranchState {
            branch_id: branch,
            status: LocalPendingStatus::Pending,
        }]);
    tab.window.tick();

    assert!(
        tab.window.may_edit_quietly(tab.id),
        "the promoted member's open page stayed read-only"
    );
    assert!(!tab.window.ws.is_read_only());
    assert!(!tab.window.doc_sessions[&tab.id].is_held());
    assert!(tab.window.awaiting_release.is_empty());
    tab.type_line("the promoted member writes").unwrap();
}

/// **An Editor demoted while a document is open turns read-only** without
/// typing and being refused first. What was typed and not yet confirmed is
/// not thrown away when the document flips: it stays in the replica, the
/// window reports it unconfirmed, nothing of it is sent, and no restore
/// replaces it before the held branch is preserved.
#[test]
fn an_editor_demoted_while_a_document_is_open_turns_read_only_and_keeps_unsent_work() {
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let editor = with_basis(standing(governance, genesis, true), workspace);
    let mut tab = open_under(workspace, &editor);
    tab.settle_writer();
    tab.settle();
    assert!(tab.window.may_edit_quietly(tab.id));

    tab.told_to_rejoin();
    // Typed after the Store's notice and before its answer.
    tab.type_line("typed while the answer was on its way")
        .unwrap();
    let sent = tab.link.sent().len();
    tab.answer_the_question(stated(standing(governance, genesis, false)));

    assert_eq!(
        tab.window.shared().unwrap(),
        &Shared {
            role: MemberRole::Viewer,
            state: SharedState::ReadOnly,
        }
    );
    assert!(
        !tab.window.may_edit_quietly(tab.id),
        "the demoted Editor's open document stayed editable"
    );
    assert!(tab.window.ws.is_read_only());
    assert!(tab.type_line("after the demotion").is_err());
    assert!(
        tab.shows("typed while the answer was on its way"),
        "unsent work was dropped when the document turned read-only"
    );
    assert!(tab.window.doc_sessions[&tab.id].owes(&tab.window.ws));
    assert!(
        tab.window.restores.is_empty(),
        "a restore was started before the unsent work was preserved"
    );
    tab.window.tick();
    assert_eq!(tab.link.sent().len(), sent, "a held replica sent work");
}

/// **A rejoin notice for the old reason changes nothing**: the member fell
/// behind, the Store states the same standing, and the open document stays
/// as it was. A writer keeps writing, and what it types reaches the room it
/// has rejoined; a Viewer stays read-only and nothing is restored.
#[test]
fn a_rejoin_notice_with_the_standing_unchanged_leaves_the_open_document_as_it_was() {
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let editor = with_basis(standing(governance, genesis, true), workspace);
    let mut tab = open_under(workspace, &editor);
    tab.settle_writer();
    tab.settle();
    let joins = tab.link.joins().len();
    tab.told_to_rejoin();
    tab.answer_the_question(stated(editor));
    assert_eq!(tab.window.shared().unwrap().state, SharedState::Writable);
    assert!(tab.window.may_edit_quietly(tab.id));
    assert!(!tab.window.ws.is_read_only());
    assert!(!tab.window.doc_sessions[&tab.id].is_held());
    assert!(tab.window.restores.is_empty());
    tab.type_line("still writes after falling behind").unwrap();
    tab.window.tick();
    assert!(tab.link.joins().len() > joins, "the room was not rejoined");
    assert!(
        tab.sent_reaches("still writes after falling behind"),
        "the writer's room stayed deferred after the Store's answer"
    );

    let workspace = WorkspaceId::new();
    let viewer = standing(governance, genesis, false);
    let mut tab = open_under(workspace, &viewer);
    tab.settle();
    tab.told_to_rejoin();
    tab.answer_the_question(stated(viewer));
    assert_eq!(tab.window.shared().unwrap().state, SharedState::ReadOnly);
    assert!(!tab.window.may_edit_quietly(tab.id));
    assert!(tab.window.ws.is_read_only());
    assert!(tab.window.restores.is_empty());
}

/// **A Store that does not answer when asked again leaves the open document
/// as it was**: a Viewer's stays read-only (an unanswered question never
/// makes anything writable), and a writer's keeps writing and sending.
#[test]
fn an_unanswered_question_after_a_rejoin_notice_leaves_the_open_document_as_it_was() {
    let unreachable = || {
        Err(Error::new(
            Code::StoreUnreachable,
            "the store did not answer",
        ))
    };
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));

    let workspace = WorkspaceId::new();
    let mut tab = open_under(workspace, &standing(governance, genesis, false));
    tab.settle();
    tab.told_to_rejoin();
    tab.answer_the_question(unreachable());
    assert_eq!(tab.window.shared().unwrap().state, SharedState::ReadOnly);
    assert!(
        !tab.window.may_edit_quietly(tab.id),
        "an unanswered question made a Viewer's document writable"
    );
    assert!(tab.window.ws.is_read_only());
    assert!(tab.type_line("a Viewer types").is_err());
    assert!(tab.window.restores.is_empty());

    let workspace = WorkspaceId::new();
    let mut tab = open_under(
        workspace,
        &with_basis(standing(governance, genesis, true), workspace),
    );
    tab.settle_writer();
    tab.settle();
    tab.told_to_rejoin();
    tab.answer_the_question(unreachable());
    assert_eq!(tab.window.shared().unwrap().state, SharedState::Writable);
    assert!(tab.window.may_edit_quietly(tab.id));
    assert!(!tab.window.doc_sessions[&tab.id].is_held());
    tab.type_line("typed while the store was away").unwrap();
    tab.window.tick();
    assert!(
        tab.sent_reaches("typed while the store was away"),
        "an unanswered question left the writer's room deferred"
    );
}

// ------------------------------- a refusal after a rejoin notice

fn removed() -> Result<LocalPendingProbeReply, Error> {
    Err(Error::new(Code::Forbidden, "membership removed")
        .with_standing(Some("no_longer_a_member".into())))
}

/// **A refusal after a rejoin notice is still asked about**, and only once.
/// The notice is not a stop, so it does not use up the room's one question:
/// the Editor's next update is refused, the window asks the Store, and the
/// standing follows the answer; the stopped room then asks nothing more.
#[test]
fn a_refusal_after_a_rejoin_notice_is_asked_about_once() {
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let editor = with_basis(standing(governance, genesis, true), workspace);
    let mut tab = open_under(workspace, &editor);
    tab.settle_writer();
    tab.settle();
    tab.told_to_rejoin();
    tab.answer_the_question(stated(editor));
    assert_eq!(tab.window.shared().unwrap().state, SharedState::Writable);

    tab.type_line("refused by the Store").unwrap();
    let session = tab.window.doc_sessions.get_mut(&tab.id).unwrap();
    let batch = session.publish(&tab.window.ws).unwrap().unwrap();
    tab.link
        .acks(batch, loro_protocol::UpdateStatusCode::PermissionDenied);
    tab.window.tick();
    assert!(tab.window.doc_sessions[&tab.id].stopped().is_some());

    tab.answer_the_question(removed());
    assert!(matches!(
        tab.window.shared().unwrap().state,
        SharedState::Refused { .. }
    ));
    assert!(!tab.window.may_edit_quietly(tab.id));
    assert!(tab.window.ws.is_read_only());
    for _ in 0..5 {
        tab.window.notice_stopped_rooms();
        let standing = &tab.window.standings[&workspace];
        assert!(
            standing.probe.is_none() && standing.next_probe.is_none(),
            "one stop asked the Store more than once"
        );
    }
}

// ------------------------------------------- a held room asked to rejoin

impl OpenTab {
    fn joins(&self) -> usize {
        self.link.joins().len()
    }

    /// The version the last join named: what this replica holds, or the
    /// Store hands over a catch-up that applies to nothing.
    fn last_join_names_the_replica(&self) -> bool {
        self.link.joins().last() == Some(&store::Synced::version(&self.window.ws))
    }

    fn turns(&mut self, n: usize) {
        for _ in 0..n {
            self.window.tick();
        }
    }

    /// A question in flight from now, started as `start_probe` starts one
    /// (numbered, so whether it was asked after a notice is what it says),
    /// whose answer the test sends.
    fn question_outstanding(&mut self) -> mpsc::Sender<ProbeReply> {
        let (send, answer) = mpsc::channel();
        self.window
            .standings
            .get_mut(&self.workspace)
            .unwrap()
            .begin_probe(answer);
        send
    }

    fn asked_so_far(&self) -> u64 {
        self.window.standings[&self.workspace].started
    }
}

/// **A Viewer told to rejoin keeps following the document.** A held replica
/// never reaches the rejoin in `publish`; for a member who reads, the turn
/// rejoins the room, naming what the replica holds — but only once the
/// Store has answered that the standing is unchanged, because the notice
/// may as well have been a removal.
#[test]
fn a_viewer_told_to_rejoin_with_the_standing_unchanged_rejoins_after_the_answer() {
    let workspace = WorkspaceId::new();
    let viewer = standing(DocumentId::new(), FactId([7; 32]), false);
    let mut tab = open_under(workspace, &viewer);
    tab.settle();
    let joins = tab.joins();
    tab.told_to_rejoin();
    // The next turn reads the notice and starts the question itself.
    tab.turns(3);
    assert!(tab.window.standings[&workspace].probe.is_some());
    assert_eq!(tab.asked_so_far(), 1);
    assert_eq!(
        tab.joins(),
        joins,
        "a held room rejoined before the Store answered the notice"
    );
    tab.answer_started(stated(viewer));
    tab.turns(1);
    assert_eq!(
        tab.joins(),
        joins + 1,
        "a Viewer told to rejoin stopped following the document"
    );
    assert!(tab.last_join_names_the_replica());
    tab.turns(3);
    assert_eq!(
        tab.joins(),
        joins + 1,
        "a held room rejoined more than once"
    );
    assert!(tab.window.ws.is_read_only());
}

/// **A Viewer keeps following after the socket comes back.** A new socket has
/// joined nothing, and the membership may have ended while it was down: the
/// window asks the Store, and the Viewer's room joins the new socket once it
/// answers that this member still reads.
#[test]
fn a_viewer_rejoins_its_room_after_a_reconnect() {
    let workspace = WorkspaceId::new();
    let viewer = standing(DocumentId::new(), FactId([7; 32]), false);
    let mut tab = open_under(workspace, &viewer);
    tab.settle();
    let joins = tab.joins();
    tab.link.drops_and_returns();
    tab.turns(2);
    assert_eq!(tab.joins(), joins, "joined before the Store was asked");
    tab.answer_started(stated(viewer));
    tab.turns(1);
    assert_eq!(
        tab.joins(),
        joins + 1,
        "a Viewer's room was not joined on the new socket"
    );
    assert!(tab.last_join_names_the_replica());
    assert!(tab.window.ws.is_read_only());
}

/// **A removed member's room and a former member's reopened copy never
/// rejoin**, whether told to or reconnected: they must receive nothing more.
#[test]
fn a_removed_members_room_and_a_former_members_copy_never_rejoin() {
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));

    let workspace = WorkspaceId::new();
    let mut tab = open_under(workspace, &standing(governance, genesis, false));
    tab.settle();
    let joins = tab.joins();
    tab.told_to_rejoin();
    tab.turns(2);
    tab.answer_started(removed());
    assert!(matches!(
        tab.window.shared().unwrap().state,
        SharedState::Refused { .. }
    ));
    tab.turns(3);
    tab.link.drops_and_returns();
    tab.turns(3);
    assert_eq!(tab.joins(), joins, "a removed member's room rejoined");
    assert!(tab.window.ws.is_read_only());

    let workspace = WorkspaceId::new();
    let former = SharedStanding {
        ended: Some(koru_api_client::MembershipEnded::Removed),
        ..standing(governance, genesis, false)
    };
    let mut tab = open_under(workspace, &former);
    tab.settle();
    tab.told_to_rejoin();
    tab.answer_the_question(stated(former));
    tab.link.drops_and_returns();
    tab.turns(3);
    assert_eq!(tab.joins(), 0, "a former member's reopened copy joined");
    assert!(tab.window.ws.is_read_only());
}

/// **Stranded work is not merged by a rejoin.** An Editor demoted with work
/// the Store never confirmed is held as a reader, and its socket comes back:
/// the room does not rejoin, so nothing arrives into the work waiting to be
/// preserved; it stays in the replica, unsent and owed.
#[test]
fn stranded_unsent_work_is_not_rejoined_over() {
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let mut tab = open_under(
        workspace,
        &with_basis(standing(governance, genesis, true), workspace),
    );
    tab.settle_writer();
    tab.settle();
    tab.told_to_rejoin();
    tab.type_line("unsent before the demotion").unwrap();
    tab.answer_the_question(stated(standing(governance, genesis, false)));
    assert_eq!(tab.window.shared().unwrap().state, SharedState::ReadOnly);
    assert!(tab.window.doc_sessions[&tab.id].is_stranded());
    let joins = tab.joins();
    tab.link.drops_and_returns();
    tab.turns(3);
    assert_eq!(tab.joins(), joins, "a rejoin was asked over stranded work");
    assert!(tab.shows("unsent before the demotion"));
    assert!(tab.window.doc_sessions[&tab.id].owes(&tab.window.ws));
}

// --------------------------------- a held reader rejoins only after an answer

impl OpenTab {
    fn asked(&self) -> bool {
        let standing = &self.window.standings[&self.workspace];
        standing.probe.is_some() || standing.next_probe.is_some()
    }
}

/// The member was removed while the socket was down,
/// and no notice reached this window (none can: the old subscription is gone
/// with the socket). The window still believes ReadOnly. On the new socket the
/// room must not be joined before the Store is asked whether this member
/// still reads: a removed member's device must not join.
#[test]
fn a_reconnect_does_not_join_before_the_store_is_asked() {
    let workspace = WorkspaceId::new();
    let viewer = standing(DocumentId::new(), FactId([7; 32]), false);
    let mut tab = open_under(workspace, &viewer);
    tab.settle();
    let joins = tab.joins();
    tab.link.drops_and_returns();
    tab.turns(2);
    assert!(
        tab.joins() == joins || tab.asked(),
        "the room joined on the new socket and nothing asked the Store first: \
         joins {} -> {}, asked: {}",
        joins,
        tab.joins(),
        tab.asked()
    );
    assert_eq!(
        tab.joins(),
        joins,
        "a join went out before any answer about this member's standing"
    );
}

/// A probe was already in flight when the
/// notice arrived (any earlier hint, an `Unconfirmed` retry, a recheck). Its
/// answer was computed before the notice, so it cannot say whether the
/// notice was a removal. The window takes it as the answer to the notice,
/// undefers and rejoins, and never asks again.
#[test]
fn an_answer_to_an_older_question_does_not_release_a_notice() {
    let workspace = WorkspaceId::new();
    let viewer = standing(DocumentId::new(), FactId([7; 32]), false);
    let mut tab = open_under(workspace, &viewer);
    tab.settle();
    let joins = tab.joins();
    // Asked before the notice arrived.
    let older = tab.question_outstanding();
    tab.told_to_rejoin();
    tab.turns(1);
    // Answered as the Store stood before the notice.
    older.send(stated(viewer)).unwrap();
    tab.turns(2);
    assert!(
        tab.asked() || tab.joins() == joins,
        "the answer to a question asked before the notice released the room: \
         joins {} -> {}, asked again: {}",
        joins,
        tab.joins(),
        tab.asked()
    );
}

/// `follow` documents that a notice is followed only
/// once "the Store's answer" says the member still reads. A probe that did not
/// answer says nothing, yet it undefers the workspace and the room rejoins.
#[test]
fn an_unanswered_question_does_not_rejoin_a_notified_room() {
    let workspace = WorkspaceId::new();
    let viewer = standing(DocumentId::new(), FactId([7; 32]), false);
    let mut tab = open_under(workspace, &viewer);
    tab.settle();
    let joins = tab.joins();
    tab.told_to_rejoin();
    tab.answer_the_question(Err(Error::new(Code::Internal, "the store did not answer")));
    tab.turns(1);
    assert_eq!(
        tab.joins(),
        joins,
        "a room told to rejoin rejoined on a failed answer, before the Store said \
         this member still reads"
    );
}

/// A notice and a reconnect arriving in the same drain: no
/// join while the question is open, in that turn or any after.
#[test]
fn a_notice_with_a_reconnect_does_not_join_while_the_question_is_open() {
    let workspace = WorkspaceId::new();
    let viewer = standing(DocumentId::new(), FactId([7; 32]), false);
    let mut tab = open_under(workspace, &viewer);
    tab.settle();
    let joins = tab.joins();
    let room = tab.window.doc_sessions[&tab.id].room().to_owned();
    tab.link.push(koru_api_client::Event::RoomProblem {
        room,
        code: loro_protocol::RoomErrorCode::RejoinSuggested,
        message: "room read authority changed; join again".into(),
    });
    tab.link.drops_and_returns();
    tab.turns(1);
    let answer = tab.question_outstanding();
    tab.turns(1);
    tab.window.standings.get_mut(&workspace).unwrap().next_probe = None;
    tab.link.drops_and_returns();
    tab.turns(4);
    assert_eq!(tab.joins(), joins, "joined while the question was open");
    answer.send(removed()).unwrap();
    tab.turns(4);
    assert!(matches!(
        tab.window.shared().unwrap().state,
        SharedState::Refused { .. }
    ));
    tab.link.drops_and_returns();
    tab.turns(4);
    assert_eq!(tab.joins(), joins, "a removed member joined");
}

/// A demoted Editor with nothing unsent rejoins on a new socket, once the
/// Store has answered that it still reads: once, naming the replica, and the
/// join carries no branch authority.
#[test]
fn a_demoted_editors_follow_join_carries_no_authority() {
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let mut tab = open_under(
        workspace,
        &with_basis(standing(governance, genesis, true), workspace),
    );
    tab.settle_writer();
    tab.settle();
    tab.told_to_rejoin();
    tab.answer_the_question(stated(standing(governance, genesis, false)));
    assert_eq!(tab.window.shared().unwrap().state, SharedState::ReadOnly);
    assert!(!tab.window.doc_sessions[&tab.id].is_stranded());
    let joins = tab.joins();
    tab.link.drops_and_returns();
    tab.turns(2);
    assert_eq!(tab.joins(), joins, "joined before the Store was asked");
    tab.answer_the_question(stated(standing(governance, genesis, false)));
    tab.turns(5);
    assert_eq!(tab.joins(), joins + 1);
    assert!(tab.last_join_names_the_replica());
    assert!(
        tab.link.join_auth().last().unwrap().is_empty(),
        "a held reader's rejoin carried branch authority"
    );
}

/// A Viewer whose rejoin is refused (not a member on this
/// device) stops, is asked about once, and nothing joins or asks again.
#[test]
fn a_viewers_refused_rejoin_asks_once_and_stops() {
    let workspace = WorkspaceId::new();
    let viewer = standing(DocumentId::new(), FactId([7; 32]), false);
    let mut tab = open_under(workspace, &viewer);
    tab.settle();
    let before = tab.joins();
    tab.link.drops_and_returns();
    // One turn drains the reconnect and the next asks the Store; once it
    // answers that this member reads, the room rejoins the new socket.
    tab.turns(2);
    tab.answer_started(stated(viewer.clone()));
    tab.turns(1);
    let joins = tab.joins();
    assert_eq!(joins, before + 1, "the rejoin to be refused never went out");
    let room = tab.window.doc_sessions[&tab.id].room().to_owned();
    tab.link.push(koru_api_client::Event::JoinRefused {
        room,
        code: loro_protocol::protocol::JoinErrorCode::AppError,
        app_code: Some("forbidden".into()),
        message: "not a member".into(),
    });
    tab.turns(1);
    assert!(tab.window.doc_sessions[&tab.id].stopped().is_some());
    tab.answer_the_question(removed());
    assert!(matches!(
        tab.window.shared().unwrap().state,
        SharedState::Refused { .. }
    ));
    for _ in 0..5 {
        tab.link.drops_and_returns();
        tab.turns(1);
        assert!(!tab.asked(), "one stop asked the Store more than once");
    }
    assert_eq!(tab.joins(), joins, "a refused room joined again");
}

/// After a restore swaps in the Store's copy for a demoted
/// Editor's stranded work, `swap_in` rejoins at the copy, but
/// `accept_restored` left `rejoin` owed, so `follow` joins a second time on
/// the next turn. Bounded, but a third join of the same room.
#[test]
fn a_restored_held_replica_joins_once() {
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let mut tab = open_under(
        workspace,
        &with_basis(standing(governance, genesis, true), workspace),
    );
    tab.settle_writer();
    tab.settle();
    let before = WorkspaceDoc::from_snapshot(&tab.window.ws.export_snapshot().unwrap()).unwrap();
    tab.told_to_rejoin();
    tab.type_line("unsent before the demotion").unwrap();
    tab.answer_the_question(stated(standing(governance, genesis, false)));
    assert!(tab.window.doc_sessions[&tab.id].is_stranded());
    let (restored, answer) = mpsc::channel();
    tab.window.restores.push(Restore {
        document: Some(tab.id),
        workspace,
        release: false,
        answer,
        copy: None,
    });
    preserved_and_held(
        tab.window.doc_sessions.get_mut(&tab.id).unwrap(),
        &tab.window.ws,
    );
    let joins = tab.joins();
    let mut copy = before;
    copy.set_read_only(true);
    restored.send(Some(Restored::Document(copy))).unwrap();
    tab.turns(4);
    assert!(!tab.window.doc_sessions[&tab.id].is_stranded());
    assert_eq!(
        tab.joins(),
        joins + 1,
        "the restored replica joined its room more than once"
    );
}

// ------------------------------------- asking the Store: spacing and the seam

/// **A member removed while the socket was down ends in the access-loss
/// state after the reconnect, and its room never joins.** No notice could
/// reach it; the new socket is the question, and the answer is the removal.
#[test]
fn a_member_removed_while_disconnected_ends_refused_and_never_joins() {
    let workspace = WorkspaceId::new();
    let mut tab = open_under(
        workspace,
        &standing(DocumentId::new(), FactId([7; 32]), false),
    );
    tab.settle();
    let joins = tab.joins();
    tab.link.drops_and_returns();
    tab.turns(2);
    tab.answer_started(removed());
    assert!(matches!(
        tab.window.shared().unwrap().state,
        SharedState::Refused { ended: true, .. }
    ));
    assert!(!tab.window.may_edit_quietly(tab.id));
    assert!(tab.window.ws.is_read_only());
    tab.turns(3);
    tab.link.drops_and_returns();
    tab.turns(3);
    assert_eq!(tab.joins(), joins, "a member removed while away joined");
}

/// **A failed answer is retried, and the retry settles the notice.** The room
/// told to rejoin stays deferred through the failure, the bounded retry is
/// scheduled, and when it runs (here at once, as if its second had passed)
/// and the Store answers, the Viewer follows again.
#[test]
fn a_failed_answer_is_retried_and_the_retry_settles_the_notice() {
    let workspace = WorkspaceId::new();
    let viewer = standing(DocumentId::new(), FactId([7; 32]), false);
    let mut tab = open_under(workspace, &viewer);
    tab.settle();
    let joins = tab.joins();
    tab.told_to_rejoin();
    tab.answer_the_question(Err(Error::new(
        Code::StoreUnreachable,
        "the store did not answer",
    )));
    let retry = tab.window.standings[&workspace].next_probe;
    assert!(
        retry.is_some_and(|at| at > Instant::now()),
        "a failed answer scheduled no retry"
    );
    assert_eq!(tab.joins(), joins);
    tab.window.standings.get_mut(&workspace).unwrap().next_probe = Some(Instant::now());
    tab.turns(1);
    assert_eq!(tab.asked_so_far(), 2, "the retry was not started");
    tab.answer_started(stated(viewer));
    tab.turns(1);
    assert_eq!(
        tab.joins(),
        joins + 1,
        "the retry's answer released nothing"
    );
}

/// **The turn itself starts the probe and applies its reply.** No probe is
/// installed by the test: `tick_standing` starts the one the notice made
/// due, on its own thread, through the probe function; the reply it maps is
/// what changes the standing.
#[test]
fn a_due_probe_is_started_by_the_turn_and_its_reply_applied() {
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let mut tab = open_under(workspace, &standing(governance, genesis, false));
    tab.settle();
    assert_eq!(tab.asked_so_far(), 0);
    tab.told_to_rejoin();
    tab.turns(1);
    assert_eq!(tab.asked_so_far(), 1, "the due probe was not started");
    tab.answer_started(stated(with_basis(
        standing(governance, genesis, true),
        workspace,
    )));
    assert_eq!(
        tab.window.shared().unwrap(),
        &Shared {
            role: MemberRole::Editor,
            state: SharedState::Writable,
        }
    );
}

/// **A repeating notice is asked about at most once per spacing.** A Store
/// that answered every join with another notice would otherwise be probed on
/// every turn: the first notice asks at once, the ones that follow within
/// the spacing wait for it.
#[test]
fn a_repeating_notice_does_not_probe_on_every_turn() {
    let workspace = WorkspaceId::new();
    let viewer = standing(DocumentId::new(), FactId([7; 32]), false);
    let mut tab = open_under(workspace, &viewer);
    tab.settle();
    tab.told_to_rejoin();
    tab.turns(1);
    tab.answer_started(stated(viewer));
    assert_eq!(tab.asked_so_far(), 1);
    for _ in 0..20 {
        tab.told_to_rejoin();
        tab.turns(1);
    }
    assert_eq!(
        tab.asked_so_far(),
        1,
        "a notice within the spacing started another probe"
    );
    let due = tab.window.standings[&workspace].next_probe;
    assert!(
        due.is_some_and(|at| at > Instant::now()),
        "the notices were not asked about at all"
    );
}

/// **A Viewer's freshly opened document does not join its room again.** The
/// open joined it; configuring a held replica's branch owes no rejoin.
#[test]
fn a_viewers_opened_document_is_not_joined_twice() {
    let mut tab = open_under(
        WorkspaceId::new(),
        &standing(DocumentId::new(), FactId([7; 32]), false),
    );
    tab.settle();
    assert_eq!(tab.joins(), 0, "the opened Viewer's room joined again");
}

/// **A Viewer's tags and task lists keep following after a reconnect.** The
/// system document's held room rejoins under the same rule as a document's:
/// not before the Store is asked, once after it answers that the member
/// still reads.
#[test]
fn a_viewers_system_room_rejoins_after_a_reconnect_once_the_store_answers() {
    let workspace = WorkspaceId::new();
    let home = koru_core::WorkspaceId::from_uuid(workspace.as_uuid());
    let (mut manifest_session, _) =
        store::StoreSession::for_system_test(workspace, DocumentId::new());
    manifest_session.set_read_only();
    let mut manifest = Manifest::create(workspace, "list", Timestamp::from_millis(1)).unwrap();
    let system = DocumentId::new();
    manifest
        .add_document(system, "System", koru_core::explore::KIND_SYSTEM, None)
        .unwrap();
    let client = manifest_session.client().clone();
    let mut window = Workspace::new(WorkspaceDoc::create(home, "window").unwrap());
    window.current = Some(home);
    window.manifest = Some(manifest);
    window.manifest_session = Some(manifest_session);
    let questions = Questions::default();
    window.probe_for_tests = Some(questions.prober());
    let viewer = standing(DocumentId::new(), FactId([7; 32]), false);
    window.record_standing(
        workspace,
        Some(Shared {
            role: viewer.role,
            state: SharedState::ReadOnly,
        }),
        Some(&viewer),
        &client,
    );
    let store = std::sync::Arc::new(
        crate::system::tests::FakeStore::new([(
            explore::koru_document(system),
            koru_core::SystemDoc::create().unwrap(),
        )])
        .reading_in(workspace),
    );
    window.system_store_for_tests = Some(store.clone());
    let until = Instant::now() + Duration::from_secs(5);
    while !window.ensure_system(false) {
        assert!(Instant::now() < until, "fake system open did not finish");
        std::thread::yield_now();
    }
    // A turn of the parts that service the system room: the shared rules
    // and the system's own publish and drain.
    let turn = |window: &mut Workspace| {
        window.tick_shared();
        window.system.as_mut().unwrap().tick();
    };
    for _ in 0..3 {
        turn(&mut window);
    }
    let link = store.link(explore::koru_document(system));
    let joins = link.joins().len();
    assert_eq!(joins, 0, "the opened system room joined again");
    link.drops_and_returns();
    turn(&mut window);
    turn(&mut window);
    assert_eq!(
        link.joins().len(),
        joins,
        "joined before the Store was asked"
    );
    questions.answer(stated(viewer));
    let until = Instant::now() + Duration::from_secs(5);
    while window.standings[&workspace].probe.is_some() {
        assert!(Instant::now() < until, "the answer was never collected");
        turn(&mut window);
        std::thread::yield_now();
    }
    turn(&mut window);
    turn(&mut window);
    assert_eq!(
        link.joins().len(),
        joins + 1,
        "a Viewer's system room did not rejoin the new socket"
    );
}

/// **An answer to a question asked before a notice asks again**, and the
/// answer to that later question is what lets the room follow.
#[test]
fn an_answer_to_an_older_question_asks_again_and_the_newer_answer_settles() {
    let workspace = WorkspaceId::new();
    let viewer = standing(DocumentId::new(), FactId([7; 32]), false);
    let mut tab = open_under(workspace, &viewer);
    tab.settle();
    let joins = tab.joins();
    let older = tab.question_outstanding();
    tab.told_to_rejoin();
    tab.turns(1);
    older.send(stated(viewer.clone())).unwrap();
    tab.turns(1);
    assert!(
        tab.asked(),
        "an answer asked before the notice did not ask again"
    );
    assert_eq!(tab.joins(), joins);
    if tab.window.standings[&workspace].probe.is_none() {
        tab.window.standings.get_mut(&workspace).unwrap().next_probe = Some(Instant::now());
        tab.turns(1);
    }
    tab.answer_started(stated(viewer));
    tab.turns(1);
    assert_eq!(tab.joins(), joins + 1, "the newer answer released nothing");
}

// ------------------------------- held and released, and a long outage

impl OpenTab {
    /// Joins that carried branch authority: a writer's.
    fn authorised_joins(&self) -> usize {
        self.link
            .join_auth()
            .iter()
            .filter(|auth| !auth.is_empty())
            .count()
    }

    /// The Store's answer to a question the test starts now, numbered as
    /// `start_probe` numbers it, collected by the next turn. No notice is
    /// involved unless the test opened one.
    fn answer_now(&mut self, reply: ProbeReply) {
        let send = self.question_outstanding();
        send.send(reply).unwrap();
        self.window.tick();
    }

    fn unconfirmed() -> ProbeReply {
        Err(Error::new(Code::Forbidden, "vouching is not current"))
    }
}

/// A Viewer is told to rejoin, and the
/// Store keeps failing to answer. A failed answer settles nothing, so the
/// room stays deferred and unfollowed. Something must keep asking while the
/// notice is open, or the document stops following for good with nothing
/// shown: the room is not joined, so no later notice can arrive.
#[test]
fn a_held_reader_keeps_asking_while_its_notice_is_open() {
    let workspace = WorkspaceId::new();
    let viewer = standing(DocumentId::new(), FactId([7; 32]), false);
    let mut tab = open_under(workspace, &viewer);
    tab.settle();
    let joins = tab.joins();
    tab.told_to_rejoin();
    for failed in 0..8 {
        tab.window.notice_stopped_rooms();
        let standing = &tab.window.standings[&workspace];
        assert!(
            standing.probe.is_some() || standing.next_probe.is_some(),
            "after {failed} failed answers nothing asks the Store again; the notice \
             is open: {}, the room is deferred and has not rejoined (joins {} -> {})",
            standing.notice.is_some(),
            joins,
            tab.joins()
        );
        // As if the retry's wait had passed.
        if standing.probe.is_none() {
            tab.window.standings.get_mut(&workspace).unwrap().next_probe = Some(Instant::now());
            tab.turns(1);
        }
        tab.answer_started(Err(Error::new(
            Code::StoreUnreachable,
            "the store did not answer",
        )));
        assert_eq!(tab.joins(), joins, "joined on a failed answer");
    }
}

/// An Editor held while its standing is
/// unconfirmed and let go again, three times: each release owes one rejoin,
/// carrying the branch's authority, and nothing joins on the turns between.
#[test]
fn a_writer_held_and_released_rejoins_with_authority_once_per_release() {
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let editor = with_basis(standing(governance, genesis, true), workspace);
    let mut tab = open_under(workspace, &editor);
    tab.settle_writer();
    tab.settle();
    let authorised = tab.authorised_joins();
    let joins = tab.joins();
    assert_eq!(
        authorised, 1,
        "the writer's first publish joined with authority"
    );
    for round in 1..=3usize {
        tab.answer_now(OpenTab::unconfirmed());
        assert!(matches!(
            tab.window.shared().unwrap().state,
            SharedState::Unconfirmed { .. }
        ));
        assert!(tab.window.doc_sessions[&tab.id].is_held());
        tab.turns(3);
        assert_eq!(tab.joins(), joins + round - 1, "a held writer joined");
        tab.answer_now(stated(editor.clone()));
        assert_eq!(tab.window.shared().unwrap().state, SharedState::Writable);
        tab.turns(5);
        assert_eq!(
            tab.joins(),
            joins + round,
            "round {round}: a release did not rejoin exactly once"
        );
        assert_eq!(tab.authorised_joins(), authorised + round);
        let line = format!("written after release {round}");
        tab.type_line(&line).unwrap();
        tab.turns(1);
        assert!(
            tab.sent_reaches(&line),
            "round {round}: the writer did not send"
        );
        assert_eq!(tab.joins(), joins + round, "typing joined again");
    }
}

/// `release` on a room that is not held (as a recovery's turns
/// call it) owes nothing: no join on any turn.
#[test]
fn releasing_a_room_that_is_not_held_never_joins() {
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let mut tab = open_under(
        workspace,
        &with_basis(standing(governance, genesis, true), workspace),
    );
    tab.settle_writer();
    tab.settle();
    let joins = tab.joins();
    for _ in 0..10 {
        tab.window.doc_sessions.get_mut(&tab.id).unwrap().release();
        tab.turns(1);
    }
    assert_eq!(tab.joins(), joins, "a release of an unheld room joined");
    tab.type_line("still writes").unwrap();
    tab.turns(1);
    assert!(tab.sent_reaches("still writes"));
    assert_eq!(tab.joins(), joins);
}

/// A Viewer promoted while the document is
/// open: the restored replica is joined at the copy without authority, the
/// release owes the writer's rejoin, the publish waits for the new branch to
/// be registered, then joins with its authority exactly once and sends.
#[test]
fn a_promoted_viewer_joins_with_its_new_branch_once_it_is_registered() {
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let mut tab = open_under(workspace, &standing(governance, genesis, false));
    tab.settle();
    tab.told_to_rejoin();
    tab.answer_the_question(stated(with_basis(
        standing(governance, genesis, true),
        workspace,
    )));
    assert_eq!(tab.window.shared().unwrap().state, SharedState::Writable);
    let copy = WorkspaceDoc::from_snapshot(&tab.window.ws.export_snapshot().unwrap()).unwrap();
    let (restored, answer) = mpsc::channel();
    tab.window.restores.push(Restore {
        document: Some(tab.id),
        workspace,
        release: true,
        answer,
        copy: None,
    });
    preserved_and_held(
        tab.window.doc_sessions.get_mut(&tab.id).unwrap(),
        &tab.window.ws,
    );
    let joins = tab.joins();
    let mut copy = copy;
    copy.set_read_only(true);
    restored.send(Some(Restored::Document(copy))).unwrap();
    tab.turns(1);
    assert!(!tab.window.doc_sessions[&tab.id].is_held());
    assert_eq!(
        tab.joins(),
        joins + 1,
        "the restored copy was not joined once"
    );
    assert_eq!(tab.authorised_joins(), 0);
    // Not registered yet: nothing joins, however many turns pass.
    tab.type_line("the promoted member writes").unwrap();
    tab.turns(5);
    assert_eq!(
        tab.joins(),
        joins + 1,
        "joined before the branch was registered"
    );
    assert!(tab.window.doc_sessions[&tab.id].owes(&tab.window.ws));
    // The handshake registers the new branch.
    let session = tab.window.doc_sessions.get_mut(&tab.id).unwrap();
    let branch = session.pending_registration().unwrap().branch_id;
    session.inject_pending_handshake_reply(LocalPendingProbeReply {
        sharing: None,
        branches: vec![koru_store_core::local_pending::LocalPendingBranchState {
            branch_id: branch,
            status: koru_store_core::local_pending::LocalPendingStatus::Pending,
        }],
        refusal: None,
    });
    tab.turns(5);
    assert_eq!(
        tab.joins(),
        joins + 2,
        "the registered writer did not join once"
    );
    assert_eq!(
        tab.authorised_joins(),
        1,
        "the writer's join carried no authority"
    );
    assert!(tab.sent_reaches("the promoted member writes"));
}

/// An Editor
/// removed while the socket was down. The Store answers a writer's join
/// (`no_longer_a_member` on the authority) by serving the person's own copy,
/// with no refusal, so a writer that rejoined at once stayed writable over a
/// room that stopped receiving, until the person typed and was refused. The
/// new socket is a question for a writer too: nothing joins before the Store
/// is asked, and what the person types meanwhile waits for the answer. When
/// the answer is that this member still writes, the room joins once with its
/// branch's authority and the typing goes out.
#[test]
fn a_writer_reconnected_does_not_join_before_the_store_is_asked() {
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let editor = with_basis(standing(governance, genesis, true), workspace);
    let mut tab = open_under(workspace, &editor);
    tab.settle_writer();
    tab.settle();
    let joins = tab.joins();
    let authorised = tab.authorised_joins();
    tab.link.drops_and_returns();
    tab.turns(2);
    assert!(
        tab.joins() == joins && tab.asked(),
        "a writer's room joined the new socket before anything asked the Store: \
         joins {} -> {}, asked: {}",
        joins,
        tab.joins(),
        tab.asked()
    );
    tab.type_line("typed after the reconnect").unwrap();
    tab.turns(2);
    assert_eq!(tab.joins(), joins, "joined before the answer");
    assert!(
        !tab.sent_reaches("typed after the reconnect"),
        "sent before the Store said this member still writes"
    );
    tab.answer_the_question(stated(editor));
    tab.turns(2);
    assert_eq!(tab.joins(), joins + 1, "the writer did not rejoin once");
    assert_eq!(tab.authorised_joins(), authorised + 1);
    assert!(tab.last_join_names_the_replica());
    assert!(
        tab.sent_reaches("typed after the reconnect"),
        "the typing held for the answer was not sent"
    );
}

/// **A writer removed while the socket was down is told on the reconnect,
/// not when they next type.** The answer to the reconnect's question is the
/// removal: the window turns to the access-loss state, read-only, and the
/// room never joins; what was typed before the answer stays on the device,
/// unsent.
#[test]
fn a_writer_removed_while_disconnected_is_told_on_the_reconnect() {
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let mut tab = open_under(
        workspace,
        &with_basis(standing(governance, genesis, true), workspace),
    );
    tab.settle_writer();
    tab.settle();
    let joins = tab.joins();
    tab.link.drops_and_returns();
    tab.turns(2);
    tab.type_line("typed before the answer").unwrap();
    tab.turns(1);
    tab.answer_the_question(removed());
    assert!(
        matches!(
            tab.window.shared().unwrap().state,
            SharedState::Refused { ended: true, .. }
        ),
        "the removal was not taken in: {:?}",
        tab.window.shared().unwrap().state
    );
    assert!(!tab.window.may_edit_quietly(tab.id));
    assert!(tab.window.ws.is_read_only());
    tab.turns(3);
    assert_eq!(tab.joins(), joins, "a removed writer's room joined");
    assert!(!tab.sent_reaches("typed before the answer"));
    assert!(tab.shows("typed before the answer"), "the typing was lost");
}

/// **A tab opened while a notice waits for its answer waits with the
/// others.** It used to open writable and send at once, before the Store had
/// said the notice was not a removal or a demotion. It opens deferred: what
/// is typed in it waits, and the answer lets it go with the rest.
#[test]
fn a_tab_opened_while_a_notice_is_open_waits_for_the_answer() {
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let editor = with_basis(standing(governance, genesis, true), workspace);
    let mut tab = open_under(workspace, &editor);
    tab.settle_writer();
    tab.settle();
    tab.told_to_rejoin();
    tab.turns(1);
    assert!(tab.window.standings[&workspace].notice.is_some());
    // A second document, opened now as `open_document_in` opens one.
    let home = koru_core::WorkspaceId::from_uuid(workspace.as_uuid());
    let document = DocumentId::new();
    let id = explore::koru_document(document);
    let (mut session, link) = store::StoreSession::for_system_test(workspace, document);
    let client = session.client().clone();
    let opened = tab.window.open_as(workspace, &client);
    assert!(
        matches!(opened, OpenAs::Deferred),
        "a tab opened while a notice is open was not deferred"
    );
    session.set_deferred(true);
    tab.window.configure_opened_session(&mut session);
    let branch = session.pending_registration().unwrap().branch_id;
    session.inject_pending_handshake_reply(LocalPendingProbeReply {
        sharing: None,
        branches: vec![koru_store_core::local_pending::LocalPendingBranchState {
            branch_id: branch,
            status: koru_store_core::local_pending::LocalPendingStatus::Pending,
        }],
        refusal: None,
    });
    let first = std::mem::replace(
        &mut tab.window.ws,
        WorkspaceDoc::create(home, "second page").unwrap(),
    );
    tab.window.others.insert(tab.id, first);
    tab.window.active = Some(id);
    tab.window.doc_sessions.insert(id, session);
    tab.window
        .ws
        .insert(
            koru_core::schema::Parent::Root,
            koru_core::Node::paragraph("typed in the new tab").unwrap(),
        )
        .unwrap();
    let reaches = |link: &store::link::fake::FakeLink| {
        let mut received = WorkspaceDoc::create(koru_core::WorkspaceId::new(), "received").unwrap();
        received.import_frames(&link.sent()).unwrap();
        received.walk().unwrap().into_iter().any(|(id, _)| {
            received.read(id).unwrap().content.as_text() == Some("typed in the new tab")
        })
    };
    tab.turns(3);
    assert!(
        !reaches(&link),
        "the new tab sent before the Store answered the notice"
    );
    tab.answer_the_question(stated(editor));
    tab.turns(2);
    assert!(reaches(&link), "the answer did not let the new tab send");
}

/// **Notices faster than a round trip do not keep a writer's typing
/// unsent.** Each notice used to move the question past the one in flight,
/// so an answer never settled anything while notices kept coming. An answer
/// asked after the oldest open notice, saying this member still writes,
/// lets the typing go; the newer notice stays open and is asked about.
#[test]
fn notices_faster_than_an_answer_do_not_keep_a_writers_typing_unsent() {
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let editor = with_basis(standing(governance, genesis, true), workspace);
    let mut tab = open_under(workspace, &editor);
    tab.settle_writer();
    tab.settle();
    tab.told_to_rejoin();
    tab.type_line("typed while notices keep coming").unwrap();
    for round in 0..4 {
        if tab.window.standings[&workspace].probe.is_none() {
            tab.window.standings.get_mut(&workspace).unwrap().next_probe = Some(Instant::now());
            tab.turns(1);
        }
        assert!(
            tab.window.standings[&workspace].probe.is_some(),
            "round {round}: nothing asked the Store"
        );
        // The next notice arrives before this question's answer.
        tab.told_to_rejoin();
        tab.turns(1);
        tab.answer_started(stated(editor.clone()));
        tab.turns(1);
    }
    assert!(
        tab.sent_reaches("typed while notices keep coming"),
        "notices faster than an answer kept the typing unsent"
    );
    assert!(
        tab.window.standings[&workspace].notice.is_some(),
        "the newest notice was dropped instead of asked about"
    );
}

/// A writer told to rejoin while an older question is in
/// flight is deferred until a newer answer; when that newer question fails,
/// the writer is let go and what it typed meanwhile is sent, not stuck.
#[test]
fn a_deferred_writer_is_let_go_when_the_newer_question_fails() {
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let editor = with_basis(standing(governance, genesis, true), workspace);
    let mut tab = open_under(workspace, &editor);
    tab.settle_writer();
    tab.settle();
    let older = tab.question_outstanding();
    tab.told_to_rejoin();
    tab.turns(1);
    tab.type_line("typed while deferred").unwrap();
    older.send(stated(editor.clone())).unwrap();
    tab.turns(2);
    assert!(
        !tab.sent_reaches("typed while deferred"),
        "an older answer let the writer send (the author's stated cost says it waits)"
    );
    assert!(tab.window.doc_sessions[&tab.id].owes(&tab.window.ws));
    tab.answer_the_question(Err(Error::new(Code::StoreUnreachable, "no answer")));
    tab.turns(2);
    assert!(
        tab.sent_reaches("typed while deferred"),
        "a writer stayed deferred after the newer question failed"
    );
}

/// **After a long outage the Store's answer still settles the notice.** A
/// Viewer told to rejoin, and the Store failing to answer through every
/// bounded retry and beyond: the window keeps asking at the unconfirmed
/// pace, and when the Store answers, the Viewer follows again; when it
/// answers that the member was removed, the workspace turns Refused and
/// nothing joins.
#[test]
fn after_a_long_outage_the_stores_answer_settles_the_notice() {
    for answer_removed in [false, true] {
        let workspace = WorkspaceId::new();
        let viewer = standing(DocumentId::new(), FactId([7; 32]), false);
        let mut tab = open_under(workspace, &viewer);
        tab.settle();
        let joins = tab.joins();
        tab.told_to_rejoin();
        tab.turns(1);
        for _ in 0..PROBE_RETRIES + 2 {
            tab.answer_started(Err(Error::new(
                Code::StoreUnreachable,
                "the store did not answer",
            )));
            let next = tab.window.standings[&workspace].next_probe;
            assert!(next.is_some(), "the window stopped asking");
            tab.window.standings.get_mut(&workspace).unwrap().next_probe = Some(Instant::now());
            tab.turns(1);
        }
        let paced = tab.window.standings[&workspace].last_probe;
        assert!(paced.is_some());
        if answer_removed {
            tab.answer_started(removed());
            tab.turns(2);
            assert!(matches!(
                tab.window.shared().unwrap().state,
                SharedState::Refused { .. }
            ));
            assert_eq!(tab.joins(), joins, "a removed member joined");
        } else {
            tab.answer_started(stated(viewer));
            tab.turns(1);
            assert_eq!(tab.joins(), joins + 1, "the Viewer did not follow again");
            assert!(tab.window.ws.is_read_only());
        }
    }
}

/// **The unconfirmed pace, not every turn.** Once the bounded retries are
/// spent, the next question waits [`UNCONFIRMED_EVERY`].
#[test]
fn a_held_reader_past_its_retries_is_asked_at_the_unconfirmed_pace() {
    let workspace = WorkspaceId::new();
    let viewer = standing(DocumentId::new(), FactId([7; 32]), false);
    let mut tab = open_under(workspace, &viewer);
    tab.settle();
    tab.told_to_rejoin();
    tab.turns(1);
    for _ in 0..=PROBE_RETRIES {
        tab.answer_started(Err(Error::new(
            Code::StoreUnreachable,
            "the store did not answer",
        )));
        if tab.window.standings[&workspace].retries > PROBE_RETRIES {
            break;
        }
        tab.window.standings.get_mut(&workspace).unwrap().next_probe = Some(Instant::now());
        tab.turns(1);
    }
    let due = tab.window.standings[&workspace].next_probe.unwrap();
    let wait = due.saturating_duration_since(Instant::now());
    assert!(
        wait > UNCONFIRMED_EVERY - Duration::from_secs(2) && wait <= UNCONFIRMED_EVERY,
        "past its retries the next question is due in {wait:?}"
    );
    let asked = tab.asked_so_far();
    tab.turns(10);
    assert_eq!(
        tab.asked_so_far(),
        asked,
        "asked again before the pace allows"
    );
}

// --------------------------------------------- review W14: reconnect attacks

impl OpenTab {
    /// Start the question the window has scheduled, now, on the real probe
    /// thread, as if its spacing had passed.
    fn start_scheduled_question(&mut self) {
        if self.window.standings[&self.workspace].probe.is_none() {
            self.window
                .standings
                .get_mut(&self.workspace)
                .unwrap()
                .next_probe = Some(Instant::now());
            self.turns(1);
        }
        assert!(
            self.window.standings[&self.workspace].probe.is_some(),
            "nothing asked the Store"
        );
    }

    /// The batch id the fake link gave the last update it was handed.
    fn last_batch(&self) -> loro_protocol::BatchId {
        loro_protocol::BatchId((self.link.sent().len() as u64).to_le_bytes())
    }
}

/// Two reconnects in quick succession, the member removed while the socket
/// was down the second time. One Editor tab, a reconnect whose question is
/// started, then a second reconnect before that question is answered.
fn writer_reconnected_twice() -> (OpenTab, SharedStanding, usize) {
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let editor = with_basis(standing(governance, genesis, true), workspace);
    let mut tab = open_under(workspace, &editor);
    tab.settle_writer();
    tab.settle();
    let joins = tab.joins();
    tab.link.drops_and_returns();
    tab.turns(2);
    tab.start_scheduled_question();
    let first = tab.asked_so_far();
    tab.type_line("typed between the reconnects").unwrap();
    // The socket drops again; the membership may end now.
    tab.link.drops_and_returns();
    tab.turns(2);
    assert_eq!(tab.asked_so_far(), first, "the first question is still out");
    (tab, editor, joins)
}

/// REVIEW W14 (claims 1 and 3). The first reconnect's question is answered
/// "still writes" after the second reconnect: it was asked before the second
/// one, so it cannot say whether the membership ended while the socket was
/// down again. `oldest_notice` lets it release the writer anyway: the room
/// joins and the typing is sent before the Store answers any question asked
/// after the second reconnect.
#[test]
fn w14_two_quick_reconnects_do_not_send_before_the_second_is_answered() {
    let (mut tab, editor, joins) = writer_reconnected_twice();
    tab.answer_started(stated(editor));
    tab.turns(2);
    assert!(
        tab.joins() == joins && !tab.sent_reaches("typed between the reconnects"),
        "an answer asked before the second reconnect let the writer join and send: \
         joins {} -> {}, sent: {}",
        joins,
        tab.joins(),
        tab.sent_reaches("typed between the reconnects")
    );
}

/// REVIEW W14 (claim 3, what follows the early release). The typing sent on
/// the older answer is refused by the Store (the member was removed during
/// the second gap), and the newer question then answers the removal. The
/// window must end in the access-loss state with the typing still on the
/// device, owed, not lost.
#[test]
fn w14_typing_released_early_and_refused_is_kept_and_the_removal_shown() {
    let (mut tab, editor, _) = writer_reconnected_twice();
    tab.answer_started(stated(editor));
    tab.turns(2);
    if tab.sent_reaches("typed between the reconnects") {
        let batch = tab.last_batch();
        tab.link
            .acks(batch, loro_protocol::UpdateStatusCode::PermissionDenied);
        tab.turns(1);
    }
    tab.start_scheduled_question();
    tab.answer_started(removed());
    tab.turns(2);
    assert!(
        matches!(
            tab.window.shared().unwrap().state,
            SharedState::Refused { ended: true, .. }
        ),
        "the removal was not taken in: {:?}",
        tab.window.shared().unwrap().state
    );
    assert!(!tab.window.may_edit_quietly(tab.id));
    assert!(tab.window.ws.is_read_only());
    assert!(
        tab.shows("typed between the reconnects"),
        "the typing was lost"
    );
    assert!(
        tab.window.doc_sessions[&tab.id].owes(&tab.window.ws),
        "the refused typing is no longer reported as unsent"
    );
}

/// REVIEW W14 (claim 1). A writer's reconnect whose question fails: the
/// writable workspace's rooms are let go on a failure, so the room joins and
/// the typing is sent without any answer about the reconnect (by design since
/// the previous round; a removed writer is then served its own copy and is
/// told only by the retry's answer or by a refusal when it types).
#[test]
fn w14_a_failed_answer_to_a_writers_reconnect_does_not_send() {
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let editor = with_basis(standing(governance, genesis, true), workspace);
    let mut tab = open_under(workspace, &editor);
    tab.settle_writer();
    tab.settle();
    let joins = tab.joins();
    tab.link.drops_and_returns();
    tab.turns(2);
    tab.type_line("typed after the reconnect").unwrap();
    tab.start_scheduled_question();
    tab.answer_started(Err(Error::new(Code::StoreUnreachable, "no answer")));
    tab.turns(2);
    assert!(
        tab.joins() == joins && !tab.sent_reaches("typed after the reconnect"),
        "a failed answer let the writer join and send: joins {} -> {}",
        joins,
        tab.joins()
    );
    // The question stays open and is asked again.
    assert!(tab.asked());
}

/// REVIEW W14 (claim 1, released path). A private workspace's reconnect asks
/// nothing: no probe, no deferral; the room rejoins on the next publish and
/// what was typed is sent, exactly as before.
#[test]
fn w14_a_private_workspaces_reconnect_asks_nothing_and_sends() {
    let workspace = WorkspaceId::new();
    let document = DocumentId::new();
    let id = explore::koru_document(document);
    let home = koru_core::WorkspaceId::from_uuid(workspace.as_uuid());
    let (mut session, link) = store::StoreSession::for_system_test(workspace, document);
    let client = session.client().clone();
    let mut window = Workspace::new(WorkspaceDoc::create(home, "private page").unwrap());
    window.current = Some(home);
    let questions = Questions::default();
    window.probe_for_tests = Some(questions.prober());
    window.record_standing(workspace, None, None, &client);
    assert!(matches!(
        window.open_as(workspace, &client),
        OpenAs::Writable
    ));
    window.configure_opened_session(&mut session);
    assert!(session.pending_registration().is_none());
    window.active = Some(id);
    window.doc_sessions.insert(id, session);
    let sends = |link: &store::link::fake::FakeLink, text: &str| {
        let mut received = WorkspaceDoc::create(koru_core::WorkspaceId::new(), "r").unwrap();
        received.import_frames(&link.sent()).unwrap();
        received
            .walk()
            .unwrap()
            .into_iter()
            .any(|(id, _)| received.read(id).unwrap().content.as_text() == Some(text))
    };
    window
        .ws
        .insert(
            koru_core::schema::Parent::Root,
            koru_core::Node::paragraph("before").unwrap(),
        )
        .unwrap();
    for _ in 0..3 {
        window.tick();
    }
    assert!(sends(&link, "before"));
    let joins = link.joins().len();
    link.drops_and_returns();
    window
        .ws
        .insert(
            koru_core::schema::Parent::Root,
            koru_core::Node::paragraph("after the reconnect").unwrap(),
        )
        .unwrap();
    for _ in 0..3 {
        window.tick();
    }
    let standing = &window.standings[&workspace];
    assert!(
        standing.probe.is_none() && standing.next_probe.is_none() && standing.started == 0,
        "a private workspace asked the Store"
    );
    assert!(standing.notice.is_none());
    assert!(!window.doc_sessions[&id].holds_back());
    assert_eq!(
        link.joins().len(),
        joins + 1,
        "the private room did not rejoin once"
    );
    assert!(
        sends(&link, "after the reconnect"),
        "the private typing was not sent"
    );
}

/// REVIEW W14 (claim 2). A tab opened while a notice is open, in a workspace
/// whose question then fails: the writable workspace is let go on the
/// failure, the new tab with it; it does not stay deferred.
#[test]
fn w14_a_tab_opened_during_a_notice_is_let_go_by_a_failed_answer() {
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let editor = with_basis(standing(governance, genesis, true), workspace);
    let mut tab = open_under(workspace, &editor);
    tab.settle_writer();
    tab.settle();
    tab.told_to_rejoin();
    tab.turns(1);
    let home = koru_core::WorkspaceId::from_uuid(workspace.as_uuid());
    let document = DocumentId::new();
    let id = explore::koru_document(document);
    let (mut session, link) = store::StoreSession::for_system_test(workspace, document);
    let client = session.client().clone();
    assert!(matches!(
        tab.window.open_as(workspace, &client),
        OpenAs::Deferred
    ));
    session.set_deferred(true);
    tab.window.configure_opened_session(&mut session);
    let branch = session.pending_registration().unwrap().branch_id;
    session.inject_pending_handshake_reply(LocalPendingProbeReply {
        sharing: None,
        branches: vec![koru_store_core::local_pending::LocalPendingBranchState {
            branch_id: branch,
            status: koru_store_core::local_pending::LocalPendingStatus::Pending,
        }],
        refusal: None,
    });
    let first = std::mem::replace(
        &mut tab.window.ws,
        WorkspaceDoc::create(home, "second page").unwrap(),
    );
    tab.window.others.insert(tab.id, first);
    tab.window.active = Some(id);
    tab.window.doc_sessions.insert(id, session);
    tab.window
        .ws
        .insert(
            koru_core::schema::Parent::Root,
            koru_core::Node::paragraph("typed in the new tab").unwrap(),
        )
        .unwrap();
    let reaches = |link: &store::link::fake::FakeLink| {
        let mut received = WorkspaceDoc::create(koru_core::WorkspaceId::new(), "r").unwrap();
        received.import_frames(&link.sent()).unwrap();
        received.walk().unwrap().into_iter().any(|(id, _)| {
            received.read(id).unwrap().content.as_text() == Some("typed in the new tab")
        })
    };
    tab.turns(2);
    assert!(!reaches(&link), "the new tab sent before any answer");
    tab.start_scheduled_question();
    tab.answer_started(Err(Error::new(Code::StoreUnreachable, "no answer")));
    tab.turns(2);
    assert!(
        reaches(&link),
        "the tab opened during the notice stayed deferred after a failed answer"
    );
}

/// **A former member's open copy turns editable when a rejoin completes**
/// (Q66). The copy is open read-only, its rooms not joined, so no room notice
/// can reach it; the Join panel, on seeing the rejoin complete, asks the
/// window to recheck its standing. The Store now states an Editor: the copy
/// turns writable, is put back to the Store's copy first (which carries the
/// rebuilt membership and everything that syncs after it), joins its room,
/// and takes typing.
#[test]
fn a_former_members_open_copy_turns_editable_when_a_rejoin_completes() {
    let workspace = WorkspaceId::new();
    let (governance, genesis) = (DocumentId::new(), FactId([7; 32]));
    let former = SharedStanding {
        ended: Some(koru_api_client::MembershipEnded::Removed),
        ..standing(governance, genesis, false)
    };
    let mut tab = open_under(workspace, &former);
    tab.settle();
    assert!(matches!(
        tab.window.shared().unwrap().state,
        SharedState::Refused { ended: true, .. }
    ));
    assert!(tab.type_line("the former member types").is_err());
    assert_eq!(tab.joins(), 0, "a former member's copy joined its room");

    // The rejoin completed: the Join panel asks this window again.
    tab.window
        .recheck_sharing(koru_core::WorkspaceId::from_uuid(workspace.as_uuid()));
    tab.answer_the_question(stated(with_basis(
        standing(governance, genesis, true),
        workspace,
    )));
    assert_eq!(
        tab.window.shared().unwrap(),
        &Shared {
            role: MemberRole::Editor,
            state: SharedState::Writable,
        }
    );
    let copy = WorkspaceDoc::from_snapshot(&tab.window.ws.export_snapshot().unwrap()).unwrap();
    let (restored, answer) = mpsc::channel();
    tab.window.restores.push(Restore {
        document: Some(tab.id),
        workspace,
        release: true,
        answer,
        copy: None,
    });
    preserved_and_held(
        tab.window.doc_sessions.get_mut(&tab.id).unwrap(),
        &tab.window.ws,
    );
    let mut copy = copy;
    copy.set_read_only(true);
    restored.send(Some(Restored::Document(copy))).unwrap();
    tab.window.tick();
    assert!(
        tab.window.may_edit_quietly(tab.id),
        "the rejoined member's open copy stayed read-only"
    );
    assert!(!tab.window.ws.is_read_only());
    tab.type_line("the rejoined member writes").unwrap();
    assert!(tab.joins() > 0, "the rejoined copy did not join its room");
}

#[test]
fn image_authority_requires_confirmation_and_changes_with_share() {
    let workspace = WorkspaceId::new();
    let document = DocumentId::new();
    let id = explore::koru_document(document);
    let home = koru_core::WorkspaceId::from_uuid(workspace.as_uuid());
    let (session, _link) = store::StoreSession::for_system_test(workspace, document);
    let client = session.client().clone();
    let mut window = Workspace::new(WorkspaceDoc::create(home, "image page").unwrap());
    window.current = Some(home);
    window.store = Some(("image-authority-test".to_owned(), None));
    assert_eq!(window.image_authority(id), None, "unknown Store standing");
    window
        .standings
        .insert(workspace, Standing::new(Known::Pending, client));
    assert_eq!(window.image_authority(id), None, "pending standing");
    window.apply_statement(workspace, Err(Error::bare(Code::StoreUnreachable)), false);
    assert_eq!(
        window.image_authority(id),
        None,
        "failure is not private evidence"
    );
    assert!(window.apply_statement(workspace, Ok(None), false));
    assert_eq!(window.image_authority(id), Some((home, None)));
    window.standings.get_mut(&workspace).unwrap().notice = Some(1);
    assert_eq!(
        window.image_authority(id),
        None,
        "an outstanding notice hides the private scope"
    );

    let genesis = FactId([71; 32]);
    assert!(window.apply_statement(
        workspace,
        Ok(Some(standing(DocumentId::new(), genesis, false))),
        true
    ));
    window.standings.get_mut(&workspace).unwrap().notice = None;
    let expected = genesis.key();
    assert_eq!(
        window.image_authority(id),
        Some((home, Some(expected.as_bytes().try_into().unwrap()))),
        "confirmed shared standing uses a different cache identity"
    );
}

#[test]
fn a_local_standing_reply_redraws_member_images_without_a_peer_event() {
    for may_write in [false, true] {
        let workspace = WorkspaceId::new();
        let document = DocumentId::new();
        let id = explore::koru_document(document);
        let home = koru_core::WorkspaceId::from_uuid(workspace.as_uuid());
        let (session, _link) = store::StoreSession::for_system_test(workspace, document);
        let mut window = Workspace::new(WorkspaceDoc::create(home, "local picture").unwrap());
        window.current = Some(home);
        window.store = Some(("local-image-redraw-test".into(), None));
        window.standings.insert(
            workspace,
            Standing::new(Known::Pending, session.client().clone()),
        );
        let stated = standing(DocumentId::new(), FactId([72; 32]), may_write);
        window.apply_statement(workspace, Ok(Some(stated.clone())), false);
        let original = window.image_authority(id).unwrap();

        let (send, receive) = mpsc::channel();
        let current = window.standings.get_mut(&workspace).unwrap();
        current.notice = Some(current.started + 1);
        current.begin_probe(receive);
        assert!(window.image_authority(id).is_none());
        send.send(Ok(LocalPendingProbeReply {
            sharing: Some(stated),
            branches: Vec::new(),
            refusal: None,
        }))
        .unwrap();

        assert!(
            window.tick_standing(workspace),
            "the local reply must redraw without any remote edit or presence event"
        );
        assert_eq!(window.image_authority(id), Some(original));
        assert!(!window.tick_standing(workspace), "an idle turn stays quiet");
    }
}

#[test]
fn only_a_positive_former_statement_enables_own_copy_and_rejoin_retires_its_epoch() {
    let workspace = WorkspaceId::new();
    let doc = DocumentId::new();
    let binding = DocumentId::new();
    let genesis = FactId([44; 32]);
    let home = koru_core::WorkspaceId::from_uuid(workspace.as_uuid());
    let (session, _) = store::StoreSession::for_system_test(workspace, doc);
    let mut window = Workspace::new(WorkspaceDoc::create(home, "image page").unwrap());
    window.current = Some(home);
    window.store = Some(("own-copy-authority-test".into(), None));
    window.standings.insert(
        workspace,
        Standing::new(Known::Pending, session.client().clone()),
    );
    window.apply_statement(
        workspace,
        Ok(Some(standing(binding, genesis, false))),
        false,
    );
    assert!(
        window
            .image_authority(explore::koru_document(doc))
            .is_some()
    );
    window.apply_statement(workspace, Err(Error::bare(Code::Forbidden)), false);
    assert!(
        window.own_copy_identity(workspace).is_none(),
        "generic denial did not authorize retained pixels"
    );
    let mut former = standing(binding, genesis, false);
    former.ended = Some(MembershipEnded::Removed);
    window.apply_statement(workspace, Ok(Some(former.clone())), false);
    assert!(
        window.own_copy_identity(workspace).is_none(),
        "an ending without the Store basis grants no retained reads"
    );
    let original_basis = OwnCopyBasisV1::from_bytes([6; 32]);
    former.own_copy_basis = Some(original_basis);
    let expected = (binding, genesis.key());
    let mut reply = LocalPendingProbeReply {
        sharing: None,
        branches: Vec::new(),
        refusal: None,
    };
    let mut wrong = former.clone();
    wrong.governance = DocumentId::new();
    confirm_probe_former(
        &mut reply,
        &expected,
        ManifestRef {
            document: doc,
            sharing: Some(wrong),
        },
    );
    assert!(reply.sharing.is_none());
    confirm_probe_former(
        &mut reply,
        &expected,
        ManifestRef {
            document: doc,
            sharing: Some(former.clone()),
        },
    );
    let (send, receive) = mpsc::channel();
    {
        let current = window.standings.get_mut(&workspace).unwrap();
        current.notice = Some(1);
        current.begin_probe(receive);
    }
    send.send(Ok(reply)).unwrap();
    assert!(window.tick_standing(workspace));
    assert!(window.standings[&workspace].notice.is_none());
    let (actual_genesis, removed_epoch, actual_basis) =
        window.own_copy_identity(workspace).unwrap();
    assert_eq!(actual_basis, original_basis);
    assert_eq!(actual_genesis.as_slice(), genesis.key().as_bytes());
    assert!(
        window
            .image_authority(explore::koru_document(doc))
            .is_none()
    );

    window.standings.get_mut(&workspace).unwrap().notice = Some(1);
    assert!(window.own_copy_identity(workspace).is_none());
    let (send, receive) = mpsc::channel();
    window
        .standings
        .get_mut(&workspace)
        .unwrap()
        .begin_probe(receive);
    send.send(Ok(LocalPendingProbeReply {
        sharing: Some(former.clone()),
        branches: Vec::new(),
        refusal: None,
    }))
    .unwrap();
    assert!(
        window.tick_standing(workspace),
        "settling visibility alone redraws"
    );
    assert_eq!(
        window.own_copy_identity(workspace).unwrap().1,
        removed_epoch
    );
    window.apply_statement(workspace, Ok(Some(standing(binding, genesis, false))), true);
    assert!(window.own_copy_identity(workspace).is_none());

    let newer_basis = OwnCopyBasisV1::from_bytes([7; 32]);
    former.own_copy_basis = Some(newer_basis);
    window.apply_statement(workspace, Ok(Some(former.clone())), true);
    let (_, new_epoch, new_basis) = window.own_copy_identity(workspace).unwrap();
    assert_ne!(new_epoch, removed_epoch);
    assert_eq!(new_basis, newer_basis);
    former.own_copy_basis = Some(OwnCopyBasisV1::from_bytes([8; 32]));
    window.apply_statement(workspace, Ok(Some(former.clone())), true);
    assert_ne!(
        window.own_copy_identity(workspace).unwrap().1,
        new_epoch,
        "a different Store basis retires pixels even without an observed rejoin"
    );

    former.ended = Some(MembershipEnded::Unknown);
    window.apply_statement(workspace, Ok(Some(former)), true);
    assert!(window.own_copy_identity(workspace).is_none());
}
