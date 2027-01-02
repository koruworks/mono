// SPDX-License-Identifier: MPL-2.0

//! A chat sends an app, and the window that shows the app answers.
//!
//! The chat in the side panel is *over* an app while the panel is open and
//! one of the person's apps is the tab in front. A message sent then lets the
//! chat's agent call `save_app` (`koru_ai_core::app_calls`). The AI worker
//! holds that call and the chat surface keeps it for this window
//! (`koru_ai_ui::app_calls`), because only this window knows whether the app
//! is still open here.
//!
//! **This step answers and writes nothing.** A call is answered *shown* while
//! the app it was sent over is open in a tab of this window, in front or not,
//! and the window is on the workspace it was sent over; otherwise it is
//! answered *not open*. Checking the app and keeping it are the next step's.
//!
//! **Nothing of the app is logged here**: only the ids of the turn and the
//! call, and the code of the answer.

use koru_ai_core::app_calls::{Outcome, codes, refusal};
use koru_ai_ui::{AppCall, AppTarget};

use super::{MainView, TabView};
use crate::frond_view::Kind;

impl MainView {
    /// The app the side panel's chat is over, if it is over one.
    fn app_call_target(&self) -> Option<AppTarget> {
        if !koru_features::frond() || !self.ai_panel.is_open() {
            return None;
        }
        let TabView::App(pane) = &self.tabs().active_tab().view else {
            return None;
        };
        // One of the person's own apps: the Apps page and a developer's
        // folder are not apps a chat can send.
        let Kind::Saved(id) = pane.kind() else {
            return None;
        };
        let workspace = self.current_workspace()?;
        Some(AppTarget {
            app: id.as_str().to_owned(),
            workspace: koru_store_core::ids::WorkspaceId::from_uuid(workspace.as_uuid()),
        })
    }

    /// Tell the side panel's chat which app it is over. Every maintenance
    /// pass: a comparison, and a new value only when the tab in front, the
    /// panel or the workspace changed.
    pub(super) fn sync_app_call_target(&mut self) {
        let target = self.app_call_target();
        if self.ai_chat.offered_app() != target.as_ref() {
            self.ai_chat.offer_app(target);
        }
    }

    /// Answer every call that waits for this window. Whether one was.
    pub(super) fn answer_app_calls(&mut self) -> bool {
        self.sync_app_call_target();
        let mut answered = false;
        while let Some(call) = self.ai_chat.take_app_call() {
            let outcome = self.app_call_outcome(&call);
            tracing::info!(
                target: "koru::apps",
                event = "app_call.answered",
                attempt = %call.attempt,
                call = %call.call,
                outcome = ?outcome,
                "the window answered an app call"
            );
            self.ai_chat.answer_app_call(&call, outcome);
            answered = true;
        }
        answered
    }

    /// What this window says to one call. The call names the app and the
    /// workspace its message was sent over, and it is answered for those: the
    /// person may be looking at another tab by now, and that is allowed.
    fn app_call_outcome(&self, call: &AppCall) -> Outcome {
        let here = koru_features::frond()
            && self
                .current_workspace()
                .is_some_and(|workspace| workspace.as_uuid() == call.workspace.as_uuid());
        let open = here
            && self
                .app_tab_where(|kind| matches!(kind, Kind::Saved(id) if id.as_str() == call.app))
                .is_some();
        if open {
            Outcome::Shown
        } else {
            refusal(codes::NOT_OPEN)
        }
    }
}

#[cfg(test)]
mod tests;
