// SPDX-License-Identifier: MPL-2.0

//! The frame around the results: the search box, the warning, the footer.

use crate::*;

impl SearchSurface {
    pub(crate) fn warning_h(&self) -> f32 {
        if self.warning_message().is_some() {
            WARNING_H
        } else {
            0.0
        }
    }

    pub(crate) fn query_rect(&self) -> Rect {
        let outline = self.query_outline_rect();
        let icon = self.search_icon_rect();
        let text_x = icon.x + icon.w + QUERY_PAD_X;
        let right = self.sort_rect().x - QUERY_PAD_X;
        Rect::new(
            text_x - koru_ui::text_field::PAD,
            outline.y,
            (right - text_x + koru_ui::text_field::PAD).max(1.0),
            outline.h,
        )
    }

    pub(crate) fn search_icon_rect(&self) -> Rect {
        let outline = self.query_outline_rect();
        Rect::new(
            outline.x + QUERY_PAD_X,
            outline.y + (outline.h - QUERY_ICON_SIZE) * 0.5,
            QUERY_ICON_SIZE,
            QUERY_ICON_SIZE,
        )
    }

    pub(crate) fn query_outline_rect(&self) -> Rect {
        Rect::new(
            QUERY_OUTLINE_INSET,
            QUERY_OUTLINE_INSET,
            (self.results_width() - QUERY_OUTLINE_INSET * 2.0).max(1.0),
            HEADER_H - QUERY_OUTLINE_INSET * 2.0,
        )
    }

    pub(crate) fn profiles_chip_rect(&self) -> Rect {
        Rect::new(PAD, self.viewport.1 - FOOTER_H + 3.0, 180.0, 28.0)
    }

    /// **Where the search is looking**, at the footer's left: the workspace's
    /// name while the search is in one workspace, and the workspaces filter
    /// once it has been widened to all of them. After the profile chip, which
    /// only the wide scope shows.
    pub(crate) fn scope_chip_rect(&self) -> Rect {
        // In one place whatever the scope, so pressing it changes its words
        // and nothing else on the surface.
        let x = if PROFILE_PICKER && matches!(self.scope, SearchScope::Global) {
            let profile = self.profiles_chip_rect();
            profile.x + profile.w + 8.0
        } else {
            PAD
        };
        Rect::new(x, self.viewport.1 - FOOTER_H + 3.0, SCOPE_CHIP_W, 28.0)
    }

    /// *Reset*, beside the scope chip, while a filter is on.
    pub(crate) fn reset_filters_rect(&self) -> Rect {
        let chip = self.scope_chip_rect();
        Rect::new(chip.x + chip.w + 4.0, chip.y, 54.0, chip.h)
    }

    pub(crate) fn sort_rect(&self) -> Rect {
        // **One width, whatever the sort.** It used to collapse to the icon
        // alone on relevance, so choosing a sort moved the filter icon and
        // narrowed the query field under the caret — a control that resizes
        // the thing you are typing in as a side effect of an unrelated menu.
        let outline = self.query_outline_rect();
        Rect::new(
            outline.x + outline.w - QUERY_PAD_X - SORT_CHIP_W,
            (HEADER_H - HEADER_CONTROL_SIZE) * 0.5,
            SORT_CHIP_W,
            HEADER_CONTROL_SIZE,
        )
    }

    /// The header buttons' chips.
    ///
    /// **`Literal`, and both are this surface's own bindings** — resolved
    /// by hand in [`SearchSurface::key`] and written out by hand here, which is
    /// what the registry exists to stop. They are unregistered because this
    /// surface is a layer the table does not have yet: it is a window (and an
    /// overlay) beside the container rather than under it, and its `Ctrl+F`
    /// would have to be declared as sharing a chord with the document's find
    /// bar. Written up in `docs/contributing/techdebt/README.md`; they still go through the seam, so
    /// they turn quiet with every other hint in the app.
    pub(crate) fn tooltip_at(&self, x: f32, y: f32) -> Option<TooltipContent> {
        use koru_keys::{Hinted, Section, show_hint};
        let hint = |text| show_hint(Hinted::Literal(text), Section::Tooltip);
        if self.scope_chip_rect().contains(x, y)
            && (matches!(self.scope, SearchScope::Workspace { .. }) || self.scope_home.is_some())
        {
            let label = if matches!(self.scope, SearchScope::Workspace { .. }) {
                "Search all workspaces"
            } else {
                "Search this workspace only"
            };
            return Some(
                TooltipContent::new(1, self.scope_chip_rect(), label)
                    .above()
                    .with_optional_shortcut(hint("Ctrl+Space")),
            );
        }
        if self.sort_rect().contains(x, y) {
            return Some(
                TooltipContent::new(
                    2,
                    self.sort_rect(),
                    format!("Sort: {}", sort_name(self.sort)),
                )
                .with_optional_shortcut(hint("Ctrl+O")),
            );
        }
        None
    }

