// SPDX-License-Identifier: MPL-2.0

//! File-pane semantics over the same toolbar targets and prepared text layout
//! used by keyboard/pointer input. The shell supplies pane and tab identity.

use accesskit::{Action as AccessAction, ActionData, Role};
use koru_draw::geometry::Rect;
use koru_workspace_host::accessibility::{
    ControlPart, Occurrence, Scope, SemanticNode, ViewSlot, WindowSlot,
};

use super::{Action, FileStatus, NotepadView, label};

pub(crate) struct Context {
    pub window: WindowSlot,
    pub view: ViewSlot,
    pub tab: u64,
    pub pane: Rect,
    pub scope: Scope,
    pub active: bool,
}

impl Context {
    fn occurrence(&self, part: &'static str) -> Occurrence {
        Occurrence::instance(
            self.window,
            self.view,
            "directory-file",
            self.tab,
            ControlPart::new(part),
        )
    }
    fn bounds(&self, rect: Rect) -> Rect {
        Rect::new(self.pane.x + rect.x, self.pane.y + rect.y, rect.w, rect.h)
    }
}

impl Action {
    fn part(self) -> &'static str {
        match self {
            Self::Save => "save",
            Self::Reload => "reload",
            Self::SaveCopy => "save-copy",
            Self::OpenInApp => "open-in-app",
        }
    }
    fn label(self) -> &'static str {
        label(match self {
            Self::Save => koru_i18n::Key::DirectorySave,
            Self::Reload => koru_i18n::Key::DirectoryReload,
            Self::SaveCopy => koru_i18n::Key::DirectorySaveCopy,
            Self::OpenInApp => koru_i18n::Key::DirectoryOpenInApp,
        })
    }
}

impl NotepadView {
    /// A modal or tab switch removes its text children from the client's tree.
    /// The next publish must supply them even if their cached layout is valid.
    pub(crate) fn forget_accessibility(&self) {
        self.text_access.borrow_mut().forget_published();
    }

    pub(crate) fn semantics_at(&self, cx: &Context) -> SemanticNode {
        let mut children: Vec<_> = self
            .buttons
            .iter()
            .map(|(rect, action)| {
                SemanticNode::new(cx.occurrence(action.part()), Role::Button)
                    .with_label(action.label())
                    .with_bounds(cx.bounds(*rect))
                    .with_actions([AccessAction::Focus, AccessAction::Click])
                    .disabled(!self.enabled(*action))
            })
            .collect();
        if let Some(buffer) = &self.buffer {
            let occurrence = cx.occurrence("editor");
            let mut editor = SemanticNode::new(occurrence, Role::MultilineTextInput)
                .with_label(self.name())
                .with_bounds(cx.bounds(self.text_rect()))
                .with_action(AccessAction::Focus);
            if self.painted_revision == Some(self.layout_revision)
                && let Some((layout, text, selection)) = buffer.editor.prepared_text_layout()
            {
                let origin = buffer.editor.layout_origin(self.text_rect());
                editor = editor
                    .with_action(AccessAction::SetTextSelection)
                    .with_text(self.text_access.borrow_mut().project(
                        occurrence.node_id(),
                        self.layout_revision,
                        text,
                        layout,
                        selection,
                        (cx.pane.x + origin.0, cx.pane.y + origin.1),
                        cx.bounds(self.text_rect()),
                        cx.active && self.focused && self.focus_action.is_none(),
                        cx.scope,
                    ));
            } else {
                // A resize can be published before drawing prepares its new
                // width. Never cache old geometry under the new revision.
                self.text_access.borrow_mut().forget_published();
            }
            children.push(editor);
        }
        let key = match self.status {
            FileStatus::Loading => koru_i18n::Key::DirectoryLoading,
            FileStatus::Ready if self.is_saving() => koru_i18n::Key::DirectorySaving,
            FileStatus::Ready if self.is_dirty() => koru_i18n::Key::DirectoryUnsaved,
            FileStatus::Ready => koru_i18n::Key::DirectorySaved,
            FileStatus::ChangedOnDisk => koru_i18n::Key::DirectoryExternalChanged,
            FileStatus::Unavailable => koru_i18n::Key::DirectoryFileUnavailable,
            FileStatus::Unsupported => koru_i18n::Key::DirectoryUnsupported,
        };
        children
            .push(SemanticNode::new(cx.occurrence("status"), Role::Label).with_label(label(key)));
        if let Some(notice) = &self.notice {
            children.push(
                SemanticNode::new(cx.occurrence("notice"), Role::Alert)
                    .with_label(notice)
                    .announcing(accesskit::Live::Polite),
            );
        }
        if let Some(description) = self.recovery_label() {
            // Presentation-only path labels; actions keep the exact typed path.
            children.push(
                SemanticNode::new(cx.occurrence("recovery"), Role::Label).with_label(description),
            );
        }
        SemanticNode::new(cx.occurrence("root"), Role::Group)
            .with_label(self.name())
            .with_bounds(cx.pane)
            .with_children(children)
    }

