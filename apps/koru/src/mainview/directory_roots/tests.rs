// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::directory_roots::{DirectoryRoot, DirectoryRootIdentity};

fn state() -> DirectoryRootState {
    DirectoryRootState {
        root: DirectoryRoot {
            id: DirectoryRootId::from_uuid(uuid::Uuid::nil()),
            workspace: koru_store_core::ids::WorkspaceId::from_uuid(uuid::Uuid::nil()),
            path: DirectoryPath::from_path(Path::new("folder")),
            identity: DirectoryRootIdentity {
                object_key: "folder".into(),
                ancestor_keys: vec![],
            },
            position: 0,
            blocked_by: None,
        },
        status: DirectoryRootStatus::Active,
    }
}

#[test]
fn local_search_refuses_stale_workspace_and_reveals_the_typed_active_root() {
    let (mut view, _) = crate::mainview::harness::container();
    let workspace = view.current_workspace().unwrap();
    let mut root = state();
    root.root.workspace = store_id(workspace);
    let item = target(root.root.id, Path::new(""));
    view.directory_ui.snapshot = Some(DirectoryRootsSnapshot {
        revision: 1,
        roots: vec![root],
    });
    view.directory_ui.expanded.push(item.clone());
    view.search_only = true;
    assert!(!view.open_directory_search_target(
        workspace,
        item.clone(),
        DirectoryEntryKind::Directory
    ));
    view.search_only = false;
    assert!(!view.open_directory_search_target(
        WorkspaceId::new(),
        item.clone(),
        DirectoryEntryKind::Directory
    ));
    assert!(!view.explore.directory_tree.has_focus());
    assert!(view.open_directory_search_target(workspace, item, DirectoryEntryKind::Directory));
    assert!(view.explore.directory_tree.has_focus());
    assert!(view.directory_ui.search_reveal.is_none());
}

#[test]
fn cancel_clears_deferred_reveal_and_originating_path() {
    let mut ui = DirectoryUi::default();
    let intent = ui.generations.begin_launch();
    let root = state();
    ui.launch_path = Some(PathBuf::from("folder/file"));
    ui.reveal = Some((
        intent,
        app_id(root.root.workspace),
        target(root.root.id, Path::new("file")),
        false,
    ));
    ui.cancel_launch();
    assert!(ui.reveal.is_none());
    assert!(ui.launch_path.is_none());
    assert!(!ui.generations.launch_is_current(intent));
    assert!(ui.can_start_launch());
}

#[test]
fn cancelled_runtime_switch_releases_only_its_originating_directory_intent() {
    let (mut view, _) = crate::mainview::harness::container();
    let origin = uuid::Uuid::new_v4();
    view.directory_ui.instance = Some(origin);
    let old = view.directory_ui.generations.begin_launch();
    view.directory_ui.cancel_launch();
    let current = view.directory_ui.generations.begin_launch();
    view.directory_ui.launch_path = Some(PathBuf::from("new/file.txt"));
    assert!(view.directory_navigation_cancel(origin, old));
    assert!(view.directory_ui.generations.launch_is_current(current));
    assert!(view.directory_navigation_cancel(origin, current));
    assert!(view.directory_ui.can_start_launch());
    assert!(view.directory_ui.launch_path.is_none());
    assert!(
        view.error.is_none(),
        "a deliberate Cancel is not an error dialog"
    );
}

#[test]
fn navigation_failure_unblocks_next_launch_without_reviving_its_callback() {
    let mut ui = DirectoryUi::default();
    let origin = uuid::Uuid::from_u128(7);
    ui.instance = Some(origin);
    let intent = ui.generations.begin_launch();
    ui.launch_path = Some(PathBuf::from("folder/file.txt"));
    assert_eq!(
        ui.navigation_delivery(origin, intent),
        NavigationDelivery::Current
    );
    ui.cancel_launch();
    assert!(ui.can_start_launch());
    assert_eq!(
        ui.navigation_delivery(origin, intent),
        NavigationDelivery::Retired
    );
    assert_eq!(
        DirectoryUi::default().navigation_delivery(origin, intent),
        NavigationDelivery::Replacement
    );
}

#[test]
fn root_removal_clears_cache_and_rejects_pending_listing() {
    let mut ui = DirectoryUi::default();
    let root = state();
    let first = ui.generations.issue(RequestKind::Catalog);
    assert!(ui.install_snapshot(
        &first,
        DirectoryRootsSnapshot {
            revision: 1,
            roots: vec![root.clone()]
        }
    ));
    let target = target(root.root.id, Path::new(""));
    ui.expanded.push(target.clone());
    let pending = ui.generations.issue(RequestKind::Listing(target));
    let removed = ui.generations.issue(RequestKind::Catalog);
    assert!(ui.install_snapshot(
        &removed,
        DirectoryRootsSnapshot {
            revision: 2,
            roots: vec![]
        }
    ));
    assert!(ui.expanded.is_empty());
    assert!(!ui.generations.is_current(&pending));
}

