// SPDX-License-Identifier: MPL-2.0

use super::*;

/// Semantic pointer anchors read from already-shaped rows. Text uses a byte and
/// wrap affinity; pictures use fractions. Whitespace stays attached to a row.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PointerAnchor {
    Text {
        node: NodeId,
        byte: u32,
        downstream: bool,
        x: f32,
        y: f32,
    },
    Picture {
        node: NodeId,
        x: f32,
        y: f32,
    },
    Whitespace {
        before: Option<NodeId>,
        after: Option<NodeId>,
        x: f32,
        y: f32,
    },
}

pub fn content_pointer_at(
    body: &Body,
    view: &crate::ViewState,
    x: f32,
    y: f32,
) -> Option<PointerAnchor> {
    view.prepared_layout.as_ref()?;
    let doc_y = y + view.scroll;
    let index = body.rows.partition_point(|row| row.y + row.height <= doc_y);
    let space = whitespace_at(body, view, x, doc_y)?;
    let Some(row) = body.rows.get(index) else {
        return Some(space);
    };
    if doc_y < row.y {
        return Some(space);
    }
    if row.dirty || row.shaped == 0 || row.composition.is_some() {
        return None;
    }
    let x = x - view.content_x;

    if let Some(image) = &row.image {
        let width = view.view_mode.effective_w(view.viewport.0);
        let (left, w, h) = rowlayout::image_display_box(image, row.align, width);
        if w > 0. && h > 0. && Rect::new(left, row.y, w, h).contains(x, doc_y) {
            return Some(PointerAnchor::Picture {
                node: row.id,
                x: (x - left) / w,
                y: (doc_y - row.y) / h,
            });
        }
        return Some(space);
    }
    if !text_visible(row) || row.text.is_empty() {
        return Some(space);
    }
    let local_x = x - row.text_x();
    let local_y = doc_y - row.y;
    let selection = parley::editing::Selection::from_point(&row.layout, local_x, local_y);
    let focus = selection.focus();
    let byte = focus.index();
    if byte > row.text.len() || !row.text.is_char_boundary(byte) {
        return Some(space);
    }
    let bb = focus.geometry(&row.layout, 0.);
    // Preserve the working character anchor over text. Empty rows and distant
    // margins are column/row space, not fabricated character offsets.
    let line_height = (bb.y1 - bb.y0) as f32;
    if local_x < 0.
        || (local_x - bb.x0 as f32).abs() > line_height
        || local_y < bb.y0 as f32
        || local_y > bb.y1 as f32
    {
        return Some(space);
    }
    Some(PointerAnchor::Text {
        node: row.id,
        byte: u32::try_from(byte).ok()?,
        downstream: focus.affinity() == parley::layout::Affinity::Downstream,
        x: local_x - bb.x0 as f32,
        y: local_y - bb.y0 as f32,
    })
}

pub fn content_pointer_position(
    body: &Body,
    view: &crate::ViewState,
    anchor: PointerAnchor,
) -> Option<(f32, f32)> {
    view.prepared_layout.as_ref()?;
    let node = match anchor {
        PointerAnchor::Text { node, .. } | PointerAnchor::Picture { node, .. } => node,
        PointerAnchor::Whitespace {
            before,
            after,
            x,
            y,
        } => return whitespace_position(body, view, before, after, x, y),
    };
    let row = body.rows.get(*body.presence_rows.get(&node)?)?;
    if row.id != node || row.dirty || row.shaped == 0 {
        return None;
    }
    let (x, y) = match anchor {
        PointerAnchor::Whitespace { .. } => unreachable!("handled above"),
        PointerAnchor::Text {
            byte,
            downstream,
            x,
            y,
            ..
        } => {
            let byte = byte as usize;
            if !text_visible(row) || byte > row.text.len() || !row.text.is_char_boundary(byte) {
                return None;
            }
            let Mapped::Authored(at) = row.layout_pos(byte) else {
                return None;
            };
            let affinity = if downstream {
                parley::layout::Affinity::Downstream
            } else {
                parley::layout::Affinity::Upstream
            };
            let cursor = parley::editing::Cursor::from_byte_index(&row.layout, at, affinity);
            let bb = cursor.geometry(&row.layout, 0.);
            (row.text_x() + bb.x0 as f32 + x, row.y + bb.y0 as f32 + y)
        }
        PointerAnchor::Picture { x, y, .. } => {
            let image = row.image.as_ref()?;
            let width = view.view_mode.effective_w(view.viewport.0);
            let (left, w, h) = rowlayout::image_display_box(image, row.align, width);
            (left + x * w, row.y + y * h)
        }
    };
    Some((view.content_x + x, y - view.scroll))
}

fn column(view: &crate::ViewState) -> (f32, f32) {
    let inset = koru_draw::theme::MARGIN_X + koru_draw::theme::AFFORDANCE_W;
    (
        view.content_x + inset,
        (view.view_mode.effective_w(view.viewport.0) - 2. * inset).max(1.),
    )
}

/// Two equal ids mean space within a row; two different ids bound a gap.
/// At the document ends, preserve distance from the nearest edge.
fn whitespace_at(body: &Body, view: &crate::ViewState, x: f32, y: f32) -> Option<PointerAnchor> {
    let (left, width) = column(view);
    let x = (x - left) / width;
    let first = body.rows.first()?;
    let last = body.rows.last()?;
    let (before, after, y) = if y < first.y {
        (None, Some(first.id), y - first.y)
    } else if y >= last.y + last.height {
        (Some(last.id), None, y - last.y - last.height)
    } else {
        let index = body.rows.partition_point(|row| row.y + row.height <= y);
        let row = body.rows.get(index)?;
        if y >= row.y {
            (Some(row.id), Some(row.id), (y - row.y) / row.height.max(1.))
        } else {
            let previous = body.rows.get(index.checked_sub(1)?)?;
            let bottom = previous.y + previous.height;
            (
                Some(previous.id),
                Some(row.id),
                (y - bottom) / (row.y - bottom).max(1.),
            )
        }
    };
    Some(PointerAnchor::Whitespace {
        before,
        after,
        x,
        y,
    })
}

fn whitespace_position(
    body: &Body,
    view: &crate::ViewState,
    before: Option<NodeId>,
    after: Option<NodeId>,
    x: f32,
    y: f32,
) -> Option<(f32, f32)> {
    let row_at = |node| {
        let row = body.rows.get(*body.presence_rows.get(&node)?)?;
        // Row positions exist even when an offscreen text layout isn't shaped.
        (row.id == node).then_some(row)
    };
    let y = match (before, after) {
        (Some(a), Some(b)) if a == b => {
            let row = row_at(a)?;
            row.y + y * row.height
        }
        (Some(a), Some(b)) => {
            let a = row_at(a)?;
            let b = row_at(b)?;
            let bottom = a.y + a.height;
            if b.y < bottom {
                return None;
            }
            bottom + y * (b.y - bottom)
        }
        (Some(a), None) => {
            let row = row_at(a)?;
            row.y + row.height + y
        }
        (None, Some(b)) => row_at(b)?.y + y,
        (None, None) => return None,
    };
    let (left, width) = column(view);
    Some((left + x * width, y - view.scroll))
}
