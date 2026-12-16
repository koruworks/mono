// SPDX-License-Identifier: MPL-2.0

//! The results list, and what stands in its place when there is none.

use crate::*;

pub(crate) fn ai_display_hit(hit: &koru_ai_core::AiSearchHit) -> SearchHit {
    SearchHit {
        workspace: format!("ai:chat:{}", hit.chat_id),
        workspace_name: "Koru AI".into(),
        document: Some(hit.chat_id.to_string()),
        node: Some(hit.block_id.to_string()),
        document_kind: "ai_chat".into(),
        mime: None,
        kind: "ai_chat".into(),
        field: if hit.block_id.as_uuid().is_nil() {
            field::TITLE.into()
        } else {
            field::BODY.into()
        },
        title: hit.chat_title.clone(),
        breadcrumb: "Koru AI".into(),
        breadcrumb_spans: Vec::new(),
        snippet: hit.snippet.clone(),
        spans: hit
            .spans
            .iter()
            .map(|span| koru_store_wire::search::MatchSpan {
                start: span.start,
                end: span.end,
            })
            .collect(),
        lifecycle: Lifecycle::Live,
        trashed_at: None,
        trashed_by: None,
        score: f64::from(hit.score),
        observed_modified_at_ms: None,
        workspace_last_used_at_ms: None,
        page: None,
        picture_name: None,
        list: None,
        task: None,
    }
}

pub(crate) fn relative_age(timestamp_ms: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let seconds = now.saturating_sub(timestamp_ms).max(0) / 1_000;
    match seconds {
        0..=59 => "now".into(),
        60..=3_599 => format!("{}m ago", seconds / 60),
        3_600..=86_399 => format!("{}h ago", seconds / 3_600),
        _ => format!("{}d ago", seconds / 86_400),
    }
}

impl SearchSurface {
    pub(crate) fn results_width(&self) -> f32 {
        self.viewport.0
    }

    pub(crate) fn density_row_height() -> f32 {
        let preferred = match theme::density() {
            theme::Density::Compact => 60.0,
            theme::Density::Normal => ROW_H,
            theme::Density::Comfortable => 78.0,
        };
        preferred.max(ResultContent::minimum_row_height())
    }

    pub(crate) fn visible_hit_count(&self) -> usize {
        if self.query.is_empty() {
            self.landing_opened_count()
        } else {
            self.page.hits.len()
        }
    }

    pub(crate) fn scroll_content_height(&self) -> f32 {
        if self.query.is_empty() {
            self.landing_content_height()
        } else {
            self.page.hits.len() as f32 * self.list.row_height
        }
    }

    pub(crate) fn clamp_scroll(&mut self) {
        let content_height = self.scroll_content_height();
        let viewport_height = self.results_height();
        self.list
            .clamp_scroll_for_content(content_height, viewport_height);
    }

    pub(crate) fn is_title_match(hit: &SearchHit) -> bool {
        // Compared against the constants, not literals: a token renamed in the
        // wire crate is then a compile error here rather than a row that
        // silently stops rendering as a title.
        //
        // A list's name is its title. So is a task's own text: the store
        // titles a task hit with it, and when that is also what matched, one
        // highlighted line says it rather than two lines saying it twice.
        matches!(
            hit.field.as_str(),
            field::TITLE | field::WORKSPACE | field::TASK_LIST
        ) || (hit.task.is_some() && hit.snippet == hit.title)
    }

    /// The row's context line. See [`row_text::context_line`].
    pub(crate) fn result_context(hit: &SearchHit) -> String {
        row_text::context(hit)
    }

    /// **What a screen reader should hear for result `index`**: its title,
    /// where it is, and for a match inside, the words — with the page they
    /// were read from said in words. `None` past the end.
    ///
    /// Public for the host that publishes this surface to accessibility. None
    /// does yet: the in-app modal is published as one named dialog with no
    /// contents (`apps/koru/src/mainview/accessibility/menus.rs`), and the
    /// dedicated window publishes no tree. The sentence is settled here, beside
    /// the row it describes, so the day a host lists the rows it reads it
    /// rather than assembling one of its own.
    pub fn result_accessible_name(&self, index: usize) -> Option<String> {
        let hit = self.page.hits.get(index)?;
        Some(row_text::spoken(
            koru_i18n::current(),
            hit,
            Self::is_title_match(hit),
        ))
    }

