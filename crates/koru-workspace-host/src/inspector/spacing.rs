// SPDX-License-Identifier: MPL-2.0

//! Optional spacing overlay. Geometry is from the same snapshot as Details.
use super::details::{BoxPart, PaddingBox};
use super::*;
use vello::kurbo::{Line, Point, Rect as BoxRect, Stroke};
use vello::peniko::Color;

/// DevTools-inspired overlay colors: translucent purple for padding bands and
/// translucent sky blue for the inner content box.
pub(super) const PAD_FILL: Color = Color::from_rgba8(0x93, 0x64, 0xE6, 0x4D);
pub(super) const PAD_FILL_HOT: Color = Color::from_rgba8(0x93, 0x64, 0xE6, 0x8A);
pub(super) const PAD_STROKE: Color = Color::from_rgba8(0x7C, 0x3A, 0xED, 0xCC);
pub(super) const CONTENT_FILL: Color = Color::from_rgba8(0x6F, 0xA8, 0xDC, 0x42);
pub(super) const CONTENT_FILL_HOT: Color = Color::from_rgba8(0x6F, 0xA8, 0xDC, 0x74);
pub(super) const CONTENT_STROKE: Color = Color::from_rgba8(0x25, 0x63, 0xEB, 0xCC);
pub(super) const GUIDE_STROKE: Color = Color::from_rgba8(0x25, 0x63, 0xEB, 0x55);

/// Non-overlapping top, right, bottom, left padding strips around `content`
/// inside `outer`.
pub(super) fn padding_bands(outer: BoxRect, content: BoxRect) -> [(BoxPart, BoxRect); 4] {
    [
        (
            BoxPart::PaddingTop,
            BoxRect::new(outer.x0, outer.y0, outer.x1, content.y0),
        ),
        (
            BoxPart::PaddingRight,
            BoxRect::new(content.x1, content.y0, outer.x1, content.y1),
        ),
        (
            BoxPart::PaddingBottom,
            BoxRect::new(outer.x0, content.y1, outer.x1, outer.y1),
        ),
        (
            BoxPart::PaddingLeft,
            BoxRect::new(outer.x0, content.y0, content.x0, content.y1),
        ),
    ]
}

fn draw_dashed_line(canvas: &mut Scene, root: Affine, color: Color, a: Point, b: Point) {
    let style = Stroke::new(1.0).with_dashes(0.0, [4.0, 3.0]);
    canvas.stroke(&style, root, color, None, &Line::new(a, b));
}

fn draw_dashed_rect(canvas: &mut Scene, root: Affine, color: Color, rect: BoxRect) {
    let style = Stroke::new(1.0).with_dashes(0.0, [4.0, 3.0]);
    canvas.stroke(&style, root, color, None, &rect);
}

#[derive(Debug)]
struct Ray {
    side: &'static str,
    end: Point,
    gap: f64,
    label: Point,
}

fn rays(selected: BoxRect, parent: BoxRect) -> [Ray; 4] {
    let c = selected.center();
    [
        Ray {
            side: "L",
            end: Point::new(parent.x0, c.y),
            gap: selected.x0 - parent.x0,
            label: Point::new((selected.x0 + parent.x0) / 2.0, c.y),
        },
        Ray {
            side: "T",
            end: Point::new(c.x, parent.y0),
            gap: selected.y0 - parent.y0,
            label: Point::new(c.x, (selected.y0 + parent.y0) / 2.0),
        },
        Ray {
            side: "R",
            end: Point::new(parent.x1, c.y),
            gap: parent.x1 - selected.x1,
            label: Point::new((selected.x1 + parent.x1) / 2.0, c.y),
        },
        Ray {
            side: "B",
            end: Point::new(c.x, parent.y1),
            gap: parent.y1 - selected.y1,
            label: Point::new(c.x, (selected.y1 + parent.y1) / 2.0),
        },
    ]
}

