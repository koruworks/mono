// SPDX-License-Identifier: MPL-2.0

//! Geometry and selection for a keyboard/mouse driven list.

use std::ops::Range;

use koru_draw::geometry::Rect;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ListScrollbar {
    pub track_top: f32,
    pub track_height: f32,
    pub thumb_top: f32,
    pub thumb_height: f32,
    pub max_scroll: f32,
}

impl ListScrollbar {
    pub fn thumb_rect(self, x: f32, width: f32) -> Rect {
        Rect::new(x, self.thumb_top, width, self.thumb_height)
    }

    pub fn scroll_for_pointer(self, pointer_y: f32, grab_offset: f32) -> f32 {
        let travel = (self.track_height - self.thumb_height).max(0.0);
        if travel == 0.0 {
            return 0.0;
        }
        let thumb_top = (pointer_y - grab_offset).clamp(self.track_top, self.track_top + travel);
        ((thumb_top - self.track_top) / travel) * self.max_scroll
    }
}

/// The rows a viewport needs built, and the empty space that stands in for the
/// rest.
///
/// `space_above + rows + space_below` is exactly the content's height, so a
/// tree holding only these rows scrolls, and draws its scrollbar, as the whole
/// list would.
#[derive(Clone, Debug, PartialEq)]
pub struct ListBand {
    pub rows: Range<usize>,
    pub space_above: f32,
    pub space_below: f32,
    pub content_height: f32,
}

#[derive(Clone, Debug)]
pub struct SelectableList {
    pub selected: usize,
    pub scroll: f32,
    pub row_height: f32,
}

impl SelectableList {
    pub fn new(row_height: f32) -> Self {
        Self {
            selected: 0,
            scroll: 0.0,
            row_height,
        }
    }

    pub fn step(&mut self, delta: isize, len: usize, viewport_height: f32) -> bool {
        if len == 0 {
            self.selected = 0;
            self.scroll = 0.0;
            return false;
        }
        let next = (self.selected as isize + delta).clamp(0, len as isize - 1) as usize;
        let changed = next != self.selected;
        self.selected = next;
        self.ensure_visible(len, viewport_height);
        changed
    }

    pub fn row_at(&self, top: f32, y: f32, len: usize) -> Option<usize> {
        if y < top {
            return None;
        }
        let row = ((y - top + self.scroll) / self.row_height).floor() as usize;
        (row < len).then_some(row)
    }

    pub fn row_y(&self, top: f32, row: usize) -> f32 {
        top + row as f32 * self.row_height - self.scroll
    }

    /// Which of `len` rows a `viewport_height` viewport shows at the current
    /// scroll, with `overscan` more either side.
    ///
    /// The scroll is clamped for the answer and left as it is, so a list that
    /// just became shorter still names rows it has.
    pub fn visible_band(&self, len: usize, viewport_height: f32, overscan: usize) -> ListBand {
        let content_height = len as f32 * self.row_height;
        if len == 0 || self.row_height <= 0.0 {
            return ListBand {
                rows: 0..0,
                space_above: 0.0,
                space_below: 0.0,
                content_height: 0.0,
            };
        }
        let viewport_height = viewport_height.max(0.0);
        let scroll = self
            .scroll
            .clamp(0.0, self.max_scroll(len, viewport_height));
        let first = (scroll / self.row_height).floor() as usize;
        let last = ((scroll + viewport_height) / self.row_height).ceil() as usize;
        let start = first.saturating_sub(overscan).min(len);
        let end = last.saturating_add(overscan).clamp(start, len);
        ListBand {
            space_above: start as f32 * self.row_height,
            space_below: (len - end) as f32 * self.row_height,
            rows: start..end,
            content_height,
        }
    }

    pub fn ensure_visible(&mut self, len: usize, viewport_height: f32) {
        let top = self.selected as f32 * self.row_height;
        let bottom = top + self.row_height;
        if top < self.scroll {
            self.scroll = top;
        } else if bottom > self.scroll + viewport_height {
            self.scroll = (bottom - viewport_height).max(0.0);
        }
        self.clamp_scroll(len, viewport_height);
    }

    pub fn max_scroll(&self, len: usize, viewport_height: f32) -> f32 {
        self.max_scroll_for_content(len as f32 * self.row_height, viewport_height)
    }

    /// The scroll range for mixed-height content that still uses this list's
    /// selection and pixel offset. Landing search is three result rows followed
    /// by a heading and compact recent-query rows, so a row count cannot express
    /// its real extent.
    pub fn max_scroll_for_content(&self, content_height: f32, viewport_height: f32) -> f32 {
        (content_height - viewport_height).max(0.0)
    }

    pub fn clamp_scroll(&mut self, len: usize, viewport_height: f32) {
        self.clamp_scroll_for_content(len as f32 * self.row_height, viewport_height);
    }

