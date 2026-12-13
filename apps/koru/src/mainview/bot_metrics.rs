// SPDX-License-Identifier: MPL-2.0
use super::*;
use crate::bots::metrics::MetricsView;
use koru_ai_core::bots::MetricsScope;

impl MainView {
    pub(super) fn open_metrics(&mut self, scope: MetricsScope) -> bool {
        let Some(ws) = self.current_workspace() else {
            return false;
        };
        let workspace = koru_ai_core::WorkspaceId::from_uuid(ws.as_uuid());
        let existing = self.panes.iter_groups().find_map(|(path, g)| {
            g.tabs()
                .iter()
                .position(|t| matches!(t.view, TabView::BotMetrics(_)))
                .map(|i| (path, i))
        });
        if let Some((path, index)) = existing {
            self.panes.set_focus(path);
            self.select(index);
            if let TabView::BotMetrics(v) = self.active_view() {
                v.open(workspace, scope);
            }
        } else {
            self.record_jump();
            let mut tab = Tab::welcome();
            tab.label =
                koru_i18n::t(crate::format::lang(), koru_i18n::Key::MetricsTitle).to_owned();
            tab.view = TabView::BotMetrics(Box::new(MetricsView::new(workspace, scope)));
            self.tabs_mut().push(tab);
            self.slides_mut().clear();
            self.mark_tab_widths_stale();
            self.size_visible_groups();
            self.ensure_tab_visible(self.tabs().active());
        }
        self.sync_metrics();
        true
    }

    pub(super) fn sync_metrics(&mut self) -> bool {
        let ws = self
            .current_workspace()
            .map(|id| koru_ai_core::WorkspaceId::from_uuid(id.as_uuid()));
        let active = self.tabs().active_tab().id;
        let focused = self.window_focused;
        let mut target = None;
        let mut changed = false;
        for (_, group) in self.panes.iter_groups_mut() {
            for tab in group.tabs_mut().iter_mut() {
                if let TabView::BotMetrics(view) = &mut tab.view {
                    changed |= view.visibility(ws, focused && tab.id == active);
                    if focused && tab.id == active {
                        target = view.take_target();
                    }
                }
            }
        }
        if let Some(row) =
            target.filter(|row| ws.is_some_and(|id| row.home.as_uuid() == id.as_uuid()))
        {
            return self.open_bot_tab(row);
        }
        changed
    }
}
