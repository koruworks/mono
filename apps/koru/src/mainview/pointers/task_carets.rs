// SPDX-License-Identifier: MPL-2.0
//! Task carets are paint-only presence: no draft text, edits, focus or menus.
use super::*;
use koru_draw::{text::TextEngine, theme};
use koru_editor::presence::{Appearance, Geometry as CaretGeometry, NamedCaret};
use koru_ui::text_input::TextInput;
use koru_workspace::presence::TaskCaret;

pub(super) struct TaskCaretPaint {
    probe: TextInput,
    caret: NamedCaret,
    style: theme::TextStyle,
    font: theme::FontChoice,
}
impl TaskCaretPaint {
    fn new(engine: &mut TextEngine) -> Self {
        let style = theme::role::content_row();
        Self {
            probe: TextInput::new(engine, style),
            caret: NamedCaret::default(),
            style,
            font: theme::ui_font(),
        }
    }
    fn geometry(
        &mut self,
        engine: &mut TextEngine,
        field: Rect,
        shared: &TaskCaret,
    ) -> Option<CaretGeometry> {
        if self.style != theme::role::content_row() || self.font != theme::ui_font() {
            *self = Self::new(engine);
        }
        let pad = koru_ui::text_field::PAD;
        let mut caret = self.probe.caret_geometry(
            engine,
            Rect::new(field.x - pad, field.y, field.w + pad, field.h),
        )?;
        caret.x = (field.x + shared.x as f32 / 1_000_000. * field.h)
            .clamp(field.x, (field.x + field.w - caret.w).max(field.x));
        Some(CaretGeometry {
            caret: Some(caret),
            ..Default::default()
        })
    }
}

impl MainView {
    pub(super) fn draw_task_carets(&mut self, scene: &mut Scene, root: Affine) {
        let Some(destination @ (View::TaskList { .. } | View::TaskBucket { .. })) =
            self.surface_destination()
        else {
            self.remote_pointers.task_carets.clear();
            return;
        };
        let Some(context) = self
            .presence
            .as_ref()
            .and_then(|owner| {
                koru_document::presence::Context::from_window(owner, owner.workspace_scope()?)
            })
            .filter(|context| context.is_current())
        else {
            self.remote_pointers.task_carets.clear();
            return;
        };
        let Some(pane) = self.focused_pane_rect() else {
            return;
        };
        let super::super::TabView::Tasks(tasks) = &self.panes.focused().active_tab().view else {
            return;
        };
        let pending: Vec<_> = context
            .peers()
            .iter()
            .filter_map(|peer| {
                if peer.state().view != destination {
                    return None;
                }
                let caret = peer.state().task_caret.as_ref()?;
                let (field, clip) = tasks.task_caret_field(caret)?;
                Some((peer.clone(), caret.clone(), field, clip))
            })
            .collect();
        let mut live = HashSet::new();
        for (peer, caret, field, clip) in pending {
            let key = cursor_key(&peer);
            live.insert(key);
            let style = self
                .collaborator_styles
                .get(peer.metadata().actor.profile.as_uuid().as_u128());
            let profile_color = peer
                .metadata()
                .member
                .as_ref()
                .and_then(|member| member.color.as_deref());
            let color = peer_color(Some(style.cursor_color(profile_color)));
            let name = super::super::follow::member_name(&peer);
            let painted = self
                .remote_pointers
                .task_carets
                .entry(key)
                .or_insert_with(|| TaskCaretPaint::new(&mut self.engine));
            let Some(geometry) = painted.geometry(&mut self.engine, field, &caret) else {
                continue;
            };
            painted.caret.draw(
                scene,
                root * Affine::translate((pane.x as f64, pane.y as f64)),
                &mut self.engine,
                &geometry,
                &Appearance {
                    public_name: name,
                    show_name: style.show_name,
                    caret: color,
                    selection: color.multiply_alpha(0.18),
                },
                clip,
            );
        }
        self.remote_pointers
            .task_carets
            .retain(|key, _| live.contains(key));
    }
}

#[cfg(test)]
mod tests;
