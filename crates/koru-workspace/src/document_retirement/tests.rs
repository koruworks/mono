// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::explore;
use koru_core::{Node, Parent, WorkspaceId};

fn fixture() -> (
    Workspace,
    DocumentId,
    mpsc::Receiver<()>,
    Arc<crate::store::link::fake::FakeLink>,
) {
    let workspace = WorkspaceId::new();
    let mut owner = Workspace::new(WorkspaceDoc::create(workspace, "active").unwrap());
    let id = DocumentId::new();
    let mut doc = WorkspaceDoc::create(workspace, "closed").unwrap();
    doc.stamp_document_id(id).unwrap();
    let row = doc
        .insert(Parent::Root, Node::paragraph("").unwrap())
        .unwrap();
    doc.enable_undo();
    doc.insert_text(row, 0, "accepted").unwrap();
    doc.checkpoint();
    let (session, link) = StoreSession::for_system_test(
        explore::store_workspace(workspace),
        explore::store_document(id),
    );
    owner.others.insert(id, doc);
    owner.doc_sessions.insert(id, session);
    let (wake, woke) = mpsc::channel();
    owner.waker = Some(crate::store::link::Waker::new(move || {
        let _ = wake.send(());
    }));
    (owner, id, woke, link)
}

#[test]
fn close_fences_reopen_and_returns_unbuffered_edits_with_undo() {
    let _guard = crate::document_load::tests::WORKERS.lock().unwrap();
    let (mut owner, id, woke, _) = fixture();
    assert!(owner.close_document(id));
    assert!(owner.document_retiring(id));
    assert!(owner.document(id).is_none());
    assert!(owner.resident_document_mut(id).is_none());
    assert!(
        owner.ensure_document(id).is_err(),
        "must not locate or join"
    );
    assert!(owner.unconfirmed().would_lose_work());
    woke.recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    owner.waker.as_ref().unwrap().rearm();
    owner.poll_document_retirements();
    assert!(!owner.document_retiring(id));
    let restored = owner.others.get_mut(&id).unwrap();
    let row = restored.children(Parent::Root).unwrap()[0];
    assert_eq!(
        restored.read(row).unwrap().content.as_text(),
        Some("accepted")
    );
    assert!(restored.undo().unwrap());
    assert_eq!(restored.read(row).unwrap().content.as_text(), Some(""));
    // The worker still owns its permit until it observes release. Wait only
    // in this test, never on the UI path, before the shared-capacity next test.
    woke.recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
}

#[test]
fn switching_workspace_does_not_discard_a_failed_retirement() {
    let _guard = crate::document_load::tests::WORKERS.lock().unwrap();
    let (mut owner, id, woke, _) = fixture();
    assert!(owner.close_document(id));
    owner.current = Some(WorkspaceId::new());
    owner.others.clear();
    woke.recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    owner.waker.as_ref().unwrap().rearm();
    owner.poll_document_retirements();
    assert!(owner.document(id).is_some());
    assert_eq!(owner.unconfirmed().documents, 1);
    woke.recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
}

#[test]
fn failed_close_retires_after_the_original_session_acknowledges() {
    let _guard = crate::document_load::tests::WORKERS.lock().unwrap();
    let (mut owner, id, woke, link) = fixture();
    assert!(owner.close_document(id));
    woke.recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    owner.waker.as_ref().unwrap().rearm();
    owner.poll_document_retirements();
    woke.recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    assert!(owner.retirement_retries.contains(&id));
    let doc = owner.others.get_mut(&id).unwrap();
    let session = owner.doc_sessions.get_mut(&id).unwrap();
    let batch = session.publish(doc).unwrap().unwrap();
    link.acks(batch, loro_protocol::UpdateStatusCode::Ok);
    session.drain(doc).unwrap();
    owner.waker.as_ref().unwrap().rearm();
    owner.poll_document_retirements();
    assert!(owner.document_retiring(id));
    woke.recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    owner.waker.as_ref().unwrap().rearm();
    owner.poll_document_retirements();
    woke.recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    assert!(!owner.document_retiring(id));
    assert!(owner.document(id).is_none());
    assert!(owner.unconfirmed().is_empty());
}

#[test]
fn ordinary_capture_refuses_a_retiring_task_list_before_joining() {
    let _guard = crate::document_load::tests::WORKERS.lock().unwrap();
    let (mut owner, id, woke, _) = fixture();
    let workspace = owner.others[&id].id().unwrap();
    let mut manifest = koru_store_core::manifest::Manifest::create(
        explore::store_workspace(workspace),
        "W",
        koru_store_core::model::Timestamp::from_millis(1),
    )
    .unwrap();
    manifest
        .add_document(
            explore::store_document(id),
            "Tasks",
            crate::tasks::KIND_TASK_LIST,
            None,
        )
        .unwrap();
    owner.manifest = Some(manifest);
    assert!(owner.close_document(id));
    let result = owner.create_native_task("new", None, None, None);
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("still being saved")
    );
    assert!(!owner.doc_sessions.contains_key(&id));
    woke.recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    owner.waker.as_ref().unwrap().rearm();
    owner.poll_document_retirements();
    woke.recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
}

