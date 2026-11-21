// SPDX-License-Identifier: MPL-2.0

//! The layer through the editor's real frame: what a remote caret costs, and
//! what makes a stationary one move.
use super::*;
use crate::{Editing, Editor, draw};
use koru_core::{Node, Parent};

const PEER: [u8; 32] = [7; 32];
/// The host's bound on peers per document.
const CAP: usize = 128;

fn shared() -> (WorkspaceDoc, DocumentScope, [NodeId; 2]) {
    let scope = DocumentScope {
        workspace: WorkspaceId::new(),
        document: DocumentId::new(),
    };
    let mut doc = WorkspaceDoc::create(scope.workspace, "shared").unwrap();
    doc.stamp_document_id(scope.document).unwrap();
    let a = doc
        .insert(Parent::Root, Node::paragraph("first row of words").unwrap())
        .unwrap();
    let b = doc
        .insert(Parent::Root, Node::paragraph("second row").unwrap())
        .unwrap();
    (doc, scope, [a, b])
}

fn caret_at(doc: &WorkspaceDoc, node: NodeId, byte: usize) -> RemoteSelection {
    let at = || doc.capture_text_position(node, byte).unwrap();
    RemoteSelection::Text(StableTextRange {
        anchor: at(),
        focus: at(),
    })
}

fn peer(selection: Option<RemoteSelection>, name: Option<&str>) -> PeerPresentation {
    PeerPresentation {
        key: PEER,
        public_name: name.map(Into::into),
        icon: Some("🦊".into()),
        show_name: true,
        color: Some("blue".into()),
        selection,
    }
}

/// One real editor frame, with the layer as its content-stage painter.
fn paint(editor: &mut Editor, layer: &mut Layer, doc: &WorkspaceDoc) {
    draw::frame_with_content(
        &mut vello::Scene::new(),
        vello::kurbo::Affine::IDENTITY,
        editor,
        &koru_draw::image::ImageCache::new(),
        draw::Frame {
            caret_on: true,
            pointer: (-1., -1.),
            placeholder: "",
            title_placeholder: "",
            status: ("", ""),
        },
        |scene, root, body, view| layer.draw(scene, root, doc, body, view, "Unnamed"),
        |_, _, _, _| {},
    );
}

fn caret(layer: &Layer) -> Option<Rect> {
    layer.geometry(PEER).and_then(|geometry| geometry.caret)
}

#[test]
fn a_remote_caret_paints_from_cached_geometry_and_never_reflows_the_document() {
    let (doc, scope, [a, _]) = shared();
    let mut editor = Editor::over(&doc);
    editor.set_viewport(600., 400.);
    let mut layer = Layer::default();
    paint(&mut editor, &mut layer, &doc);
    let settled = editor.view.reflows;

    assert!(layer.retain(scope, &[PEER], CAP));
    assert!(layer.set_peer(peer(Some(caret_at(&doc, a, 5)), Some("Ada")), CAP));
    for _ in 0..6 {
        paint(&mut editor, &mut layer, &doc);
    }
    assert_eq!(
        editor.view.reflows, settled,
        "drawing a remote caret must not reflow the document"
    );
    assert!(caret(&layer).is_some(), "the caret was projected");
    assert_eq!(
        layer.refreshes, 1,
        "settled frames reuse the projected geometry"
    );

    // An old size cache must refresh even while the peer is stationary.
    // Arm the stale state directly without changing process-global settings.
    layer.caret_size = Some((0., 0.));
    paint(&mut editor, &mut layer, &doc);
    assert_eq!(layer.refreshes, 2);
    assert_eq!(editor.view.reflows, settled);
    paint(&mut editor, &mut layer, &doc);
    assert_eq!(layer.refreshes, 2, "the new size is cached");

    // Remote motion changes the geometry, still without a reflow.
    let before = caret(&layer).unwrap();
    layer.set_selection(PEER, Some(caret_at(&doc, a, 12)));
    paint(&mut editor, &mut layer, &doc);
    assert_eq!(editor.view.reflows, settled);
    assert!(caret(&layer).unwrap().x > before.x, "the caret moved right");
}

