// SPDX-License-Identifier: MPL-2.0

//! Follow only locally listed media, using the existing internal viewers.
use super::{LiftedViewer, MainView, PaneRequest, tab::TabView};
use crate::leaf::Leaf;
use koru_core::{DocumentId, NodeId};
use koru_workspace::{Workspace, presence::PresenceScope};
use koru_workspace_host::routing::{Blockers, ModalKind};

impl MainView {
    fn listed_preview(&self, document: DocumentId, file: bool) -> bool {
        !self.explore.resource_unavailable(document)
            && self.entries.as_ref().is_some_and(|entries| {
                entries.iter().any(|entry| {
                    entry.id == document
                        && entry.trashed_at.is_none()
                        && if file {
                            entry.kind == koru_core::explore::KIND_FILE
                        } else {
                            matches!(
                                entry.kind.as_str(),
                                koru_core::explore::KIND_DOCUMENT | koru_core::explore::KIND_NOTE
                            )
                        }
                })
            })
    }

    pub(super) fn shared_media_destination(
        &self,
        workspace: &Workspace,
    ) -> Option<(DocumentId, Option<NodeId>)> {
        if self.profile_wait_visible()
            || self.quick_switch.is_some()
            || self.blockers() != Blockers::Modal(ModalKind::MediaViewer)
        {
            return None;
        }
        match self.lifted_viewer()? {
            LiftedViewer::FileImage => {
                let file = self.file_images.file?;
                (self.listed_preview(file, true) && workspace.workspace_presence_scope().is_some())
                    .then_some((file, None))
            }
            LiftedViewer::Document(_) => {
                let tab = self.panes.focused().active_tab();
                if !super::presence::shows_accepted_document(tab) {
                    return None;
                }
                let document = tab.document?;
                workspace.presence_scope_for_document(document)?;
                let TabView::Leaf(Leaf::Document(view)) = &tab.view else {
                    return None;
                };
                Some((document, Some(view.diagram_viewer_node()?)))
            }
            _ => None,
        }
    }

    /// Cancel outstanding file decodes too, so a late completion cannot reopen
    /// a preview after the leader has left it.
    pub(super) fn close_follow_media(&mut self, document: DocumentId, node: Option<NodeId>) {
        if node.is_none() {
            self.file_images.pending = None;
            self.file_images.file = None;
            self.file_images.viewer = None;
            return;
        }
        for (_, group) in self.panes.iter_groups_mut() {
            for tab in group.iter_tabs_mut() {
                if tab.document == Some(document)
                    && let TabView::Leaf(Leaf::Document(view)) = &mut tab.view
                {
                    view.cancel_picture_viewer_request();
                    view.viewer_act(koru_ui::media_viewer::Action::Close);
                }
            }
        }
    }

    pub(super) fn apply_follow_media(
        &mut self,
        workspace: &Workspace,
        room: PresenceScope,
        document: DocumentId,
        node: Option<NodeId>,
    ) -> bool {
        if workspace
            .current()
            .is_none_or(|current| current.as_uuid() != room.workspace)
            || self
                .presence
                .as_ref()
                .and_then(|owner| owner.workspace_scope())
                != Some(room)
            || !self.listed_preview(document, node.is_none())
        {
            return false;
        }
        if node.is_none() {
            if self.file_images.file == Some(document) && self.file_images.viewer.is_some()
                || self.file_images.pending == Some((document, workspace.current()))
            {
                return true;
            }
            self.begin_file_image(document);
            self.ask_pane(PaneRequest::PreviewFile(document));
            return true;
        }
        let tab = self.panes.focused().active_tab();
        if tab.document != Some(document) {
            let now = std::time::Instant::now();
            let Some(follow) = self.follow.as_mut() else {
                return false;
            };
            if follow
                .opening
                .is_some_and(|(id, at)| id == document && now.duration_since(at).as_secs() < 5)
            {
                return true;
            }
            follow.opening = Some((document, now));
            return self.request_store_document_here(NodeId::from_uuid(document.as_uuid()), false);
        }
        let Some(node) = node else {
            return false;
        };
        let Some(doc) = workspace.document(document) else {
            return false;
        };
        let Ok(item) = doc.read(node) else {
            return false;
        };
        let TabView::Leaf(Leaf::Document(view)) = &mut self.tabs_mut().active_mut().view else {
            return false;
        };
        if view.diagram_viewer_node() == Some(node) {
            return true;
        }
        if item.kind == koru_core::node::Kind::Image {
            view.request_picture_viewer(node)
        } else {
            if view.open_diagram_viewer(node) {
                true
            } else if item.kind == koru_core::node::Kind::Code
                && item.meta.language.as_deref() == Some("mermaid")
            {
                use koru_editor::Editing;
                if view.view().wants_open_diagram != Some(node) {
                    view.reveal_centered(node);
                    view.view_mut().wants_open_diagram = Some(node);
                }
                true
            } else {
                false
            }
        }
    }
}

#[cfg(test)]
mod tests;

