// SPDX-License-Identifier: MPL-2.0

//! The Apps list on its own: what it shows for what it is given, and what
//! it records when it is pointed at or walked with the keyboard.

use koru_draw::el::Role;
use koru_draw::geometry::Rect;
use koru_i18n::{Key as Words, Lang, t};
use winit::keyboard::{Key as WinitKey, ModifiersState, NamedKey};

use super::*;

const TOP: f32 = 40.0;

fn area() -> Rect {
    Rect::new(48.0, 0.0, 280.0, 600.0)
}

fn app(seed: u128, name: &str, state: RowState) -> AppRow {
    let id = AppId::fresh(seed);
    AppRow {
        number: crate::apps::number(&id),
        id,
        name: name.to_owned(),
        glyph: icons::CUBE,
        color: Some((0x2F, 0x6F, 0xED)),
        state,
        revision: 3,
    }
}

/// A list of three: two apps and one a newer Koru made.
fn list() -> AppList {
    let mut list = AppList::new();
    list.set_lang(Lang::En);
    assert!(list.set_rows(vec![
        app(1, "Planner", RowState::Ready),
        app(2, "Today desk", RowState::Ready),
        app(3, "From later", RowState::Newer),
    ]));
    list
}

fn centre(list: &AppList, seed: u128) -> (f32, f32) {
    let key = Key::model(seed, ROW_PART);
    list.with_input_frame(area(), TOP, |_, frame| {
        let rect = frame.node(key).expect("the row is laid out").rect;
        (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5)
    })
}

fn press(list: &mut AppList, key: Press) -> bool {
    list.key(area(), TOP, key)
}

#[test]
fn a_press_on_an_app_asks_for_it_to_be_opened() {
    let mut list = list();
    let (x, y) = centre(&list, 2);
    list.mouse_down(area(), TOP, x, y);
    assert_eq!(list.take_asks(), [Ask::Open(AppId::fresh(2))]);
    assert!(list.take_asks().is_empty(), "asked once");
    assert!(!list.has_keyboard(), "the pointer's row is not ringed");
}

#[test]
fn an_app_from_a_newer_koru_is_listed_and_says_so_and_is_not_opened() {
    let mut list = list();
    let row = list.row(&AppId::fresh(3)).unwrap().clone();
    assert_eq!(
        row.label(Lang::En),
        format!("From later · {}", t(Lang::En, Words::AppsNewer))
    );
    let (x, y) = centre(&list, 3);
    list.mouse_down(area(), TOP, x, y);
    assert!(!list.context_menu(area(), TOP, x, y), "nothing to offer");
    assert!(list.take_asks().is_empty());
}

#[test]
fn a_folder_that_cannot_be_read_is_listed_so_it_can_be_deleted() {
    let mut list = AppList::new();
    list.set_lang(Lang::En);
    list.set_rows(vec![
        app(1, "Planner", RowState::Ready),
        app(9, "", RowState::Broken),
    ]);
    let broken = list.row(&AppId::fresh(9)).unwrap();
    assert_eq!(broken.label(Lang::En), t(Lang::En, Words::AppsBroken));
    let (x, y) = centre(&list, 9);
    list.mouse_down(area(), TOP, x, y);
    assert!(list.take_asks().is_empty(), "it does not open");
    assert!(list.context_menu(area(), TOP, x, y));
    assert_eq!(
        list.take_asks(),
        [Ask::Menu {
            id: AppId::fresh(9),
            at: (x, y)
        }]
    );
    // The one beside it is still there to open.
    let (x, y) = centre(&list, 1);
    list.mouse_down(area(), TOP, x, y);
    assert_eq!(list.take_asks(), [Ask::Open(AppId::fresh(1))]);
}

