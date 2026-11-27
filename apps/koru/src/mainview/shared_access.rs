// SPDX-License-Identifier: MPL-2.0

//! **The strip a shared page wears while this member may not change it**:
//! *View only* for a Viewer, *No longer shared with you* for a former
//! member, with Export copy and Remove copy on the second.
//!
//! The toast said it once and went; the strip is the state the page is in
//! and goes when the state does, the way the *In Trash* band does
//! ([`super::trash`]). It sits at the top of the page, in the editor's own
//! chrome band (`ViewState::chrome_h`), so the rows start below it rather
//! than under it. A state that may still pass (an unconfirmed answer) shows
//! nothing here.
//!
//! **The strip does not decide whether the page can be typed into.** That is
//! the document view's shared read-only flag, set every turn from
//! `Workspace::may_edit_quietly` (`refresh_shared_read_only`), which also
//! covers what the standing alone does not: a page still held while its
//! Store copy is put back after a promotion. Setting the editor's
//! `read_only` from the standing here unlocked exactly that page, and the
//! first key typed into it crashed the window (acceptance round 2,
//! 2026-11-27). While the flag is on the page is the editor's read-only
//! page: no caret, no `+`, no drag grip, no selection bubble.
//!
//! Decided by the user in acceptance, 2026-11-27: a persistent strip rather
//! than a chip, and the caret hidden.

use koru_draw::geometry::Rect;
use koru_draw::{scene, theme};
use koru_i18n::Key as Words;
use koru_ui::button;
use vello::Scene;
use vello::kurbo::Affine;

use super::MainView;
use super::accessibility::persistence::SharedReadOnly;

/// One line of copy and, for a former copy, a row of buttons beside it.
pub(super) const BAND_H: f32 = 44.0;
const PAD: f32 = 16.0;
const GAP: f32 = 10.0;
const TEXT: theme::TextStyle =
    theme::TextStyle::new(theme::text_metrics::SM, theme::FontWeight::Medium);

/// What a press on a strip's button asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BandHit {
    ExportCopy,
    RemoveCopy,
}

/// A strip drawn this frame, for the pointer.
#[derive(Clone, Debug)]
pub(super) struct AccessBand {
    pub rect: Rect,
    pub buttons: Vec<(BandHit, Rect)>,
}

fn words(key: Words) -> &'static str {
    koru_i18n::t(crate::format::lang(), key)
}

/// The room the strip takes above the rows for `kind`. Only the room:
/// whether the page may be typed into is not decided here (see the module
/// docs).
pub(super) fn apply(view: &mut koru_editor::view_state::ViewState, kind: Option<SharedReadOnly>) {
    view.chrome_h = if kind.is_some() { BAND_H } else { 0.0 };
}

impl MainView {
    /// The buttons of a strip in `rect`, laid out from the right.
    fn band_buttons(&mut self, rect: Rect, kind: SharedReadOnly) -> Vec<(BandHit, Rect)> {
        if kind != SharedReadOnly::NoLongerShared {
            return Vec::new();
        }
        let mut right = rect.x + rect.w - PAD;
        let mut buttons = Vec::new();
        for (hit, key) in [
            (BandHit::RemoveCopy, Words::WorkspacesRemoveCopy),
            (BandHit::ExportCopy, Words::SharingExportCopy),
        ] {
            let w = button::button_width(&mut self.engine, words(key));
            let r = Rect::new(right - w, rect.y + (rect.h - button::H) * 0.5, w, button::H);
            right = r.x - GAP;
            buttons.push((hit, r));
        }
        buttons.reverse();
        buttons
    }

