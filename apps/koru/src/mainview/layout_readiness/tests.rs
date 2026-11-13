// SPDX-License-Identifier: MPL-2.0
use super::*;
use crate::leaf::Leaf;
use crate::mainview::{
    harness::*,
    panes::{PanePath, SplitDir},
    tab::Tab,
    tab_rules::KoruTabs,
};

#[test]
fn unfocused_shown_document_keeps_frame_wake_but_hidden_tab_does_not() {
    let (mut view, mut workspace) = container();
    let doc = a_document(&mut workspace.ws, "split");
    let leaf = Leaf::document(&workspace.ws, doc);
    assert!(leaf.layout_needs_frame());
    view.panes.split(
        &PanePath::root(),
        SplitDir::Right,
        Tab::document(leaf, "split"),
    );
    view.panes.set_focus(PanePath::root().child(0));
    assert!(
        view.shown_tabs_animating(),
        "keyboard focus does not hide the other pane"
    );
    let group = view.panes.group_mut(&PanePath::root().child(1)).unwrap();
    let welcome = group.tabs_mut().push(Tab::welcome());
    group.select(welcome);
    assert!(
        !view.shown_tabs_animating(),
        "hidden unprepared document must not keep waking"
    );
}

#[test]
fn reactivating_hidden_document_refreshes_calendar_before_sizing_or_draw() {
    let (mut view, workspace) = on_document();
    let document_index = view.tabs().active();
    let node = if let TabView::Leaf(leaf) = &view.tabs().active_tab().view {
        leaf.body().rows[0].id
    } else {
        panic!("document")
    };
    if let TabView::Leaf(leaf) = &mut view.tabs_mut().active_view() {
        leaf.set_reminder_chips(
            [(
                node,
                vec![koru_editor::reminders::InlineChip {
                    reminder_id: "r".into(),
                    label: "Tomorrow".into(),
                    paused: false,
                    snoozed: false,
                    attention: false,
                    handled: false,
                }],
            )]
            .into_iter()
            .collect(),
        );
    }
    view.refresh_document_calendar();
    view.tabs_mut().select(0);
    view.reminder_environment.local_day = view.reminder_environment.local_day.succ_opt().unwrap();
    view.reminder_environment.resolution.current_zone =
        koru_core::time::TimeZoneName::parse("Pacific/Auckland").unwrap();
    assert!(
        !view.refresh_document_calendar(),
        "hidden tab does no preparation"
    );
    view.tabs_mut().select(document_index);
    view.size_visible_groups();
    let day = view.reminder_environment.local_day;
    let zone = view.reminder_environment.resolution.current_zone.clone();
    let TabView::Leaf(leaf) = view.tabs_mut().active_view() else {
        panic!("document")
    };
    assert!(
        !leaf.set_calendar_context(day, &zone),
        "activation already installed the current snapshot"
    );
    // Keep the original in-memory workspace alive; no Store is involved.
    assert!(workspace.ws.read(node).is_ok());
}