    pub(crate) fn result_card_rect(&self, y: f32) -> Rect {
        // The visible gap between the card and scrollbar thumb is exactly the
        // same as the card's left inset. The scrollbar's own inset and width
        // are part of the reserved lane, not extra whitespace.
        let reserved = theme::SCROLLBAR_W + theme::SCROLLBAR_EDGE_CLEAR + CARD_INSET_X;
        Rect::new(
            CARD_INSET_X,
            y + CARD_INSET_Y,
            (self.results_width() - CARD_INSET_X - reserved).max(1.0),
            self.list.row_height - CARD_INSET_Y * 2.0,
        )
    }

    pub(crate) fn profile_workspaces_rect(&self) -> Option<Rect> {
        matches!(&self.scope, SearchScope::Workspace { .. }).then_some(Rect::new(
            PAD,
            self.results_top() + 85.0,
            170.0,
            28.0,
        ))
    }

    pub(crate) fn archived_workspaces_rect(&self) -> Option<Rect> {
        (matches!(&self.scope, SearchScope::Global)
            && !self.archived_only
            && self
                .selected_profile
                .is_some_and(|profile| !self.catalog.archived_workspaces_of(profile).is_empty()))
        .then_some(Rect::new(PAD, self.results_top() + 85.0, 220.0, 28.0))
    }

    pub(crate) fn deleted_pages_rect(&self) -> Rect {
        let y = if self.profile_workspaces_rect().is_some()
            || self.archived_workspaces_rect().is_some()
        {
            self.results_top() + 113.0
        } else {
            self.results_top() + 85.0
        };
        Rect::new(PAD, y, 190.0, 28.0)
    }

    pub(crate) fn results_height(&self) -> f32 {
        // The line about pictures and scans sits below the list and the list
        // gives it its band, so the last row is never drawn under it.
        (self.viewport.1 - self.results_top() - FOOTER_H - self.offer_below_results_h()).max(0.0)
    }

    /// Put the places the query names at the head of a fresh page.
    pub(crate) fn lead_with_places(&mut self) {
        let query = self.query.raw_text().to_owned();
        let scoped = match &self.scope {
            SearchScope::Workspace { workspace, .. } => Some(*workspace),
            SearchScope::Global => None,
        };
        let mut found = Vec::new();
        for place in &self.places {
            if scoped.is_some_and(|workspace| workspace != place.workspace) {
                continue;
            }
            let Some(spans) = place_spans(&place.name, &query) else {
                continue;
            };
            found.push(SearchHit {
                workspace: place.workspace.to_storage(),
                workspace_name: String::new(),
                document: None,
                node: None,
                document_kind: String::new(),
                mime: None,
                kind: field::TASK_LIST.to_owned(),
                field: field::TASK_LIST.to_owned(),
                title: place.name.clone(),
                breadcrumb: String::new(),
                breadcrumb_spans: Vec::new(),
                snippet: place.name.clone(),
                spans,
                lifecycle: Lifecycle::Live,
                trashed_at: None,
                trashed_by: None,
                score: f64::MAX,
                observed_modified_at_ms: None,
                workspace_last_used_at_ms: None,
                page: None,
                picture_name: None,
                list: Some(koru_store_wire::search::ListHit {
                    id: place.id.clone(),
                    color: None,
                    path: Vec::new(),
                }),
                task: None,
            });
        }
        if !found.is_empty() {
            found.append(&mut self.page.hits);
            self.page.hits = found;
        }
    }

    /// The place a hit stands for, if it stands for one.
    pub(crate) fn place_of(&self, hit: &SearchHit) -> Option<&Place> {
        let list = hit.list.as_ref()?;
        self.places.iter().find(|place| place.id == list.id)
    }

    /// CREATE is drawn while the host gave rows and there is something typed
    /// to make them from — never over the landing page.
    pub(crate) fn create_shown(&self) -> bool {
        !self.create_rows.is_empty() && !self.query.is_empty()
    }

