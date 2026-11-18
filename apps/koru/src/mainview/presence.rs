// SPDX-License-Identifier: MPL-2.0

//! The views a window publishes presence for: those whose arm has a view
//! adapter (`view_adapter.rs`). Embedded result/task editors and every other
//! view kind remain unsupported; no method is added to the shared View trait.
use super::{MainView, panes::PanePath, tab::Tab, view_adapter::PresenceArm};
use koru_core::DocumentId;
use koru_document::presence::Context;
use koru_workspace::{Workspace, presence::ViewDisposition};
use koru_workspace_host::routing::Blockers;

#[cfg(test)]
use super::tab::TabView;

#[cfg(test)]
mod tests;

fn disposition(tab: &Tab) -> ViewDisposition {
    if tab.draft.is_some() || tab.whats_new.is_some() {
        ViewDisposition::PrivateRecovery
    } else {
        match tab.view.presence_arm() {
            PresenceArm::Adapter => ViewDisposition::AcceptedDocument,
            PresenceArm::Away(_) => ViewDisposition::Unsupported,
        }
    }
}

/// Whether `tab` shows an accepted document through a view that takes part
/// in presence (a page or a canvas, not a draft or a recovery): what the
/// delivery mark is shown for, too.
pub(super) fn shows_accepted_document(tab: &Tab) -> bool {
    disposition(tab) == ViewDisposition::AcceptedDocument
}

impl MainView {
    fn presence_documents(&self) -> Vec<DocumentId> {
        // Do not reuse shown_documents(): that is release ownership and walks
        // hidden tabs too. Presence belongs only to active, actually shown
        // nonprivate leaves in this physical window.
        self.panes
            .leaf_rects(self.content())
            .into_iter()
            .filter(|(_, rect)| rect.w > 0.0 && rect.h > 0.0)
            .filter_map(|(path, _)| self.panes.group(&path).map(|group| group.active_tab()))
            .filter(|tab| disposition(tab) == ViewDisposition::AcceptedDocument)
            .filter_map(|tab| tab.document)
            .collect()
    }

    pub(super) fn refresh_presence(&mut self, workspace: &Workspace) {
        self.steer_presence(workspace);
        // A strip only where this window holds a positive presence join for
        // the leaf's document: a shared workspace whose presence is not up
        // (or a Store that does not offer it) reserves no empty space.
        self.presence_headers = if self.profile_wait_visible() {
            Default::default()
        } else {
            self.panes
                .leaf_rects(self.content())
                .into_iter()
                .filter(|(_, rect)| rect.w > 0.0 && rect.h > 0.0)
                .filter(|(path, _)| self.presence_context(workspace, path).is_some())
                .map(|(path, _)| path)
                .collect()
        };
    }

    fn presence_input_blocked(&self) -> bool {
        self.profile_wait_visible()
            || self.blockers() != Blockers::None
            || self.quick_switch.is_some()
    }

    fn steer_presence(&mut self, workspace: &Workspace) {
        let documents = if self.profile_wait_visible() {
            Vec::new()
        } else {
            self.presence_documents()
        };
        let blocked = self.presence_input_blocked();
        let tab = self
            .panes
            .group(self.panes.focused_path())
            .map(|group| group.active_tab());
        let Some(owner) = &mut self.presence else {
            return;
        };
        let _ = owner.reconcile(workspace, documents);
        let Some(tab) = tab else {
            owner.focus(0, None, None, None, ViewDisposition::Unsupported);
            return;
        };
        let disposition = if blocked {
            ViewDisposition::Unsupported
        } else {
            disposition(tab)
        };
        let scope = tab
            .document
            .and_then(|document| workspace.presence_scope_for_document(document));
        let actual = tab
            .document
            .and_then(|document| workspace.document(document));
        owner.focus(
            tab.id,
            tab.view.root(),
            scope,
            actual.map(|doc| doc.peer_id()),
            disposition,
        );
    }

    pub(super) fn presence_context(
        &self,
        workspace: &Workspace,
        path: &PanePath,
    ) -> Option<Context> {
        let tab = self.panes.group(path)?.active_tab();
        if disposition(tab) != ViewDisposition::AcceptedDocument {
            return None;
        }
        let scope = workspace.presence_scope_for_document(tab.document?)?;
        Context::from_window(self.presence.as_ref()?, scope)
    }

    /// A tab handed a context last frame and not this one keeps nothing: its
    /// snapshot and received peers go with the frame it stopped being shown.
    /// Walks the tabs only on a frame where some tab went stale.
    pub(super) fn withdraw_stale_presence(&mut self, fed: Vec<u64>) {
        if self.presence_fed.iter().any(|id| !fed.contains(id)) {
            let stale = std::mem::take(&mut self.presence_fed);
            for (_, group) in self.panes.iter_groups_mut() {
                for tab in group.iter_tabs_mut() {
                    if stale.contains(&tab.id)
                        && !fed.contains(&tab.id)
                        && let Some(adapter) = tab.view.presence_adapter_mut()
                    {
                        adapter.set_presence_context(None, false);
                    }
                }
            }
        }
        self.presence_fed = fed;
    }

    pub(super) fn capture_focused_presence(&mut self, workspace: &Workspace) {
        if self.presence_input_blocked() {
            if let Some(owner) = &mut self.presence {
                owner.clear_location();
            }
            return;
        }
        let Some(tab) = self
            .panes
            .group(self.panes.focused_path())
            .map(|group| group.active_tab())
        else {
            return;
        };
        let Some(owner) = &mut self.presence else {
            return;
        };
        if disposition(tab) != ViewDisposition::AcceptedDocument {
            owner.clear_location();
            return;
        }
        let Some(adapter) = tab.view.presence_adapter() else {
            owner.clear_location();
            return;
        };
        let Some(actual) = tab
            .document
            .and_then(|document| workspace.document(document))
        else {
            owner.clear_location();
            return;
        };
        let Some(capture) = adapter.presence_capture() else {
            owner.clear_location();
            return;
        };
        owner.capture(
            tab.id,
            workspace,
            actual,
            ViewDisposition::AcceptedDocument,
            capture.selection,
            capture.version,
            capture.place,
        );
    }
}
