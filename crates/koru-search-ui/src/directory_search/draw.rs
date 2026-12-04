// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_api_client::directory_roots::{DirectoryEntryKind, DirectoryMatchedField};
use koru_i18n::{Key, current, t};
use koru_ui::button::{ActionButton, ActionStyle};

impl SearchSurface {
    pub(crate) fn directory_status(&self) -> String {
        if self.directory.filtered {
            return t(current(), Key::DirectorySearchFiltered).into();
        }
        if self.directory.pending {
            return t(current(), Key::DirectorySearchPending).into();
        }
        if let Some(error) = &self.directory.error {
            return format!("{}: {error}", t(current(), Key::DirectorySearchFailed));
        }
        if let Some(error) = &self.directory.host_warning {
            return format!("{}: {error}", t(current(), Key::DirectorySearchFailed));
        }
        if let Some(page) = &self.directory.page {
            if page
                .roots
                .iter()
                .any(|root| root.phase == DirectoryIndexPhase::Indexing)
            {
                return t(current(), Key::DirectorySearchIndexing).into();
            }
            if page.roots.iter().any(|root| {
                matches!(
                    root.phase,
                    DirectoryIndexPhase::Failed | DirectoryIndexPhase::Unavailable
                )
            }) {
                return t(current(), Key::DirectorySearchFailed).into();
            }
            if page
                .roots
                .iter()
                .any(|root| root.phase == DirectoryIndexPhase::NotIndexed)
            {
                return t(current(), Key::DirectorySearchNotIndexed).into();
            }
            if !page.hits.is_empty() {
                return String::new();
            }
        }
        t(current(), Key::DirectorySearchEmpty).into()
    }

    pub(crate) fn directory_row_bounds(&self, index: usize) -> Rect {
        let y = self.list.row_y(self.results_top(), index);
        self.result_card_rect(y)
    }

    pub(crate) fn directory_refresh_bounds(&self) -> Option<Rect> {
        self.directory.refresh_rect.map(|mut bounds| {
            bounds.y = self.list.row_y(self.results_top(), self.page.hits.len()) + 6.;
            bounds
        })
    }

    pub(crate) fn paint_directory_row(&mut self, canvas: &mut Scene, root: Affine, index: usize) {
        let bounds = self.directory_row_bounds(index);
        let viewport = self.results_rect();
        if bounds.y + bounds.h <= viewport.y || bounds.y >= viewport.y + viewport.h {
            return;
        }
        let color = theme::p();
        let row = self.result_rows().row(index);
        let x = PAD;
        let y = self.list.row_y(self.results_top(), index);
        if row == Some(ResultRow::DirectoryHeading) {
            let button = ActionButton::new(
                t(current(), Key::DirectorySearchRefresh),
                ActionStyle::Ghost,
                None,
            );
            let width = button
                .width(&mut self.engine)
                .min((bounds.w * 0.48).max(1.));
            let rect = Rect::new(bounds.x + bounds.w - width, y + 6., width, ActionButton::H);
            self.directory.refresh_rect = Some(rect);
            let title_w = (rect.x - x - PAD).max(1.);
            let title = self.engine.elided(
                t(current(), Key::DirectorySearchTitle),
                theme::role::hint(),
                title_w,
            );
            let layout = self.engine.simple_layout(&title, theme::role::hint());
            scene::draw_layout_first_line(canvas, root, &layout, x, y + 10., Some(color.text_dim));
            if !self.directory.filtered && !self.directory.pending {
                button.draw_focused(
                    canvas,
                    root,
                    &mut self.engine,
                    rect,
                    rect.contains(self.pointer.0, self.pointer.1),
                    self.directory.refresh_focused,
                );
            }
            let status = self.directory_status();
            let status = self
                .engine
                .elided(&status, theme::role::meta(), bounds.w - PAD);
            let layout = self.engine.simple_layout(&status, theme::role::meta());
            scene::draw_layout_first_line(canvas, root, &layout, x, y + 36., Some(color.text_dim));
            return;
        }
        let Some(ResultRow::Directory(local)) = row else {
            return;
        };
        let Some(hit) = self
            .directory
            .page
            .as_ref()
            .and_then(|page| page.hits.get(local))
            .cloned()
        else {
            return;
        };
        if index == self.list.selected && self.selected_create.is_none() {
            scene::fill(
                canvas,
                root,
                color.row_selected,
                &scene::rrect(bounds.x, bounds.y, bounds.w, bounds.h, CARD_RADIUS),
            );
            scene::stroke(
                canvas,
                root,
                color.accent,
                theme::BORDER_W,
                &scene::rrect(bounds.x, bounds.y, bounds.w, bounds.h, CARD_RADIUS),
            );
        } else if self.hover == Some(index) {
            scene::fill(
                canvas,
                root,
                color.hover_tint,
                &scene::rrect(bounds.x, bounds.y, bounds.w, bounds.h, CARD_RADIUS),
            );
        }
        let glyph = match hit.kind {
            DirectoryEntryKind::Directory => icons::FOLDER,
            _ => icons::FILE,
        };
        let icon = self.engine.icon_layout(glyph, 16.);
        scene::draw_layout_first_line(canvas, root, &icon, x, y + 9., Some(color.text_dim));
        let text_x = x + 26.;
        let text_w = (bounds.x + bounds.w - text_x - PAD).max(1.);
        let title = self.engine.elided(&hit.name, theme::role::row(), text_w);
        let layout = self.engine.simple_layout(&title, theme::role::row());
        scene::draw_layout_first_line(canvas, root, &layout, text_x, y + 7., Some(color.text));
        let field = match hit.matched_field {
            DirectoryMatchedField::Name => Key::DirectorySearchName,
            DirectoryMatchedField::Contents => Key::DirectorySearchContents,
        };
        // Where the file sits inside its folder, never the folder's own
        // path on disk (the user, 2026-12-03).
        let context = format!("{} · {}", hit.path_label, t(current(), field));
        for (text, offset) in [(context.as_str(), 27.), (hit.snippet.as_str(), 45.)] {
            let text = self.engine.elided(text, theme::role::meta(), text_w);
            let layout = self.engine.simple_layout(&text, theme::role::meta());
            scene::draw_layout_first_line(
                canvas,
                root,
                &layout,
                text_x,
                y + offset,
                Some(color.text_dim),
            );
        }
    }
}