#[test]
fn delayed_equal_revision_catalog_cannot_revive_dormant_root() {
    let mut ui = DirectoryUi::default();
    let active = state();
    let mut dormant = active.clone();
    dormant.status = DirectoryRootStatus::Dormant;
    let old = ui.generations.issue(RequestKind::Catalog);
    let new = ui.generations.issue(RequestKind::Catalog);
    assert!(ui.install_snapshot(
        &new,
        DirectoryRootsSnapshot {
            revision: 4,
            roots: vec![dormant]
        }
    ));
    assert!(!ui.install_snapshot(
        &old,
        DirectoryRootsSnapshot {
            revision: 4,
            roots: vec![active]
        }
    ));
    assert_eq!(
        ui.snapshot.unwrap().roots[0].status,
        DirectoryRootStatus::Dormant
    );
}

#[test]
fn native_confirmation_buttons_block_content_and_retire_after_cancel() {
    use koru_workspace_host::accessibility::{Scope, ViewSlot, WindowSlot};
    let (mut view, mut workspace) = crate::mainview::harness::container();
    view.seat_accessibility(WindowSlot::from_raw(1));
    view.directory_ui.generations.begin_launch();
    view.directory_ui.launch_path = Some(PathBuf::from("file.txt"));
    view.directory_ui.confirm = Some((
        PathBuf::from("folder"),
        koru_ui::Choice::new("Include folder", "Other files become browsable.")
            .answer("Choose workspace")
            .answer("Cancel"),
    ));
    assert_eq!(
        view.editable_target(),
        koru_workspace_host::routing::EditableTarget::None
    );
    let tree = view.semantics(ViewSlot::from_raw(1), Scope::Whole);
    let dialog = &tree[0].children[0];
    assert_eq!(dialog.role, accesskit::Role::Dialog);
    assert_eq!(dialog.children.len(), 2);
    let cancel = dialog.children[1].occurrence;
    assert!(view.accessibility_action(&mut workspace.ws, cancel, accesskit::Action::Click, None));
    assert!(view.directory_ui.can_start_launch());
    assert!(!view.accessibility_action(&mut workspace.ws, cancel, accesskit::Action::Click, None));
}

#[test]
fn keyboard_enters_local_folders_from_chrome_and_leaves_with_tab() {
    use crate::mainview::chrome_focus::{ChromeStop, LaneControl};
    let (mut view, mut workspace) = crate::mainview::harness::container();
    if !view.sidebar.is_open() {
        view.toggle_sidebar();
    }
    view.explore.directory_tree.enabled = true;
    view.explore.directory_tree.available = true;
    view.chrome_focus = Some(ChromeStop::Lane(LaneControl::Toggle));
    assert!(view.chrome_focus_key(
        &mut workspace.ws,
        &Key::Named(NamedKey::Tab),
        None,
        ModifiersState::empty()
    ));
    assert!(view.explore.directory_tree.has_focus());
    assert_eq!(
        view.editable_target(),
        koru_workspace_host::routing::EditableTarget::None
    );
    view.explore
        .nav_key(view.explore_area(), &Key::Named(NamedKey::Tab));
    assert!(!view.explore.directory_tree.has_focus());
}

#[test]
fn assistive_local_row_focus_replaces_chrome_and_ai_focus() {
    use crate::mainview::chrome_focus::{ChromeStop, LaneControl};
    use koru_workspace_host::accessibility::{ViewSlot, WindowSlot};
    let (mut view, mut workspace) = crate::mainview::harness::container();
    if !view.sidebar.is_open() {
        view.toggle_sidebar();
    }
    let window = WindowSlot::from_raw(1);
    let slot = ViewSlot::from_raw(1);
    view.seat_accessibility(window);
    let root = state();
    view.explore.directory_tree.enabled = true;
    view.explore.directory_tree.available = true;
    view.explore.directory_tree.set_rows(vec![Row {
        target: target(root.root.id, Path::new("file.txt")),
        name: "file.txt".into(),
        depth: 1,
        kind: DirectoryEntryKind::File,
        expanded: false,
        available: true,
    }]);
    let cx = crate::panes::explore::accessibility::Context {
        window,
        view: slot,
        area: view.explore_area(),
        rail: Rect::new(0., 0., 0., 0.),
        viewport: view.viewport,
        lang: koru_i18n::Lang::En,
    };
    let row = view
        .explore
        .directory_tree
        .semantics(&cx, view.explore.directory_band(cx.area))
        .children[1]
        .occurrence;
    view.chrome_focus = Some(ChromeStop::Lane(LaneControl::Toggle));
    view.ai_focused = true;
    assert!(view.accessibility_action(&mut workspace.ws, row, accesskit::Action::Focus, None));
    assert!(view.chrome_focus.is_none());
    assert!(!view.ai_focused);
    assert_eq!(view.accessibility_focus(slot), Some(row));
}
