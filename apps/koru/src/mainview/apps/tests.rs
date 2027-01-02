// SPDX-License-Identifier: MPL-2.0

//! The person's own apps, driven through Koru's window.
//!
//! The store is tested in `koru-apps`, the sidebar's list beside itself
//! (`app_list`), and the pane beside `frond_view`. These are about what the
//! window does between them: an app made is an app listed and opened, a name
//! changed reaches the tab over it, a deleted app's tab says so, and the
//! tabs come back the next time Koru starts.
//!
//! **Nothing here touches disk.** Every profile's apps are on a disk held in
//! memory, and the work a window gives a thread of its own is done where the
//! test stands.

use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use accesskit::Action;
use koru_apps::{Change, MemoryDisk};
use koru_core::{ProfileId, WorkspaceId};
use koru_draw::geometry::Rect;
use koru_frond_runtime::MemoryFrondSource;
use koru_i18n::{Key, Lang, t};
use koru_workspace::Workspace;
use koru_workspace_host::accessibility::{Scope, SemanticNode, ViewSlot};
use koru_workspace_host::{Settings, TabRef, View};
use winit::keyboard::NamedKey;

use super::UNNAMED;
use crate::apps::starters::{BLANK, STARTERS, Starter};
use crate::apps::{AppId, AppStore, Listed};
use crate::frond_view::{Frond, FrondPane, Kind};
use crate::mainview::context_menu::AppVerb;
use crate::mainview::harness::*;
use crate::mainview::{MainView, MenuAction, TabView};
use crate::panes::Outcome;
use crate::panes::explore::NavigatorMode;
use crate::panes::explore::app_list::RowState;

const VIEW: ViewSlot = ViewSlot::from_raw(1);

/// The apps of `profile` on a disk held in memory: what a window opens in a
/// test, and what the test reads to see what the window did.
pub(in crate::mainview) fn store(disk: &MemoryDisk, profile: ProfileId) -> AppStore {
    AppStore::new(
        Arc::new(disk.clone()),
        format!("apps/{}", profile.as_uuid().hyphenated()),
    )
}

fn lang() -> Lang {
    crate::format::lang()
}

fn flatten(node: &SemanticNode, out: &mut Vec<SemanticNode>) {
    out.push(node.clone());
    for child in &node.children {
        flatten(child, out);
    }
}

fn starter(key: &str) -> &'static Starter {
    STARTERS.iter().find(|starter| starter.key == key).unwrap()
}

/// Koru's window over a workspace, the apps of its profile, and somebody to
/// be woken when an app has drawn.
struct Rig {
    v: MainView,
    w: Workspace,
    disk: MemoryDisk,
    profile: ProfileId,
    workspace: WorkspaceId,
    woken: Receiver<()>,
}

impl Rig {
    fn new() -> Self {
        Self::on(MemoryDisk::new())
    }

    /// A window over what `disk` already holds.
    fn on(disk: MemoryDisk) -> Self {
        let (mut v, w) = container();
        let (wake, woken) = channel();
        let wake = Mutex::new(wake);
        v.app_wake = Arc::new(move || {
            let _ = wake.lock().unwrap().send(());
        });
        let (_, profile, _, workspace) = v.pane_context.clone().expect("a profile");
        v.set_apps_disk_for_test(disk.clone());
        let mut rig = Self {
            v,
            w,
            disk,
            profile,
            workspace: workspace.expect("a workspace"),
            woken,
        };
        rig.pass();
        rig
    }

    fn pass(&mut self) {
        self.v.maintain(&mut self.w.ws, Instant::now());
    }

