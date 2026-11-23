// SPDX-License-Identifier: MPL-2.0

//! Registration and recovery races without Store, disk, or HTTP.

use super::*;
use crate::shared::{Shared, SharedState};
use crate::store::link::fake::FakeLink;
use koru_api_client::{MemberRole, SharedStanding};
use koru_core::node::Node;
use koru_core::schema::Parent;
use std::sync::Arc;

fn recorded(
    state: SharedState,
) -> (
    Workspace,
    WorkspaceId,
    DocumentId,
    StoreSession,
    Arc<FakeLink>,
) {
    let workspace = WorkspaceId::new();
    let document = DocumentId::new();
    let ws = Workspace::new(WorkspaceDoc::create(workspace, "window").unwrap());
    let (session, link) = StoreSession::for_system_test(
        explore::store_workspace(workspace),
        explore::store_document(document),
    );
    let stated = SharedStanding {
        governance: koru_store_core::DocumentId::new(),
        genesis: "07".repeat(32),
        role: MemberRole::Editor,
        may_write: state.is_writable(),
        unavailable_resources: Vec::new(),
        own_copy_basis: None,
        publication_basis: None,
        ended: None,
    };
    let mut ws = ws;
    ws.record_standing(
        explore::store_workspace(workspace),
        Some(Shared {
            role: stated.role,
            state,
        }),
        Some(&stated),
        session.client(),
    );
    (ws, workspace, document, session, link)
}

fn entry(workspace: WorkspaceId, document: DocumentId, doc: WorkspaceDoc) -> PageEntry {
    let mut entry = PageEntry::new(
        PageKey::List(koru_core::ids::ListId::new()),
        workspace,
        document,
        0,
        PagePhase::Registering,
    );
    entry.held = Some(doc);
    entry
}

#[test]
fn registration_after_permission_loss_holds_every_existing_replica_before_publish() {
    for location in ["active", "other", "registry"] {
        let (mut ws, workspace, document, session, link) = recorded(SharedState::ReadOnly);
        let mut doc = WorkspaceDoc::create(workspace, "page").unwrap();
        let snapshot = doc.export_snapshot().unwrap();
        doc.insert(
            Parent::Root,
            Node::paragraph("unconfirmed local work").unwrap(),
        )
        .unwrap();
        let mut entry = entry(workspace, document, doc);
        match location {
            "active" => {
                ws.active = Some(document);
                ws.ws = entry.held.take().unwrap();
            }
            "other" => {
                ws.others.insert(document, entry.held.take().unwrap());
            }
            _ => {}
        }
        ws.pages.entries.insert(document, entry);
        ws.page_registered(document, Registration { session, snapshot });
        let doc = ws.page_doc(document).unwrap();
        assert!(doc.is_read_only(), "{location} still permits local changes");
        assert!(
            link.sent().is_empty(),
            "{location} published before applying standing"
        );
        let session = ws
            .doc_sessions
            .get(&document)
            .or(ws.pages.entries[&document].session.as_ref())
            .unwrap();
        assert!(session.is_held(), "{location} room was not held");
    }
}

#[test]
fn a_parked_stopped_room_resumes_once_when_unconfirmed_standing_recovers() {
    let (mut ws, workspace, document, mut session, link) = recorded(SharedState::Unconfirmed {
        reason: "temporary".into(),
    });
    let mut doc = WorkspaceDoc::create(workspace, "page").unwrap();
    session.publish(&doc).unwrap();
    link.push(koru_api_client::Event::RoomProblem {
        room: session.room().to_owned(),
        code: loro_protocol::RoomErrorCode::Evicted,
        message: "temporary room stop".into(),
    });
    assert!(session.drain(&mut doc).is_err());
    doc.insert(
        Parent::Root,
        Node::paragraph("held during uncertainty").unwrap(),
    )
    .unwrap();
    let mut entry = entry(workspace, document, doc);
    entry.session = Some(session);
    ws.pages.entries.insert(document, entry);
    let store_workspace = explore::store_workspace(workspace);
    ws.hold_pages_in(store_workspace);
    ws.release_pages_in(store_workspace, false);
    let entry = ws.pages.entries.get_mut(&document).unwrap();
    let session = entry.session.as_mut().unwrap();
    let doc = entry.held.as_mut().unwrap();
    assert!(!doc.is_read_only());
    assert!(session.stopped().is_none(), "released room stayed stopped");
    session.publish(doc).unwrap();
    assert_eq!(link.joins().len(), 1);
    let mut received = WorkspaceDoc::create(workspace, "received").unwrap();
    received.import_frames(&link.sent()).unwrap();
    assert!(
        received.walk().unwrap().into_iter().any(|(id, _)| received
            .read(id)
            .unwrap()
            .content
            .as_text()
            == Some("held during uncertainty"))
    );
    link.push(koru_api_client::Event::RoomProblem {
        room: session.room().to_owned(),
        code: loro_protocol::RoomErrorCode::Evicted,
        message: "stopped again".into(),
    });
    assert!(session.drain(doc).is_err());
    ws.release_pages_in(store_workspace, false);
    assert!(
        ws.pages.entries[&document]
            .session
            .as_ref()
            .unwrap()
            .stopped()
            .is_some(),
        "a second failure was restarted again"
    );
}

