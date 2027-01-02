// SPDX-License-Identifier: MPL-2.0

//! What starts an app's own window and what the taskbar is told, as words;
//! and what the window keeps, on a disk held in memory.

use std::path::Path;
use std::sync::Arc;

use koru_apps::{AppStore, MemoryDisk};
use koru_core::profile::WorkspaceEntry;
use koru_i18n::Lang;

use super::*;
use crate::apps::starters::BLANK;

fn launch() -> Launch {
    Launch {
        app: AppId::fresh(7),
        profile: ProfileId::new(),
        workspace: Some(WorkspaceId::new()),
        root: None,
    }
}

#[test]
fn the_line_that_starts_it_names_the_app_the_profile_and_the_workspace() {
    let mut launch = launch();
    assert_eq!(
        launch.args(),
        [
            "--app".to_owned(),
            launch.app.to_string(),
            "--store-profile".to_owned(),
            launch.profile.to_storage(),
            "--workspace".to_owned(),
            launch.workspace.unwrap().to_storage(),
        ]
    );
    // The root travels, or the new process looks in the default store.
    launch.root = Some("D:/Koru data/root".into());
    let args = launch.args();
    assert_eq!(args[args.len() - 2..], ["--root", "D:/Koru data/root"]);
    // What the command line reads back is what was meant.
    let line: Vec<String> = ["koru".to_owned()].into_iter().chain(args).collect();
    assert_eq!(
        koru_workspace_host::cli::parse(line.iter().map(std::ffi::OsString::from)),
        Ok(koru_workspace_host::cli::Command::App(
            launch.app.to_string()
        ))
    );
    assert_eq!(
        koru_workspace_host::cli::workspace_from(line.clone()),
        launch.workspace
    );
}