    /// Two passes: what was asked is done in the first, and the window
    /// takes what came of it in the second.
    fn settle(&mut self) {
        self.pass();
        self.pass();
    }

    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        loop {
            self.pass();
            if done(self) {
                return;
            }
            self.woken
                .recv_timeout(Duration::from_secs(20))
                .unwrap_or_else(|_| panic!("never happened: {what}"));
        }
    }

    /// What the disk holds for this window's profile.
    fn store(&self) -> AppStore {
        store(&self.disk, self.profile)
    }

    /// Make an app from `starter` the way *New app* does. The app.
    fn make(&mut self, starter: &'static Starter) -> AppId {
        assert!(self.v.new_app(starter));
        self.settle();
        self.front_app().expect("the new app is in front")
    }

    /// The app in the tab in front, if that is one of the person's own.
    fn front_app(&self) -> Option<AppId> {
        match &self.v.tabs().active_tab().view {
            TabView::App(pane) => match pane.kind() {
                Kind::Saved(id) => Some(id.clone()),
                _ => None,
            },
            _ => None,
        }
    }

    fn front_pane(&self) -> &FrondPane {
        match &self.v.tabs().active_tab().view {
            TabView::App(pane) => pane,
            _ => panic!("no app in front"),
        }
    }

    fn front_label(&self) -> String {
        self.v.tabs().active_tab().label.clone()
    }

    /// How many tabs are over apps and pages of Koru's written as apps.
    fn app_tabs(&self) -> usize {
        self.v
            .tabs()
            .iter()
            .filter(|tab| matches!(tab.view, TabView::App(_)))
            .count()
    }

    /// What the sidebar lists, by what each row says.
    fn listed(&self) -> Vec<String> {
        self.v
            .explore
            .apps()
            .rows()
            .iter()
            .map(|row| row.label(lang()))
            .collect()
    }

    /// What the window last told the person about their apps, if the
    /// notice it shows is one of those.
    fn notice(&self) -> Option<&str> {
        let said = self.v.toast.as_ref().map(|(toast, _)| toast.message())?;
        [
            Key::AppsChangedElsewhere,
            Key::AppsCouldNotSave,
            Key::AppsCouldNotDelete,
            Key::AppsCouldNotOpenWindow,
        ]
        .iter()
        .any(|key| t(lang(), *key) == said)
        .then_some(said)
    }

    /// Whether the app in front says `words` to a screen reader.
    fn says(&self, words: &str) -> bool {
        self.said().iter().any(|node| {
            node.label
                .as_deref()
                .is_some_and(|label| label.contains(words))
        })
    }

    /// Everything the app in front gives a screen reader.
    fn said(&self) -> Vec<SemanticNode> {
        let mut out = Vec::new();
        for node in View::semantics(self.front_pane(), VIEW, Scope::Whole) {
            flatten(&node, &mut out);
        }
        out
    }

    fn named(&self, label: &str) -> Option<SemanticNode> {
        self.said()
            .into_iter()
            .find(|node| node.label.as_deref() == Some(label))
    }

    /// Press the middle of `r`, which is in the window's own coordinates.
    fn click(&mut self, r: Rect) {
        let (x, y) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
        View::mouse_move(&mut self.v, x, y);
        View::mouse_down(&mut self.v, &mut self.w.ws, x, y, false);
        View::mouse_up(&mut self.v, &mut self.w.ws);
    }

    fn type_and_enter(&mut self, words: &str) {
        assert!(self.v.key(&mut self.w.ws, &ch(words), Some(words), NONE));
        assert!(self.v.key(
            &mut self.w.ws,
            &winit::keyboard::Key::Named(NamedKey::Enter),
            None,
            NONE
        ));
    }

    /// What the window would write down of its tabs.
    fn saved(&self) -> Vec<TabRef> {
        let mut settings = Settings::default();
        self.v.capture_session(&mut settings);
        settings.tabs.into_iter().map(|(tab, _)| tab).collect()
    }

    /// The next start of Koru: a new window given the tabs this one wrote
    /// down, before it is told whose apps it shows.
    fn next_start(self) -> Self {
        let mut settings = Settings::default();
        self.v.capture_session(&mut settings);
        let mut v = MainView::new();
        v.reduced_motion = false;
        v.set_viewport(1200.0, 700.0);
        let (wake, woken) = channel();
        let wake = Mutex::new(wake);
        v.app_wake = Arc::new(move || {
            let _ = wake.lock().unwrap().send(());
        });
        v.set_apps_disk_for_test(self.disk.clone());
        View::restore(&mut v, &self.w, &settings);
        Self {
            v,
            w: self.w,
            disk: self.disk,
            profile: self.profile,
            workspace: self.workspace,
            woken,
        }
    }

    /// The window is told whose apps it shows, as the shell tells it once
    /// the profile is open.
    fn learn_profile(&mut self) {
        View::set_pane_context(
            &mut self.v,
            Vec::new(),
            self.profile,
            Vec::new(),
            Some(self.workspace),
        );
        self.settle();
    }

    fn labels(&self) -> Vec<String> {
        self.v
            .tabs()
            .iter()
            .filter(|tab| matches!(tab.view, TabView::App(_)))
            .map(|tab| tab.label.clone())
            .collect()
    }
}