#[test]
fn an_unregistered_candidate_is_held_without_starting_registration_or_a_timer() {
    let (mut ws, workspace, document, _session, _link) = recorded(SharedState::ReadOnly);
    let mut doc = WorkspaceDoc::create(workspace, "candidate").unwrap();
    doc.insert(Parent::Root, Node::paragraph("pending candidate").unwrap())
        .unwrap();
    ws.pages
        .entries
        .insert(document, entry(workspace, document, doc));
    ws.hold_pages_in(explore::store_workspace(workspace));
    assert!(
        ws.pages.entries[&document]
            .held
            .as_ref()
            .unwrap()
            .is_read_only()
    );
    ws.advance_page(document);
    assert_eq!(ws.pages.entries[&document].phase, PagePhase::Registering);
    assert!(ws.pages.entries[&document].request.is_none());
    assert!(ws.pages_next_due().is_none());
}

#[test]
fn losing_edit_access_keeps_only_pages_someone_wrote_into() {
    for typed in [false, true] {
        let (mut ws, workspace, document, mut session, _) = recorded(SharedState::ReadOnly);
        let mut doc = WorkspaceDoc::create(workspace, "page").unwrap();
        let baseline = doc.version();
        if typed {
            doc.insert(
                Parent::Root,
                Node::paragraph("typed before demotion").unwrap(),
            )
            .unwrap();
        }
        session.configure_shared(None, false);
        let mut page = entry(workspace, document, doc);
        page.phase = PagePhase::Empty;
        page.baseline = baseline;
        page.session = Some(session);
        ws.pages.entries.insert(document, page);
        ws.hold_pages_in(explore::store_workspace(workspace));
        let page = &ws.pages.entries[&document];
        assert!(page.held.as_ref().unwrap().is_read_only());
        let session = page.session.as_ref().unwrap();
        assert!(session.is_held());
        assert_eq!(
            session.is_stranded(),
            typed,
            "typed={typed}: only a page with writing is kept as unconfirmed work"
        );
    }
}

#[test]
fn a_shared_page_denial_never_discards_its_original_replica_on_restore() {
    let (mut ws, workspace, document, mut session, _) = recorded(SharedState::ReadOnly);
    let mut doc = WorkspaceDoc::create(workspace, "page").unwrap();
    doc.insert(
        Parent::Root,
        Node::paragraph("retained refused page").unwrap(),
    )
    .unwrap();
    session.configure_shared(None, false);
    let original = session.pending_registration().unwrap();
    let version = doc.version();
    let mut page = entry(workspace, document, doc);
    page.session = Some(session);
    ws.pages.entries.insert(document, page);
    ws.hold_pages_in(explore::store_workspace(workspace));
    ws.release_pages_in(explore::store_workspace(workspace), true);
    ws.retry_page(ws.pages.entries[&document].page);
    let page = &ws.pages.entries[&document];
    assert!(page.shared);
    assert_eq!(page.held.as_ref().unwrap().version(), version);
    assert!(page.held.as_ref().unwrap().is_read_only());
    let retained = page
        .session
        .as_ref()
        .unwrap()
        .pending_registration()
        .unwrap();
    assert_eq!(retained.branch_id, original.branch_id);
    assert_eq!(retained.basis, original.basis);
    assert!(retained.observed_held);
}