#[test]
fn the_pin_runs_the_same_program_for_the_app_and_names_no_workspace() {
    let mut launch = launch();
    let exe = Path::new(r"C:\Program Files\Koru\koru.exe");
    let plain = launch.pin_command(exe);
    assert_eq!(
        plain,
        format!(
            r#""C:\Program Files\Koru\koru.exe" --app {} --store-profile {}"#,
            launch.app,
            launch.profile.to_storage()
        )
    );
    assert!(!plain.contains("--workspace"), "the folder remembers which");
    // A root with a space, and one that ends in the character that would
    // take the closing quote with it.
    launch.root = Some(r"D:\Test data\".into());
    assert_eq!(
        launch.pin_command(exe),
        format!(r#"{plain} --root "D:\Test data\\""#)
    );
}

#[test]
fn one_app_is_one_button_whatever_the_workspace() {
    let first = launch();
    let second = Launch {
        workspace: Some(WorkspaceId::new()),
        ..first.clone()
    };
    let identity = first.identity("nightly", None);
    assert_eq!(identity, second.identity("nightly", None));
    assert!(
        identity.len() <= 128 && !identity.contains(' '),
        "{identity}"
    );
    // Another app, profile, root, branch or channel is another button.
    let others = [
        Launch {
            app: AppId::fresh(8),
            ..first.clone()
        }
        .identity("nightly", None),
        Launch {
            profile: ProfileId::new(),
            ..first.clone()
        }
        .identity("nightly", None),
        Launch {
            root: Some("D:/other".into()),
            ..first.clone()
        }
        .identity("nightly", None),
        first.identity("nightly", Some("describe-koru")),
        first.identity("stable", None),
    ];
    for other in &others {
        assert_ne!(*other, identity);
    }
}

#[test]
fn one_window_is_one_app_and_one_workspace() {
    let launch = launch();
    let (here, there) = (launch.workspace.unwrap(), WorkspaceId::new());
    assert_eq!(launch.claim(here), launch.claim(here));
    assert_ne!(launch.claim(here), launch.claim(there));
    let other = Launch {
        app: AppId::fresh(8),
        ..launch.clone()
    };
    assert_ne!(launch.claim(here), other.claim(here));
}

#[test]
fn another_icon_or_color_is_another_picture_file() {
    let look_of = look("sun", "#3366FF");
    assert_eq!(look_of, look("sun", "#3366ff"), "a color is one color");
    assert_ne!(look_of, look("moon", "#3366FF"));
    assert_ne!(look_of, look("sun", "#3366FE"));
    assert_ne!(look("ab", "c"), look("a", "bc"));
    // A name the store takes for a picture.
    let store = AppStore::new(Arc::new(MemoryDisk::new()), "apps/me");
    assert!(store.icon_path(&AppId::fresh(1), &look_of).is_some());
}

#[test]
fn the_picture_file_holds_every_size_the_taskbar_asks_for() {
    let master =
        image::RgbaImage::from_pixel(MASTER, MASTER, image::Rgba([0x33, 0x66, 0xFF, 0xFF]));
    let file = ico(&master).unwrap();
    let word = |at: usize| u16::from_le_bytes([file[at], file[at + 1]]);
    let long = |at: usize| u32::from_le_bytes([file[at], file[at + 1], file[at + 2], file[at + 3]]);
    assert_eq!((word(0), word(2), word(4) as usize), (0, 1, SIZES.len()));
    let mut end = 6 + 16 * SIZES.len();
    for (index, side) in SIZES.into_iter().enumerate() {
        let entry = 6 + 16 * index;
        // 0 stands for 256.
        assert_eq!(u32::from(file[entry]), side % 256);
        assert_eq!(word(entry + 6), 32, "bits a pixel");
        let (bytes, at) = (long(entry + 8) as usize, long(entry + 12) as usize);
        assert_eq!(at, end, "one picture after another");
        let png = image::load_from_memory(&file[at..at + bytes]).unwrap();
        assert_eq!((png.width(), png.height()), (side, side));
        end = at + bytes;
    }
    assert_eq!(end, file.len());
}

#[test]
fn the_window_is_called_the_app_and_its_workspace() {
    assert_eq!(
        title("Morning desk", Some("Personal")),
        "Morning desk — Personal"
    );
    assert_eq!(title("Morning desk", None), "Morning desk");
}

// ------------------------------------------------------ what the window keeps

struct Kept {
    frame: AppFrame,
    store: AppStore,
    id: AppId,
    engine: TextEngine,
}

fn workspace(name: &str) -> WorkspaceEntry {
    WorkspaceEntry::new(WorkspaceId::new(), name, 0)
}

/// An app kept on a disk in memory, and its own window started for `wanted`.
fn kept(wanted: Option<WorkspaceId>) -> Kept {
    let store = AppStore::new(Arc::new(MemoryDisk::new()), "apps/me");
    let id = AppId::fresh(1);
    let entry = store.create(&id, BLANK.draft(Lang::En), 1).unwrap();
    let shelf = Shelf::default();
    shelf.put(Some(store.clone()));
    let launch = Launch {
        app: id.clone(),
        profile: ProfileId::new(),
        workspace: wanted,
        root: None,
    };
    Kept {
        frame: AppFrame::inline(launch, shelf, Some(&entry)),
        store,
        id,
        engine: TextEngine::new(),
    }
}

#[test]
fn the_workspace_it_was_started_for_is_shown_and_kept_for_the_pin() {
    let here = workspace("Personal");
    let mut kept = kept(Some(here.id));
    assert_eq!(
        kept.frame.fixed(Some(here.id), std::slice::from_ref(&here)),
        Some(here.id)
    );
    assert!(!kept.frame.missing());
    assert_eq!(kept.frame.workspace_name(), Some("Personal"));
    assert_eq!(
        kept.store.last_workspace(&kept.id),
        Some(here.id.to_storage())
    );
}

#[test]
fn a_workspace_that_is_gone_is_never_stood_in_for_by_another() {
    let (gone, other) = (WorkspaceId::new(), workspace("Acme"));
    let mut kept = kept(Some(gone));
    // Koru opened another in its place. The app is not shown it.
    assert_eq!(
        kept.frame
            .fixed(Some(other.id), std::slice::from_ref(&other)),
        None
    );
    assert!(kept.frame.missing());
    assert_eq!(kept.frame.workspace_name(), None, "not the other's name");
    assert_eq!(kept.frame.opened(), Some(other.id), "where Open Koru goes");
    assert_eq!(
        kept.store.last_workspace(&kept.id),
        None,
        "the pin is not moved to a workspace nobody chose"
    );
}

#[test]
fn a_pin_with_nothing_kept_takes_the_workspace_koru_opens_and_keeps_it() {
    let here = workspace("Personal");
    let mut kept = kept(None);
    assert_eq!(
        kept.frame.fixed(Some(here.id), std::slice::from_ref(&here)),
        Some(here.id)
    );
    assert!(!kept.frame.missing());
    assert_eq!(
        kept.store.last_workspace(&kept.id),
        Some(here.id.to_storage())
    );
}

#[test]
fn the_window_hears_a_new_name_and_mark_and_that_the_app_was_deleted() {
    let mut kept = kept(None);
    kept.frame.refresh();
    let news = kept.frame.poll("New app", &mut kept.engine);
    assert!(matches!(news.as_slice(), [News::Is(entry)] if entry.id == kept.id));
    assert!(
        kept.frame.poll("New app", &mut kept.engine).is_empty(),
        "once"
    );

    let before = kept.frame.mark();
    let change = koru_apps::Change {
        name: Some("Morning desk".to_owned()),
        icon: Some("star".to_owned()),
        color: Some("#CC5500".to_owned()),
        ..Default::default()
    };
    kept.store.save(&kept.id, 1, change, 2).unwrap();
    kept.frame.refresh();
    let news = kept.frame.poll("New app", &mut kept.engine);
    assert!(matches!(news.as_slice(), [News::Is(entry)] if entry.record.name == "Morning desk"));
    assert_ne!(kept.frame.mark(), before);
    assert_eq!(kept.frame.mark().1, Some((0xCC, 0x55, 0x00)));

    kept.store.remove(&kept.id).unwrap();
    kept.frame.refresh();
    assert_eq!(
        kept.frame.poll("Morning desk", &mut kept.engine),
        [News::Gone]
    );
}
