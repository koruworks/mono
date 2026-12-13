// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::{body::Body, rowlayout};
use koru_core::node::Node;
use koru_core::{
    Attr, AttrValue, DocumentId, DocumentReference, Parent, WorkspaceDoc, WorkspaceId,
};
use koru_draw::text::TextEngine;

fn inline_document_highlight(prefix: &str, width: f32, heading: Option<koru_core::Heading>) {
    let mut ws = WorkspaceDoc::create(WorkspaceId::new(), "find").unwrap();
    let node = ws
        .insert(Parent::Root, Node::paragraph(prefix).unwrap())
        .unwrap();
    ws.set_heading(node, heading).unwrap();
    let attr = ws
        .insert_pill(
            node,
            prefix.len(),
            &Attr::labelled(
                "document",
                AttrValue::Document(DocumentReference::new(DocumentId::new())),
                "Hello world".to_owned(),
            ),
        )
        .unwrap();
    let mut body = Body::new(&ws);
    let mut engine = TextEngine::new();
    rowlayout::reflow_all(&mut engine, &mut body, width, 0.0);
    let row = body.row(node).unwrap();
    let mut expected = None;
    rowlayout::visit_pills(row, &engine.pills, |id, _, _, x, y, w, h| {
        if id == attr {
            expected = Some(Rect::new(
                x as f64,
                y as f64,
                (x + w) as f64,
                (y + h) as f64,
            ));
        }
    });
    let expected = expected.expect("the inline document has visible bounds");
    let range = prefix.len()..prefix.len() + koru_core::text::ANCHOR_LEN;
    let mut rects = Vec::new();
    visit_range_rects(row, &engine.pills, &range, |rect| rects.push(rect));
    assert_eq!(rects.len(), 1, "one band covers the matching object");
    let actual = rects[0];
    assert!(
        (actual.x0 - expected.x0).abs() < 0.01
            && (actual.x1 - expected.x1).abs() < 0.01
            && (actual.y0 - expected.y0).abs() < 0.01
            && (actual.y1 - expected.y1).abs() < 0.01,
        "Find must cover the visible object: {actual:?}, expected {expected:?}",
    );
}

#[test]
fn find_highlights_an_inline_document_at_the_start_of_a_row() {
    inline_document_highlight("", 900.0, None);
}

#[test]
fn find_highlights_an_inline_document_after_text() {
    inline_document_highlight("See ", 900.0, None);
}

#[test]
fn find_highlights_an_inline_document_on_a_wrapped_line() {
    inline_document_highlight("Some words before the document ", 180.0, None);
}

#[test]
fn find_highlights_an_inline_document_in_a_heading() {
    inline_document_highlight("", 900.0, Some(koru_core::Heading::H1));
}
