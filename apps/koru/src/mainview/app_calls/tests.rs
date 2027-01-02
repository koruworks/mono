// SPDX-License-Identifier: MPL-2.0

//! The window's part in a chat that sends an app.
//!
//! The permission, the waiting and the limits are the AI worker's and are
//! tested beside it; the chat surface's part beside `koru_ai_ui`; trying and
//! keeping an app beside `crate::apps::review`. These are about what only a
//! window does: it says which app the chat is over and gives the chat that
//! app whole, it takes a call only for an app that is open here, and after
//! a change it shows the app as it is kept.
//!
//! **Nothing here touches disk or a service.** The apps are on a disk held in
//! memory, a call arrives through the chat surface's test seam, and the work
//! a window does on a thread of its own is done where the test stands.

use std::sync::Arc;
use std::time::Instant;

use koru_ai_core::InferenceAttemptId;
use koru_ai_core::app_calls::{Outcome, codes, refusal};
use koru_apps::{AppStore, MemoryDisk};
use koru_core::WorkspaceId;
use koru_i18n::{Key, t};
use koru_workspace::Workspace;
use koru_workspace_host::View;
use serde_json::json;

use crate::apps::AppId;
use crate::apps::starters::STARTERS;
use crate::frond_view::Kind;
use crate::mainview::harness::*;
use crate::mainview::{MainView, TabView};

/// An app that lists the pages and opens the one chosen.
const GOOD: &str = "export const init = () => ({});
export const onEvent = (s, e, koru) => { if (e.type === 'select') koru.openDocument(e.itemId); return s; };
export const render = (s, koru) => ({ root: { type: 'Column', children: [
  { type: 'Text', text: 'Changed by the chat' },
  { type: 'VirtualList', id: 'pages', items: koru.documents().filter((d) => d.kind === 'page').map((d) => ({ id: d.id, label: d.title })) },
  { type: 'HostSlot', id: 'editor', slot: 'document_editor' },
] } });";

/// One that throws as soon as it is drawn.
const BROKEN: &str = "export const init = () => ({});
export const onEvent = (s) => s;
export const render = () => { throw new Error('no'); };";

/// Koru's window over a workspace, with the apps of its profile on a disk
/// held in memory.
struct Rig {
    v: MainView,
    w: Workspace,
    workspace: WorkspaceId,
    disk: MemoryDisk,
    store: AppStore,
}

impl Rig {
    fn new() -> Self {
        let (mut v, w) = container();
        v.app_wake = Arc::new(|| {});
        let (_, profile, _, workspace) = v.pane_context.clone().expect("a profile");
        let disk = MemoryDisk::new();
        v.set_apps_disk_for_test(disk.clone());
        // The service says a call still waits, unless a test says it ended.
        v.ai_chat.answer_app_call_claims_for_test(true);
        let mut rig = Self {
            v,
            w,
            workspace: workspace.expect("a workspace"),
            store: crate::mainview::apps::tests::store(&disk, profile),
            disk,
        };
        rig.pass();
        rig
    }

    fn pass(&mut self) {
        self.v.maintain(&mut self.w.ws, Instant::now());
    }

    /// Passes until nothing more comes of what was asked: the desk and the
    /// work on a call both finish where the test stands, and the window
    /// takes what came of them on the pass after.
    fn settle(&mut self) {
        for _ in 0..4 {
            self.pass();
        }
    }

    /// Make one of the starters into an app of the person's, in front.
    fn make(&mut self, key: &str) -> AppId {
        let starter = STARTERS
            .iter()
            .find(|starter| starter.key == key)
            .expect("a starter");
        assert!(self.v.new_app(starter));
        self.settle();
        match &self.v.tabs().active_tab().view {
            TabView::App(pane) => match pane.kind() {
                Kind::Saved(id) => id.clone(),
                _ => panic!("the new app is not in front"),
            },
            _ => panic!("no app in front"),
        }
    }

    fn open_panel(&mut self) {
        if !self.v.ai_panel.is_open() {
            assert!(self.v.toggle_ai());
        }
        self.settle();
    }

