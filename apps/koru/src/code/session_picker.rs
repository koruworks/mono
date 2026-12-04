// SPDX-License-Identifier: MPL-2.0

//! **Worktree session picker** modal: lets the user choose which existing
//! session or conversation in a worktree to open/resume (live Koru sessions,
//! Koru AI chats, or external Claude / Codex / Antigravity CLI sessions), or
//! start a fresh chat.

use koru_draw::geometry::Rect;
use koru_draw::text::TextEngine;
use koru_draw::{icons, inspect, scene, theme};
use koru_session_protocol::ProjectId;
use koru_ui::button::{self, ButtonRole, draw_button_enabled};
use vello::Scene;
use vello::kurbo::Affine;
use winit::event::MouseScrollDelta;
use winit::keyboard::{Key, ModifiersState, NamedKey};

use crate::code::agent_picker::draw_agent_mark;
use crate::code::sessions::{WorktreeSessionItem, format_relative_time, now_epoch_ms};

const PANEL_W: f32 = 480.0;
const PAD: f32 = 20.0;
const ROW_H: f32 = 54.0;
const ROW_GAP: f32 = 4.0;
const LIST_PAD_V: f32 = 2.0;
const FOOTER_GAP: f32 = 16.0;
const MAX_LIST_H: f32 = 320.0;
const BTN_H: f32 = 32.0;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionPickerAction {
    Keep,
    Cancel,
    Open {
        project_id: ProjectId,
        worktree_path: String,
        item: WorktreeSessionItem,
    },
    StartNewChat {
        project_id: ProjectId,
        worktree_path: String,
        worktree_name: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PickerHover {
    Row(usize),
    StartNew,
    Cancel,
}

/// Modal chooser for resuming an existing session in a worktree or starting fresh.
pub struct WorktreeSessionPicker {
    pub project_id: ProjectId,
    pub worktree_path: String,
    pub worktree_name: String,
    items: Vec<WorktreeSessionItem>,
    loading: bool,
    selected: usize,
    scroll: f32,
    hover: Option<PickerHover>,
    panel_rect: Rect,
    list_rect: Rect,
    row_rects: Vec<(usize, Rect)>,
    cancel_rect: Rect,
    start_new_rect: Rect,
}

impl WorktreeSessionPicker {
    pub fn open(
        project_id: ProjectId,
        worktree_path: String,
        worktree_name: String,
        initial_items: Vec<WorktreeSessionItem>,
        loading: bool,
    ) -> Self {
        Self {
            project_id,
            worktree_path,
            worktree_name,
            items: initial_items,
            loading,
            selected: 0,
            scroll: 0.0,
            hover: None,
            panel_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            list_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            row_rects: Vec::new(),
            cancel_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
            start_new_rect: Rect::new(0.0, 0.0, 0.0, 0.0),
        }
    }

    pub fn set_items(&mut self, items: Vec<WorktreeSessionItem>) {
        self.items = items;
        self.loading = false;
        if self.selected >= self.items.len() {
            self.selected = 0;
        }
        self.clamp_scroll();
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    fn content_height(&self) -> f32 {
        if self.items.is_empty() {
            return 0.0;
        }
        LIST_PAD_V * 2.0
            + self.items.len() as f32 * ROW_H
            + self.items.len().saturating_sub(1) as f32 * ROW_GAP
    }

    fn list_height(&self) -> f32 {
        if self.items.is_empty() {
            48.0
        } else {
            self.content_height().min(MAX_LIST_H)
        }
    }

    fn visible_list_height(&self) -> f32 {
        if self.list_rect.h > 0.0 {
            self.list_rect.h
        } else {
            self.list_height()
        }
    }

    fn clamp_scroll(&mut self) {
        let max_scroll = (self.content_height() - self.visible_list_height()).max(0.0);
        self.scroll = self.scroll.clamp(0.0, max_scroll);
    }

    fn ensure_selected_visible(&mut self) {
        if self.items.is_empty() {
            return;
        }
        let step = ROW_H + ROW_GAP;
        let top = LIST_PAD_V + self.selected as f32 * step;
        let bottom = top + ROW_H + LIST_PAD_V;
        let visible_h = self.visible_list_height();
        if top - LIST_PAD_V < self.scroll {
            self.scroll = (top - LIST_PAD_V).max(0.0);
        } else if bottom > self.scroll + visible_h {
            self.scroll = (bottom - visible_h).max(0.0);
        }
        self.clamp_scroll();
    }

    fn panel_rect_for(&self, viewport: (f32, f32), header_h: f32) -> Rect {
        let w = PANEL_W.min((viewport.0 - 40.0).max(280.0));
        let h = (PAD + header_h + self.list_height() + FOOTER_GAP + BTN_H + PAD)
            .min((viewport.1 - 40.0).max(200.0));
        let x = ((viewport.0 - w) * 0.5).max(20.0);
        let y = ((viewport.1 - h) * 0.42).max(20.0);
        Rect::new(x, y, w, h)
    }

    #[cfg(test)]
    pub(crate) fn debug_list_and_rows(&self) -> (Rect, Vec<(usize, Rect)>) {
        (self.list_rect, self.row_rects.clone())
    }

    pub fn key(&mut self, key: &Key, _mods: ModifiersState) -> SessionPickerAction {
        match key {
            Key::Named(NamedKey::Escape) => SessionPickerAction::Cancel,
            Key::Named(NamedKey::ArrowUp) => {
                if !self.items.is_empty() {
                    self.selected = if self.selected == 0 {
                        self.items.len() - 1
                    } else {
                        self.selected - 1
                    };
                    self.ensure_selected_visible();
                }
                SessionPickerAction::Keep
            }
            Key::Named(NamedKey::ArrowDown) => {
                if !self.items.is_empty() {
                    self.selected = (self.selected + 1) % self.items.len();
                    self.ensure_selected_visible();
                }
                SessionPickerAction::Keep
            }
            Key::Named(NamedKey::Enter) => {
                if let Some(item) = self.items.get(self.selected).cloned() {
                    SessionPickerAction::Open {
                        project_id: self.project_id,
                        worktree_path: self.worktree_path.clone(),
                        item,
                    }
                } else {
                    SessionPickerAction::StartNewChat {
                        project_id: self.project_id,
                        worktree_path: self.worktree_path.clone(),
                        worktree_name: self.worktree_name.clone(),
                    }
                }
            }
            _ => SessionPickerAction::Keep,
        }
    }

    pub fn pointer_move(&mut self, x: f32, y: f32) -> bool {
        let next = if self.start_new_rect.contains(x, y) {
            Some(PickerHover::StartNew)
        } else if self.cancel_rect.contains(x, y) {
            Some(PickerHover::Cancel)
        } else if self.list_rect.contains(x, y) {
            self.row_rects
                .iter()
                .find(|(_, r)| r.contains(x, y))
                .map(|(i, _)| PickerHover::Row(*i))
        } else {
            None
        };
        if let Some(PickerHover::Row(idx)) = next {
            self.selected = idx;
        }
        let changed = next != self.hover;
        self.hover = next;
        changed
    }

    pub fn pointer_press(&mut self, x: f32, y: f32, viewport: (f32, f32)) -> SessionPickerAction {
        let panel = if self.panel_rect.w > 0.0 {
            self.panel_rect
        } else {
            self.panel_rect_for(viewport, 68.0)
        };
        if !panel.contains(x, y) {
            return SessionPickerAction::Cancel;
        }
        if self.cancel_rect.contains(x, y) {
            return SessionPickerAction::Cancel;
        }
        if self.start_new_rect.contains(x, y) {
            return SessionPickerAction::StartNewChat {
                project_id: self.project_id,
                worktree_path: self.worktree_path.clone(),
                worktree_name: self.worktree_name.clone(),
            };
        }
        if self.list_rect.contains(x, y)
            && let Some((idx, _)) = self.row_rects.iter().find(|(_, r)| r.contains(x, y))
            && let Some(item) = self.items.get(*idx).cloned()
        {
            return SessionPickerAction::Open {
                project_id: self.project_id,
                worktree_path: self.worktree_path.clone(),
                item,
            };
        }
        SessionPickerAction::Keep
    }

    pub fn scroll_by(&mut self, delta: MouseScrollDelta) -> bool {
        let dy = match delta {
            MouseScrollDelta::LineDelta(_, y) => -y * 32.0,
            MouseScrollDelta::PixelDelta(pos) => -(pos.y as f32),
        };
        let before = self.scroll;
        self.scroll += dy;
        self.clamp_scroll();
        (self.scroll - before).abs() > 0.01
    }

    pub fn draw(
        &mut self,
        scene_out: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        viewport: (f32, f32),
    ) {
        let p = theme::p();
        let now_ms = now_epoch_ms();

        // Measure header text before sizing the panel so the list height matches
        // content_height() exactly and never clips the last row.
        let panel_w = PANEL_W.min((viewport.0 - 40.0).max(280.0));
        let inner_w = panel_w - PAD * 2.0;

        let title_text = format!("Open session in {}", self.worktree_name);
        let title_elided = engine.elided(&title_text, theme::role::title(), inner_w);
        let title_layout = engine.simple_layout(&title_elided, theme::role::title());

        let sub_str = if self.loading {
            "Looking for recent sessions…"
        } else {
            "Pick a conversation to resume, or start a new chat."
        };
        let sub_layout = engine.simple_layout(sub_str, theme::role::meta());
        let header_h = title_layout.height() + 4.0 + sub_layout.height() + 14.0;

        let panel = self.panel_rect_for(viewport, header_h);
        self.panel_rect = panel;

        koru_ui::modal::draw(scene_out, root, viewport, |scene_out| {
            let _scope = inspect::scope(
                "WorktreeSessionPicker",
                "component",
                root,
                scene::rect(panel.x, panel.y, panel.w, panel.h),
                |r| {
                    r.property("worktree", &self.worktree_name, "target worktree");
                    r.property("count", self.items.len() as u64, "resumable sessions");
                },
            );
            scene::floating_panel(
                scene_out,
                root,
                panel.x,
                panel.y,
                panel.w,
                panel.h,
                &scene::Panel::popover(10.0),
            );

            let inner_x = panel.x + PAD;
            let mut y = panel.y + PAD;

            // Title
            scene::draw_layout(scene_out, root, &title_layout, inner_x, y, Some(p.text));
            y += title_layout.height() + 4.0;

            // Subtitle
            scene::draw_layout(scene_out, root, &sub_layout, inner_x, y, Some(p.text_dim));
            y += sub_layout.height() + 14.0;

            // Scrollable session list
            let list_h = (panel.y + panel.h - PAD - BTN_H - FOOTER_GAP - y).max(40.0);
            let list_rect = Rect::new(inner_x, y, inner_w, list_h);
            self.list_rect = list_rect;
            self.clamp_scroll();
            self.row_rects.clear();

            if self.items.is_empty() {
                let msg = if self.loading {
                    "Scanning Claude, Codex, Antigravity, and Koru chats…"
                } else {
                    "No existing sessions found in this worktree."
                };
                let msg_l = engine.simple_layout(msg, theme::role::meta());
                let my = list_rect.y + (list_rect.h - msg_l.height()) * 0.5;
                scene::draw_layout(scene_out, root, &msg_l, inner_x + 4.0, my, Some(p.text_dim));
            } else {
                scene_out.push_clip_layer(
                    vello::peniko::Fill::NonZero,
                    root,
                    &scene::rect(list_rect.x, list_rect.y, list_rect.w, list_rect.h),
                );
                let step = ROW_H + ROW_GAP;
                for (idx, item) in self.items.iter().enumerate() {
                    let row_y = list_rect.y + LIST_PAD_V + idx as f32 * step - self.scroll;
                    if row_y + ROW_H < list_rect.y || row_y > list_rect.y + list_rect.h {
                        continue;
                    }
                    let row_rect = Rect::new(list_rect.x, row_y, list_rect.w, ROW_H);
                    self.row_rects.push((idx, row_rect));

                    let is_selected = idx == self.selected;
                    let is_hovered = self.hover == Some(PickerHover::Row(idx));
                    let rr = scene::rrect(
                        row_rect.x + 0.5,
                        row_rect.y + 0.5,
                        (row_rect.w - 1.0).max(0.0),
                        (row_rect.h - 1.0).max(0.0),
                        7.0,
                    );
                    if is_selected {
                        scene::fill(scene_out, root, p.row_chosen, &rr);
                        scene::stroke(scene_out, root, p.panel_border, 1.0, &rr);
                    } else if is_hovered {
                        scene::fill(scene_out, root, p.hover_tint, &rr);
                    }

                    // Left agent/terminal mark
                    let icon_box = Rect::new(
                        row_rect.x + 12.0,
                        row_rect.y + (row_rect.h - 18.0) * 0.5,
                        18.0,
                        18.0,
                    );
                    if item.provider_id == "terminal" {
                        let ico = engine.icon_layout(icons::TERMINAL, 16.0);
                        let ix = icon_box.x + (icon_box.w - ico.width()) * 0.5;
                        let iy = scene::centre_y_in(&ico, icon_box);
                        scene::draw_layout(scene_out, root, &ico, ix, iy, Some(p.text_dim));
                    } else {
                        draw_agent_mark(scene_out, root, engine, &item.provider_id, icon_box, p.text);
                    }

                    // Primary title + secondary metadata
                    let text_x = icon_box.x + icon_box.w + 10.0;
                    let text_w = (row_rect.x + row_rect.w - 12.0 - text_x).max(40.0);

                    let title_fit = engine.elided(&item.title, theme::role::ui(), text_w);
                    let title_l = engine.simple_layout(&title_fit, theme::role::ui());

                    let rel = format_relative_time(item.updated_at_ms, now_ms);
                    let meta_str = if rel.is_empty() {
                        format!("{} · {}", item.provider_label, item.surface_label)
                    } else {
                        format!("{} · {} · {}", item.provider_label, item.surface_label, rel)
                    };
                    let meta_fit = engine.elided(&meta_str, theme::role::meta(), text_w);
                    let meta_l = engine.simple_layout(&meta_fit, theme::role::meta());

                    let block_h = title_l.height() + 2.0 + meta_l.height();
                    let top_y = row_rect.y + (row_rect.h - block_h) * 0.5;
                    scene::draw_layout(scene_out, root, &title_l, text_x, top_y, Some(p.text));
                    scene::draw_layout(
                        scene_out,
                        root,
                        &meta_l,
                        text_x,
                        top_y + title_l.height() + 2.0,
                        Some(p.text_dim),
                    );
                }
                scene_out.pop_layer();
            }

            // Footer buttons: [Cancel] [Start new chat]
            let btn_y = panel.y + panel.h - PAD - BTN_H;
            let start_label = "Start new chat";
            let cancel_label = "Cancel";
            let start_w = button::button_width(engine, start_label).max(120.0);
            let cancel_w = button::button_width(engine, cancel_label).max(76.0);
            let start_x = panel.x + panel.w - PAD - start_w;
            let cancel_x = start_x - 10.0 - cancel_w;

            self.start_new_rect = Rect::new(start_x, btn_y, start_w, BTN_H);
            self.cancel_rect = Rect::new(cancel_x, btn_y, cancel_w, BTN_H);

            draw_button_enabled(
                scene_out,
                root,
                engine,
                self.cancel_rect,
                cancel_label,
                ButtonRole::Secondary,
                self.hover == Some(PickerHover::Cancel),
                false,
                true,
            );
            draw_button_enabled(
                scene_out,
                root,
                engine,
                self.start_new_rect,
                start_label,
                ButtonRole::Primary,
                self.hover == Some(PickerHover::StartNew),
                false,
                true,
            );
        });
    }
}