    /// The group's height: heading, rows, and the gap before the results.
    pub(crate) fn create_block_h(&self) -> f32 {
        if self.create_shown() {
            CREATE_HEADING_H + self.create_rows.len() as f32 * self.list.row_height + CREATE_GAP
        } else {
            0.0
        }
    }

    /// Where the group sits: between the header band and the results.
    pub(crate) fn create_rect(&self) -> Rect {
        let h = self.create_block_h();
        Rect::new(0.0, self.results_top() - h, self.results_width(), h)
    }

    pub(crate) fn create_row_rect(&self, row: usize) -> Rect {
        let band = self.create_rect();
        self.result_card_rect(band.y + CREATE_HEADING_H + row as f32 * self.list.row_height)
    }

    pub(crate) fn create_row_at(&self, y: f32) -> Option<usize> {
        if !self.create_shown() {
            return None;
        }
        let band = self.create_rect();
        let top = band.y + CREATE_HEADING_H;
        if y < top || y >= top + self.create_rows.len() as f32 * self.list.row_height {
            return None;
        }
        Some(((y - top) / self.list.row_height) as usize)
    }

    pub(crate) fn results_top(&self) -> f32 {
        let base = HEADER_H + self.warning_h();
        if self.query.is_empty() {
            base + LANDING_INSET
        } else {
            // The CREATE group leads the results, so the results begin under it.
            base + self.create_block_h()
        }
    }

    pub(crate) fn results_rect(&self) -> Rect {
        Rect::new(
            0.0,
            self.results_top(),
            self.results_width(),
            self.results_height(),
        )
    }

    pub(crate) fn scrollbar(&self) -> Option<ListScrollbar> {
        self.list.scrollbar_for_content(
            self.scroll_content_height(),
            self.results_height(),
            self.results_top(),
            theme::SCROLLBAR_MIN_THUMB,
        )
    }

    pub(crate) fn scrollbar_rect(&self) -> Option<Rect> {
        self.scrollbar().map(|bar| {
            bar.thumb_rect(
                self.results_width() - theme::SCROLLBAR_EDGE_CLEAR - theme::SCROLLBAR_W,
                theme::SCROLLBAR_W,
            )
        })
    }

    pub(crate) fn in_scrollbar_gutter(&self, x: f32, y: f32) -> bool {
        self.scrollbar().is_some()
            && self.results_rect().contains(x, y)
            && x >= self.results_width() - theme::SCROLLBAR_EDGE_CLEAR - theme::SCROLLBAR_GUTTER_W
    }

    /// **The one empty page that is not an answer.**
    ///
    /// While a workspace this query covers is still being indexed, no hits is a
    /// progress report rather than a verdict. It used to be drawn as *No
    /// current matches. Updating 15 workspace(s)…* — one line, and the half a
    /// person reads first is the half that says there is nothing. Reported as
    /// "searching by hashtag is not working" against a store that had restarted
    /// onto a schema bump: the whole index was being rebuilt, and the document
    /// carrying the tag was not reached for another two minutes.
    ///
    /// `None` once every workspace in scope is current — which is when
    /// [`paint_empty_results`](Self::paint_empty_results), the real verdict with
    /// the places left to look, takes over.
    pub(crate) fn indexing_heading(&self) -> Option<String> {
        match self.page.updating_workspaces.len() {
            0 => None,
            1 => Some("Still indexing one workspace…".to_owned()),
            many => Some(format!("Still indexing {many} workspaces…")),
        }
    }

    /// **The other empty page that is not an answer** (OCR Plan 3.3): while
    /// pictures and PDFs in this query's scope are still being read on this
    /// computer, no hits is *Still reading N of M pictures and PDFs. Results
    /// appear as they are read.* — the same rule as
    /// [`indexing_heading`](Self::indexing_heading), for the same reason. The
    /// heading and the line under it, in the surface's language; `None` once
    /// nothing in scope is left to read here, which is when the real verdict
    /// takes over. What `N` counts is [`offer::left`].
    pub(crate) fn reading_heading(&self) -> Option<(String, String)> {
        if self.query.is_empty() || self.warning_message().is_some() {
            return None;
        }
        offer::empty_progress(
            koru_i18n::current(),
            self.page.reading.as_ref(),
            self.offer.reader.as_ref(),
        )
    }