impl Inspector {
    /// Draw DevTools-style box-model overlay: translucent purple padding bands,
    /// translucent blue content box, dashed guide lines along the content edges,
    /// and compact pixel badges when bands have room (or are hovered in Details).
    pub(super) fn draw_padding_overlay(
        &mut self,
        canvas: &mut Scene,
        root: Affine,
        outer: BoxRect,
        pad: &PaddingBox,
        hovered: Option<BoxPart>,
    ) {
        let content = pad.content_rect(outer);
        let content_fill = if hovered == Some(BoxPart::Content) {
            CONTENT_FILL_HOT
        } else {
            CONTENT_FILL
        };
        if content.width() > 0.0 && content.height() > 0.0 {
            scene::fill(canvas, root, content_fill, &content);
        }

        let bands = padding_bands(outer, content);
        let side_px = [pad.top.px, pad.right.px, pad.bottom.px, pad.left.px];
        for ((part, band), px) in bands.into_iter().zip(side_px) {
            if band.width() <= 0.0 || band.height() <= 0.0 {
                continue;
            }
            let hot = hovered == Some(part);
            scene::fill(
                canvas,
                root,
                if hot { PAD_FILL_HOT } else { PAD_FILL },
                &band,
            );
            if hot {
                scene::stroke(canvas, root, PAD_STROKE, 1.5, &band);
            }
            // Show compact numeric px badge inside bands with room (or hovered).
            let label = if (px - px.round()).abs() < 0.05 {
                format!("{:.0}", px.round())
            } else {
                format!("{px:.1}")
            };
            let vertical_band = matches!(part, BoxPart::PaddingTop | BoxPart::PaddingBottom);
            let fits = if vertical_band {
                band.height() >= 14.0 && band.width() >= 28.0
            } else {
                band.width() >= 22.0 && band.height() >= 16.0
            };
            if fits || hot {
                let badge_w = (label.len() as f32 * 7.0 + 8.0).max(20.0);
                let badge_h = 15.0_f32;
                let cx = band.center().x as f32;
                let cy = band.center().y as f32;
                let bx = (cx - badge_w * 0.5).clamp(0.0, (self.viewport.0 - badge_w).max(0.0));
                let by = (cy - badge_h * 0.5).clamp(0.0, (self.viewport.1 - badge_h).max(0.0));
                scene::fill(
                    canvas,
                    root,
                    Color::from_rgba8(0x5B, 0x21, 0xB6, 0xDC),
                    &scene::rrect(bx, by, badge_w, badge_h, 3.0),
                );
                self.diagnostic_text(
                    canvas,
                    root,
                    &label,
                    bx + 4.0,
                    by + 1.0,
                    badge_w - 8.0,
                    Color::WHITE,
                );
            }
        }

        // Subtle dashed guide lines extending past the element along the content box edges.
        let vp = BoxRect::new(0.0, 0.0, self.viewport.0 as f64, self.viewport.1 as f64);
        let extend = 24.0;
        let gx0 = (outer.x0 - extend).max(vp.x0);
        let gx1 = (outer.x1 + extend).min(vp.x1);
        let gy0 = (outer.y0 - extend).max(vp.y0);
        let gy1 = (outer.y1 + extend).min(vp.y1);
        for y in [content.y0, content.y1] {
            draw_dashed_line(
                canvas,
                root,
                GUIDE_STROKE,
                Point::new(gx0, y),
                Point::new(gx1, y),
            );
        }
        for x in [content.x0, content.x1] {
            draw_dashed_line(
                canvas,
                root,
                GUIDE_STROKE,
                Point::new(x, gy0),
                Point::new(x, gy1),
            );
        }
        if content.width() > 0.0 && content.height() > 0.0 {
            draw_dashed_rect(canvas, root, CONTENT_STROKE, content);
        }
        scene::stroke(canvas, root, PAD_STROKE, 1.0, &outer);
    }

    pub(super) fn draw_spacing_rays(&mut self, canvas: &mut Scene, root: Affine) {
        let Some((_, record)) = self.highlighted_record() else {
            return;
        };
        let Some(parent) = record.parent.and_then(|i| self.snapshot.records.get(i)) else {
            return;
        };
        let selected = record.rect();
        let center = selected.center();
        let clip = parent.visible().intersect(BoxRect::new(
            0.0,
            0.0,
            self.viewport.0 as f64,
            self.viewport.1 as f64,
        ));
        if clip.width() <= 0.0 || clip.height() <= 0.0 || !clip.contains(center) {
            return;
        }
        let rays = rays(selected, parent.rect());
        let color = theme::accent_tone("red").map_or(theme::p().close_hover, |tone| tone.ink);
        canvas.push_clip_layer(vello::peniko::Fill::NonZero, root, &clip);
        for ray in &rays {
            scene::stroke(canvas, root, color, 1.0, &Line::new(center, ray.end));
            let (dx, dy) = if matches!(ray.side, "L" | "R") {
                (0.0, 4.0)
            } else {
                (4.0, 0.0)
            };
            scene::stroke(
                canvas,
                root,
                color,
                1.0,
                &Line::new(
                    Point::new(ray.end.x - dx, ray.end.y - dy),
                    Point::new(ray.end.x + dx, ray.end.y + dy),
                ),
            );
            // Endpoints outside the clip are not visible parent edges. Never
            // label the clipped segment as though it were the complete gap.
            if ray.gap < 0.0 || !endpoint_visible(ray.end, clip) || !clip.contains(ray.label) {
                continue;
            }
            let horizontal = matches!(ray.side, "L" | "R");
            let (w, h) = (104.0, 22.0);
            if (horizontal && ray.gap < w + 8.0) || (!horizontal && ray.gap < h + 8.0) {
                continue; // Narrow gaps stay readable in the panel.
            }
            let x = if horizontal {
                ray.label.x - w / 2.0
            } else {
                ray.label.x + 6.0
            };
            let y = if horizontal {
                ray.label.y + 6.0
            } else {
                ray.label.y - h / 2.0
            };
            let label_box = BoxRect::new(x, y, x + w, y + h);
            if label_box.intersect(clip) != label_box {
                continue;
            }
            scene::floating_panel(
                canvas,
                root,
                x as f32,
                y as f32,
                w as f32,
                h as f32,
                &scene::Panel::tooltip(theme::PAGE_RADIUS),
            );
            self.diagnostic_text(
                canvas,
                root,
                &format!("{} {:6.1} px", ray.side, ray.gap),
                x as f32 + 5.0,
                y as f32 + 3.0,
                w as f32 - 10.0,
                theme::p().bubble_fg,
            );
        }
        canvas.pop_layer();
    }
}

fn endpoint_visible(point: Point, clip: BoxRect) -> bool {
    // Closed bounds: right/bottom parent edges are valid endpoints too.
    point.x >= clip.x0 && point.x <= clip.x1 && point.y >= clip.y0 && point.y <= clip.y1
}

#[cfg(test)]
mod tests;
