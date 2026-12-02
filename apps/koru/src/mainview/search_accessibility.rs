// SPDX-License-Identifier: MPL-2.0

use super::accessibility::Shell;
use super::*;
use accesskit::{Action, Role};
use koru_workspace_host::accessibility::{
    ControlPart, ObjectKey, Occurrence, Revision, SemanticNode,
};

const SURFACE: &str = "directory-search";
const ITEM: ControlPart = ControlPart::new("item");

#[cfg(test)]
mod tests;

impl MainView {
    pub(crate) fn local_search_semantics(&self, cx: &Shell) -> Option<SemanticNode> {
        let semantics = self.search.as_ref()?.directory_semantics()?;
        let origin = if self.search_only {
            (0., 0.)
        } else {
            let rect = self.search_bounds();
            (rect.x, rect.y)
        };
        let translated = |mut bounds: Rect| {
            bounds.x += origin.0;
            bounds.y += origin.1;
            bounds
        };
        let mut children = Vec::new();
        for row in &semantics.rows {
            let mut node = SemanticNode::new(cx.instance(SURFACE, row.id, ITEM), Role::ListItem)
                .with_label(&row.label)
                .with_bounds(translated(row.bounds));
            if row.enabled {
                node = node.with_actions([Action::Click, Action::Focus, Action::ScrollIntoView]);
            }
            children.push(node);
        }
        let refresh = &semantics.refresh;
        let mut button = SemanticNode::new(cx.instance(SURFACE, refresh.id, ITEM), Role::Button)
            .with_label(&refresh.label)
            .with_bounds(translated(refresh.bounds));
        if refresh.enabled {
            button = button.with_actions([Action::Click, Action::Focus, Action::ScrollIntoView]);
        }
        children.push(button);
        Some(
            SemanticNode::new(
                cx.instance(SURFACE, semantics.id, ControlPart::ROOT),
                Role::Dialog,
            )
            .with_label(semantics.title)
            .with_description(semantics.status)
            .with_children(children)
            .modal(),
        )
    }

    pub(crate) fn local_search_focus(&self, cx: &Shell) -> Option<Occurrence> {
        let semantics = self.search.as_ref()?.directory_semantics()?;
        Some(match semantics.focus {
            Some(id) => cx.instance(SURFACE, id, ITEM),
            None => cx.instance(SURFACE, semantics.id, ControlPart::ROOT),
        })
    }

    pub(crate) fn local_search_target(&self, target: Occurrence) -> bool {
        let ObjectKey::Instance { kind: SURFACE, id } = target.object else {
            return false;
        };
        let Some(semantics) = self
            .search
            .as_ref()
            .and_then(|search| search.directory_semantics())
        else {
            return false;
        };
        (target.part == ControlPart::ROOT && id == semantics.id)
            || (target.part == ITEM
                && (id == semantics.refresh.id || semantics.rows.iter().any(|row| row.id == id)))
    }

    pub(crate) fn local_search_action(&mut self, target: Occurrence, action: Action) -> bool {
        if !self.local_search_target(target) || target.part != ITEM {
            return false;
        }
        let ObjectKey::Instance { id, .. } = target.object else {
            return false;
        };
        let action = match action {
            Action::Click => koru_search_ui::DirectoryAction::Open,
            Action::Focus => koru_search_ui::DirectoryAction::Focus,
            Action::ScrollIntoView => koru_search_ui::DirectoryAction::ScrollIntoView,
            _ => return false,
        };
        let handled = self
            .search
            .as_mut()
            .is_some_and(|search| search.directory_accessibility_action(id, action));
        if handled {
            self.service_search_outputs();
        }
        handled
    }

    pub(crate) fn local_search_revision(&self, revision: &mut Revision) {
        if let Some(semantics) = self
            .search
            .as_ref()
            .and_then(|search| search.directory_semantics())
        {
            revision
                .u64(semantics.id)
                .u64(semantics.revision)
                .u64(semantics.focus.unwrap_or(0));
            revision.str(&semantics.status);
            for row in semantics.rows {
                revision
                    .u64(row.id)
                    .bool(row.enabled)
                    .bool(row.selected)
                    .f32(row.bounds.y);
            }
        }
    }
}
