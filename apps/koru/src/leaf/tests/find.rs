// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_core::schema::Parent;
use koru_core::{Attr, AttrValue, DocumentId, DocumentReference, Node};

#[test]
fn title_updates_reach_find_through_the_tab_host() {
    let mut ws = WorkspaceDoc::create(WorkspaceId::new(), "test").unwrap();
    let root = koru_workspace::document(&mut ws, "Notes").unwrap();
    let row = ws
        .insert(Parent::Node(root), Node::paragraph("").unwrap())
        .unwrap();
    let target = DocumentId::new();
    ws.insert_pill(
        row,
        0,
        &Attr::labelled(
            "document",
            AttrValue::Document(DocumentReference::new(target)),
            "Loading".to_owned(),
        ),
    )
    .unwrap();
    let mut leaf = Leaf::document(&ws, root);
    leaf.set_viewport(900.0, 500.0);
    assert!(leaf.key(&mut ws, &ch("f"), Some("f"), koru_keys::PRIMARY));
    assert!(leaf.key(
        &mut ws,
        &ch("priorities"),
        Some("priorities"),
        ModifiersState::empty()
    ));
    assert!(leaf.view().search_highlights.is_empty());
    assert!(leaf.set_entity_titles(
        &[(target.to_storage(), "Priorities Bot".to_owned())].into(),
        &Default::default(),
        &Default::default(),
    ));
    assert!(leaf.key(
        &mut ws,
        &Key::Named(winit::keyboard::NamedKey::ArrowDown),
        None,
        ModifiersState::empty()
    ));
    assert_eq!(leaf.view().search_highlights.len(), 1);
    assert_eq!(leaf.view().search_highlights[0].node, row);
}

#[test]
fn schedule_label_updates_reach_find_through_the_tab_host() {
    let mut ws = WorkspaceDoc::create(WorkspaceId::new(), "test").unwrap();
    let root = koru_workspace::document(&mut ws, "Notes").unwrap();
    let row = ws
        .insert(Parent::Node(root), Node::paragraph("").unwrap())
        .unwrap();
    let schedule = "00000000-0000-0000-0000-000000000123";
    ws.insert_pill(
        row,
        0,
        &Attr::labelled(
            koru_core::attributes::ROLE_SCHEDULE,
            AttrValue::Text(schedule.to_owned()),
            "Old name".to_owned(),
        ),
    )
    .unwrap();
    let mut leaf = Leaf::document(&ws, root);
    leaf.set_viewport(900.0, 500.0);
    assert!(leaf.key(&mut ws, &ch("f"), Some("f"), koru_keys::PRIMARY));
    assert!(leaf.key(
        &mut ws,
        &ch("review"),
        Some("review"),
        ModifiersState::empty()
    ));
    assert!(leaf.view().search_highlights.is_empty());
    assert!(
        leaf.set_schedule_pills(
            &[(
                koru_editor::pillinfo::schedule_entity_key(schedule),
                ("Daily review".to_owned(), false),
            )]
            .into()
        )
    );
    assert!(leaf.key(
        &mut ws,
        &Key::Named(winit::keyboard::NamedKey::ArrowDown),
        None,
        ModifiersState::empty()
    ));
    assert_eq!(leaf.view().search_highlights.len(), 1);
    assert_eq!(leaf.view().search_highlights[0].node, row);
}
