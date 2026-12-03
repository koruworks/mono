// SPDX-License-Identifier: MPL-2.0

use winit::keyboard::{Key, ModifiersState, NamedKey};

use super::*;
use crate::mainview::harness::container;
use crate::panes::explore::NavigatorMode;
use koru_keys::PRIMARY_SHIFT;

/// The rail's stops before its views: each workspace square, then the `…`
/// that opens the workspace menu.
fn lead(v: &MainView) -> usize {
    v.explore.apps_rail_rects(v.rail_area()).workspaces.len() + 1
}

fn press(v: &mut MainView, ws: &mut WorkspaceDoc, key: NamedKey) -> bool {
    v.key(ws, &Key::Named(key), None, ModifiersState::empty())
}

/// With the pane open, `F6` walks lane → apps → floor and wraps; with it
/// shut, only the lane is standing, so a second `F6` stays there.
#[test]
fn f6_rotates_over_the_standing_stops_and_wraps() {
    koru_features::testing::with(koru_features::Features::ALL_OFF, || {
        let (mut v, mut workspace) = container();
        assert!(press(&mut v, &mut workspace.ws, NamedKey::F6));
        assert_eq!(v.chrome_focus, Some(ChromeStop::Lane(LaneControl::Toggle)));
        assert!(press(&mut v, &mut workspace.ws, NamedKey::F6));
        assert_eq!(
            v.chrome_focus,
            Some(ChromeStop::Lane(LaneControl::Toggle)),
            "the pane is shut: the lane is the only stop"
        );

        assert!(v.key(
            &mut workspace.ws,
            &Key::Character("e".into()),
            Some("e"),
            PRIMARY_SHIFT
        ));
        assert!(v.sidebar.is_open());
        assert!(press(&mut v, &mut workspace.ws, NamedKey::F6));
        assert!(
            matches!(v.chrome_focus, Some(ChromeStop::Apps(_))),
            "{:?}",
            v.chrome_focus
        );
        assert!(press(&mut v, &mut workspace.ws, NamedKey::F6));
        assert_eq!(
            v.chrome_focus,
            Some(ChromeStop::Lane(LaneControl::Toggle)),
            "wraps"
        );
    });
}

/// The arrows move within a stop; Enter activates; Escape leaves.
#[test]
fn arrows_move_within_a_stop_enter_activates_and_escape_leaves() {
    // The Library and Chats: two apps to move between.
    let two = koru_features::Features {
        ai: true,
        ..koru_features::Features::ALL_OFF
    };
    koru_features::testing::with(two, || {
        let (mut v, mut workspace) = container();
        assert!(v.key(
            &mut workspace.ws,
            &Key::Character("e".into()),
            Some("e"),
            PRIMARY_SHIFT
        ));
        // Lane → apps.
        press(&mut v, &mut workspace.ws, NamedKey::F6);
        press(&mut v, &mut workspace.ws, NamedKey::F6);
        let shown = NavigatorMode::visible();
        let lead = lead(&v);
        // Home leads the row; the Library, the active app, is second.
        let documents = shown
            .iter()
            .position(|m| *m == NavigatorMode::Library)
            .expect("the Library is shown");
        assert_eq!(
            v.chrome_focus,
            Some(ChromeStop::Apps(documents + lead)),
            "lands on the active app"
        );
        assert!(press(&mut v, &mut workspace.ws, NamedKey::ArrowRight));
        assert_eq!(v.chrome_focus, Some(ChromeStop::Apps(documents + lead + 1)));
        assert!(press(&mut v, &mut workspace.ws, NamedKey::Enter));
        assert_eq!(
            v.explore.navigator_mode(),
            shown[documents + 1],
            "Enter shows the app"
        );
        // Past the last app are Help, App settings and the profile square,
        // then it wraps. ↓ walks the rail as → does.
        for _ in 0..shown.len() + lead {
            press(&mut v, &mut workspace.ws, NamedKey::ArrowDown);
        }
        assert_eq!(
            v.chrome_focus,
            Some(ChromeStop::Apps(documents + lead)),
            "wrapped past the foot"
        );
        // The workspace squares lead the rail; Enter on the open one is
        // already answered.
        for _ in 0..documents + lead {
            press(&mut v, &mut workspace.ws, NamedKey::ArrowLeft);
        }
        assert_eq!(v.chrome_focus, Some(ChromeStop::Apps(0)));
        assert!(press(&mut v, &mut workspace.ws, NamedKey::Enter));
        assert!(
            !v.explore.popover_open(),
            "Enter on the open workspace's square opens nothing"
        );
        // The `…` after them opens the menu.
        for _ in 0..lead - 1 {
            press(&mut v, &mut workspace.ws, NamedKey::ArrowRight);
        }
        assert_eq!(v.chrome_focus, Some(ChromeStop::Apps(lead - 1)));
        assert!(press(&mut v, &mut workspace.ws, NamedKey::Enter));
        assert!(v.explore.popover_open(), "Enter on the `…` opens the menu");
        assert!(press(&mut v, &mut workspace.ws, NamedKey::Escape));
        assert!(!v.explore.popover_open(), "Escape shuts the popover first");
        assert!(press(&mut v, &mut workspace.ws, NamedKey::Escape));
        assert_eq!(v.chrome_focus, None, "and then leaves the chrome");
    });
}

