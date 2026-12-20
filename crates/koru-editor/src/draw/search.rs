// SPDX-License-Identifier: MPL-2.0

//! Find backgrounds share their color and animation across text and inline objects.

use crate::{paragraph::Paragraph, rowlayout, view_state::SearchHighlight};
use koru_draw::{pill::PillCache, theme};
use peniko::{Color, Fill};
use vello::{
    Scene,
    kurbo::{Affine, Rect},
};

/// Paint every local-search range for one prose/source row. Geometry comes
/// from Parley for text and from the visible pill bounds for inline objects.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw_search_highlights(
    scene: &mut Scene,
    root: Affine,
    row: &Paragraph,
    pills: &PillCache,
    ox: f32,
    oy: f32,
    highlights: &[SearchHighlight],
) {
    for highlight in highlights
        .iter()
        .filter(|highlight| highlight.node == row.id && highlight.table_cell.is_none())
    {
        rowlayout::visit_range_rects(row, pills, &highlight.range, |rect| {
            draw_search_rect(scene, root, rect, highlight, ox, oy);
        });
    }
}

/// Shared by prose and rendered table cells.
pub fn draw_search_range(
    scene: &mut Scene,
    root: Affine,
    layout: &parley::Layout<theme::Brush>,
    highlight: &SearchHighlight,
    ox: f32,
    oy: f32,
) {
    rowlayout::visit_layout_range_rects(layout, &highlight.range, |rect| {
        draw_search_rect(scene, root, rect, highlight, ox, oy);
    });
}

fn draw_search_rect(
    scene: &mut Scene,
    root: Affine,
    rect: Rect,
    highlight: &SearchHighlight,
    ox: f32,
    oy: f32,
) {
    let base = theme::selection_color();
    let color = if highlight.active {
        let [r, g, b, a] = base.components;
        Color::new([r * 0.8, g * 0.8, b * 0.8, a])
    } else {
        base
    };
    let grow = highlight
        .activated
        .map(|started| {
            let progress = (std::time::Instant::now()
                .saturating_duration_since(started)
                .as_secs_f32()
                / 0.14)
                .clamp(0.0, 1.0);
            2.0 * (std::f32::consts::PI * progress).sin().max(0.0)
        })
        .unwrap_or(0.0);
    let rect = Rect::new(
        rect.x0 + ox as f64 - grow as f64,
        rect.y0 + oy as f64 - grow as f64,
        rect.x1 + ox as f64 + grow as f64,
        rect.y1 + oy as f64 + grow as f64,
    );
    scene.fill(Fill::NonZero, root, color, None, &rect);
}
