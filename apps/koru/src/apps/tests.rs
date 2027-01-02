// SPDX-License-Identifier: MPL-2.0

//! A kept app as the script engine reads it, on a disk held in memory.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use koru_apps::{Files, MemoryDisk};
use koru_frond_runtime::check::{Status, Tongue, check};
use koru_frond_runtime::mock_host::FrondMockHost;
use koru_frond_runtime::runtime::FrondEngine;
use koru_frond_runtime::tree::Node;
use koru_frond_runtime::{Bundle, Capability, FrondSource};
use koru_i18n::{Key, Lang, t};

use super::home::Press;
use super::starters::{BLANK, STARTERS, Starter};
use super::*;

fn store() -> AppStore {
    AppStore::new(Arc::new(MemoryDisk::new()), "apps/me")
}

fn tongues() -> Vec<Tongue<'static>> {
    Lang::ALL
        .iter()
        .map(|lang| Tongue {
            tag: lang.tag(),
            rtl: lang.is_rtl(),
        })
        .collect()
}

/// What an app is read from, as a tab would open it.
fn opened(store: &AppStore, entry: &Entry) -> Box<dyn FrondSource> {
    (on_shelf(store, entry).source)()
}

/// The app as a tab of a window that shows this store's profile holds it.
fn on_shelf(store: &AppStore, entry: &Entry) -> Frond {
    let shelf = Shelf::default();
    shelf.put(Some(store.clone()));
    frond(&shelf, &entry.id, &entry.record.name)
}

fn every_starter() -> impl Iterator<Item = &'static Starter> {
    STARTERS.iter().chain([&BLANK])
}

