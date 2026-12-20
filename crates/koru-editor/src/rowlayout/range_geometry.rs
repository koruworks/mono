// SPDX-License-Identifier: MPL-2.0

//! Rendered range bounds shared by Find painting and navigation.

use crate::paragraph::Paragraph;
use koru_draw::{pill::PillCache, theme};
use parley::{Affinity, Cursor, Selection};
use vello::kurbo::Rect;

/// Visible row-local bounds for a text range or a whole inline-object anchor.
/// Find painting and reveal navigation must use this same geometry: an anchor
/// selection can be empty even when its inline object is visible.
pub(crate) fn visit_range_rects(
    row: &Paragraph,
    pills: &PillCache,
    range: &std::ops::Range<usize>,
    mut visit: impl FnMut(Rect),
) {
    if range.start >= range.end {
        return;
    }
    // Find stores a label match as the whole anchor range. At a visual-line
    // start Parley can give that zero-width character no selection rect at all.
    // Use the same full bounds as drawing and hit-testing, including descent.
    if let Some(attr) = row
        .runs
        .iter()
        .find_map(|run| (run.range() == *range).then_some(run.pill).flatten())
    {
        super::visit_pills(row, pills, |id, _, _, x, y, w, h| {
            if id == attr {
                visit(Rect::new(
                    x as f64,
                    y as f64,
                    (x + w) as f64,
                    (y + h) as f64,
                ));
            }
        });
        return;
    }
    visit_layout_range_rects(&row.layout, range, visit);
}

pub(crate) fn visit_layout_range_rects(
    layout: &parley::Layout<theme::Brush>,
    range: &std::ops::Range<usize>,
    mut visit: impl FnMut(Rect),
) {
    if range.start >= range.end {
        return;
    }
    let selection = Selection::from_byte_index(layout, range.start, Affinity::Downstream).extend(
        Cursor::from_byte_index(layout, range.end, Affinity::Upstream),
    );
    selection.geometry_with(layout, |bb, _| {
        visit(Rect::new(bb.x0, bb.y0, bb.x1, bb.y1));
    });
}

#[cfg(test)]
mod tests;
