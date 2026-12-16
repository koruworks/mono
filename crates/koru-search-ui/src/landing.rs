// SPDX-License-Identifier: MPL-2.0

//! The page before anything is typed: pins, recent documents, recent searches.

use crate::*;

/// What the header chip calls a sort. See [`SORTS`].
/// Same split tabs and Welcome use: a leading emoji is the icon, not extra text.
pub(crate) fn pin_parts(title: &str) -> (Option<&str>, &str) {
    match split_leading_emoji(title) {
        (Some(emoji), rest) => (Some(emoji), rest),
        (None, _) => (None, title),
    }
}

impl SearchSurface {
    pub(crate) fn shows_recent_queries(&self) -> bool {
        matches!(self.scope, SearchScope::Global)
    }

    pub(crate) fn landing_opened_count(&self) -> usize {
        self.page.hits.len().min(LANDING_OPENED_LIMIT)
    }

    pub(crate) fn recent_query_rect(&self, index: usize) -> Rect {
        let top = self.recent_searches_heading_y() + RECENT_HEADING_TO_ROWS;
        Rect::new(
            CARD_INSET_X,
            top + index as f32 * RECENT_QUERY_STRIDE,
            self.results_width() - 16.0,
            RECENT_QUERY_ROW_H,
        )
    }

    pub fn set_pinned(&mut self, rows: &[(String, DocumentId, WorkspaceId, bool)]) {
        self.pinned = rows.to_vec();
        if self.pinned.is_empty() {
            self.selected_pin = None;
            self.pin_cursor = 0;
        } else {
            self.pin_cursor = self.pin_cursor.min(self.pinned.len() - 1);
            if let Some(i) = self.selected_pin {
                if i >= self.pinned.len() {
                    self.selected_pin = Some(self.pin_cursor);
                }
            }
        }
    }

    pub(crate) fn landing_pin_count(&self) -> usize {
        if self.query.is_empty() {
            self.pinned.len()
        } else {
            0
        }
    }

    pub(crate) fn pin_block_h(&self) -> f32 {
        if self.landing_pin_count() == 0 {
            0.0
        } else {
            LANDING_HEADING_H + PIN_CHIP_H + LANDING_SECTION_GAP
        }
    }

    pub(crate) fn opened_rows_offset(&self) -> f32 {
        self.pin_block_h() + LANDING_HEADING_H
    }

    pub(crate) fn pin_heading_y(&self) -> f32 {
        self.results_top() - self.list.scroll
    }

    pub(crate) fn pin_row_y(&self) -> f32 {
        self.results_top() + LANDING_HEADING_H - self.list.scroll
    }

    pub(crate) fn pin_chip_width_for(&mut self, title: &str, show_title: bool) -> f32 {
        let (_, label) = pin_parts(title);
        if !show_title || label.is_empty() {
            return theme::TAB_PINNED_W;
        }
        let text = self
            .engine
            .elided(label, theme::role::row(), PIN_TITLE_MAX_W);
        let layout = self.engine.simple_layout(&text, theme::role::row());
        (PIN_CHIP_PAD_X + PIN_ICON_SIZE + 6.0 + layout.width() + PIN_CHIP_PAD_X)
            .max(theme::TAB_PINNED_W)
    }

    pub(crate) fn pin_chip_rect(&mut self, index: usize) -> Rect {
        let y = self.pin_row_y();
        let pins: Vec<(String, bool)> = self
            .pinned
            .iter()
            .map(|(title, _, _, show)| (title.clone(), *show))
            .collect();
        let mut x = PAD;
        for (i, (title, show_title)) in pins.iter().enumerate() {
            let w = self.pin_chip_width_for(title, *show_title);
            if i == index {
                return Rect::new(x, y, w, PIN_CHIP_H);
            }
            x += w + PIN_CHIP_GAP;
        }
        Rect::new(x, y, 0.0, PIN_CHIP_H)
    }