#[test]
fn a_positive_standing_never_releases_ownerless_shared_legacy_bytes() {
    let (mut ws, workspace, document, _, _) = recorded(SharedState::Writable);
    let mut doc = WorkspaceDoc::create(workspace, "retained legacy page").unwrap();
    doc.insert(
        Parent::Root,
        Node::paragraph("unprovenanced original bytes").unwrap(),
    )
    .unwrap();
    let version = doc.version();
    doc.set_read_only(true);
    let mut page = entry(workspace, document, doc);
    page.shared = true;
    page.phase = PagePhase::Failed {
        why: "ReadOnly".into(),
        opening: false,
    };
    ws.pages.entries.insert(document, page);
    for discard in [false, true] {
        ws.release_pages_in(explore::store_workspace(workspace), discard);
        let page = &ws.pages.entries[&document];
        assert!(page.session.is_none());
        assert!(page.held.as_ref().unwrap().is_read_only());
        assert_eq!(page.held.as_ref().unwrap().version(), version);
    }
}

#[test]
fn owned_copy_coverage_requires_the_current_branch_frontier_and_every_dependency() {
    let (mut ws, workspace, document, mut session, _) = recorded(SharedState::Writable);
    let mut doc = WorkspaceDoc::create(workspace, "page").unwrap();
    let old = doc.version();
    doc.insert(Parent::Root, Node::paragraph("current page").unwrap())
        .unwrap();
    let current = doc.version();
    session.configure_shared(None, false);
    let branch = session.pending_registration().unwrap().branch_id;
    let mut page = entry(workspace, document, doc);
    page.session = Some(session);
    let mut sources = vec![(
        "owned-copy".to_owned(),
        std::path::PathBuf::from("immutable/owned-copy.blob"),
    )];
    page.set_owned_blobs(sources.clone());
    page.shared = true;
    ws.pages.entries.insert(document, page);
    let requests = ws.pending_page_coverage_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].branch_id, branch);
    assert_eq!(requests[0].version, current);
    assert_eq!(requests[0].owned, sources);
    assert!(!ws.accept_page_coverage(
        document,
        koru_store_core::local_pending::LocalPendingBranchId::new(),
        &current,
        &sources
    ));
    assert!(!ws.accept_page_coverage(document, branch, &old, &sources));
    assert!(!ws.accept_page_coverage(document, branch, &current, &[]));
    assert!(ws.accept_page_coverage(document, branch, &current, &sources));
    assert!(ws.page_coverage_is_current(document, branch, &current));
    assert!(ws.pending_page_coverage_requests().is_empty());
    let stale_sources = sources.clone();
    sources[0].1 = "immutable/replacement-copy.blob".into();
    ws.pages
        .entries
        .get_mut(&document)
        .unwrap()
        .set_owned_blobs(sources.clone());
    assert!(!ws.accept_page_coverage(document, branch, &current, &stale_sources));
    assert!(!ws.page_coverage_is_current(document, branch, &current));
    assert!(ws.accept_page_coverage(document, branch, &current, &sources));
    assert!(!ws.page_coverage_is_current(
        document,
        koru_store_core::local_pending::LocalPendingBranchId::new(),
        &current
    ));
    ws.pages
        .entries
        .get_mut(&document)
        .unwrap()
        .held
        .as_mut()
        .unwrap()
        .insert(
            Parent::Root,
            Node::paragraph("new frontier requires new coverage").unwrap(),
        )
        .unwrap();
    assert_eq!(ws.pending_page_coverage_requests().len(), 1);
    let page = ws.pages.entries.get_mut(&document).unwrap();
    assert_eq!(page.owned_blobs, sources);
    assert!(page.owned_blobs_covered);
    page.set_owned_blobs(vec![(
        "another-copy".into(),
        "immutable/another-copy.blob".into(),
    )]);
    assert!(!page.owned_blobs_covered);
    assert!(page.covered_version.is_none());
}

