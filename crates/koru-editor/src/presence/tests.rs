// SPDX-License-Identifier: MPL-2.0
use super::*;
use koru_core::{Node, Parent};
use koru_draw::{text::TextEngine, theme};

fn document() -> (WorkspaceDoc, DocumentScope, [NodeId; 3]) {
    let scope = DocumentScope {
        workspace: WorkspaceId::new(),
        document: DocumentId::new(),
    };
    let mut doc = WorkspaceDoc::create(scope.workspace, "shared").unwrap();
    doc.stamp_document_id(scope.document).unwrap();
    let a = doc
        .insert(
            Parent::Root,
            Node::paragraph("a😀e\u{301} 文 first line with wrapping words").unwrap(),
        )
        .unwrap();
    let b = doc
        .insert(
            Parent::Root,
            Node::paragraph("middle row with more wrapping words").unwrap(),
        )
        .unwrap();
    let c = doc
        .insert(Parent::Root, Node::paragraph("終わり 🦀 last").unwrap())
        .unwrap();
    (doc, scope, [a, b, c])
}
fn prepared(doc: &WorkspaceDoc) -> (Body, TextEngine) {
    let mut body = Body::new(doc);
    let mut engine = TextEngine::new();
    rowlayout::reflow(&mut engine, &mut body, 300., 0., 0., 2000.);
    (body, engine)
}
fn range(doc: &WorkspaceDoc, anchor: NodeId, a: usize, focus: NodeId, f: usize) -> RemoteSelection {
    RemoteSelection::Text(StableTextRange {
        anchor: doc.capture_text_position(anchor, a).unwrap(),
        focus: doc.capture_text_position(focus, f).unwrap(),
    })
}

#[test]
fn structural_mapping_is_shared_and_text_only_refresh_does_not_rebuild_it() {
    let (mut doc, scope, [a, _, _]) = document();
    let (mut body, mut engine) = prepared(&doc);
    let index = BodyIndex::new(scope, &body);
    assert!(Rc::ptr_eq(&index.rows, &body.presence_rows));
    let mapping = body.presence_rows.clone();
    doc.insert_text(a, 0, "x").unwrap();
    body.defer_pending(&doc);
    body.catch_up(&doc);
    assert!(Rc::ptr_eq(&mapping, &body.presence_rows));
    rowlayout::reflow(&mut engine, &mut body, 300., 0., 0., 2000.);
    assert!(
        index
            .resolve(scope, &doc, &body, &range(&doc, a, 1, a, 6))
            .is_some()
    );
    let added = doc
        .insert(Parent::Root, Node::paragraph("new row").unwrap())
        .unwrap();
    body.rebuild(&doc);
    rowlayout::reflow(&mut engine, &mut body, 300., 0., 0., 2000.);
    assert!(!Rc::ptr_eq(&mapping, &body.presence_rows));
    let selection = range(&doc, added, 0, added, 0);
    assert!(index.resolve(scope, &doc, &body, &selection).is_none());
    assert!(
        BodyIndex::new(scope, &body)
            .resolve(scope, &doc, &body, &selection)
            .is_some()
    );
}

#[test]
fn empty_rebuild_replaces_mapping_without_consuming_host_structural_signal() {
    let (doc, scope, [a, _, _]) = document();
    let (mut body, _) = prepared(&doc);
    let old = BodyIndex::new(scope, &body);
    let _ = body.take_structure_dirty();
    body.root = Some(NodeId::new());
    body.rebuild(&doc);
    assert!(body.rows.is_empty());
    assert!(body.presence_rows.is_empty());
    assert!(
        old.resolve(scope, &doc, &body, &range(&doc, a, 0, a, 0))
            .is_none()
    );
    let _ = BodyIndex::new(scope, &body);
    assert!(body.take_structure_dirty());
}

