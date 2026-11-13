// SPDX-License-Identifier: MPL-2.0
use super::{MainView, TabView};
use koru_editor::Editing;

#[cfg(test)]
mod tests;

impl MainView {
    /// Every pane is shown; focus chooses the keyboard owner, not visibility.
    /// Only its active tab may keep the window's frame wake running.
    pub(super) fn shown_tabs_animating(&self) -> bool {
        if self.fab_only || self.support_only {
            return false;
        }
        self.panes
            .iter_groups()
            .any(|(_, group)| group.active_tab().view.is_animating())
    }

    /// Reuse the existing maintenance snapshot. No clock/zone read, document
    /// traversal or layout is performed here, including the pre-sizing path.
    pub(super) fn refresh_document_calendar(&mut self) -> bool {
        if self.fab_only || self.support_only {
            return false;
        }
        let environment = &self.reminder_environment;
        let mut changed = false;
        for (_, group) in self.panes.iter_groups_mut() {
            if let TabView::Leaf(leaf) = &mut group.active_mut().view {
                changed |= leaf.set_calendar_context(
                    environment.local_day,
                    &environment.resolution.current_zone,
                );
            }
        }
        changed
    }
}