// ------------------------------------------------------------------ making

#[test]
fn a_new_app_is_kept_listed_and_opened_in_a_tab_of_its_own() {
    let mut rig = Rig::new();
    assert_eq!(rig.listed(), [""; 0]);

    let id = rig.make(starter("today"));

    let name = t(lang(), Key::AppsStarterToday);
    assert_eq!(rig.front_label(), name);
    assert_eq!(rig.listed(), [name]);
    let kept = rig.store().list();
    assert!(matches!(kept.as_slice(), [Listed::App(entry)] if entry.id == id));
}

#[test]
fn the_plus_of_the_apps_heading_makes_an_app_with_nothing_in_it() {
    let mut rig = Rig::new();
    assert!(rig.v.apply(&rig.w.ws, Outcome::NewApp));
    rig.settle();
    assert_eq!(rig.front_label(), t(lang(), BLANK.name));
    assert_eq!(rig.listed().len(), 1);
}

#[test]
fn a_window_that_does_not_know_whose_apps_it_shows_makes_none() {
    let mut v = MainView::new();
    assert!(!v.new_app(&BLANK));
}

#[test]
fn a_starter_pressed_on_the_apps_page_becomes_an_app() {
    let mut rig = Rig::new();
    assert!(rig.v.apply(&rig.w.ws, Outcome::OpenApps));
    assert!(matches!(rig.front_pane().kind(), Kind::Page));
    let planner = t(lang(), Key::AppsStarterPlanner);
    rig.until("the Apps page is drawn", |rig| rig.named(planner).is_some());

    let button = rig.named(planner).unwrap().bounds.expect("a place");
    rig.click(button);
    rig.settle();

    assert_eq!(rig.front_label(), planner, "the new app is in front");
    assert_eq!(rig.listed(), [planner]);
    assert_eq!(rig.app_tabs(), 2, "the page stays open behind it");
}

// ----------------------------------------------------------------- opening

#[test]
fn opening_an_app_that_is_open_brings_its_tab_to_the_front() {
    let mut rig = Rig::new();
    let today = rig.make(starter("today"));
    let board = rig.make(starter("board"));
    assert_eq!(rig.front_app(), Some(board));
    let tabs = rig.v.tabs().len();

    // From the sidebar's list, as a screen reader presses the row.
    let pressed = rig
        .v
        .explore
        .apps_mut()
        .accessibility_action(crate::apps::number(&today), Action::Click);
    assert_eq!(pressed, Some(true));
    rig.pass();

    assert_eq!(rig.front_app(), Some(today));
    assert_eq!(rig.v.tabs().len(), tabs, "no second tab over the same app");
}

#[test]
fn the_apps_view_brings_its_page_unless_an_app_is_in_front() {
    let mut rig = Rig::new();
    assert!(rig.v.apply(&rig.w.ws, Outcome::OpenApps));
    assert!(matches!(rig.front_pane().kind(), Kind::Page));
    assert_eq!(rig.front_label(), t(lang(), Key::AppsTitle));

    // Again: the same tab, not another.
    assert!(rig.v.apply(&rig.w.ws, Outcome::OpenApps));
    assert_eq!(rig.app_tabs(), 1);

    // With an app in front, looking at the list does not take it away.
    let id = rig.make(&BLANK);
    assert!(rig.v.apply(&rig.w.ws, Outcome::OpenApps));
    assert_eq!(rig.front_app(), Some(id));
    assert_eq!(rig.app_tabs(), 2);
}

