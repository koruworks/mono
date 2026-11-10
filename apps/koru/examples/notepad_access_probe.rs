// SPDX-License-Identifier: MPL-2.0

//! Opt-in production-font probe for the file-pane's actual AccessKit adapter.
//! Run with `cargo run -p koru --example notepad_access_probe`; never a disk unit test.

#[path = "../src/notepad_view/text_access.rs"]
mod text_access;

use accesskit::NodeId;
use koru_draw::{geometry::Rect, text::TextEngine, theme};
use koru_ui::text_field::TextArea;
use koru_workspace_host::accessibility::{Runs, Scope};
use vello::{Scene, kurbo::Affine};

fn main() {
    let mut engine = TextEngine::new();
    let mut area = TextArea::new(&mut engine, theme::role::body());
    area.set_multiline_navigation(true);
    let raw = "first\r\nsecond\rthird\nfourth\u{2028}last";
    area.set_text(&mut engine, raw);
    area.select_byte_range(&mut engine, 7, 13);
    let viewport = Rect::new(40.0, 70.0, 400.0, 48.0);
    let mut scene = Scene::new();
    area.draw(
        &mut scene,
        Affine::IDENTITY,
        &mut engine,
        viewport,
        None,
        true,
    );
    let (layout, text, selection) = area.prepared_text_layout().unwrap();
    assert_eq!(text, raw);
    let origin = area.layout_origin(viewport);
    let mut access = text_access::TextAccess::default();
    let whole = access.project(
        NodeId(99),
        1,
        text,
        layout,
        selection,
        origin,
        viewport,
        true,
        Scope::Whole,
    );
    let Runs::Published(runs) = whole.runs else {
        panic!("whole projection needs runs")
    };
    assert!(
        !runs.is_empty(),
        "production font layout must expose text runs"
    );
    let concatenated = runs
        .iter()
        .filter_map(|(_, node)| node.value())
        .collect::<String>();
    assert_eq!(
        concatenated, raw,
        "AccessKit text preserves every separator"
    );
    let selected = whole.selection.unwrap();
    assert_eq!(access.selection_bytes(1, layout, &selected), Some((7, 13)));
    assert_eq!(
        access.selection_bytes(2, layout, &selected),
        None,
        "stale layout is refused"
    );
    let delta = access.project(
        NodeId(99),
        1,
        text,
        layout,
        selection,
        origin,
        viewport,
        true,
        Scope::Delta,
    );
    let Runs::Retained(ids) = delta.runs else {
        panic!("caret-only publication reuses runs")
    };
    assert_eq!(ids, runs.iter().map(|(id, _)| *id).collect::<Vec<_>>());
    access.forget_published();
    let restored = access.project(
        NodeId(99),
        1,
        text,
        layout,
        selection,
        origin,
        viewport,
        true,
        Scope::Delta,
    );
    assert!(
        matches!(restored.runs, Runs::Published(_)),
        "closing a modal restores all text children"
    );
    assert!(
        runs.iter().any(|(_, node)| node.bounds().is_none()),
        "offscreen run bounds are withheld"
    );
    println!(
        "production-font file accessibility: raw separators, selection, cached runs, stale selection, modal restore and clipping passed"
    );
}
