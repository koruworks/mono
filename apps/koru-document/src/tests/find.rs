// SPDX-License-Identifier: MPL-2.0

use super::*;

fn find(view: &mut BuiltInDocument, ws: &mut WorkspaceDoc, query: &str) {
    assert!(view.key(ws, &ch("f"), Some("f"), koru_keys::PRIMARY));
    assert!(view.key(ws, &ch(query), Some(query), ModifiersState::empty()));
}

#[test]
fn find_refreshes_when_an_inline_document_title_arrives() {
    let (mut ws, mut view) = document();
    let root = view.editor.body.root.unwrap();
    let row = ws
        .insert(Parent::Node(root), Node::paragraph("").unwrap())
        .unwrap();
    let target = koru_core::DocumentId::new();
    let attr = ws
        .insert_pill(
            row,
            0,
            &koru_core::Attr::labelled(
                "document",
                AttrValue::Document(koru_core::DocumentReference::new(target)),
                "Loading".to_owned(),
            ),
        )
        .unwrap();
    View::adopt(&mut view, &ws);
    View::set_viewport(&mut view, 900.0, 500.0);
    find(&mut view, &mut ws, "priorities");
    assert!(view.editor.view.search_highlights.is_empty());

    let titles = [(target.to_storage(), "Priorities Bot".to_owned())].into();
    let reflows = view.editor.view.reflows;
    assert!(view.set_entity_titles(&titles, &Default::default(), &Default::default()));
    assert_eq!(
        view.editor.body.row(row).unwrap().pills[&attr].label,
        "Priorities Bot"
    );
    assert_eq!(
        view.editor.view.reflows, reflows,
        "a label update does not lay out an unfocused tab"
    );
    assert!(
        view.editor.view.search_highlights.is_empty(),
        "matching waits until the tab is drawn or used"
    );
    assert!(view.key(
        &mut ws,
        &Key::Named(NamedKey::ArrowDown),
        None,
        ModifiersState::empty()
    ));
    let matches = &view.editor.view.search_highlights;
    assert_eq!(
        matches.len(),
        1,
        "the visible inline title must be findable immediately"
    );
    assert_eq!(matches[0].node, row);
    assert_eq!(matches[0].range, 0..koru_core::text::ANCHOR_STR.len());

    let titles = [(target.to_storage(), "Renamed Bot".to_owned())].into();
    assert!(view.set_entity_titles(&titles, &Default::default(), &Default::default()));
    assert!(view.key(
        &mut ws,
        &Key::Named(NamedKey::ArrowDown),
        None,
        ModifiersState::empty()
    ));
    assert!(
        view.editor.view.search_highlights.is_empty(),
        "a stale title must stop matching"
    );
}

fn scrolled_find() -> (WorkspaceDoc, BuiltInDocument, koru_core::AttrId, NodeId) {
    let (mut ws, mut view, attr, target) = document_with_pill();
    let root = view.editor.body.root.unwrap();
    for _ in 0..45 {
        ws.insert(Parent::Node(root), Node::paragraph("padding").unwrap())
            .unwrap();
    }
    ws.insert(
        Parent::Node(root),
        Node::paragraph("distant result").unwrap(),
    )
    .unwrap();
    View::adopt(&mut view, &ws);
    View::set_viewport(&mut view, 900.0, 400.0);
    find(&mut view, &mut ws, "distant");
    assert!(view.editor.view.scroll > 0.0);

    // Scroll back to the inline object while the search result stays active.
    view.editor.view.scroll = 0.0;
    view.editor.view.scroll_anim = None;
    (ws, view, attr, target)
}

#[test]
fn clicking_an_inline_object_with_find_open_uses_the_visible_page_position() {
    let (mut ws, mut view, attr, target) = scrolled_find();
    let (x, y) = pill_centre(&view, attr);
    assert!(view.mouse_down(&mut ws, x, y, false));
    assert!(!view.search.is_open());
    assert_eq!(
        view.editor.view.wants_open,
        Some((target, OpenWhere::SameTab))
    );
    assert_eq!(
        view.editor.view.scroll, 0.0,
        "dismissing Find must not scroll to its old result"
    );
}

#[test]
fn clicking_text_beside_an_inline_object_with_find_open_places_the_caret_there() {
    let (mut ws, mut view, attr, _) = scrolled_find();
    let row = view
        .editor
        .body
        .rows
        .iter()
        .find(|row| row.pills.contains_key(&attr))
        .unwrap()
        .id;
    let (_, y) = pill_centre(&view, attr);
    let x = view.editor.view.content_x + view.editor.body.row(row).unwrap().text_x() + 2.0;
    assert!(view.mouse_down(&mut ws, x, y, false));
    assert!(!view.search.is_open());
    assert_eq!(
        view.editor.body.focused_id(),
        Some(row),
        "the click must stay on the inline object's row"
    );
    assert_eq!(
        view.editor.view.scroll, 0.0,
        "dismissing Find must not scroll to its old result"
    );
}

#[test]
fn right_clicking_an_inline_object_with_find_open_opens_its_menu() {
    let (mut ws, mut view, attr, target) = scrolled_find();
    let (x, y) = pill_centre(&view, attr);
    assert!(View::context_menu(&mut view, &mut ws, x, y));
    assert!(!view.search.is_open());
    assert_eq!(view.editor.view.scroll, 0.0);
    let shape = view.menu_shape();
    assert!(matches!(&shape[0], menu::Row::Item { label, .. } if label.as_ref() == "Open"));
    view.choose_menu(&mut ws, 0, None);
    assert_eq!(
        view.editor.view.wants_open,
        Some((target, OpenWhere::SameTab))
    );
}
