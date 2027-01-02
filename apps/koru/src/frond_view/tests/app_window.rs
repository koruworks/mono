// SPDX-License-Identifier: MPL-2.0

//! One of the person's own apps in a window of its own: what its frame
//! says, the one workspace it is for, and what it does when its app or its
//! workspace is not there.

use koru_apps::{AppStore, MemoryDisk};
use koru_core::profile::WorkspaceEntry;
use koru_i18n::{Key, Lang, fill, t};

use super::*;
use crate::apps::starters::BLANK;
use crate::apps::window::{AppFrame, Launch};
use crate::apps::{AppId, Shelf};

struct Window {
    view: FrondPane,
    ws: WorkspaceDoc,
    store: AppStore,
    id: AppId,
    profile: ProfileId,
    woken: Receiver<()>,
}

/// "Morning desk", kept on a disk in memory, in its own window started for
/// `wanted`.
fn window(wanted: Option<WorkspaceId>) -> Window {
    let store = AppStore::new(Arc::new(MemoryDisk::new()), "apps/me");
    let id = AppId::fresh(1);
    let mut draft = BLANK.draft(Lang::En);
    draft.name = "Morning desk".to_owned();
    draft.color = "#CC5500".to_owned();
    let entry = store.create(&id, draft, 1).unwrap();
    let shelf = Shelf::default();
    shelf.put(Some(store.clone()));
    let profile = ProfileId::new();
    let launch = Launch {
        app: id.clone(),
        profile,
        workspace: wanted,
        root: None,
    };
    let frame = AppFrame::inline(launch, shelf.clone(), Some(&entry));
    let frond = crate::apps::frond(&shelf, &id, &entry.record.name);
    let (wake, woken) = channel();
    let wake = Mutex::new(wake);
    let wake: Wake = Arc::new(move || {
        let _ = wake.lock().unwrap().send(());
    });
    let mut view = FrondPane::in_app_window(frond, wake, frame);
    view.set_viewport(900.0, 600.0);
    Window {
        view,
        ws: WorkspaceDoc::create(WorkspaceId::new(), "t").unwrap(),
        store,
        id,
        profile,
        woken,
    }
}

fn workspace(name: &str) -> WorkspaceEntry {
    WorkspaceEntry::new(WorkspaceId::new(), name, 0)
}

impl Window {
    /// Koru opened `on`, one of `all`.
    fn open(&mut self, on: &WorkspaceEntry, all: &[WorkspaceEntry]) {
        self.view
            .set_pane_context(Vec::new(), self.profile, all.to_vec(), Some(on.id));
    }

    fn pass(&mut self) -> bool {
        self.view.maintain(&mut self.ws, Instant::now())
    }

    /// Follow the app's script until `done`.
    fn until(&mut self, done: impl Fn(&Self) -> bool) {
        while !done(self) {
            self.woken
                .recv_timeout(Duration::from_secs(20))
                .expect("the script answers");
            self.pass();
        }
    }

    fn press(&mut self, at: el::Key) {
        let r = self.view.frame.node(at).expect("on screen").rect;
        let (x, y) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
        self.view.mouse_move(x, y);
        self.view.mouse_down(&mut self.ws, x, y, false);
        self.view.mouse_up(&mut self.ws);
    }

    /// Everything a screen reader is told, by what it is called.
    fn heard(&self) -> Vec<String> {
        fn all(node: &SemanticNode, out: &mut Vec<String>) {
            out.extend(node.label.clone());
            for child in &node.children {
                all(child, out);
            }
        }
        let mut out = Vec::new();
        for root in self.view.semantics(ViewSlot::from_raw(1), Reach::Whole) {
            all(&root, &mut out);
        }
        out
    }

    fn hears(&self, key: Key) -> bool {
        // A page's title and body are read as one sentence.
        self.heard()
            .iter()
            .any(|said| said.contains(t(Lang::En, key)))
    }
}

#[test]
fn the_frame_says_the_app_and_the_workspace_the_window_is_for() {
    let here = workspace("Personal");
    let mut w = window(Some(here.id));
    w.open(&here, std::slice::from_ref(&here));

    assert!(w.view.frame.node(chrome::WORKSPACE).is_some());
    let heard = w.heard();
    assert!(heard.iter().any(|said| said == "Morning desk"), "{heard:?}");
    let chip = fill(t(Lang::En, Key::AppsWindowWorkspace), &["Personal"]);
    assert!(heard.contains(&chip), "{heard:?}");
    assert!(w.hears(Key::AppsOpenKoru));
    assert_eq!(
        w.view.window_title().as_deref(),
        Some("Morning desk — Personal")
    );
    assert!(w.view.draws_window_icon() == cfg!(windows));
    // The app itself runs, on that workspace.
    assert_eq!(w.view.scope, Some((w.profile, here.id)));
    w.until(|w| w.view.snapshot.is_some());
    // And the workspace is what the pin opens from now on.
    assert_eq!(w.store.last_workspace(&w.id), Some(here.id.to_storage()));
}

#[test]
fn a_window_of_koru_without_an_app_has_no_workspace_in_its_frame() {
    let mut f = Fixture::started();
    assert!(f.view.frame.node(chrome::WORKSPACE).is_none());
    assert_eq!(f.view.window_title(), None);
    assert!(!f.view.draws_window_icon());
    f.press(CLASSIC);
}

#[test]
fn open_koru_opens_koru_beside_the_app_which_stays() {
    let here = workspace("Personal");
    let mut w = window(Some(here.id));
    w.open(&here, std::slice::from_ref(&here));
    for _ in 0..2 {
        w.press(CLASSIC);
        assert!(matches!(
            w.view.take_pane_request(),
            Some(PaneRequest::OpenInNewWindow(id)) if id == here.id
        ));
        assert!(
            w.view.take_window_request().is_none(),
            "an app's own window is not a way into Koru: it stays open"
        );
    }
}

