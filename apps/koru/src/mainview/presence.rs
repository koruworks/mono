// SPDX-License-Identifier: MPL-2.0

//! The views a window publishes presence for: those whose arm has a view
//! adapter (`view_adapter.rs`). Named task lists publish a workspace destination
//! without a document adapter. Embedded result/task editors remain unsupported;
//! no method is added to the shared View trait.
use super::{MainView, panes::PanePath, tab::Tab, view_adapter::PresenceArm};
use koru_core::DocumentId;
use koru_document::presence::Context;
use koru_workspace::{Workspace, presence::ViewDisposition};
use koru_workspace_host::routing::Blockers;

use super::tab::TabView;
use crate::panes::explore::rail::{Bucket, RailTarget};

#[cfg(test)]
mod tests;

pub(super) fn wire_task_bucket(bucket: Bucket) -> koru_workspace::presence::TaskBucket {
    use koru_workspace::presence::TaskBucket as Wire;
    match bucket {
        Bucket::Today => Wire::Today,
        Bucket::Next => Wire::Next,
        Bucket::Upcoming => Wire::Upcoming,
        Bucket::Later => Wire::Later,
        Bucket::Completed => Wire::Completed,
    }
}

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
        let context = self
            .presence
            .as_ref()
            .and_then(|owner| Context::from_window(owner, owner.workspace_scope()?))
            .filter(|_| !self.profile_wait_visible());
        if let Some(context) = &context {
            let mut joined: Vec<_> = context
                .peers()
                .iter()
                .map(|peer| peer.metadata().actor.profile.as_uuid().as_u128())
                .filter(|profile| !self.collaborator_styles.contains(*profile))
                .collect();
            joined.sort_unstable();
            joined.dedup();
            if !joined.is_empty() {
                let styles = std::sync::Arc::make_mut(&mut self.collaborator_styles);
                for profile in joined {
                    styles.join(profile);
                }
            }
        }
        let context = context.map(|context| context.with_styles(self.collaborator_styles.clone()));
        self.workspace_avatars.update(context.as_ref());
        // One window header, independent of the active document or view kind.
        self.presence_headers = if context.is_some() {
            self.panes
                .leaf_rects(self.content())
                .into_iter()
                .filter(|(_, rect)| rect.w > 0.0 && rect.h > 0.0)
                .take(1)
                .map(|(path, _)| path)
                .collect()
        } else {
            Vec::new()
        };
    }

    pub(super) fn presence_input_blocked(&self) -> bool {
        self.profile_wait_visible()
            || self.blockers() != Blockers::None
            || self.quick_switch.is_some()
    }

    /// Lists are workspace destinations, not document selection adapters.
    pub(super) fn focused_task_target(
        &self,
        current: Option<koru_core::WorkspaceId>,
    ) -> Option<RailTarget> {
        let tab = self.panes.group(self.panes.focused_path())?.active_tab();
        if current.is_none()
            || tab.home_workspace() != current
            || tab.draft.is_some()
            || tab.whats_new.is_some()
        {
            return None;
        }
        let TabView::Tasks(tasks) = &tab.view else {
            return None;
        };
        let target = tasks.target();
        match target {
            RailTarget::List(list) => self
                .list_table
                .iter()
                .any(|node| node.entry.id == list)
                .then_some(target),
            RailTarget::Bucket(_) => Some(target),
            RailTarget::Reminders => None,
        }
    }

    /// Resolve the Manifest presence room for the workspace the focused tab
    /// actually belongs to, rather than always following `workspace.current()`.
    /// That way a tab retained from workspace B after switching the sidebar to
    /// workspace C keeps B's collaborator bubbles (and keeps this window online
    /// in B for peers editing that document), and a tab from a private
    /// workspace shows no shared bubbles.
    fn active_workspace_presence_scope(
        &self,
        workspace: &Workspace,
    ) -> Option<koru_workspace::presence::PresenceScope> {
        let tab = self
            .panes
            .group(self.panes.focused_path())
            .map(|group| group.active_tab());
        if let Some(tab) = tab {
            if let Some(document) = tab.document
                && disposition(tab) == ViewDisposition::AcceptedDocument
            {
                if let Some(doc_scope) = workspace.presence_scope_for_document(document) {
                    return workspace.workspace_presence_scope_for(
                        koru_core::WorkspaceId::from_uuid(doc_scope.workspace),
                    );
                }
                if let Some(home) = tab.home_workspace()
                    && workspace.current() != Some(home)
                {
                    return workspace.workspace_presence_scope_for(home);
                }
            } else if let Some(home) = tab.home_workspace()
                && workspace.current() != Some(home)
            {
                return workspace.workspace_presence_scope_for(home);
            }
        }
        workspace.workspace_presence_scope()
    }

    fn steer_presence(&mut self, workspace: &Workspace) {
        let documents = if self.profile_wait_visible() {
            Vec::new()
        } else {
            self.presence_documents()
        };
        let workspace_room = if self.profile_wait_visible() {
            None
        } else {
            self.active_workspace_presence_scope(workspace)
        };
        let media = self.shared_media_destination(workspace);
        let blocked = self.presence_input_blocked() && media.is_none();
        let task_target = (!blocked)
            .then(|| self.focused_task_target(workspace.current()))
            .flatten();
        let tab = self
            .panes
            .group(self.panes.focused_path())
            .map(|group| group.active_tab());
        let Some(owner) = &mut self.presence else {
            return;
        };
        let _ = owner.reconcile_with_workspace(workspace, workspace_room, documents);
        let Some(tab) = tab else {
            owner.focus(0, None, None, None, ViewDisposition::Unsupported);
            owner.set_navigator(None);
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
        if let Some((room, (document, node))) = owner.workspace_scope().zip(media) {
            owner.focus_media(
                tab.id,
                room,
                document.as_uuid(),
                node.map(|node| node.as_uuid()),
            );
        } else if let Some((room, target)) =
            task_target.and_then(|target| Some((owner.workspace_scope()?, target)))
        {
            match target {
                RailTarget::List(list) => owner.focus_task_list(tab.id, room, list.as_uuid()),
                RailTarget::Bucket(bucket) => {
                    owner.focus_task_bucket(tab.id, room, wire_task_bucket(bucket))
                }
                RailTarget::Reminders => unreachable!("personal reminders are not published"),
            }
        } else {
            owner.focus(
                tab.id,
                tab.view.root(),
                scope,
                actual.map(|doc| doc.peer_id()),
                disposition,
            );
        }
        owner.set_navigator(
            (!blocked && disposition != ViewDisposition::PrivateRecovery)
                .then(|| super::follow::wire_navigator(self.explore.navigator_mode())),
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
        Context::from_window(self.presence.as_ref()?, scope).map(|context| {
            context
                .with_window_pointers()
                .with_styles(self.collaborator_styles.clone())
        })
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
        if self.capture_surface_viewport() {
            return;
        }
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
