// SPDX-License-Identifier: MPL-2.0

//! A Frond that is edited while its window is open: what is on screen, and
//! what a person was in the middle of, outlives the script.

use super::slots::Desk;
use super::tasks::{BENCH, Bench};
use super::*;

/// The task list under the editor instead of beside it, and other words.
fn reshaped() -> String {
    let moved = BENCH[1]
        .1
        .replace(
            "{ type: \"Split\", children: [",
            "{ type: \"Column\", align: \"stretch\", children: [",
        )
        .replace("label: \"Clear\"", "label: \"Reshaped\"");
    assert!(moved.contains("Reshaped") && !moved.contains("Split\", children"));
    moved
}

fn tree(f: &Fixture) -> String {
    format!("{:?}", f.view.snapshot.as_ref().unwrap().tree)
}

fn said(f: &Fixture) -> String {
    format!("{:?}", f.view.frame.semantics())
}

fn code(f: &Fixture) -> Option<&'static str> {
    f.view.faults.shown().map(|(_, error)| error.code.as_str())
}

/// Moving the panes about loses nothing: the page with what was just typed
/// and its undo, the tabs, the field, and how far the tasks were scrolled.
#[test]
fn a_saved_change_moves_the_panes_and_loses_nothing_in_them() {
    let mut bench = Bench::new();
    let b = bench.desk.b.clone();
    bench.desk.pick(&b);
    bench.desk.click_editor();
    assert!(bench.desk.typed("Q", ModifiersState::empty()));
    bench.click_field();
    bench.type_("beta");
    let scroll = bench.scroll_many_tasks();
    assert!(scroll > 0.0);
    bench.desk.click_editor();
    let tabs = bench.desk.tabs();
    let before = bench.view().tasks.rect();

    bench.desk.f.source.write("frond.js", &reshaped());
    bench.desk.f.until(|f| tree(f).contains("Reshaped"));

    let after = bench.view().tasks.rect();
    assert!(after.y > before.y, "{before:?} {after:?}");
    assert_eq!(bench.view().tasks.page().unwrap().scroll_for_test(), scroll);
    assert_eq!(bench.desk.tabs(), tabs);
    assert_eq!(bench.desk.shown(), Some(b.id));
    assert_eq!(bench.field(), "beta");
    bench.hears("input beta");
    // The keyboard is still in the page, and so is what it had done.
    assert!(bench.view().in_editor());
    assert!(bench.desk.words().contains('Q'));
    assert!(bench.desk.typed("z", koru_keys::PRIMARY));
    assert!(!bench.desk.words().contains('Q'));
    // Said for a moment, and then not.
    assert!(said(&bench.desk.f).contains("FrondReloaded"));
    let later = bench.view().maintenance_deadline().unwrap() + SAY_RELOADED;
    bench.desk.f.view.maintain(&mut bench.desk.f.ws, later);
    assert!(!said(&bench.desk.f).contains("FrondReloaded"));
}

#[test]
fn a_bad_save_is_said_under_a_window_that_still_works() {
    let mut desk = Desk::over(&BENCH);
    let a = desk.a.clone();
    desk.pick(&a);
    desk.click_editor();
    desk.f.source.write("frond.js", "export function render( {");
    desk.f.until(|f| code(f) == Some("script_invalid"));
    let shown = said(&desk.f);
    assert!(shown.contains("script_invalid · frond.js:1:"), "{shown}");
    assert!(desk.f.shows(&a), "the list is still there");
    assert!(desk.typed("Q", ModifiersState::empty()));
    assert!(desk.words().contains('Q'));

    // Koru's own strip, reached by the keyboard like the rest.
    for key in [RETRY, COPY, LEAVE] {
        assert!(desk.f.view.stops.contains(&key));
    }
    let card = desk.f.view.frame.node(chrome::TROUBLE.card).unwrap().rect;
    let tasks = desk.f.view.tasks.rect();
    assert!(card.h > 0.0 && tasks.h > 0.0);
    assert!(tasks.y + tasks.h <= card.y, "it covers nothing");
    desk.f.press(COPY);
    assert!(COPIED.take().unwrap().contains("script_invalid"));

    // Trying again with nothing mended says the same.
    desk.f.press(RETRY);
    desk.f.view.maintain(&mut desk.f.ws, Instant::now());
    assert_eq!(code(&desk.f), Some("script_invalid"));

    desk.f.source.write("frond.js", &reshaped());
    desk.f.until(|f| tree(f).contains("Reshaped"));
    desk.f.until(|f| code(f).is_none());
    assert!(desk.words().contains('Q'));
}