#[test]
fn completed_page_capture_and_seed_keep_the_original_owner_and_later_edits() {
    use crate::store::revisions::{RevisionFs, shared};
    use koru_store_core::collaboration::{Actor, BindingEvidenceId, Expected, FactId, Generation};
    use koru_store_core::local_pending::{LocalPendingStatus, LocalPublicationBasisV1};
    let root = crate::pages::tests::memory::Root::new();
    let (mut ws, workspace, document, session, _) = recorded(SharedState::Writable);
    let mut session = session.buffering_into(Some(root.path()));
    session.set_revision_fs(root.factory());
    let (wake, woke) = std::sync::mpsc::channel();
    session.set_waker(crate::store::link::Waker::new(move || {
        let _ = wake.send(());
    }));
    session.configure_shared(
        Some(&LocalPublicationBasisV1 {
            workspace: explore::store_workspace(workspace),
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
        }),
        true,
    );
    let original = session.pending_registration().unwrap();
    session.observe_branch_states(&[koru_api_client::LocalPendingBranchState {
        branch_id: original.branch_id,
        status: LocalPendingStatus::Pending,
    }]);
    let mut doc = WorkspaceDoc::create(workspace, "page").unwrap();
    doc.insert(Parent::Root, Node::paragraph("seed frontier").unwrap())
        .unwrap();
    let first = doc.version();
    let blob = root.path().join("original-copy.blob");
    root.fs().create_dir(root.path()).unwrap();
    root.fs().write_file(&blob, b"owned bytes").unwrap();
    session.page_capture(
        shared::Page {
            key: PageKey::Bucket(koru_core::tasks::Bucket::Today).to_storage(),
            generation: 0,
            state: "registering".into(),
            seen_listed: false,
        },
        vec![("owned-copy".into(), blob)],
    );
    session.buffer_now(&doc);
    woke.recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    session.poll_pending(&doc);
    assert!(session.buffered_covers(&doc));
    let directory = shared::document_dir(
        Some(root.path()),
        explore::store_workspace(workspace),
        explore::store_document(document),
    )
    .unwrap()
    .join(original.branch_id.to_storage());
    let found = crate::store::revisions::discover_records::<shared::Record>(&root.fs(), &directory)
        .unwrap();
    assert!(!found.complete.is_empty());
    let copied = directory
        .join(found.complete[0].name.dir_name())
        .join("owned-copy.blob");
    assert_eq!(root.fs().read_file(&copied).unwrap(), b"owned bytes");
    doc.insert(Parent::Root, Node::paragraph("later local edit").unwrap())
        .unwrap();
    let later = doc.version();
    let mut page = entry(workspace, document, doc);
    page.shared = true;
    page.session = Some(session);
    ws.pages.entries.insert(document, page);
    let independent = Arc::new(FakeLink::new());
    ws.page_seeded(
        document,
        crate::store::seed::SeededCandidate::for_test(independent, Some(first)),
    );
    let page = &ws.pages.entries[&document];
    let session = page.session.as_ref().unwrap();
    assert_eq!(
        session.pending_registration().unwrap().branch_id,
        original.branch_id
    );
    assert_eq!(page.held.as_ref().unwrap().version(), later);
    assert!(session.owes(page.held.as_ref().unwrap()));
}

#[test]
fn detaching_a_ready_page_reclaims_its_edited_global_session() {
    let (mut ws, workspace, document, session, _) = recorded(SharedState::Writable);
    let mut doc = WorkspaceDoc::create(workspace, "ready page").unwrap();
    doc.insert(Parent::Root, Node::paragraph("later unsent edit").unwrap())
        .unwrap();
    let version = doc.version();
    let mut page = entry(workspace, document, doc);
    page.phase = PagePhase::Ready;
    page.seed = false;
    ws.others.insert(document, page.held.take().unwrap());
    ws.doc_sessions.insert(document, session);
    ws.pages.entries.insert(document, page);
    ws.detach_pages();
    assert!(!ws.doc_sessions.contains_key(&document));
    let page = &ws.pages.entries[&document];
    assert!(page.session.is_some());
    assert_eq!(page.held.as_ref().unwrap().version(), version);
}

