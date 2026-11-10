// SPDX-License-Identifier: MPL-2.0

//! AccessKit runs cached from the already prepared plain-text layout. This
//! module has no font context and cannot trigger layout or read a file.

use accesskit::{Node, NodeId, Role, TextSelection, TreeId, TreeUpdate};
use koru_draw::{geometry::Rect, theme::Brush};
use koru_editor::accessibility::geometry;
use koru_workspace_host::accessibility::{Runs, Scope, TextBody};
use parley::{Layout, LayoutAccessibility, editing::Selection};

#[derive(Default)]
pub(super) struct TextAccess {
    access: LayoutAccessibility,
    shaped: Option<(NodeId, u64)>,
    minted: u64,
    local_runs: Vec<(NodeId, Node)>,
    published: Option<(NodeId, u64, (f32, f32), Rect)>,
}

impl TextAccess {
    /// Call when the pane leaves the published tree (including a modal).
    pub fn forget_published(&mut self) {
        self.published = None;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn project(
        &mut self,
        base: NodeId,
        revision: u64,
        text: &str,
        layout: &Layout<Brush>,
        selection: Selection,
        origin: (f32, f32),
        viewport: Rect,
        focused: bool,
        scope: Scope,
    ) -> TextBody {
        if self.shaped != Some((base, revision)) {
            if self.shaped.is_some_and(|(old, _)| old != base) {
                self.access = LayoutAccessibility::default();
                self.minted = 0;
            }
            let mut update = TreeUpdate {
                nodes: Vec::new(),
                tree: None,
                tree_id: TreeId::ROOT,
                focus: base,
            };
            let mut parent = Node::new(Role::MultilineTextInput);
            let minted = &mut self.minted;
            self.access.build_nodes(
                text,
                layout,
                &mut update,
                &mut parent,
                || {
                    *minted += 1;
                    // Same per-owner namespace scheme as native document runs.
                    let id = base.0 ^ minted.wrapping_mul(0x9E37_79B9_7F4A_7C15);
                    NodeId(if id == 0 { 1 } else { id })
                },
                0.0,
                0.0,
                |_node: &mut Node, _style: &parley::Style<Brush>| {},
            );
            self.local_runs = update.nodes;
            self.shaped = Some((base, revision));
        }
        let stamp = (base, revision, origin, viewport);
        let runs = if scope == Scope::Delta && self.published == Some(stamp) {
            Runs::Retained(self.local_runs.iter().map(|(id, _)| *id).collect())
        } else {
            let mut runs = self.local_runs.clone();
            geometry::translate(&mut runs, origin.0, origin.1);
            // Preserve complete text and reading order; do not advertise
            // offscreen glyph rectangles as places a client can hit-test.
            for (_, node) in &mut runs {
                if node.bounds().is_some_and(|r| {
                    r.y1 < f64::from(viewport.y) || r.y0 > f64::from(viewport.y + viewport.h)
                }) {
                    node.clear_bounds();
                }
            }
            Runs::Published(runs)
        };
        self.published = Some(stamp);
        TextBody {
            runs,
            selection: focused
                .then(|| selection.to_access_selection(layout, &self.access))
                .flatten(),
            read_only: false,
        }
    }

    /// Reject a request against a stale layout rather than selecting different
    /// bytes after an edit. The owner then uses TextArea's normal selection API.
    pub fn selection_bytes(
        &self,
        revision: u64,
        layout: &Layout<Brush>,
        selection: &TextSelection,
    ) -> Option<(usize, usize)> {
        if !self.shaped.is_some_and(|(_, current)| current == revision) {
            return None;
        }
        let selection = Selection::from_access_selection(selection, layout, &self.access)?;
        Some((selection.anchor().index(), selection.focus().index()))
    }
}
