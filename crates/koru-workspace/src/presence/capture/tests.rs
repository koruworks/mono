// SPDX-License-Identifier: MPL-2.0
use super::*;
use crate::store::StoreSession;
use koru_core::{Node, Parent, WorkspaceId};

fn fixture() -> (Workspace, NodeId) {
    let workspace = WorkspaceId::new();
    let document = DocumentId::new();
    let mut doc = WorkspaceDoc::create(workspace, "capture").unwrap();
    doc.stamp_document_id(document).unwrap();
    let node = doc
        .insert(Parent::Root, Node::paragraph("a😀e\u{301}文z").unwrap())
        .unwrap();
    let (mut session, _) = StoreSession::for_system_test(
        StoreWorkspaceId::from_uuid(workspace.as_uuid()),
        StoreDocumentId::from_uuid(document.as_uuid()),
    );
    session.accept_restored_snapshot(&doc, true);
    let mut host = Workspace::new(doc);
    host.doc_sessions.insert(document, session);
    (host, node)
}
fn text(node: NodeId) -> LocalSelection {
    LocalSelection::Text {
        anchor: (node, 11),
        focus: (node, 1),
    }
}

#[test]
fn accepted_read_only_capture_preserves_state_and_excludes_private_equal_base() {
    let (mut host, node) = fixture();
    host.ws.set_read_only(true);
    let version = host.ws.version();
    let captured = host
        .capture_presence_location(&host.ws, ViewDisposition::AcceptedDocument, text(node))
        .unwrap();
    let PresenceV1::Text { anchor, focus } = &captured.payload else {
        panic!("text expected")
    };
    for (endpoint, byte) in [(anchor, 11), (focus, 1)] {
        let position = host
            .ws
            .resolve_decoded_text_position(
                NodeId::from_uuid(endpoint.node),
                endpoint.decode_cursor(),
            )
            .unwrap();
        assert_eq!(host.ws.resolve_text_position(&position).unwrap(), byte);
    }
    assert!(captured.is_current());
    assert!(
        host.capture_presence_location(&host.ws, ViewDisposition::PrivateRecovery, text(node))
            .is_none()
    );
    assert!(
        host.capture_presence_location(&host.ws, ViewDisposition::Unsupported, text(node))
            .is_none()
    );
    assert_eq!(host.ws.version(), version);
}

#[test]
fn unaccepted_changes_and_same_ids_different_replica_cannot_capture_locations() {
    let (mut host, node) = fixture();
    let copy = WorkspaceDoc::from_snapshot(&host.ws.export_snapshot().unwrap()).unwrap();
    assert_eq!(copy.version(), host.ws.version());
    assert!(
        host.capture_presence_location(&copy, ViewDisposition::AcceptedDocument, text(node))
            .is_none()
    );
    host.ws.insert_text(node, 0, "private pending ").unwrap();
    assert!(
        host.capture_presence_location(&host.ws, ViewDisposition::AcceptedDocument, text(node))
            .is_none()
    );
}

#[test]
fn restore_retires_captured_installation_and_new_actual_owner_can_capture() {
    let (mut host, node) = fixture();
    let old = host
        .capture_presence_location(&host.ws, ViewDisposition::AcceptedDocument, text(node))
        .unwrap();
    let restored = WorkspaceDoc::from_snapshot(&host.ws.export_snapshot().unwrap()).unwrap();
    let document = restored.own_document_id().unwrap();
    host.doc_sessions
        .get_mut(&document)
        .unwrap()
        .accept_restored_snapshot(&restored, true);
    assert!(!old.is_current());
    assert!(
        host.capture_presence_location(&host.ws, ViewDisposition::AcceptedDocument, text(node))
            .is_none()
    );
    host.ws = restored;
    assert!(
        host.capture_presence_location(&host.ws, ViewDisposition::AcceptedDocument, text(node))
            .unwrap()
            .is_current()
    );
}

