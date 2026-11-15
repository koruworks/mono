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
        governance,
        genesis: genesis.key(),
        role: if may_write {
            MemberRole::Editor
        } else {
            MemberRole::Viewer
        },
        may_write,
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
            window.standings[&workspace].refreshing,
            "the handshake result never reached the workspace observer"
        );
        window.standings.get_mut(&workspace).unwrap().refreshing = false;
        window.reconcile_publications();
        window.notice_stopped_rooms();
        assert!(
            !window.standings[&workspace].refreshing,
            "capture bookkeeping repeated the standing hint"
        );
        window.standings.get_mut(&workspace).unwrap().refreshing = true;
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

/// One document of a shared workspace open as the active tab, opened the way
/// `open_document_in` opens it under `stated`: a clean replica of its
/// workspace, held and refusing edits at the source when the member may not
/// write. Its room is a fake link; nothing here reaches HTTP or a disk.
struct OpenTab {
    window: Workspace,
    workspace: WorkspaceId,
    id: koru_core::DocumentId,
    link: std::sync::Arc<store::link::fake::FakeLink>,
}

fn open_under(workspace: WorkspaceId, stated: &SharedStanding) -> OpenTab {
    let document = DocumentId::new();
    let id = explore::koru_document(document);
    let home = koru_core::WorkspaceId::from_uuid(workspace.as_uuid());
    let (mut session, link) = store::StoreSession::for_system_test(workspace, document);
    let client = session.client().clone();
    let mut window = Workspace::new(WorkspaceDoc::create(home, "open page").unwrap());
    window.current = Some(home);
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

    /// The window asks the Store again at once, and `reply` is its answer.
    /// What `start_probe` does, with the reply supplied here instead of over
    /// HTTP; then the turn that collects it.
    fn answer_the_question(&mut self, reply: Result<LocalPendingProbeReply, Error>) {
        self.window.notice_stopped_rooms();
        let standing = self.window.standings.get_mut(&self.workspace).unwrap();
        assert!(
            standing.probe.is_none() && standing.next_probe.is_some_and(|at| at <= Instant::now()),
            "the window did not ask the Store again"
        );
        standing.next_probe = None;
        standing.last_probe = Some(Instant::now());
        let (send, answer) = mpsc::channel();
        standing.probe = Some(answer);
        send.send(reply).unwrap();
        self.window.tick();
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

    /// The Store's answer is on its way: the probe the next turn would start
    /// is stood in for by one that has not answered, so the turns that pass
    /// meanwhile run with the question open and start no HTTP.
    fn question_outstanding(&mut self) -> mpsc::Sender<Result<LocalPendingProbeReply, Error>> {
        let (send, answer) = mpsc::channel();
        self.window
            .standings
            .get_mut(&self.workspace)
            .unwrap()
            .probe = Some(answer);
        send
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
    let answer = tab.question_outstanding();
    tab.turns(3);
    assert!(tab.window.standings[&workspace].probe.is_some());
    assert_eq!(
        tab.joins(),
        joins,
        "a held room rejoined before the Store answered the notice"
    );
    answer.send(stated(viewer)).unwrap();
    tab.turns(2);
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
/// joined nothing; the Viewer's room joins it again at once.
#[test]
fn a_viewer_rejoins_its_room_after_a_reconnect() {
    let workspace = WorkspaceId::new();
    let mut tab = open_under(
        workspace,
        &standing(DocumentId::new(), FactId([7; 32]), false),
    );
    tab.settle();
    let joins = tab.joins();
    tab.link.drops_and_returns();
    tab.turns(2);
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
    let answer = tab.question_outstanding();
    tab.turns(2);
    answer.send(removed()).unwrap();
    tab.turns(1);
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
