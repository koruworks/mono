// SPDX-License-Identifier: MPL-2.0

//! **This file touches a disk, on purpose, and only under a folder of its
//! own that is removed afterwards.** Everything else about apps is tested on
//! [`MemoryDisk`]; what is tested here is the one thing that cannot be: that
//! a real disk does what the store was told a disk does. A file is replaced
//! in one step, a file that is there is not written over, and a lock held
//! through one handle is refused through another.

use super::*;

fn recycle(dir: &Path) -> io::Result<()> {
    std::fs::remove_dir_all(dir)
}

#[test]
fn a_real_disk_does_what_the_store_was_told_a_disk_does() {
    let temp = tempfile::tempdir().unwrap();
    let disk = FsDisk::new(recycle);
    let app = temp.path().join("apps").join("me").join("app-1");
    let record = app.join("koru-app.json");

    // Folders are made on the way, and a file that is there stays.
    let script = app.join("versions").join("1").join("frond.js");
    disk.write_new(&script, b"one").unwrap();
    assert_eq!(
        disk.write_new(&script, b"two").unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(disk.read(&script).unwrap(), b"one");

    // Replaced, twice, with nothing left beside it.
    disk.replace(&record, b"first").unwrap();
    disk.replace(&record, b"second").unwrap();
    assert_eq!(disk.read(&record).unwrap(), b"second");
    assert_eq!(
        disk.list(&app).unwrap(),
        [
            ("koru-app.json".to_owned(), false),
            ("versions".to_owned(), true)
        ]
    );
    assert_eq!(
        disk.read(&app.join("nothing")).unwrap_err().kind(),
        io::ErrorKind::NotFound
    );
    assert!(disk.list(&app.join("nothing")).is_err());

    // One holder at a time, and the next one as soon as it is let go.
    let lock = app.join("lock");
    let held = disk.lock(&lock).unwrap().expect("nobody holds it yet");
    assert!(
        disk.lock(&lock).unwrap().is_none(),
        "held through another handle"
    );
    drop(held);
    let again = disk.lock(&lock).unwrap().expect("let go");
    drop(again);

    assert!(disk.canonical(&script).unwrap().ends_with("frond.js"));
    disk.remove_dir(&app.join("versions").join("1")).unwrap();
    assert!(disk.read(&script).is_err());
    disk.recycle(&app).unwrap();
    assert!(disk.list(&app).is_err());
}