    pub(crate) fn paint_pinned_rows(&mut self, canvas: &mut Scene, root: Affine) {
        if self.landing_pin_count() == 0 {
            return;
        }
        let pointer = self.pointer;
        let selected = self.selected_pin;
        let pins: Vec<(String, bool)> = self
            .pinned
            .iter()
            .map(|(title, _, _, show)| (title.clone(), *show))
            .collect();
        let y = self.pin_row_y();
        let mut x = PAD;
        for (index, (title, show_title)) in pins.iter().enumerate() {
            let w = self.pin_chip_width_for(title, *show_title);
            let rect = Rect::new(x, y, w, PIN_CHIP_H);
            let hovered = rect.contains(pointer.0, pointer.1);
            self.paint_pin_chip(
                canvas,
                root,
                rect,
                selected == Some(index),
                hovered,
                title,
                *show_title,
            );
            x += w + PIN_CHIP_GAP;
        }
    }

    pub(crate) fn paint_pin_chip(
        &mut self,
        canvas: &mut Scene,
        root: Affine,
        rect: Rect,
        selected: bool,
        hovered: bool,
        title: &str,
        show_title: bool,
    ) {
        let p = theme::p();
        if selected {
            scene::fill(
                canvas,
                root,
                p.row_selected,
                &scene::rrect(rect.x, rect.y, rect.w, rect.h, CARD_RADIUS),
            );
            scene::stroke(
                canvas,
                root,
                p.accent,
                theme::BORDER_W,
                &scene::rrect(rect.x, rect.y, rect.w, rect.h, CARD_RADIUS),
            );
        } else if hovered {
            scene::fill(
                canvas,
                root,
                p.hover_tint,
                &scene::rrect(rect.x, rect.y, rect.w, rect.h, CARD_RADIUS),
            );
        }
        let (emoji, label) = pin_parts(title);
        let show_label = show_title && !label.is_empty();
        let icon_x = if show_label {
            rect.x + PIN_CHIP_PAD_X
        } else {
            rect.x + (rect.w - PIN_ICON_SIZE) * 0.5
        };
        if let Some(emoji) = emoji {
            let style = theme::TextStyle::new(
                theme::TextMetrics::new(10.0, 12.5),
                theme::FontWeight::Medium,
            );
            let glyph = self.engine.simple_layout(emoji, style);
            scene::draw_layout(
                canvas,
                root,
                &glyph,
                icon_x + (PIN_ICON_SIZE - glyph.width()) * 0.5,
                rect.y + (rect.h - glyph.height()) * 0.5,
                None,
            );
        } else {
            let icon = self.engine.icon_layout(icons::DOCUMENT, PIN_ICON_SIZE);
            scene::draw_layout_first_line(
                canvas,
                root,
                &icon,
                icon_x,
                rect.y + (PIN_CHIP_H - PIN_ICON_SIZE) * 0.5,
                Some(p.text_dim),
            );
        }
        if !show_label {
            return;
        }
        let text_x = icon_x + PIN_ICON_SIZE + 6.0;
        let text_w = (rect.x + rect.w - PIN_CHIP_PAD_X - text_x).max(0.0);
        let text = self.engine.elided(label, theme::role::row(), text_w);
        let text = self.engine.simple_layout(&text, theme::role::row());
        scene::draw_layout_first_line(
            canvas,
            root,
            &text,
            text_x,
            rect.y + (PIN_CHIP_H - theme::role::row().metrics.line_height) * 0.5,
            Some(p.text),
        );
    }

    /// Where the recent-search heading begins in landing content coordinates,
    /// before the shared pixel scroll is applied.
    pub(crate) fn recent_searches_offset(&self) -> f32 {
        let opened = self.landing_opened_count();
        let after_opened = self.opened_rows_offset()
            + if opened == 0 {
                44.0
            } else {
                opened as f32 * self.list.row_height
            };
        after_opened + if opened == 0 { 0.0 } else { 10.0 }
    }

    pub(crate) fn recent_searches_heading_y(&self) -> f32 {
        self.results_top() + self.recent_searches_offset() - self.list.scroll
    }

    pub(crate) fn landing_content_height(&self) -> f32 {
        let before_searches = self.recent_searches_offset();
        if self.shows_recent_queries() {
            before_searches
                + RECENT_HEADING_TO_ROWS
                + self.recent_query_count() as f32 * RECENT_QUERY_STRIDE
        } else {
            before_searches
        }
    }

    pub(crate) fn landing_heading_y(&self) -> f32 {
        self.results_top() + self.pin_block_h()
    }