#[test]
fn a_stationary_caret_follows_its_text_when_the_body_changes() {
    let (mut doc, scope, [a, _]) = shared();
    let mut editor = Editor::over(&doc);
    editor.set_viewport(600., 400.);
    let mut layer = Layer::default();
    assert!(layer.retain(scope, &[PEER], CAP));
    assert!(layer.set_peer(peer(Some(caret_at(&doc, a, 5)), Some("Ada")), CAP));
    paint(&mut editor, &mut layer, &doc);
    let before = caret(&layer).expect("projected");
    let refreshed = layer.refreshes;

    // A local edit before the remote caret: the stable cursor keeps its place
    // in the text, so the caret moves right without any new remote event.
    doc.insert_text(a, 0, "inserted ").unwrap();
    editor.body.defer_pending(&doc);
    editor.body.catch_up(&doc);
    paint(&mut editor, &mut layer, &doc);
    assert!(layer.refreshes > refreshed, "a body change reprojects");
    let after = caret(&layer).expect("still projected");
    assert!(
        after.x > before.x,
        "{after:?} should be right of {before:?}"
    );
}

#[test]
fn a_peer_with_no_signed_name_keeps_its_caret_and_a_cleared_peer_keeps_nothing() {
    let (doc, scope, [_, b]) = shared();
    let mut editor = Editor::over(&doc);
    editor.set_viewport(600., 400.);
    let mut layer = Layer::default();
    assert!(layer.retain(scope, &[PEER], CAP));
    assert!(layer.set_peer(peer(Some(caret_at(&doc, b, 3)), None), CAP));
    paint(&mut editor, &mut layer, &doc);
    assert!(
        caret(&layer).is_some(),
        "missing appearance is a placeholder label, not a hidden caret"
    );

    layer.set_selection(PEER, None);
    paint(&mut editor, &mut layer, &doc);
    assert_eq!(layer.geometry(PEER), Some(&Geometry::default()));

    assert!(layer.retain(scope, &[], CAP));
    assert_eq!(layer.geometry(PEER), None, "a departed peer is removed");
}

#[test]
fn a_layer_for_another_document_paints_nothing_over_this_one() {
    let (doc, _, [a, _]) = shared();
    let (other, other_scope, _) = shared();
    let mut editor = Editor::over(&doc);
    editor.set_viewport(600., 400.);
    let mut layer = Layer::default();
    assert!(layer.retain(other_scope, &[PEER], CAP));
    // A selection captured in this document, under the other one's scope.
    assert!(layer.set_peer(peer(Some(caret_at(&doc, a, 2)), Some("Ada")), CAP));
    paint(&mut editor, &mut layer, &doc);
    assert_eq!(layer.refreshes, 0, "a foreign scope is never projected");
    assert_eq!(caret(&layer), None);
    // And under its own document the foreign position does not resolve.
    let mut foreign = Editor::over(&other);
    foreign.set_viewport(600., 400.);
    paint(&mut foreign, &mut layer, &other);
    assert_eq!(caret(&layer), None);
}

/// Rows move in two places: a counted reflow, and shaping one off-band row
/// on demand (navigation), which re-positions the rows after it without a
/// reflow. Both count as a new placement, which is what the layer keys on.
#[test]
fn shaping_one_row_on_demand_counts_as_a_new_placement() {
    let mut doc = WorkspaceDoc::create(WorkspaceId::new(), "long").unwrap();
    for i in 0..400 {
        doc.insert(
            Parent::Root,
            Node::paragraph(&format!(
                "row {i}, with enough words in it to wrap twice over"
            ))
            .unwrap(),
        )
        .unwrap();
    }
    let mut editor = Editor::over(&doc);
    editor.set_viewport(300., 200.);
    let last = editor.body.rows.len() - 1;
    assert!(
        editor.body.rows[last].dirty,
        "an off-band row is an estimate"
    );
    let (reflows, positioned) = (editor.view.reflows, editor.view.positioned);
    editor.shape_row_now(last);
    assert!(!editor.body.rows[last].dirty);
    assert_eq!(editor.view.reflows, reflows, "not a counted reflow");
    assert!(editor.view.positioned > positioned, "but a new placement");
}

