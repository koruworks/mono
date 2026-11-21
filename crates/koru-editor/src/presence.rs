// SPDX-License-Identifier: MPL-2.0

//! Read-only remote selection projection over an already prepared body.
//!
//! These are in-process presentation values, not a wire format or authority.
//! The host must supply only authenticated, currently readable participants;
//! names/color come from signed member appearance, never unsigned presence.
//! This module owns no transport, persistence, local cursor, undo or reflow.
use crate::{Body, dictation::Mapped, rowlayout};
use koru_core::{DocumentId, NodeId, StableTextRange, WorkspaceDoc, WorkspaceId};
use koru_draw::{geometry::Rect, pill::PillCache};
use std::{
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
};

mod layer;
mod pointer_anchor;
mod pointer_motion;
pub use pointer_anchor::{PointerAnchor, content_pointer_at, content_pointer_position};
pub use pointer_motion::PointerMotion;
#[cfg(test)]
mod tests;
pub use layer::{
    Layer, PeerPresentation, PointerBadge, draw_named_pointer, peer_color, pointer_position,
};

pub fn public_name(value: &str) -> String {
    let clean: String = value
        .chars()
        .map(|c| match c {
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200e}' | '\u{200f}' => {
                '\u{fffd}'
            }
            c if c.is_control() => '\u{fffd}',
            c => c,
        })
        .collect();
    format!("\u{2068}{clean}\u{2069}")
}

/// The local selection as this editor holds it, in its own terms: the host
/// converts it to whatever its transport carries. Byte offsets are the
/// editor's UTF-8 offsets into the row's text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorSelection {
    Text {
        anchor: (NodeId, usize),
        focus: (NodeId, usize),
    },
    Blocks {
        nodes: Vec<NodeId>,
        focus: Option<NodeId>,
    },
    /// A selection that names no position: composition in progress, or more
    /// blocks than the host's `block_limit`.
    Unavailable,
}

/// Snapshot only bounded local selection intent. Provisional composition is
/// not accepted document text and must never become a transmitted position.
/// `block_limit` is the host's bound on a block selection.
pub fn local_selection(body: &Body, block_limit: usize) -> EditorSelection {
    if body.composition().is_some() {
        return EditorSelection::Unavailable;
    }
    if let Some(blocks) = body.presence_block_selection(block_limit) {
        return blocks;
    }
    let Some(row) = body.focused() else {
        return EditorSelection::Blocks {
            nodes: Vec::new(),
            focus: None,
        };
    };
    if row.composition.is_some() {
        return EditorSelection::Unavailable;
    }
    if !text_visible(row) {
        return EditorSelection::Blocks {
            nodes: vec![row.id],
            focus: Some(row.id),
        };
    }
    EditorSelection::Text {
        anchor: (row.id, row.selection.anchor().index().min(row.text.len())),
        focus: (row.id, row.selection.focus().index().min(row.text.len())),
    }
}

/// Where a view scrolled to `scroll` looks, in terms another window can
/// apply whatever its width: the first row reaching below the viewport's
/// top, and how far that top is below the row's top (negative in the space
/// a heading opens above itself). Read from rows already laid out, by a
/// binary search: no reflow, no walk of the document. `None` with no rows.
pub fn viewport_anchor(body: &Body, scroll: f32) -> Option<(NodeId, f32)> {
    let last = body.rows.len().checked_sub(1)?;
    let index = body
        .rows
        .partition_point(|row| row.y + row.height <= scroll)
        .min(last);
    let row = &body.rows[index];
    Some((row.id, scroll - row.y))
}

/// The scroll that puts the top of `node`'s row `offset` above the
/// viewport's top, or `None` while this body has no row for it (not loaded,
/// deleted, or a node of another document). The caller clamps it.
pub fn anchor_scroll(body: &Body, node: NodeId, offset: f32) -> Option<f32> {
    let row = body.rows.get(*body.presence_rows.get(&node)?)?;
    (row.id == node).then_some(row.y + offset)
}

