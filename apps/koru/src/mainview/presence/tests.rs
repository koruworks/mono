// SPDX-License-Identifier: MPL-2.0

//! Which leaves of this window take part in presence, and where the avatar
//! strip goes in their tab lanes.
use super::*;
use crate::mainview::harness::*;
use crate::mainview::panes::SplitDir;
use koru_draw::{geometry::Rect, theme};
use koru_workspace_host::View;

/// Stamp a document id on every document leaf, the way a store-backed tab has
/// one, and answer them by tab label.
fn stamp_documents(v: &mut MainView) -> Vec<(String, DocumentId)> {
    let mut stamped = Vec::new();
    for tab in v.tabs_mut().iter_mut() {
        if matches!(tab.view, TabView::Leaf(_)) {
            let document = *tab.document.get_or_insert_with(DocumentId::new);
            stamped.push((tab.label.clone(), document));
        }
    }
    stamped
}

fn labelled(stamped: &[(String, DocumentId)], label: &str) -> DocumentId {
    stamped
        .iter()
        .find(|(name, _)| name == label)
        .map(|(_, document)| *document)
        .expect("a stamped tab")
}

#[test]
fn only_the_active_tab_of_each_shown_leaf_takes_part() {
    let (mut v, mut w) = on_document();
    let second = a_document(&mut w.ws, "Second");
    v.open_node(&w.ws, second);
    let stamped = stamp_documents(&mut v);
    let notes = labelled(&stamped, "Notes");
    let second = labelled(&stamped, "Second");
    // Notes is open but behind Second: a hidden tab never takes part, which
    // is why this is not `shown_documents()`.
    assert_eq!(v.presence_documents(), [second]);

    // Second split off to the right: both leaves are shown, each with its own
    // active tab.
    let id = v
        .panes
        .focused()
        .tabs()
        .iter()
        .find(|tab| tab.label == "Second")
        .map(|tab| tab.id)
        .unwrap();
    let tab = v.panes.take_tab_by_id(&PanePath::root(), id).unwrap();
    v.panes.split(&PanePath::root(), SplitDir::Right, tab);
    let mut shown = v.presence_documents();
    shown.sort_by_key(|document| document.as_uuid());
    let mut expected = vec![notes, second];
    expected.sort_by_key(|document| document.as_uuid());
    assert_eq!(shown, expected);
}

#[test]
fn a_private_draft_or_a_non_document_tab_never_takes_part() {
    let (mut v, _w) = on_document();
    let _ = stamp_documents(&mut v);
    assert_eq!(v.presence_documents().len(), 1);
    // The welcome tab is not a document leaf.
    let welcome = v
        .tabs()
        .position(|tab| matches!(tab.view, TabView::Welcome(_)))
        .expect("the welcome tab");
    v.tabs_mut().select(welcome);
    assert!(v.presence_documents().is_empty());
    assert_eq!(
        disposition(v.tabs().active_tab()),
        ViewDisposition::Unsupported
    );
}

#[test]
fn the_avatar_strip_takes_its_slot_from_the_tab_lane_not_the_document() {
    let (mut v, _w) = on_document();
    let root = PanePath::root();
    let full = v.lane_rect_for(&root).expect("a lane");
    let content = v.content();
    let view_rect = v.panes.view_rect_for(content, &root);
    assert_eq!(
        v.presence_header_rect(&root),
        None,
        "no strip unless shared"
    );

    v.presence_headers = vec![root.clone()];
    let slot = v.presence_header_rect(&root).expect("a slot");
    let lane = v.lane_rect_for(&root).expect("a lane");
    assert_eq!(lane.x, full.x);
    assert_eq!(lane.x + lane.w, slot.x, "tabs end where the strip begins");
    assert_eq!(slot.x + slot.w, full.x + full.w, "the strip ends the lane");
    assert_eq!((slot.y, slot.h), (full.y, full.h), "in the lane's own row");
    let widest =
        koru_document::presence::header_slot(Rect::new(0.0, 0.0, 10_000.0, full.h), true, 0.0)
            .unwrap();
    assert!(slot.w <= widest.w, "bounded width");
    assert_eq!(v.content(), content, "no document inset");
    assert_eq!(v.panes.view_rect_for(v.content(), &root), view_rect);

    // A narrow window keeps room for a tab and the new-tab button first.
    v.set_viewport(360.0, 500.0);
    if v.presence_header_rect(&root).is_some() {
        let lane = v.lane_rect_for(&root).unwrap();
        assert!(lane.w >= theme::TAB_MIN_W + theme::TAB_NEW_W);
    }
}
