// SPDX-License-Identifier: MPL-2.0

//! Pointer regions are independent: public left navigator, document content,
//! or canvas world coordinates. Receiver layout resolves each anchor locally;
//! rail and headers never receive a pointer. Only joined contexts supply peers.
use super::MainView;
mod task_carets;
use koru_draw::geometry::Rect;
use koru_editor::presence::{PointerBadge, PointerMotion, draw_named_pointer, peer_color};
use koru_workspace::{
    Workspace,
    presence::{OwnerWitness, PeerView, Pointer, PointerAt, PresenceScope, View},
};
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};
use vello::{
    Scene,
    kurbo::{Affine, Shape},
};

#[derive(Clone, Copy, PartialEq)]
struct Geometry {
    scope: PresenceScope,
    canvas: Rect,
    pane: Rect,
    content: (u64, f64, f64, f64),
}

#[derive(Default)]
struct Cursor {
    motion: PointerMotion,
    label: PointerBadge,
    geometry: Option<Geometry>,
    source: Option<PeerView>,
    icon: Option<String>,
    anchor: Option<Pointer>,
    suspended: bool,
    crossing: Option<Rect>,
    absent_since: Option<Instant>,
}

impl Cursor {
    // The old room withdraws immediately; the next room's sample can arrive
    // one packet later. Keep only hidden history briefly, never a stale cursor.
    fn await_handoff(&mut self, now: Instant) -> bool {
        self.motion.suspend();
        let since = *self.absent_since.get_or_insert(now);
        now.saturating_duration_since(since) <= Duration::from_millis(250)
    }
}

#[derive(Default)]
pub(super) struct Pointers {
    owner: Option<OwnerWitness>,
    cursors: HashMap<(uuid::Uuid, uuid::Uuid, [u8; 32]), Cursor>,
    task_carets: HashMap<(uuid::Uuid, uuid::Uuid, [u8; 32]), task_carets::TaskCaretPaint>,
}

impl Pointers {
    pub(super) fn animating(&self) -> bool {
        self.owner.as_ref().is_some_and(OwnerWitness::is_current)
            && self
                .cursors
                .values()
                .any(|cursor| cursor.motion.animating())
    }
}

fn contains(bounds: Rect, headers: &[Rect], at: (f32, f32)) -> bool {
    bounds.w > 0.0
        && bounds.h > 0.0
        && bounds.contains(at.0, at.1)
        && !headers.iter().any(|header| header.contains(at.0, at.1))
}

// A room subscription changes between sidebar and document. The person
// and window do not: their motion must survive that transport handoff.
fn cursor_key(peer: &PeerView) -> (uuid::Uuid, uuid::Uuid, [u8; 32]) {
    let meta = peer.metadata();
    (meta.actor.profile.as_uuid(), meta.window, meta.endpoint)
}

fn crosses_sidebar(old: Geometry, new: Geometry, previous: Option<Pointer>, next: Pointer) -> bool {
    old.scope == new.scope
        && old.canvas == new.canvas
        && previous.is_some_and(|previous| {
            matches!(previous, Pointer::Sidebar { .. }) != matches!(next, Pointer::Sidebar { .. })
        })
}

fn same_anchor(a: Pointer, b: Pointer) -> bool {
    match (a, b) {
        (Pointer::Text { node: a, .. }, Pointer::Text { node: b, .. })
        | (Pointer::Row { node: a, .. }, Pointer::Row { node: b, .. })
        | (Pointer::Picture { node: a, .. }, Pointer::Picture { node: b, .. }) => a == b,
        (
            Pointer::Whitespace {
                before: a,
                after: b,
                ..
            },
            Pointer::Whitespace {
                before: c,
                after: d,
                ..
            },
        ) => a == c && b == d,
        (
            Pointer::Sidebar {
                navigator: a,
                node: b,
                ..
            },
            Pointer::Sidebar {
                navigator: c,
                node: d,
                ..
            },
        ) => a == c && b == d,
        (
            Pointer::TaskPart {
                document: a,
                node: b,
                part: p,
                ..
            },
            Pointer::TaskPart {
                document: c,
                node: d,
                part: q,
                ..
            },
        ) => a == c && b == d && p == q,
        (
            Pointer::Task {
                document: a,
                node: b,
                ..
            },
            Pointer::Task {
                document: c,
                node: d,
                ..
            },
        ) => a == c && b == d,
        (Pointer::Media { .. }, Pointer::Media { .. })
        | (Pointer::Canvas { .. }, Pointer::Canvas { .. })
        | (Pointer::Surface { .. }, Pointer::Surface { .. }) => true,
        _ => false,
    }
}

