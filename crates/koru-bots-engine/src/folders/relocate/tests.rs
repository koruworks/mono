// SPDX-License-Identifier: MPL-2.0

use super::*;

fn tree(root: &Path) {
    fs::create_dir_all(root.join("site/assets")).unwrap();
    fs::write(root.join("site/index.html"), "<h1>Guia</h1>").unwrap();
    fs::write(root.join("site/assets/app.js"), "go()").unwrap();
    fs::write(root.join("notes.md"), "# Notes").unwrap();
}

/// **Every entry moves, nothing is left behind**, folders and files alike.
#[test]
fn every_entry_moves_into_the_new_folder() {
    let (old, new) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    tree(old.path());
    assert!(clashes(old.path(), new.path()).unwrap().is_empty());
    let moved = move_all(old.path(), new.path()).unwrap();
    assert_eq!(moved.len(), 2);
    assert_eq!(
        fs::read_to_string(new.path().join("site/assets/app.js")).unwrap(),
        "go()"
    );
    assert_eq!(
        fs::read_to_string(new.path().join("notes.md")).unwrap(),
        "# Notes"
    );
    assert!(
        remove_if_empty(old.path()).unwrap(),
        "the old folder is empty"
    );
}

/// **A name the new folder already has is a clash**, named; nothing in the
/// new folder is ever overwritten, even when asked to move regardless.
#[test]
fn a_clash_is_named_and_never_overwritten() {
    let (old, new) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    tree(old.path());
    fs::write(new.path().join("notes.md"), "mine").unwrap();
    assert_eq!(
        clashes(old.path(), new.path()).unwrap(),
        vec!["notes.md".to_owned()]
    );
    assert!(move_all(old.path(), new.path()).is_err());
    assert_eq!(
        fs::read_to_string(new.path().join("notes.md")).unwrap(),
        "mine"
    );
    // All or nothing: what had moved before the clash went back.
    assert!(old.path().join("site/index.html").exists());
    assert!(!new.path().join("site").exists());
}

/// **A move can be undone**: the names it moved go back.
#[test]
fn a_move_goes_back() {
    let (old, new) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    tree(old.path());
    let moved = move_all(old.path(), new.path()).unwrap();
    move_back(&moved, old.path(), new.path()).unwrap();
    assert!(old.path().join("site/assets/app.js").exists());
    assert!(fs::read_dir(new.path()).unwrap().next().is_none());
}

/// An occupied folder is never removed.
#[test]
fn an_occupied_folder_stays() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("keep.txt"), "x").unwrap();
    assert!(!remove_if_empty(dir.path()).unwrap());
    assert!(dir.path().join("keep.txt").exists());
}

/// The copy path, used across drives: a whole tree arrives.
#[test]
fn a_tree_is_copied_whole() {
    let (old, new) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    tree(old.path());
    copy_tree(&old.path().join("site"), &new.path().join("site")).unwrap();
    remove_tree(&old.path().join("site")).unwrap();
    assert_eq!(
        fs::read_to_string(new.path().join("site/index.html")).unwrap(),
        "<h1>Guia</h1>"
    );
    assert!(!old.path().join("site").exists());
}

/// **A folder moved entry by entry** (2026-12-01) arrives whole, and a move
/// back goes over the empty folder such a move may leave.
#[test]
fn a_busy_folder_moves_entry_by_entry_and_back() {
    let (old, new) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    tree(old.path());
    move_contents(&old.path().join("site"), &new.path().join("site")).unwrap();
    assert_eq!(
        fs::read_to_string(new.path().join("site/assets/app.js")).unwrap(),
        "go()"
    );
    // As a holder of the old folder would leave it: empty, still there.
    fs::create_dir(old.path().join("site")).unwrap();
    move_back(&[OsString::from("site")], old.path(), new.path()).unwrap();
    assert_eq!(
        fs::read_to_string(old.path().join("site/index.html")).unwrap(),
        "<h1>Guia</h1>"
    );
}

/// **A file a program holds is named, and nothing moves** (2026-12-01:
/// *Access is denied*): the move says what is in use.
#[cfg(windows)]
#[test]
fn a_file_held_open_is_named_and_nothing_moves() {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    let (old, new) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    tree(old.path());
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ)
        .open(old.path().join("site/index.html"))
        .unwrap();
    let refused = move_all(old.path(), new.path()).unwrap_err();
    assert!(refused.in_use(), "{refused}");
    assert_eq!(refused.entry, OsString::from("site"));
    drop(held);
    assert!(old.path().join("site/index.html").exists());
    assert!(old.path().join("notes.md").exists());
    assert!(
        fs::read_dir(new.path()).unwrap().next().is_none(),
        "nothing moved"
    );
}
