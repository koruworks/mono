// SPDX-License-Identifier: MPL-2.0

//! The Launcher's own sizes: what no shared step says.

use koru_draw::theme::Metric;

/// The search bar, and the footer.
pub(crate) const HEADER_HEIGHT: Metric = Metric::new("LAUNCHER_HEADER_H", 46.0);
pub(crate) const FOOTER_HEIGHT: Metric = Metric::new("LAUNCHER_FOOTER_H", 38.0);
pub(crate) const WARNING_HEIGHT: Metric = Metric::new("LAUNCHER_WARNING_H", 34.0);
/// Two lines of words and their air, whatever the offer says.
pub(crate) const OFFER_HEIGHT: Metric = Metric::new("LAUNCHER_OFFER_H", 68.0);
/// A button in the search bar, and one in the footer.
pub(super) const CONTROL_SIZE: Metric = Metric::new("LAUNCHER_CONTROL", 30.0);
pub(super) const FOOTER_CONTROL: Metric = Metric::new("LAUNCHER_FOOTER_CONTROL", 26.0);
pub(super) const PIN_HEIGHT: Metric = Metric::new("LAUNCHER_PIN_H", 26.0);
pub(super) const LINK_HEIGHT: Metric = Metric::new("LAUNCHER_LINK_H", 28.0);