#[test]
fn equal_multi_peer_versions_with_different_map_order_resolve_the_same_selection() {
    let (mut doc, scope, [a, _, _]) = document();
    let mut peer = WorkspaceDoc::from_snapshot(&doc.export_snapshot().unwrap()).unwrap();
    peer.insert_text(a, 0, "peer ").unwrap();
    doc.import(&peer.export_all_updates().unwrap()).unwrap();
    let version = doc.version();
    let entries: Vec<_> = version.iter().map(|(&peer, &end)| (peer, end)).collect();
    assert!(entries.len() >= 2);

    // The pinned Loro encoding is a postcard map of u64 peers to i32 ends.
    // Assemble the same map in both orders, rather than relying on randomized
    // HashMap iteration to happen to produce different encodings in this test.
    fn varint(bytes: &mut Vec<u8>, mut value: u64) {
        while value >= 128 {
            bytes.push((value as u8 & 127) | 128);
            value >>= 7;
        }
        bytes.push(value as u8);
    }
    fn encoded(entries: impl Iterator<Item = (u64, i32)>, len: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        varint(&mut bytes, len as u64);
        for (peer, end) in entries {
            assert!(end >= 0);
            varint(&mut bytes, peer);
            varint(&mut bytes, (end as u64) << 1);
        }
        bytes
    }
    let forward = encoded(entries.iter().copied(), entries.len());
    let reverse = encoded(entries.iter().rev().copied(), entries.len());
    assert_ne!(forward, reverse);
    let alternate = if forward != version.encode() {
        forward
    } else {
        reverse
    };
    assert_ne!(alternate, version.encode());
    assert!(doc.matches_version(&alternate));
    let (mut body, engine) = prepared(&doc);
    body.synced_version = Some(alternate);
    let projection = BodyIndex::new(scope, &body)
        .resolve(scope, &doc, &body, &range(&doc, a, 0, a, 5))
        .expect("equal causal state is ready regardless of map encoding order");
    assert!(
        geometry(scope, &body, &engine.pills, &projection, 0..3, 0., 300.)
            .caret
            .is_some()
    );
    body.synced_version = Some(vec![255]);
    assert!(
        BodyIndex::new(scope, &body)
            .resolve(scope, &doc, &body, &range(&doc, a, 0, a, 5))
            .is_none()
    );
}

#[test]
fn reversed_unicode_multiline_selection_uses_cached_geometry_and_preserves_local_editing() {
    let (mut doc, scope, [a, _, c]) = document();
    doc.enable_undo();
    let undo = (doc.can_undo(), doc.can_redo());
    let (mut body, mut engine) = prepared(&doc);
    body.focus = 1;
    body.anchor = Some(a);
    let local = body
        .rows
        .iter()
        .map(|r| {
            (
                r.selection.anchor().index(),
                r.selection.focus().index(),
                r.shaped,
                r.selected,
            )
        })
        .collect::<Vec<_>>();
    let version = doc.version();
    let input = range(&doc, c, 10, a, 5);
    let index = BodyIndex::new(scope, &body);
    let projection = index.resolve(scope, &doc, &body, &input).unwrap();
    let ResolvedSelection::Text { anchor, focus } = projection.selection() else {
        panic!("text selection")
    };
    assert!(anchor.row > focus.row);
    assert_eq!(focus.byte, 5);
    let geometry = geometry(
        scope,
        &body,
        &engine.pills,
        &projection,
        0..body.rows.len(),
        0.,
        300.,
    );
    assert!(geometry.selection.len() >= 3);
    let caret = geometry.caret.unwrap();
    let row = &body.rows[focus.row];
    let expected = rowlayout::caret_geometry_at(row, &engine.pills, 5, theme::caret_w());
    let (baseline, rise, descent) = TextEngine::line_ink(&row.layout, expected);
    let expected = theme::caret_rect(expected, baseline, rise, descent, row.text_x(), row.y);
    assert_eq!(caret.x, expected.x0 as f32);
    assert_eq!(caret.y, expected.y0 as f32);
    assert_eq!(caret.w, expected.width() as f32);
    assert_eq!(caret.h, expected.height() as f32);
    assert_eq!(geometry.label_anchor, Some(caret));
    let mut painter = NamedCaret::default();
    let mut scene = vello::Scene::new();
    let appearance = Appearance {
        public_name: "Confirmed person",
        show_name: true,
        caret: theme::caret_color().color(),
        selection: theme::selection_color(),
    };
    assert!(
        painter
            .draw(
                &mut scene,
                vello::kurbo::Affine::IDENTITY,
                &mut engine,
                &geometry,
                &appearance,
                Rect::new(0., 0., 300., 2000.)
            )
            .is_some()
    );
    assert_eq!(
        local,
        body.rows
            .iter()
            .map(|r| (
                r.selection.anchor().index(),
                r.selection.focus().index(),
                r.shaped,
                r.selected
            ))
            .collect::<Vec<_>>()
    );
    assert_eq!(body.focus, 1);
    assert_eq!(body.anchor, Some(a));
    assert_eq!(doc.version(), version);
    assert_eq!((doc.can_undo(), doc.can_redo()), undo);
}