    /// Whether an empty page is the verdict, with its places left to look —
    /// and so whether those links are there to be pressed. Not while a
    /// workspace is indexing or something is still being read.
    pub(crate) fn empty_page_is_verdict(&self) -> bool {
        self.indexing_heading().is_none() && self.reading_heading().is_none()
    }

    /// One painter for both progress pages: the heading, and under it the
    /// line saying the page will change on its own.
    pub(crate) fn paint_indexing(
        &mut self,
        canvas: &mut Scene,
        root: Affine,
        heading: &str,
        detail: &str,
    ) {
        let p = theme::p();
        let title = self.engine.simple_layout(
            heading,
            theme::role::row().with_weight(theme::FontWeight::Bold),
        );
        scene::draw_layout_first_line(
            canvas,
            root,
            &title,
            PAD,
            self.results_top() + 34.0,
            Some(p.text),
        );
        // Says the two things the single line did not: that nothing has matched
        // *yet*, and that the page will change on its own.
        let detail = self.engine.simple_layout(detail, theme::role::meta());
        scene::draw_layout_first_line(
            canvas,
            root,
            &detail,
            PAD,
            self.results_top() + 60.0,
            Some(p.text_dim),
        );
    }

    pub(crate) fn paint_empty_results(&mut self, canvas: &mut Scene, root: Affine) {
        let p = theme::p();
        let title = if self.filters.active() {
            "Nothing here — every workspace with a match is filtered out."
        } else if self.lifecycle == LifecycleFilter::Live && self.archived_only {
            "No results in archived workspaces"
        } else if self.lifecycle == LifecycleFilter::Live {
            if matches!(&self.scope, SearchScope::Workspace { .. }) {
                "No results in this workspace"
            } else {
                "No results"
            }
        } else {
            "No results in deleted pages"
        };
        let title = self.engine.simple_layout(
            title,
            theme::role::row().with_weight(theme::FontWeight::Bold),
        );
        scene::draw_layout_first_line(
            canvas,
            root,
            &title,
            PAD,
            self.results_top() + 34.0,
            Some(p.text),
        );

        if self.filters.active() {
            let context = self.engine.simple_layout(
                "Turn one back on, or reset the filters.",
                theme::role::meta(),
            );
            scene::draw_layout_first_line(
                canvas,
                root,
                &context,
                PAD,
                self.results_top() + 60.0,
                Some(p.text_dim),
            );
        } else if self.lifecycle == LifecycleFilter::Live {
            // **Search looks in the workspace you are in.** When that finds
            // nothing, say how to look further, with the key.
            let widen_copy = match koru_keys::show_hint(
                koru_keys::Hinted::Literal("Ctrl+Space"),
                koru_keys::Section::Tooltip,
            ) {
                Some(chord) => format!("Press {chord} to search all your workspaces."),
                None => "Search all your workspaces, or include deleted pages.".to_owned(),
            };
            let context_copy = if self.archived_only {
                "Some results may be in your deleted pages."
            } else if matches!(&self.scope, SearchScope::Workspace { .. }) {
                widen_copy.as_str()
            } else if self.archived_workspaces_rect().is_some() {
                "Some results may be in archived workspaces or deleted pages."
            } else {
                "Some results may be in your deleted pages."
            };
            let context = self.engine.simple_layout(context_copy, theme::role::meta());
            scene::draw_layout_first_line(
                canvas,
                root,
                &context,
                PAD,
                self.results_top() + 60.0,
                Some(p.text_dim),
            );
            if let Some(rect) = self.profile_workspaces_rect() {
                let action = self
                    .engine
                    .simple_layout("Search all workspaces", theme::role::row());
                scene::draw_layout_first_line(
                    canvas,
                    root,
                    &action,
                    rect.x,
                    rect.y + 4.0,
                    Some(p.accent),
                );
            }
            if let Some(rect) = self.archived_workspaces_rect() {
                let action = self
                    .engine
                    .simple_layout("Search archived workspaces", theme::role::row());
                scene::draw_layout_first_line(
                    canvas,
                    root,
                    &action,
                    rect.x,
                    rect.y + 4.0,
                    Some(p.accent),
                );
            }
            let action = self
                .engine
                .simple_layout("Search deleted pages", theme::role::row());
            scene::draw_layout_first_line(
                canvas,
                root,
                &action,
                self.deleted_pages_rect().x,
                self.deleted_pages_rect().y + 4.0,
                Some(p.accent),
            );
        }
    }