#[test]
fn the_list_shows_which_app_is_in_front() {
    let mut rig = Rig::new();
    let today = rig.make(starter("today"));
    let board = rig.make(starter("board"));
    rig.pass();
    assert!(
        rig.v.explore.apps_mut().focus_first(),
        "the list takes the keyboard"
    );
    assert_eq!(
        rig.v.explore.apps().focused().map(|row| row.id.clone()),
        Some(board),
        "and starts on the app in front, not the first"
    );
    let _ = today;
}

// ---------------------------------------------------------------- renaming

#[test]
fn a_new_name_reaches_the_list_and_the_tab_and_does_not_start_the_app_again() {
    let mut rig = Rig::new();
    let id = rig.make(starter("today"));
    let before = rig.store().read(&id).unwrap();

    assert!(rig.v.choose_app_action(&id, AppVerb::Rename));
    assert!(rig.v.new_document.is_some(), "the name is asked for");
    // The name it has is there to be changed, not typed again.
    rig.type_and_enter(" at work");
    assert!(rig.v.new_document.is_none());
    rig.settle();

    let name = format!("{} at work", t(lang(), Key::AppsStarterToday));
    assert_eq!(rig.front_label(), name);
    assert_eq!(rig.front_pane().name(), name);
    assert_eq!(rig.listed(), std::slice::from_ref(&name));
    let after = rig.store().read(&id).unwrap();
    assert_eq!(after.record.name, name);
    assert_eq!(
        after.record.version, before.record.version,
        "a name is not a new version of the app"
    );
}

#[test]
fn a_name_given_after_the_app_changed_elsewhere_is_not_kept_and_the_person_is_told() {
    let mut rig = Rig::new();
    let id = rig.make(starter("today"));
    assert!(rig.v.ask_app_name(&id));

    // Another window renames it while the prompt is open here.
    let revision = rig.store().read(&id).unwrap().record.revision;
    let elsewhere = Change {
        name: Some("From the other window".into()),
        ..Change::default()
    };
    rig.store().save(&id, revision, elsewhere, 5).unwrap();

    rig.type_and_enter(" here");
    rig.settle();

    assert_eq!(rig.notice(), Some(t(lang(), Key::AppsChangedElsewhere)));
    assert_eq!(rig.front_label(), "From the other window");
    assert_eq!(rig.listed(), ["From the other window"]);
}

#[test]
fn a_name_left_as_it_was_or_emptied_changes_nothing() {
    let mut rig = Rig::new();
    let id = rig.make(starter("today"));
    let before = rig.store().read(&id).unwrap().record.revision;

    assert!(rig.v.ask_app_name(&id));
    assert!(rig.v.key(
        &mut rig.w.ws,
        &winit::keyboard::Key::Named(NamedKey::Enter),
        None,
        NONE
    ));
    rig.settle();

    assert_eq!(rig.store().read(&id).unwrap().record.revision, before);
    assert_eq!(rig.notice(), None);
}

// ------------------------------------------------------------- duplicating

#[test]
fn a_copy_is_an_app_of_its_own_called_a_copy_and_opened() {
    let mut rig = Rig::new();
    let id = rig.make(starter("focus"));

    assert!(rig.v.choose_app_action(&id, AppVerb::Duplicate));
    rig.settle();

    let name = t(lang(), Key::AppsStarterFocus);
    let copy = koru_i18n::fill(t(lang(), Key::AppsCopyName), &[name]);
    assert_eq!(rig.front_label(), copy);
    assert_ne!(rig.front_app(), Some(id));
    let mut listed = rig.listed();
    listed.sort();
    let mut expected = vec![name.to_owned(), copy];
    expected.sort();
    assert_eq!(listed, expected);
}

// ---------------------------------------------------------------- deleting