#[test]
fn stale_document_and_layout_projections_hide_until_refreshed_without_a_new_remote_event() {
    let (mut doc, scope, [a, _, _]) = document();
    let (mut body, mut engine) = prepared(&doc);
    let input = range(&doc, a, 5, a, 8);
    let index = BodyIndex::new(scope, &body);
    let first = index.resolve(scope, &doc, &body, &input).unwrap();
    doc.insert_text(a, 0, "🦀").unwrap();
    assert!(index.resolve(scope, &doc, &body, &input).is_none());
    body.rebuild(&doc);
    rowlayout::reflow(&mut engine, &mut body, 300., 0., 0., 2000.);
    assert_eq!(
        geometry(
            scope,
            &body,
            &engine.pills,
            &first,
            0..body.rows.len(),
            0.,
            300.
        ),
        Geometry::default()
    );
    let current = index.resolve(scope, &doc, &body, &input).unwrap();
    let ResolvedSelection::Text { focus, .. } = current.selection() else {
        panic!("text")
    };
    assert_eq!(focus.byte, 12);
    body.invalidate();
    rowlayout::reflow(&mut engine, &mut body, 500., 0., 0., 2000.);
    assert_eq!(
        geometry(
            scope,
            &body,
            &engine.pills,
            &current,
            0..body.rows.len(),
            0.,
            500.
        ),
        Geometry::default()
    );
    let refreshed = index.resolve(scope, &doc, &body, &input).unwrap();
    assert!(
        geometry(
            scope,
            &body,
            &engine.pills,
            &refreshed,
            0..body.rows.len(),
            0.,
            500.
        )
        .caret
        .is_some()
    );
}

#[test]
fn inline_pill_and_reversed_multibyte_range_match_the_existing_local_caret_geometry() {
    use koru_core::{
        Ref,
        node::{Attr, AttrValue},
    };
    use parley::{
        editing::{Cursor, Selection},
        layout::Affinity,
    };
    let (mut doc, scope, [a, b, _]) = document();
    doc.insert_pill(a, 0, &Attr::new("ref", AttrValue::Ref(Ref::new(b))))
        .unwrap();
    let (mut body, engine) = prepared(&doc);
    let index = BodyIndex::new(scope, &body);
    let input = range(&doc, a, 8, a, 0);
    let projection = index.resolve(scope, &doc, &body, &input).unwrap();
    let i = body.rows.iter().position(|r| r.id == a).unwrap();
    let row = &mut body.rows[i];
    row.selection = Selection::from_byte_index(&row.layout, 8, Affinity::Downstream)
        .extend(Cursor::from_byte_index(&row.layout, 0, Affinity::Upstream));
    let local = rowlayout::caret_geometry(row, &engine.pills, theme::caret_w());
    let remote = geometry(
        scope,
        &body,
        &engine.pills,
        &projection,
        0..body.rows.len(),
        0.,
        300.,
    )
    .caret
    .unwrap();
    let row = &body.rows[i];
    let (baseline, rise, descent) = TextEngine::line_ink(&row.layout, local);
    let local = theme::caret_rect(local, baseline, rise, descent, row.text_x(), row.y);
    assert_eq!(remote.x, local.x0 as f32);
    assert_eq!(remote.y, local.y0 as f32);
    assert_eq!(remote.w, local.width() as f32);
    assert_eq!(remote.h, local.height() as f32);
    assert_eq!(body.rows[i].selection.anchor().index(), 8);
    assert_eq!(body.rows[i].selection.focus().index(), 0);
}