    pub fn clamp_scroll_for_content(&mut self, content_height: f32, viewport_height: f32) {
        self.scroll = self.scroll.clamp(
            0.0,
            self.max_scroll_for_content(content_height, viewport_height),
        );
    }

    pub fn scroll_by(&mut self, amount: f32, len: usize, viewport_height: f32) {
        self.scroll_by_content(amount, len as f32 * self.row_height, viewport_height);
    }

    pub fn scroll_by_content(&mut self, amount: f32, content_height: f32, viewport_height: f32) {
        self.scroll += amount;
        self.clamp_scroll_for_content(content_height, viewport_height);
    }

    pub fn scrollbar(
        &self,
        len: usize,
        viewport_height: f32,
        track_top: f32,
        min_thumb: f32,
    ) -> Option<ListScrollbar> {
        self.scrollbar_for_content(
            len as f32 * self.row_height,
            viewport_height,
            track_top,
            min_thumb,
        )
    }

    pub fn scrollbar_for_content(
        &self,
        content_height: f32,
        viewport_height: f32,
        track_top: f32,
        min_thumb: f32,
    ) -> Option<ListScrollbar> {
        let max_scroll = self.max_scroll_for_content(content_height, viewport_height);
        if max_scroll <= 0.0 || viewport_height <= 0.0 {
            return None;
        }
        let thumb_height = (viewport_height * viewport_height / content_height)
            .clamp(min_thumb.min(viewport_height), viewport_height);
        let travel = viewport_height - thumb_height;
        let thumb_top = track_top + travel * (self.scroll / max_scroll).clamp(0.0, 1.0);
        Some(ListScrollbar {
            track_top,
            track_height: viewport_height,
            thumb_top,
            thumb_height,
            max_scroll,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_stays_visible_and_hit_test_shares_scroll_math() {
        let mut list = SelectableList::new(20.0);
        list.step(8, 10, 60.0);
        assert_eq!(list.selected, 8);
        let y = list.row_y(40.0, 8) + 2.0;
        assert_eq!(list.row_at(40.0, y, 10), Some(8));
    }

    #[test]
    fn wheel_scroll_is_clamped_without_dragging_selection_back_into_view() {
        let mut list = SelectableList::new(20.0);
        list.scroll_by(80.0, 10, 60.0);
        assert_eq!(list.scroll, 80.0);
        list.scroll_by(1_000.0, 10, 60.0);
        assert_eq!(list.scroll, 140.0);
    }

    #[test]
    fn scrollbar_thumb_maps_between_scroll_and_track() {
        let mut list = SelectableList::new(20.0);
        list.scroll = 70.0;
        let bar = list.scrollbar(10, 60.0, 30.0, 20.0).unwrap();
        assert_eq!(bar.thumb_height, 20.0);
        assert_eq!(bar.thumb_top, 50.0);
        assert_eq!(bar.scroll_for_pointer(70.0, 20.0), 70.0);
    }

    #[test]
    fn the_band_holds_the_visible_rows_and_keeps_the_whole_extent() {
        let mut list = SelectableList::new(20.0);
        list.scroll = 1_010.0;
        let band = list.visible_band(5_000, 100.0, 2);
        // Rows 50..=55 are in sight: the scroll cuts the first in half.
        assert_eq!(band.rows, 48..58);
        for row in 50..56 {
            assert!(band.rows.contains(&row));
        }
        let built = band.rows.len() as f32 * list.row_height;
        assert_eq!(
            band.space_above + built + band.space_below,
            band.content_height
        );
        assert_eq!(band.content_height, 100_000.0);
    }

    #[test]
    fn the_band_does_not_grow_with_the_list() {
        let list = SelectableList::new(20.0);
        let few = list.visible_band(50, 400.0, 4).rows.len();
        let many = list.visible_band(5_000, 400.0, 4).rows.len();
        assert_eq!(few, many);
    }

    #[test]
    fn a_band_past_the_end_names_only_rows_there_are() {
        let mut list = SelectableList::new(20.0);
        list.scroll = 10_000.0;
        assert_eq!(list.visible_band(10, 60.0, 1).rows, 6..10);
        assert_eq!(list.visible_band(2, 60.0, 1).rows, 0..2);
        assert_eq!(list.visible_band(0, 60.0, 1).rows, 0..0);
    }

    #[test]
    fn mixed_height_content_uses_its_real_pixel_extent() {
        let mut list = SelectableList::new(70.0);
        list.scroll_by_content(1_000.0, 414.0, 300.0);
        assert_eq!(list.scroll, 114.0);

        let bar = list
            .scrollbar_for_content(414.0, 300.0, 80.0, 24.0)
            .unwrap();
        assert_eq!(bar.max_scroll, 114.0);
        assert!(bar.thumb_height > 200.0);
    }
}