#[test]
fn a_parked_page_and_its_hub_artifact_count_one_document_without_hiding_failure() {
    let (mut ws, workspace, document, mut session, _) = recorded(SharedState::Writable);
    session.configure_shared(None, false);
    let mut doc = WorkspaceDoc::create(workspace, "parked").unwrap();
    doc.insert(Parent::Root, Node::paragraph("unsent").unwrap())
        .unwrap();
    let mut page = entry(workspace, document, doc);
    page.shared = true;
    page.session = Some(session);
    page.revision_failure = Some("original page preservation failed".into());
    ws.pages.entries.insert(document, page);
    let mut retained = ws.recovery.current_summary();
    retained.documents.insert(explore::store_document(document));
    ws.recovery.set_summary(retained);
    let unconfirmed = ws.unconfirmed();
    assert_eq!(unconfirmed.documents, 1);
    assert_eq!(
        unconfirmed.not_buffered.as_deref(),
        Some("original page preservation failed")
    );
}

#[test]
fn coverage_of_the_current_page_never_hides_an_older_hub_artifact() {
    let (mut ws, workspace, document, mut session, _) = recorded(SharedState::Writable);
    session.configure_shared(None, false);
    let branch = session.pending_registration().unwrap().branch_id;
    let doc = WorkspaceDoc::create(workspace, "current").unwrap();
    let version = doc.version();
    let mut page = entry(workspace, document, doc);
    page.shared = true;
    ws.doc_sessions.insert(document, session);
    ws.others.insert(document, page.held.take().unwrap());
    ws.pages.entries.insert(document, page);
    assert!(ws.accept_page_coverage(document, branch, &version, &[]));
    assert_eq!(ws.unconfirmed().documents, 0);
    let mut retained = ws.recovery.current_summary();
    retained.documents.insert(explore::store_document(document));
    ws.recovery.set_summary(retained);
    assert_eq!(ws.unconfirmed().documents, 1);
    assert!(
        !ws.may_edit(document),
        "coverage is not a grant or a clear of Held"
    );
}

#[test]
fn an_unpolled_capture_cannot_cover_a_replaced_dependency_path() {
    use crate::store::revisions::{RevisionFs, shared};
    let root = crate::pages::tests::memory::Root::new();
    let (_, workspace, document, session, _) = recorded(SharedState::Writable);
    let mut session = session.buffering_into(Some(root.path()));
    session.set_revision_fs(root.factory());
    session.configure_shared(None, false);
    let registration = session.pending_registration().unwrap();
    let (wake, woke) = std::sync::mpsc::channel();
    session.set_waker(crate::store::link::Waker::new(move || {
        let _ = wake.send(());
    }));
    // Installation itself wakes an existing Pending owner. Wait below for
    // actual capture completion rather than consuming that initial notice.
    while woke.try_recv().is_ok() {}
    let mut doc = WorkspaceDoc::create(workspace, "retained page").unwrap();
    doc.insert(Parent::Root, Node::paragraph("same frontier").unwrap())
        .unwrap();
    root.fs().create_dir(root.path()).unwrap();
    let first = root.path().join("first.blob");
    let second = root.path().join("second.blob");
    root.fs()
        .write_file(&first, b"original dependency")
        .unwrap();
    root.fs()
        .write_file(&second, b"replacement dependency")
        .unwrap();
    let page = shared::Page {
        key: PageKey::Bucket(koru_core::tasks::Bucket::Today).to_storage(),
        generation: 0,
        state: "failed".into(),
        seen_listed: false,
    };
    session.page_capture(page.clone(), vec![("same-key".into(), first)]);
    session.buffer_now(&doc);
    assert!(session.is_preserving(), "the first capture never started");
    // Completion cannot be consumed before poll_pending. Replacing the
    // dependency here is deterministic even when the first worker has finished.
    session.page_capture(page, vec![("same-key".into(), second)]);
    woke.recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    session.poll_pending(&doc);
    assert!(
        !session.buffered_covers(&doc),
        "old path completion covered replacement bytes"
    );
    session.buffer_now(&doc);
    woke.recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    session.poll_pending(&doc);
    assert!(session.buffered_covers(&doc));
    let directory = shared::document_dir(
        Some(root.path()),
        explore::store_workspace(workspace),
        explore::store_document(document),
    )
    .unwrap()
    .join(registration.branch_id.to_storage());
    let found = crate::store::revisions::discover_records::<shared::Record>(&root.fs(), &directory)
        .unwrap();
    assert_eq!(
        found.complete.len(),
        2,
        "stale immutable capture must remain preserved"
    );
    let copies: Vec<_> = found
        .complete
        .iter()
        .map(|revision| {
            root.fs()
                .read_file(
                    &directory
                        .join(revision.name.dir_name())
                        .join("same-key.blob"),
                )
                .unwrap()
        })
        .collect();
    assert!(copies.contains(&b"original dependency".to_vec()));
    assert!(copies.contains(&b"replacement dependency".to_vec()));
}

