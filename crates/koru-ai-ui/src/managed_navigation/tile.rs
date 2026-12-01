// SPDX-License-Identifier: MPL-2.0
//! **A document a Bot made, as a tile** (Steven, 2026-12-01: "When creating
//! document artifacts, the chat should show a card like this … Ideally it
//! also shows a preview of the content itself"). The approved direction is
//! the Koru Bots canvas's *Artifact card · Tiles*: the page's first screen,
//! small, on a grey band; under it what kind of output it is and its title.
//! Two to a line where the chat is wide enough, one where it is not.
//!
//! **The preview is the host's.** The window draws the page once with the
//! editor's own renderer and hands the drawing over
//! ([`crate::DocumentPreview`]); this replays it, scaled to the tile's sheet.
//! Until one arrives — and for a page that could not be read — the sheet
//! shows the design's grey lines, so a tile never changes height.

use koru_ai_core::{DocumentId, WorkspaceId};
use koru_draw::el::{ElState, FrameCx, Leaf};
use koru_draw::geometry::Rect;
use koru_draw::text::TextEngine;
use koru_draw::{icons, scene, theme, theme::role};
use vello::Scene;
use vello::kurbo::Affine;

use super::Row;
use crate::DocumentPreview;

/// The narrowest chat that lays two tiles side by side.
pub(crate) const TWO_UP_MIN: f32 = 520.0;
/// Between two tiles on one line.
pub(crate) const GAP: f32 = 12.0;
const RADIUS: f32 = 12.0;
/// The grey band the page sits on, and the page sheet's inset in it.
const BAND_H: f32 = 116.0;
const SHEET_X: f32 = 16.0;
const SHEET_TOP: f32 = 14.0;
const SHEET_RADIUS: f32 = 6.0;
/// The words under the band.
const PAD_X: f32 = 14.0;
const PAD_TOP: f32 = 12.0;
const PAD_BOTTOM: f32 = 14.0;
const META_H: f32 = 20.0;
const META_GAP: f32 = 6.0;
const ICON: f32 = 14.0;
const TITLE_LINES: usize = 2;

/// One document's tile, as its row holds it.
#[derive(Clone)]
pub(crate) struct Tile {
    pub document: DocumentId,
    pub workspace: Option<WorkspaceId>,
    /// The newest card naming this document: a later save asks again.
    pub revision: u64,
    /// *Doc*, *Table* or *Task*, in the person's language.
    pub kind: String,
    pub title: String,
    /// Which of the line's two places, and whether the line has two.
    pub col: u8,
    pub two_up: bool,
    pub preview: Option<DocumentPreview>,
}

/// Every tile's height: the band, the kind line and two lines of title, so
/// two tiles on one line always match.
pub(crate) fn height() -> f32 {
    BAND_H + PAD_TOP + META_H + META_GAP + title_line_h() * TITLE_LINES as f32 + PAD_BOTTOM
}

fn title_line_h() -> f32 {
    role::section_heading().metrics.line_height
}

/// The tile's place in the conversation's `area`, at `top`.
pub(crate) fn rect(tile: &Tile, area: Rect, top: f32, height: f32) -> Rect {
    if !tile.two_up {
        return Rect::new(area.x, top, area.w, height);
    }
    let w = ((area.w - GAP) * 0.5).max(1.0);
    Rect::new(area.x + f32::from(tile.col) * (w + GAP), top, w, height)
}

/// The kind's words, from the card's own kind.
pub(crate) fn kind_words(kind: &str, lang: koru_i18n::Lang) -> String {
    use koru_i18n::Key as Words;
    koru_i18n::t(
        lang,
        match kind {
            "table" => Words::BotsArtifactTable,
            "task" => Words::BotsArtifactTask,
            _ => Words::BotsArtifactDoc,
        },
    )
    .to_owned()
}

/// The tile as an element: one button, named by its title and kind, with
/// the shared focus ring; the leaf paints the rest.
pub(super) fn tree(row: &Row, tile: &Tile) -> koru_draw::el::El {
    use koru_draw::el::{Action, Key, Role, col, leaf};
    col("Bot document tile")
        .id(Key::model(row.id.as_u128(), "bot-thread"))
        .radius(theme::Radius::Px(RADIUS))
        .states(&super::THREAD_STATES)
        .child(
            leaf(
                "Document preview",
                Painter {
                    tile: tile.clone(),
                    height: height(),
                },
            )
            .decorative(),
        )
        .hit()
        .focusable()
        .action(Action::Click)
        .semantics(Role::Button)
        .name_text(format!("{}, {}", tile.title, tile.kind))
}

struct Painter {
    tile: Tile,
    height: f32,
}

impl Leaf for Painter {
    fn measure(&self, width: Option<f32>) -> (f32, f32) {
        (width.unwrap_or(1.0), self.height)
    }