    /// Whether the footer is the host's chips rather than the hint line.
    pub fn footer_shows_chips(&self) -> bool {
        !self.footer_chips.is_empty() && !self.replacing_results()
    }

    pub(crate) fn paint_availability_warning(&mut self, canvas: &mut Scene, root: Affine) {
        let Some(message) = self.warning_message().map(str::to_owned) else {
            return;
        };
        let p = theme::p();
        let y = HEADER_H;
        scene::fill(
            canvas,
            root,
            p.notice_bg,
            &scene::rect(0.0, y, self.results_width(), WARNING_H),
        );
        scene::fill(
            canvas,
            root,
            p.notice_fg.multiply_alpha(0.25),
            &scene::rect(0.0, y + WARNING_H - 1.0, self.results_width(), 1.0),
        );
        let icon = self.engine.icon_layout(icons::LINK_SIMPLE_BREAK, 15.0);
        scene::draw_layout_first_line(canvas, root, &icon, PAD, y + 8.0, Some(p.notice_fg));
        let available = (self.results_width() - PAD * 2.0 - icon.width() - 9.0).max(1.0);
        let message = self.engine.elided(&message, theme::role::meta(), available);
        let message = self.engine.simple_layout(&message, theme::role::meta());
        scene::draw_layout_first_line(
            canvas,
            root,
            &message,
            PAD + icon.width() + 9.0,
            y + 7.0,
            Some(p.notice_fg),
        );
    }

    pub(crate) fn paint_header_controls(&mut self, canvas: &mut Scene, root: Affine) {
        let p = theme::p();
        let sort = self.sort_rect();
        // **Named always, tinted only when it was chosen.** The chip says what
        // the order is even at the default, because "last modified" is a claim
        // about the list a reader would otherwise have to infer from the ages
        // in it; the tint keeps its old meaning — you changed something — and
        // so still matches the filter chip beside it.
        let sort_chosen = self.sort != DEFAULT_SORT;
        if sort_chosen || sort.contains(self.pointer.0, self.pointer.1) {
            scene::fill(
                canvas,
                root,
                if sort_chosen { p.chip_bg } else { p.hover_tint },
                &scene::rrect(sort.x, sort.y, sort.w, sort.h, 7.0),
            );
        }
        let sort_ink = if sort_chosen { p.text } else { p.text_dim };
        // One glyph, centred: which ordering is on. No initials beside it.
        let sort_icon = self.engine.icon_layout(sort_glyph(self.sort), 14.0);
        scene::draw_layout_first_line(
            canvas,
            root,
            &sort_icon,
            sort.x + (sort.w - 14.0) * 0.5,
            sort.y + (sort.h - 14.0) * 0.5,
            Some(sort_ink),
        );
    }

    /// The footer's scope chip: where this search is looking, and the way
    /// to change it. In one workspace it names the workspace and a press
    /// widens the search to every workspace (what `Ctrl+Space` does); widened,
    /// it is the workspaces filter, with *Reset* beside it while one is on.
    pub(crate) fn paint_footer_scope(&mut self, canvas: &mut Scene, root: Affine) {
        let p = theme::p();
        let chip = self.scope_chip_rect();
        let hot = chip.contains(self.pointer.0, self.pointer.1);
        let (label, ink) = match &self.scope {
            SearchScope::Workspace { name, .. } => (name.clone(), p.text_dim),
            SearchScope::Global => {
                let total = self.workspace_facets().count();
                // A workspace is on unless it was explicitly excluded within
                // the selected profile scope.
                let excluded = self.excluded_workspace_ids();
                let on = self
                    .workspace_facets()
                    .filter(|facet| {
                        WorkspaceId::parse(&facet.workspace)
                            .is_none_or(|id| !excluded.contains(&id))
                    })
                    .count();
                if on == total {
                    ("All workspaces".to_owned(), p.text_dim)
                } else {
                    (format!("Workspaces {on}/{total}"), p.text)
                }
            }
        };
        let _scope = inspect::scope(
            "Search scope chip",
            "component",
            root,
            scene::rect(chip.x, chip.y, chip.w, chip.h),
            |record| {
                record.property("width", SCOPE_CHIP_W, "SCOPE_CHIP_W");
                record.property(
                    "scope",
                    if matches!(self.scope, SearchScope::Global) {
                        "all workspaces"
                    } else {
                        "one workspace"
                    },
                    "SearchScope",
                );
            },
        );
        if hot || self.menu == SearchMenu::Workspaces || self.filters.active() {
            scene::fill(
                canvas,
                root,
                if self.filters.active() {
                    p.chip_bg
                } else {
                    p.hover_tint
                },
                &scene::rrect(chip.x, chip.y, chip.w, chip.h, 6.0),
            );
        }
        let dot = scene::rrect(chip.x + 8.0, chip.y + 11.0, 6.0, 6.0, 3.0);
        scene::fill(canvas, root, p.accent, &dot);
        let label = self
            .engine
            .elided(&label, theme::role::hint(), (chip.w - 28.0).max(1.0));
        let layout = self.engine.simple_layout(&label, theme::role::hint());
        scene::draw_layout_first_line(
            canvas,
            root,
            &layout,
            chip.x + 20.0,
            scene::centre_y_in(&layout, chip),
            Some(ink),
        );
        if self.filters_resettable() {
            let reset = self.reset_filters_rect();
            let layout = self.engine.simple_layout("Reset", theme::role::hint());
            scene::draw_layout_first_line(
                canvas,
                root,
                &layout,
                reset.x + 9.0,
                scene::centre_y_in(&layout, reset),
                Some(p.accent),
            );
        }
    }

