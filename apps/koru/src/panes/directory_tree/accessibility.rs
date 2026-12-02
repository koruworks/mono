// SPDX-License-Identifier: MPL-2.0

//! Semantic projection of the same prepared rows and actions as the pointer.
use super::*;
use crate::panes::explore::accessibility::Context;
use accesskit::{Action as A11yAction, Role};
use koru_workspace_host::accessibility::{
    ControlPart, ObjectKey, Occurrence, Revision, SemanticNode,
};

const SURFACE: &str = "directory-tree";
const ROW: &str = "directory-row";
const ADD: ControlPart = ControlPart::new("add");

impl Tree {
    pub(crate) fn is_accessibility_target(&self, target: Occurrence) -> bool {
        self.enabled && self.index_of(target).is_some()
    }
    fn occurrence(&self, cx: &Context, index: usize) -> Option<Occurrence> {
        if index == 0 {
            Some(Occurrence::surface(cx.window, cx.view, SURFACE, ADD))
        } else {
            self.ids
                .get(index - 1)
                .map(|id| Occurrence::instance(cx.window, cx.view, ROW, *id, ControlPart::ROOT))
        }
    }
    fn index_of(&self, target: Occurrence) -> Option<usize> {
        match target.object {
            ObjectKey::Surface(SURFACE) if target.part == ADD => Some(0),
            ObjectKey::Instance { kind: ROW, id } if target.part == ControlPart::ROOT => self
                .ids
                .iter()
                .position(|row| *row == id)
                .map(|index| index + 1),
            _ => None,
        }
    }
    pub(crate) fn semantics(&self, cx: &Context, band: Rect) -> SemanticNode {
        let mut children = Vec::with_capacity(self.rows.len() + 1);
        let add = SemanticNode::new(self.occurrence(cx, 0).unwrap(), Role::Button)
            .with_label(koru_i18n::t(cx.lang, koru_i18n::Key::DirectoryAddFolder))
            .with_bounds(self.row_rect(band, 0))
            .with_actions([A11yAction::Click, A11yAction::Focus])
            .disabled(!self.available);
        children.push(if self.available {
            add
        } else {
            add.with_description(koru_i18n::t(cx.lang, koru_i18n::Key::DirectoryUnavailable))
        });
        for (index, row) in self.rows.iter().enumerate() {
            let Some(occurrence) = self.occurrence(cx, index + 1) else {
                continue;
            };
            let mut node = SemanticNode::new(occurrence, Role::TreeItem)
                .with_label(&row.name)
                .with_bounds(self.row_rect(band, index + 1))
                .with_level(row.depth + 1)
                .with_position(index)
                .with_actions([A11yAction::Focus, A11yAction::ScrollIntoView]);
            if self.action(index + 1).is_some() {
                node = node.with_action(A11yAction::Click);
            }
            if row.depth == 0 || (self.can_mutate && row.available) {
                node = node.with_action(A11yAction::ShowContextMenu);
            }
            if row.available && row.kind == DirectoryEntryKind::Directory {
                // See Explore's native tree: expanded/selected flags remove the
                // Windows Invoke pattern, so publish the working fold action.
                node = node.with_action(if row.expanded {
                    A11yAction::Collapse
                } else {
                    A11yAction::Expand
                });
            }
            if !row.available {
                node = node
                    .with_description(koru_i18n::t(cx.lang, koru_i18n::Key::DirectoryUnavailable));
            }
            children.push(node);
        }
        SemanticNode::new(
            Occurrence::surface(cx.window, cx.view, SURFACE, ControlPart::ROOT),
            Role::Tree,
        )
        .with_label(koru_i18n::t(cx.lang, koru_i18n::Key::DirectoryRootsTitle))
        .with_bounds(band)
        .with_children(children)
    }
    pub(crate) fn accessible_focus(&self, cx: &Context) -> Option<Occurrence> {
        self.focused
            .then(|| self.occurrence(cx, self.list.selected))
            .flatten()
    }
    pub(crate) fn revise(&self, rev: &mut Revision) {
        rev.bool(self.enabled)
            .bool(self.can_mutate)
            .bool(self.available)
            .bool(self.focused)
            .u64(self.list.selected as u64)
            .u64(self.rows.len() as u64);
        for (row, id) in self.rows.iter().zip(&self.ids) {
            rev.u64(*id)
                .str(&row.name)
                .u64(row.depth as u64)
                .bool(row.available)
                .bool(row.expanded)
                .byte(match row.kind {
                    DirectoryEntryKind::Directory => 0,
                    DirectoryEntryKind::File => 1,
                    DirectoryEntryKind::Link => 2,
                });
        }
    }
    pub(crate) fn accessibility_action(
        &mut self,
        target: Occurrence,
        action: A11yAction,
        band: Rect,
    ) -> Option<Option<Action>> {
        if !self.enabled {
            return None;
        }
        let index = self.index_of(target)?;
        self.list.selected = index;
        self.list
            .ensure_visible(self.rows.len() + 1, (band.h - self.list.row_height).max(0.));
        match action {
            A11yAction::ShowContextMenu => {
                self.focused = true;
                self.root_menu(band).map(Some)
            }
            A11yAction::ScrollIntoView => Some(None),
            A11yAction::Focus => {
                self.focused = true;
                Some(None)
            }
            A11yAction::Click => {
                self.focused = true;
                Some(self.action(index))
            }
            A11yAction::Expand | A11yAction::Collapse => {
                let row = self.rows.get(index.checked_sub(1)?)?;
                if row.kind != DirectoryEntryKind::Directory
                    || !row.available
                    || row.expanded == (action == A11yAction::Expand)
                {
                    return None;
                }
                self.focused = true;
                self.key(
                    band,
                    &Key::Named(if action == A11yAction::Expand {
                        NamedKey::ArrowRight
                    } else {
                        NamedKey::ArrowLeft
                    }),
                )
            }
            _ => None,
        }
    }
}