#[test]
fn foreign_tab_scope_never_reuses_the_current_document_projection() {
    let (doc, scope, [a, _, _]) = document();
    let (body, engine) = prepared(&doc);
    let input = range(&doc, a, 1, a, 5);
    let index = BodyIndex::new(scope, &body);
    let foreign = DocumentScope {
        workspace: scope.workspace,
        document: DocumentId::new(),
    };
    assert!(index.resolve(foreign, &doc, &body, &input).is_none());
    let projection = index.resolve(scope, &doc, &body, &input).unwrap();
    assert_eq!(
        geometry(
            foreign,
            &body,
            &engine.pills,
            &projection,
            0..body.rows.len(),
            0.,
            300.
        ),
        Geometry::default()
    );
}

#[test]
fn moved_nodes_need_a_refreshed_index_and_are_never_retargeted_to_the_old_row() {
    let (mut doc, scope, [a, _, c]) = document();
    let (mut body, mut engine) = prepared(&doc);
    let input = range(&doc, c, 0, c, 3);
    let index = BodyIndex::new(scope, &body);
    doc.move_node(c, Parent::Root, 0).unwrap();
    body.rebuild(&doc);
    rowlayout::reflow(&mut engine, &mut body, 300., 0., 0., 2000.);
    assert!(index.resolve(scope, &doc, &body, &input).is_none());
    let current = BodyIndex::new(scope, &body)
        .resolve(scope, &doc, &body, &input)
        .unwrap();
    let ResolvedSelection::Text { focus, .. } = current.selection() else {
        panic!("text")
    };
    assert_eq!(body.rows[focus.row].id, c);
    assert_ne!(body.rows[focus.row].id, a);
}

#[test]
fn non_adjacent_block_selection_has_its_own_focus_and_does_not_select_intervening_rows() {
    let (doc, scope, [a, _, c]) = document();
    let (body, engine) = prepared(&doc);
    let input = RemoteSelection::Blocks {
        nodes: vec![a, c],
        focus: Some(c),
    };
    let projection = BodyIndex::new(scope, &body)
        .resolve(scope, &doc, &body, &input)
        .unwrap();
    let geometry = geometry(
        scope,
        &body,
        &engine.pills,
        &projection,
        0..body.rows.len(),
        0.,
        300.,
    );
    assert_eq!(geometry.selection.len(), 2);
    assert!(geometry.caret.is_none());
    assert!(geometry.label_anchor.is_some());
    assert!(!body.rows.iter().any(|r| r.selected));
}