#[test]
fn a_deleted_app_goes_to_the_recycle_bin_and_its_tab_stays_and_says_so() {
    let mut rig = Rig::new();
    let id = rig.make(starter("today"));
    let name = rig.front_label();
    let draft = starter("today").draft(lang());

    assert!(rig.v.choose_app_action(&id, AppVerb::Delete));
    rig.settle();

    assert_eq!(rig.disk.recycled(), [rig.store().dir(&id)]);
    assert_eq!(rig.listed(), [""; 0]);
    assert_eq!(rig.front_app(), Some(id.clone()), "the tab is not closed");
    assert_eq!(rig.front_label(), name, "and keeps the name it had");
    assert!(rig.front_pane().is_gone());
    assert!(
        rig.says(t(lang(), Key::AppsDeleted)),
        "the tab says the app was deleted, to a screen reader too"
    );

    // Brought back from the Recycle Bin, and the window looked again (as it
    // does when it comes to the front).
    rig.store().create(&id, draft, 9).unwrap();
    rig.v.refresh_apps();
    rig.settle();

    assert!(!rig.front_pane().is_gone());
    assert!(!rig.says(t(lang(), Key::AppsDeleted)));
    assert_eq!(rig.listed(), [name]);
}

#[test]
fn an_app_that_is_not_listed_is_not_asked_to_be_deleted() {
    let mut rig = Rig::new();
    let stranger = AppId::parse("app-0000000000000000000000000000beef").unwrap();
    assert!(!rig.v.delete_app(&stranger));
    assert!(!rig.v.open_app(&stranger));
    assert!(!rig.v.ask_app_name(&stranger));
    assert!(!rig.v.duplicate_app(&stranger));
}

// ---------------------------------------------------------------- the menu

#[test]
fn an_apps_menu_offers_what_can_be_done_to_it() {
    let mut rig = Rig::new();
    let id = rig.make(starter("today"));

    assert!(rig.v.open_app_menu(&id, (40.0, 200.0)));
    let mut expected = vec![
        MenuAction::App(AppVerb::Open),
        MenuAction::App(AppVerb::Rename),
        MenuAction::App(AppVerb::Duplicate),
    ];
    // Deleting is offered only where a deleted app can be brought back.
    if koru_recycle::AVAILABLE {
        expected.extend([MenuAction::Divider, MenuAction::App(AppVerb::Delete)]);
    }
    assert_eq!(rig.v.menu.as_ref().unwrap().items(), expected.as_slice());
}

#[test]
fn a_folder_that_cannot_be_read_is_listed_and_can_only_be_deleted() {
    let disk = MemoryDisk::new();
    let mut rig = Rig::on(disk.clone());
    let good = rig.make(starter("today"));
    let bad = AppId::parse("app-000000000000000000000000000000ad").unwrap();
    disk.put(
        rig.store().dir(&bad).join(koru_apps::RECORD_FILE),
        "not a record",
    );
    rig.v.refresh_apps();
    rig.settle();

    // The broken folder does not hide the other.
    assert_eq!(rig.listed().len(), 2);
    assert!(
        rig.listed()
            .contains(&t(lang(), Key::AppsBroken).to_owned())
    );
    assert_eq!(
        rig.v.explore.apps().row(&bad).map(|row| row.state),
        Some(RowState::Broken)
    );
    assert!(rig.v.explore.apps().row(&good).is_some());
    assert!(!rig.v.open_app(&bad), "there is nothing to run");

    let offered = rig.v.open_app_menu(&bad, (40.0, 200.0));
    assert_eq!(offered, koru_recycle::AVAILABLE);
    if offered {
        assert_eq!(
            rig.v.menu.as_ref().unwrap().items(),
            [MenuAction::App(AppVerb::Delete)]
        );
    }
    assert!(rig.v.delete_app(&bad));
    rig.settle();
    assert_eq!(rig.listed().len(), 1);
}

// -------------------------------------------------------- the next session

