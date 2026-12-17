// SPDX-License-Identifier: MPL-2.0
use super::*;
use koru_draw::{
    ImageCache,
    el::{Action, FrameCx, Key as Id, Role, row, text},
    face::Face,
    inspect, scene,
    theme::{self, Metric, Profile::Desktop, Radius, Space, roles},
};
use koru_ui::badge::NumericBadge;
use koru_workspace::Workspace;
use vello::{Scene, kurbo::Affine, peniko::Fill};

// Approved page placement (7c, 7d). The bubble belongs inside its
// page, including when the AI chat or a second group shares the window.
const FACE: Id = Id::surface("page-chat", "face");
const SIZE: f32 = Space::S12.px(Desktop) + 2. * Space::S1.px(Desktop);
const END: f32 = Space::S4.px(Desktop);
const BOTTOM: f32 = Space::S6.px(Desktop);
const GAP: f32 = Space::S3.px(Desktop);
const PAGE_WIDTH: f32 = 720.;
const CHAT_WIDTH: f32 = 380.;
const CHAT_HEIGHT: f32 = 580.;
const AVATAR: Metric = Metric::new("PAGE_CHAT_AVATAR", Space::S12.px(Desktop));

#[derive(Clone, Copy, Debug)]
pub(super) struct Bounds {
    pub(super) bubble: Rect,
    pub(super) chat: Option<Rect>,
}
pub(super) fn layout(area: Rect, rtl: bool, open: bool) -> Option<Bounds> {
    if area.w < SIZE || area.h < SIZE {
        return None;
    }
    let end = END.min(area.w - SIZE);
    let bottom = BOTTOM.min(area.h - SIZE);
    let x = |w: f32| {
        if rtl {
            area.x + end
        } else {
            area.x + area.w - end - w
        }
    };
    let bubble = Rect::new(x(SIZE), area.y + area.h - bottom - SIZE, SIZE, SIZE);
    let room = bubble.y - area.y - GAP - END;
    let chat = open.then(|| {
        if area.w < PAGE_WIDTH || room < CHAT_HEIGHT / 2. {
            return area;
        }
        let h = CHAT_HEIGHT.min(room);
        Rect::new(x(CHAT_WIDTH), bubble.y - GAP - h, CHAT_WIDTH, h)
    });
    Some(Bounds { bubble, chat })
}

