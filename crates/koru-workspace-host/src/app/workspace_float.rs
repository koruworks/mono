// SPDX-License-Identifier: MPL-2.0
//! The workspace icon is passive. Only its companion is ever a key window.

use super::*;
use crate::FloatCommand;

fn bounds(monitor: &MonitorHandle) -> (i32, i32, i32, i32) {
    let origin = monitor.position();
    let size = monitor.size();
    (
        origin.x,
        origin.y,
        origin.x.saturating_add(size.width as i32),
        origin.y.saturating_add(size.height as i32),
    )
}

fn beside(
    (l, t, r, b): (i32, i32, i32, i32),
    (x, y, w, h): (i32, i32, i32, i32),
    (width, height): (i32, i32),
    gap: i32,
) -> (i32, i32) {
    let above = y - height - gap;
    let below = y + h + gap;
    let left = x - width - gap;
    let right = x + w + gap;
    let (x, y) = if above >= t {
        (x + w - width, above)
    } else if below + height <= b {
        (x + w - width, below)
    } else if left >= l {
        (left, y - height / 2)
    } else {
        (right, y - height / 2)
    };
    (
        x.clamp(l, (r - width).max(l)),
        y.clamp(t, (b - height).max(t)),
    )
}

impl<H: Host> App<H> {
    pub(super) fn float_corner(
        &self,
        event_loop: &ActiveEventLoop,
        which: FloatingWindow,
        window_size: (f32, f32),
    ) -> Option<(i32, i32)> {
        let monitors = event_loop
            .available_monitors()
            .map(|monitor| (bounds(&monitor), monitor.scale_factor()));
        let remembered = self
            .runtime
            .settings
            .restore_floating(which, window_size, monitors);
        remembered.or_else(|| {
            let monitor = self
                .primary
                .and_then(|id| self.panes.get(&id))
                .and_then(|pane| pane.window.current_monitor())
                .or_else(|| event_loop.primary_monitor())
                .or_else(|| event_loop.available_monitors().next())?;
            let pos = monitor.position();
            let size = monitor.size();
            let scale = monitor.scale_factor();
            let support = FloatingWindow::Support
                .find_in(
                    self.panes
                        .values()
                        .map(|pane| (pane.view.floating_window(), pane)),
                )
                .filter(|pane| pane.window.is_visible() != Some(false))
                .and_then(|pane| pane.view.preferred_window_size())
                .map(|((_, h), _)| h);
            Some(which.corner(
                (pos.x, pos.y),
                (size.width, size.height),
                scale,
                window_size,
                support,
            ))
        })
    }

    fn anchor_companion(&self, icon: WindowId, companion: WindowId) {
        let (Some(parent), Some(panel)) = (self.panes.get(&icon), self.panes.get(&companion))
        else {
            return;
        };
        let (Some(monitor), Ok(pos)) = (
            parent.window.current_monitor(),
            parent.window.outer_position(),
        ) else {
            return;
        };
        let size = parent.window.outer_size();
        let scale = monitor.scale_factor();
        let ratio = scale / panel.window.scale_factor();
        let current = panel.window.outer_size();
        let screen = bounds(&monitor);
        let fit = |n: u32, available: i32| {
            ((n as f64 * ratio).round() as i32).min((available - (64. * scale) as i32).max(1))
        };
        let width = fit(current.width, screen.2 - screen.0);
        let height = fit(current.height, screen.3 - screen.1);
        let (x, y) = beside(
            screen,
            (pos.x, pos.y, size.width as i32, size.height as i32),
            (width, height),
            (12. * scale) as i32,
        );
        panel
            .window
            .set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
        let _ = panel
            .window
            .request_inner_size(winit::dpi::PhysicalSize::new(width as u32, height as u32));
    }

    pub(super) fn sync_workspace_icon(&mut self, event_loop: &ActiveEventLoop) {
        if !koru_window::non_activating::is_supported()
            || self.panes.is_empty()
            || self.quitting
            || self.closing_for_update
        {
            return;
        }
        let command = self
            .panes
            .values_mut()
            .find_map(|p| p.view.take_float_command());
        let workspace = self.runtime.current;
        let mut companion = self
            .panes
            .iter()
            .find_map(|(&id, p)| p.view.floating_companion().then_some(id));
        let icon = self.panes.iter().find_map(|(&id, p)| {
            matches!(p.floating_place, Some(FloatingWindow::Workspace(_))).then_some(id)
        });
        let settings = &mut self.runtime.settings;
        let reveal = matches!(command, Some(FloatCommand::Show | FloatCommand::Focus));
        let enabled =
            self.runtime.live_workspace && settings.choose_workspace_float(workspace, command);
        if !enabled || command == Some(FloatCommand::CloseCompanion) {
            if let Some(id) = companion.take() {
                self.initiate_close(event_loop, id);
            }
            if !enabled {
                if let Some(id) = icon {
                    self.close_pane(event_loop, id);
                }
                for pane in self.panes.values_mut() {
                    if pane.view.sync_workspace_float(false, false, false) {
                        pane.window.request_redraw();
                    }
                }
                return;
            }
        }
        let Some(profile) = self.runtime.profile.id() else {
            return;
        };
        let which = FloatingWindow::Workspace(workspace);
        let id = if let Some(id) = icon {
            if let Some(p) = self
                .panes
                .get(&id)
                .filter(|p| p.floating_place != Some(which))
            {
                let Some((size, _)) = p.view.preferred_window_size() else {
                    return;
                };
                let at = self.float_corner(event_loop, which, size);
                let pane = self.panes.get_mut(&id).unwrap();
                pane.floating_place = Some(which);
                if let Some((x, y)) = at {
                    pane.window
                        .set_outer_position(winit::dpi::PhysicalPosition::new(x, y));
                }
                if let Some(companion) = companion {
                    self.anchor_companion(id, companion);
                }
            }
            id
        } else {
            let Some(view) = self.host.workspace_float(workspace, profile, false) else {
                return;
            };
            let title = self.app_window_title();
            let id = self.open_pane(event_loop, view, &title);
            self.sync_pane_context();
            id
        };
        if command == Some(FloatCommand::Focus) {
            if let Some(panel) = companion {
                self.foreground_pane(panel);
            } else if let Some(view) = self.host.workspace_float(workspace, profile, true) {
                let title = self.app_window_title();
                let panel = self.open_pane(event_loop, view, &title);
                self.sync_pane_context();
                self.anchor_companion(id, panel);
                self.reveal_pane(panel);
                self.foreground_pane(panel);
                companion = Some(panel);
            }
        }
        for pane in self.panes.values_mut() {
            if pane
                .view
                .sync_workspace_float(true, companion.is_some(), reveal)
            {
                pane.window.request_redraw();
            }
        }
        if self.panes.get(&id).is_some_and(|p| {
            !p.stowed && p.view.visible_after_restore() && p.window.is_visible() != Some(true)
        }) {
            self.reveal_pane(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_peer_flips_and_clamps_on_secondary_displays() {
        let monitor = (-1920, 0, 0, 1080);
        for (x, y) in [(-64, 900), (-1920, 0), (-1920, 500), (-64, 500)] {
            let (left, top) = beside(monitor, (x, y, 64, 64), (400, 620), 12);
            assert!(
                left >= monitor.0 && top >= 0 && left + 400 <= monitor.2 && top + 620 <= monitor.3
            );
            assert!(left + 400 <= x || left >= x + 64 || top + 620 <= y || top >= y + 64);
        }
    }
}