#[test]
fn foreign_resource_keeps_actual_owner_and_overlimit_block_selection_is_unavailable() {
    let (mut host, _) = fixture();
    host.current = host.ws.id();
    let (mut foreign, node) = fixture();
    let document = foreign.ws.own_document_id().unwrap();
    let expected = foreign.ws.id().unwrap().as_uuid();
    let session = foreign.doc_sessions.remove(&document).unwrap();
    host.doc_sessions.insert(document, session);
    let captured = host
        .capture_presence_location(&foreign.ws, ViewDisposition::AcceptedDocument, text(node))
        .unwrap();
    assert_eq!(captured.scope.workspace, expected);
    assert_ne!(captured.scope.workspace, host.current.unwrap().as_uuid());
    let captured = host
        .capture_presence_location(
            &foreign.ws,
            ViewDisposition::AcceptedDocument,
            LocalSelection::Blocks {
                nodes: vec![node; MAX_BLOCKS + 1],
                focus: Some(node),
            },
        )
        .unwrap();
    assert_eq!(captured.payload, PresenceV1::SelectionUnavailable);
}

/// **Selected objects never cost the location** (W17's trap): an object
/// the accepted copy lacks is left out and the rest is published, where a
/// block selection naming it refuses the whole location (and with it the
/// camera, the pointer and the follow); none held reads as online; and at
/// most `MAX_OBJECTS` are published, sorted as the wire requires.
#[test]
fn selected_objects_the_accepted_copy_lacks_are_left_out_and_never_refuse_the_location() {
    let workspace = WorkspaceId::new();
    let document = DocumentId::new();
    let mut doc = WorkspaceDoc::create(workspace, "objects").unwrap();
    doc.stamp_document_id(document).unwrap();
    let nodes: Vec<NodeId> = (0..MAX_OBJECTS + 4)
        .map(|i| {
            doc.insert(Parent::Root, Node::paragraph(&format!("card {i}")).unwrap())
                .unwrap()
        })
        .collect();
    let (mut session, _) = StoreSession::for_system_test(
        StoreWorkspaceId::from_uuid(workspace.as_uuid()),
        StoreDocumentId::from_uuid(document.as_uuid()),
    );
    session.accept_restored_snapshot(&doc, true);
    let mut host = Workspace::new(doc);
    host.doc_sessions.insert(document, session);
    let missing = NodeId::new();

    let captured = host
        .capture_presence_location(
            &host.ws,
            ViewDisposition::AcceptedDocument,
            LocalSelection::Objects(vec![missing, nodes[0]]),
        )
        .expect("an unknown object refused the whole location");
    assert_eq!(
        captured.payload,
        PresenceV1::Blocks {
            nodes: vec![nodes[0].as_uuid()],
            focus: None,
        }
    );
    let captured = host
        .capture_presence_location(
            &host.ws,
            ViewDisposition::AcceptedDocument,
            LocalSelection::Objects(vec![missing]),
        )
        .expect("only unknown objects refused the whole location");
    assert_eq!(captured.payload, PresenceV1::OnlineOnly);
    // A page's block selection naming it still refuses, as before.
    assert!(
        host.capture_presence_location(
            &host.ws,
            ViewDisposition::AcceptedDocument,
            LocalSelection::Blocks {
                nodes: vec![missing, nodes[0]],
                focus: None,
            },
        )
        .is_none()
    );
    // The cap, and the wire's order.
    let captured = host
        .capture_presence_location(
            &host.ws,
            ViewDisposition::AcceptedDocument,
            LocalSelection::Objects(nodes.iter().rev().copied().collect()),
        )
        .unwrap();
    let PresenceV1::Blocks { nodes: sent, focus } = captured.payload else {
        panic!("objects expected")
    };
    assert_eq!(sent.len(), MAX_OBJECTS);
    assert!(sent.windows(2).all(|w| w[0].as_bytes() < w[1].as_bytes()));
    assert_eq!(focus, None);
}