impl MainView {
    pub(crate) fn draw_page_chat(
        &mut self,
        scene: &mut Scene,
        workspace: &Workspace,
        images: &ImageCache,
        root: Affine,
        caret_on: bool,
        pointer: (f32, f32),
    ) {
        let lang = crate::format::lang();
        let rtl = lang.is_rtl();
        let area = self.focused_view_rect();
        let bounds = self
            .page_bubble_visible()
            .then(|| layout(area, rtl, self.assignment_slot.page.visit.is_some()))
            .flatten();
        self.assignment_slot.page.bounds = bounds;
        let Some(Bounds { bubble: r, chat }) = bounds else {
            return;
        };
        let focused = self.page_has_focus() && !self.blockers().is_blocking();
        let surface = scene::rect(area.x, area.y, area.w, area.h);
        let _owner = inspect::scope("Page chat", "surface", root, surface, |_| {});
        scene.push_clip_layer(Fill::NonZero, root, &surface);
        let _clip = inspect::clip(root, surface);
        if let Some(v) = &self.assignment_slot.page.visit
            && let Some(line) = self
                .assignment_halves()
                .into_iter()
                .find(|c| c.thread == v.thread.as_uuid())
        {
            let pad = Space::S1.px(Desktop);
            let (x, y, w, h) = (
                area.x + pad,
                area.y + line.bot.y - pad,
                area.w - 2. * pad,
                line.bot.h + 2. * pad,
            );
            let _line = inspect::scope(
                "Open thread line",
                "part",
                root,
                scene::rect(x, y, w, h),
                |_| {},
            );
            scene::fill(
                scene,
                root,
                theme::p().hover_tint,
                &scene::rrect(x, y, w, h, Radius::M.px(Desktop, w, h)),
            );
        }
        let p = &mut self.assignment_slot.page;
        let b = p.bubble.as_ref().unwrap();
        if chat.is_none_or(|c| c.y + c.h <= r.y) {
            let radius = Radius::XL.px(Desktop, r.w, r.h);
            let _panel = scene::floating_panel_scope(
                scene,
                root,
                r.x,
                r.y,
                r.w,
                r.h,
                &scene::Panel::popover(radius),
            );
            let tree = row("Page bubble")
                .id(Id::model(p.nonce.as_u128(), "bubble"))
                .pad(Space::S1)
                .items_center()
                .hit()
                .focusable()
                .action(Action::Click)
                .action(Action::Focus)
                .semantics(Role::Button)
                .name_text(b.label(lang))
                .child(row("Bot face").id(FACE).w(AVATAR).h(AVATAR));
            let frame = tree.layout(&mut self.engine, &mut p.cache, r, FrameCx::root());
            frame.paint_with_host(
                &tree,
                scene,
                root,
                &mut self.engine,
                |node, scene, root, engine| {
                    if node.key == Some(FACE) {
                        Face::new(b.avatar, &b.name).draw_in(
                            scene,
                            root,
                            engine,
                            node.rect,
                            FrameCx::root().palette(),
                        );
                    }
                },
            );
            let ring = focused && p.focus == Some(Focus::Bubble);
            if ring || p.hover || b.unread {
                let color = if ring {
                    theme::p().focus_ring
                } else if b.unread {
                    theme::p().accent
                } else {
                    theme::p().control_border
                };
                scene::stroke(
                    scene,
                    root,
                    color,
                    if ring { 2. } else { theme::BORDER_W },
                    &scene::rrect(r.x, r.y, r.w, r.h, radius),
                );
            }
            if b.waiting > 0
                && let Some(badge) =
                    NumericBadge::measure(&mut self.engine, r, &b.waiting.to_string())
            {
                let at = badge.rect();
                let transform = if rtl {
                    root * Affine::translate(((r.x + r.w - at.w - at.x + r.x - at.x) as f64, 0.))
                } else {
                    root
                };
                let _count = inspect::scope(
                    "Needs you",
                    "part",
                    transform,
                    scene::rect(at.x, at.y, at.w, at.h),
                    |_| {},
                );
                badge.draw(scene, transform);
            }
            if b.working {
                let size = Space::S3.px(Desktop);
                let x = if rtl { r.x } else { r.x + r.w - size };
                let y = r.y + r.h - size;
                let _dot = inspect::scope(
                    "Working",
                    "part",
                    root,
                    scene::rect(x, y, size, size),
                    |_| {},
                );
                let dot = scene::circle(x + size / 2., y + size / 2., size / 2.);
                scene::fill(scene, root, theme::p().success, &dot);
                scene::stroke(scene, root, theme::p().panel_bg, 2., &dot);
            }
        }
        if let Some(r) = chat {
            let radius = Radius::XL.px(Desktop, r.w, r.h);
            let _panel = scene::floating_panel_scope(
                scene,
                root,
                r.x,
                r.y,
                r.w,
                r.h,
                &scene::Panel::popover(radius),
            );
            scene.push_clip_layer(
                Fill::NonZero,
                root,
                &scene::rrect(r.x, r.y, r.w, r.h, radius),
            );
            let _clip = inspect::clip(root, scene::rect(r.x, r.y, r.w, r.h));
            let caret = focused && p.focus == Some(Focus::Chat) && caret_on;
            if let Some(v) = p.live_mut() {
                v.set_viewport(r.w, r.h);
                v.surface_mut()
                    .submit_embedded_when_durable(workspace.owed() == 0);
                let local = root * Affine::translate((r.x as f64, r.y as f64));
                v.draw(
                    scene,
                    workspace,
                    images,
                    local,
                    caret,
                    (pointer.0 - r.x, pointer.1 - r.y),
                );
            } else {
                let key = p
                    .visit
                    .as_ref()
                    .and_then(|v| v.error)
                    .unwrap_or(Key::AssignLoading);
                let tree = row("Page chat status")
                    .pad(Space::S4)
                    .items_center()
                    .child(text(t(lang, key)).role(roles::UI).truncate().fill());
                tree.layout(&mut self.engine, &mut p.cache, r, FrameCx::root())
                    .paint(&tree, scene, root, &mut self.engine);
            }
            scene.pop_layer();
        }
        scene.pop_layer();
    }
}