    /// The CREATE group: its heading and the host's rows, each a card like a
    /// hit's — the glyph, *{title} "{query}"* in the row role, the subtitle
    /// under it in the meta role.
    pub(crate) fn paint_create(&mut self, canvas: &mut Scene, root: Affine) {
        let p = theme::p();
        let band = self.create_rect();
        let heading = self.engine.simple_layout("CREATE", theme::role::hint());
        scene::draw_layout_first_line(canvas, root, &heading, PAD, band.y + 6.0, Some(p.text_dim));
        let query = self.query.raw_text().trim().to_owned();
        let rows = self.create_rows.clone();
        for (index, row) in rows.iter().enumerate() {
            let card = self.create_row_rect(index);
            if self.selected_create == Some(index) {
                scene::fill(
                    canvas,
                    root,
                    p.row_selected,
                    &scene::rrect(card.x, card.y, card.w, card.h, CARD_RADIUS),
                );
                scene::stroke(
                    canvas,
                    root,
                    p.accent,
                    theme::BORDER_W,
                    &scene::rrect(card.x, card.y, card.w, card.h, CARD_RADIUS),
                );
            } else if self.hover_create == Some(index) {
                scene::fill(
                    canvas,
                    root,
                    p.hover_tint,
                    &scene::rrect(card.x, card.y, card.w, card.h, CARD_RADIUS),
                );
            }
            let y = card.y - CARD_INSET_Y;
            let icon = self.engine.icon_layout(row.icon, 16.0);
            scene::draw_layout_first_line(canvas, root, &icon, PAD, y + 10.0, Some(p.text_dim));
            let content_x = PAD + 26.0;
            let content_w = (card.x + card.w - content_x - 8.0).max(1.0);
            let title = format!("{} \u{201c}{query}\u{201d}", row.title);
            let title = self.engine.elided(&title, theme::role::row(), content_w);
            let title = self.engine.simple_layout(&title, theme::role::row());
            scene::draw_layout_first_line(canvas, root, &title, content_x, y + 9.0, Some(p.text));
            let subtitle = self
                .engine
                .elided(&row.subtitle, theme::role::meta(), content_w);
            let subtitle = self.engine.simple_layout(&subtitle, theme::role::meta());
            scene::draw_layout_first_line(
                canvas,
                root,
                &subtitle,
                content_x,
                y + 34.0,
                Some(p.text_dim),
            );
        }
    }