#[test]
fn a_right_click_asks_for_the_rows_menu_where_the_pointer_is() {
    let mut list = list();
    let (x, y) = centre(&list, 1);
    assert!(list.context_menu(area(), TOP, x, y));
    assert_eq!(
        list.take_asks(),
        [Ask::Menu {
            id: AppId::fresh(1),
            at: (x, y)
        }]
    );
    assert!(!list.context_menu(area(), TOP, x, 590.0), "not on a row");
}

#[test]
fn the_keyboard_walks_the_rows_and_does_what_the_pointer_can() {
    let mut list = list();
    assert!(
        !press(&mut list, Press::Down),
        "not the list's until it is given"
    );
    assert!(list.focus_first());
    assert_eq!(list.focused().unwrap().name, "Planner");
    assert!(press(&mut list, Press::Up));
    assert_eq!(list.focused().unwrap().name, "Planner", "stops at the top");
    assert!(press(&mut list, Press::Down));
    assert_eq!(list.focused().unwrap().name, "Today desk");

    assert!(press(&mut list, Press::Open));
    assert!(press(&mut list, Press::Rename));
    assert!(press(&mut list, Press::Delete));
    assert!(press(&mut list, Press::Menu));
    let asks = list.take_asks();
    let id = AppId::fresh(2);
    assert_eq!(
        &asks[..3],
        [
            Ask::Open(id.clone()),
            Ask::Rename(id.clone()),
            Ask::Delete(id.clone())
        ]
    );
    let Ask::Menu { id: menu, at } = &asks[3] else {
        panic!("{asks:?}");
    };
    assert_eq!(*menu, id);
    let (_, y) = centre(&list, 2);
    assert!(at.1 > y, "the menu hangs under the row");

    assert!(press(&mut list, Press::End));
    assert_eq!(list.focused().unwrap().state, RowState::Newer);
    // Nothing may be done to an app a newer Koru made.
    for key in [Press::Open, Press::Rename, Press::Delete, Press::Menu] {
        assert!(press(&mut list, key));
    }
    assert!(list.take_asks().is_empty());
    assert!(press(&mut list, Press::Home));
    assert_eq!(list.focused().unwrap().name, "Planner");
    assert!(press(&mut list, Press::Escape));
    assert!(!list.has_keyboard());
}

#[test]
fn the_keyboard_starts_on_the_app_in_front() {
    let mut list = list();
    assert!(list.set_open(Some(AppId::fresh(2))));
    assert!(!list.set_open(Some(AppId::fresh(2))), "no news");
    assert!(list.focus_first());
    assert_eq!(list.focused().unwrap().name, "Today desk");
}

#[test]
fn the_keys_the_list_claims() {
    let none = ModifiersState::empty();
    let named = |key| WinitKey::Named(key);
    assert_eq!(Press::of(&named(NamedKey::F2), none), Some(Press::Rename));
    assert_eq!(
        Press::of(&named(NamedKey::Delete), none),
        Some(Press::Delete)
    );
    assert_eq!(Press::of(&named(NamedKey::Enter), none), Some(Press::Open));
    assert_eq!(
        Press::of(&named(NamedKey::F10), ModifiersState::SHIFT),
        Some(Press::Menu)
    );
    assert_eq!(
        Press::of(&named(NamedKey::ContextMenu), none),
        Some(Press::Menu)
    );
    assert_eq!(Press::of(&named(NamedKey::F10), none), None);
    // Ctrl+Down and the like are the window's.
    assert_eq!(
        Press::of(&named(NamedKey::ArrowDown), ModifiersState::CONTROL),
        None
    );
    assert_eq!(Press::of(&WinitKey::Character("a".into()), none), None);
}

#[test]
fn the_keyboard_does_not_stay_on_an_app_that_is_gone() {
    let mut list = list();
    list.focus_first();
    press(&mut list, Press::Down);
    assert!(list.set_rows(vec![app(1, "Planner", RowState::Ready)]));
    assert_eq!(list.focused().unwrap().name, "Planner");
    assert!(
        !list.set_rows(vec![app(1, "Planner", RowState::Ready)]),
        "no news"
    );
}