#[test]
fn a_tab_over_an_app_is_written_down_by_the_apps_id_and_a_developers_folder_is_not() {
    let mut rig = Rig::new();
    let id = rig.make(starter("today"));
    assert!(rig.v.apply(&rig.w.ws, Outcome::OpenApps));
    assert!(rig.v.open_apps_page());

    let source = MemoryFrondSource::new([("manifest.json", "{}"), ("frond.js", "")]);
    assert!(rig.v.open_app_tab(Frond::folder(
        "koru.test.folder".into(),
        "Folder".into(),
        Arc::new(move || Box::new(source.clone())),
    )));

    let saved = rig.saved();
    assert!(saved.contains(&TabRef::App(id.to_string())), "{saved:?}");
    assert!(saved.contains(&TabRef::Apps), "{saved:?}");
    assert_eq!(
        saved
            .iter()
            .filter(|tab| matches!(tab, TabRef::App(_) | TabRef::Apps))
            .count(),
        2,
        "the folder a developer named is not kept: {saved:?}"
    );
}

#[test]
fn an_app_open_yesterday_is_open_today_under_its_name() {
    let mut rig = Rig::new();
    let id = rig.make(starter("board"));
    let name = rig.front_label();

    let mut next = rig.next_start();
    // Before the window knows whose apps these are, the tab is there and
    // is not called anything that could be taken for a name.
    assert_eq!(next.labels(), [UNNAMED]);

    next.learn_profile();
    assert_eq!(next.labels(), std::slice::from_ref(&name));
    assert_eq!(next.listed(), [name]);
    assert_eq!(next.front_app(), Some(id));
    assert!(!next.front_pane().is_gone());
}

#[test]
fn a_tab_over_an_app_deleted_since_comes_back_and_says_so() {
    let mut rig = Rig::new();
    let id = rig.make(starter("board"));
    let mut next = rig.next_start();
    next.store().remove(&id).unwrap();

    next.learn_profile();

    assert_eq!(next.labels(), [t(lang(), Key::AppsDeleted)]);
    assert!(next.front_pane().is_gone());
    assert_eq!(
        next.front_pane().name(),
        t(lang(), Key::AppsDeleted),
        "the bar over it does not keep the placeholder"
    );
}

#[test]
fn a_tab_over_an_app_that_cannot_be_read_says_that_and_not_that_it_was_deleted() {
    let mut rig = Rig::new();
    let id = rig.make(starter("board"));
    let mut next = rig.next_start();
    next.disk.put(
        next.store().dir(&id).join(koru_apps::RECORD_FILE),
        "not a record",
    );

    next.learn_profile();

    assert_eq!(next.labels(), [t(lang(), Key::AppsBroken)]);
    assert!(!next.front_pane().is_gone());
}

#[test]
fn the_apps_page_open_yesterday_is_open_today() {
    let mut rig = Rig::new();
    assert!(rig.v.apply(&rig.w.ws, Outcome::OpenApps));
    let mut next = rig.next_start();
    next.learn_profile();
    assert_eq!(next.labels(), [t(lang(), Key::AppsTitle)]);
    assert!(matches!(next.front_pane().kind(), Kind::Page));
}

#[test]
fn a_saved_tab_with_no_usable_id_gives_no_tab() {
    let mut rig = Rig::new();
    assert!(rig.v.restored_app_tab("Not An Id").is_none());
    assert!(rig.v.restored_app_tab("app-1").is_some());
}

// ------------------------------------------------------------ whose apps

#[test]
fn an_app_is_the_profiles_and_is_there_in_its_other_workspaces() {
    let mut rig = Rig::new();
    let _ = rig.make(starter("today"));
    let name = rig.listed();

    // Another workspace of the same profile.
    View::set_pane_context(
        &mut rig.v,
        Vec::new(),
        rig.profile,
        Vec::new(),
        Some(WorkspaceId::new()),
    );
    rig.settle();
    assert_eq!(rig.listed(), name);
}

#[test]
fn another_profile_has_apps_of_its_own() {
    let mut rig = Rig::new();
    let _ = rig.make(starter("today"));
    let mine = rig.listed();
    assert_eq!(mine.len(), 1);

    let other = ProfileId::new();
    View::set_pane_context(
        &mut rig.v,
        Vec::new(),
        other,
        Vec::new(),
        Some(rig.workspace),
    );
    rig.settle();
    assert_eq!(rig.listed(), [""; 0], "the other profile has made none");

    assert!(rig.v.new_app(starter("board")));
    rig.settle();
    assert_eq!(store(&rig.disk, other).list().len(), 1);
    assert_eq!(rig.store().list().len(), 1, "and mine are as they were");

    View::set_pane_context(
        &mut rig.v,
        Vec::new(),
        rig.profile,
        Vec::new(),
        Some(rig.workspace),
    );
    rig.settle();
    assert_eq!(rig.listed(), mine);
}

