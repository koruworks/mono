// SPDX-License-Identifier: MPL-2.0

//! Apps in Koru's tabs.
//!
//! An app in a tab is a [`FrondPane`]: the pane a window of its own shows,
//! with one of Koru's tabs round it where the window was. A window of its own
//! is driven by the shell, one call of [`View`] after another. Here Koru's
//! window stands between the two, so this is where those calls are passed on:
//! what the workspace holds, the page an app asks to open, the task commands
//! it wants run, and what it asks of the shell.
//!
//! **An app nobody is looking at is told nothing.** Only the tab in front of
//! each pane of the window is given the listing, and it is given the newest
//! of everything once, when it comes to the front. Which tabs those are is
//! settled in one place, [`MainView::feed_apps`].

use std::path::PathBuf;
use std::time::Instant;

use koru_core::schema::WorkspaceDoc;
use koru_draw::geometry::Rect;
use koru_workspace_host::accessibility::{Occurrence, Revision, Scope, SemanticNode};
use koru_workspace_host::tasks::{Landed, TaskCommand};
use koru_workspace_host::{ChildDocumentRequest, PaneRequest, View};

use super::accessibility::Shell;
use super::{MainView, Tab, TabView, panes};
use crate::frond_view::{Frond, FrondPane};

impl MainView {
    /// The apps a developer named, to open once the tabs of the last session
    /// are back: opened before that, they would be replaced by them.
    pub(crate) fn defer_app_tabs(&mut self, folders: Vec<PathBuf>) {
        self.deferred_apps = folders;
    }

    fn open_deferred_apps(&mut self) -> bool {
        let mut opened = false;
        for folder in std::mem::take(&mut self.deferred_apps) {
            match crate::frond_view::load(&folder) {
                Ok(frond) => opened |= self.open_app_tab(frond),
                // Not the folder: a path can hold a person's name.
                Err(_) => tracing::warn!(
                    target: "koru::frond",
                    reason_code = "tab_refused",
                    "a folder named to open as an app is not one"
                ),
            }
        }
        opened
    }

    /// Open an app in a tab of its own, in front.
    pub(crate) fn open_app_tab(&mut self, frond: Frond) -> bool {
        let mut tab = Tab::app(frond, self.app_wake.clone());
        tab.home = self.current_workspace();
        self.record_jump();
        self.tabs_mut().push(tab);
        // Pushing changes every tab's width: the strip is measured again
        // before anything is pointed at, as it is for every other kind of tab.
        self.slides_mut().clear();
        self.mark_tab_widths_stale();
        self.size_visible_groups();
        self.ensure_tab_visible(self.tabs().active());
        true
    }

    /// Where the tab in front of each pane of the window is drawn.
    fn pane_places(&self) -> Vec<(panes::PanePath, Rect)> {
        let content = self.content();
        self.panes
            .leaf_rects(content)
            .into_iter()
            .map(|(path, rect)| (path, panes::PaneTree::view_rect_in(content, rect)))
            .collect()
    }

    /// Every app that is on screen, the focused pane's first.
    pub(super) fn shown_apps(&self) -> Vec<&FrondPane> {
        let focused = self.panes.focused_path();
        let mut shown: Vec<_> = self
            .panes
            .iter_groups()
            .filter_map(|(path, group)| match &group.tabs().active_tab().view {
                TabView::App(pane) => Some((path != *focused, pane.as_ref())),
                _ => None,
            })
            .collect();
        shown.sort_by_key(|(behind, _)| *behind);
        shown.into_iter().map(|(_, pane)| pane).collect()
    }

    /// Call `visit` with every app in a tab, in front or not.
    pub(super) fn each_app_mut(
        &mut self,
        mut visit: impl FnMut(u64, &mut FrondPane) -> bool,
    ) -> bool {
        self.each_tab_mut(|tab| match &mut tab.view {
            TabView::App(pane) => visit(tab.id, pane),
            _ => false,
        })
    }