    pub(crate) fn paint_footer(&mut self, canvas: &mut Scene, root: Affine) {
        let p = theme::p();
        let y = self.viewport.1 - FOOTER_H;
        scene::fill(
            canvas,
            root,
            p.panel_bg,
            &scene::rect(0.0, y, self.viewport.0, FOOTER_H),
        );
        scene::fill(
            canvas,
            root,
            p.panel_border,
            &scene::rect(0.0, y, self.viewport.0, 1.0),
        );
        canvas.push_clip_layer(
            Fill::NonZero,
            root,
            &scene::rect(PAD, y, (self.viewport.0 - PAD * 2.0).max(0.0), FOOTER_H),
        );
        if PROFILE_PICKER && matches!(self.scope, SearchScope::Global) {
            self.paint_footer_profile(canvas, root);
        }
        // **The footer holds where the search is looking, and nothing that
        // changes while you type.** It used to swap its contents for a
        // *Searching…* status on every keystroke, and carried key hints for
        // moving and opening that nobody needs to be told (owner,
        // 2026-11-16).
        self.paint_footer_scope(canvas, root);
        canvas.pop_layer();
    }

    pub(crate) fn paint_footer_profile(&mut self, canvas: &mut Scene, root: Affine) {
        let rect = self.profiles_chip_rect();
        let hot = rect.contains(self.pointer.0, self.pointer.1);
        let p = theme::p();
        if hot || self.menu == SearchMenu::Profiles {
            scene::fill(
                canvas,
                root,
                p.hover_tint,
                &scene::rrect(rect.x, rect.y, rect.w, rect.h, 6.0),
            );
        }
        let profile = self.selected_profile;
        let name = profile
            .and_then(|id| self.catalog.profile_name(id))
            .unwrap_or("Choose profile")
            .to_owned();
        let detail = profile
            .map(|id| self.catalog.profile_detail(id))
            .unwrap_or_default()
            .to_owned();
        let palette_key = if detail.is_empty() {
            profile.map(|id| id.to_storage()).unwrap_or_default()
        } else {
            detail
        };
        let avatar = Rect::new(rect.x + 3.0, rect.y + 3.0, 22.0, 22.0);
        profile_picker::draw_avatar(
            canvas,
            root,
            &mut self.engine,
            avatar,
            None,
            &name,
            &palette_key,
            theme::role::hint(),
        );
        let caret_w = 16.0;
        let label_x = avatar.x + avatar.w + 7.0;
        let label = self.engine.elided(
            &name,
            theme::role::hint(),
            (rect.x + rect.w - caret_w - 8.0 - label_x).max(1.0),
        );
        let label = self.engine.simple_layout(&label, theme::role::hint());
        scene::draw_layout_first_line(
            canvas,
            root,
            &label,
            label_x,
            scene::centre_y_in(&label, rect),
            Some(p.text),
        );
        let caret = self.engine.icon_layout(icons::CARET_DOWN, 12.0);
        scene::draw_layout_first_line(
            canvas,
            root,
            &caret,
            rect.x + rect.w - caret_w,
            scene::centre_y_in(&caret, rect),
            Some(p.text_dim),
        );
    }
}