    pub(crate) fn paint_results(&mut self, canvas: &mut Scene, root: Affine) {
        let p = theme::p();
        let width = self.results_width();
        let viewport = self.results_rect();
        if viewport.h <= 0.0 {
            return;
        }
        let text_width =
            (width - PAD * 2.0 - theme::SCROLLBAR_W - theme::SCROLLBAR_EDGE_CLEAR).max(0.0);
        let nested = self.query.is_empty();
        if !nested {
            scene::fill(
                canvas,
                root,
                p.panel_bg,
                &scene::rrect(
                    CARD_INSET_X,
                    viewport.y + CARD_INSET_Y,
                    (width - CARD_INSET_X * 2.0).max(1.0),
                    (viewport.h - CARD_INSET_Y * 2.0).max(1.0),
                    10.0,
                ),
            );
            canvas.push_clip_layer(
                Fill::NonZero,
                root,
                &scene::rect(viewport.x, viewport.y, viewport.w, viewport.h),
            );
        }
        for index in 0..self.visible_hit_count() {
            let hit = self.page.hits[index].clone();
            let top = self.results_top()
                + if self.query.is_empty() {
                    self.opened_rows_offset()
                } else {
                    0.0
                };
            let y = self.list.row_y(top, index);
            if y + self.list.row_height <= viewport.y || y >= viewport.y + viewport.h {
                continue;
            }
            // **One record per row in the inspector**, so the card, the icon
            // and the three lines read as one result's parts in F12 rather
            // than as loose runs under the modal.
            let row = self.result_card_rect(y);
            let _row = inspect::scope(
                "Search result",
                "part",
                root,
                scene::rect(row.x, row.y, row.w, row.h),
                |record| {
                    record.property("field", hit.field.clone(), "store hit");
                    if let Some(page) = hit.page {
                        record.property("page", page, "store hit");
                    }
                },
            );
            if index == self.list.selected
                && self.selected_pin.is_none()
                && self.selected_recent_query.is_none()
                && self.selected_create.is_none()
            {
                let card = self.result_card_rect(y);
                scene::fill(
                    canvas,
                    root,
                    p.row_selected,
                    &scene::rrect(card.x, card.y, card.w, card.h, CARD_RADIUS),
                );
                scene::stroke(
                    canvas,
                    root,
                    p.accent,
                    theme::BORDER_W,
                    &scene::rrect(card.x, card.y, card.w, card.h, CARD_RADIUS),
                );
            } else if self.hover == Some(index) {
                let card = self.result_card_rect(y);
                scene::fill(
                    canvas,
                    root,
                    p.hover_tint,
                    &scene::rrect(card.x, card.y, card.w, card.h, CARD_RADIUS),
                );
            }
            let title_match = Self::is_title_match(&hit);
            let content = ResultContent::new(self.list.row_height, title_match);
            let glyph = if self.ai_targets.contains_key(&hit_key(&hit)) {
                icons::SPARKLE
            } else if hit.task.is_some() {
                // A task wears the Tasks icon, so it reads as a task before
                // a word of it is read.
                icons::CHECK_SQUARE_OFFSET
            } else if hit.kind == "workspace" {
                icons::FOLDER
            } else if hit.document_kind == "file" {
                koru_ui::file_icon::FileIcon::new(hit.mime.as_deref(), Some(&hit.title)).glyph()
            } else {
                icons::DOCUMENT
            };
            let place = self.place_of(&hit).map(|place| (place.glyph, place.face));
            if let Some((_, Some(face))) = place {
                // A Bot draws its face, the initial its name gives it.
                let side = 18.0;
                let line = self.engine.simple_layout(" ", theme::role::row());
                let top = y + content.title + (line.height() - side) * 0.5;
                koru_draw::face::Face::new(face, &hit.title).draw(
                    canvas,
                    root,
                    &mut self.engine,
                    koru_draw::geometry::Rect::new(PAD - 1.0, top, side, side),
                );
            } else if let Some((place, None)) = place {
                // A place the host named draws the glyph the host gave it.
                let icon = self.engine.icon_layout(place, 16.0);
                scene::draw_layout_first_line(
                    canvas,
                    root,
                    &icon,
                    PAD,
                    y + content.title,
                    Some(p.text_dim),
                );
            } else if let Some(list) = &hit.list {
                // **A list draws its color square**, the rail's own mark for
                // a list, in the slot a document's glyph takes.
                let color = list
                    .color
                    .as_deref()
                    .and_then(theme::accent_tone)
                    .map(|tone| tone.swatch)
                    .unwrap_or(p.text_dim);
                let line = self.engine.simple_layout(" ", theme::role::row());
                let side = LIST_SWATCH;
                let _mark = koru_draw::inspect::scope(
                    "SearchListSwatch",
                    "part",
                    root,
                    scene::rect(
                        PAD,
                        y + content.title,
                        16.0,
                        scene::first_line_height(&line),
                    ),
                    |record| {
                        record.property("side", "LIST_SWATCH", "koru-search-ui");
                        record.property(
                            "color",
                            list.color.clone().unwrap_or_else(|| "none".to_owned()),
                            "the list's accent token",
                        );
                    },
                );
                scene::fill(
                    canvas,
                    root,
                    color,
                    &scene::rrect(
                        PAD + (16.0 - side) * 0.5,
                        y + content.title + (scene::first_line_height(&line) - side) * 0.5,
                        side,
                        side,
                        side * 0.25,
                    ),
                );
            } else {
                let icon = self.engine.icon_layout(glyph, 16.0);
                scene::draw_layout_first_line(
                    canvas,
                    root,
                    &icon,
                    PAD,
                    y + content.title,
                    Some(p.text_dim),
                );
            }
            let content_x = PAD + 26.0;
            let content_width = (text_width - 26.0).max(0.0);
            if title_match {
                draw_highlighted_line(
                    canvas,
                    root,
                    &mut self.engine,
                    &hit.snippet,
                    hit.spans.iter().map(|span| Span {
                        start: span.start,
                        end: span.end,
                    }),
                    content_x,
                    y + content.title,
                    content_width,
                    theme::role::row(),
                    p.text,
                    p.text,
                    p.highlights[0].1,
                );
            } else {
                let title = self
                    .engine
                    .elided(&hit.title, theme::role::row(), content_width);
                let title = self.engine.simple_layout(&title, theme::role::row());
                scene::draw_layout_first_line(
                    canvas,
                    root,
                    &title,
                    content_x,
                    y + content.title,
                    Some(p.text),
                );
            }
            let mut context = Self::result_context(&hit);
            let mut context_offset = 0;
            if self.sort == SearchSort::ObservedModified
                && let Some(modified) = hit.observed_modified_at_ms
            {
                let prefix = format!("{} · ", relative_age(modified));
                context_offset = prefix.len();
                context = format!("{prefix}{context}");
            }
            let context_y = y + content.context;
            draw_highlighted_line(
                canvas,
                root,
                &mut self.engine,
                &context,
                // A list's path is this surface's own sentence, so the
                // store's spans over its breadcrumb do not index into it.
                hit.breadcrumb_spans
                    .iter()
                    .filter(|_| hit.list.is_none())
                    .map(|span| Span {
                        start: span.start + context_offset,
                        end: span.end + context_offset,
                    }),
                content_x,
                context_y,
                content_width,
                theme::role::meta(),
                p.text_dim,
                p.text_dim,
                p.highlights[0].1,
            );
            if !title_match {
                self.paint_snippet_line(
                    canvas,
                    root,
                    &hit,
                    content_x,
                    y + content.snippet,
                    content_width,
                );
            }
        }
        let now = Instant::now();
        for (original_index, hit) in &self.exiting_hits {
            if self.query.is_empty() && *original_index >= LANDING_OPENED_LIMIT {
                continue;
            }
            let key = hit_key(hit);
            let Some(progress) = self.exiting.progress(&key, now) else {
                continue;
            };
            let progress = progress.clamp(0.0, 1.0);
            let collapse = ((progress - 0.38) / 0.62).clamp(0.0, 1.0);
            let y = self.list.row_y(viewport.y, *original_index) - self.list.row_height * collapse;
            let alpha = (1.0 - collapse).max(0.0);
            let text = self
                .engine
                .elided(&hit.title, theme::role::row(), text_width - 26.0);
            let text = self.engine.simple_layout(&text, theme::role::row());
            scene::draw_layout_first_line(
                canvas,
                root,
                &text,
                PAD + 26.0,
                y + 9.0,
                Some(p.text_dim.with_alpha(alpha)),
            );
            scene::fill(
                canvas,
                root,
                p.text_dim.with_alpha(alpha * 0.6),
                &scene::rect(PAD + 26.0, y + 18.0, text.width(), 1.0),
            );
        }
        if !nested {
            canvas.pop_layer();
        }

        if !self.query.is_empty() {
            self.paint_scrollbar(canvas, root);
        }
    }