#[test]
fn the_apps_view_is_one_of_the_sidebars_views() {
    let mut rig = Rig::new();
    assert!(NavigatorMode::Apps.shown_in_product());
    assert!(rig.v.show_navigator(NavigatorMode::Apps));
    assert!(rig.v.explore.showing_apps());
    assert!(matches!(rig.front_pane().kind(), Kind::Page));
}

// ------------------------------------------------------ a window of its own

/// What a launch would have started, kept in place of starting it.
fn launches(rig: &mut Rig) -> std::rc::Rc<std::cell::RefCell<Vec<Vec<String>>>> {
    let kept = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let keeps = kept.clone();
    rig.v.set_app_launcher_for_test(move |args| {
        keeps.borrow_mut().push(args.to_vec());
        Ok(())
    });
    kept
}

#[test]
fn an_app_is_moved_to_a_window_of_its_own_for_the_workspace_it_was_on() {
    let mut rig = Rig::new();
    let launched = launches(&mut rig);
    let id = rig.make(&BLANK);
    let tab = rig.v.tabs().active();
    assert!(rig.v.is_poppable(tab), "the tab's menu offers it");

    assert!(rig.v.pop_out(tab));
    assert_eq!(
        *launched.borrow(),
        [[
            "--app".to_owned(),
            id.to_string(),
            "--store-profile".to_owned(),
            rig.profile.to_storage(),
            "--workspace".to_owned(),
            rig.workspace.to_storage(),
        ]]
    );
    assert_eq!(
        rig.app_tabs(),
        0,
        "the tab closed: the app is in its window"
    );
    assert!(
        rig.v.take_wants_popout().is_none(),
        "not one of Koru's document windows"
    );
    assert_eq!(rig.notice(), None);
    // The app itself is where it was: one of the person's apps.
    assert_eq!(rig.store().list().len(), 1);
}

#[test]
fn an_app_whose_window_could_not_be_started_stays_in_its_tab() {
    let mut rig = Rig::new();
    rig.make(&BLANK);
    let tab = rig.v.tabs().active();
    // A test starts no program, which is what a failed start looks like.
    assert!(rig.v.pop_out(tab));
    assert_eq!(rig.app_tabs(), 1, "nothing was closed");
    assert_eq!(rig.notice(), Some(t(lang(), Key::AppsCouldNotOpenWindow)));
}

#[test]
fn only_one_of_the_persons_own_apps_is_moved_to_a_window() {
    let mut rig = Rig::new();
    let launched = launches(&mut rig);
    // The Apps page is Koru's own, and is not an app to take out of it.
    assert!(rig.v.open_apps_page());
    rig.settle();
    let page = rig.v.tabs().active();
    assert!(matches!(rig.front_pane().kind(), Kind::Page));
    assert!(!rig.v.is_poppable(page));
    assert!(!rig.v.pop_out(page));
    assert!(launched.borrow().is_empty());
}

#[test]
fn a_window_that_does_not_know_whose_apps_it_shows_moves_none() {
    // Its tabs are put back before it hears whose they are.
    let mut rig = Rig::new();
    let id = rig.make(&BLANK);
    let mut next = rig.next_start();
    let launched = launches(&mut next);
    assert_eq!(next.app_tabs(), 1);
    let tab = next.v.tabs().active();
    assert!(!next.v.is_poppable(tab), "no profile, no workspace yet");
    assert!(launched.borrow().is_empty());

    next.learn_profile();
    next.settle();
    assert!(next.v.is_poppable(tab));
    assert!(next.v.pop_out(tab));
    assert_eq!(launched.borrow()[0][1], id.to_string());
}
