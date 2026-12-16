// SPDX-License-Identifier: MPL-2.0

//! The surface's own sizes.

use std::time::Duration;

pub(crate) const CREATE_HEADING_H: f32 = 22.0;
pub(crate) const CREATE_GAP: f32 = 6.0;
pub(crate) const HEADER_H: f32 = 44.0;
pub(crate) const FOOTER_H: f32 = 34.0;
pub(crate) const ROW_H: f32 = 70.0;
pub(crate) const PAD: f32 = 18.0;
pub(crate) const QUERY_PAD_X: f32 = 12.0;
pub(crate) const QUERY_OUTLINE_INSET: f32 = 4.0;
pub(crate) const QUERY_ICON_SIZE: f32 = 16.0;
pub(crate) const HEADER_CONTROL_SIZE: f32 = 26.0;
/// Wide enough for the icon and the longest sort label, and constant so the
/// header does not reshuffle when the sort changes. See `sort_rect`.
pub(crate) const SORT_CHIP_W: f32 = 28.0;
/// The footer's scope chip: a workspace's name, elided, or the workspaces
/// filter.
pub(crate) const SCOPE_CHIP_W: f32 = 150.0;
pub(crate) const CARD_INSET_X: f32 = 8.0;
pub(crate) const CARD_INSET_Y: f32 = 3.0;
pub const SURFACE_RADIUS: f32 = 8.0;
pub(crate) const INPUT_RADIUS: f32 = SURFACE_RADIUS - QUERY_OUTLINE_INSET;
pub(crate) const CARD_RADIUS: f32 = SURFACE_RADIUS;
pub(crate) const READ_POLL: Duration = Duration::from_millis(16);
pub(crate) const WARNING_H: f32 = 34.0;
pub(crate) const LANDING_OPENED_LIMIT: usize = 3;
pub(crate) const RECENT_QUERY_LIMIT: usize = 5;
pub(crate) const RECENT_QUERY_ROW_H: f32 = 32.0;
pub(crate) const RECENT_QUERY_STRIDE: f32 = 34.0;
pub(crate) const RECENT_HEADING_TO_ROWS: f32 = 24.0;
pub(crate) const LANDING_HEADING_H: f32 = 22.0;
pub(crate) const LANDING_SECTION_GAP: f32 = 12.0;
/// Gap under the query field before landing content. Headings live inside the
/// results clip, so this is only air, not a reserved label band.
pub(crate) const LANDING_INSET: f32 = 8.0;
pub(crate) const PIN_CHIP_H: f32 = 32.0;
pub(crate) const PIN_CHIP_GAP: f32 = 6.0;
pub(crate) const PIN_CHIP_PAD_X: f32 = 8.0;
pub(crate) const PIN_ICON_SIZE: f32 = 16.0;
pub(crate) const PIN_TITLE_MAX_W: f32 = 140.0;
/// The picture mark before a snippet read from a picture: the meta line's
/// size, so it sits in the line rather than above it, and the air before
/// what follows it.
pub(crate) const PICTURE_MARK_SIZE: f32 = 13.0;
/// A list result's color square: the tasks rail's own swatch, at its size.
pub(crate) const LIST_SWATCH: f32 = 9.0;
pub(crate) const PICTURE_MARK_GAP: f32 = 4.0;
