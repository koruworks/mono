// SPDX-License-Identifier: MPL-2.0

//! The page before anything is typed.

use super::*;
use crate::landing::pin_parts;

#[test]
fn empty_opened_state_and_recent_searches_have_separate_lines() {
    let mut surface = SearchSurface::new();
    surface.pending_read = None;
    surface.pending_replace = None;
    surface.page.hits.clear();

    let empty_message_y = surface.results_top() + LANDING_HEADING_H + 10.0;
    let searches_heading_y = surface.recent_searches_heading_y();
    let first_query = surface.recent_query_rect(0);

    assert!(searches_heading_y >= empty_message_y + 34.0);
    assert!(first_query.y >= searches_heading_y + 24.0);
}

#[test]
fn arrows_navigate_recent_queries_when_no_opened_target_exists() {
    let mut surface = SearchSurface::new();
    surface.pending_read = None;
    surface.pending_replace = None;
    surface.page.hits.clear();
    surface.recent_queries = vec![
        RecentQuery {
            text: "what".into(),
            used_at_ms: 2,
        },
        RecentQuery {
            text: "ideas".into(),
            used_at_ms: 1,
        },
    ];

    assert!(surface.key(
        &Key::Named(NamedKey::ArrowDown),
        None,
        ModifiersState::empty(),
    ));
    assert_eq!(surface.selected_recent_query, Some(0));

    assert!(surface.key(
        &Key::Named(NamedKey::ArrowDown),
        None,
        ModifiersState::empty(),
    ));
    assert_eq!(surface.selected_recent_query, Some(1));

    assert!(surface.key(
        &Key::Named(NamedKey::ArrowUp),
        None,
        ModifiersState::empty(),
    ));
    assert_eq!(surface.selected_recent_query, Some(0));
}

#[test]
fn enter_runs_the_selected_recent_query() {
    let mut surface = SearchSurface::new();
    surface.pending_read = None;
    surface.pending_replace = None;
    surface.page.hits.clear();
    surface.recent_queries = vec![RecentQuery {
        text: "shortcuts".into(),
        used_at_ms: 1,
    }];

    surface.key(
        &Key::Named(NamedKey::ArrowDown),
        None,
        ModifiersState::empty(),
    );
    assert!(surface.key(&Key::Named(NamedKey::Enter), None, ModifiersState::empty(),));

    assert_eq!(surface.query.value(), "shortcuts");
    assert_eq!(surface.selected_recent_query, None);
    assert!(surface.take_target().is_none());
}

#[test]
fn landing_arrows_cross_from_opened_targets_into_recent_queries() {
    let profile = ProfileId::new();
    let workspace = WorkspaceId::new();
    let mut surface = SearchSurface::new();
    surface.pending_read = None;
    surface.pending_replace = None;
    surface.page.hits = vec![hit(profile, workspace, &a_node_id())];
    surface.recent_queries = vec![RecentQuery {
        text: "shortcuts".into(),
        used_at_ms: 1,
    }];

    assert!(surface.key(
        &Key::Named(NamedKey::ArrowDown),
        None,
        ModifiersState::empty(),
    ));
    assert_eq!(surface.selected_recent_query, Some(0));

    assert!(surface.key(
        &Key::Named(NamedKey::ArrowUp),
        None,
        ModifiersState::empty(),
    ));
    assert_eq!(surface.selected_recent_query, None);
    assert_eq!(surface.list.selected, 0);
}

#[test]
fn landing_scroll_uses_three_opened_rows_and_recent_queries_as_one_extent() {
    let profile = ProfileId::new();
    let workspace = WorkspaceId::new();
    let mut surface = SearchSurface::new();
    surface.viewport = (600.0, 260.0);
    surface.page.hits = (0..8)
        .map(|_| hit(profile, workspace, &a_node_id()))
        .collect();
    surface.recent_queries = (0..RECENT_QUERY_LIMIT)
        .map(|index| RecentQuery {
            text: format!("query {index}"),
            used_at_ms: index as i64,
        })
        .collect();

    assert_eq!(surface.visible_hit_count(), LANDING_OPENED_LIMIT);
    let expected = LANDING_HEADING_H
        + LANDING_OPENED_LIMIT as f32 * surface.list.row_height
        + 10.0
        + RECENT_HEADING_TO_ROWS
        + RECENT_QUERY_LIMIT as f32 * RECENT_QUERY_STRIDE;
    assert_eq!(surface.landing_content_height(), expected);

    let before = surface.recent_searches_heading_y();
    surface.scroll_by(MouseScrollDelta::LineDelta(0.0, -1.0));
    assert!(surface.list.scroll > 0.0);
    assert_eq!(
        before - surface.recent_searches_heading_y(),
        surface.list.scroll
    );
    assert_eq!(
        surface.scrollbar().unwrap().max_scroll,
        expected - surface.results_height()
    );
}

