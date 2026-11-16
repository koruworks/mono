// SPDX-License-Identifier: MPL-2.0

//! **A canvas in a shared workspace** (package W17): who else is on it, and
//! their mouse pointers, drawn over the surface; and the canvas as a view
//! adapter (`mainview/view_adapter.rs`), saying where it looks and going
//! where a followed member is.
//!
//! Where a canvas looks is its camera: the canvas point in the middle of the
//! view and the zoom, in canvas units, so a follower's window of another
//! size shows more or less around the same middle at the same scale. A
//! pointer is a canvas point. Neither is a window position.
//!
//! **Selected objects.** Which objects a member has selected is published
//! as the presence payload's block selection (no new wire), at most
//! [`MAX_OBJECTS`] of them, and drawn on the others' canvases as an outline
//! in that member's color with their name by it. It is published as
//! [`LocalSelection::Objects`]: an object the accepted copy does not hold
//! yet is left out rather than refusing the whole location, which would
//! cost the camera, the pointer and anyone following with it. On the
//! receiving side an object this canvas does not hold is simply not drawn,
//! and the selection is read apart from the camera and the pointer, so it
//! can never cost either. A canvas edits its text in a dialog, not in
//! place, so there is no caret inside an item to show.
//!
//! **Cost.** A remote pointer, a remote selection or a followed camera
//! changes no scene and lays nothing out: a pointer is placed from the
//! camera at paint time; a selection is outlined from where the surface
//! already placed and laid out each object (at most
//! [`koru_canvas_ui::MAX_REMOTE_SELECTION`] per member, one lookup and one
//! stroke each); each name's layout is kept per member; a camera is handed
//! to the surface, which already draws from the camera every frame.

use super::CanvasView;
use crate::mainview::view_adapter::{Capture, ViewAdapter};
use koru_canvas_ui::{Camera, CanvasSurface, ObjectKey};
use koru_document::presence::{AvatarStrip, Context};
use koru_draw::geometry::Rect;
use koru_draw::text::TextEngine;
use koru_editor::presence::{
    Appearance, Geometry, NamedCaret, draw_named_pointer, peer_color, public_name,
};
use koru_store_core::presence::{Presence, PresenceV1};
use koru_workspace::presence::{
    CanvasCamera, LocalSelection, MAX_OBJECTS, Pointer, PointerAt, PresenceScope, View, ViewPlace,
};
use std::collections::HashMap;
use vello::{Scene, kurbo::Affine};

/// What the window's presence says about this canvas's room.
#[derive(Default)]
pub(crate) struct CanvasPresence {
    context: Option<Context>,
    avatars: AvatarStrip,
    /// Each member's pointer label, by peer key: its layout is kept between
    /// frames. Members who left are dropped as they go.
    labels: HashMap<[u8; 32], NamedCaret>,
    /// Each member's name by their selection, kept the same way.
    selection_labels: HashMap<[u8; 32], NamedCaret>,
}

/// The objects a member on this canvas has selected, as this canvas names
/// them: at most [`koru_canvas_ui::MAX_REMOTE_SELECTION`], whatever was
/// sent, and only while they look at the canvas. Whether this canvas holds
/// each is the surface's to say when it draws; the camera, the pointer and
/// following are read apart from this and never depend on it.
fn remote_selection(state: &Presence) -> Vec<ObjectKey> {
    match (&state.selection, state.view) {
        (PresenceV1::Blocks { nodes, .. }, View::Canvas { .. }) => nodes
            .iter()
            .take(koru_canvas_ui::MAX_REMOTE_SELECTION)
            .map(|node| ObjectKey(*node))
            .collect(),
        _ => Vec::new(),
    }
}

impl CanvasPresence {
    fn current(&self) -> Option<&Context> {
        self.context.as_ref().filter(|context| context.is_current())
    }

    fn set_context(&mut self, context: Option<Context>) {
        self.avatars.update(context.as_ref());
        if context.is_none() {
            self.labels.clear();
            self.selection_labels.clear();
        }
        self.context = context;
    }

