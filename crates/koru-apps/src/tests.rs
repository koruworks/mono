// SPDX-License-Identifier: MPL-2.0

//! The rules of an app's folder, on a disk held in memory.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::*;

const ROOT: &str = "apps/me";

fn store() -> (AppStore, MemoryDisk) {
    let disk = MemoryDisk::new();
    (AppStore::new(Arc::new(disk.clone()), ROOT), disk)
}

fn id(n: u128) -> AppId {
    AppId::fresh(n)
}

fn files(script: &str) -> Files {
    Files::from([
        (ENTRY.to_owned(), script.as_bytes().to_vec()),
        (
            "locales/en.json".to_owned(),
            br#"{"title":"Hello"}"#.to_vec(),
        ),
    ])
}

fn draft(name: &str, script: &str) -> Draft {
    Draft {
        name: name.to_owned(),
        icon: "sun".to_owned(),
        color: "#3366FF".to_owned(),
        files: files(script),
    }
}

fn scripts(script: &str) -> Change {
    Change {
        files: Some(files(script)),
        ..Change::default()
    }
}

fn names(store: &AppStore) -> Vec<String> {
    store
        .list()
        .iter()
        .map(|listed| listed.name().unwrap_or("?").to_owned())
        .collect()
}

fn record_path(n: u128) -> PathBuf {
    Path::new(ROOT).join(id(n).as_str()).join(RECORD_FILE)
}

#[test]
fn an_app_that_is_made_is_listed_and_its_files_come_back() {
    let (store, _) = store();
    let made = store
        .create(&id(1), draft("  Morning  ", "one"), 10)
        .unwrap();
    assert_eq!(
        made.record.name, "Morning",
        "kept without the space around it"
    );
    assert_eq!((made.record.revision, made.record.version), (1, 1));
    assert_eq!((made.record.created_ms, made.record.changed_ms), (10, 10));

    assert_eq!(store.list(), vec![Listed::App(made.clone())]);
    assert_eq!(store.read(&id(1)).unwrap(), made);
    assert_eq!(store.files(&id(1), 1).unwrap(), files("one"));
}

#[test]
fn apps_are_listed_by_name_whatever_their_folders_are_called() {
    let (store, _) = store();
    store.create(&id(1), draft("planner", "a"), 1).unwrap();
    store.create(&id(2), draft("Focus", "b"), 1).unwrap();
    store.create(&id(3), draft("Today desk", "c"), 1).unwrap();
    assert_eq!(names(&store), ["Focus", "planner", "Today desk"]);
}

#[test]
fn the_version_folder_is_a_whole_frond_with_everything_granted() {
    let (store, disk) = store();
    store.create(&id(1), draft("Morning", "one"), 1).unwrap();
    let raw = disk
        .read(&store.version_dir(&id(1), 1).join(MANIFEST_FILE))
        .unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(manifest["manifest_version"], 1);
    assert_eq!(manifest["id"], id(1).as_str());
    assert_eq!(manifest["name"], "Morning");
    assert_eq!(manifest["entry"], ENTRY);
    assert_eq!(manifest["capabilities"], serde_json::json!(CAPABILITIES));
}

#[test]
fn a_save_writes_a_new_folder_and_leaves_the_one_before_as_it_was() {
    let (store, _) = store();
    store.create(&id(1), draft("Morning", "one"), 1).unwrap();
    let saved = store.save(&id(1), 1, scripts("two"), 20).unwrap();
    assert_eq!((saved.record.revision, saved.record.version), (2, 2));
    assert_eq!((saved.record.created_ms, saved.record.changed_ms), (1, 20));
    assert_eq!(store.files(&id(1), 2).unwrap(), files("two"));
    assert_eq!(
        store.files(&id(1), 1).unwrap(),
        files("one"),
        "what Undo goes back to"
    );
}

#[test]
fn a_new_name_is_a_new_revision_over_the_same_files() {
    let (store, _) = store();
    store.create(&id(1), draft("Morning", "one"), 1).unwrap();
    let change = Change {
        name: Some("Evening".to_owned()),
        color: Some("#000000".to_owned()),
        ..Change::default()
    };
    let saved = store.save(&id(1), 1, change, 5).unwrap();
    assert_eq!(saved.record.name, "Evening");
    assert_eq!(saved.record.color, "#000000");
    assert_eq!(saved.record.icon, "sun", "what was not named stays");
    assert_eq!(
        (saved.record.revision, saved.record.version),
        (2, 1),
        "the files did not move, so no window starts the app again"
    );
    assert_eq!(store.versions(&id(1)), [1]);
}