/// Enter on the lane's toggle shuts the pane; the lane keeps the keyboard
/// and the stops that went with the pane are gone from the rotation.
#[test]
fn enter_on_the_toggle_shuts_the_pane_and_the_lane_keeps_the_keyboard() {
    koru_features::testing::with(koru_features::Features::ALL_OFF, || {
        let (mut v, mut workspace) = container();
        assert!(v.key(
            &mut workspace.ws,
            &Key::Character("e".into()),
            Some("e"),
            PRIMARY_SHIFT
        ));
        press(&mut v, &mut workspace.ws, NamedKey::F6);
        assert_eq!(v.chrome_focus, Some(ChromeStop::Lane(LaneControl::Toggle)));
        assert!(press(&mut v, &mut workspace.ws, NamedKey::Enter));
        assert!(!v.sidebar.is_open());
        assert_eq!(v.chrome_focus, Some(ChromeStop::Lane(LaneControl::Toggle)));
        press(&mut v, &mut workspace.ws, NamedKey::F6);
        assert_eq!(
            v.chrome_focus,
            Some(ChromeStop::Lane(LaneControl::Toggle)),
            "no apps or floor stop while the pane is shut"
        );
        // A press anywhere moves the keyboard.
        v.mouse_down(
            &mut workspace.ws,
            v.viewport.0 * 0.5,
            v.viewport.1 * 0.5,
            false,
        );
        assert_eq!(v.chrome_focus, None);
    });
}

/// **`Ctrl+Shift+↓`/`↑` on a rail view the keyboard is on moves it**, and the
/// keyboard goes with it; at the top there is nowhere to go and the chord is
/// still the view's. The order is what the session saves, and the digits stay
/// with the slots — the user, 2026-11-03: "if I move Chats to first
/// position, it becomes Alt+1".
#[test]
fn the_move_chords_move_the_focused_rail_view_and_the_slots_keep_their_digits() {
    koru_features::testing::with(koru_features::Features::ALL_ON, || {
        let (mut v, mut workspace) = container();
        assert!(v.key(
            &mut workspace.ws,
            &Key::Character("e".into()),
            Some("e"),
            PRIMARY_SHIFT
        ));
        // `F6` round to the rail: the bell and the lane come first while
        // reminders are shown.
        for _ in 0..4 {
            if matches!(v.chrome_focus, Some(ChromeStop::Apps(_))) {
                break;
            }
            press(&mut v, &mut workspace.ws, NamedKey::F6);
        }
        let default = NavigatorMode::visible();
        let chats = default.iter().position(|m| *m == NavigatorMode::Chats);
        let chats = chats.expect("Chats is shown");
        let lead = lead(&v);
        // Onto Chats, and up the rail to the top: one place per chord.
        for _ in 0..chats {
            press(&mut v, &mut workspace.ws, NamedKey::ArrowDown);
        }
        assert_eq!(v.chrome_focus, Some(ChromeStop::Apps(chats + lead)));
        let up = Key::Named(NamedKey::ArrowUp);
        for at in (0..chats).rev() {
            assert!(v.key(&mut workspace.ws, &up, None, PRIMARY_SHIFT));
            assert_eq!(
                v.chrome_focus,
                Some(ChromeStop::Apps(at + lead)),
                "follows it"
            );
        }
        assert_eq!(v.explore.rail_modes()[0], NavigatorMode::Chats);
        assert!(
            v.key(&mut workspace.ws, &up, None, PRIMARY_SHIFT),
            "at the top the chord is still the view's"
        );
        assert_eq!(v.chrome_focus, Some(ChromeStop::Apps(lead)));
        assert_eq!(v.explore.rail_modes()[0], NavigatorMode::Chats);
        // First in the rail, so `Alt+1` — and the Library, one down, `Alt+2`.
        assert_eq!(
            v.explore.rail_shortcut(NavigatorMode::Chats),
            Some(koru_keys::ShortcutId::ShowRailView1)
        );
        assert_eq!(
            v.explore.rail_shortcut(NavigatorMode::Library),
            Some(koru_keys::ShortcutId::ShowRailView2)
        );
        // The ring stays on Chats while the digits are pressed.
        assert!(alt_digit(&mut v, &mut workspace.ws, "3"));
        assert_eq!(
            v.explore.navigator_mode(),
            NavigatorMode::Tasks,
            "Chats, Library, Tasks: the third slot"
        );
        assert!(alt_digit(&mut v, &mut workspace.ws, "1"));
        assert_eq!(v.explore.navigator_mode(), NavigatorMode::Chats);
        assert_eq!(v.chrome_focus, Some(ChromeStop::Apps(lead)));

        // Down once: Chats under the Library.
        let down = Key::Named(NamedKey::ArrowDown);
        assert!(v.key(&mut workspace.ws, &down, None, PRIMARY_SHIFT));
        assert_eq!(
            &v.explore.rail_modes()[..2],
            &[NavigatorMode::Library, NavigatorMode::Chats]
        );
        assert_eq!(v.chrome_focus, Some(ChromeStop::Apps(1 + lead)));
        // Enter shows the view the ring is on, which is the one that moved.
        assert!(press(&mut v, &mut workspace.ws, NamedKey::Enter));
        assert_eq!(v.explore.navigator_mode(), NavigatorMode::Chats);

        let mut settings = koru_workspace_host::Settings::default();
        koru_workspace_host::View::capture(&v, &mut settings);
        assert!(
            settings.rail_order.contains("library,chats,tasks"),
            "{}",
            settings.rail_order
        );

        // The digits stayed with the slots: Chats is second now, so `Alt+2`.
        assert!(press(&mut v, &mut workspace.ws, NamedKey::Escape));
        assert!(alt_digit(&mut v, &mut workspace.ws, "1"));
        assert_eq!(v.explore.navigator_mode(), NavigatorMode::Library);
        assert!(alt_digit(&mut v, &mut workspace.ws, "2"));
        assert_eq!(v.explore.navigator_mode(), NavigatorMode::Chats);
        assert_eq!(
            v.explore.rail_shortcut(NavigatorMode::Chats),
            Some(koru_keys::ShortcutId::ShowRailView2)
        );
    });
}

