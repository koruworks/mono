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
fn root_menu_is_keyboard_accessible_and_emits_only_typed_removal() {
    let (mut view, _) = crate::mainview::harness::container();
    let mut root = state();
    root.root.workspace = store_id(view.current_workspace().unwrap());
    root.status = DirectoryRootStatus::Unavailable;
    let item = target(root.root.id, Path::new(""));
    view.directory_ui.snapshot = Some(DirectoryRootsSnapshot {
        revision: 7,
        roots: vec![root.clone()],
    });
    view.refresh_directory_tree();
    if !view.sidebar.is_open() {
        view.toggle_sidebar();
    }
    assert!(view.explore.reveal_directory(view.explore_area(), &item));
    assert!(view.directory_context_key(&Key::Named(NamedKey::F10), None, koru_keys::SHIFT));
    let chooser = view.directory_ui.chooser.as_ref().unwrap();
    // *Show in Explorer* first, with no line for the path: the path is its
    // tooltip (the user's 2026-12-03 note).
    assert!(matches!(
        chooser.menu.items()[0].selection,
        Selection::Reveal(_)
    ));
    assert!(
        chooser
            .menu
            .items()
            .iter()
            .all(|row| !row.name.contains(std::path::MAIN_SEPARATOR))
    );
    assert!(
        matches!(chooser.menu.items()[2].selection, Selection::Remove(id, 7) if id == root.root.id)
    );
    assert!(view.directory_ui.jobs.is_empty());
    view.directory_modal_key(&Key::Named(NamedKey::ArrowDown));
    view.directory_modal_key(&Key::Named(NamedKey::Enter));
    assert!(
        matches!(view.pane_requests.pop_back(), Some(PaneRequest::RemoveDirectoryRoot { root: id, expected_revision: 7, .. }) if id == root.root.id)
    );
    assert!(!view.directory_modal_open());
}

#[test]
fn create_actions_require_mutation_capability_and_reuse_the_name_prompt() {
    use super::super::directory_mutations::EntryAction;
    let (mut view, _) = crate::mainview::harness::container();
    let mut root = state();
    root.root.workspace = store_id(view.current_workspace().unwrap());
    let item = target(root.root.id, Path::new(""));
    view.directory_ui.snapshot = Some(DirectoryRootsSnapshot {
        revision: 1,
        roots: vec![root],
    });
    view.refresh_directory_tree();
    view.directory_mutations.supported = Some(false);
    view.open_directory_entry_menu(item.clone(), (1., 1.));
    assert!(
        !view
            .directory_ui
            .chooser
            .as_ref()
            .unwrap()
            .menu
            .items()
            .iter()
            .any(|row| matches!(row.selection, Selection::Entry(..)))
    );
    view.cancel_directory_launch();
    view.directory_mutations.supported = Some(true);
    view.open_directory_entry_menu(item.clone(), (1., 1.));
    let index = view
        .directory_ui
        .chooser
        .as_ref()
        .unwrap()
        .menu
        .items()
        .iter()
        .position(|row| matches!(row.selection, Selection::Entry(_, EntryAction::NewFile)))
        .unwrap();
    view.apply_directory_selection(index);
    assert_eq!(
        view.new_document.as_ref().unwrap().purpose(),
        super::super::new_document::Purpose::DirectoryFile
    );
    view.submit_directory_entry_name("note.txt".into());
    let Some(PaneRequest::MutateDirectoryEntry(request)) = view.pane_requests.pop_back() else {
        panic!("typed create");
    };
    let koru_workspace_host::directory_roots::rename::Mutation::Create(create) = request.mutation
    else {
        panic!("create");
    };
    assert_eq!(create.target.root, item.root);
    assert_eq!(
        create.kind,
        koru_api_client::directory_roots::DirectoryCreateKind::File
    );
    assert_eq!(
        create.target.relative,
        DirectoryPath::from_path(Path::new("note.txt"))
    );
}

#[test]
fn same_named_roots_have_distinct_path_qualified_labels() {
    let (mut view, _) = crate::mainview::harness::container();
    let mut first = state();
    first.root.workspace = store_id(view.current_workspace().unwrap());
    first.root.path = DirectoryPath::from_path(Path::new("first/shared"));
    let mut second = first.clone();
    second.root.id = DirectoryRootId::new();
    second.root.path = DirectoryPath::from_path(Path::new("second/shared"));
    view.directory_ui.snapshot = Some(DirectoryRootsSnapshot {
        revision: 1,
        roots: vec![first, second],
    });
    view.refresh_directory_tree();
    let rows = &view.explore.directory_tree.rows;
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].name, rows[1].name);
    assert!(rows[0].name.contains("first"));
    assert!(rows[1].name.contains("second"));
}