#[test]
fn a_save_that_started_from_an_older_revision_is_refused_and_changes_nothing() {
    let (store, disk) = store();
    store.create(&id(1), draft("Morning", "one"), 1).unwrap();
    // Another window saves first.
    store.save(&id(1), 1, scripts("theirs"), 2).unwrap();
    let before = disk.paths();

    let refused = store.save(&id(1), 1, scripts("mine"), 3);
    assert_eq!(refused, Err(StoreError::Stale { current: 2 }));
    assert_eq!(disk.paths(), before, "not a file more, not a file less");
    assert_eq!(store.files(&id(1), 2).unwrap(), files("theirs"));
}

#[test]
fn a_save_that_stops_at_any_write_leaves_the_version_before_it_whole() {
    // Three files and the record: the save can stop before each of them.
    for stop_at in 0..4 {
        let (store, disk) = store();
        store.create(&id(1), draft("Morning", "one"), 1).unwrap();
        let before = store.read(&id(1)).unwrap();

        disk.fail_after(stop_at);
        let change = Change {
            name: Some("Evening".to_owned()),
            ..scripts("two")
        };
        assert!(
            matches!(store.save(&id(1), 1, change, 2), Err(StoreError::Io(_))),
            "stopping at write {stop_at}"
        );

        assert_eq!(
            store.read(&id(1)).unwrap(),
            before,
            "stopping at write {stop_at}"
        );
        assert_eq!(store.files(&id(1), 1).unwrap(), files("one"));
        // And the next save is not in the way of what the last one left.
        let saved = store.save(&id(1), 1, scripts("three"), 3).unwrap();
        assert_eq!(saved.record.name, "Morning");
        assert_eq!(
            store.files(&id(1), saved.record.version).unwrap(),
            files("three")
        );
    }
}

#[test]
fn a_create_that_stops_half_way_made_nothing_and_can_be_made_again() {
    for stop_at in 0..4 {
        let (store, disk) = store();
        disk.fail_after(stop_at);
        assert!(store.create(&id(1), draft("Morning", "one"), 1).is_err());
        assert_eq!(store.list(), [], "stopping at write {stop_at}");
        assert_eq!(store.read(&id(1)), Err(StoreError::Missing));

        let made = store.create(&id(1), draft("Morning", "one"), 2).unwrap();
        assert_eq!(
            store.files(&id(1), made.record.version).unwrap(),
            files("one")
        );
    }
}

