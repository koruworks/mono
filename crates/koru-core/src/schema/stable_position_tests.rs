// SPDX-License-Identifier: MPL-2.0
use super::*;

#[test]
fn encoded_version_matching_ignores_peer_map_order_and_rejects_invalid_or_different_state() {
    let expected = loro::VersionVector::decode(&[2, 2, 2, 1, 2]).unwrap();
    assert!(encoded_version_matches(&[2, 1, 2, 2, 2], &expected));
    assert!(!encoded_version_matches(&[2, 1, 4, 2, 2], &expected));
    assert!(!encoded_version_matches(&[255], &expected));
}

fn document() -> (WorkspaceDoc, NodeId, NodeId) {
    let mut doc = WorkspaceDoc::create(WorkspaceId::new(), "positions").unwrap();
    let a = doc
        .insert(Parent::Root, Node::paragraph("a😀e\u{301}文z").unwrap())
        .unwrap();
    let b = doc
        .insert(Parent::Root, Node::paragraph("unrelated text").unwrap())
        .unwrap();
    (doc, a, b)
}

#[test]
fn read_only_capture_never_creates_or_repairs_text_or_operations() {
    let (doc, a, _) = document();
    let meta = doc.nodes().get_meta(doc.tree_id(a).unwrap()).unwrap();
    meta.delete(K_TEXT).unwrap();
    doc.doc.commit();
    let version = doc.version();
    let operations = doc.doc.len_ops();
    assert!(doc.capture_existing_text_position(a, 0).is_err());
    doc.doc.commit();
    assert!(meta.get(K_TEXT).is_none());
    assert_eq!(doc.doc.len_ops(), operations);
    assert_eq!(doc.version(), version);
    meta.insert(K_TEXT, "wrong type").unwrap();
    doc.doc.commit();
    let version = doc.version();
    let operations = doc.doc.len_ops();
    assert!(doc.capture_existing_text_position(a, 0).is_err());
    doc.doc.commit();
    assert!(
        matches!(meta.get(K_TEXT), Some(ValueOrContainer::Value(value)) if value == loro::LoroValue::from("wrong type"))
    );
    assert_eq!(doc.doc.len_ops(), operations);
    assert_eq!(doc.version(), version);
}

#[test]
fn read_only_capture_roundtrips_unicode_and_rejects_scalar_splits_without_mutation() {
    let (doc, a, _) = document();
    let version = doc.version();
    let operations = doc.doc.len_ops();
    for byte in [0, 1, 5, 6, 8, 11, 12] {
        let position = doc.capture_existing_text_position(a, byte).unwrap();
        assert_eq!(doc.resolve_text_position(&position).unwrap(), byte);
    }
    for byte in [2, 3, 4, 7, 9, 10] {
        assert!(doc.capture_existing_text_position(a, byte).is_err());
    }
    doc.doc.commit();
    assert_eq!(doc.doc.len_ops(), operations);
    assert_eq!(doc.version(), version);
}

#[test]
fn remote_cursor_adapter_preserves_unicode_direction_and_checks_actual_container() {
    let (doc, a, b) = document();
    let anchor = doc.capture_text_position(a, 11).unwrap();
    let focus = doc.capture_text_position(a, 1).unwrap();
    let before = doc.version();
    for position in [&anchor, &focus] {
        let decoded = doc
            .resolve_decoded_text_position(a, position.cursor.clone())
            .unwrap();
        assert_eq!(&decoded, position);
        assert!(
            doc.resolve_decoded_text_position(b, position.cursor.clone())
                .is_err()
        );
    }
    assert_eq!(doc.version(), before);
}

#[test]
fn a_cursor_cannot_resolve_in_a_different_claimed_node_or_create_missing_text() {
    let (doc, a, b) = document();
    let position = doc.capture_text_position(a, 5).unwrap();
    let before = doc.version();
    let mut forged = position.clone();
    forged.node = b;
    assert!(doc.resolve_text_position(&forged).is_err());
    assert_eq!(doc.resolve_text_position(&position).unwrap(), 5);
    assert_eq!(doc.version(), before);
    let meta = doc.nodes().get_meta(doc.tree_id(b).unwrap()).unwrap();
    meta.delete(K_TEXT).unwrap();
    doc.doc.commit();
    let before = doc.version();
    assert!(doc.resolve_text_position(&forged).is_err());
    assert!(meta.get(K_TEXT).is_none());
    assert_eq!(doc.version(), before);
}

#[test]
fn unicode_boundaries_and_backward_ranges_survive_remote_inserts() {
    let (mut doc, a, _) = document();
    for byte in [0, 1, 5, 6, 8, 11, 12] {
        let position = doc.capture_text_position(a, byte).unwrap();
        assert_eq!(doc.resolve_text_position(&position).unwrap(), byte);
    }
    for byte in [2, 3, 4, 7, 9, 10] {
        assert!(
            doc.capture_text_position(a, byte).is_err(),
            "interior UTF-8 offset {byte}"
        );
    }
    let range = doc.capture_text_range(a, 11, 1).unwrap();
    let mut peer = WorkspaceDoc::from_snapshot(&doc.export_snapshot().unwrap()).unwrap();
    peer.insert_text(a, 0, "🦀").unwrap();
    doc.import(&peer.export_all_updates().unwrap()).unwrap();
    assert_eq!(doc.resolve_text_range(&range).unwrap(), (15, 5));
}

#[test]
fn foreign_document_and_deleted_positions_are_not_retargeted() {
    let (mut doc, a, _) = document();
    let position = doc.capture_text_position(a, 5).unwrap();
    let (other, _, _) = document();
    assert!(other.resolve_text_position(&position).is_err());
    doc.trash(a, 1, None).unwrap();
    doc.delete_permanently(a).unwrap();
    assert!(doc.resolve_text_position(&position).is_err());
}