/// **A Viewer's parked page keeps following after a reconnect.** The page
/// registry's held room rejoins under the same rule as an open document's:
/// not before the Store is asked, once after it answers that the member
/// still reads.
#[test]
fn a_viewers_parked_page_rejoins_after_a_reconnect_once_the_store_answers() {
    let workspace = WorkspaceId::new();
    let document = DocumentId::new();
    let mut ws = Workspace::new(WorkspaceDoc::create(workspace, "window").unwrap());
    let (mut session, link) = StoreSession::for_system_test(
        explore::store_workspace(workspace),
        explore::store_document(document),
    );
    let viewer = SharedStanding {
        governance: koru_store_core::DocumentId::new(),
        genesis: "07".repeat(32),
        role: MemberRole::Viewer,
        may_write: false,
        unavailable_resources: Vec::new(),
        own_copy_basis: None,
        publication_basis: None,
        ended: None,
    };
    ws.record_standing(
        explore::store_workspace(workspace),
        Some(Shared {
            role: viewer.role,
            state: SharedState::ReadOnly,
        }),
        Some(&viewer),
        session.client(),
    );
    // The Store's answer, given by the probe the window starts itself.
    let reply = koru_api_client::LocalPendingProbeReply {
        sharing: Some(viewer),
        branches: Vec::new(),
        refusal: None,
    };
    ws.probe_for_tests = Some(Arc::new(move |_, _, _| Ok(reply.clone())));
    session.set_read_only();
    ws.configure_opened_session(&mut session);
    let mut doc = WorkspaceDoc::create(workspace, "page").unwrap();
    doc.set_read_only(true);
    let mut parked = entry(workspace, document, doc);
    parked.session = Some(session);
    ws.pages.entries.insert(document, parked);
    for _ in 0..3 {
        ws.tick();
    }
    assert_eq!(link.joins().len(), 0, "the parked Viewer page joined again");
    link.drops_and_returns();
    // The turn that drains the new socket only notices it.
    ws.tick();
    assert_eq!(link.joins().len(), 0, "joined before the Store was asked");
    let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while link.joins().is_empty() {
        assert!(
            std::time::Instant::now() < until,
            "a Viewer's parked page did not rejoin the new socket"
        );
        ws.tick();
        std::thread::yield_now();
    }
    for _ in 0..3 {
        ws.tick();
    }
    assert_eq!(
        link.joins().len(),
        1,
        "the parked page joined more than once"
    );
}

#[test]
fn retained_work_does_not_mark_a_live_store_offline_or_hide_a_real_failure() {
    let (mut ws, _workspace, document, session, link) = recorded(SharedState::Writable);
    ws.doc_sessions.insert(document, session);
    let mut retained = ws.recovery.current_summary();
    retained.documents.insert(explore::store_document(document));
    retained.reason = Some("retained shared work is held for explicit recovery".into());
    retained.active = false;
    ws.recovery.set_summary(retained);

    let trouble = ws.store_trouble().unwrap();
    assert!(trouble.recovery_only);
    assert!(!trouble.is_offline());
    assert!(trouble.fatal);
    assert_eq!(trouble.unconfirmed.documents, 1);
    assert!(trouble.unconfirmed.not_buffered.is_none());

    link.is(crate::store::link::LinkState::Reconnecting {
        since: std::time::Instant::now(),
        why: "store is restarting".into(),
    });
    let trouble = ws.store_trouble().unwrap();
    assert!(trouble.is_offline());
    assert!(!trouble.fatal);
    assert_eq!(trouble.message, "store is restarting");
    assert_eq!(trouble.unconfirmed.documents, 1);

    link.is(crate::store::link::LinkState::Stopped {
        why: "store cannot open".into(),
    });
    let trouble = ws.store_trouble().unwrap();
    assert!(trouble.is_offline());
    assert!(trouble.fatal);
    assert_eq!(trouble.message, "store cannot open");
}