/// The ids of the buttons a script draws on a small workspace.
fn buttons(source: &dyn FrondSource) -> Vec<String> {
    let bundle = Arc::new(Bundle::load(source).unwrap());
    let data = Arc::new(FrondMockHost::small().snapshot());
    let mut engine = FrondEngine::start(bundle, data, Arc::default()).unwrap();
    let (tree, _) = engine.render().unwrap();
    tree.nodes()
        .filter_map(|node| match node {
            Node::Button(button) => Some(button.id.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn every_starter_is_an_app_the_engine_runs_in_every_language() {
    let store = store();
    for starter in every_starter() {
        let made = store
            .create(&fresh_id(), starter.draft(Lang::En), 1)
            .unwrap();
        let report = check(&*opened(&store, &made), &tongues());
        assert_eq!(
            report.status,
            Status::Ok,
            "{}: {:?}",
            starter.key,
            report.errors
        );
        assert_eq!(report.warnings, [], "{}", starter.key);
        assert!(
            report.ran.renders > 0 && report.ran.nodes > 0,
            "{}",
            starter.key
        );
        let subject = report.frond.unwrap();
        assert_eq!(subject.id, made.id.as_str());
        assert_eq!(subject.name, t(Lang::En, starter.name));
    }
}

#[test]
fn a_starter_is_named_in_the_language_it_was_made_in() {
    let store = store();
    let made = store
        .create(&fresh_id(), STARTERS[0].draft(Lang::De), 1)
        .unwrap();
    assert_eq!(made.record.name, t(Lang::De, Key::AppsStarterToday));
    assert_ne!(made.record.name, t(Lang::En, Key::AppsStarterToday));
}

#[test]
fn a_starter_says_its_words_in_the_language_koru_is_in() {
    let store = store();
    let planner = STARTERS.iter().find(|s| s.key == "planner").unwrap();
    let made = store
        .create(&fresh_id(), planner.draft(Lang::En), 1)
        .unwrap();
    let bundle = Bundle::load(&*opened(&store, &made)).unwrap();
    for lang in Lang::ALL {
        assert_eq!(
            bundle.word(lang.tag(), "upcoming"),
            Some(t(lang, Key::A11yTaskBucketUpcoming)),
            "{}",
            lang.tag()
        );
    }
}

#[test]
fn what_the_store_grants_is_everything_the_engine_has_and_nothing_else() {
    let written: Vec<&str> = koru_apps::CAPABILITIES.to_vec();
    let known: Vec<&str> = Capability::ALL.iter().map(|c| c.as_str()).collect();
    assert_eq!(written, known);

    let store = store();
    let made = store.create(&fresh_id(), BLANK.draft(Lang::En), 1).unwrap();
    let bundle = Bundle::load(&*opened(&store, &made)).unwrap();
    assert_eq!(bundle.manifest.entry, koru_apps::ENTRY);
    for capability in Capability::ALL {
        assert!(
            bundle.manifest.granted.has(capability),
            "{}",
            capability.as_str()
        );
    }
}

#[test]
fn a_save_is_another_app_to_the_engine_and_a_new_name_is_not() {
    let store = store();
    let made = store.create(&fresh_id(), BLANK.draft(Lang::En), 1).unwrap();
    let source = opened(&store, &made);
    let first = Bundle::digest_of(&*source).unwrap();

    let rename = Change {
        name: Some("Another name".into()),
        ..Change::default()
    };
    store.save(&made.id, 1, rename, 2).unwrap();
    assert_eq!(
        Bundle::digest_of(&*source).unwrap(),
        first,
        "the files did not move, so the tab that shows them does not start again"
    );

    let mut files: Files = store.files(&made.id, 1).unwrap();
    files.insert(
        koru_apps::ENTRY.into(),
        include_str!("starters/today.js").as_bytes().to_vec(),
    );
    let change = Change {
        files: Some(files),
        ..Change::default()
    };
    store.save(&made.id, 2, change, 3).unwrap();
    assert_ne!(Bundle::digest_of(&*source).unwrap(), first);
    let bundle = Bundle::load(&*source).unwrap();
    assert_eq!(bundle.manifest.version, "2");
    assert!(bundle.scripts[koru_apps::ENTRY].contains("Today desk"));
}

#[test]
fn a_deleted_app_is_known_for_deleted_and_known_again_when_it_is_back() {
    let disk = MemoryDisk::new();
    let store = AppStore::new(Arc::new(disk.clone()), "apps/me");
    let made = store.create(&fresh_id(), BLANK.draft(Lang::En), 1).unwrap();
    let frond = on_shelf(&store, &made);
    let source = (frond.source)();
    assert!(Bundle::load(&*source).is_ok());
    assert!(!frond.gone.load(Ordering::Relaxed));

    let kept: Vec<_> = disk
        .paths()
        .into_iter()
        .map(|path| (path.clone(), koru_apps::Disk::read(&disk, &path).unwrap()))
        .collect();
    store.remove(&made.id).unwrap();
    assert!(Bundle::digest_of(&*source).is_err());
    assert!(
        frond.gone.load(Ordering::Relaxed),
        "not an error: it was deleted"
    );

    // Brought back from the Recycle Bin.
    for (path, bytes) in kept {
        disk.put(path, bytes);
    }
    assert!(Bundle::load(&*source).is_ok());
    assert!(!frond.gone.load(Ordering::Relaxed));
}

#[test]
fn an_app_that_cannot_be_read_is_an_error_and_not_a_deleted_app() {
    let disk = MemoryDisk::new();
    let store = AppStore::new(Arc::new(disk.clone()), "apps/me");
    let made = store.create(&fresh_id(), BLANK.draft(Lang::En), 1).unwrap();
    let gone = Arc::new(AtomicBool::new(false));
    let source = source::open(Some(store.clone()), made.id.clone(), gone.clone());
    disk.put(
        store.dir(&made.id).join(koru_apps::RECORD_FILE),
        "{ not json",
    );
    assert!(Bundle::load(&*source).is_err());
    assert!(!gone.load(Ordering::Relaxed));
}

/// A tab put back before the window knows its profile reads nothing, and
/// reads the app once it does. It is never taken for a deleted app.
#[test]
fn an_app_waits_for_the_window_to_learn_whose_apps_it_shows() {
    let store = store();
    let made = store.create(&fresh_id(), BLANK.draft(Lang::En), 1).unwrap();
    let shelf = Shelf::default();
    let frond = frond(&shelf, &made.id, "Blank");
    assert!(Bundle::load(&*(frond.source)()).is_err());
    assert!(!frond.gone.load(Ordering::Relaxed));
    shelf.put(Some(store));
    assert!(Bundle::load(&*(frond.source)()).is_ok());
}

/// Two apps are never one row: the number of an id Koru made is its own
/// digits, and a folder named by hand gets a number that does not move.
#[test]
fn every_app_has_a_number_of_its_own() {
    let (one, two) = (fresh_id(), fresh_id());
    assert_ne!(number(&one), number(&two));
    assert_eq!(number(&AppId::fresh(7)), 7);
    let named = AppId::parse("my.planner").unwrap();
    assert_eq!(number(&named), number(&named));
    assert_ne!(
        number(&named),
        number(&AppId::parse("my.planner2").unwrap())
    );
}

/// Everything asked of the desk is done in the order asked, and every
/// change is followed by the list as it then is.
#[test]
fn the_desk_does_what_it_is_asked_and_says_what_there_is_now() {
    use super::desk::{Desk, Done, Work};
    let shelf = Shelf::default();
    let mut desk = Desk::inline(shelf.clone());
    desk.ask(Work::List);
    assert!(desk.take().is_empty(), "no profile yet: nothing to say");

    shelf.put(Some(store()));
    let id = fresh_id();
    desk.ask(Work::Create {
        id: id.clone(),
        draft: BLANK.draft(Lang::En),
    });
    let done = desk.take();
    let [Done::Listed(listed), Done::Created(Ok(made))] = &done[..] else {
        panic!("{done:?}");
    };
    assert_eq!(listed.len(), 1);
    assert_eq!(made.id, id);

    desk.ask(Work::Rename {
        id: id.clone(),
        base: made.record.revision,
        name: "Mine".into(),
    });
    // The same revision again: somebody else has changed it since.
    desk.ask(Work::Rename {
        id: id.clone(),
        base: made.record.revision,
        name: "Not mine".into(),
    });
    let done = desk.take();
    assert!(matches!(&done[1], Done::Renamed(Ok(entry)) if entry.record.name == "Mine"));
    assert!(matches!(
        &done[3],
        Done::Renamed(Err(StoreError::Stale { .. }))
    ));

    let copy = fresh_id();
    desk.ask(Work::Duplicate {
        from: id.clone(),
        to: copy.clone(),
        name: "Mine copy".into(),
    });
    desk.ask(Work::Delete { id: id.clone() });
    let done = desk.take();
    assert!(matches!(&done[1], Done::Duplicated(Ok(entry)) if entry.id == copy));
    let Done::Listed(left) = &done[2] else {
        panic!("{done:?}");
    };
    assert_eq!(left.iter().map(Listed::id).collect::<Vec<_>>(), [&copy]);
    assert_eq!(done[3], Done::Deleted(id, Ok(())));
}

#[test]
fn the_apps_page_runs_in_every_language_and_has_a_button_for_every_starter() {
    let page = home::frond(Lang::En);
    assert_eq!(page.kind, Kind::Page);
    assert!(
        AppId::parse(&page.id).is_some_and(|id| !id.as_str().starts_with("app-")),
        "an id no app Koru makes can have"
    );
    let source = (page.source)();
    let report = check(&*source, &tongues());
    assert_eq!(report.status, Status::Ok, "{:?}", report.errors);
    assert_eq!(report.warnings, []);

    let mut wanted = vec!["new".to_owned()];
    wanted.extend(
        STARTERS
            .iter()
            .map(|starter| format!("starter:{}", starter.key)),
    );
    assert_eq!(buttons(&*source), wanted);
    for id in &wanted {
        assert!(Press::parse(id).is_some(), "{id}");
    }
    assert!(Press::parse("starter:nothing").is_none());
    assert!(Press::parse("bucket:today").is_none());

    let bundle = Bundle::load(&*source).unwrap();
    for lang in Lang::ALL {
        assert_eq!(
            bundle.word(lang.tag(), "starter.board"),
            Some(t(lang, Key::AppsStarterBoard))
        );
    }
}

#[test]
fn an_apps_mark_and_color_are_read_from_its_record() {
    assert_eq!(glyph("folder"), koru_draw::icons::FOLDER);
    assert_eq!(glyph("no-such-mark"), koru_draw::icons::CUBE);
    for starter in every_starter() {
        assert_ne!(
            glyph(starter.icon),
            koru_draw::icons::CUBE,
            "{}",
            starter.key
        );
        assert!(rgb(starter.color).is_some(), "{}", starter.key);
    }
    assert_eq!(rgb("#2F6FED"), Some((0x2F, 0x6F, 0xED)));
    assert_eq!(rgb("2F6FED"), None);
    assert_eq!(rgb("#2F6F"), None);
    assert_eq!(rgb("#GGGGGG"), None);
    assert_eq!(rgb("#ééé"), None);
}

#[test]
fn the_mark_is_read_on_any_color() {
    assert_eq!(
        on_color(0x2F, 0x6F, 0xED),
        on_color(0, 0, 0),
        "white on a dark color"
    );
    assert_eq!(
        on_color(0xFF, 0xF2, 0x7A),
        on_color(0xFF, 0xFF, 0xFF),
        "dark on a light one"
    );
    assert_ne!(on_color(0, 0, 0), on_color(0xFF, 0xFF, 0xFF));
}