#[test]
fn root_menu_assistive_action_uses_the_same_choice_and_retires_after_selection() {
    use koru_workspace_host::accessibility::{ViewSlot, WindowSlot};
    let (mut view, mut workspace) = crate::mainview::harness::container();
    let mut root = state();
    root.root.workspace = store_id(view.current_workspace().unwrap());
    view.directory_ui.snapshot = Some(DirectoryRootsSnapshot {
        revision: 5,
        roots: vec![root],
    });
    view.refresh_directory_tree();
    if !view.sidebar.is_open() {
        view.toggle_sidebar();
    }
    let window = WindowSlot::from_raw(1);
    let slot = ViewSlot::from_raw(1);
    view.seat_accessibility(window);
    let cx = crate::panes::explore::accessibility::Context {
        window,
        view: slot,
        area: view.explore_area(),
        rail: Rect::new(0., 0., 0., 0.),
        viewport: view.viewport,
        lang: koru_i18n::Lang::En,
    };
    let row = cx.model(
        crate::panes::explore::ExploreView::external_node(&target(
            view.directory_ui.snapshot.as_ref().unwrap().roots[0]
                .root
                .id,
            Path::new(""),
        ))
        .as_uuid(),
        koru_workspace_host::accessibility::ControlPart::ROOT,
    );
    assert!(view.accessibility_action(
        &mut workspace.ws,
        row,
        accesskit::Action::ShowContextMenu,
        None
    ));
    let shell = crate::mainview::accessibility::Shell {
        window,
        view: slot,
        viewport: view.viewport,
        lang: koru_i18n::Lang::En,
    };
    let action = view.directory_modal_semantics(&shell).unwrap().children[2].occurrence;
    assert!(view.accessibility_action(&mut workspace.ws, action, accesskit::Action::Click, None));
    assert!(!view.directory_modal_open());
    assert!(!view.accessibility_action(&mut workspace.ws, action, accesskit::Action::Click, None));
    assert!(matches!(
        view.pane_requests.pop_back(),
        Some(PaneRequest::RemoveDirectoryRoot { .. })
    ));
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
        DirectoryEntryKind::Directory,
        None
    ));
    view.search_only = false;
    assert!(!view.open_directory_search_target(
        WorkspaceId::new(),
        item.clone(),
        DirectoryEntryKind::Directory,
        None
    ));
    assert!(view.explore.focused_directory_row().is_none());
    assert!(view.open_directory_search_target(
        workspace,
        item,
        DirectoryEntryKind::Directory,
        None
    ));
    assert!(view.explore.focused_directory_row().is_some());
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

/// **An attached folder's entry is a row of the one tree**: focused by a
/// screen reader like any row, and while the keyboard is on it nothing types
/// into the document behind.
#[test]
fn an_external_entry_is_a_row_of_the_tree_and_takes_no_typing() {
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
    view.explore.set_directory_rows(vec![Row {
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
    let row = cx.model(
        crate::panes::explore::ExploreView::external_node(&target(
            root.root.id,
            Path::new("file.txt"),
        ))
        .as_uuid(),
        koru_workspace_host::accessibility::ControlPart::ROOT,
    );
    assert!(view.accessibility_action(&mut workspace.ws, row, accesskit::Action::Focus, None));
    assert_eq!(view.accessibility_focus(slot), Some(row));
    assert!(view.explore.focused().is_none(), "never a document node");
    assert_eq!(
        view.editable_target(),
        koru_workspace_host::routing::EditableTarget::None
    );
}

/// A path is shown and handed to the file manager without the long-path
/// prefix Windows puts in front of it.
#[test]
fn a_shown_path_has_no_long_path_prefix() {
    assert_eq!(
        shown_path(Path::new(r"\\?\D:\docs\")),
        PathBuf::from(r"D:\docs\")
    );
    assert_eq!(
        shown_path(Path::new(r"\\?\UNC\server\share")),
        PathBuf::from(r"\\server\share")
    );
    assert_eq!(shown_path(Path::new(r"D:\docs")), PathBuf::from(r"D:\docs"));
}
