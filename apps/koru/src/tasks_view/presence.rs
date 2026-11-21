// SPDX-License-Identifier: MPL-2.0

//! Task coordinates reuse the table's painted bands, never row indices on wire.
use super::{TasksView, view::Line};
use koru_draw::geometry::Rect;
use koru_draw::theme;
use koru_workspace::presence::{Pointer, PointerAt, SurfaceViewport, TaskCaret};

#[derive(Default)]
pub(super) struct TitleWidth(
    std::cell::RefCell<Option<(String, theme::TextStyle, theme::FontChoice, f32)>>,
);

impl TasksView {
    fn task_landmarks(&self, i: usize, r: Rect) -> Vec<(u8, Rect)> {
        let row = &self.rows[i];
        let widths = self.row_chip_ws.get(i).map(Vec::as_slice).unwrap_or(&[]);
        let mut title = super::row::title_field(
            r,
            self.row_glyph(row).is_some() || row.icon.is_some(),
            widths,
        );
        let style = theme::role::content_row();
        let font = theme::ui_font();
        let mut cached = self.presence_width.0.borrow_mut();
        if cached
            .as_ref()
            .is_none_or(|(text, old_style, old_font, _)| {
                text != &row.title || *old_style != style || *old_font != font
            })
        {
            let width =
                crate::input_engine::with(|engine| engine.simple_layout(&row.title, style).width());
            *cached = Some((row.title.clone(), style, font, width));
        }
        title.w = title.w.min(cached.as_ref().unwrap().3).max(1.);
        let parts = self.parts(r);
        let mut result = vec![(0, parts.control), (1, title), (2, parts.dots)];
        result.extend(
            self.row_chips(row)
                .iter()
                .zip(super::row::chip_rects(r, widths))
                .map(|(chip, rect)| {
                    use koru_draw::chip::ChipKind;
                    let kind = match chip.kind {
                        ChipKind::Tag => 16,
                        ChipKind::Swatch => 17,
                        ChipKind::Due => 18,
                        ChipKind::Priority => 19,
                    };
                    (kind, rect)
                }),
        );
        result
    }

    pub(crate) fn task_caret(&mut self) -> Option<TaskCaret> {
        let (task, field, caret) = if let Some(rename) = &self.rename {
            let task = Some((rename.document.as_uuid(), rename.node.as_uuid()));
            let field = self.rename_field()?;
            let caret = self
                .rename
                .as_mut()?
                .input
                .caret_geometry(&mut self.engine, super::capture::input_rect(field))?;
            (task, field, caret)
        } else {
            let fallback = self.capture_rect();
            let (field, caret) = self
                .capture
                .as_mut()?
                .presence_caret(&mut self.engine, fallback)?;
            (None, field, caret)
        };
        Some(TaskCaret {
            task,
            x: ((caret.x - field.x) / field.h.max(1.) * 1_000_000.).round() as i32,
        })
    }

    /// A peer never takes focus, invokes slash menus or changes local text.
    pub(crate) fn task_caret_field(&self, edit: &TaskCaret) -> Option<(Rect, Rect)> {
        let field = if let Some((document, node)) = edit.task {
            let (i, r) = self.presence_rows().into_iter().find(|(i, _)| {
                self.rows[*i].document.as_uuid() == document && self.rows[*i].node.as_uuid() == node
            })?;
            let row = &self.rows[i];
            super::row::title_field(
                r,
                self.row_glyph(row).is_some() || row.icon.is_some(),
                self.row_chip_ws.get(i).map(Vec::as_slice).unwrap_or(&[]),
            )
        } else {
            if !self.lines.contains(&Line::Capture) {
                return None;
            }
            self.capture_rect()
        };
        let clip = self.table().body();
        if !field.intersects(clip) {
            return None;
        }
        Some((field, clip))
    }

    fn presence_rows(&self) -> Vec<(usize, Rect)> {
        let table = self.table();
        let bands = self.bands();
        let mut y = table.top() - self.scroll;
        self.lines
            .iter()
            .zip(bands)
            .filter_map(|(line, band)| {
                let h = table.band_h(band);
                let rect = Rect::new(0., y, self.viewport.0, h);
                y += h;
                match line {
                    Line::Task(row) => Some((*row, rect)),
                    _ => None,
                }
            })
            .collect()
    }

