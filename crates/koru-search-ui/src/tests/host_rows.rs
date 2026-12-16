// SPDX-License-Identifier: MPL-2.0

//! The host's own rows and chips.

use super::*;

/// **A host that supplies no rows sees no group** — the Agent's overlay
/// is that host — and no chips means the surface's own hint line.
#[test]
fn a_host_with_no_rows_draws_no_create_group() {
    let mut surface = SearchSurface::new();
    surface.viewport = (640.0, 400.0);
    set_query(&mut surface, "fix login");
    assert!(!surface.create_shown());
    assert_eq!(surface.create_block_h(), 0.0);
    assert_eq!(surface.results_top(), HEADER_H);
    assert!(!surface.footer_shows_chips());
    // Nothing above the (empty) hits to climb onto.
    assert!(!press(&mut surface, NamedKey::ArrowUp));
    assert_eq!(surface.selected_create, None);
    press(&mut surface, NamedKey::Enter);
    assert_eq!(surface.take_create(), None);
}

/// **CREATE leads the results while there is a query**, the arrows walk
/// the rows and the hits as one column, and `↵` on a row asks for the
/// thing — `Ctrl+↵` for it in a window, as for a hit.
#[test]
fn create_rows_lead_the_results_and_enter_asks_for_the_thing() {
    let mut surface = command_bar();
    assert!(
        !surface.create_shown(),
        "nothing typed: the landing page, no group"
    );
    set_query(&mut surface, "fix login");
    assert!(surface.create_shown());
    let block = surface.create_block_h();
    assert!(block > 0.0);
    assert_eq!(
        surface.results_top(),
        HEADER_H + block,
        "the hits begin under it"
    );
    assert_eq!(surface.create_rect().y, HEADER_H);

    // Up from the first hit lands on the last row; Up again climbs.
    assert!(press(&mut surface, NamedKey::ArrowUp));
    assert_eq!(surface.selected_create, Some(1));
    assert!(press(&mut surface, NamedKey::ArrowUp));
    assert_eq!(surface.selected_create, Some(0));
    assert!(press(&mut surface, NamedKey::ArrowUp));
    assert_eq!(surface.selected_create, Some(0), "the top stays the top");
    assert!(press(&mut surface, NamedKey::ArrowDown));
    assert_eq!(surface.selected_create, Some(1));
    // With no hits, Down from the last row has nowhere to go.
    assert!(press(&mut surface, NamedKey::ArrowDown));
    assert_eq!(surface.selected_create, Some(1));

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

    surface.selected_create = Some(0);
    assert!(surface.key(&Key::Named(NamedKey::Enter), None, ModifiersState::CONTROL));
    assert_eq!(
        surface.take_create().map(|c| (c.row, c.disposition)),
        Some((0, Disposition::NewWindow))
    );

    // Typing again drops the keyboard back onto the hits.
    type_str(&mut surface, "!");
    assert_eq!(surface.selected_create, None);
    assert_eq!(surface.query.raw_text(), "fix login!");
}

/// A click lands on the row under it, and the pointer over one hovers it.
#[test]
fn a_click_on_a_create_row_asks_for_it() {
    let mut surface = command_bar();
    set_query(&mut surface, "fix");
    let card = surface.create_row_rect(1);
    let (x, y) = (card.x + 20.0, card.y + card.h * 0.5);
    assert!(surface.mouse_move(x, y));
    assert_eq!(surface.hover_create, Some(1));
    assert!(surface.mouse_down(x, y, false));
    assert_eq!(surface.take_create().map(|c| c.row), Some(1));
    // Above the rows is the heading, which is not a choice.
    let band = surface.create_rect();
    assert!(!surface.mouse_down(PAD, band.y + 4.0, false));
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