    /// **Tell each app whether it is on screen, and give the ones that are
    /// what is new.** Every maintenance pass, before the tabs in front are
    /// maintained.
    ///
    /// What is new is known by a count ([`Self::app_feed`]) that every push
    /// from the shell moves, so a pass with nothing new costs a comparison
    /// per app and copies nothing.
    pub(super) fn feed_apps(&mut self, now: Instant) -> bool {
        let mut changed = !self.deferred_apps.is_empty() && self.open_deferred_apps();
        let places = self.pane_places();
        let feed = self.app_feed;
        let Self {
            panes,
            pane_context,
            entries,
            trashed_documents,
            tag_table,
            list_table,
            store_trouble,
            accessibility_window,
            ..
        } = self;
        for (path, group) in panes.iter_groups_mut() {
            let active = group.active();
            let place = places
                .iter()
                .find(|(at, _)| *at == path)
                .map(|(_, rect)| *rect);
            for (index, tab) in group.tabs_mut().iter_mut().enumerate() {
                let TabView::App(pane) = &mut tab.view else {
                    continue;
                };
                let shown = index == active && place.is_some();
                changed |= pane.give_way();
                pane.set_shown(shown, now);
                let (Some(place), true) = (place, shown) else {
                    continue;
                };
                pane.set_origin(place.x, place.y);
                pane.seat_window(*accessibility_window);
                if pane.fed() == feed {
                    continue;
                }
                pane.set_fed(feed);
                let Some((profiles, profile, workspaces, workspace)) = pane_context else {
                    continue;
                };
                changed |= View::set_pane_context(
                    pane.as_mut(),
                    profiles.clone(),
                    *profile,
                    workspaces.clone(),
                    *workspace,
                );
                changed |=
                    View::set_entries(pane.as_mut(), entries.clone().unwrap_or_default(), None);
                changed |=
                    View::set_trashed(pane.as_mut(), trashed_documents.clone().unwrap_or_default());
                changed |= View::set_tag_table(pane.as_mut(), tag_table);
                changed |= View::set_list_table(pane.as_mut(), list_table);
                changed |= View::set_store_trouble(pane.as_mut(), store_trouble.clone());
            }
        }
        changed
    }

    /// What the apps ask of the shell, passed on.
    ///
    /// **A page an app closed is let go only if nothing else shows it.** In a
    /// window of its own an app is the only thing that holds its pages; here
    /// the same page may be open in the tab beside it.
    pub(super) fn drain_app_requests(&mut self) -> bool {
        let mut asked = Vec::new();
        self.each_app_mut(|_, pane| {
            while let Some(request) = View::take_pane_request(pane) {
                asked.push(request);
            }
            false
        });
        if asked.is_empty() {
            return false;
        }
        let held = self.shown_documents();
        for request in asked {
            match request {
                PaneRequest::CloseDocument(document) if held.contains(&document) => {}
                request => {
                    self.ask_pane(request);
                }
            }
        }
        true
    }

    // ------------------------------------------------------ a screen reader

    /// Every app on screen, each under a node of its own. Two of them side by
    /// side may be the same app over the same pages: the pane gives each of
    /// its parts a name that holds the tab it is in.
    pub(super) fn app_semantics(&self, cx: &Shell, scope: Scope) -> Vec<SemanticNode> {
        self.shown_apps()
            .into_iter()
            .flat_map(|pane| View::semantics(pane, cx.view, scope))
            .collect()
    }

    pub(super) fn revise_apps(&self, rev: &mut Revision) {
        for pane in self.shown_apps() {
            rev.u64(View::semantics_revision(pane));
        }
    }