#[test]
fn final_replacement_guard_rechecks_edits_accepted_during_profile_preparation() {
    let (mut owner, id, _woke, link) = fixture();
    let doc = owner.others.get_mut(&id).unwrap();
    let session = owner.doc_sessions.get_mut(&id).unwrap();
    let batch = session.publish(doc).unwrap().unwrap();
    link.acks(batch, loro_protocol::UpdateStatusCode::Ok);
    session.drain(doc).unwrap();
    owner.prepare_document_replacement().unwrap();
    // The asynchronous incoming profile is still being prepared. An accepted
    // edit after its start has no acknowledgement and this fake has no disk.
    let doc = owner.others.get_mut(&id).unwrap();
    let row = doc.children(Parent::Root).unwrap()[0];
    doc.insert_text(row, 8, " later").unwrap();
    assert!(owner.prepare_document_replacement().is_err());
    assert_eq!(
        owner
            .document(id)
            .unwrap()
            .read(row)
            .unwrap()
            .content
            .as_text(),
        Some("accepted later")
    );
    assert!(owner.doc_sessions.contains_key(&id));
}

#[test]
fn warm_reopen_cancels_retirement_retry_without_replacing_unsaved_authority() {
    let _guard = crate::document_load::tests::WORKERS.lock().unwrap();
    let (mut owner, id, woke, link) = fixture();
    let workspace = owner.others[&id].id().unwrap();
    owner.current = Some(workspace);
    assert!(owner.close_document(id));
    assert!(owner.prepare_document_replacement().is_err());
    woke.recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    owner.waker.as_ref().unwrap().rearm();
    owner.poll_document_retirements();
    woke.recv_timeout(std::time::Duration::from_secs(2))
        .unwrap();
    assert!(owner.retirement_retries.contains(&id));
    owner.open_document_in(workspace, id).unwrap();
    assert!(!owner.retirement_retries.contains(&id));
    let row = owner.ws.children(Parent::Root).unwrap()[0];
    assert_eq!(
        owner.ws.read(row).unwrap().content.as_text(),
        Some("accepted")
    );
    let session = owner.doc_sessions.get_mut(&id).unwrap();
    let batch = session.publish(&owner.ws).unwrap().unwrap();
    link.acks(batch, loro_protocol::UpdateStatusCode::Ok);
    session.drain(&mut owner.ws).unwrap();
    owner.poll_document_retirements();
    assert!(!owner.document_retiring(id));
    assert!(owner.ws.undo().unwrap());
    assert_eq!(owner.ws.read(row).unwrap().content.as_text(), Some(""));
}

#[test]
fn delayed_preservation_keeps_the_exact_pair_until_its_frontier_is_safe() {
    use crate::store::revisions;
    use std::time::Duration;
    let _guard = crate::document_load::tests::WORKERS.lock().unwrap();
    let (mut owner, id, woke, _) = fixture();
    let mut session = owner.doc_sessions.remove(&id).unwrap();
    session.configure_shared(None, false);
    session = session.buffering_into(Some(std::path::Path::new("virtual-retirement-root")));
    let (entered, started) = mpsc::channel();
    let (release, resume) = mpsc::channel();
    let resume = Mutex::new(resume);
    session.set_revision_fs(Arc::new(move || {
        entered.send(()).unwrap();
        resume
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        Box::new(revisions::memory::MemFs::default())
    }));
    session.set_waker(owner.waker.as_ref().unwrap().clone());
    owner.doc_sessions.insert(id, session);
    assert!(owner.close_document(id));
    started.recv_timeout(Duration::from_secs(2)).unwrap();
    // The retirement worker returns the same authority while its own capture
    // remains pending. None of this test's filesystem operations reaches disk.
    while owner.document_retiring(id) {
        owner.waker.as_ref().unwrap().rearm();
        owner.poll_document_retirements();
        if owner.document_retiring(id) {
            woke.recv_timeout(Duration::from_secs(2)).unwrap();
        }
    }
    assert!(owner.unconfirmed().would_lose_work());
    let row = owner.others[&id].children(Parent::Root).unwrap()[0];
    assert_eq!(
        owner.others[&id].read(row).unwrap().content.as_text(),
        Some("accepted")
    );
    release.send(()).unwrap();
    while !owner.doc_sessions[&id].buffered_covers(&owner.others[&id]) {
        owner.waker.as_ref().unwrap().rearm();
        owner
            .doc_sessions
            .get_mut(&id)
            .unwrap()
            .buffer_now(&owner.others[&id]);
        if !owner.doc_sessions[&id].buffered_covers(&owner.others[&id]) {
            woke.recv_timeout(Duration::from_secs(2)).unwrap();
        }
    }
    assert!(!owner.unconfirmed().would_lose_work());
    owner.retirement_retries.remove(&id);
    assert!(owner.others.get_mut(&id).unwrap().undo().unwrap());
    assert_eq!(
        owner.others[&id].read(row).unwrap().content.as_text(),
        Some("")
    );
}