    pub(crate) fn recent_query_count(&self) -> usize {
        if self.query.is_empty() && self.shows_recent_queries() {
            self.recent_queries.len().min(RECENT_QUERY_LIMIT)
        } else {
            0
        }
    }

    pub(crate) fn move_landing_selection(&mut self, delta: isize) -> bool {
        if self.replacing_results() {
            return false;
        }
        let pin_slots = usize::from(self.landing_pin_count() > 0);
        let opened = self.landing_opened_count();
        let searches = self.recent_query_count();
        let len = pin_slots + opened + searches;
        if len == 0 {
            self.list.selected = 0;
            self.selected_recent_query = None;
            self.selected_pin = None;
            return false;
        }
        let current = if self.selected_pin.is_some() {
            Some(0)
        } else if let Some(index) = self.selected_recent_query {
            Some(pin_slots + opened + index)
        } else if opened > 0 {
            Some(pin_slots + self.list.selected.min(opened - 1))
        } else {
            None
        };
        let next = match current {
            Some(current) => (current as isize + delta).clamp(0, len as isize - 1) as usize,
            None if delta < 0 => len - 1,
            None => 0,
        };
        if pin_slots > 0 && next == 0 {
            self.selected_pin = Some(self.pin_cursor.min(self.landing_pin_count() - 1));
            self.selected_recent_query = None;
        } else if next < pin_slots + opened {
            self.list.selected = next - pin_slots;
            self.selected_pin = None;
            self.selected_recent_query = None;
        } else {
            self.selected_recent_query = Some(next - pin_slots - opened);
            self.selected_pin = None;
        }
        self.ensure_landing_selection_visible();
        let changed = current != Some(next);
        if changed {
            self.remember_current_selection();
        }
        changed
    }

    pub(crate) fn move_pin_horizontal(&mut self, delta: isize) -> bool {
        let pins = self.landing_pin_count();
        if pins == 0 || !self.query.is_empty() {
            return false;
        }
        let next = match self.selected_pin {
            Some(i) => (i as isize + delta).clamp(0, pins as isize - 1) as usize,
            None if delta < 0 => pins - 1,
            None => 0,
        };
        let changed = self.selected_pin != Some(next);
        self.pin_cursor = next;
        self.selected_pin = Some(next);
        self.selected_recent_query = None;
        self.ensure_landing_selection_visible();
        if changed {
            self.remember_current_selection();
        }
        true
    }

    pub(crate) fn ensure_landing_selection_visible(&mut self) {
        let (top, bottom) = if self.selected_pin.is_some() {
            (0.0, self.pin_block_h())
        } else if let Some(index) = self.selected_recent_query {
            let top = self.recent_searches_offset()
                + RECENT_HEADING_TO_ROWS
                + index as f32 * RECENT_QUERY_STRIDE;
            (top, top + RECENT_QUERY_ROW_H)
        } else {
            let top = self.opened_rows_offset() + self.list.selected as f32 * self.list.row_height;
            (top, top + self.list.row_height)
        };
        let viewport_height = self.results_height();
        if top < self.list.scroll {
            self.list.scroll = top;
        } else if bottom > self.list.scroll + viewport_height {
            self.list.scroll = (bottom - viewport_height).max(0.0);
        }
        self.clamp_scroll();
    }

    pub(crate) fn activate_recent_query(&mut self, index: usize) -> bool {
        let Some(text) = self
            .recent_queries
            .get(index)
            .map(|recent| recent.text.clone())
        else {
            return false;
        };
        self.set_query_text(&text);
        self.list.selected = 0;
        self.list.scroll = 0.0;
        self.refresh();
        true
    }

    pub(crate) fn activate_pin(&mut self, index: usize, disposition: Disposition) {
        let Some((_, document, workspace, _)) = self.pinned.get(index) else {
            return;
        };
        let document = *document;
        let workspace = *workspace;
        let profile = self.catalog.owner_of(workspace).or(match &self.scope {
            SearchScope::Global => self.selected_profile,
            SearchScope::Workspace { profile, .. } => Some(*profile),
        });
        let Some(profile) = profile else {
            return;
        };
        self.target = Some(Target::Store {
            profile,
            workspace,
            document: Some(document),
            node: None,
            trashed: false,
            match_text: None,
            disposition,
        });
    }