    /// Do what a client asked of something in an app. Each app on screen is
    /// asked; only the one the name belongs to knows it.
    pub(super) fn app_accessibility_action(
        &mut self,
        ws: &mut WorkspaceDoc,
        target: Occurrence,
        action: accesskit::Action,
        data: Option<&accesskit::ActionData>,
    ) -> bool {
        for (_, group) in self.panes.iter_groups_mut() {
            if let TabView::App(pane) = &mut group.tabs_mut().active_mut().view
                && View::accessibility_action(pane.as_mut(), ws, target, action, data)
            {
                return true;
            }
        }
        false
    }

    // ------------------------------------------------------- the page it opens

    /// The page an app in front is waiting for. The focused pane's first.
    pub(super) fn app_document_request(&self) -> Option<ChildDocumentRequest> {
        self.shown_apps()
            .into_iter()
            .find_map(View::child_document_request)
    }

    /// The app in front that is waiting for `request`.
    fn app_waiting_for(&mut self, request: ChildDocumentRequest) -> Option<&mut FrondPane> {
        self.panes.iter_groups_mut().find_map(|(_, group)| {
            match &mut group.tabs_mut().active_mut().view {
                TabView::App(pane)
                    if View::child_document_request(pane.as_ref()) == Some(request) =>
                {
                    Some(pane.as_mut())
                }
                _ => None,
            }
        })
    }

    pub(super) fn accept_app_document(
        &mut self,
        request: ChildDocumentRequest,
        doc: &WorkspaceDoc,
    ) -> Option<bool> {
        let pane = self.app_waiting_for(request)?;
        Some(View::accept_child_document(pane, request, doc))
    }

    pub(super) fn land_app_document(
        &mut self,
        request: ChildDocumentRequest,
        doc: &WorkspaceDoc,
    ) -> Option<bool> {
        let before = self.shown_documents();
        let pane = self.app_waiting_for(request)?;
        let landed = View::child_document_loaded(pane, request, doc);
        if landed {
            self.active_document = Some(request.document);
        }
        // What the page took the place of, if that was the last of it.
        self.released(before);
        Some(landed)
    }

    pub(super) fn fail_app_document(&mut self, request: ChildDocumentRequest) -> bool {
        let Some(pane) = self.app_waiting_for(request) else {
            return false;
        };
        View::child_document_failed(pane, request);
        true
    }

    // ------------------------------------------------------------- its tasks

    /// The task commands the apps want run, queued with the window's own so
    /// each answer finds its way back to the tab that asked.
    pub(super) fn queue_app_task_commands(&mut self) {
        let mut wanted: Vec<(u64, TaskCommand)> = Vec::new();
        self.each_app_mut(|tab, pane| {
            wanted.extend(
                View::take_wants_task_commands(pane)
                    .into_iter()
                    .map(|command| (tab, command)),
            );
            false
        });
        for (tab, command) in wanted {
            // The app showed what it did itself; nothing is echoed for it.
            self.queue_task_command_landing(command, false, Some(super::Landing::Plain));
            if let Some(receipt) = self.pending_task_receipts.back_mut() {
                receipt.0 = Some(tab);
            }
        }
    }

    /// A task command was run. The app that asked hears that its own landed;
    /// the others that a task changed.
    pub(super) fn app_task_landed(&mut self, owner: Option<u64>, landed: &Landed) -> bool {
        self.each_app_mut(|tab, pane| {
            if owner == Some(tab) {
                View::task_command_landed(pane, landed)
            } else {
                View::task_command_observed(pane, landed)
            }
        })
    }

    /// A task command did not happen. Whether an app had asked for it.
    pub(super) fn app_task_failed(
        &mut self,
        owner: Option<u64>,
        command: &TaskCommand,
        error: &str,
        newest: bool,
    ) -> bool {
        let mut theirs = false;
        self.each_app_mut(|tab, pane| {
            if owner != Some(tab) {
                return false;
            }
            theirs = true;
            if newest {
                View::task_command_rejected(pane, command, error)
            } else {
                View::task_command_failed(pane, command, error)
            }
        });
        theirs
    }
}

#[cfg(test)]
mod tests;
