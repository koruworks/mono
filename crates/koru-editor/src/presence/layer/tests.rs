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
