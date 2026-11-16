// SPDX-License-Identifier: MPL-2.0

//! Source-agnostic painting over the editor's existing prepared geometry.
//! The app's sealed received-snapshot adapter supplies these presentation
//! values; this layer admits no source and grants no transport authority.
use super::*;
use crate::ViewState;

#[cfg(test)]
mod tests;

pub struct PeerPresentation {
    pub key: [u8; 32],
    pub public_name: Option<String>,
    pub color: Option<String>,
    pub selection: Option<RemoteSelection>,
}

struct Peer {
    value: PeerPresentation,
    geometry: Geometry,
    caret: NamedCaret,
    dirty: bool,
    /// The peer's mouse pointer: a row's node, and a point past that row's
    /// text start and below its top. Placed at paint time from the rows'
    /// positions, so it never asks for layout.
    pointer: Option<(NodeId, f32, f32)>,
    pointer_label: NamedCaret,
}

/// What the cached geometry was projected against: the rows' positions (see
/// `ViewState::positioned`), the scroll offset and the viewport.
#[derive(Clone, Copy, PartialEq)]
struct Placed {
    positioned: u64,
    scroll: f32,
    viewport: (f32, f32),
}

#[derive(Default)]
pub struct Layer {
    scope: Option<DocumentScope>,
    peers: Vec<Peer>,
    placed: Option<Placed>,
    version: Option<Vec<u8>>,
    changed: bool,
    /// How many times projected geometry was recomputed. Frame tests read it
    /// the way they read `ViewState::reflows`: a settled frame adds nothing.
    refreshes: u64,
}
impl Layer {
    /// Keep only `keys` (the peers present now) in `scope`. `cap` is the
    /// host's bound on peers per document: above it the layer clears itself
    /// and answers `false`, so a flood can never grow renderer state.
    pub fn retain(&mut self, scope: DocumentScope, keys: &[[u8; 32]], cap: usize) -> bool {
        if keys.len() > cap {
            self.clear();
            return false;
        }
        if self.scope != Some(scope) {
            self.clear();
            self.scope = Some(scope);
            self.changed = true;
        }
        let keys: HashSet<_> = keys.iter().copied().collect();
        self.peers.retain(|peer| keys.contains(&peer.value.key));
        true
    }
    pub fn set_peer(&mut self, value: PeerPresentation, cap: usize) -> bool {
        if let Some(peer) = self
            .peers
            .iter_mut()
            .find(|peer| peer.value.key == value.key)
        {
            peer.value = value;
            peer.dirty = true;
        } else {
            if self.peers.len() >= cap {
                return false;
            }
            self.peers.push(Peer {
                value,
                geometry: Geometry::default(),
                caret: NamedCaret::default(),
                dirty: true,
                pointer: None,
                pointer_label: NamedCaret::default(),
            });
            self.peers.sort_unstable_by_key(|peer| peer.value.key);
        }
        true
    }
    pub fn set_appearance(&mut self, key: [u8; 32], name: Option<String>, color: Option<String>) {
        if let Some(peer) = self.peers.iter_mut().find(|peer| peer.value.key == key) {
            peer.value.public_name = name;
            peer.value.color = color;
        }
    }
    pub fn set_selection(&mut self, key: [u8; 32], selection: Option<RemoteSelection>) {
        if let Some(peer) = self.peers.iter_mut().find(|peer| peer.value.key == key) {
            peer.value.selection = selection;
            peer.dirty = true;
        }
    }
    /// A peer's mouse pointer, or `None` to take it away. Painting places it
    /// from rows already laid out; it neither reflows nor reprojects carets.
    pub fn set_pointer(&mut self, key: [u8; 32], pointer: Option<(NodeId, f32, f32)>) {
        if let Some(peer) = self.peers.iter_mut().find(|peer| peer.value.key == key) {
            peer.pointer = pointer;
        }
    }
    /// The projected geometry a peer painted with on the last frame, if any.
    /// Read-only: a host may use it to describe or follow a peer, never to
    /// move the local caret.
    pub fn geometry(&self, key: [u8; 32]) -> Option<&Geometry> {
        self.peers
            .iter()
            .find(|peer| peer.value.key == key)
            .map(|peer| &peer.geometry)
    }
    pub fn clear(&mut self) {
        self.scope = None;
        self.peers.clear();
        self.placed = None;
        self.version = None;
        self.changed = false;
    }