#[test]
fn content_pointer_tracks_the_same_text_after_wrapping_without_reflowing() {
    let (mut doc, _, [node, _]) = shared();
    doc.insert_text(
        node,
        0,
        "A long sentence with enough words to wrap differently in two windows. ",
    )
    .unwrap();
    let mut editor = Editor::over(&doc);
    editor.set_viewport(800., 600.);
    let mut layer = Layer::default();
    paint(&mut editor, &mut layer, &doc);
    let row = editor.body.rows.iter().find(|row| row.id == node).unwrap();
    let cursor = parley::editing::Cursor::from_byte_index(
        &row.layout,
        50,
        parley::layout::Affinity::Downstream,
    );
    let bb = cursor.geometry(&row.layout, 0.);
    let at = (
        editor.view.content_x + row.text_x() + bb.x0 as f32 + 0.2,
        row.y - editor.view.scroll + ((bb.y0 + bb.y1) * 0.5) as f32,
    );
    let anchor = content_pointer_at(&editor.body, &editor.view, at.0, at.1).unwrap();
    let first = content_pointer_position(&editor.body, &editor.view, anchor).unwrap();
    assert!((first.0 - at.0).abs() < 0.01 && (first.1 - at.1).abs() < 0.01);
    editor.set_viewport(260., 600.);
    paint(&mut editor, &mut layer, &doc);
    let reflows = editor.view.reflows;
    let second = content_pointer_position(&editor.body, &editor.view, anchor).unwrap();
    assert!(second.1 > first.1, "the pointed-at text wrapped lower");
    assert_eq!(editor.view.reflows, reflows, "projection never reflows");
    let PointerAnchor::Text { byte, .. } = anchor else {
        panic!("text anchor");
    };
    assert_eq!(byte, 50);
    assert!(
        content_pointer_at(&editor.body, &editor.view, 100., 550.).is_some(),
        "blank space below the document remains anchored to its last row"
    );
}

#[test]
fn whitespace_pointer_stays_with_text_across_different_viewports_and_scroll() {
    let (doc, _, [_, node]) = shared();
    let mut sender = Editor::over(&doc);
    let mut receiver = Editor::over(&doc);
    sender.set_viewport(600., 400.);
    receiver.set_viewport(900., 700.);
    paint(&mut sender, &mut Layer::default(), &doc);
    paint(&mut receiver, &mut Layer::default(), &doc);
    sender.view.scroll = 30.;
    receiver.view.scroll = 4.;
    let row = sender.body.rows.iter().find(|row| row.id == node).unwrap();
    let other = receiver
        .body
        .rows
        .iter()
        .find(|row| row.id == node)
        .unwrap();
    let expected_shift = other.y - receiver.view.scroll - (row.y - sender.view.scroll);
    let reflows = receiver.view.reflows;
    for dx in [-30., 20., row.layout.width() + 80.] {
        for dy in [row.height - 1., row.height + 1., row.height + 100.] {
            let at = (
                sender.view.content_x + row.text_x() + dx,
                row.y - sender.view.scroll + dy,
            );
            let anchor = content_pointer_at(&sender.body, &sender.view, at.0, at.1)
                .expect("whitespace is document anchored");
            assert!(
                matches!(anchor, PointerAnchor::Text { node: id, .. } if id == node)
                    || matches!(anchor, PointerAnchor::Whitespace { before: Some(id), .. } if id == node)
            );
            let projected =
                content_pointer_position(&receiver.body, &receiver.view, anchor).unwrap();
            assert!(
                (projected.1 - at.1 - expected_shift).abs() < 0.01,
                "crossing the row edge must not switch to viewport fractions"
            );
        }
    }
    assert_eq!(receiver.view.reflows, reflows);
}