    fn store_workspace(&self) -> koru_store_core::ids::WorkspaceId {
        koru_store_core::ids::WorkspaceId::from_uuid(self.workspace.as_uuid())
    }

    /// The agent sends `arguments` for `app` over `workspace`, and the
    /// window takes a pass. What the window answered, if it answered.
    fn send(
        &mut self,
        app: &str,
        workspace: koru_store_core::ids::WorkspaceId,
        arguments: serde_json::Value,
    ) -> Option<Outcome> {
        let attempt = InferenceAttemptId::new();
        let call = uuid::Uuid::new_v4();
        self.v
            .ai_chat
            .receive_app_call_for_test(attempt, call, app, workspace, arguments);
        self.settle();
        let mut answers = self.v.ai_chat.take_app_call_answers_for_test();
        assert!(answers.len() <= 1, "one call, one answer at the most");
        let answer = answers.pop()?;
        assert_eq!(answer.attempt_id, attempt);
        assert_eq!(answer.call, call);
        Some(answer.outcome)
    }

    /// The agent sends a whole app that passes, made on revision `base`.
    fn call(&mut self, app: &str, workspace: koru_store_core::ids::WorkspaceId) -> Outcome {
        let base = AppId::parse(app)
            .and_then(|id| self.store.read(&id).ok())
            .map_or(1, |entry| entry.record.revision);
        self.send(app, workspace, good(base)).expect("an answer")
    }

    fn revision(&self, app: &AppId) -> u64 {
        self.store.read(app).expect("the app").record.revision
    }

    fn script(&self, app: &AppId) -> String {
        let entry = self.store.read(app).expect("the app");
        let files = self
            .store
            .files(app, entry.record.version)
            .expect("its files");
        String::from_utf8(files["frond.js"].clone()).expect("text")
    }

    /// Whether the window tells the person an app could not be saved.
    fn says_not_saved(&self) -> bool {
        self.v.toast.as_ref().map(|(toast, _)| toast.message())
            == Some(t(crate::format::lang(), Key::AppsCouldNotSave))
    }
}

fn good(base: u64) -> serde_json::Value {
    json!({"files": {"frond.js": GOOD}, "base_revision": base})
}

fn code(outcome: &Outcome) -> &str {
    match outcome {
        Outcome::Refused { code, .. } => code,
        Outcome::Shown { .. } => "shown",
    }
}

#[test]
fn the_chat_is_over_the_app_in_front_while_the_panel_is_open() {
    let mut rig = Rig::new();
    let app = rig.make("today");
    // The panel is closed: the chat nobody sees is over nothing.
    rig.settle();
    assert_eq!(rig.v.ai_chat.offered_app(), None);

    rig.open_panel();
    let offered = rig.v.ai_chat.offered_app().expect("over the app");
    assert_eq!(offered.app, app.as_str());
    assert_eq!(offered.workspace, rig.store_workspace());
    // With the app whole: what the chat's agent is given to change.
    assert_eq!(offered.state.revision, 1);
    assert_eq!(offered.state.files["frond.js"], rig.script(&app));
    assert_eq!(
        offered.state.name,
        rig.store.read(&app).expect("the app").record.name
    );

    // The Apps page is written as an app, and is not one a chat can send.
    assert!(rig.v.open_apps_page());
    rig.settle();
    assert_eq!(rig.v.ai_chat.offered_app(), None);

    // Back on the app, then the panel is closed.
    assert!(rig.v.open_app(&app));
    rig.settle();
    assert!(rig.v.ai_chat.offered_app().is_some());
    assert!(rig.v.toggle_ai());
    rig.settle();
    assert_eq!(rig.v.ai_chat.offered_app(), None);
}

#[test]
fn the_same_app_is_offered_by_the_same_value_pass_after_pass() {
    let mut rig = Rig::new();
    rig.make("today");
    rig.open_panel();
    let first = rig
        .v
        .ai_chat
        .offered_app()
        .expect("over the app")
        .state
        .clone();
    rig.settle();
    let again = rig.v.ai_chat.offered_app().expect("still").state.clone();
    // Not read again, and not copied: the files are compared by where they
    // are, every pass.
    assert!(Arc::ptr_eq(&first, &again));
}