    /// Draw the strips the panes asked for this frame, and keep them for
    /// the pointer.
    pub(super) fn draw_access_bands(
        &mut self,
        scene: &mut Scene,
        root: Affine,
        bands: Vec<(Rect, SharedReadOnly)>,
    ) {
        self.access_bands.clear();
        let p = theme::p();
        for (view, kind) in bands {
            let rect = Rect::new(view.x, view.y, view.w, BAND_H.min(view.h));
            scene::fill(
                scene,
                root,
                p.notice_bg,
                &scene::rect(rect.x, rect.y, rect.w, rect.h),
            );
            scene::fill(
                scene,
                root,
                p.notice_fg.multiply_alpha(0.25),
                &scene::rect(rect.x, rect.y + rect.h - 1.0, rect.w, 1.0),
            );
            let buttons = self.band_buttons(rect, kind);
            let icon = koru_draw::icons::EYE;
            let glyph = self.engine.icon_layout(icon, theme::CAPTION_ICON);
            let gx = rect.x + PAD;
            scene::draw_layout(
                scene,
                root,
                &glyph,
                gx,
                rect.y + (rect.h - glyph.height()) * 0.5,
                Some(p.notice_fg),
            );
            let tx = gx + glyph.width() + 8.0;
            let right = buttons
                .first()
                .map_or(rect.x + rect.w - PAD, |(_, b)| b.x - GAP);
            let message = match kind {
                SharedReadOnly::ViewOnly => words(Words::SharingViewOnlyStrip),
                SharedReadOnly::NoLongerShared => words(Words::SharingNoLongerShared),
            };
            let laid = self
                .engine
                .simple_layout_wrapped(message, TEXT, (right - tx).max(80.0));
            scene::draw_layout(
                scene,
                root,
                &laid,
                tx,
                rect.y + (rect.h - laid.height()).max(0.0) * 0.5,
                Some(p.text),
            );
            for (hit, b) in &buttons {
                let key = match hit {
                    BandHit::ExportCopy => Words::SharingExportCopy,
                    BandHit::RemoveCopy => Words::WorkspacesRemoveCopy,
                };
                button::draw_button(
                    scene,
                    root,
                    &mut self.engine,
                    *b,
                    words(key),
                    button::ButtonRole::Secondary,
                    b.contains(self.pointer.0, self.pointer.1),
                    false,
                );
            }
            self.access_bands.push(AccessBand { rect, buttons });
        }
    }

    /// A press on a strip: its button's action, and the rest of the strip
    /// is inert but still ours, so a press does not reach the page below.
    pub(super) fn access_band_mouse_down(&mut self, x: f32, y: f32) -> bool {
        let Some(band) = self
            .access_bands
            .iter()
            .find(|band| band.rect.contains(x, y))
            .cloned()
        else {
            return false;
        };
        let hit = band
            .buttons
            .iter()
            .find(|(_, r)| r.contains(x, y))
            .map(|(hit, _)| *hit);
        let Some(hit) = hit else {
            return true;
        };
        // The window's standing said the membership ended; the Store refuses
        // either for anyone but the former member.
        let Some(workspace) = self.current_workspace() else {
            return true;
        };
        match hit {
            BandHit::ExportCopy => {
                self.ask_pane(koru_workspace_host::PaneRequest::ExportWorkspace(workspace));
            }
            BandHit::RemoveCopy => {
                self.workspace_controller
                    .borrow_mut()
                    .remove_copy(crate::manage::workspaces::catalog_workspace(workspace));
                self.arm_workspaces_poll();
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The strip takes room above the rows and gives it back, and never
    /// touches the page's read-only flag in either direction: a page held
    /// while its Store copy is put back stays locked with no strip showing,
    /// and a page read-only for its own reason stays so under one.
    #[test]
    fn the_strip_takes_the_chrome_band_and_leaves_read_only_alone() {
        let mut view = koru_editor::view_state::ViewState::default();
        apply(&mut view, Some(SharedReadOnly::ViewOnly));
        assert!(!view.read_only);
        assert_eq!(view.chrome_h, BAND_H);
        view.read_only = true;
        apply(&mut view, None);
        assert!(
            view.read_only,
            "a held page was unlocked by the strip going"
        );
        assert_eq!(view.chrome_h, 0.0);
    }
}