fn fraction(bounds: Rect, at: (f32, f32)) -> PointerAt {
    PointerAt::Surface {
        x: (at.0 - bounds.x) / bounds.w,
        y: (at.1 - bounds.y) / bounds.h,
    }
}

fn surface_point(bounds: Rect, x: u16, y: u16) -> (f32, f32) {
    (
        bounds.x + f32::from(x) / f32::from(u16::MAX) * bounds.w,
        bounds.y + f32::from(y) / f32::from(u16::MAX) * bounds.h,
    )
}

/// Workspace membership keeps avatars visible; pointers need a shared destination
/// unless this person is actively being followed.
fn pointer_destination_visible(
    following: bool,
    focused: Option<PresenceScope>,
    room: PresenceScope,
    view: View,
) -> bool {
    if following {
        return true;
    }
    let Some(focused) = focused.filter(|scope| scope.workspace == room.workspace) else {
        return false;
    };
    match view {
        View::Elsewhere { document } => focused.document == document,
        View::Here { .. } | View::Canvas { .. } => focused == room,
        _ => false,
    }
}

impl MainView {
    fn pointer_canvas(&self) -> Rect {
        let left = if self.regions.sidebar.w > 0.0 {
            self.rail_area().x + self.rail_area().w
        } else {
            self.regions.content.x
        };
        let right = self.regions.context.x + self.regions.context.w;
        Rect::new(
            left,
            self.regions.content.y,
            (right - left).max(0.0),
            self.regions.content.h,
        )
    }

    fn pointer_headers(&self) -> Vec<Rect> {
        self.panes
            .leaf_rects(self.content())
            .into_iter()
            .filter_map(|(path, _)| self.pane_header_rect(&path))
            .collect()
    }

    fn pointer_sidebar(&self) -> Option<Rect> {
        if self.regions.sidebar.w <= 0.0 {
            return None;
        }
        let pane = Self::pane_of(self.sidebar_rect());
        let top = self.regions.content.y.max(pane.y);
        let bottom = (pane.y + pane.h).min(self.regions.content.y + self.regions.content.h);
        let bounds = Rect::new(pane.x, top, pane.w, (bottom - top).max(0.));
        (bounds.w > 0. && bounds.h > 0.).then_some(bounds)
    }