    /// A content match's third line: the page its words were read from, when
    /// the hit names one, then the snippet.
    ///
    /// **The snippet is drawn exactly as it came**, its highlight ranges
    /// untouched, in the width the page leaves. The page is its own run ahead
    /// of it, never text glued onto the snippet — `row_text`'s note says why.
    /// Returns where the snippet began, which is what a test asks.
    pub(crate) fn paint_snippet_line(
        &mut self,
        canvas: &mut Scene,
        root: Affine,
        hit: &SearchHit,
        x: f32,
        y: f32,
        width: f32,
    ) -> f32 {
        let p = theme::p();
        let style = theme::role::meta();
        let mut snippet_x = x;
        let mut snippet_width = width;
        if row_text::is_picture(hit) {
            // **The picture mark**: a small muted glyph, then the picture's
            // name only when a person gave it one. Its own runs, ahead of the
            // snippet, for the reason the page is (`row_text`'s note): the
            // snippet's ranges stay the store's.
            let icon = self.engine.icon_layout(icons::IMAGE, PICTURE_MARK_SIZE);
            let named = row_text::picture_name(hit).map(str::to_owned);
            let mark_width = icon.width() + PICTURE_MARK_GAP;
            let name = named.as_deref().map(|name| {
                let name = self
                    .engine
                    .elided(name, style, (width - mark_width).max(1.0) * 0.5);
                (
                    self.engine.simple_layout(&name, style),
                    self.engine.simple_layout(row_text::SEPARATOR, style),
                )
            });
            let lead = mark_width
                + name.as_ref().map_or(0.0, |(name, separator)| {
                    name.full_width() + separator.full_width()
                });
            let _mark = inspect::scope(
                "Picture mark",
                "part",
                root,
                scene::rect(x, y, lead.min(width), style.metrics.line_height),
                |record| {
                    record.property("named", named.is_some(), "store hit");
                    record.property("glyph", "icons::IMAGE", "koru_draw::icons");
                    record.property("color", "text_dim", "theme::p().text_dim");
                    record.property("text role", "meta", "theme::role::meta()");
                },
            );
            scene::draw_layout_first_line(canvas, root, &icon, x, y, Some(p.text_dim));
            if let Some((name, separator)) = &name {
                let name_x = x + mark_width;
                scene::draw_layout_first_line(canvas, root, name, name_x, y, Some(p.text_dim));
                scene::draw_layout_first_line(
                    canvas,
                    root,
                    separator,
                    name_x + name.full_width(),
                    y,
                    Some(p.text_dim),
                );
            }
            let lead = lead.min(width);
            snippet_x = x + lead;
            snippet_width = (width - lead).max(0.0);
        } else if let Some(label) = row_text::page_label(koru_i18n::current(), hit) {
            let label = self.engine.elided(&label, style, width);
            let label = self.engine.simple_layout(&label, style);
            let separator = self.engine.simple_layout(row_text::SEPARATOR, style);
            // `full_width`, not `width`: the separator's trailing space is
            // part of the gap before the snippet, and `width` drops it.
            let label_width = label.full_width();
            let lead = label_width + separator.full_width();
            let _prefix = inspect::scope(
                "Page prefix",
                "part",
                root,
                scene::rect(x, y, lead.min(width), style.metrics.line_height),
                |record| {
                    record.property("page", hit.page.unwrap_or_default(), "store hit");
                    record.property("text role", "meta", "theme::role::meta()");
                },
            );
            scene::draw_layout_first_line(canvas, root, &label, x, y, Some(p.text_dim));
            scene::draw_layout_first_line(
                canvas,
                root,
                &separator,
                x + label_width,
                y,
                Some(p.text_dim),
            );
            snippet_x = x + lead;
            snippet_width = (width - lead).max(0.0);
        }
        draw_highlighted_line(
            canvas,
            root,
            &mut self.engine,
            &hit.snippet,
            hit.spans.iter().map(|span| Span {
                start: span.start,
                end: span.end,
            }),
            snippet_x,
            y,
            snippet_width,
            style,
            p.text_dim,
            p.text,
            p.highlights[0].1,
        );
        snippet_x
    }

    pub(crate) fn paint_scrollbar(&self, canvas: &mut Scene, root: Affine) {
        if let Some(thumb) = self.scrollbar_rect() {
            // Shown while the pointer moves over the results.
            let area = Rect::new(0.0, 0.0, self.results_width(), self.viewport.1);
            let shown = koru_draw::scrollbar::reveal::reveal(root, area, false);
            if shown > 0.0 {
                scene::fill(
                    canvas,
                    root,
                    theme::p().scrollbar_thumb.multiply_alpha(shown),
                    &scene::rrect(thumb.x, thumb.y, thumb.w, thumb.h, thumb.w * 0.5),
                );
            }
        }
    }
}