    /// The others' selected objects, then their pointers over this canvas,
    /// placed by the surface's camera in a view of `viewport`.
    fn draw_others(
        &mut self,
        scene: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        surface: &CanvasSurface,
        viewport: (f32, f32),
    ) {
        let Some(context) = self.context.as_ref().filter(|context| context.is_current()) else {
            self.labels.clear();
            self.selection_labels.clear();
            return;
        };
        let camera = surface.camera();
        let peers = context.peers();
        let present = |key: &[u8; 32]| peers.iter().any(|peer| peer.key().bytes() == *key);
        self.labels.retain(|key, _| present(key));
        self.selection_labels.retain(|key, _| present(key));
        let unnamed = koru_i18n::t(
            crate::format::lang(),
            koru_i18n::Key::PresenceNameUnavailable,
        );
        let bounds = Rect::new(0.0, 0.0, viewport.0, viewport.1);
        // Selections first, so every pointer stays on top of every outline.
        for peer in peers {
            let keys = remote_selection(peer.state());
            if keys.is_empty() {
                continue;
            }
            let member = peer.metadata().member.as_ref();
            let color = peer_color(member.and_then(|member| member.color.as_deref()));
            let Some(ring) = surface.draw_remote_selection(scene, root, &keys, color) else {
                continue;
            };
            let name = member.map(|member| public_name(&member.name));
            self.selection_labels
                .entry(peer.key().bytes())
                .or_default()
                .draw(
                    scene,
                    root,
                    engine,
                    &Geometry {
                        label_anchor: Some(Rect::new(ring.x, ring.y, 1.0, 1.0)),
                        ..Geometry::default()
                    },
                    &Appearance {
                        public_name: name.as_deref().unwrap_or(unnamed),
                        caret: color,
                        selection: color,
                    },
                    bounds,
                );
        }
        for peer in peers {
            let state = peer.state();
            let Some((x, y)) = canvas_pointer(state.view, state.pointer) else {
                continue;
            };
            let (vx, vy) = camera.to_view(viewport, (f64::from(x), f64::from(y)));
            let at = (vx as f32, vy as f32);
            if !bounds.contains(at.0, at.1) {
                continue;
            }
            let member = peer.metadata().member.as_ref();
            let name = member.map(|member| public_name(&member.name));
            let color = peer_color(member.and_then(|member| member.color.as_deref()));
            let label = self.labels.entry(peer.key().bytes()).or_default();
            draw_named_pointer(
                scene,
                root,
                engine,
                label,
                at,
                name.as_deref().unwrap_or(unnamed),
                color,
                bounds,
            );
        }
    }
}

/// A member's pointer, when it is over a canvas they look at.
fn canvas_pointer(view: View, pointer: Option<Pointer>) -> Option<(i32, i32)> {
    match (view, pointer?) {
        (View::Canvas { .. }, Pointer::Canvas { x, y }) => Some((x, y)),
        _ => None,
    }
}

impl CanvasView {
    /// The others' selections and pointers, over the surface and under any
    /// dialog.
    pub(super) fn draw_presence(&mut self, scene: &mut Scene, root: Affine) {
        let viewport = self.viewport;
        self.presence
            .draw_others(scene, root, &mut self.engine, &self.surface, viewport);
    }
}

/// **The canvas.** Where it looks is its camera; its pointer is a canvas
/// point; going where someone is moves the camera, which redraws and lays
/// nothing out.
impl ViewAdapter for CanvasView {
    fn presence_scope(&self) -> Option<PresenceScope> {
        self.presence.current().map(Context::scope)
    }

    fn set_presence_context(&mut self, context: Option<Context>, _shared_readable: bool) {
        self.presence.set_context(context);
    }

    fn presence_avatar_at(&self, x: f32, y: f32) -> Option<(PresenceScope, u128)> {
        let scope = self.presence.current()?.scope();
        Some((scope, self.presence.avatars.person_at(x, y)?))
    }

    fn draw_presence_header(&mut self, scene: &mut Scene, root: Affine, bounds: Rect) {
        self.presence
            .avatars
            .draw(scene, root, &mut self.engine, bounds);
    }

    fn presence_capture(&self) -> Option<Capture<'_>> {
        // Nothing to stand behind until the canvas was read and its camera
        // put somewhere.
        if !self.placed {
            return None;
        }
        let camera = self.surface.camera();
        Some(Capture {
            version: self.read_version.as_deref()?,
            // The selected objects, at most the cap; see the module docs.
            selection: LocalSelection::Objects(
                self.surface
                    .selection()
                    .iter()
                    .take(MAX_OBJECTS)
                    .map(|key| super::decor::node_of(*key))
                    .collect(),
            ),
            place: Some(ViewPlace::Canvas(CanvasCamera {
                center_x: camera.center_x,
                center_y: camera.center_y,
                zoom: camera.zoom,
            })),
        })
    }

    fn pointer_at(&self, x: f32, y: f32) -> Option<PointerAt> {
        let (w, h) = self.viewport;
        if w <= 0.0 || h <= 0.0 {
            return None;
        }
        let (x, y) = self
            .surface
            .camera()
            .to_canvas(self.viewport, (f64::from(x), f64::from(y)));
        Some(PointerAt::Canvas { x, y })
    }

    fn go_to(&mut self, place: ViewPlace) -> bool {
        let ViewPlace::Canvas(camera) = place else {
            return false;
        };
        // Clamped by the surface: a member's camera is only ever one this
        // canvas could have.
        self.surface
            .set_camera(Camera::new(camera.center_x, camera.center_y, camera.zoom));
        // Placed: the first read does not move it back over the content.
        self.placed = true;
        true
    }
}
