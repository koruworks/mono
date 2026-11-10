// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::node::AttrValue;

fn source() -> WorkspaceDoc {
    WorkspaceDoc::create(WorkspaceId::new(), "Attachments").unwrap()
}

#[test]
fn a_system_marker_cannot_be_certified_as_an_empty_node_document() {
    for schema in [1, 2] {
        let doc = LoroDoc::new();
        doc.get_map(C_META)
            .insert("system_schema_version", schema)
            .unwrap();
        doc.commit();
        assert!(WorkspaceDoc::audit_attachment_document(doc).is_err());
    }
    let ws = source();
    ws.doc
        .get_map(C_META)
        .insert("system_schema_version", 1)
        .unwrap();
    assert!(WorkspaceDoc::audit_attachment_document(ws.doc).is_err());
}
fn image(ws: &mut WorkspaceDoc) -> NodeId {
    let mut node = Node::image(
        BlobHash(format!("b3:{}", "ab".repeat(32))),
        "image/png",
        None,
        None,
    )
    .unwrap();
    if let Content::Blob { attrs, .. } = &mut node.content {
        attrs.push(Attr::new("label", AttrValue::Text("Picture".into())));
    }
    ws.insert(Parent::Root, node).unwrap()
}

#[test]
fn ordinary_mergeable_attributes_are_children_not_unsupported_roots() {
    let mut ws = source();
    image(&mut ws);
    let mut task = Node::task("Work").unwrap();
    if let Content::Text { attrs, .. } = &mut task.content {
        attrs.push(Attr::new("label", AttrValue::Text("Task".into())));
    }
    ws.insert(Parent::Root, task).unwrap();
    assert_eq!(
        WorkspaceDoc::audit_attachment_document(ws.doc.fork())
            .unwrap()
            .len(),
        1
    );
    ws.doc.get_map("unknown_root").insert("x", 1).unwrap();
    ws.doc.commit();
    assert!(WorkspaceDoc::audit_attachment_document(ws.doc.fork()).is_err());
}

#[test]
fn current_bin_included_but_deleted_history_and_embeds_are_not_followed() {
    let mut ws = source();
    assert!(ws.strict_attachment_references().unwrap().is_empty());
    let id = image(&mut ws);
    let expected = ws.strict_attachment_references().unwrap();
    assert_eq!(expected.len(), 1);
    ws.trash(id, 1, None).unwrap();
    assert_eq!(ws.strict_attachment_references().unwrap(), expected);
    ws.delete(id).unwrap();
    assert!(ws.strict_attachment_references().unwrap().is_empty());
    let id = image(&mut ws);
    let meta = ws.nodes().get_meta(ws.tree_id(id).unwrap()).unwrap();
    meta.insert(K_EMBED, NodeId::new().to_storage()).unwrap();
    ws.doc.commit();
    assert!(
        ws.strict_attachment_references().unwrap().is_empty(),
        "dormant blob beneath embed grants nothing"
    );
}

#[test]
fn raw_identity_and_locator_damage_cannot_disappear_in_tolerant_reindex() {
    for damage in 0..8 {
        let mut ws = source();
        let id = image(&mut ws);
        let meta = ws.nodes().get_meta(ws.tree_id(id).unwrap()).unwrap();
        match damage {
            0 => {
                meta.delete(K_ID).unwrap();
            }
            1 => {
                let other = ws.nodes().create(TreeParentId::Root).unwrap();
                let mut duplicate = Node::paragraph("duplicate").unwrap();
                duplicate.id = id;
                write_node(&ws.nodes().get_meta(other).unwrap(), &duplicate).unwrap();
            }
            2 => {
                meta.insert(K_BLOB, 7).unwrap();
            }
            3 => {
                meta.insert(K_BLOB, "").unwrap();
            }
            4 => {
                meta.insert(K_KIND, "future-node").unwrap();
            }
            5 => {
                ws.doc.get_map(C_META).insert(K_SCHEMA, i64::MAX).unwrap();
            }
            6 => {
                ws.doc.get_map(C_META).insert(K_SCHEMA, "future").unwrap();
            }
            7 => {
                ws.doc
                    .get_map(C_META)
                    .insert_container(K_SCHEMA, loro::LoroMap::new())
                    .unwrap();
            }
            _ => unreachable!(),
        }
        ws.doc.commit();
        let adopted = WorkspaceDoc::adopt(ws.doc.fork()).unwrap();
        assert!(
            adopted.strict_attachment_references().is_err(),
            "damage {damage}"
        );
    }
}

#[test]
fn legacy_trees_are_not_certified_as_empty_current_content() {
    let doc = LoroDoc::new();
    let tree = doc.get_tree(C_LIBRARY);
    let tid = tree.create(TreeParentId::Root).unwrap();
    write_node(
        &tree.get_meta(tid).unwrap(),
        &Node::paragraph("legacy").unwrap(),
    )
    .unwrap();
    doc.commit();
    assert!(
        WorkspaceDoc::adopt(doc)
            .unwrap()
            .strict_attachment_references()
            .is_err()
    );
}

#[test]
fn wrong_and_conflicting_root_types_refuse_before_tolerant_adoption() {
    for both in [false, true] {
        for name in [C_META, C_NODES] {
            let doc = LoroDoc::new();
            doc.get_text(name).insert(0, "malformed root").unwrap();
            if both {
                if name == C_META {
                    doc.get_map(name).insert(K_SCHEMA, 1).unwrap();
                } else {
                    doc.get_tree(name).create(TreeParentId::Root).unwrap();
                }
            }
            doc.commit();
            assert!(WorkspaceDoc::audit_attachment_document(doc).is_err());
        }
    }
}
