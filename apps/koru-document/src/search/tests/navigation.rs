// SPDX-License-Identifier: MPL-2.0

use super::*;

fn inline_hits() -> (WorkspaceDoc, Editor, LocalSearch, Vec<NodeId>) {
    let rows: Vec<_> = (0..110)
        .map(|index| {
            Node::paragraph(match index {
                0 | 30 | 60 => "",
                85 | 98 => "world in ordinary text",
                _ => "padding",
            })
            .unwrap()
        })
        .collect();
    let (mut ws, mut editor, mut search, ids) = document_editor(&rows);
    for index in [0, 30, 60] {
        add_document_pill(&mut ws, ids[index], "Hello world");
    }
    editor.body.rebuild(&ws);
    editor.set_viewport(900.0, 300.0);
    editor.reflow();
    search.query.set_text(&mut editor.view.engine, "world");
    (ws, editor, search, ids)
}

fn assert_active_visible(search: &LocalSearch, editor: &Editor) {
    let found = &search.matches[search.active.unwrap()];
    let row = editor.body.row(found.node).unwrap();
    let (mut top, mut bottom) = (row.y, row.y + row.height);
    if found.pill {
        let attr = row
            .runs
            .iter()
            .find(|run| run.range() == found.source)
            .unwrap()
            .pill
            .unwrap();
        let mut visited = false;
        koru_editor::rowlayout::visit_pills(
            row,
            &editor.view.engine.pills,
            |id, _, _, _, y, _, h| {
                if id == attr {
                    top = row.y + y;
                    bottom = top + h;
                    visited = true;
                }
            },
        );
        assert!(visited, "the active inline document must be laid out");
    }
    let visible_top = top - editor.view.scroll;
    let visible_bottom = bottom - editor.view.scroll;
    assert!(
        visible_top >= editor.view.chrome_h + theme::MARGIN_TOP - 0.01
            && visible_bottom <= editor.view.viewport.1 - editor.view.status_h - 8.0 + 0.01,
        "active hit {:?} must be visible: top={visible_top}, bottom={visible_bottom}, scroll={}",
        search.active,
        editor.view.scroll
    );
    assert!(!editor.view.active, "Find must retain keyboard focus");
}

#[test]
fn next_hit_reveals_inline_documents_and_wraps_back_to_the_first() {
    let (mut ws, mut editor, mut search, _) = inline_hits();
    search.open(&mut editor, false);
    assert_eq!(search.matches.len(), 5);
    assert_eq!(search.active, Some(0));
    for expected in [1, 2, 3, 4, 0] {
        assert!(search.key(
            &mut ws,
            &mut editor,
            &Key::Named(NamedKey::ArrowDown),
            None,
            ModifiersState::empty()
        ));
        assert_eq!(search.active, Some(expected));
        assert_active_visible(&search, &editor);
    }
}

#[test]
fn previous_hit_reveals_inline_documents_above_the_viewport() {
    let (mut ws, mut editor, mut search, ids) = inline_hits();
    editor.body.focus = editor.body.index_of(ids[98]).unwrap();
    search.open(&mut editor, false);
    assert_eq!(search.active, Some(4));
    for expected in [3, 2, 1, 0, 4] {
        assert!(search.key(
            &mut ws,
            &mut editor,
            &Key::Named(NamedKey::ArrowUp),
            None,
            ModifiersState::empty()
        ));
        assert_eq!(search.active, Some(expected));
        assert_active_visible(&search, &editor);
    }
}

#[test]
fn opening_find_reveals_an_offscreen_inline_document() {
    let (_ws, mut editor, mut search, ids) = inline_hits();
    editor.body.focus = editor.body.index_of(ids[30]).unwrap();
    editor.view.scroll = 0.0;
    search.open(&mut editor, false);
    assert_eq!(search.active, Some(1));
    assert_active_visible(&search, &editor);
}
