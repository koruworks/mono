// SPDX-License-Identifier: MPL-2.0
//! A single measured control. Its two painted outlines are also supplied
//! to the native window, including the part of the count above the icon.

use koru_draw::{
    el::{self, ElState, FrameCx, Leaf},
    geometry::Rect,
    icons, scene,
    text::TextEngine,
    theme::{self, Metric},
};
use vello::{
    Scene,
    kurbo::{Affine, Circle},
};

pub const SIZE: f32 = 64.;
const BODY: Metric = Metric::new("Floating chat body", 48.);
const BADGE: Metric = Metric::new("Floating chat count", 18.);
pub const RADIUS: f32 = 12.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    pub body: Rect,
    pub badge: Option<Rect>,
    pub radius: f32,
}

impl Shape {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        let inside = |r: Rect, radius: f32| {
            let xx = x.clamp(r.x + radius, (r.x + r.w - radius).max(r.x + radius));
            let yy = y.clamp(r.y + radius, (r.y + r.h - radius).max(r.y + radius));
            (x - xx).hypot(y - yy) <= radius
        };
        inside(self.body, self.radius) || self.badge.is_some_and(|r| inside(r, r.h * 0.5))
    }
}

#[derive(Clone, Debug, Default)]
pub struct Bubble {
    pub count: Option<String>,
    /// Personal bubbles show their Bot's chosen face even while open.
    pub face: Option<(u8, String)>,
    pub read_only_badge: bool,
    pub working: bool,
    pub unread: bool,
    pub stale: bool,
    pub open: bool,
    pub hover: bool,
    pub rtl: bool,
}

impl Bubble {
    pub fn shape(&self, viewport: (f32, f32)) -> Shape {
        let (w, h) = viewport;
        let scale = w.min(h) / SIZE;
        let side = BODY.value * scale;
        let body = Rect::new((w - side) * 0.5, (h - side) * 0.5, side, side);
        let d = BADGE.value * scale;
        let bw = self
            .count
            .as_ref()
            .map(|n| ((n.chars().count() as f32 * 8. + 10.) * scale).clamp(d, w))
            .or_else(|| self.unread.then_some(10. * scale));
        let badge = bw.map(|width| {
            let height = width.min(d);
            Rect::new(if self.rtl { 0. } else { w - width }, 0., width, height)
        });
        Shape {
            body,
            badge,
            radius: RADIUS * scale,
        }
    }

    pub fn element(self, label: String) -> el::El {
        el::row("Floating chat")
            .id(el::Key::surface("floating-chat", "icon"))
            .semantics(el::Role::Button)
            .name_text(label)
            .action(el::Action::Click)
            .hit()
            .focusable()
            .child(
                el::leaf("Floating icon and count", self)
                    .decorative()
                    .fill(),
            )
    }
}

impl Leaf for Bubble {
    fn measure(&self, _: Option<f32>) -> (f32, f32) {
        (SIZE, SIZE)
    }
    fn paint(
        &self,
        scene: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        at: Rect,
        cx: &FrameCx,
        _: ElState,
    ) {
        let root = root * Affine::translate((at.x as f64, at.y as f64));
        let Shape {
            body,
            badge,
            radius,
        } = self.shape((at.w, at.h));
        let p = theme::p();
        let mut panel = scene::Panel::popover(radius);
        if self.open && self.face.is_none() {
            panel.fill = p.text;
        }
        if self.hover || self.open {
            panel.border = Some(p.text);
        }
        scene::floating_panel(scene, root, body.x, body.y, body.w, body.h, &panel);
        if let Some((face, name)) = &self.face {
            let inset = if self.open || self.hover { 2. } else { 0. };
            koru_draw::face::Face::new(*face, name).draw_in(
                scene,
                root,
                engine,
                Rect::new(
                    body.x + inset,
                    body.y + inset,
                    body.w - 2. * inset,
                    body.h - 2. * inset,
                ),
                cx.palette(),
            );
        } else {
            let glyph = engine.icon_layout(
                if self.open {
                    icons::WINDOW_CLOSE
                } else {
                    icons::ROBOT
                },
                body.w * 0.46,
            );
            let (x, y) = body.centre();
            scene::draw_layout(
                scene,
                root,
                &glyph,
                x - glyph.width() / 2.,
                y - glyph.height() / 2.,
                Some(if self.open {
                    p.panel_bg
                } else if self.stale {
                    p.text_dim
                } else {
                    p.text
                }),
            );
        }
        if self.working && !self.open {
            let r = f64::from(body.w / 10.);
            let center = (
                if self.rtl {
                    f64::from(body.x) + r + 1.
                } else {
                    f64::from(body.x + body.w) - r - 1.
                },
                f64::from(body.y + body.h) - r - 1.,
            );
            scene::fill(scene, root, p.panel_bg, &Circle::new(center, r + 1.));
            scene::fill(
                scene,
                root,
                if self.stale { p.text_dim } else { p.success },
                &Circle::new(center, r),
            );
        }
        if let Some(badge) = badge {
            let mut panel = scene::Panel::popover(badge.h / 2.);
            panel.fill = if self.stale {
                p.text_dim
            } else if self.read_only_badge {
                p.panel_bg
            } else {
                p.accent
            };
            panel.border = Some(p.panel_bg);
            scene::floating_panel(scene, root, badge.x, badge.y, badge.w, badge.h, &panel);
            if let Some(count) = &self.count {
                let text = engine.simple_layout(count, theme::role::hint());
                let (cx, cy) = badge.centre();
                let scale = ((badge.w - 4.) / text.width().max(1.))
                    .min((badge.h - 2.) / text.height().max(1.))
                    .clamp(0.1, 1.);
                let transform =
                    root * Affine::translate((cx as f64, cy as f64)) * Affine::scale(scale as f64);
                scene::draw_layout(
                    scene,
                    transform,
                    &text,
                    -text.width() / 2.,
                    -text.height() / 2.,
                    Some(if self.read_only_badge && !self.stale {
                        p.text
                    } else {
                        p.on_accent
                    }),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests;
