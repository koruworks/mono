// SPDX-License-Identifier: MPL-2.0
//! The workspace icon is passive. Only its companion is ever a key window.

use super::*;
use crate::{FloatCommand, ItemAction};

/// The first free slot in the corner stack, then the next column.
fn vacant(
    (x, y): (i32, i32),
    (w, h): (i32, i32),
    (l, t, _, _): (i32, i32, i32, i32),
    occupied: &[(i32, i32, i32, i32)],
) -> (i32, i32) {
    let mut a = x;
    while a >= l {
        let mut b = y;
        while b >= t {
            if occupied
                .iter()
                .all(|&(xx, yy, ww, hh)| a + w <= xx || xx + ww <= a || b + h <= yy || yy + hh <= b)
            {
                return (a, b);
            }
            b -= h.max(1);
        }
        a -= w.max(1);
    }
    (x, y)
}

fn docked_by_drop(
    (x, y, w, h): (i32, i32, i32, i32),
    (a, b, width, height): (i32, i32, i32, i32),
) -> bool {
    let (cx, cy) = (x + w / 2, y + h / 2);
    (a..a + width).contains(&cx) && (b..b + height).contains(&cy)
}
fn physical(window: &Window) -> Option<(i32, i32, i32, i32)> {
    let p = window.outer_position().ok()?;
    let size = window.outer_size();
    Some((p.x, p.y, size.width as i32, size.height as i32))
}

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
            let corner = which.corner(
                (pos.x, pos.y),
                (size.width, size.height),
                scale,
                window_size,
                support,
            );
            if !matches!(which, FloatingWindow::Item { .. }) {
                return Some(corner);
            }
            let size = (
                (window_size.0 as f64 * scale).round() as i32,
                (window_size.1 as f64 * scale).round() as i32,
            );
            let mut occupied: Vec<_> = self
                .panes
                .values()
                .filter(|p| {
                    p.floating_place.is_some_and(|key| {
                        key != which && key.workspace().is_none_or(|id| id == self.runtime.current)
                    })
                })
                .filter_map(|p| physical(&p.window))
                .collect();
            // Reserve the shared slot even if it has yet to be opened.
            if let FloatingWindow::Item { .. } = which {
                let ws = self.runtime.current;
                let at = FloatingWindow::Workspace(ws).corner(
                    (pos.x, pos.y),
                    (monitor.size().width, monitor.size().height),
                    scale,
                    window_size,
                    support,
                );
                occupied.push((at.0, at.1, size.0, size.1));
            }
            Some(vacant(corner, size, bounds(&monitor), &occupied))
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

    /// The OS may consume the release. Reconcile only after the move ends,
    /// so passing over the shared icon en route never docks the item.
    fn dropped_item(&mut self) -> Option<FloatingWindow> {
        let (_, pane) = self.panes.iter_mut().find(|(_, p)| p.item_drag)?;
        if !press_ended_unseen(true) {
            return None;
        }
        pane.item_drag = false;
        let item = pane.floating_place?;
        if item.item_in(self.runtime.current).is_none()
            || pane.stowed
            || !pane.view.visible_after_restore()
            || pane.window.is_visible() != Some(true)
        {
            return None;
        }
        let source = physical(&pane.window)?;
        let target = FloatingWindow::Workspace(self.runtime.current)
            .find_in(self.panes.values().map(|p| (p.floating_place, p)))
            .filter(|p| !p.stowed && p.window.is_visible() == Some(true))
            .and_then(|p| physical(&p.window));
        if target.is_some_and(|rect| docked_by_drop(source, rect)) {
            Some(item)
        } else {
            self.runtime
                .settings
                .remember_floating(item, (source.0, source.1));
            None
        }
    }

    // Re-key a live icon and its companion in place. Scope changes must not
    // activate a window or discard a composer. Only the icon itself may
    // demote a profile pin, using its own current authorized snapshot.
    fn sync_item_scopes(&mut self) {
        let current = self.runtime.current;
        let mut changes = Vec::new();
        for p in self.panes.values() {
            if let Some(old @ FloatingWindow::Item { id, workspace }) = p.floating_place
                && let Some((home, profile)) = p.view.floating_item_scope()
                && workspace.is_none() != profile
                && self.runtime.settings.floating_items.contains(&old)
            {
                changes.push((old, id, home, profile));
            }
        }
        // A Bot may become profile-wide while its home icon is parked.
        // Consult only already-visible lists, never start a reader here.
        for &old in &self.runtime.settings.floating_items {
            if let FloatingWindow::Item {
                workspace: Some(home),
                id,
            } = old
                && home != current
                && self
                    .panes
                    .values()
                    .any(|p| p.view.profile_item_home(id) == Some(home))
            {
                changes.push((old, id, home, true));
            }
        }
        if changes.is_empty() {
            return;
        }
        for (old, id, home, profile) in changes {
            let item = self.runtime.settings.pin_item(id, home, profile);
            for pane in self.panes.values_mut() {
                if pane.floating_place == Some(old) {
                    pane.floating_place = Some(item);
                } else if pane.view.companion_item() != Some(old) {
                    continue;
                }
                pane.view.set_profile_item(profile.then_some(home));
            }
        }
        self.sync_pane_context();
    }

    fn sync_items(
        &mut self,
        event_loop: &ActiveEventLoop,
        pending: Option<(WindowId, FloatCommand)>,
    ) {
        let current = self.runtime.current;
        if self.runtime.live_workspace {
            self.sync_item_scopes();
        }
        let mut command = self.dropped_item().map(|item| (item, ItemAction::Dock));
        if let Some((
            origin,
            FloatCommand::Item {
                workspace,
                id,
                action,
            },
        )) = pending
            && workspace == current
            && self.runtime.live_workspace
            && !id.is_nil()
        {
            let item = if let ItemAction::Pin(_) = action {
                let home = self
                    .panes
                    .get(&origin)
                    .and_then(|p| p.view.profile_item_home(id));
                self.runtime
                    .settings
                    .pin_item(id, home.unwrap_or(workspace), home.is_some())
            } else {
                FloatingWindow::Item {
                    workspace: (!self.runtime.settings.floating_homes.contains_key(&id))
                        .then_some(workspace),
                    id,
                }
            };
            if let ItemAction::Pin(Some((x, y))) = action
                && let Some(p) = self.panes.get(&origin)
                && let Ok(pos) = p.window.inner_position()
            {
                let scale = p.window.scale_factor();
                let offset =
                    |n: i32| ((f64::from(n) * f64::from(self.zoom) - 32.) * scale).round() as i32;
                self.runtime
                    .settings
                    .remember_floating(item, (pos.x + offset(x), pos.y + offset(y)));
            }
            command = Some((item, action));
        }
        if let Some((item, action)) = command {
            let settings = &mut self.runtime.settings;
            match action {
                ItemAction::Dock | ItemAction::Forget => {
                    settings.unpin_item(item, action == ItemAction::Forget);
                }
                _ => {}
            }
            tracing::debug!(
                ?item,
                action = ?std::mem::discriminant(&action),
                count = settings.floating_items.len(),
                "updated floating windows"
            );
        }
        let mut remove = Vec::new();
        let mut icons = std::collections::BTreeMap::new();
        let mut companions = std::collections::BTreeMap::new();
        for (&id, pane) in &self.panes {
            let owner = pane.view.companion_item();
            let Some(which @ FloatingWindow::Item { .. }) = owner.or(pane.floating_place) else {
                continue;
            };
            if !self.runtime.live_workspace
                || !self.runtime.settings.floating_items.contains(&which)
                || (owner.is_some() && command == Some((which, ItemAction::Close)))
            {
                remove.push((id, owner.is_some()));
            } else if which.item_in(current).is_none() {
                if pane.window.is_visible() == Some(true) {
                    pane.window.set_visible(false);
                }
            } else if owner.is_some() {
                companions.insert(which, id);
            } else {
                icons.insert(which, id);
            }
        }
        for (id, companion) in remove {
            if companion {
                self.initiate_close(event_loop, id);
            } else {
                self.close_pane(event_loop, id);
            }
        }
        let Some(profile) =
            self.runtime.profile.id().filter(|_| {
                self.runtime.live_workspace && !self.quitting && !self.panes.is_empty()
            })
        else {
            return;
        };
        let active: Vec<_> = self
            .runtime
            .settings
            .floating_items
            .iter()
            .filter_map(|&item| item.item_in(current).map(|id| (item, id)))
            .collect();
        let mut ids = Vec::with_capacity(active.len());
        for (which, id) in active {
            let home = self.runtime.settings.floating_homes.get(&id).copied();
            let icon = if let Some(&handle) = icons.get(&which) {
                handle
            } else {
                let Some(mut view) = self.host.workspace_float(current, profile, false, Some(id))
                else {
                    continue;
                };
                view.set_profile_item(home);
                let title = self.app_window_title();
                let handle = self.open_pane(event_loop, view, &title);
                self.sync_pane_context();
                handle
            };
            let request = command
                .filter(|(item, _)| *item == which)
                .map(|(_, action)| action);
            let mut panel = companions.get(&which).copied();
            if request == Some(ItemAction::Focus)
                && self
                    .panes
                    .get(&icon)
                    .is_some_and(|p| p.view.visible_after_restore())
            {
                if let Some(peer) = panel {
                    self.foreground_pane(peer);
                } else if let Some(mut view) =
                    self.host.workspace_float(current, profile, true, Some(id))
                {
                    view.set_profile_item(home);
                    let title = self.app_window_title();
                    let peer = self.open_pane(event_loop, view, &title);
                    self.sync_pane_context();
                    self.anchor_companion(icon, peer);
                    self.reveal_pane(peer);
                    self.foreground_pane(peer);
                    panel = Some(peer);
                }
            }
            let reveal = matches!(request, Some(ItemAction::Focus | ItemAction::Pin(_)));
            if let Some(p) = self.panes.get_mut(&icon)
                && p.view.sync_workspace_float(true, panel.is_some(), reveal)
            {
                p.window.request_redraw();
            }
            let ready = self
                .panes
                .get(&icon)
                .is_some_and(|p| p.view.visible_after_restore());
            // A hidden admitted item still owns its count. An unverified
            // restored or revoked item must never subtract from the total.
            if self
                .panes
                .get(&icon)
                .is_some_and(|p| p.view.floating_item_scope().is_some())
            {
                ids.push(id);
            }
            if let Some(peer) = panel.and_then(|id| self.panes.get_mut(&id)) {
                peer.view.sync_workspace_float(ready, true, false);
            }
            let visible = ready && self.panes.get(&icon).is_some_and(|p| !p.stowed);
            for handle in [Some(icon), panel].into_iter().flatten() {
                if let Some(pane) = self.panes.get(&handle).filter(|p| !p.stowed) {
                    if visible
                        && pane.view.visible_after_restore()
                        && pane.window.is_visible() != Some(true)
                    {
                        self.reveal_pane(handle);
                    } else if (!visible || !pane.view.visible_after_restore())
                        && pane.window.is_visible() == Some(true)
                    {
                        pane.window.set_visible(false);
                    }
                }
            }
        }
        ids.sort_unstable();
        for pane in self.panes.values_mut() {
            if pane.view.sync_floating_items(&ids) {
                pane.window.request_redraw();
            }
        }
    }

    pub(super) fn sync_workspace_icon(&mut self, event_loop: &ActiveEventLoop) {
        if !koru_window::non_activating::is_supported()
            || self.panes.is_empty()
            || self.quitting
            || self.closing_for_update
        {
            return;
        }
        let pending = self
            .panes
            .iter_mut()
            .find_map(|(&id, p)| p.view.take_float_command().map(|cmd| (id, cmd)));
        let command = pending.map(|(_, cmd)| cmd);
        self.sync_items(event_loop, pending);
        if self.panes.is_empty() || self.quitting {
            return;
        }
        let workspace = self.runtime.current;
        let mut companion = self.panes.iter().find_map(|(&id, p)| {
            (p.view.floating_companion() && p.view.companion_item().is_none()).then_some(id)
        });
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
                    if pane.view.companion_item().is_some()
                        || matches!(pane.floating_place, Some(FloatingWindow::Item { .. }))
                    {
                        continue;
                    }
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
            let Some(view) = self.host.workspace_float(workspace, profile, false, None) else {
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
            } else if let Some(view) = self.host.workspace_float(workspace, profile, true, None) {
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
            if pane.view.companion_item().is_some()
                || matches!(pane.floating_place, Some(FloatingWindow::Item { .. }))
            {
                continue;
            }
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
    fn ten_slots_wrap_without_covering_the_shared_icon_or_each_other() {
        for d in [64, 96, 128] {
            let corner = (-d, 600 - d);
            let mut occupied = vec![(corner.0, corner.1, d, d)];
            for _ in 0..10 {
                let p = vacant(corner, (d, d), (-1440, 0, 0, 600), &occupied);
                let item = (p.0, p.1, d, d);
                assert!(p.0 >= -1440 && p.1 >= 0 && p.0 + d <= 0 && p.1 + d <= 600);
                assert!(occupied.iter().all(|&r| !docked_by_drop(item, r)));
                occupied.push(item);
            }
            assert!(docked_by_drop((-d + 4, 600 - d + 4, d, d), occupied[0]));
        }
    }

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