#[test]
fn before_there_is_an_app_the_list_says_so_and_offers_to_make_one() {
    let mut list = AppList::new();
    list.set_lang(Lang::En);
    // Nothing read yet: blank, and no claim that there are none.
    let blank = list.with_input_frame(area(), TOP, |_, frame| frame.node(EMPTY).is_none());
    assert!(blank);

    assert!(list.set_rows(Vec::new()));
    let at = list.with_input_frame(area(), TOP, |_, frame| {
        assert!(frame.node(EMPTY).is_some());
        let rect = frame.node(NEW).expect("New app is offered").rect;
        (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5)
    });
    list.mouse_down(area(), TOP, at.0, at.1);
    assert_eq!(list.take_asks(), [Ask::New]);
    assert!(list.accessibility_new());
    assert_eq!(list.take_asks(), [Ask::New]);
    assert!(!list.focus_first(), "no row to stand on");
}

#[test]
fn another_profile_is_another_list() {
    let mut list = list();
    list.focus_first();
    assert!(list.forget());
    assert!(list.rows().is_empty());
    assert!(!list.has_keyboard());
    let blank = list.with_input_frame(area(), TOP, |_, frame| frame.node(EMPTY).is_none());
    assert!(blank, "not yet known to be empty");
}

#[test]
fn a_screen_reader_is_given_a_list_of_the_apps_by_name() {
    let mut list = list();
    list.set_open(Some(AppId::fresh(1)));
    let said = list.with_input_frame(area(), TOP, |_, frame| frame.semantics());
    let found = said
        .iter()
        .find(|node| node.role == Role::List)
        .expect("a list");
    let names: Vec<_> = found
        .children
        .iter()
        .map(|item| {
            assert_eq!(item.role, Role::ListItem);
            match item.name.as_ref().expect("every row is named") {
                koru_draw::el::Name::Text(text) => text.clone(),
                koru_draw::el::Name::Key(key) => t(Lang::En, *key).to_owned(),
            }
        })
        .collect();
    assert_eq!(
        names,
        [
            "Planner".to_owned(),
            "Today desk".to_owned(),
            format!("From later · {}", t(Lang::En, Words::AppsNewer)),
        ]
    );
    assert_eq!(found.children[0].selected, Some(true), "the app in front");
    assert_eq!(found.children[1].selected, Some(false));

    // What a screen reader asks of a row is what a press does.
    assert_eq!(
        list.accessibility_action(2, accesskit::Action::Click),
        Some(true)
    );
    assert_eq!(list.take_asks(), [Ask::Open(AppId::fresh(2))]);
    assert_eq!(
        list.accessibility_action(3, accesskit::Action::Click),
        Some(false),
        "a newer Koru's app is not opened"
    );
    assert_eq!(
        list.accessibility_action(1, accesskit::Action::Focus),
        Some(true)
    );
    assert_eq!(list.focused().unwrap().name, "Planner");
    assert_eq!(
        list.accessibility_action(77, accesskit::Action::Click),
        None
    );
}

#[test]
fn a_wheel_moves_the_list_and_never_above_its_top() {
    let mut list = list();
    list.scroll_by(-30.0);
    assert_eq!(list.scroll, 30.0);
    list.scroll_by(500.0);
    assert_eq!(list.scroll, 0.0);
}

#[test]
fn the_mark_is_read_on_any_color() {
    assert_eq!(
        on_color(0x2F, 0x6F, 0xED),
        on_color(0, 0, 0),
        "white on a dark color"
    );
    assert_eq!(
        on_color(0xFF, 0xF2, 0x7A),
        on_color(0xFF, 0xFF, 0xFF),
        "dark on a light one"
    );
    assert_ne!(on_color(0, 0, 0), on_color(0xFF, 0xFF, 0xFF));
}
