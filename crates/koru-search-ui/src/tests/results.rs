// SPDX-License-Identifier: MPL-2.0

//! The results list.

use super::*;

#[test]
fn only_workspace_and_document_titles_use_the_compact_result() {
    let profile = ProfileId::new();
    let workspace = WorkspaceId::new();
    let node = a_node_id();
    let mut result = hit(profile, workspace, &node);

    // **Tokens, not English labels.** The store ranks and stores these, and
    // a surface resolves whatever words it wants to show.
    result.field = field::TITLE.into();
    assert!(SearchSurface::is_title_match(&result));
    result.field = field::WORKSPACE.into();
    assert!(SearchSurface::is_title_match(&result));

    result.field = field::heading(1);
    assert!(!SearchSurface::is_title_match(&result));
    result.field = field::BODY.into();
    assert!(!SearchSurface::is_title_match(&result));
}

#[test]
fn result_context_does_not_repeat_the_matching_field() {
    let profile = ProfileId::new();
    let workspace = WorkspaceId::new();
    let node = a_node_id();
    let mut result = hit(profile, workspace, &node);

    assert_eq!(
        SearchSurface::result_context(&result),
        "Roadmap / Shortcuts"
    );
    result.lifecycle = Lifecycle::Trashed;
    assert_eq!(
        SearchSurface::result_context(&result),
        "Roadmap / Shortcuts · In Trash"
    );
}

#[test]
fn active_result_card_is_inset_from_the_full_width_row() {
    let mut surface = SearchSurface::new();
    surface.viewport = (600.0, 400.0);

    let card = surface.result_card_rect(100.0);
    assert_eq!(
        card,
        Rect::new(
            8.0,
            103.0,
            600.0 - 8.0 - theme::SCROLLBAR_W - theme::SCROLLBAR_EDGE_CLEAR - CARD_INSET_X,
            64.0,
        )
    );
    let scrollbar_left = 600.0 - theme::SCROLLBAR_EDGE_CLEAR - theme::SCROLLBAR_W;
    assert_eq!(scrollbar_left - (card.x + card.w), CARD_INSET_X);
}

#[test]
fn wheel_scrolls_only_the_results_between_fixed_header_and_footer() {
    let profile = ProfileId::new();
    let workspace = WorkspaceId::new();
    let node = a_node_id();
    let mut surface = SearchSurface::new();
    set_query(&mut surface, "shortcuts");
    with_catalog(&mut surface, profile, workspace);
    surface.viewport = (600.0, 400.0);
    surface.page.hits = vec![hit(profile, workspace, &node); 10];

    assert_eq!(surface.results_rect(), Rect::new(0.0, 44.0, 600.0, 322.0));
    surface.scroll_by(MouseScrollDelta::LineDelta(0.0, -1.0));
    assert!(surface.list.scroll > 0.0);
    assert_eq!(surface.results_top(), HEADER_H);
    assert_eq!(surface.viewport.1 - FOOTER_H, 366.0);
}

#[test]
fn footer_click_cannot_hit_a_clipped_result_row() {
    let profile = ProfileId::new();
    let workspace = WorkspaceId::new();
    let node = a_node_id();
    let mut surface = SearchSurface::new();
    set_query(&mut surface, "shortcuts");
    with_catalog(&mut surface, profile, workspace);
    surface.viewport = (600.0, 400.0);
    surface.page.hits = vec![hit(profile, workspace, &node); 10];

    assert!(!surface.mouse_down(350.0, 390.0, false));
    assert!(surface.take_target().is_none());
}