    pub(crate) fn paint_landing(&mut self, canvas: &mut Scene, root: Affine) {
        let p = theme::p();
        let viewport = self.results_rect();
        if viewport.h <= 0.0 {
            return;
        }
        canvas.push_clip_layer(
            Fill::NonZero,
            root,
            &scene::rect(viewport.x, viewport.y, viewport.w, viewport.h),
        );
        scene::fill(
            canvas,
            root,
            p.panel_bg,
            &scene::rrect(
                CARD_INSET_X,
                viewport.y + CARD_INSET_Y,
                (viewport.w - CARD_INSET_X * 2.0).max(1.0),
                (viewport.h - CARD_INSET_Y * 2.0).max(1.0),
                10.0,
            ),
        );
        if self.landing_pin_count() > 0 {
            let heading = self.engine.simple_layout("PINNED", theme::role::hint());
            scene::draw_layout_first_line(
                canvas,
                root,
                &heading,
                PAD,
                self.pin_heading_y(),
                Some(p.text_dim),
            );
        }
        self.paint_pinned_rows(canvas, root);
        let heading = self
            .engine
            .simple_layout("RECENTLY OPENED", theme::role::hint());
        scene::draw_layout_first_line(
            canvas,
            root,
            &heading,
            PAD,
            self.landing_heading_y() - self.list.scroll,
            Some(p.text_dim),
        );
        if self.page.hits.is_empty() {
            let message = match &self.scope {
                SearchScope::Global => self
                    .selected_profile
                    .and_then(|profile| self.catalog.profile_name(profile))
                    .map(|name| format!("Start typing to search {name}'s workspaces."))
                    .unwrap_or_else(|| "Choose a profile to search its workspaces.".into()),
                SearchScope::Workspace { name, .. } => format!("Start typing to search {name}."),
            };
            let layout = self.engine.simple_layout(&message, theme::role::meta());
            scene::draw_layout_first_line(
                canvas,
                root,
                &layout,
                PAD,
                self.results_top() + self.opened_rows_offset() + 10.0 - self.list.scroll,
                Some(p.text_dim),
            );
        } else {
            self.paint_results(canvas, root);
        }
        if !self.shows_recent_queries() {
            canvas.pop_layer();
            self.paint_scrollbar(canvas, root);
            return;
        }
        let heading_y = self.recent_searches_heading_y();
        let heading = self
            .engine
            .simple_layout("RECENT SEARCHES", theme::role::hint());
        scene::draw_layout_first_line(canvas, root, &heading, PAD, heading_y, Some(p.text_dim));
        for (index, recent) in self
            .recent_queries
            .iter()
            .take(RECENT_QUERY_LIMIT)
            .enumerate()
        {
            let rect = self.recent_query_rect(index);
            if self.selected_recent_query == Some(index) {
                scene::fill(
                    canvas,
                    root,
                    p.row_selected,
                    &scene::rrect(rect.x, rect.y, rect.w, rect.h, CARD_RADIUS),
                );
                scene::stroke(
                    canvas,
                    root,
                    p.accent,
                    theme::BORDER_W,
                    &scene::rrect(rect.x, rect.y, rect.w, rect.h, CARD_RADIUS),
                );
            } else if rect.contains(self.pointer.0, self.pointer.1) {
                scene::fill(
                    canvas,
                    root,
                    p.hover_tint,
                    &scene::rrect(rect.x, rect.y, rect.w, rect.h, CARD_RADIUS),
                );
            }
            let icon = self.engine.icon_layout(icons::SEARCH, 14.0);
            scene::draw_layout_first_line(
                canvas,
                root,
                &icon,
                rect.x + 10.0,
                rect.y + 8.0,
                Some(p.text_dim),
            );
            let text = self
                .engine
                .elided(&recent.text, theme::role::row(), rect.w - 44.0);
            let text = self.engine.simple_layout(&text, theme::role::row());
            scene::draw_layout_first_line(
                canvas,
                root,
                &text,
                rect.x + 34.0,
                rect.y + 6.0,
                Some(p.text),
            );
        }
        canvas.pop_layer();
        self.paint_scrollbar(canvas, root);
    }
}