/// The tree after a failed event is a good one, and must not hide it.
#[test]
fn an_event_that_failed_stays_said_until_one_does_not() {
    let script = BENCH[1].1.replace(
        "return { ...state, token:",
        "if (!state.token) { state.token = 1; throw new Error('mislaid') } return { ...state, token:",
    );
    let files = [BENCH[0], ("frond.js", script.as_str())];
    let mut desk = Desk::over(&files);
    let clear = lower::key("button", &["clear"]);
    desk.f.press(clear);
    desk.f.until(|f| code(f) == Some("script_threw"));
    desk.f.view.set_trashed(vec![desk.b.clone()]);
    let row = desk.a.clone();
    desk.f.until(|f| f.shows(&row));
    assert!(said(&desk.f).contains("mislaid"));
    desk.f.press(clear);
    desk.f.until(|f| code(f).is_none());
}

/// The window goes on without the Frond: its page can be written in, and it
/// says why nothing else answers.
#[test]
fn a_frond_that_keeps_getting_stuck_leaves_the_page_usable() {
    let script = BENCH[1].1.replace(
        "return { ...state, token:",
        "return (() => { while (true) {} })() ?? { ...state, token:",
    );
    let mut desk = Desk::over(&[BENCH[0], ("frond.js", script.as_str())]);
    let a = desk.a.clone();
    desk.pick(&a);
    for _ in 0..3 {
        let before = desk.f.view.snapshot.as_ref().unwrap().generation;
        desk.f.press(lower::key("button", &["clear"]));
        desk.f.until(|f| {
            f.view.faults.halted || f.view.snapshot.as_ref().unwrap().generation > before
        });
        assert_eq!(code(&desk.f), Some("timed_out"));
    }
    assert!(desk.f.view.faults.halted);
    assert!(said(&desk.f).contains("Koru stopped it"));
    desk.click_editor();
    assert!(desk.typed("Q", ModifiersState::empty()));
    assert!(desk.words().contains('Q'));
    desk.f.source.write("frond.js", BENCH[1].1);
    desk.f.until(|f| f.view.faults.shown().is_none());
}

#[test]
fn a_folder_that_goes_away_is_a_warning_and_no_more() {
    let mut desk = Desk::over(&BENCH);
    desk.f.source.set_gone(true);
    desk.f.until(|f| code(f) == Some("source_unreadable"));
    let (title, _) = desk.f.view.faults.shown().unwrap();
    assert_eq!(title, Key::FrondFolderUnreadable);
    let a = desk.a.clone();
    desk.pick(&a);
    assert_eq!(desk.shown(), Some(a.id));
    desk.f.source.set_gone(false);
    desk.f.until(|f| code(f).is_none());
}

/// Nothing was ever drawn, so there is nothing to keep: the whole window says
/// why, and it opens by itself once the file is right.
#[test]
fn a_first_tree_that_is_too_large_is_a_page_and_mends_itself() {
    let many = BENCH[1].1.replace(
        "{ type: \"Text\", text: state.log.join(\"|\") },",
        "...Array.from({ length: 5000 }, () => ({ type: \"Spacer\" })),",
    );
    let mut f = fixture(&[BENCH[0], ("frond.js", many.as_str())]);
    f.open(WorkspaceId::new());
    f.until(|f| f.view.faults.shown().is_some());
    assert_eq!(code(&f), Some("tree_too_large"));
    assert!(f.view.frame.contains(RETRY) && f.view.frame.contains(COPY));
    // A screen reader is told what the page says, not only the app's name.
    let heard = format!("{:?}", f.said());
    assert!(
        heard.contains(koru_i18n::t(crate::format::lang(), Key::FrondCouldNotStart)),
        "{heard}"
    );
    assert!(!f.view.frame.contains(chrome::TROUBLE.card));
    assert!(f.view.frame.contains(CLASSIC));
    f.source.write("frond.js", BENCH[1].1);
    f.until(|f| f.shows(&f.folder));
    assert_eq!(code(&f), None);
}

/// Whatever a script throws, the window's size does not follow it.
#[test]
fn a_long_error_is_cut_short() {
    let script = "export const init = () => { throw new Error('x '.repeat(100000)) };
                  export const onEvent = () => {};
                  export const render = () => ({});";
    let mut f = fixture(&[BENCH[0], ("frond.js", script)]);
    f.open(WorkspaceId::new());
    f.until(|f| f.view.faults.shown().is_some());
    let retry = f.view.frame.node(RETRY).unwrap().rect;
    assert!(retry.y + retry.h < 600.0, "{retry:?}");
}