#[test]
fn blank_paragraph_keeps_a_pointer_and_scales_with_the_document_column() {
    let (mut doc, _, _) = shared();
    let blank = doc
        .insert(Parent::Root, Node::paragraph("").unwrap())
        .unwrap();
    let mut sender = Editor::over(&doc);
    let mut receiver = Editor::over(&doc);
    sender.set_viewport(900., 600.);
    receiver.set_viewport(500., 400.);
    paint(&mut sender, &mut Layer::default(), &doc);
    paint(&mut receiver, &mut Layer::default(), &doc);
    let row = sender.body.rows.iter().find(|row| row.id == blank).unwrap();
    let other = receiver
        .body
        .rows
        .iter()
        .find(|row| row.id == blank)
        .unwrap();
    let inset = koru_draw::theme::MARGIN_X + koru_draw::theme::AFFORDANCE_W;
    let x = sender.view.content_x
        + inset
        + (sender.view.view_mode.effective_w(900.) - 2. * inset) * 0.75;
    let y = row.y + row.height * 0.5 - sender.view.scroll;
    let anchor = content_pointer_at(&sender.body, &sender.view, x, y)
        .expect("blank paragraph has no character, but does have whitespace");
    assert!(
        matches!(anchor, PointerAnchor::Whitespace { before: Some(a), after: Some(b), .. } if a == blank && b == blank)
    );
    let point = content_pointer_position(&receiver.body, &receiver.view, anchor).unwrap();
    let expected_x = receiver.view.content_x
        + inset
        + (receiver.view.view_mode.effective_w(500.) - 2. * inset) * 0.75;
    assert!((point.0 - expected_x).abs() < 0.01);
    assert!((point.1 - (other.y + other.height * 0.5 - receiver.view.scroll)).abs() < 0.01);
    let reflows = receiver.view.reflows;
    let mut motion = PointerMotion::default();
    let now = std::time::Instant::now();
    let previous = (point.0 - 200., point.1 - 20.);
    motion.update(Some(previous), now, false);
    motion.handoff(point, now);
    assert_eq!(motion.update(Some(point), now, false), Some(previous));
    let middle = motion
        .update(
            Some(point),
            now + std::time::Duration::from_millis(60),
            false,
        )
        .unwrap();
    assert!(middle.0 > previous.0 && middle.0 < point.0);
    assert_eq!(
        motion.update(
            Some(point),
            now + std::time::Duration::from_millis(120),
            false
        ),
        Some(point)
    );
    assert_eq!(receiver.view.reflows, reflows);
}

#[test]
fn whitespace_gap_tracks_both_blocks_and_tail_does_not_have_a_512_pixel_limit() {
    let (doc, _, [a, b]) = shared();
    let mut editor = Editor::over(&doc);
    editor.set_viewport(800., 600.);
    paint(&mut editor, &mut Layer::default(), &doc);
    // Arm a real gap in prepared geometry, independently of theme spacing.
    let ai = *editor.body.presence_rows.get(&a).unwrap();
    let bi = *editor.body.presence_rows.get(&b).unwrap();
    let bottom = editor.body.rows[ai].y + editor.body.rows[ai].height;
    editor.body.rows[bi].y = bottom + 40.;
    let anchor = content_pointer_at(
        &editor.body,
        &editor.view,
        400.,
        bottom + 10. - editor.view.scroll,
    )
    .unwrap();
    assert!(
        matches!(anchor, PointerAnchor::Whitespace { before: Some(x), after: Some(y), .. } if x == a && y == b)
    );
    editor.body.rows[bi].y = bottom + 80.;
    let projected = content_pointer_position(&editor.body, &editor.view, anchor).unwrap();
    assert!((projected.1 - (bottom + 20. - editor.view.scroll)).abs() < 0.01);
    let last = editor.body.rows.last().unwrap();
    let y = last.y + last.height + 900. - editor.view.scroll;
    let tail = content_pointer_at(&editor.body, &editor.view, 400., y).unwrap();
    let projected = content_pointer_position(&editor.body, &editor.view, tail).unwrap();
    assert!((projected.1 - y).abs() < 0.01);
}
