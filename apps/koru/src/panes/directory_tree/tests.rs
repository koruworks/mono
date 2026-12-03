// SPDX-License-Identifier: MPL-2.0

use super::*;

fn file(index: usize) -> Row {
    Row {
        target: DirectoryTarget {
            root: koru_store_core::ids::DirectoryRootId::from_uuid(uuid::Uuid::nil()),
            relative: koru_api_client::directory_roots::DirectoryPath::from_path(
                std::path::Path::new(&format!("{index}.txt")),
            ),
        },
        name: format!("{index}.txt"),
        depth: 1,
        kind: DirectoryEntryKind::File,
        expanded: false,
        available: true,
    }
}

#[test]
fn ten_thousand_entries_only_layout_visible_rows() {
    let mut tree = Tree::default();
    tree.enabled = true;
    tree.available = true;
    tree.rows = (0..10_000).map(file).collect();
    let band = Rect::new(0., 0., 300., 260.);
    assert!(tree.visible_range(band).len() <= 10);
    tree.list.scroll = 250_000.;
    let visible = tree.visible_range(band);
    assert!(visible.start > 8_000);
    assert!(visible.len() <= 10);
}

#[test]
fn typed_search_reveal_waits_for_row_then_focuses_and_scrolls_it() {
    let mut tree = Tree::default();
    tree.enabled = true;
    let band = Rect::new(0., 0., 300., 260.);
    let target = file(99).target;
    assert!(!tree.reveal(&target, band));
    tree.set_rows((0..100).map(file).collect());
    assert!(tree.reveal(&target, band));
    assert_eq!(tree.list.selected, 99);
    assert!(tree.list.scroll > 0.);
    assert!(tree.has_focus());
}

#[test]
fn unavailable_root_context_action_is_typed_and_never_applies_to_child_files() {
    let mut tree = Tree::default();
    tree.enabled = true;
    let mut root = file(0);
    root.depth = 0;
    root.kind = DirectoryEntryKind::Directory;
    root.available = false;
    let target = root.target.clone();
    tree.set_rows(vec![root, file(1)]);
    let band = Rect::new(0., 0., 300., 260.);
    assert!(tree.reveal(&target, band));
    assert!(matches!(tree.root_menu(band), Some(Action::RootMenu(found, _)) if found == target));
    let row = tree.row_rect(band, 0);
    assert!(
        matches!(tree.context(band, row.x + 1., row.y + 1.), Some(Action::RootMenu(found, _)) if found == target)
    );
    tree.list.selected = 1;
    assert!(tree.root_menu(band).is_none());
}

/// **The section has no add row** — attaching a folder is the Library `+`'s
/// *External folder…* — so the first row is the first attached folder, and a
/// link in it only opens outside.
#[test]
fn the_first_row_is_the_first_attached_folder_and_links_only_open_externally() {
    let mut tree = Tree::default();
    tree.enabled = true;
    tree.available = true;
    assert_eq!(tree.action(0), None, "nothing attached, nothing to press");
    let mut row = file(0);
    row.kind = DirectoryEntryKind::Link;
    let target = row.target.clone();
    tree.rows.push(row);
    assert_eq!(tree.action(0), Some(Action::OpenInApp(target)));
}

#[test]
fn root_section_is_bounded_and_hidden_without_workspace() {
    let mut tree = Tree::default();
    assert_eq!(tree.height(400.), 0.);
    tree.enabled = true;
    assert_eq!(tree.height(400.), 0., "nothing attached takes no room");
    tree.rows = (0..100).map(file).collect();
    assert_eq!(tree.height(400.), 180.);
    assert_eq!(tree.height(0.), 0.);
}

fn context() -> crate::panes::explore::accessibility::Context {
    use koru_workspace_host::accessibility::{ViewSlot, WindowSlot};
    crate::panes::explore::accessibility::Context {
        window: WindowSlot::from_raw(1),
        view: ViewSlot::from_raw(1),
        area: Rect::new(0., 0., 300., 260.),
        rail: Rect::new(0., 0., 0., 0.),
        viewport: (1000., 700.),
        lang: koru_i18n::Lang::En,
    }
}

#[test]
fn semantic_row_opens_typed_target_and_stale_row_cannot_open_replacement() {
    let mut tree = Tree::default();
    tree.enabled = true;
    tree.available = true;
    tree.set_rows(vec![file(1), file(2)]);
    let cx = context();
    let old = tree.semantics(&cx, cx.area).children[0].occurrence;
    assert_eq!(
        tree.accessibility_action(old, accesskit::Action::Click, cx.area),
        Some(Some(Action::Open(file(1).target)))
    );
    tree.set_rows(vec![file(2), file(1)]);
    assert_eq!(tree.semantics(&cx, cx.area).children[1].occurrence, old);
    assert_eq!(tree.list.selected, 1);
    tree.set_rows(vec![file(2)]);
    tree.set_rows(vec![file(1), file(2)]);
    assert_ne!(tree.semantics(&cx, cx.area).children[0].occurrence, old);
    assert_eq!(
        tree.accessibility_action(old, accesskit::Action::Click, cx.area),
        None
    );
}

#[test]
fn semantic_unavailable_folder_is_named_and_cannot_expand() {
    let mut tree = Tree::default();
    tree.enabled = true;
    let mut row = file(1);
    row.kind = DirectoryEntryKind::Directory;
    row.available = false;
    tree.set_rows(vec![row]);
    let cx = context();
    let semantics = tree.semantics(&cx, cx.area);
    assert!(
        !semantics.children[0]
            .description
            .as_deref()
            .unwrap_or_default()
            .is_empty()
    );
    assert_eq!(
        tree.accessibility_action(
            semantics.children[0].occurrence,
            accesskit::Action::Expand,
            cx.area
        ),
        None
    );
    assert!(tree.focus(cx.area));
    assert!(tree.accessible_focus(&cx).is_some());
}
