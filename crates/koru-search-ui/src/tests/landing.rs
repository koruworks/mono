// SPDX-License-Identifier: MPL-2.0

//! The page before anything is typed.

use super::*;
use crate::elements::BODY_KEY;
use crate::landing::pin_parts;
use crate::view::Press;

#[test]
fn empty_opened_state_and_recent_searches_have_separate_lines() {
    let mut surface = SearchSurface::new();
    surface.recent_queries = vec![RecentQuery {
        text: "what".into(),
        used_at_ms: 2,
    }];

    let frame = &surface.lay_out().frame;
    let note = frame.rect_of("Note").expect("what will be here, in words");
    let headings: Vec<_> = frame
        .named("Section heading")
        .map(|node| node.rect)
        .collect();
    let row = frame.rect_of("Launcher row").unwrap();
    assert_eq!(headings.len(), 2);
    assert!(headings[0].y + headings[0].h <= note.y);
    assert!(note.y + note.h <= headings[1].y);
    assert!(headings[1].y + headings[1].h <= row.y);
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
    assert_eq!(surface.current_stop(), Some(Stop::RecentQuery(0)));

    assert!(surface.key(
        &Key::Named(NamedKey::ArrowDown),
        None,
        ModifiersState::empty(),
    ));
    assert_eq!(surface.current_stop(), Some(Stop::RecentQuery(1)));

    assert!(surface.key(
        &Key::Named(NamedKey::ArrowUp),
        None,
        ModifiersState::empty(),
    ));
    assert_eq!(surface.current_stop(), Some(Stop::RecentQuery(0)));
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
    assert!(!matches!(
        surface.current_stop(),
        Some(Stop::RecentQuery(_))
    ));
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
    assert_eq!(surface.current_stop(), Some(Stop::RecentQuery(0)));

    assert!(surface.key(
        &Key::Named(NamedKey::ArrowUp),
        None,
        ModifiersState::empty(),
    ));
    assert!(!matches!(
        surface.current_stop(),
        Some(Stop::RecentQuery(_))
    ));
    assert_eq!(surface.selected_hit(), Some(0));
}

#[test]
fn landing_scroll_uses_three_opened_rows_and_recent_queries_as_one_extent() {
    let mut surface = a_full_landing();
    let body = surface.rect_of(BODY_KEY);

    assert_eq!(surface.visible_hit_count(), LANDING_OPENED_LIMIT);
    let rows = surface.lay_out().frame.named("Launcher row").count();
    assert_eq!(rows, LANDING_OPENED_LIMIT + RECENT_QUERY_LIMIT);
    let (_, before) = middle_of(&mut surface, Press::Stop(Stop::RecentQuery(0)));
    surface.scroll_by(MouseScrollDelta::LineDelta(0.0, -1.0));
    let (content, offset) = surface
        .lay_out()
        .frame
        .node(BODY_KEY)
        .unwrap()
        .scroll
        .unwrap();
    assert!(offset > 0.0 && offset == surface.scroll);
    let (_, after) = middle_of(&mut surface, Press::Stop(Stop::RecentQuery(0)));
    assert_eq!(before - after, offset, "both lists move together");
    assert_eq!(surface.scrollbar().unwrap().max_scroll, content - body.h);
}

/// Three rows opened lately and five searches, in a window too short for them.
fn a_full_landing() -> SearchSurface {
    let profile = ProfileId::new();
    let workspace = WorkspaceId::new();
    let mut surface = SearchSurface::new();
    surface.page.hits = (0..8)
        .map(|_| hit(profile, workspace, &a_node_id()))
        .collect();
    surface.recent_queries = (0..RECENT_QUERY_LIMIT)
        .map(|index| RecentQuery {
            text: format!("query {index}"),
            used_at_ms: index as i64,
        })
        .collect();
    surface.set_viewport(600.0, 260.0);
    surface
}

#[test]
fn pins_are_one_line_above_what_was_opened() {
    let workspace = WorkspaceId::new();
    let mut surface = SearchSurface::new();
    surface.set_pinned(&[
        ("Bugs".into(), DocumentId::new(), workspace, true),
        ("Ideas".into(), DocumentId::new(), workspace, false),
    ]);
    let frame = &surface.lay_out().frame;
    let pins: Vec<_> = frame.named("Pinned chip").map(|node| node.rect).collect();
    assert_eq!(pins.len(), 2);
    assert_eq!(pins[0].y, pins[1].y);
    assert!(pins[1].x > pins[0].x + pins[0].w);
    assert!(
        pins[0].w > pins[1].w,
        "one shows its title, one its icon alone"
    );
    let recent = frame.named("Section heading").nth(1).unwrap().rect;
    assert!(recent.y >= pins[0].y + pins[0].h);
    assert!(
        format!("{:?}", surface.semantics()).contains("Ideas"),
        "an icon alone still says its name"
    );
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
    assert_eq!(surface.current_stop(), Some(Stop::Pin(0)));

    assert!(surface.key(
        &Key::Named(NamedKey::ArrowRight),
        None,
        ModifiersState::empty(),
    ));
    assert_eq!(surface.current_stop(), Some(Stop::Pin(1)));

    assert!(surface.key(
        &Key::Named(NamedKey::ArrowDown),
        None,
        ModifiersState::empty(),
    ));
    assert_eq!(surface.selected_hit(), Some(0));

    assert!(surface.key(
        &Key::Named(NamedKey::ArrowUp),
        None,
        ModifiersState::empty(),
    ));
    assert_eq!(surface.current_stop(), Some(Stop::Pin(1)));
}

#[test]
fn landing_keyboard_navigation_scrolls_the_last_recent_query_into_view() {
    let mut surface = a_full_landing();
    for _ in 1..(LANDING_OPENED_LIMIT + RECENT_QUERY_LIMIT) {
        assert!(surface.move_selection(1));
    }

    let last = Stop::RecentQuery(RECENT_QUERY_LIMIT - 1);
    assert_eq!(surface.current_stop(), Some(last));
    surface.lay_out();
    let row = surface.rect_of(surface.key_of(Press::Stop(last)).unwrap());
    let body = surface.rect_of(BODY_KEY);
    assert!(row.y >= body.y);
    assert!(row.y + row.h <= body.y + body.h);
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