impl MainView {
    pub(super) fn shared_viewer(&self) -> Option<&koru_ui::media_viewer::MediaViewer> {
        match self.lifted_viewer()? {
            LiftedViewer::FileImage => self.file_images.viewer.as_ref(),
            LiftedViewer::Document(_) => match &self.panes.focused().active_tab().view {
                TabView::Leaf(Leaf::Document(view)) => view.diagram_viewer(),
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn shared_viewer_mut(&mut self) -> Option<&mut koru_ui::media_viewer::MediaViewer> {
        match self.lifted_viewer()? {
            LiftedViewer::FileImage => self.file_images.viewer.as_mut(),
            LiftedViewer::Document(_) => match &mut self.tabs_mut().active_mut().view {
                TabView::Leaf(Leaf::Document(view)) => view.diagram_viewer_mut(),
                _ => None,
            },
            _ => None,
        }
    }

    /// Only destinations authorized in this window can capture or resolve a
    /// workspace pointer. A private/modal surface never borrows one underneath.
    pub(super) fn surface_destination(&self) -> Option<koru_workspace::presence::View> {
        use koru_workspace::presence::View;
        let room = self.presence.as_ref()?.workspace_scope()?;
        if self.current_workspace()?.as_uuid() != room.workspace
            || self.profile_wait_visible()
            || self.quick_switch.is_some()
        {
            return None;
        }
        if self.blockers() == Blockers::Modal(ModalKind::MediaViewer) {
            return match self.lifted_viewer()? {
                LiftedViewer::FileImage => {
                    let document = self.file_images.file?;
                    self.listed_preview(document, true).then_some(View::Media {
                        document: document.as_uuid(),
                        node: None,
                    })
                }
                LiftedViewer::Document(_) => {
                    let tab = self.panes.focused().active_tab();
                    if !super::presence::shows_accepted_document(tab) {
                        return None;
                    }
                    tab.view.presence_adapter()?.presence_scope()?;
                    let TabView::Leaf(Leaf::Document(view)) = &tab.view else {
                        return None;
                    };
                    Some(View::Media {
                        document: tab.document?.as_uuid(),
                        node: Some(view.diagram_viewer_node()?.as_uuid()),
                    })
                }
                _ => None,
            };
        }
        if self.presence_input_blocked() {
            return None;
        }
        match self.focused_task_target(self.current_workspace())? {
            crate::panes::explore::rail::RailTarget::List(list) => Some(View::TaskList {
                list: list.as_uuid(),
            }),
            crate::panes::explore::rail::RailTarget::Bucket(bucket) => Some(View::TaskBucket {
                bucket: super::presence::wire_task_bucket(bucket),
            }),
            _ => None,
        }
    }

    pub(super) fn capture_surface_viewport(&mut self) -> bool {
        use koru_workspace::presence::{SurfaceViewport, View};
        let viewport = match self.surface_destination() {
            Some(View::Media { .. }) => self.shared_viewer().map(|viewer| {
                let (x, y, zoom) = viewer.shared_camera();
                SurfaceViewport::Media {
                    x: (x * 1_000_000.).round() as i32,
                    y: (y * 1_000_000.).round() as i32,
                    zoom: (zoom * 1000.).round().max(1.) as u32,
                }
            }),
            Some(View::TaskList { .. } | View::TaskBucket { .. }) => {
                match &self.panes.focused().active_tab().view {
                    TabView::Tasks(tasks) => Some(tasks.presence_viewport()),
                    _ => None,
                }
            }
            _ => None,
        };
        let caret = if matches!(
            self.surface_destination(),
            Some(View::TaskList { .. } | View::TaskBucket { .. })
        ) {
            match &mut self.tabs_mut().active_mut().view {
                TabView::Tasks(tasks) => tasks.task_caret(),
                _ => None,
            }
        } else {
            None
        };
        if let Some(owner) = &mut self.presence {
            owner.set_task_caret(caret);
            owner.set_surface_viewport(viewport);
        }
        viewport.is_some()
    }

    pub(super) fn apply_surface_follow(
        &mut self,
        destination: koru_workspace::presence::View,
        viewport: Option<koru_workspace::presence::SurfaceViewport>,
        pointer: Option<koru_workspace::presence::Pointer>,
    ) {
        use koru_workspace::presence::{SurfaceViewport, View};
        if self.surface_destination() != Some(destination) {
            return;
        }
        let tab = self.panes.focused().active_tab().id;
        let changed = self
            .follow
            .as_ref()
            .is_some_and(|follow| follow.surface_applied != Some((tab, destination, viewport)));
        match destination {
            View::Media { .. } => {
                if let (Some(viewer), Some(SurfaceViewport::Media { x, y, zoom })) =
                    (self.shared_viewer_mut(), viewport)
                {
                    // Reapply after a local resize too; camera math is cheap and
                    // touches no editor layout or saved document.
                    viewer.follow_camera(
                        x as f32 / 1_000_000.,
                        y as f32 / 1_000_000.,
                        zoom as f64 / 1000.,
                    );
                } else {
                    return;
                }
            }
            View::TaskList { .. } | View::TaskBucket { .. } => {
                if let TabView::Tasks(tasks) = &mut self.tabs_mut().active_mut().view {
                    if changed {
                        if let Some(viewport) = viewport {
                            if !tasks.follow_viewport(viewport) {
                                return;
                            }
                        }
                    }
                    if let Some(pointer) = pointer {
                        tasks.reveal_presence_pointer(pointer);
                    }
                }
            }
            _ => return,
        }
        if let Some(follow) = self.follow.as_mut() {
            follow.surface_applied = Some((tab, destination, viewport));
        }
    }
}
