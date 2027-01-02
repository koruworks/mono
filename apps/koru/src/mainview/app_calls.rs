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
//! **What the window settles on its own thread** is what only it knows and
//! costs nothing: whether the app a call names is open in a tab of this
//! window, in front or not, on the workspace the message was sent over. A
//! call that is not is answered *not open* at once.
//!
//! **Everything else is done away from the window** (`crate::apps::review`):
//! the app is read and held to what an app may be, tried over a made-up
//! workspace and over this one, claimed from the service, written, and
//! answered. The window is woken when that is done. It then reads the list
//! of apps again, so the tab, the sidebar and the chat's next message all
//! follow the app as it is kept now.
//!
//! **A message carries the app as it is.** While the chat is over an app the
//! window keeps that app whole (its revision, name, icon and files), read by
//! the desk and never on this thread, and offers it to the chat with the
//! app's id. Until it is read the chat is over nothing: a message sent in
//! those few milliseconds is an ordinary one.
//!
//! **Nothing of the app is logged here**: only the ids of the turn and the
//! call, and the code of the answer.

use std::sync::Arc;

use koru_ai_core::app_calls::{CHECK_LIMIT, codes, refusal};
use koru_ai_ui::{AppCall, AppTarget};
use koru_i18n::Key;

use super::{MainView, TabView};
use crate::apps::AppId;
use crate::apps::review::{self, Job};
use crate::frond_view::Kind;

impl MainView {
    /// The app the side panel's chat is over, if it is over one, and the
    /// revision the list of apps has it at.
    fn chat_app(&self) -> Option<(AppId, u64)> {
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
        let revision = self.apps.entry(id)?.record.revision;
        Some((id.clone(), revision))
    }

    /// What the chat is told it is over: the app, and the app whole. `None`
    /// until the desk has read it at the revision the list says, or a later
    /// one: after a change from this chat the app is known here before the
    /// list is read again.
    fn app_call_target(&self, over: Option<&(AppId, u64)>) -> Option<AppTarget> {
        let (id, revision) = over?;
        let (held, state) = self.apps.chat_app.as_ref()?;
        if held != id || state.revision < *revision {
            return None;
        }
        let workspace = self.current_workspace()?;
        Some(AppTarget {
            app: id.as_str().to_owned(),
            workspace: koru_store_core::ids::WorkspaceId::from_uuid(workspace.as_uuid()),
            state: state.clone(),
        })
    }

    /// Tell the side panel's chat which app it is over. Every maintenance
    /// pass: a comparison, and a new value only when the tab in front, the
    /// panel, the workspace or the app itself changed.
    pub(super) fn sync_app_call_target(&mut self) {
        let over = self.chat_app();
        let target = self.app_call_target(over.as_ref());
        if target.is_none()
            && let Some((id, _)) = &over
            && self.apps.chat_app_asked != over
        {
            // Asked once for each revision: a folder that cannot be read is
            // not read again every pass.
            self.apps.chat_app_asked = over.clone();
            self.apps.read_whole(id.clone());
        }
        if over.is_none() {
            // Left: the next time the chat is over an app it is read fresh.
            self.apps.chat_app_asked = None;
        }
        if self.ai_chat.offered_app() != target.as_ref() {
            self.ai_chat.offer_app(target);
        }
    }

    /// Take every call that waits for this window, and what came of the
    /// ones taken before. Whether anything did.
    pub(super) fn answer_app_calls(&mut self) -> bool {
        let mut changed = self.take_app_call_ends();
        self.sync_app_call_target();
        while let Some(call) = self.ai_chat.take_app_call() {
            match self.app_call_job(&call) {
                Some(job) => self.start_app_call(job),
                None => {
                    tracing::info!(
                        target: "koru::apps",
                        event = "app_call.answered",
                        attempt = %call.attempt,
                        call = %call.call,
                        code = codes::NOT_OPEN,
                        "the window answered an app call"
                    );
                    self.ai_chat
                        .answer_app_call(&call, refusal(codes::NOT_OPEN));
                }
            }
            changed = true;
        }
        changed
    }

    /// The work one call asks for, if the call is this window's to do. The
    /// call names the app and the workspace its message was sent over, and
    /// it is held to those: the person may be looking at another tab by now,
    /// and that is allowed.
    fn app_call_job(&self, call: &AppCall) -> Option<Job> {
        if !koru_features::frond() {
            return None;
        }
        let (_, _, workspaces, workspace) = self.pane_context.as_ref()?;
        let workspace = (*workspace)?;
        if workspace.as_uuid() != call.workspace.as_uuid() {
            return None;
        }
        self.app_tab_where(|kind| matches!(kind, Kind::Saved(id) if id.as_str() == call.app))?;
        let id = AppId::parse(&call.app)?;
        let store = self.apps.store()?;
        let name = workspaces
            .iter()
            .find(|entry| entry.id == workspace)
            .map(|entry| entry.name.clone())
            .unwrap_or_default();
        // What the app's tab is told, made the same way.
        let here = crate::frond_view::workspace_snapshot(
            workspace,
            name,
            self.entries.as_deref().unwrap_or_default(),
            self.trashed_documents.as_deref().unwrap_or_default(),
            crate::format::lang(),
        );
        Some(Job {
            call: call.clone(),
            id,
            store,
            here,
        })
    }

    /// Try, keep and answer `job` on a thread of its own. The window is
    /// woken when it is done.
    fn start_app_call(&mut self, job: Job) {
        let door = self.ai_chat.app_call_door();
        let (ended, wake) = (self.apps.reviews.clone(), self.apps.wake.clone());
        let call = job.call.clone();
        let work = move || {
            let end = review::run(job, &door, CHECK_LIMIT);
            if let Ok(mut ended) = ended.lock() {
                ended.push(end);
            }
            wake();
        };
        if self.apps.inline {
            work();
            return;
        }
        if std::thread::Builder::new()
            .name("koru-app-save".into())
            .spawn(work)
            .is_err()
        {
            tracing::warn!(
                target: "koru::apps",
                event = "app_call.answered",
                attempt = %call.attempt,
                call = %call.call,
                code = codes::BUSY,
                "no thread could be started for an app call"
            );
            self.ai_chat.answer_app_call(&call, refusal(codes::BUSY));
        }
    }

    /// What came of the calls taken before. A change that was kept is what
    /// the chat's next message starts from, at once; the list of apps is
    /// read again either way, so this window follows the app as it is.
    fn take_app_call_ends(&mut self) -> bool {
        let ended = self
            .apps
            .reviews
            .lock()
            .map(|mut ended| std::mem::take(&mut *ended))
            .unwrap_or_default();
        let changed = !ended.is_empty();
        for end in ended {
            if let Some(state) = end.kept
                && self
                    .apps
                    .chat_app
                    .as_ref()
                    .is_none_or(|(held, now)| *held != end.id || now.revision < state.revision)
            {
                let revision = state.revision;
                self.apps.chat_app = Some((end.id.clone(), Arc::clone(&state)));
                self.apps.chat_app_asked = Some((end.id, revision));
            }
            if end.disk_refused {
                self.apps_notice(Key::AppsCouldNotSave);
            }
            self.refresh_apps();
        }
        changed
    }
}

#[cfg(test)]
mod tests;