    pub(crate) fn presence_pointer(&self, x: f32, y: f32) -> PointerAt {
        if self.table().body().contains(x, y) {
            if let Some((i, rect)) = self
                .presence_rows()
                .into_iter()
                .find(|(_, rect)| rect.contains(x, y))
            {
                let row = &self.rows[i];
                let parts = self.task_landmarks(i, rect);
                let (part, area) = parts
                    .into_iter()
                    .min_by(|(_, a), (_, b)| {
                        let distance = |r: Rect| (r.x - x).max(0.).max(x - r.x - r.w);
                        distance(*a).total_cmp(&distance(*b))
                    })
                    .unwrap();
                return PointerAt::TaskPart {
                    document: row.document,
                    node: row.node,
                    part,
                    x: (x - area.x) / area.w.max(1.),
                    y: (y - rect.y) / rect.h.max(1.),
                };
            }
        }
        PointerAt::Surface {
            x: x / self.viewport.0.max(1.),
            y: y / self.viewport.1.max(1.),
        }
    }

    pub(crate) fn presence_pointer_position(&self, pointer: Pointer) -> Option<(f32, f32)> {
        match pointer {
            Pointer::TaskPart {
                document,
                node,
                part,
                x,
                y,
            } => {
                let (i, row) = self.presence_rows().into_iter().find(|(i, _)| {
                    self.rows[*i].document.as_uuid() == document
                        && self.rows[*i].node.as_uuid() == node
                })?;
                let area = self
                    .task_landmarks(i, row)
                    .into_iter()
                    .find(|(id, _)| *id == part)?
                    .1;
                Some((
                    area.x + x as f32 / 1_000_000. * area.w,
                    row.y + f32::from(y) / 65535. * row.h,
                ))
            }
            Pointer::Task {
                document,
                node,
                x,
                y,
            } => {
                let (_, rect) = self.presence_rows().into_iter().find(|(i, _)| {
                    let row = &self.rows[*i];
                    row.document.as_uuid() == document && row.node.as_uuid() == node
                })?;
                Some((
                    rect.x + f32::from(x) / 65535. * rect.w,
                    rect.y + f32::from(y) / 65535. * rect.h,
                ))
            }
            Pointer::Surface { x, y } => Some((
                f32::from(x) / 65535. * self.viewport.0,
                f32::from(y) / 65535. * self.viewport.1,
            )),
            _ => None,
        }
    }

    pub(crate) fn visible_pointer_position(&self, pointer: Pointer) -> Option<(f32, f32)> {
        let at = self.presence_pointer_position(pointer)?;
        (!matches!(pointer, Pointer::Task { .. } | Pointer::TaskPart { .. })
            || self.table().body().contains(at.0, at.1))
        .then_some(at)
    }

    pub(crate) fn presence_viewport(&self) -> SurfaceViewport {
        let top_y = self.table().top();
        let row = self
            .presence_rows()
            .into_iter()
            .find(|(_, rect)| rect.y + rect.h > top_y);
        let (top, offset) = row.map_or((None, 0), |(i, rect)| {
            let row = &self.rows[i];
            (
                Some((row.document.as_uuid(), row.node.as_uuid())),
                ((top_y - rect.y) / rect.h.max(1.) * 1000.).round() as i32,
            )
        });
        SurfaceViewport::Tasks { top, offset }
    }

    pub(crate) fn follow_viewport(&mut self, viewport: SurfaceViewport) -> bool {
        let SurfaceViewport::Tasks { top, offset } = viewport else {
            return false;
        };
        if let Some((document, node)) = top {
            if let Some((_, rect)) = self.presence_rows().into_iter().find(|(i, _)| {
                self.rows[*i].document.as_uuid() == document && self.rows[*i].node.as_uuid() == node
            }) {
                self.scroll += rect.y - self.table().top() + offset as f32 / 1000. * rect.h;
            } else {
                return false;
            }
        } else {
            self.scroll = 0.;
        }
        self.scroll = self
            .scroll
            .clamp(0., self.table().max_scroll(&self.bands()));
        true
    }

    pub(crate) fn reveal_presence_pointer(&mut self, pointer: Pointer) {
        if !matches!(pointer, Pointer::Task { .. } | Pointer::TaskPart { .. }) {
            return;
        }
        let Some((_, y)) = self.presence_pointer_position(pointer) else {
            return;
        };
        let area = self.table().body();
        let margin = self.row_h().min(area.h * 0.25);
        if y < area.y + margin {
            self.scroll += y - area.y - margin;
        } else if y > area.y + area.h - margin {
            self.scroll += y - area.y - area.h + margin;
        }
        self.scroll = self
            .scroll
            .clamp(0., self.table().max_scroll(&self.bands()));
    }
}
