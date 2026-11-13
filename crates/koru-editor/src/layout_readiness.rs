// SPDX-License-Identifier: MPL-2.0

//! UI-owned preparation invalidation, independent of document versions.
use std::{cell::Cell, rc::Rc};

use crate::{Body, ViewState};

#[cfg(test)]
mod tests;

#[derive(Clone, Default)]
pub(crate) struct Clock(Rc<Cell<u64>>);
impl Clock {
    pub(crate) fn invalidate(&self) {
        self.0.set(self.0.get().wrapping_add(1));
    }
    fn stamp(&self) -> Stamp {
        Stamp(self.clone(), self.0.get())
    }
}
#[derive(Clone)]
struct Stamp(Clock, u64);
impl PartialEq for Stamp {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0.0, &other.0.0) && self.1 == other.1
    }
}

/// One constant-time cache key. Scroll is an input even without a content
/// change: the new visible band may contain deliberately unshaped rows.
#[derive(Clone, PartialEq)]
pub(crate) struct Inputs {
    body: Stamp,
    viewport: (f32, f32),
    wrap_width: f32,
    inset: f32,
    scroll: f32,
    content_viewport_h: f32,
    metrics: koru_draw::theme::DocMetrics,
    focus: Option<koru_core::NodeId>,
    table_source: Option<koru_core::NodeId>,
    diagram_text: Option<koru_core::NodeId>,
    reminder_faces: Option<(u64, u64)>,
}
impl Inputs {
    pub(crate) fn of(body: &Body, view: &ViewState, inset: f32) -> Self {
        Self {
            body: body.layout_clock.stamp(),
            viewport: view.viewport,
            wrap_width: view.view_mode.effective_w(view.viewport.0),
            inset,
            scroll: view.scroll,
            content_viewport_h: view.content_viewport_h(),
            metrics: body.metrics(),
            focus: body.focused().map(|row| row.id),
            table_source: view.table_source,
            diagram_text: view.diagram_text_open,
            // Trailing chip widths affect reserved reminder space, although
            // the same face replacement without reminders is paint-only.
            reminder_faces: (!view.reminder_chips.is_empty())
                .then_some((view.tags.generation, view.lists.generation)),
        }
    }
}