/// The mouse pointer at `x` in the content column and `doc_y` in document
/// space, as another window can place it: the row under it, `x` past that
/// row's text start and `y` below its top. Blank space below the document
/// remains relative to its last row; an empty body has no anchor.
pub fn pointer_anchor(body: &Body, x: f32, doc_y: f32) -> Option<(NodeId, f32, f32)> {
    let index = body.rows.partition_point(|row| row.y + row.height < doc_y);
    let row = body.rows.get(index).or_else(|| body.rows.last())?;
    Some((row.id, x - row.text_x(), doc_y - row.y))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DocumentScope {
    pub workspace: WorkspaceId,
    pub document: DocumentId,
}

/// Text endpoints may cross rows and preserve direction. Block selection is
/// separate because the existing editor also supports non-adjacent blocks.
#[derive(Clone, Debug)]
pub enum RemoteSelection {
    Text(StableTextRange),
    Blocks {
        nodes: Vec<NodeId>,
        focus: Option<NodeId>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextPoint {
    pub node: NodeId,
    pub row: usize,
    pub byte: usize,
    shaped: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedSelection {
    Text {
        anchor: TextPoint,
        focus: TextPoint,
    },
    Blocks {
        nodes: HashSet<NodeId>,
        focus: Option<(NodeId, usize)>,
    },
}
#[derive(Clone, Debug)]
pub struct Projection {
    scope: DocumentScope,
    // Exact cached-source stamp, not a comparison between independently
    // encoded causal states. BodyIndex::resolve compares those semantically.
    version: Vec<u8>,
    selection: ResolvedSelection,
}
impl Projection {
    pub fn selection(&self) -> &ResolvedSelection {
        &self.selection
    }
}

/// Rebuilt with the body's structural projection, not on remote motion or a
/// frame. A stale row index fails closed until the host refreshes this map.
pub struct BodyIndex {
    scope: DocumentScope,
    rows: Rc<HashMap<NodeId, usize>>,
}
impl BodyIndex {
    pub fn new(scope: DocumentScope, body: &Body) -> Self {
        Self {
            scope,
            rows: body.presence_rows.clone(),
        }
    }
    pub fn resolve(
        &self,
        scope: DocumentScope,
        doc: &WorkspaceDoc,
        body: &Body,
        selection: &RemoteSelection,
    ) -> Option<Projection> {
        if scope != self.scope
            || doc.id() != Some(scope.workspace)
            || doc.own_document_id() != Some(scope.document)
            || !body
                .synced_version
                .as_deref()
                .is_some_and(|version| doc.matches_version(version))
        {
            return None;
        }
        let point = |position: &koru_core::StableTextPosition| {
            let node = position.node();
            let row = *self.rows.get(&node)?;
            let paragraph = body.rows.get(row)?;
            if paragraph.id != node || !text_visible(paragraph) {
                return None;
            }
            let byte = doc.resolve_text_position(position).ok()?;
            if byte > paragraph.text.len() || !paragraph.text.is_char_boundary(byte) {
                return None;
            }
            Some(TextPoint {
                node,
                row,
                byte,
                shaped: paragraph.shaped,
            })
        };
        let selection = match selection {
            RemoteSelection::Text(range) => ResolvedSelection::Text {
                anchor: point(&range.anchor)?,
                focus: point(&range.focus)?,
            },
            RemoteSelection::Blocks { nodes, focus } => {
                let mut selected = HashSet::with_capacity(nodes.len());
                for node in nodes {
                    let row = *self.rows.get(node)?;
                    if body.rows.get(row)?.id != *node {
                        return None;
                    }
                    selected.insert(*node);
                }
                let focus = match focus {
                    Some(node) => {
                        let row = *self.rows.get(node)?;
                        if body.rows.get(row)?.id != *node {
                            return None;
                        }
                        Some((*node, row))
                    }
                    None => None,
                };
                ResolvedSelection::Blocks {
                    nodes: selected,
                    focus,
                }
            }
        };
        Some(Projection {
            scope,
            version: body.synced_version.as_ref()?.clone(),
            selection,
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Geometry {
    pub selection: Vec<Rect>,
    /// Picture bounds use the same selection furniture as the local picture.
    pub pictures: Vec<Rect>,
    /// Diagram frames use the same panel border as a local selection.
    pub diagrams: Vec<Rect>,
    pub caret: Option<Rect>,
    pub label_anchor: Option<Rect>,
}

/// Read cached layouts for visible rows only. In particular, do not temporarily
/// replace Paragraph::selection to borrow the local selection drawing path.
pub fn geometry(
    scope: DocumentScope,
    body: &Body,
    pills: &PillCache,
    projection: &Projection,
    visible: Range<usize>,
    scroll: f32,
    width: f32,
) -> Geometry {
    let mut geometry = Geometry::default();
    if projection.scope != scope || body.synced_version.as_ref() != Some(&projection.version) {
        return geometry;
    }
    let selection = &projection.selection;
    let range = visible.start.min(body.rows.len())..visible.end.min(body.rows.len());
    let directed = match selection {
        ResolvedSelection::Text { anchor, focus } => {
            if body
                .rows
                .get(anchor.row)
                .is_none_or(|r| r.id != anchor.node || r.shaped != anchor.shaped)
                || body
                    .rows
                    .get(focus.row)
                    .is_none_or(|r| r.id != focus.node || r.shaped != focus.shaped)
            {
                return geometry;
            }
            Some(if (anchor.row, anchor.byte) <= (focus.row, focus.byte) {
                (*anchor, *focus)
            } else {
                (*focus, *anchor)
            })
        }
        _ => None,
    };
    for i in range {
        let row = &body.rows[i];
        if row.dirty || row.shaped == 0 {
            continue;
        }
        let ox = row.text_x();
        let oy = row.y - scroll;
        if let ResolvedSelection::Blocks { nodes, focus } = selection {
            let diagram = row
                .diagram
                .as_ref()
                .is_some_and(|state| state.shows_picture());
            let bounds = if diagram {
                rowlayout::code_panel_rect(row, width, oy)
            } else if let Some(image) = &row.image {
                let (x, w, h) = rowlayout::image_display_box(image, row.align, width);
                Rect::new(x, oy, w, h)
            } else {
                Rect::new(ox, oy, (width - ox).max(0.), row.height)
            };
            if nodes.contains(&row.id) {
                if diagram {
                    geometry.diagrams.push(bounds);
                } else if row.image.is_some() {
                    geometry.pictures.push(bounds);
                } else {
                    geometry.selection.push(bounds);
                }
            }
            if focus.is_some_and(|(node, index)| node == row.id && index == i) {
                geometry.label_anchor = Some(bounds);
            }
            continue;
        }
        let Some((start, end)) = directed else {
            continue;
        };
        if i < start.row || i > end.row || !text_visible(row) {
            continue;
        }
        let begin = if i == start.row { start.byte } else { 0 };
        let end = if i == end.row {
            end.byte
        } else {
            row.text.len()
        };
        if begin > end
            || end > row.text.len()
            || !row.text.is_char_boundary(begin)
            || !row.text.is_char_boundary(end)
        {
            continue;
        }
        let (Mapped::Authored(begin), Mapped::Authored(end)) =
            (row.layout_pos(begin), row.layout_pos(end))
        else {
            continue;
        };
        if begin != end {
            row.layout_selection(begin..end)
                .geometry_with(&row.layout, |bb, _| {
                    geometry.selection.push(Rect::new(
                        ox + bb.x0 as f32,
                        oy + bb.y0 as f32,
                        (bb.x1 - bb.x0) as f32,
                        (bb.y1 - bb.y0) as f32,
                    ));
                });
        }
        if let ResolvedSelection::Text { focus, .. } = selection
            && focus.row == i
        {
            let Mapped::Authored(at) = row.layout_pos(focus.byte) else {
                continue;
            };
            let bb = rowlayout::caret_geometry_mapped_at(
                row,
                pills,
                focus.byte,
                at,
                koru_draw::theme::caret_w(),
            );
            // Match the local caret's ink-based height and viewer preferences;
            // Parley's cursor box includes line spacing, not the painted bar.
            let (baseline, rise, descent) = koru_draw::text::TextEngine::line_ink(&row.layout, bb);
            let caret = koru_draw::theme::caret_rect(bb, baseline, rise, descent, ox, oy);
            geometry.caret = Some(Rect::new(
                caret.x0 as f32,
                caret.y0 as f32,
                caret.width() as f32,
                caret.height() as f32,
            ));
            geometry.label_anchor = geometry.caret;
        }
    }
    geometry
}

fn text_visible(row: &crate::Paragraph) -> bool {
    row.image.is_none()
        && row.kind != koru_core::Kind::Divider
        && !row
            .diagram
            .as_ref()
            .is_some_and(|state| state.shows_picture())
        && !(row.kind == koru_core::Kind::Table
            && !row.table_source_visible
            && row.table.as_ref().is_some_and(|table| table.grid.is_some()))
}

/// Name from signed member identity; color and visibility from local viewing
/// preferences and the current theme. Presence payloads never supply the name.
pub struct Appearance<'a> {
    /// Raw member name. NamedCaret sanitizes and isolates it once at paint time.
    pub public_name: &'a str,
    pub show_name: bool,
    pub caret: peniko::Color,
    pub selection: peniko::Color,
}

#[derive(Default)]
pub struct NamedCaret {
    cache: koru_draw::el::TextCache,
    measured: Option<(
        String,
        koru_draw::theme::TextStyle,
        koru_draw::theme::FontChoice,
        f32,
        parley::Layout<koru_draw::theme::Brush>,
    )>,
}
impl NamedCaret {
    /// Paint existing geometry only. Empty/expired projections paint nothing;
    /// the label cache never retains a last position or keeps a session alive.
    pub fn draw(
        &mut self,
        canvas: &mut vello::Scene,
        root: vello::kurbo::Affine,
        engine: &mut koru_draw::text::TextEngine,
        geometry: &Geometry,
        appearance: &Appearance<'_>,
        viewport: Rect,
    ) -> Option<Rect> {
        use koru_draw::{
            el::{FrameCx, col, text},
            scene,
            theme::{self, Profile, Radius, Space, roles},
        };
        use vello::peniko::Fill;
        if geometry.selection.is_empty()
            && geometry.pictures.is_empty()
            && geometry.caret.is_none()
            && geometry.label_anchor.is_none()
        {
            return None;
        }
        canvas.push_clip_layer(
            Fill::NonZero,
            root,
            &scene::rect(viewport.x, viewport.y, viewport.w, viewport.h),
        );
        for rect in &geometry.selection {
            canvas.fill(
                Fill::NonZero,
                root,
                appearance.selection,
                None,
                &scene::rect(rect.x, rect.y, rect.w, rect.h),
            );
        }
        for bounds in &geometry.pictures {
            crate::draw::image_selection_chrome(canvas, root, *bounds, appearance.caret);
        }
        for bounds in &geometry.diagrams {
            crate::draw::diagram_border(canvas, root, *bounds, appearance.caret);
        }
        if let Some(rect) = geometry.caret {
            canvas.fill(
                Fill::NonZero,
                root,
                appearance.caret,
                None,
                &scene::rect(rect.x, rect.y, rect.w, rect.h),
            );
        }
        let anchor = geometry
            .label_anchor
            .or(geometry.caret)
            .filter(|r| appearance.show_name && r.intersects(viewport));
        let result = anchor.map(|anchor| {
            let name = public_name(appearance.public_name);
            let style = theme::role::hint();
            let font = theme::ui_font();
            if self
                .measured
                .as_ref()
                .is_none_or(|(old, s, f, _, _)| *old != name || *s != style || *f != font)
            {
                let layout = engine.simple_layout(&name, style);
                let width = layout.width();
                self.measured = Some((name.clone(), style, font, width, layout));
            }
            let pad = Space::S1.px(Profile::Desktop);
            let width = (self.measured.as_ref().unwrap().3 + pad * 2.)
                .min(viewport.w)
                .max(1.);
            let tree = col("Remote caret name")
                .pad(Space::S1)
                .child(text(&name).role(roles::HINT).truncate());
            let measured = tree.layout(
                engine,
                &mut self.cache,
                Rect::new(0., 0., width, viewport.h),
                FrameCx::root(),
            );
            let height = measured
                .nodes
                .iter()
                .filter(|n| n.parent == Some(0))
                .map(|n| n.rect.y + n.rect.h)
                .fold(0f32, f32::max)
                + pad;
            let x = anchor.x.clamp(
                viewport.x,
                (viewport.x + viewport.w - width).max(viewport.x),
            );
            let y = if anchor.y - height >= viewport.y {
                anchor.y - height
            } else {
                (anchor.y + anchor.h).min((viewport.y + viewport.h - height).max(viewport.y))
            };
            let bounds = Rect::new(x, y, width, height);
            let frame = tree.layout(engine, &mut self.cache, bounds, FrameCx::root());
            let _scope = scene::floating_panel_scope(
                canvas,
                root,
                x,
                y,
                width,
                height,
                &scene::Panel {
                    fill: appearance.caret,
                    border: None,
                    elevation: scene::Elevation::Flat,
                    ..scene::Panel::popover(Radius::S.px(Profile::Desktop, width, height))
                },
            );
            let ink = peniko::Color::from_rgb8(255, 255, 255);
            let layout = &self.measured.as_ref().unwrap().4;
            frame.paint_host(&tree, canvas, root, |node, canvas, root| {
                if node.name == "Text" {
                    scene::draw_layout_first_line(
                        canvas,
                        root,
                        layout,
                        node.rect.x,
                        node.rect.y,
                        Some(ink),
                    );
                }
            });
            bounds
        });
        canvas.pop_layer();
        result
    }
}
