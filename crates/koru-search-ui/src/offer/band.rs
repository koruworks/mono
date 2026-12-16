// SPDX-License-Identifier: MPL-2.0

//! Where the line about pictures and scans sits, and its keys and presses.

use crate::*;

/// The band the line about pictures and scans sits in: two meta lines and
/// their air, the same height in both positions so nothing under it moves
/// as its words change.
pub(crate) const OFFER_BAND_H: f32 = 68.0;

pub(crate) const OFFER_GAP: f32 = 12.0;

/// The primary answer filled, the others quiet — the dialog convention.
pub(crate) fn offer_style(action: offer::LineAction) -> koru_ui::ActionStyle {
    if action.primary() {
        koru_ui::ActionStyle::Primary
    } else if action == offer::LineAction::Stop {
        koru_ui::ActionStyle::Secondary
    } else {
        koru_ui::ActionStyle::Ghost
    }
}

/// **The one line in search about pictures and scans** (OCR Plan 2.5): which
/// line, where it sits, one geometry for drawing and hit-testing, and what
/// pressing it asks. What it says is [`offer::view`]'s.
impl SearchSurface {
    /// The line this page shows, or `None`. Never over the landing page,
    /// a warning, or a page still being replaced; below *No results* only on
    /// the real verdict, not while a workspace is still indexing.
    pub(crate) fn offer_view(&self) -> Option<offer::LineView> {
        if self.query.is_empty() || self.warning_message().is_some() || self.replacing_results() {
            return None;
        }
        let with_results = !self.page.hits.is_empty();
        if !with_results && self.indexing_heading().is_some() {
            return None;
        }
        offer::view(
            koru_i18n::current(),
            self.page.reading.as_ref(),
            self.offer.reader.as_ref(),
            with_results,
        )
    }

    /// The band's height when the line sits below the results, which the
    /// results give up; zero otherwise.
    pub(crate) fn offer_below_results_h(&self) -> f32 {
        if !self.page.hits.is_empty() && self.offer_view().is_some() {
            OFFER_BAND_H
        } else {
            0.0
        }
    }

    /// Where the line is: directly above the footer, always.
    pub(crate) fn offer_band(&self) -> Option<Rect> {
        self.offer_view()?;
        // **One place, whatever the page holds.** It used to sit under the
        // *No results* text and above the footer otherwise, so it jumped
        // between the two as a query gained and lost its results.
        let y = self.viewport.1 - FOOTER_H - OFFER_BAND_H;
        Some(Rect::new(0.0, y, self.results_width(), OFFER_BAND_H))
    }

    /// **The line's one geometry**: the band, the sentence's box, and each
    /// action's button, right-aligned in the band. Drawing and hit-testing
    /// both ask this, so a button is pressable exactly where it is drawn.
    pub(crate) fn offer_layout(&mut self) -> Option<(offer::LineView, Rect, Rect, Vec<Rect>)> {
        let view = self.offer_view()?;
        let band = self.offer_band()?;
        let lang = koru_i18n::current();
        let widths: Vec<f32> = view
            .actions
            .iter()
            .map(|action| {
                koru_ui::ActionButton::new(action.label(lang), offer_style(*action), None)
                    .width(&mut self.engine)
            })
            .collect();
        let right = band.x + band.w - PAD - theme::SCROLLBAR_W;
        let button_y = band.y + (band.h - koru_ui::ActionButton::H) * 0.5;
        let mut x = right;
        let mut buttons: Vec<Rect> = Vec::with_capacity(widths.len());
        for width in widths.iter().rev() {
            x -= width;
            buttons.push(Rect::new(x, button_y, *width, koru_ui::ActionButton::H));
            x -= koru_ui::ActionButton::GAP;
        }
        buttons.reverse();
        let text_right = buttons.first().map_or(right, |first| first.x - OFFER_GAP);
        let text = Rect::new(PAD, band.y, (text_right - PAD).max(1.0), band.h);
        Some((view, band, text, buttons))
    }

    /// The action under `(x, y)`, by the line's own geometry.
    pub(crate) fn offer_action_at(&mut self, x: f32, y: f32) -> Option<usize> {
        let (_, _, _, buttons) = self.offer_layout()?;
        buttons.iter().position(|rect| rect.contains(x, y))
    }

    /// The keyboard's action on the line, while it is one the line still has.
    pub(crate) fn offer_focus(&self) -> Option<usize> {
        let focus = self.offer.focus?;
        let count = self.offer_view().map_or(0, |view| view.actions.len());
        (focus < count).then_some(focus)
    }

    /// **Press an action.** *Not now* takes the line away in both positions at
    /// once; the Store's answer keeps it away. Everything goes to the Store on
    /// the background channel and comes back as the reader's state.
    pub(crate) fn press_offer(&mut self, index: usize) -> bool {
        let Some(view) = self.offer_view() else {
            return false;
        };
        let Some(&action) = view.actions.get(index) else {
            return false;
        };
        if action == offer::LineAction::NotNow {
            if let Some(reading) = self.page.reading.as_mut() {
                reading.offer = false;
            }
            self.offer.focus = None;
        }
        if let Some(command) = self.offer.command(action)
            && self
                .reader
                .as_ref()
                .is_some_and(|reader| reader.request_reader(command))
        {
            self.offer.asked();
        }
        true
    }