#[test]
fn a_workspace_that_is_gone_is_said_and_the_app_is_not_shown_another() {
    let (gone, other) = (WorkspaceId::new(), workspace("Acme"));
    let mut w = window(Some(gone));
    // The profile no longer has it, and Koru opened another in its place.
    w.open(&other, std::slice::from_ref(&other));

    assert_eq!(w.view.scope, None, "the app is told nothing of Acme");
    assert!(w.view.worker.is_none(), "and is not run");
    assert!(w.hears(Key::AppsWorkspaceGone));
    assert!(w.hears(Key::AppsWorkspaceGoneBody));
    assert!(w.view.frame.node(chrome::WORKSPACE).is_none());
    assert_eq!(w.view.window_title().as_deref(), Some("Morning desk"));
    assert_eq!(w.store.last_workspace(&w.id), None);

    // The one thing to do is reachable by keyboard, and goes to Koru.
    assert!(w.view.stops.contains(&LEAVE));
    w.press(LEAVE);
    assert!(matches!(
        w.view.take_pane_request(),
        Some(PaneRequest::OpenInNewWindow(id)) if id == other.id
    ));
    assert!(matches!(
        w.view.take_window_request(),
        Some(WindowRequest::Close)
    ));
}

#[test]
fn an_app_deleted_under_its_window_says_so_and_comes_back_with_its_folder() {
    let here = workspace("Personal");
    let mut w = window(Some(here.id));
    w.open(&here, std::slice::from_ref(&here));
    w.until(|w| w.view.snapshot.is_some());
    assert!(!w.hears(Key::AppsDeleted));

    // Deleted in Koru. The window hears of it when it is next looked at.
    let kept = w.store.files(&w.id, 1).unwrap();
    w.store.remove(&w.id).unwrap();
    w.view.set_window_focused(true);
    assert!(w.pass());
    assert!(w.view.is_gone());
    assert!(w.hears(Key::AppsDeleted));
    assert!(w.hears(Key::AppsDeletedBody));
    assert!(w.view.stops.contains(&LEAVE), "the way to Koru is offered");

    // Brought back from the Recycle Bin: the same folder again.
    let mut draft = BLANK.draft(Lang::En);
    draft.name = "Morning desk".to_owned();
    draft.files = kept;
    w.store.create(&w.id, draft, 3).unwrap();
    w.view.set_window_focused(true);
    assert!(w.pass());
    assert!(!w.view.is_gone());
    assert!(!w.hears(Key::AppsDeleted));

    // Deleted again, and this time the person leaves: Koru, and the window
    // goes.
    w.store.remove(&w.id).unwrap();
    w.view.set_window_focused(true);
    w.pass();
    w.press(LEAVE);
    assert!(matches!(
        w.view.take_pane_request(),
        Some(PaneRequest::OpenInNewWindow(id)) if id == here.id
    ));
    assert!(matches!(
        w.view.take_window_request(),
        Some(WindowRequest::Close)
    ));
}

#[test]
fn a_pin_whose_app_is_gone_opens_a_window_that_says_so() {
    // Nothing is read at the start: the app is not there to be read.
    let store = AppStore::new(Arc::new(MemoryDisk::new()), "apps/me");
    let id = AppId::fresh(9);
    let shelf = Shelf::default();
    shelf.put(Some(store));
    let launch = Launch {
        app: id.clone(),
        profile: ProfileId::new(),
        workspace: None,
        root: None,
    };
    let frame = AppFrame::inline(launch, shelf.clone(), None);
    let frond = crate::apps::frond(&shelf, &id, "Koru");
    let mut view = FrondPane::in_app_window(frond, Arc::new(|| {}), frame);
    view.set_viewport(900.0, 600.0);
    let mut ws = WorkspaceDoc::create(WorkspaceId::new(), "t").unwrap();
    view.maintain(&mut ws, Instant::now());
    assert!(view.is_gone());
    assert!(view.stops.contains(&LEAVE));
    assert!(view.worker.is_none());
}

#[test]
fn a_new_name_given_in_koru_is_the_windows_name_when_it_is_next_looked_at() {
    let here = workspace("Personal");
    let mut w = window(Some(here.id));
    w.open(&here, std::slice::from_ref(&here));
    let change = koru_apps::Change {
        name: Some("Evening desk".to_owned()),
        ..Default::default()
    };
    w.store.save(&w.id, 1, change, 2).unwrap();
    assert_eq!(
        w.view.window_title().as_deref(),
        Some("Morning desk — Personal"),
        "not before the window is looked at"
    );
    w.view.set_window_focused(true);
    assert!(w.pass());
    assert_eq!(
        w.view.window_title().as_deref(),
        Some("Evening desk — Personal")
    );
    assert!(w.heard().iter().any(|said| said == "Evening desk"));
}

#[test]
fn switching_workspace_in_koru_is_nothing_to_a_window_already_open() {
    // The process is its own: nothing tells it that another Koru moved. What
    // it is told, it is told by its own shell, for the workspace it opened.
    let (here, other) = (workspace("Personal"), workspace("Acme"));
    let all = [here.clone(), other.clone()];
    let mut w = window(Some(here.id));
    w.open(&here, &all);
    assert_eq!(w.view.scope, Some((w.profile, here.id)));
    // Its own shell saying another workspace is a window with no app in it,
    // never the app on that workspace.
    w.open(&other, &all);
    assert_eq!(w.view.scope, None);
    assert!(w.hears(Key::AppsWorkspaceGone));
    assert_eq!(
        w.store.last_workspace(&w.id),
        Some(here.id.to_storage()),
        "the pin still opens the workspace the window was for"
    );
}
