// SPDX-License-Identifier: MPL-2.0

//! The window's answer to a chat that sends an app.
//!
//! The permission, the waiting and the limits are the AI worker's and are
//! tested beside it; the chat surface's part beside `koru_ai_ui`. These are
//! about the one thing only a window knows: whether the app a call names is
//! open here, on the workspace its message was sent over.
//!
//! **Nothing here touches disk or a service.** The apps are on a disk held in
//! memory, and a call arrives through the chat surface's test seam.

use std::sync::Arc;
use std::time::Instant;

use koru_ai_core::InferenceAttemptId;
use koru_ai_core::app_calls::{Outcome, codes, refusal};
use koru_ai_ui::AppTarget;
use koru_apps::MemoryDisk;
use koru_core::WorkspaceId;
use koru_workspace::Workspace;
use koru_workspace_host::View;

use crate::apps::AppId;
use crate::apps::starters::STARTERS;
use crate::frond_view::Kind;
use crate::mainview::harness::*;
use crate::mainview::{MainView, TabView};

/// Koru's window over a workspace, with the apps of its profile on a disk
/// held in memory.
struct Rig {
    v: MainView,
    w: Workspace,
    workspace: WorkspaceId,
}

impl Rig {
    fn new() -> Self {
        let (mut v, w) = container();
        v.app_wake = Arc::new(|| {});
        let (_, _, _, workspace) = v.pane_context.clone().expect("a profile");
        v.set_apps_disk_for_test(MemoryDisk::new());
        let mut rig = Self {
            v,
            w,
            workspace: workspace.expect("a workspace"),
        };
        rig.pass();
        rig
    }

    fn pass(&mut self) {
        self.v.maintain(&mut self.w.ws, Instant::now());
    }

    /// Make one of the starters into an app of the person's, in front.
    fn make(&mut self, key: &str) -> AppId {
        let starter = STARTERS
            .iter()
            .find(|starter| starter.key == key)
            .expect("a starter");
        assert!(self.v.new_app(starter));
        self.pass();
        self.pass();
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
        self.pass();
    }

    fn store_workspace(&self) -> koru_store_core::ids::WorkspaceId {
        koru_store_core::ids::WorkspaceId::from_uuid(self.workspace.as_uuid())
    }

    /// The agent sends `app` over `workspace`, and the window takes a pass.
    /// What the window answered.
    fn call(&mut self, app: &str, workspace: koru_store_core::ids::WorkspaceId) -> Outcome {
        let attempt = InferenceAttemptId::new();
        let call = uuid::Uuid::new_v4();
        self.v.ai_chat.receive_app_call_for_test(
            attempt,
            call,
            app,
            workspace,
            serde_json::json!({"files": {"app.js": "// an app"}}),
        );
        self.pass();
        let mut answers = self.v.ai_chat.take_app_call_answers_for_test();
        assert_eq!(answers.len(), 1, "one call, one answer");
        let answer = answers.remove(0);
        assert_eq!(answer.attempt_id, attempt);
        assert_eq!(answer.call, call);
        answer.outcome
    }
}

#[test]
fn the_chat_is_over_the_app_in_front_while_the_panel_is_open() {
    let mut rig = Rig::new();
    let app = rig.make("today");
    // The panel is closed: the chat nobody sees is over nothing.
    rig.pass();
    assert_eq!(rig.v.ai_chat.offered_app(), None);

    rig.open_panel();
    assert_eq!(
        rig.v.ai_chat.offered_app(),
        Some(&AppTarget {
            app: app.as_str().to_owned(),
            workspace: rig.store_workspace(),
        })
    );

    // The Apps page is written as an app, and is not one a chat can send.
    assert!(rig.v.open_apps_page());
    rig.pass();
    assert_eq!(rig.v.ai_chat.offered_app(), None);

    // Back on the app, then the panel is closed.
    assert!(rig.v.open_app(&app));
    rig.pass();
    assert!(rig.v.ai_chat.offered_app().is_some());
    assert!(rig.v.toggle_ai());
    rig.pass();
    assert_eq!(rig.v.ai_chat.offered_app(), None);
}

#[test]
fn a_call_for_the_open_app_is_answered_shown() {
    let mut rig = Rig::new();
    let app = rig.make("today");
    rig.open_panel();
    let workspace = rig.store_workspace();
    assert_eq!(rig.call(app.as_str(), workspace), Outcome::Shown);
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
    assert_eq!(rig.call(app.as_str(), workspace), Outcome::Shown);
    assert!(rig.v.open_apps_page());
    rig.pass();
    assert_eq!(rig.call(app.as_str(), workspace), Outcome::Shown);
}

#[test]
fn a_call_for_an_app_whose_tab_was_closed_is_answered_not_open() {
    let mut rig = Rig::new();
    let app = rig.make("today");
    rig.open_panel();
    let workspace = rig.store_workspace();
    let at = rig.v.tabs().active();
    assert!(rig.v.close(at));
    rig.pass();
    assert_eq!(
        rig.call(app.as_str(), workspace),
        refusal(codes::NOT_OPEN),
        "the app is kept, and its tab is closed"
    );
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
    rig.pass();
    assert_eq!(rig.call(app.as_str(), workspace), refusal(codes::NOT_OPEN));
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
        rig.pass();
        assert_eq!(rig.v.ai_chat.offered_app(), None);
        assert_eq!(rig.call(app.as_str(), workspace), refusal(codes::NOT_OPEN));
    });
}