    /// Ask for the reader's state when the last answer could put the line on
    /// screen and none is in hand. Never on the frame loop's time: a send on
    /// an unbounded channel.
    pub(crate) fn ask_reader_state(&mut self) {
        if !self
            .offer
            .wants_state(self.page.reading.as_ref(), Instant::now())
        {
            return;
        }
        if self
            .reader
            .as_ref()
            .is_some_and(|reader| reader.request_reader(offer::ReaderCommand::Read))
        {
            self.offer.asked();
        }
    }

    /// The Store answered about the reader. Returns whether the search should
    /// be asked again, because a download just finished and the counts it
    /// carried are no longer true.
    pub(crate) fn reader_answered(
        &mut self,
        result: koru_store_core::errors::Result<koru_store_wire::reader::ReaderState>,
    ) -> bool {
        match result {
            Ok(state) => self.offer.answered(state, Instant::now()),
            Err(error) => {
                self.offer.failed();
                crate::search_debug!(
                    "[Koru][search-reader][pid={}] the reader did not answer: {}",
                    std::process::id(),
                    error.code().as_str(),
                );
                // The terms changed under the line, or the reader cannot be
                // used after all: read the state again and draw what it says.
                if matches!(
                    error.code(),
                    koru_store_core::errors::Code::ReaderTermsChanged
                        | koru_store_core::errors::Code::ReaderUnavailable
                ) && self
                    .reader
                    .as_ref()
                    .is_some_and(|reader| reader.request_reader(offer::ReaderCommand::Read))
                {
                    self.offer.asked();
                }
                false
            }
        }
    }

    /// The line's keys while the keyboard is on it. `None` hands the key
    /// back to the surface, having left the line.
    pub(crate) fn offer_key(&mut self, key: &Key, mods: ModifiersState) -> Option<bool> {
        let focus = self.offer_focus()?;
        let count = self.offer_view().map_or(0, |view| view.actions.len());
        match key {
            Key::Named(NamedKey::Tab) => {
                let next = if mods.shift_key() {
                    focus.checked_sub(1)
                } else {
                    Some(focus + 1).filter(|next| *next < count)
                };
                self.offer.focus = next;
                Some(true)
            }
            Key::Named(NamedKey::ArrowRight) => {
                self.offer.focus = Some((focus + 1).min(count - 1));
                Some(true)
            }
            Key::Named(NamedKey::ArrowLeft) => {
                self.offer.focus = Some(focus.saturating_sub(1));
                Some(true)
            }
            Key::Named(NamedKey::Enter | NamedKey::Space) => Some(self.press_offer(focus)),
            Key::Named(NamedKey::Escape) => {
                self.offer.focus = None;
                Some(true)
            }
            _ => {
                self.offer.focus = None;
                None
            }
        }
    }

    /// Tab from the results reaches the line's first action (Shift+Tab its
    /// last), when the line has any.
    pub(crate) fn enter_offer(&mut self, backwards: bool) -> bool {
        let count = self.offer_view().map_or(0, |view| view.actions.len());
        if count == 0 {
            return false;
        }
        self.offer.focus = Some(if backwards { count - 1 } else { 0 });
        true
    }

    pub(crate) fn paint_offer(&mut self, canvas: &mut Scene, root: Affine) {
        let Some((view, band, text_box, buttons)) = self.offer_layout() else {
            return;
        };
        let p = theme::p();
        let below_results = !self.page.hits.is_empty();
        let _line = inspect::scope(
            "Reading offer",
            "component",
            root,
            scene::rect(band.x, band.y, band.w, band.h),
            |record| {
                record.property(
                    "position",
                    if below_results {
                        "below results"
                    } else {
                        "below no results"
                    },
                    "SearchSurface::offer_band",
                );
                record.property("actions", view.actions.len(), "offer::view");
                record.property("height", OFFER_BAND_H, "OFFER_BAND_H");
                record.property("text role", "meta", "theme::role::meta()");
            },
        );
        // **A band of its own**: the page's ground and a hairline above it.
        // Without the line the offer read as part of the last result, cut off.
        scene::fill(
            canvas,
            root,
            p.panel_bg,
            &scene::rect(band.x, band.y, band.w, band.h),
        );
        scene::fill(
            canvas,
            root,
            p.panel_border,
            &scene::rect(band.x, band.y, band.w, 1.0),
        );
        let style = theme::role::meta();
        let sentence = self
            .engine
            .simple_layout_wrapped(&view.sentence, style, text_box.w);
        let bar_h = if view.fraction.is_some() { 7.0 } else { 0.0 };
        let text_h = sentence.height().min(band.h);
        let text_y = band.y + ((band.h - text_h - bar_h) * 0.5).max(0.0);
        canvas.push_clip_layer(
            Fill::NonZero,
            root,
            &scene::rect(text_box.x, band.y, text_box.w, band.h),
        );
        scene::draw_layout(
            canvas,
            root,
            &sentence,
            text_box.x,
            text_y,
            Some(p.text_dim),
        );
        canvas.pop_layer();
        if let Some(fraction) = view.fraction {
            koru_ui::ProgressBar::new(koru_ui::ProgressMode::Determinate(fraction), Instant::now())
                .draw(
                    canvas,
                    root,
                    Rect::new(text_box.x, text_y + text_h + 4.0, text_box.w, 3.0),
                    Instant::now(),
                    1.0,
                );
        }
        let lang = koru_i18n::current();
        let focus = self.offer_focus();
        for (index, (action, rect)) in view.actions.iter().zip(&buttons).enumerate() {
            koru_ui::ActionButton::new(action.label(lang), offer_style(*action), None)
                .draw_focused(
                    canvas,
                    root,
                    &mut self.engine,
                    *rect,
                    self.offer.hover == Some(index),
                    focus == Some(index),
                );
        }
    }
}
