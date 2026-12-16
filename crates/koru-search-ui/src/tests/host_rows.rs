// SPDX-License-Identifier: MPL-2.0

//! The host's own rows and chips.

use super::*;
use crate::view::Press;

/// **A host that supplies no rows sees no group** — the Agent's overlay
/// is that host — and no chips means the surface's own hint line.
#[test]
fn a_host_with_no_rows_draws_no_create_group() {
    let mut surface = SearchSurface::new();
    surface.set_viewport(640.0, 400.0);
    set_query(&mut surface, "fix login");
    assert!(!surface.create_shown());
    assert!(!is_drawn(&mut surface, Press::Stop(Stop::Create(0))));
    assert!(!surface.footer_shows_chips());
    // Nothing above the (empty) hits to climb onto.
    assert!(!press(&mut surface, NamedKey::ArrowUp));
    assert_eq!(surface.current_stop(), None);
    press(&mut surface, NamedKey::Enter);
    assert_eq!(surface.take_create(), None);
}

/// **What was found comes first, then what the words can become**, and the
/// arrows walk both as one column.
#[test]
fn create_rows_follow_the_results_and_the_arrows_walk_both() {
    let mut surface = command_bar();
    assert!(!surface.create_shown(), "nothing typed: no group");
    set_query(&mut surface, "fix login");
    let (profile, workspace) = (ProfileId::new(), WorkspaceId::new());
    surface.page.hits = vec![
        hit(profile, workspace, &a_node_id()),
        hit(profile, workspace, &a_node_id()),
    ];
    let (_, last_hit) = middle_of(&mut surface, Press::Stop(Stop::Hit(1)));
    let (_, first_create) = middle_of(&mut surface, Press::Stop(Stop::Create(0)));
    assert!(last_hit < first_create);

    assert_eq!(surface.current_stop(), Some(Stop::Hit(0)));
    for expected in [Stop::Hit(1), Stop::Create(0), Stop::Create(1)] {
        assert!(press(&mut surface, NamedKey::ArrowDown));
        assert_eq!(surface.current_stop(), Some(expected));
    }
    assert!(!press(&mut surface, NamedKey::ArrowDown), "the end holds");
    assert!(press(&mut surface, NamedKey::ArrowUp));
    assert_eq!(surface.current_stop(), Some(Stop::Create(0)));
}

/// **Nothing found: `↵` makes the first thing the words can become**, and
/// `Ctrl+↵` makes it in a window, as for a hit.
#[test]
fn with_nothing_found_the_first_create_row_is_chosen_already() {
    let mut surface = command_bar();
    set_query(&mut surface, "fix login");
    assert_eq!(surface.current_stop(), Some(Stop::Create(0)));
    assert!(press(&mut surface, NamedKey::ArrowDown));
    assert!(press(&mut surface, NamedKey::Enter));
    assert_eq!(
        surface.take_create(),
        Some(Create {
            row: 1,
            query: "fix login".into(),
            disposition: Disposition::CurrentWindow,
        })
    );
    assert_eq!(surface.take_create(), None, "taken once");

    // Typing again puts the keyboard back at the top.
    type_str(&mut surface, "!");
    assert_eq!(surface.current_stop(), Some(Stop::Create(0)));
    assert_eq!(surface.query.raw_text(), "fix login!");
    assert!(surface.key(&Key::Named(NamedKey::Enter), None, ModifiersState::CONTROL));
    assert_eq!(
        surface.take_create().map(|c| (c.row, c.disposition)),
        Some((0, Disposition::NewWindow))
    );
}

/// A click lands on the row under it, and the pointer over one hovers it.
#[test]
fn a_click_on_a_create_row_asks_for_it() {
    let mut surface = command_bar();
    set_query(&mut surface, "fix");
    let (x, y) = middle_of(&mut surface, Press::Stop(Stop::Create(1)));
    assert!(surface.mouse_move(x, y));
    assert_eq!(surface.hot, surface.key_of(Press::Stop(Stop::Create(1))));
    assert!(surface.mouse_down(x, y, false));
    assert_eq!(surface.take_create().map(|c| c.row), Some(1));
    // Above the rows are words, which are not a choice.
    assert!(!surface.mouse_down(40.0, HEADER_H + 14.0, false));
}

/// The host's chips replace the hint line while results are showing.
#[test]
fn footer_chips_replace_the_hint_line() {
    let mut surface = command_bar();
    set_query(&mut surface, "fix");
    assert!(
        !surface.footer_shows_chips(),
        "no chips supplied: the hint line"
    );
    surface.set_footer_chips(vec![FooterChip {
        key: "↵".into(),
        label: "open".into(),
    }]);
    assert!(surface.footer_shows_chips());
    surface.set_footer_chips(Vec::new());
    assert!(!surface.footer_shows_chips());
}
