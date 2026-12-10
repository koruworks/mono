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
    pub icon: Option<String>,
    pub show_name: bool,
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
    pointer_label: PointerBadge,
    pointer_motion: PointerMotion,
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
    caret_size: Option<(f32, f64)>,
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
                pointer_label: PointerBadge::default(),
                pointer_motion: PointerMotion::default(),
            });
            self.peers.sort_unstable_by_key(|peer| peer.value.key);
        }
        true
    }
    pub fn set_appearance(
        &mut self,
        key: [u8; 32],
        name: Option<String>,
        icon: Option<String>,
        color: Option<String>,
        show_name: bool,
    ) {
        if let Some(peer) = self.peers.iter_mut().find(|peer| peer.value.key == key) {
            peer.value.public_name = name;
            peer.value.icon = icon;
            peer.value.show_name = show_name;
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
            if pointer.is_none() {
                peer.pointer_motion.clear();
            }
        }
    }
    pub fn animating(&self) -> bool {
        self.peers
            .iter()
            .any(|peer| peer.pointer_motion.animating())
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
        self.caret_size = None;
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
        // An unprepared band (a clamped scroll, an exhausted shaping pass)
        // paints nothing rather than geometry from rows still moving. Hidden
        // pointers must not keep requesting frames either.
        if doc.id() != Some(scope.workspace)
            || doc.own_document_id() != Some(scope.document)
            || view.prepared_layout.is_none()
        {
            for peer in &mut self.peers {
                peer.pointer_motion.clear();
            }
            return;
        }
        let placed = Placed {
            positioned: view.positioned,
            scroll: view.scroll,
            viewport: view.viewport,
        };
        let moved_view = self.placed != Some(placed);
        let now = std::time::Instant::now();
        let caret_size = (
            koru_draw::theme::caret_w(),
            koru_draw::theme::caret_height().scale(),
        );
        let all = self.changed
            || self.caret_size != Some(caret_size)
            || self.placed != Some(placed)
            || self.version.as_ref() != body.synced_version.as_ref();
        if all || self.peers.iter().any(|peer| peer.dirty) {
            self.refresh(scope, doc, body, view, all);
            self.placed = Some(placed);
            self.caret_size = Some(caret_size);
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
                    show_name: peer.value.show_name,
                    caret: color,
                    selection: color.multiply_alpha(0.18),
                },
                viewport,
            );
            let target = peer
                .pointer
                .and_then(|pointer| pointer_point(body, view.scroll, pointer));
            if let Some(at) =
                peer.pointer_motion
                    .update(target, now, moved_view || view.reduced_motion)
            {
                draw_named_pointer(
                    canvas,
                    root,
                    &mut view.engine,
                    &mut peer.pointer_label,
                    at,
                    peer.value.icon.as_deref(),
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

/// Where a peer's pointer is in the content column's space, from the rows'
/// current positions; `None` while its row is not laid out here.
fn pointer_point(body: &Body, scroll: f32, (node, x, y): (NodeId, f32, f32)) -> Option<(f32, f32)> {
    let row = body.rows.get(*body.presence_rows.get(&node)?)?;
    if row.id != node || row.dirty {
        return None;
    }
    Some((row.text_x() + x, row.y + y - scroll))
}

/// Project a pointer into pane coordinates only after the editor prepared its
/// layout. A container uses this to paint over its panes without requesting layout.
pub fn pointer_position(
    body: &Body,
    view: &ViewState,
    pointer: (NodeId, f32, f32),
) -> Option<(f32, f32)> {
    view.prepared_layout.as_ref()?;
    let (x, y) = pointer_point(body, view.scroll, pointer)?;
    Some((x + view.content_x, y))
}

/// A collaboration color from the workspace/profile palette or base accents.
/// Profile bg color is used by default unless the viewer overrides it locally.
pub fn peer_color(token: Option<&str>) -> peniko::Color {
    let palette = koru_draw::theme::p();
    match token {
        None => palette.text,
        Some(name) => palette
            .workspace_colors
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, color)| *color)
            .or_else(|| koru_draw::theme::accent_tone(name).map(|tone| tone.swatch))
            .unwrap_or(palette.chip_bg),
    }
}

/// Cached mouse-pointer emoji; motion does not shape text again.
#[derive(Default)]
pub struct PointerBadge {
    glyph: Option<(
        String,
        koru_draw::theme::TextStyle,
        koru_draw::theme::FontChoice,
        parley::Layout<koru_draw::theme::Brush>,
    )>,
}

/// A collaboration-colored arrow with the Profile emoji beside its tail.
/// The tip remains the shared position; no name or shadow is painted.
#[allow(clippy::too_many_arguments)]
pub fn draw_named_pointer(
    canvas: &mut vello::Scene,
    root: vello::kurbo::Affine,
    engine: &mut koru_draw::text::TextEngine,
    badge: &mut PointerBadge,
    at: (f32, f32),
    icon: Option<&str>,
    color: peniko::Color,
    viewport: Rect,
) {
    use koru_draw::{
        scene,
        theme::{self, Profile, Space},
    };
    use vello::{kurbo::BezPath, peniko::Fill};
    if !viewport.contains(at.0, at.1) || viewport.w <= 0.0 || viewport.h <= 0.0 {
        return;
    }
    let size = Space::S6
        .px(Profile::Desktop)
        .min(viewport.w)
        .min(viewport.h);
    let gap = Space::S1.px(Profile::Desktop);
    // Keep the pointer and badge orientation fixed, including near edges.
    // The viewport clip trims overflow instead of reflecting the arrow.
    let bx = at.0 + gap;
    let by = at.1 + 12.0;
    let icon = icon
        .filter(|icon| !icon.is_empty() && !icon.starts_with("blob:"))
        .unwrap_or("👤");
    let style = theme::role::hint();
    let font = theme::ui_font();
    if badge
        .glyph
        .as_ref()
        .is_none_or(|(old, old_style, old_font, _)| {
            old.as_str() != icon || *old_style != style || *old_font != font
        })
    {
        badge.glyph = Some((
            icon.to_owned(),
            style,
            font,
            engine.simple_layout(icon, style),
        ));
    }
    canvas.push_clip_layer(
        Fill::NonZero,
        root,
        &scene::rect(viewport.x, viewport.y, viewport.w, viewport.h),
    );
    let mut arrow = BezPath::new();
    let point = |x: f32, y: f32| (f64::from(at.0 + x), f64::from(at.1 + y));
    arrow.move_to(point(0.0, 0.0));
    arrow.line_to(point(11.0, 9.0));
    arrow.line_to(point(6.0, 10.0));
    arrow.line_to(point(3.0, 15.0));
    arrow.close_path();
    scene::fill(canvas, root, color, &arrow);
    let _badge = scene::floating_panel_scope(
        canvas,
        root,
        bx,
        by,
        size,
        size,
        &scene::Panel {
            fill: color,
            border: None,
            elevation: scene::Elevation::Flat,
            ..scene::Panel::popover(size / 2.0)
        },
    );
    let layout = &badge.glyph.as_ref().unwrap().3;
    let (x, y) = scene::centre_in(layout, Rect::new(bx, by, size, size));
    scene::draw_layout(canvas, root, layout, x, y, None);
    canvas.pop_layer();
}
