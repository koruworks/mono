// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_workspace_host::accessibility::{ViewSlot, WindowSlot};

#[test]
fn local_search_prompt_projects_refresh_and_retires_its_actions_when_closed() {
    let (mut view, mut workspace) = crate::mainview::harness::container();
    let mut search = crate::search::SearchSurface::for_workspace(
        koru_core::ProfileId::new(),
        view.current_workspace().unwrap(),
        "Workspace".into(),
    );
    let (field, engine) = search.dictation_field();
    field.set_text(engine, "needle");
    view.search = Some(search);
    let cx = Shell {
        window: WindowSlot::from_raw(1),
        view: ViewSlot::from_raw(1),
        viewport: view.viewport,
        lang: koru_i18n::Lang::En,
    };
    view.seat_accessibility(cx.window);
    let node = view.local_search_semantics(&cx).unwrap();
    let refresh = node.children.last().unwrap().occurrence;
    assert!(view.local_search_target(refresh));
    assert!(view.accessibility_action(&mut workspace.ws, refresh, Action::Focus, None));
    assert_eq!(view.accessibility_focus(cx.view), Some(refresh));
    view.search = None;
    assert!(!view.local_search_target(refresh));
    assert!(!view.accessibility_action(&mut workspace.ws, refresh, Action::Click, None));
}