#[test]
fn a_change_that_passes_is_kept_shown_and_what_the_next_message_starts_from() {
    let mut rig = Rig::new();
    let app = rig.make("today");
    rig.open_panel();
    let workspace = rig.store_workspace();
    assert_eq!(rig.call(app.as_str(), workspace), Outcome::shown(2));
    assert_eq!(rig.revision(&app), 2);
    assert_eq!(rig.script(&app), GOOD);
    assert_eq!(rig.v.ai_chat.take_app_call_claims_for_test().len(), 1);

    // The chat's next message carries the app as it is now.
    let offered = rig.v.ai_chat.offered_app().expect("still over the app");
    assert_eq!(offered.state.revision, 2);
    assert_eq!(offered.state.files["frond.js"], GOOD);
    // And the sidebar's row knows the revision a rename would start from.
    assert_eq!(rig.v.apps.entry(&app).expect("listed").record.revision, 2);

    // A second change, on the revision the first answer gave.
    assert_eq!(rig.call(app.as_str(), workspace), Outcome::shown(3));
    assert_eq!(
        rig.v.ai_chat.offered_app().expect("over it").state.revision,
        3
    );
}

#[test]
fn an_app_that_fails_is_not_kept_and_the_tab_shows_what_it_showed() {
    let mut rig = Rig::new();
    let app = rig.make("today");
    rig.open_panel();
    let workspace = rig.store_workspace();
    let before = rig.script(&app);
    let answer = rig
        .send(
            app.as_str(),
            workspace,
            json!({"files": {"frond.js": BROKEN}, "base_revision": 1}),
        )
        .expect("an answer");
    assert_eq!(code(&answer), codes::INVALID);
    assert_eq!(rig.revision(&app), 1);
    assert_eq!(rig.script(&app), before);
    assert!(
        rig.v.ai_chat.take_app_call_claims_for_test().is_empty(),
        "nothing to write: nothing is claimed"
    );
    // The chat is still over the app as it was.
    assert_eq!(
        rig.v.ai_chat.offered_app().expect("over it").state.revision,
        1
    );
    assert!(!rig.says_not_saved(), "the agent is told, and says it");
}

#[test]
fn a_change_on_an_older_revision_and_one_with_a_bad_file_are_refused() {
    let mut rig = Rig::new();
    let app = rig.make("today");
    rig.open_panel();
    let workspace = rig.store_workspace();
    let before = rig.script(&app);
    assert_eq!(
        rig.send(app.as_str(), workspace, good(7)),
        Some(refusal(codes::STALE))
    );
    let answer = rig
        .send(
            app.as_str(),
            workspace,
            json!({"files": {"frond.js": GOOD, "../other/frond.js": GOOD}, "base_revision": 1}),
        )
        .expect("an answer");
    assert_eq!(code(&answer), codes::INVALID);
    assert_eq!(rig.revision(&app), 1);
    assert_eq!(rig.script(&app), before);
    let home = rig.store.dir(&app);
    assert!(
        rig.disk.paths().iter().all(|path| path.starts_with(&home)),
        "nothing was written outside the app"
    );
}

#[test]
fn a_call_that_ended_while_the_app_was_tried_writes_nothing_and_says_nothing() {
    let mut rig = Rig::new();
    let app = rig.make("today");
    rig.open_panel();
    let workspace = rig.store_workspace();
    let before = rig.script(&app);
    // The person cancelled: the service answered the agent itself.
    rig.v.ai_chat.answer_app_call_claims_for_test(false);
    assert_eq!(rig.send(app.as_str(), workspace, good(1)), None);
    assert_eq!(rig.v.ai_chat.take_app_call_claims_for_test().len(), 1);
    assert_eq!(rig.revision(&app), 1);
    assert_eq!(rig.script(&app), before);
}