    fn paint(
        &self,
        canvas: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        at: Rect,
        _cx: &FrameCx,
        state: ElState,
    ) {
        let p = theme::p();
        let card = scene::rrect(at.x, at.y, at.w, at.h, RADIUS);
        scene::fill(canvas, root, p.bg, &card);
        // The band and the page on it, kept inside the card's corners.
        canvas.push_clip_layer(vello::peniko::Fill::NonZero, root, &card);
        scene::fill(
            canvas,
            root,
            p.code_bg,
            &scene::rect(at.x, at.y, at.w, BAND_H),
        );
        // **Nothing of the page passes the band** (2026-12-01: "The document
        // artifact is overlapping"): the sheet runs past the band's foot so
        // its lower corners never show, and a page's lines with it — this
        // clip ends both at the band's edge.
        canvas.push_clip_layer(
            vello::peniko::Fill::NonZero,
            root,
            &scene::rect(at.x, at.y, at.w, BAND_H),
        );
        let sheet = Rect::new(
            at.x + SHEET_X,
            at.y + SHEET_TOP,
            (at.w - SHEET_X * 2.0).max(1.0),
            BAND_H - SHEET_TOP + SHEET_RADIUS,
        );
        let sheet_shape = scene::rrect(sheet.x, sheet.y, sheet.w, sheet.h, SHEET_RADIUS);
        scene::fill(canvas, root, p.bg, &sheet_shape);
        scene::stroke(canvas, root, p.panel_border, theme::BORDER_W, &sheet_shape);
        let page = Rect::new(sheet.x, sheet.y, sheet.w, BAND_H - SHEET_TOP);
        canvas.push_clip_layer(
            vello::peniko::Fill::NonZero,
            root,
            &scene::rrect(page.x, page.y, page.w, page.h + SHEET_RADIUS, SHEET_RADIUS),
        );
        match &self.tile.preview {
            Some(preview) if preview.page_width > 0.0 => {
                let scale = f64::from(page.w / preview.page_width);
                let place = root
                    * Affine::translate((f64::from(page.x), f64::from(page.y)))
                    * Affine::scale(scale);
                canvas.append(&preview.scene, Some(place));
            }
            _ => sketch(canvas, root, page),
        }
        canvas.pop_layer();
        canvas.pop_layer();
        scene::stroke(
            canvas,
            root,
            p.panel_border,
            theme::BORDER_W,
            &scene::rect(at.x, at.y + BAND_H, at.w, 0.0),
        );
        canvas.pop_layer();
        if state.hovered {
            scene::fill(canvas, root, p.hover_tint, &card);
        }
        scene::stroke(
            canvas,
            root,
            if state.hovered {
                p.control_border
            } else {
                p.panel_border
            },
            theme::BORDER_W,
            &card,
        );
        // The kind, with the document's mark.
        let inner = (at.w - PAD_X * 2.0).max(1.0);
        let mut y = at.y + BAND_H + PAD_TOP;
        let glyph = engine.icon_layout(icons::FILE, ICON);
        let (_, gy) = scene::centre_in(&glyph, Rect::new(at.x + PAD_X, y, ICON, META_H));
        scene::draw_layout(canvas, root, &glyph, at.x + PAD_X, gy, Some(p.text_dim));
        let kind_x = at.x + PAD_X + ICON + 6.0;
        let kind = engine.elided(&self.tile.kind, role::meta(), (inner - ICON - 6.0).max(1.0));
        let kind = engine.simple_layout(&kind, role::meta());
        let (_, ky) = scene::centre_in(&kind, Rect::new(kind_x, y, 1.0, META_H));
        scene::draw_layout(canvas, root, &kind, kind_x, ky, Some(p.text_dim));
        y += META_H + META_GAP;
        let title = title_within(engine, &self.tile.title, inner);
        let title = engine.simple_layout_wrapped(&title, role::section_heading(), inner);
        scene::draw_layout(canvas, root, &title, at.x + PAD_X, y, Some(p.text));
    }
}

/// The design's stand-in for a page not drawn yet: a heading's bar and
/// four lines of text.
fn sketch(canvas: &mut Scene, root: Affine, page: Rect) {
    let p = theme::p();
    let x = page.x + 12.0;
    let w = (page.w - 24.0).max(1.0);
    let mut y = page.y + 12.0;
    let bar = |canvas: &mut Scene, y: f32, fraction: f32, h: f32, color| {
        scene::fill(
            canvas,
            root,
            color,
            &scene::rrect(x, y, w * fraction, h, h * 0.5),
        );
    };
    bar(canvas, y, 0.52, 10.0, p.control_border);
    y += 18.0;
    for fraction in [1.0, 0.94, 1.0, 0.7] {
        bar(canvas, y, fraction, 8.0, p.panel_border);
        y += 16.0;
    }
}

/// `title` cut to what fits on [`TITLE_LINES`] lines at `width`, with `…`
/// where it was cut.
pub(crate) fn title_within(engine: &mut TextEngine, title: &str, width: f32) -> String {
    let lines = |engine: &mut TextEngine, text: &str| {
        engine
            .simple_layout_wrapped(text, role::section_heading(), width)
            .lines()
            .count()
    };
    if lines(engine, title) <= TITLE_LINES {
        return title.to_owned();
    }
    let chars: Vec<char> = title.chars().collect();
    let (mut fits, mut over) = (0, chars.len());
    while over - fits > 1 {
        let mid = (fits + over) / 2;
        let cut: String = chars[..mid].iter().collect::<String>();
        if lines(engine, &format!("{}\u{2026}", cut.trim_end())) <= TITLE_LINES {
            fits = mid;
        } else {
            over = mid;
        }
    }
    let cut: String = chars[..fits].iter().collect();
    format!("{}\u{2026}", cut.trim_end())
}
