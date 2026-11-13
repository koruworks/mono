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
        publication_basis: None,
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