#[test]
fn landing_pins_occupy_the_reserved_band_above_recents() {
    let workspace = WorkspaceId::new();
    let mut surface = SearchSurface::new();
    surface.set_pinned(&[
        ("Bugs".into(), DocumentId::new(), workspace, true),
        ("Ideas".into(), DocumentId::new(), workspace, false),
    ]);
    assert_eq!(
        surface.pin_block_h(),
        LANDING_HEADING_H + PIN_CHIP_H + LANDING_SECTION_GAP
    );
    let first = surface.pin_chip_rect(0);
    let second = surface.pin_chip_rect(1);
    assert_eq!(first.y, surface.pin_row_y());
    assert_eq!(second.y, first.y);
    assert!(second.x > first.x);
    assert!(first.w > theme::TAB_PINNED_W);
    assert_eq!(second.w, theme::TAB_PINNED_W);
    assert!(surface.landing_heading_y() >= first.y + PIN_CHIP_H);
}

#[test]
fn pin_parts_treat_a_leading_emoji_as_the_icon() {
    assert_eq!(pin_parts("🐛 Bugs"), (Some("🐛"), "Bugs"));
    assert_eq!(pin_parts("Bugs"), (None, "Bugs"));
    assert_eq!(pin_parts("🔥"), (Some("🔥"), ""));
}

#[test]
fn landing_left_right_moves_among_pins_and_down_enters_recents() {
    let profile = ProfileId::new();
    let workspace = WorkspaceId::new();
    let mut surface = SearchSurface::new();
    with_catalog(&mut surface, profile, workspace);
    surface.set_pinned(&[
        ("Bugs".into(), DocumentId::new(), workspace, false),
        ("Ideas".into(), DocumentId::new(), workspace, false),
    ]);
    surface.page.hits = vec![
        hit(profile, workspace, &a_node_id()),
        hit(profile, workspace, &a_node_id()),
    ];
    surface.pending_read = None;
    surface.pending_replace = None;

    assert!(surface.key(
        &Key::Named(NamedKey::ArrowRight),
        None,
        ModifiersState::empty(),
    ));
    assert_eq!(surface.selected_pin, Some(0));

    assert!(surface.key(
        &Key::Named(NamedKey::ArrowRight),
        None,
        ModifiersState::empty(),
    ));
    assert_eq!(surface.selected_pin, Some(1));

    assert!(surface.key(
        &Key::Named(NamedKey::ArrowDown),
        None,
        ModifiersState::empty(),
    ));
    assert_eq!(surface.selected_pin, None);
    assert_eq!(surface.list.selected, 0);

    assert!(surface.key(
        &Key::Named(NamedKey::ArrowUp),
        None,
        ModifiersState::empty(),
    ));
    assert_eq!(surface.selected_pin, Some(1));
}

#[test]
fn landing_keyboard_navigation_scrolls_the_last_recent_query_into_view() {
    let profile = ProfileId::new();
    let workspace = WorkspaceId::new();
    let mut surface = SearchSurface::new();
    surface.viewport = (600.0, 260.0);
    surface.page.hits = (0..LANDING_OPENED_LIMIT)
        .map(|_| hit(profile, workspace, &a_node_id()))
        .collect();
    surface.recent_queries = (0..RECENT_QUERY_LIMIT)
        .map(|index| RecentQuery {
            text: format!("query {index}"),
            used_at_ms: index as i64,
        })
        .collect();

    for _ in 1..(LANDING_OPENED_LIMIT + RECENT_QUERY_LIMIT) {
        assert!(surface.move_landing_selection(1));
    }

    assert_eq!(surface.selected_recent_query, Some(RECENT_QUERY_LIMIT - 1));
    let selected = surface.recent_query_rect(RECENT_QUERY_LIMIT - 1);
    let viewport = surface.results_rect();
    assert!(selected.y >= viewport.y);
    assert!(selected.y + selected.h <= viewport.y + viewport.h);
}

#[test]
fn workspace_landing_never_surfaces_global_query_history() {
    let surface =
        SearchSurface::for_workspace(ProfileId::new(), WorkspaceId::new(), "Roadmap".into());
    assert!(!surface.shows_recent_queries());
    assert!(SearchSurface::new().shows_recent_queries());
}

/// QUESTIONS #7 (maintainer 2026-10-10): with `ENABLE_CANVAS` off, a canvas the
/// store answered with never becomes a row the surface lists or opens.
#[test]
fn a_landing_page_drops_canvases_while_the_build_hides_them() {
    koru_features::testing::with(koru_features::Features::ALL_OFF, || {
        let (reader, response_tx, _request_rx) = SearchReader::test_pair();
        let profile = ProfileId::new();
        let workspace = WorkspaceId::new();
        let mut surface = SearchSurface::new();
        surface.reader = Some(reader);
        with_catalog(&mut surface, profile, workspace);
        surface.pending_read = Some(3);
        let page_hit = hit(profile, workspace, &a_node_id());
        let mut canvas = hit(profile, workspace, &a_node_id());
        canvas.document_kind = "canvas".into();
        response_tx
            .send(SearchReadResponse {
                seq: 3,
                result: SearchReadResult::Page {
                    append: false,
                    result: Ok(SearchResponse {
                        page: SearchPage {
                            hits: vec![canvas, page_hit.clone()],
                            next_offset: None,
                            updating_workspaces: Vec::new(),
                            corrected_query: None,
                            reading: None,
                            request_seq: 3,
                        },
                        facets: None,
                        recent_queries: None,
                    }),
                },
            })
            .unwrap();
        assert!(surface.apply_ready_reads());
        assert_eq!(surface.page.hits, vec![page_hit]);
    });
}