#[test]
fn a_disk_that_refuses_is_told_to_the_agent_and_to_the_person() {
    let mut rig = Rig::new();
    let app = rig.make("today");
    rig.open_panel();
    let workspace = rig.store_workspace();
    let before = rig.script(&app);
    rig.disk.fail_after(0);
    assert_eq!(
        rig.send(app.as_str(), workspace, good(1)),
        Some(refusal(codes::NOT_SAVED))
    );
    assert!(rig.says_not_saved());
    assert_eq!(rig.revision(&app), 1);
    assert_eq!(rig.script(&app), before);
}

#[test]
fn it_still_applies_while_the_person_looks_at_another_tab() {
    let mut rig = Rig::new();
    let app = rig.make("today");
    rig.open_panel();
    let workspace = rig.store_workspace();
    // Another app comes to the front, then the Apps page: the first app's
    // tab is still open behind them.
    let other = rig.make("focus");
    assert_ne!(other, app);
    let untouched = rig.script(&other);
    assert_eq!(rig.call(app.as_str(), workspace), Outcome::shown(2));
    assert!(rig.v.open_apps_page());
    rig.settle();
    assert_eq!(rig.call(app.as_str(), workspace), Outcome::shown(3));
    // The call names the app it was sent over, and only that one changed:
    // the app in front is not the one written.
    assert_eq!(rig.script(&app), GOOD);
    assert_eq!(rig.script(&other), untouched);
    assert_eq!(rig.revision(&other), 1);
}

#[test]
fn a_call_for_an_app_whose_tab_was_closed_is_answered_not_open() {
    let mut rig = Rig::new();
    let app = rig.make("today");
    rig.open_panel();
    let workspace = rig.store_workspace();
    let at = rig.v.tabs().active();
    assert!(rig.v.close(at));
    rig.settle();
    assert_eq!(
        rig.call(app.as_str(), workspace),
        refusal(codes::NOT_OPEN),
        "the app is kept, and its tab is closed"
    );
    assert_eq!(rig.revision(&app), 1, "and it is not written behind it");
}

#[test]
fn a_call_for_another_app_or_another_workspace_is_answered_not_open() {
    let mut rig = Rig::new();
    let app = rig.make("today");
    rig.open_panel();
    let workspace = rig.store_workspace();

    // An app that was never opened here, and a name that is no app at all.
    assert_eq!(
        rig.call("app-that-is-not-open", workspace),
        refusal(codes::NOT_OPEN)
    );
    assert_eq!(rig.call("../today", workspace), refusal(codes::NOT_OPEN));

    // The message was sent over another workspace than the window is on.
    let elsewhere = koru_store_core::ids::WorkspaceId::new();
    assert_eq!(rig.call(app.as_str(), elsewhere), refusal(codes::NOT_OPEN));

    // The window moved to another workspace since the message was sent.
    let (profiles, profile, workspaces, _) = rig.v.pane_context.clone().expect("a profile");
    View::set_pane_context(
        &mut rig.v,
        profiles,
        profile,
        workspaces,
        Some(WorkspaceId::new()),
    );
    rig.settle();
    assert_eq!(rig.call(app.as_str(), workspace), refusal(codes::NOT_OPEN));
    assert_eq!(rig.revision(&app), 1, "none of them wrote the app");
    assert!(rig.v.ai_chat.take_app_call_claims_for_test().is_empty());
}

#[test]
fn with_koru_apps_switched_off_nothing_is_offered_and_a_call_is_not_open() {
    let mut rig = Rig::new();
    let app = rig.make("today");
    rig.open_panel();
    let workspace = rig.store_workspace();
    let off = koru_features::Features {
        frond: false,
        ..koru_features::Features::ALL_ON
    };
    koru_features::testing::with(off, || {
        rig.settle();
        assert_eq!(rig.v.ai_chat.offered_app(), None);
        assert_eq!(rig.call(app.as_str(), workspace), refusal(codes::NOT_OPEN));
    });
    assert_eq!(rig.revision(&app), 1);
}
