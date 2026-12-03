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

/// A folder opens and shuts, a file opens, a link only opens outside — and
/// inside a folder that has gone, only a file can still be handed to its app.
#[test]
fn a_press_means_what_the_entry_is() {
    let mut folder = file(0);
    folder.kind = DirectoryEntryKind::Directory;
    assert_eq!(
        action_for(&folder),
        Some(Action::Toggle(folder.target.clone()))
    );
    assert_eq!(action_for(&file(1)), Some(Action::Open(file(1).target)));
    let mut link = file(2);
    link.kind = DirectoryEntryKind::Link;
    assert_eq!(
        action_for(&link),
        Some(Action::OpenInApp(link.target.clone()))
    );
    folder.available = false;
    assert_eq!(action_for(&folder), None);
    let mut gone = file(3);
    gone.available = false;
    assert_eq!(
        action_for(&gone),
        Some(Action::OpenInApp(gone.target.clone()))
    );
}

/// An attached folder always has its menu, even unreachable — that is how it
/// is removed. An entry inside one has a menu only where it may be changed.
#[test]
fn an_attached_folder_always_has_a_menu_and_its_entries_only_when_changeable() {
    let mut root = file(0);
    root.depth = 0;
    root.kind = DirectoryEntryKind::Directory;
    root.available = false;
    assert!(matches!(
        menu_for(&root, false, (1., 2.)),
        Some(Action::RootMenu(found, (1., 2.))) if found == root.target
    ));
    assert_eq!(menu_for(&file(1), false, (0., 0.)), None);
    assert!(menu_for(&file(1), true, (0., 0.)).is_some());
    let mut gone = file(2);
    gone.available = false;
    assert_eq!(menu_for(&gone, true, (0., 0.)), None);
}