#[test]
fn a_folder_that_cannot_be_read_does_not_hide_the_apps_beside_it() {
    let (store, disk) = store();
    store.create(&id(1), draft("Planner", "a"), 1).unwrap();
    store.create(&id(3), draft("Focus", "b"), 1).unwrap();
    disk.put(record_path(2), "{ not json");
    // A record that is JSON and is not an app's.
    disk.put(record_path(4), r#"{"format":1,"name":"Half"}"#);

    let list = store.list();
    assert_eq!(names(&store), ["Focus", "Planner", "?", "?"]);
    assert_eq!(list[2], Listed::Broken { id: id(2) });
    assert_eq!(list[3], Listed::Broken { id: id(4) });
    assert_eq!(store.read(&id(2)), Err(StoreError::Broken));
    assert_eq!(
        store.save(&id(2), 1, scripts("x"), 2),
        Err(StoreError::Broken)
    );
}

#[test]
fn an_app_from_a_newer_koru_is_listed_and_never_written_to() {
    let (store, disk) = store();
    let newer = r#"{"format":2,"revision":7,"name":"From next year","shape":{"x":1}}"#;
    disk.put(record_path(1), newer);

    assert_eq!(
        store.list(),
        [Listed::Newer {
            id: id(1),
            name: Some("From next year".to_owned())
        }]
    );
    assert_eq!(store.read(&id(1)), Err(StoreError::Newer));
    let rename = Change {
        name: Some("Mine now".to_owned()),
        ..Change::default()
    };
    assert_eq!(store.save(&id(1), 7, rename, 2), Err(StoreError::Newer));
    assert_eq!(
        store.create(&id(1), draft("Over it", "x"), 2),
        Err(StoreError::Exists)
    );
    assert_eq!(disk.read(&record_path(1)).unwrap(), newer.as_bytes());
    assert_eq!(
        disk.paths(),
        [record_path(1)],
        "nothing was written beside it"
    );
}

#[test]
fn what_a_later_build_adds_to_the_record_survives_a_rename_by_this_one() {
    let (store, disk) = store();
    store.create(&id(1), draft("Morning", "one"), 1).unwrap();
    let mut record: serde_json::Value =
        serde_json::from_slice(&disk.read(&record_path(1)).unwrap()).unwrap();
    record["pinned"] = serde_json::json!(true);
    disk.put(record_path(1), serde_json::to_vec(&record).unwrap());

    let rename = Change {
        name: Some("Evening".to_owned()),
        ..Change::default()
    };
    store.save(&id(1), 1, rename, 2).unwrap();
    let after: serde_json::Value =
        serde_json::from_slice(&disk.read(&record_path(1)).unwrap()).unwrap();
    assert_eq!(after["name"], "Evening");
    assert_eq!(after["pinned"], true);
}

#[test]
fn a_folder_that_is_not_an_apps_is_not_listed() {
    let (store, disk) = store();
    store.create(&id(1), draft("Morning", "one"), 1).unwrap();
    // Not the name of an app's folder.
    disk.put(Path::new(ROOT).join("Notes").join(RECORD_FILE), "{}");
    // A file beside the folders.
    disk.put(Path::new(ROOT).join("readme.txt"), "hello");
    // A folder with no record in it.
    disk.put(Path::new(ROOT).join(id(9).as_str()).join("lock"), "");
    assert_eq!(names(&store), ["Morning"]);
}

#[test]
fn no_apps_folder_at_all_is_an_empty_list() {
    let (store, _) = store();
    assert_eq!(store.list(), []);
    assert_eq!(store.read(&id(1)), Err(StoreError::Missing));
    assert_eq!(store.remove(&id(1)), Err(StoreError::Missing));
    assert_eq!(
        store.save(&id(1), 1, scripts("x"), 1),
        Err(StoreError::Missing)
    );
}

#[test]
fn files_an_app_may_not_have_are_refused_before_anything_is_written() {
    let refused = |path: &str| {
        let (store, disk) = store();
        let mut draft = draft("Morning", "one");
        draft.files.insert(path.to_owned(), b"x".to_vec());
        let result = store.create(&id(1), draft, 1);
        assert_eq!(disk.paths(), Vec::<PathBuf>::new(), "{path}");
        result
    };
    for path in [
        "../up.js",
        "a/../../up.js",
        "/root.js",
        "C:/drive.js",
        "back\\slash.js",
        "manifest.json",
        "notes.txt",
        "locales/en.txt",
        "locales/deep/en.json",
        "data/words.json",
        ".hidden.js",
        "space in.js",
        "nul.js",
        "lib/CON.js",
        "a//b.js",
        "trailing./b.js",
        "one/two/three/four/five.js",
    ] {
        assert_eq!(refused(path), Err(StoreError::BadFile(path.to_owned())));
    }
    // One file on Windows, whatever the map thinks.
    assert_eq!(
        refused("Frond.js"),
        Err(StoreError::BadFile("frond.js".to_owned()))
    );

    for path in [
        "lib/rows.js",
        "a/b/c/d.js",
        "locales/pt-BR.json",
        "under_score.js",
    ] {
        assert!(refused_none(path), "{path}");
    }
}

fn refused_none(path: &str) -> bool {
    let (store, _) = store();
    let mut draft = draft("Morning", "one");
    draft.files.insert(path.to_owned(), b"{}".to_vec());
    store.create(&id(1), draft, 1).is_ok()
}

#[test]
fn an_app_without_its_script_or_past_its_size_is_refused() {
    let (store, disk) = store();
    let mut without = draft("Morning", "one");
    without.files.remove(ENTRY);
    assert_eq!(store.create(&id(1), without, 1), Err(StoreError::NoEntry));

    let mut large = draft("Morning", "one");
    large
        .files
        .insert("lib/big.js".to_owned(), vec![b' '; MAX_APP_BYTES]);
    let bytes = large.files.values().map(Vec::len).sum();
    assert_eq!(
        store.create(&id(1), large, 1),
        Err(StoreError::TooLarge { bytes })
    );

    let mut many = draft("Morning", "one");
    for n in 0..MAX_FILES {
        many.files.insert(format!("lib/f{n}.js"), Vec::new());
    }
    assert_eq!(store.create(&id(1), many, 1), Err(StoreError::TooManyFiles));
    assert_eq!(disk.paths(), Vec::<PathBuf>::new());

    // Exactly at the size is an app.
    let mut full = draft("Morning", "");
    let rest = MAX_APP_BYTES - full.files.values().map(Vec::len).sum::<usize>();
    full.files.insert("lib/pad.js".to_owned(), vec![b' '; rest]);
    assert!(store.create(&id(1), full, 1).is_ok());
}

#[test]
fn a_name_icon_or_color_that_is_not_one_is_refused() {
    let (store, _) = store();
    let with = |name: &str, icon: &str, color: &str| Draft {
        name: name.to_owned(),
        icon: icon.to_owned(),
        color: color.to_owned(),
        files: files("one"),
    };
    let long = "x".repeat(MAX_NAME_CHARS + 1);
    for name in ["", "   ", "two\nlines", long.as_str()] {
        assert_eq!(
            store.create(&id(1), with(name, "sun", "#000000"), 1),
            Err(StoreError::BadName)
        );
    }
    for icon in ["", "Sun", "../sun", "a b"] {
        assert_eq!(
            store.create(&id(1), with("Morning", icon, "#000000"), 1),
            Err(StoreError::BadIcon)
        );
    }
    for color in ["", "red", "#12345", "#1234567", "#GGGGGG", "123456#"] {
        assert_eq!(
            store.create(&id(1), with("Morning", "sun", color), 1),
            Err(StoreError::BadColor)
        );
    }
    // Eighty characters are counted as a person counts them.
    let eighty = "é".repeat(MAX_NAME_CHARS);
    assert!(
        store
            .create(&id(1), with(&eighty, "sun", "#abcDEF"), 1)
            .is_ok()
    );
}

#[test]
fn the_version_in_use_and_the_twenty_before_it_are_kept() {
    let (store, _) = store();
    store.create(&id(1), draft("Morning", "v1"), 1).unwrap();
    for revision in 1..=29 {
        store
            .save(&id(1), revision, scripts(&format!("v{}", revision + 1)), 1)
            .unwrap();
    }
    let kept = store.versions(&id(1));
    assert_eq!(kept.len(), KEPT_VERSIONS + 1);
    assert_eq!((kept[0], kept[KEPT_VERSIONS]), (10, 30));
    assert_eq!(store.read(&id(1)).unwrap().record.version, 30);
    assert_eq!(store.files(&id(1), 10).unwrap(), files("v10"));
    assert_eq!(store.files(&id(1), 9), Err(StoreError::Missing));
}

#[test]
fn going_back_is_a_save_of_older_files_as_a_newer_version() {
    let (store, _) = store();
    store.create(&id(1), draft("Morning", "one"), 1).unwrap();
    store.save(&id(1), 1, scripts("two"), 2).unwrap();
    let older = store.files(&id(1), 1).unwrap();
    let change = Change {
        files: Some(older),
        ..Change::default()
    };
    let back = store.save(&id(1), 2, change, 3).unwrap();
    assert_eq!((back.record.revision, back.record.version), (3, 3));
    assert_eq!(store.files(&id(1), 3).unwrap(), files("one"));
    assert_eq!(
        store.files(&id(1), 2).unwrap(),
        files("two"),
        "and forward again is there"
    );
}

#[test]
fn a_copy_is_an_app_of_its_own() {
    let (store, _) = store();
    store.create(&id(1), draft("Morning", "one"), 1).unwrap();
    store.save(&id(1), 1, scripts("two"), 2).unwrap();

    let copy = store.duplicate(&id(1), &id(2), "Morning copy", 9).unwrap();
    assert_eq!(copy.record.name, "Morning copy");
    assert_eq!(
        (copy.record.icon.as_str(), copy.record.color.as_str()),
        ("sun", "#3366FF")
    );
    assert_eq!(
        (copy.record.revision, copy.record.version),
        (1, 1),
        "its own history"
    );
    assert_eq!(copy.record.created_ms, 9);
    assert_eq!(
        store.files(&id(2), 1).unwrap(),
        files("two"),
        "the files in use, not the first"
    );

    store.save(&id(2), 1, scripts("three"), 10).unwrap();
    assert_eq!(store.files(&id(1), 2).unwrap(), files("two"));
    assert_eq!(names(&store), ["Morning", "Morning copy"]);
    assert_eq!(
        store.duplicate(&id(1), &id(2), "Again", 11),
        Err(StoreError::Exists)
    );
}

#[test]
fn a_deleted_app_goes_to_the_recycle_bin_whole() {
    let (store, disk) = store();
    store.create(&id(1), draft("Morning", "one"), 1).unwrap();
    store.create(&id(2), draft("Planner", "two"), 1).unwrap();

    store.remove(&id(1)).unwrap();
    assert_eq!(disk.recycled(), [store.dir(&id(1))]);
    assert_eq!(names(&store), ["Planner"]);
    assert_eq!(store.read(&id(1)), Err(StoreError::Missing));
    assert!(
        disk.paths()
            .iter()
            .all(|path| !path.starts_with(store.dir(&id(1)))),
        "nothing of it is left behind"
    );
    assert_eq!(store.remove(&id(1)), Err(StoreError::Missing));
}

#[test]
fn an_app_this_build_cannot_read_can_still_be_deleted() {
    let (store, disk) = store();
    disk.put(record_path(1), "{ not json");
    disk.put(record_path(2), r#"{"format":9}"#);
    store.remove(&id(1)).unwrap();
    store.remove(&id(2)).unwrap();
    assert_eq!(store.list(), []);
    assert_eq!(disk.recycled().len(), 2);
}

#[test]
fn while_one_window_is_saving_another_waits_and_then_says_so() {
    let (store, disk) = store();
    store.create(&id(1), draft("Morning", "one"), 1).unwrap();
    let held = disk.lock(&store.dir(&id(1)).join("lock")).unwrap().unwrap();

    assert_eq!(
        store.save(&id(1), 1, scripts("two"), 2),
        Err(StoreError::Busy)
    );
    assert_eq!(store.remove(&id(1)), Err(StoreError::Busy));
    assert_eq!(disk.recycled(), Vec::<PathBuf>::new());
    assert_eq!(
        store.read(&id(1)).unwrap().record.revision,
        1,
        "reading never waits"
    );

    drop(held);
    assert!(store.save(&id(1), 1, scripts("two"), 2).is_ok());
}

#[test]
fn two_windows_saving_at_once_do_not_both_win() {
    let (store, _) = store();
    store.create(&id(1), draft("Morning", "one"), 1).unwrap();
    let results: Vec<_> = std::thread::scope(|scope| {
        let saves: Vec<_> = (0..8)
            .map(|n| {
                let store = store.clone();
                scope.spawn(move || store.save(&id(1), 1, scripts(&format!("window {n}")), 2))
            })
            .collect();
        saves.into_iter().map(|save| save.join().unwrap()).collect()
    });
    let won: Vec<_> = results.iter().filter(|result| result.is_ok()).collect();
    assert_eq!(won.len(), 1, "{results:?}");
    assert!(
        results
            .iter()
            .filter(|result| result.is_err())
            .all(|result| *result == Err(StoreError::Stale { current: 2 })),
        "{results:?}"
    );
    assert_eq!(store.read(&id(1)).unwrap().record.revision, 2);
}

#[test]
fn only_what_could_be_a_manifests_id_is_an_apps_id() {
    assert_eq!(id(0x2a).as_str(), "app-0000000000000000000000000000002a");
    assert_eq!(AppId::parse(id(7).as_str()), Some(id(7)));
    for good in ["ab", "today-desk", "koru.morning.desk", "a1"] {
        assert!(AppId::parse(good).is_some(), "{good}");
    }
    let long = "a".repeat(65);
    for bad in [
        "",
        "a",
        "A1",
        "1a",
        "-a",
        "a b",
        "a/b",
        "a\\b",
        "..",
        "é1",
        long.as_str(),
    ] {
        assert!(AppId::parse(bad).is_none(), "{bad}");
    }
}

// ------------------------------------------------- a window of the app's own

const WORKSPACE: &str = "0b5c1d7e-2a64-4c0f-9d3b-6f1e8a7c5d42";

#[test]
fn the_workspace_a_pin_opens_is_the_one_last_kept() {
    let (store, disk) = store();
    store.create(&id(1), draft("Morning", "one"), 1).unwrap();
    assert_eq!(store.last_workspace(&id(1)), None);

    store.set_last_workspace(&id(1), WORKSPACE).unwrap();
    assert_eq!(store.last_workspace(&id(1)).as_deref(), Some(WORKSPACE));
    assert!(disk.has(&store.dir(&id(1)).join(LAST_WORKSPACE)));

    let other = "11111111-2222-4333-8444-555555555555";
    store.set_last_workspace(&id(1), other).unwrap();
    assert_eq!(store.last_workspace(&id(1)).as_deref(), Some(other));
    // Not a save: the app is as it was, and so is what is listed.
    assert_eq!(store.read(&id(1)).unwrap().record.revision, 1);
    assert_eq!(names(&store), ["Morning"]);
}

#[test]
fn what_is_not_an_id_is_never_kept_or_read_as_a_workspace() {
    let (store, disk) = store();
    store.create(&id(1), draft("Morning", "one"), 1).unwrap();
    for bad in ["", "\" --root C:\\", "a b", "../x", &"a".repeat(65)] {
        assert!(store.set_last_workspace(&id(1), bad).is_err(), "{bad:?}");
    }
    assert_eq!(store.last_workspace(&id(1)), None);
    // Written by hand, or by something that is not Koru.
    disk.put(
        store.dir(&id(1)).join(LAST_WORKSPACE),
        "x\" --frond C:\\elsewhere",
    );
    assert_eq!(store.last_workspace(&id(1)), None);
    disk.put(
        store.dir(&id(1)).join(LAST_WORKSPACE),
        format!("{WORKSPACE}\r\n"),
    );
    assert_eq!(store.last_workspace(&id(1)).as_deref(), Some(WORKSPACE));
}

#[test]
fn a_deleted_app_is_not_made_again_by_its_open_window() {
    let (store, disk) = store();
    store.create(&id(1), draft("Morning", "one"), 1).unwrap();
    store.remove(&id(1)).unwrap();

    assert_eq!(
        store.set_last_workspace(&id(1), WORKSPACE),
        Err(StoreError::Missing)
    );
    assert_eq!(
        store.put_icon(&id(1), "0a1b2c3d", b"ico"),
        Err(StoreError::Missing)
    );
    assert!(
        disk.paths()
            .iter()
            .all(|path| !path.starts_with(store.dir(&id(1)))),
        "nothing was written where the app was"
    );
}

#[test]
fn a_picture_is_written_once_and_another_look_is_another_file() {
    let (store, disk) = store();
    store.create(&id(1), draft("Morning", "one"), 1).unwrap();
    assert!(!store.has_icon(&id(1), "0a1b2c3d"));

    let first = store.put_icon(&id(1), "0a1b2c3d", b"first").unwrap();
    assert_eq!(first, store.dir(&id(1)).join("icon-0a1b2c3d.ico"));
    assert!(store.has_icon(&id(1), "0a1b2c3d"));
    // A pin names this file, so it is never written over.
    assert_eq!(
        store.put_icon(&id(1), "0a1b2c3d", b"again"),
        Ok(first.clone())
    );
    assert_eq!(disk.read(&first).unwrap(), b"first");

    let second = store.put_icon(&id(1), "ffee0011", b"second").unwrap();
    assert_ne!(first, second);
    assert!(disk.has(&first), "the earlier picture is still there");

    for bad in ["", "../x", "zz", &"a".repeat(33)] {
        assert_eq!(store.icon_path(&id(1), bad), None, "{bad:?}");
    }
    // Beside the record and no part of a version: a save leaves it alone.
    store.save(&id(1), 1, scripts("two"), 2).unwrap();
    assert!(disk.has(&first) && disk.has(&second));
    assert_eq!(names(&store), ["Morning"]);
}