    pub(crate) fn accessible_focus(&self, cx: &Context) -> Option<Occurrence> {
        if !cx.active || !self.focused {
            return None;
        }
        if let Some(action) = self.focus_action {
            return Some(cx.occurrence(action.part()));
        }
        self.buffer.as_ref().map(|_| cx.occurrence("editor"))
    }

    pub(crate) fn revise_accessibility(
        &self,
        rev: &mut koru_workspace_host::accessibility::Revision,
    ) {
        rev.u64(self.layout_revision)
            .u64(self.painted_revision.unwrap_or(u64::MAX))
            .str(&self.name)
            .f32(self.viewport.w)
            .f32(self.viewport.h)
            .f32(self.content_top)
            .bool(self.focused)
            .str(self.notice.as_deref().unwrap_or(""))
            .bool(self.is_dirty())
            .bool(self.is_saving())
            .u64(self.status as u64);
        rev.str(self.focus_action.map_or("editor", Action::part));
        rev.str(self.recovery_label().as_deref().unwrap_or(""));
        if let Some(buffer) = &self.buffer {
            let origin = buffer.editor.layout_origin(self.text_rect());
            rev.f32(origin.0).f32(origin.1);
            if let Some((_, _, selection)) = buffer.editor.prepared_text_layout() {
                rev.u64(selection.anchor().index() as u64)
                    .u64(selection.focus().index() as u64);
            }
        }
    }

    pub(crate) fn accessible_action(
        &mut self,
        cx: &Context,
        target: Occurrence,
        action: AccessAction,
        data: Option<&ActionData>,
    ) -> bool {
        if !cx.active {
            return false;
        }
        if target == cx.occurrence("editor") && self.buffer.is_some() {
            match action {
                AccessAction::Focus => {
                    self.focus_editor();
                    return true;
                }
                AccessAction::SetTextSelection => {
                    if self.painted_revision != Some(self.layout_revision) {
                        return false;
                    }
                    let Some(ActionData::SetTextSelection(selection)) = data else {
                        return false;
                    };
                    let buffer = self.buffer.as_mut().unwrap();
                    // A live composition owns its provisional range; settle it
                    // through normal input before accepting a different range.
                    if buffer.editor.is_composing() {
                        return false;
                    }
                    let Some((layout, _, _)) = buffer.editor.prepared_text_layout() else {
                        return false;
                    };
                    let Some((anchor, focus)) = self.text_access.borrow().selection_bytes(
                        self.layout_revision,
                        layout,
                        selection,
                    ) else {
                        return false;
                    };
                    let selected = buffer
                        .editor
                        .select_byte_range(&mut self.engine, anchor, focus);
                    if selected {
                        self.focus_action = None;
                    }
                    return selected;
                }
                _ => return false,
            }
        }
        for button in [
            Action::Save,
            Action::Reload,
            Action::SaveCopy,
            Action::OpenInApp,
        ] {
            if target == cx.occurrence(button.part()) && self.enabled(button) {
                match action {
                    AccessAction::Focus => self.focus_action = Some(button),
                    AccessAction::Click => self.action(button),
                    _ => return false,
                }
                return true;
            }
        }
        false
    }
}
