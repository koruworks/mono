// SPDX-License-Identifier: MPL-2.0

//! The same pane in a window of its own and in one of Koru's tabs.

use koru_workspace_host::accessibility::ObjectKey;

use super::tasks::BENCH;
use super::*;

const TAB: u64 = 7;

/// [`BENCH`] over one page, in a window of its own or in a tab.
fn standing(tab: Option<u64>, page: &ExploreEntry, workspace: WorkspaceId) -> Fixture {
    let mut f = fixture_in(&BENCH, tab);
    f.view
        .set_pane_context(Vec::new(), f.profile, Vec::new(), Some(workspace));
    f.view.set_shown(true, Instant::now());
    f.view.set_entries(vec![page.clone()], None);
    let row = page.clone();
    f.until(|f| f.shows(&row));
    f
}

fn all(node: &SemanticNode, out: &mut Vec<SemanticNode>) {
    out.push(node.clone());
    for child in &node.children {
        all(child, out);
    }
}

/// Everything the app itself is made of, as the pane names it: what Koru
/// draws round it is the one thing that differs between the two.
fn own_parts(f: &Fixture) -> Vec<(String, Role, Option<String>, Option<String>)> {
    let mut nodes = Vec::new();
    all(&f.said(), &mut nodes);
    nodes
        .into_iter()
        .filter_map(|node| {
            let at = match f.view.host.tab() {
                Some(frame) => frame.own(node.occurrence)?,
                None => node.occurrence,
            };
            (at.object != ObjectKey::Surface(chrome::SURFACE))
                .then(|| (at.locator(), node.role, node.label, node.value))
        })
        .collect()
}

#[test]
fn an_app_says_the_same_in_a_tab_as_in_a_window_of_its_own() {
    let page = entry(None, 0, "Alpha", KIND_DOCUMENT);
    let workspace = WorkspaceId::new();
    let window = standing(None, &page, workspace);
    let mut tab = standing(Some(TAB), &page, workspace);
    let said = own_parts(&window);
    assert!(said.len() > 6, "the field, the buttons, the row, the tasks");
    assert_eq!(said, own_parts(&tab));

    // Told to a screen reader, every one of them is the tab's own: nothing
    // is called what the window calls it, and each name leads back.
    let mut told = Vec::new();
    all(&tab.said(), &mut told);
    let mut heard = Vec::new();
    all(&window.said(), &mut heard);
    let frame = tab.view.host.tab().unwrap();
    for node in &told {
        assert!(
            !heard
                .iter()
                .any(|other| other.occurrence == node.occurrence),
            "{} is said by both",
            node.occurrence.locator()
        );
        let own = frame.own(node.occurrence).expect("one of the pane's");
        assert_eq!(frame.told(own), node.occurrence);
    }
    // A name the window says is nobody in the tab.
    let row = heard
        .iter()
        .find(|node| node.label.as_deref() == Some("Alpha"))
        .unwrap()
        .occurrence;
    assert!(
        !tab.view
            .accessibility_action(&mut tab.ws, row, Action::Focus, None)
    );

    // Where things are is said in the window's coordinates.
    let before = tab.said().bounds.unwrap();
    tab.view.set_origin(300.0, 40.0);
    let after = tab.said().bounds.unwrap();
    assert_eq!((after.x, after.y), (before.x + 300.0, before.y + 40.0));
    assert_eq!((after.w, after.h), (before.w, before.h));
}

/// Four may run in Koru's tabs. A window of its own is a process of its own
/// and is not counted among them.
#[test]
fn only_apps_in_tabs_are_counted_among_the_running() {
    let page = entry(None, 0, "Alpha", KIND_DOCUMENT);
    let workspace = WorkspaceId::new();
    let window = standing(None, &page, workspace);
    assert!(window.view.is_running());
    assert_eq!(limit::taken(), 0);
    let tab = standing(Some(TAB), &page, workspace);
    assert_eq!(limit::taken(), 1);
    drop(tab);
    assert_eq!(limit::taken(), 0, "a closed tab gives its seat back");
}