fn alt_digit(v: &mut MainView, ws: &mut WorkspaceDoc, digit: &str) -> bool {
    v.key(
        ws,
        &Key::Character(digit.into()),
        Some(digit),
        koru_keys::VIEW,
    )
}

/// **A hidden view takes no slot, so the digits count only what is drawn.**
/// With Tasks and Koru AI's Chats on alone, the rail is the Library, Tasks,
/// Chats — and with Tasks off it is the Library and Chats, so Chats is
/// `Alt+2`. A digit with no view in its slot falls through to the
/// tab as an unbound key would: nothing is shown and nothing is claimed.
#[test]
fn a_hidden_view_takes_no_slot_and_an_empty_slots_digit_falls_through() {
    use koru_features::Features;
    let chats_alone = Features {
        ai: true,
        ..Features::ALL_OFF
    };
    koru_features::testing::with(chats_alone, || {
        let (mut v, mut workspace) = container();
        assert_eq!(
            v.explore.rail_modes(),
            [NavigatorMode::Library, NavigatorMode::Chats]
        );
        assert!(alt_digit(&mut v, &mut workspace.ws, "2"));
        assert_eq!(v.explore.navigator_mode(), NavigatorMode::Chats);
        assert_eq!(
            v.explore.rail_shortcut(NavigatorMode::Chats),
            Some(koru_keys::ShortcutId::ShowRailView2)
        );
        assert_eq!(v.explore.rail_shortcut(NavigatorMode::Tasks), None);
        assert!(
            !alt_digit(&mut v, &mut workspace.ws, "3"),
            "the third slot is empty: the key is not the container's"
        );
        assert_eq!(v.explore.navigator_mode(), NavigatorMode::Chats);
    });
}

/// Without the keyboard on the rail the chord is not the rail's: the order
/// stays as it is.
#[test]
fn the_move_chords_leave_the_rail_alone_without_the_keyboard_on_it() {
    koru_features::testing::with(koru_features::Features::ALL_ON, || {
        let (mut v, mut workspace) = container();
        let before = v.explore.rail_modes();
        v.key(
            &mut workspace.ws,
            &Key::Named(NamedKey::ArrowDown),
            None,
            PRIMARY_SHIFT,
        );
        assert_eq!(v.chrome_focus, None);
        assert_eq!(v.explore.rail_modes(), before);
    });
}

/// Enter and the focus ring read the same rail controls. The sole footer
/// control now opens the Profile menu, including Settings and Help.
#[test]
fn enter_on_the_rails_foot_activates_the_control_the_ring_is_on() {
    use crate::panes::explore::PopoverKind;
    koru_features::testing::with(koru_features::Features::ALL_OFF, || {
        let (mut v, mut workspace) = container();
        assert!(v.key(
            &mut workspace.ws,
            &Key::Character("e".into()),
            Some("e"),
            PRIMARY_SHIFT
        ));
        press(&mut v, &mut workspace.ws, NamedKey::F6);
        press(&mut v, &mut workspace.ws, NamedKey::F6);
        let index = v.explore.rail_modes().len() + lead(&v);
        for _ in 0..=index {
            if v.chrome_focus == Some(ChromeStop::Apps(index)) {
                break;
            }
            press(&mut v, &mut workspace.ws, NamedKey::ArrowDown);
        }
        assert_eq!(
            v.explore_chrome_focus(),
            Some(ExploreChromeFocus::RailProfile)
        );
        assert!(press(&mut v, &mut workspace.ws, NamedKey::Enter));
        assert!(v.explore.popover_is(PopoverKind::Profiles));
    });
}