    /// Only public workspace rows can become pointer anchors. Personal
    /// sections, private chat titles and filters are never transmitted.
    fn pointer_sidebar_rows(
        &self,
        navigator: koru_workspace::presence::Navigator,
    ) -> Vec<(koru_core::NodeId, Rect)> {
        use koru_workspace::presence::Navigator;
        let area = Self::pane_of(self.sidebar_rect());
        match navigator {
            Navigator::Documents | Navigator::Files => self
                .explore
                .row_rects(area)
                .into_iter()
                .filter_map(|(i, bounds)| Some((self.explore.row_node(i)?, bounds)))
                .collect(),
            Navigator::Tasks => {
                use crate::panes::explore::rail::RailRow;
                let rail = self.explore.rail();
                rail.rows(area, self.explore.rail_top(area))
                    .into_iter()
                    .filter_map(|(row, bounds)| match row {
                        RailRow::List(i) => Some((
                            koru_core::NodeId::from_uuid(rail.lists().get(i)?.id.as_uuid()),
                            bounds,
                        )),
                        _ => None,
                    })
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    fn sidebar_pointer_at(&self, x: f32, y: f32) -> Option<PointerAt> {
        use koru_workspace::presence::Navigator;
        let bounds = self.pointer_sidebar()?;
        if !bounds.contains(x, y) {
            return None;
        }
        let navigator = super::follow::wire_navigator(self.explore.navigator_mode());
        if !matches!(
            navigator,
            Navigator::Documents | Navigator::Files | Navigator::Tasks
        ) {
            return None;
        }
        let row = self
            .pointer_sidebar_rows(navigator)
            .into_iter()
            .find(|(_, rect)| rect.contains(x, y));
        let (node, area) = row.map_or((None, bounds), |(node, rect)| (Some(node), rect));
        let PointerAt::Surface { x, y } = fraction(area, (x, y)) else {
            unreachable!()
        };
        Some(PointerAt::Sidebar {
            navigator,
            node,
            x,
            y,
        })
    }

    fn sidebar_pointer_position(&self, pointer: Pointer) -> Option<((f32, f32), Rect)> {
        let Pointer::Sidebar {
            navigator,
            node,
            x,
            y,
        } = pointer
        else {
            return None;
        };
        if navigator != super::follow::wire_navigator(self.explore.navigator_mode()) {
            return None;
        }
        let bounds = self.pointer_sidebar()?;
        let area = match node {
            Some(node) => {
                self.pointer_sidebar_rows(navigator)
                    .into_iter()
                    .find(|(id, _)| id.as_uuid() == node)?
                    .1
            }
            None => bounds,
        };
        let at = surface_point(area, x, y);
        bounds.contains(at.0, at.1).then_some((at, bounds))
    }

    /// Resolve the region first; coordinates never span the left pane and a tab.
    pub(super) fn scoped_pointer_at(
        &self,
        x: f32,
        y: f32,
    ) -> Option<(PresenceScope, Option<PointerAt>)> {
        let destination = self.surface_destination();
        if matches!(destination, Some(View::Media { .. })) {
            let viewer = self.shared_viewer()?;
            if !viewer.stage_rect().contains(x, y) {
                return None;
            }
            let (x, y) = viewer.relative_point(x, y);
            return Some((
                self.presence.as_ref()?.workspace_scope()?,
                Some(PointerAt::Media { x, y }),
            ));
        }
        if self.presence_input_blocked() {
            return None;
        }
        if let Some(pointer) = self.sidebar_pointer_at(x, y) {
            return Some((self.presence.as_ref()?.workspace_scope()?, Some(pointer)));
        }
        let path = self.panes.focused_path();
        let pane = self.panes.view_rect_for(self.content(), path)?;
        if !pane.contains(x, y) || !contains(self.pointer_canvas(), &self.pointer_headers(), (x, y))
        {
            return None;
        }
        let tab = self.panes.group(path)?.active_tab();
        if tab.draft.is_some() || tab.whats_new.is_some() {
            return None;
        }
        if matches!(
            destination,
            Some(View::TaskList { .. } | View::TaskBucket { .. })
        ) && let super::TabView::Tasks(tasks) = &tab.view
        {
            return Some((
                self.presence.as_ref()?.workspace_scope()?,
                Some(tasks.presence_pointer(x - pane.x, y - pane.y)),
            ));
        }
        let adapter = tab.view.presence_adapter()?;
        // A valid document whose layout is momentarily unavailable keeps its
        // last sample. Returning None for the region still withdraws immediately.
        let pointer = adapter.pointer_at(x - pane.x, y - pane.y);
        Some((adapter.presence_scope()?, pointer))
    }

    pub(super) fn draw_pointers(&mut self, scene: &mut Scene, root: Affine, workspace: &Workspace) {
        let Some(owner) = self
            .presence
            .as_ref()
            .map(|owner| owner.witness())
            .filter(OwnerWitness::is_current)
        else {
            self.remote_pointers = Pointers::default();
            return;
        };
        if self
            .remote_pointers
            .owner
            .as_ref()
            .is_none_or(|old| !old.same_owner(&owner))
        {
            self.remote_pointers = Pointers::default();
        }
        self.remote_pointers.owner = Some(owner);
        self.draw_task_carets(scene, root);
        let destination = self.surface_destination();
        let media = matches!(destination, Some(View::Media { .. }));
        let bounds = if media {
            self.shared_viewer().unwrap().stage_rect()
        } else {
            self.pointer_canvas()
        };
        let headers = if media {
            Vec::new()
        } else {
            self.pointer_headers()
        };
        let focused = self
            .panes
            .group(self.panes.focused_path())
            .and_then(|group| group.active_tab().view.presence_adapter())
            .and_then(|adapter| adapter.presence_scope());
        let following = self
            .follow
            .as_ref()
            .filter(|follow| !follow.paused)
            .map(|follow| follow.target.profile);
        let visible = |peer: &PeerView, room| {
            if matches!(
                peer.state().view,
                View::TaskList { .. } | View::TaskBucket { .. } | View::Media { .. }
            ) {
                return destination == Some(peer.state().view);
            }
            !media
                && pointer_destination_visible(
                    following == Some(peer.metadata().actor.profile.as_uuid()),
                    focused,
                    room,
                    peer.state().view,
                )
        };
        let mut paths: Vec<_> = self
            .panes
            .leaf_rects(self.content())
            .into_iter()
            .map(|(path, _)| path)
            .collect();
        // If a document is shown twice, paint its pointer once in the focused copy.
        paths.sort_by_key(|path| path != self.panes.focused_path());
        let now = Instant::now();
        let mut live = HashSet::new();
        let mut seen = HashSet::new();
        let mut pending = Vec::new();
        if let Some(context) = self
            .presence
            .as_ref()
            .and_then(|owner| {
                koru_document::presence::Context::from_window(owner, owner.workspace_scope()?)
            })
            .filter(|context| context.is_current())
        {
            for peer in context.peers() {
                if !visible(peer, context.scope()) {
                    continue;
                }
                live.insert(cursor_key(peer));
                let Some(pointer) = peer.state().pointer else {
                    continue;
                };
                if !pointer.fits(peer.state().view) {
                    continue;
                }
                let resolved = if matches!(pointer, Pointer::Sidebar { .. }) && !media {
                    self.sidebar_pointer_position(pointer)
                } else if destination == Some(peer.state().view) {
                    match pointer {
                        Pointer::Media { x, y } => self.shared_viewer().map(|viewer| {
                            (
                                viewer.resolve_relative_point(
                                    x as f32 / 1_000_000.,
                                    y as f32 / 1_000_000.,
                                ),
                                viewer.stage_rect(),
                            )
                        }),
                        _ => {
                            let pane = self.focused_pane_rect();
                            match (&self.panes.focused().active_tab().view, pane) {
                                (super::TabView::Tasks(tasks), Some(pane)) => tasks
                                    .visible_pointer_position(pointer)
                                    .map(|(x, y)| ((pane.x + x, pane.y + y), pane)),
                                _ => None,
                            }
                        }
                    }
                } else {
                    None
                };
                let Some((at, pane)) = resolved else {
                    continue;
                };
                seen.insert(cursor_key(peer));
                pending.push((
                    peer.clone(),
                    at,
                    Geometry {
                        scope: match peer.state().view {
                            View::Elsewhere { document } => PresenceScope {
                                document,
                                ..context.scope()
                            },
                            _ => context.scope(),
                        },
                        canvas: bounds,
                        pane,
                        content: (0, 0., 0., 0.),
                    },
                    pointer,
                ));
            }
        }
        if media {
            paths.clear();
        }
        for path in paths {
            let Some(context) = self
                .presence_context(workspace, &path)
                .filter(|context| context.is_current())
            else {
                continue;
            };
            let Some(pane) = self.panes.view_rect_for(self.content(), &path) else {
                continue;
            };
            let Some(adapter) = self
                .panes
                .group(&path)
                .and_then(|group| group.active_tab().view.presence_adapter())
            else {
                continue;
            };
            for peer in context.peers() {
                if !visible(peer, context.scope()) {
                    continue;
                }
                live.insert(cursor_key(peer));
                let state = peer.state();
                let Some(pointer) = state.pointer.filter(|pointer| pointer.fits(state.view)) else {
                    continue;
                };
                if matches!(pointer, Pointer::Sidebar { .. }) || !seen.insert(cursor_key(peer)) {
                    continue;
                }
                let at = match pointer {
                    Pointer::Sidebar { .. } => None,
                    Pointer::Surface { x, y } => Some(surface_point(pane, x, y)),
                    _ => adapter
                        .pointer_position(pointer)
                        .map(|(x, y)| (pane.x + x, pane.y + y)),
                };
                let Some(at) = at else {
                    if let Some(cursor) = self.remote_pointers.cursors.get_mut(&cursor_key(peer)) {
                        cursor.motion.suspend();
                        cursor.suspended = true;
                    }
                    continue;
                };
                pending.push((
                    peer.clone(),
                    at,
                    Geometry {
                        scope: context.scope(),
                        canvas: bounds,
                        // The same destination can cross from its sidebar.
                        // Other document changes still snap.
                        pane,
                        content: if matches!(pointer, Pointer::Surface { .. }) {
                            (0, 0.0, 0.0, 0.0)
                        } else {
                            adapter.pointer_geometry()
                        },
                    },
                    pointer,
                ));
            }
        }
        self.remote_pointers.cursors.retain(|key, cursor| {
            seen.contains(key) || (live.contains(key) && cursor.await_handoff(now))
        });
        if pending.is_empty() {
            return;
        }
        // Clip the arrow and name too, not only its tip: neither may paint
        // over the rail or a tab header while crossing between panes.
        let full = vello::kurbo::Rect::new(
            bounds.x as f64,
            bounds.y as f64,
            (bounds.x + bounds.w) as f64,
            (bounds.y + bounds.h) as f64,
        );
        let mut clip = vello::kurbo::BezPath::new();
        clip.extend(full.path_elements(0.1));
        for header in &headers {
            let cut = vello::kurbo::Rect::new(
                header.x as f64,
                header.y as f64,
                (header.x + header.w) as f64,
                (header.y + header.h) as f64,
            )
            .intersect(full);
            if cut.width() > 0.0 && cut.height() > 0.0 {
                clip.extend(cut.path_elements(0.1));
            }
        }
        scene.push_clip_layer(vello::peniko::Fill::EvenOdd, root, &clip);
        for (peer, target, geometry, pointer) in pending {
            let cursor = self
                .remote_pointers
                .cursors
                .entry(cursor_key(&peer))
                .or_default();
            let crossing = cursor
                .geometry
                .is_some_and(|old| crosses_sidebar(old, geometry, cursor.anchor, pointer));
            let expired = cursor.absent_since.is_some_and(|since| {
                now.saturating_duration_since(since) > Duration::from_millis(250)
            });
            let snap = self.reduced_motion
                || expired
                || cursor.geometry.is_none_or(|old| {
                    !crossing
                        && (old.scope != geometry.scope
                            || old.pane != geometry.pane
                            || (!cursor.suspended && old != geometry))
                });
            if crossing && !snap {
                let old = cursor.geometry.unwrap().pane;
                let x = old.x.min(geometry.pane.x);
                let y = old.y.min(geometry.pane.y);
                cursor.crossing = Some(Rect::new(
                    x,
                    y,
                    (old.x + old.w).max(geometry.pane.x + geometry.pane.w) - x,
                    (old.y + old.h).max(geometry.pane.y + geometry.pane.h) - y,
                ));
            } else if snap {
                cursor.crossing = None;
            }
            if !snap
                && (cursor.suspended || cursor.anchor.is_some_and(|old| !same_anchor(old, pointer)))
            {
                cursor.motion.handoff(target, now);
            }
            cursor.absent_since = None;
            cursor.suspended = false;
            cursor.anchor = Some(pointer);
            cursor.geometry = Some(geometry);
            if cursor
                .source
                .as_ref()
                .is_none_or(|old| !std::ptr::eq(old.metadata(), peer.metadata()))
            {
                cursor.icon = peer
                    .metadata()
                    .member
                    .as_ref()
                    .and_then(|member| member.icon.clone());
            }
            let style = self
                .collaborator_styles
                .get(peer.metadata().actor.profile.as_uuid().as_u128());
            let profile_color = peer
                .metadata()
                .member
                .as_ref()
                .and_then(|member| member.color.as_deref());
            let color = peer_color(Some(style.cursor_color(profile_color)));
            cursor.source = Some(peer);
            let at = cursor.motion.update(Some(target), now, snap);
            if !cursor.motion.animating() {
                cursor.crossing = None;
            }
            let paint = cursor.crossing.unwrap_or(geometry.pane);
            if let Some(at) = at
                && contains(paint, &headers, at)
            {
                scene.push_clip_layer(
                    vello::peniko::Fill::NonZero,
                    root,
                    &koru_draw::scene::rect(paint.x, paint.y, paint.w, paint.h),
                );
                draw_named_pointer(
                    scene,
                    root,
                    &mut self.engine,
                    &mut cursor.label,
                    at,
                    cursor.icon.as_deref(),
                    color,
                    paint,
                );
                scene.pop_layer();
            }
        }
        scene.pop_layer();
    }
}

#[cfg(test)]
mod tests;