    /// This never prepares layout, mutates a local selection or invokes undo.
    /// A stationary peer is reprojected after existing body/layout changes;
    /// settled frames paint only cached geometry and name layouts. `unnamed`
    /// labels a peer whose signed appearance carries no public name: its
    /// caret still shows, under a host-supplied, translated placeholder.
    pub fn draw(
        &mut self,
        canvas: &mut vello::Scene,
        root: vello::kurbo::Affine,
        doc: &WorkspaceDoc,
        body: &Body,
        view: &mut ViewState,
        unnamed: &str,
    ) {
        let Some(scope) = self.scope else {
            return;
        };
        if doc.id() != Some(scope.workspace) || doc.own_document_id() != Some(scope.document) {
            return;
        }
        // An unprepared band (a clamped scroll, an exhausted shaping pass)
        // paints nothing rather than geometry from rows still moving.
        if view.prepared_layout.is_none() {
            return;
        }
        let placed = Placed {
            positioned: view.positioned,
            scroll: view.scroll,
            viewport: view.viewport,
        };
        let all = self.changed
            || self.placed != Some(placed)
            || self.version.as_ref() != body.synced_version.as_ref();
        if all || self.peers.iter().any(|peer| peer.dirty) {
            self.refresh(scope, doc, body, view, all);
            self.placed = Some(placed);
        }
        let clip = view.content_clip();
        let viewport = Rect::new(clip.x - view.content_x, clip.y, clip.w, clip.h);
        let root = root * vello::kurbo::Affine::translate((view.content_x as f64, 0.0));
        for peer in &mut self.peers {
            let name = peer.value.public_name.as_deref().unwrap_or(unnamed);
            let color = peer_color(peer.value.color.as_deref());
            peer.caret.draw(
                canvas,
                root,
                &mut view.engine,
                &peer.geometry,
                &Appearance {
                    public_name: name,
                    caret: color,
                    selection: color.multiply_alpha(0.18),
                },
                viewport,
            );
            if let Some(at) = peer
                .pointer
                .and_then(|pointer| pointer_point(body, view.scroll, pointer))
            {
                draw_named_pointer(
                    canvas,
                    root,
                    &mut view.engine,
                    &mut peer.pointer_label,
                    at,
                    name,
                    color,
                    viewport,
                );
            }
        }
    }

    /// How many peers carry a pointer (tests).
    pub fn pointers(&self) -> usize {
        self.peers
            .iter()
            .filter(|peer| peer.pointer.is_some())
            .count()
    }

    fn refresh(
        &mut self,
        scope: DocumentScope,
        doc: &WorkspaceDoc,
        body: &Body,
        view: &ViewState,
        all: bool,
    ) {
        self.refreshes += 1;
        let index = BodyIndex::new(scope, body);
        let visible = rowlayout::visible_range(body, view.scroll, view.content_viewport_h());
        let width = view.view_mode.effective_w(view.viewport.0);
        for peer in &mut self.peers {
            if !all && !peer.dirty {
                continue;
            }
            peer.geometry = peer
                .value
                .selection
                .as_ref()
                .and_then(|selection| index.resolve(scope, doc, body, selection))
                .map(|projection| {
                    geometry(
                        scope,
                        body,
                        &view.engine.pills,
                        &projection,
                        visible.clone(),
                        view.scroll,
                        width,
                    )
                })
                .unwrap_or_default();
            peer.dirty = false;
        }
        self.version = body.synced_version.clone();
        self.changed = false;
    }
}

/// The pointer's arrow, in logical pixels.
const POINTER_W: f32 = 10.0;
const POINTER_H: f32 = 15.0;

/// Where a peer's pointer is in the content column's space, from the rows'
/// current positions; `None` while its row is not laid out here.
fn pointer_point(body: &Body, scroll: f32, (node, x, y): (NodeId, f32, f32)) -> Option<(f32, f32)> {
    let row = body.rows.get(*body.presence_rows.get(&node)?)?;
    if row.id != node || row.dirty {
        return None;
    }
    Some((row.text_x() + x, row.y + y - scroll))
}

/// A member's color as the palette paints it: their workspace color token,
/// the chip ground for a token this palette does not know, the text color
/// when they have none.
pub fn peer_color(token: Option<&str>) -> peniko::Color {
    let palette = koru_draw::theme::p();
    match token {
        None => palette.text,
        Some(name) => palette
            .workspace_colors
            .iter()
            .find(|(token, _)| *token == name)
            .map_or(palette.chip_bg, |(_, color)| *color),
    }
}

/// **A member's mouse pointer**, tip at `at`, with their name beside it —
/// the page's pointer, for any view that places one (a canvas places it
/// from its own camera). Nothing is drawn unless `at` is inside `viewport`;
/// `label` keeps the name's layout between frames, so a settled pointer
/// lays out nothing.
#[allow(clippy::too_many_arguments)]
pub fn draw_named_pointer(
    canvas: &mut vello::Scene,
    root: vello::kurbo::Affine,
    engine: &mut koru_draw::text::TextEngine,
    label: &mut NamedCaret,
    at: (f32, f32),
    name: &str,
    color: peniko::Color,
    viewport: Rect,
) {
    if !viewport.contains(at.0, at.1) {
        return;
    }
    draw_pointer(canvas, root, at, color, koru_draw::theme::p().bg);
    label.draw(
        canvas,
        root,
        engine,
        &Geometry {
            label_anchor: Some(Rect::new(
                at.0 + POINTER_W,
                at.1 + POINTER_H * 2.0,
                1.0,
                1.0,
            )),
            ..Geometry::default()
        },
        &Appearance {
            public_name: name,
            caret: color,
            selection: color,
        },
        viewport,
    );
}

/// A plain arrow with its tip at `at`, in the member's color, outlined in the
/// page color so it reads over text and selection alike.
fn draw_pointer(
    canvas: &mut vello::Scene,
    root: vello::kurbo::Affine,
    (x, y): (f32, f32),
    color: peniko::Color,
    outline: peniko::Color,
) {
    use vello::kurbo::{BezPath, Stroke};
    use vello::peniko::Fill;
    let (x, y) = (f64::from(x), f64::from(y));
    let (w, h) = (f64::from(POINTER_W), f64::from(POINTER_H));
    let mut path = BezPath::new();
    path.move_to((x, y));
    path.line_to((x, y + h));
    path.line_to((x + w * 0.35, y + h * 0.72));
    path.line_to((x + w, y + h * 0.68));
    path.close_path();
    canvas.fill(Fill::NonZero, root, color, None, &path);
    canvas.stroke(&Stroke::new(1.0), root, outline, None, &path);
}