#[test]
fn clearing_an_expired_source_cannot_keep_a_named_caret_alive_in_the_painter_cache() {
    let (doc, scope, [a, _, _]) = document();
    let (body, mut engine) = prepared(&doc);
    let projection = BodyIndex::new(scope, &body)
        .resolve(scope, &doc, &body, &range(&doc, a, 0, a, 1))
        .unwrap();
    let appearance = Appearance {
        public_name: "Confirmed person",
        show_name: true,
        caret: theme::caret_color().color(),
        selection: theme::selection_color(),
    };
    let mut painter = NamedCaret::default();
    let mut scene = vello::Scene::new();
    let viewport = Rect::new(0., 0., 300., 2000.);
    let geometry = geometry(
        scope,
        &body,
        &engine.pills,
        &projection,
        0..body.rows.len(),
        0.,
        300.,
    );
    assert!(
        painter
            .draw(
                &mut scene,
                vello::kurbo::Affine::IDENTITY,
                &mut engine,
                &geometry,
                &appearance,
                viewport
            )
            .is_some()
    );
    assert!(
        painter
            .draw(
                &mut scene,
                vello::kurbo::Affine::IDENTITY,
                &mut engine,
                &Geometry::default(),
                &appearance,
                viewport
            )
            .is_none()
    );
}

#[test]
fn remote_picture_selection_uses_aligned_picture_bounds_without_row_fill() {
    let (doc, scope, [a, _, _]) = document();
    for align in [
        koru_core::node::Align::Start,
        koru_core::node::Align::Center,
        koru_core::node::Align::End,
    ] {
        let (mut body, engine) = prepared(&doc);
        body.rows[0].image = Some(crate::paragraph::ImageRef {
            hash: koru_core::BlobHash("fixture".into()),
            mime: "image/png".into(),
            width: Some(80),
            height: Some(40),
            display: None,
        });
        body.rows[0].align = align;
        let input = RemoteSelection::Blocks {
            nodes: vec![a],
            focus: Some(a),
        };
        let projection = BodyIndex::new(scope, &body)
            .resolve(scope, &doc, &body, &input)
            .unwrap();
        let result = geometry(
            scope,
            &body,
            &engine.pills,
            &projection,
            0..body.rows.len(),
            12.,
            300.,
        );
        let (x, w, h) =
            rowlayout::image_display_box(body.rows[0].image.as_ref().unwrap(), align, 300.);
        let expected = Rect::new(x, body.rows[0].y - 12., w, h);
        assert_eq!(result.pictures, vec![expected]);
        assert!(result.selection.is_empty());
        assert_eq!(result.label_anchor, Some(expected));
        assert!(!body.rows[0].selected);
    }
}

#[test]
fn pointer_in_blank_pane_space_keeps_the_last_document_anchor() {
    let (doc, _, [_, _, last]) = document();
    let (body, _) = prepared(&doc);
    let row = body.rows.last().unwrap();
    let x = -40.;
    let y = row.y + row.height + 300.;
    assert_eq!(
        pointer_anchor(&body, x, y),
        Some((last, x - row.text_x(), y - row.y))
    );
    let first = &body.rows[0];
    assert_eq!(
        pointer_anchor(&body, 12., first.y + 1.),
        Some((first.id, 12. - first.text_x(), 1.))
    );
}

#[test]
fn remote_diagram_selection_frames_the_displayed_panel_without_row_fill() {
    let (doc, scope, [node, _, _]) = document();
    let (mut body, engine) = prepared(&doc);
    body.rows[0].kind = koru_core::Kind::Code;
    body.rows[0].diagram = Some(crate::diagram::DiagramRowState {
        open: false,
        pending: true,
        empty: false,
        reason: None,
        drawing: None,
        last_good: false,
        shown: 0,
    });
    let input = RemoteSelection::Blocks {
        nodes: vec![node],
        focus: Some(node),
    };
    let projection = BodyIndex::new(scope, &body)
        .resolve(scope, &doc, &body, &input)
        .unwrap();
    for width in [300., 900.] {
        let result = geometry(
            scope,
            &body,
            &engine.pills,
            &projection,
            0..body.rows.len(),
            12.,
            width,
        );
        let expected = rowlayout::code_panel_rect(&body.rows[0], width, body.rows[0].y - 12.);
        assert_eq!(result.diagrams, vec![expected]);
        assert!(result.selection.is_empty());
        assert!(result.pictures.is_empty());
        assert_eq!(result.label_anchor, Some(expected));
    }
}
