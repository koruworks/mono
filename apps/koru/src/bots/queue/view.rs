// SPDX-License-Identifier: MPL-2.0
use super::*;
use elements::{LIST, pitch};
use koru_core::schema::WorkspaceDoc;
use koru_draw::{
    ImageCache,
    el::{FrameCx, Interaction, Name},
    geometry::Rect,
};
use koru_workspace::Workspace;
use koru_workspace_host::{ImeTarget, ImeTargetId, View, accessibility::Revision};
use vello::{Scene, kurbo::Affine};
use winit::{
    event::{Ime, MouseScrollDelta},
    keyboard::{Key as Input, ModifiersState, NamedKey},
};

impl QueueView {
    pub(super) fn key_for(&self, action: Action) -> Id {
        let mut r = Revision::new();
        r.uuid(self.owner)
            .str(&format!("{}/{action:?}", self.opening));
        if matches!(action, Action::Conversation(_) | Action::MoreThreads) {
            r.u64(self.epoch);
        }
        Id::model(r.finish().into(), "waiting-control")
    }
    fn instance(&self, key: Id) -> u64 {
        let mut r = Revision::new();
        r.uuid(self.owner).str(&format!("{key:?}"));
        r.finish()
    }
    pub(crate) fn controls(&self) -> Vec<(u64, String, Rect, bool)> {
        let mut controls = vec![];
        if let Some(frame) = &self.frame {
            for n in &frame.nodes {
                if let (Some(key), Some(Name::Text(label))) = (n.key, &n.label) {
                    controls.push((self.instance(key), label.clone(), n.rect, n.focusable));
                }
            }
        }
        controls
    }
    fn field_index(&self, id: u64) -> Option<usize> {
        self.controls.iter().find_map(|(key, a)| match a {
            Action::Input(i) if self.instance(*key) == id => Some(*i),
            _ => None,
        })
    }
    pub(crate) fn field_value(&self, id: u64) -> Option<String> {
        let index = self.field_index(id)?;
        if self.directory.is_some() {
            return Some(self.inputs.get(index)?.borrow().value());
        }
        let item = &self.current.as_ref()?.card.item;
        let secret = matches!(item.question.as_ref().map(|q|&q.prompt),Some(thread::Prompt::Questions{questions,..}) if questions.get(index)?.secret);
        Some(if secret {
            String::new()
        } else {
            self.inputs.get(index)?.borrow().value()
        })
    }
    pub(crate) fn set_value(&mut self, id: u64, text: &str) -> bool {
        let Some(i) = self.field_index(id) else {
            return false;
        };
        self.inputs[i].borrow_mut().set_text(&mut self.engine, text);
        self.input_changed(i);
        true
    }
    pub(crate) fn focused_id(&self) -> Option<u64> {
        self.controls
            .iter()
            .find(|(_, a)| Some(*a) == self.focus)
            .map(|(k, _)| self.instance(*k))
    }
    pub(crate) fn accessible_action(&mut self, id: u64, action: accesskit::Action) -> bool {
        let Some(&(key, a)) = self.controls.iter().find(|(k, _)| self.instance(*k) == id) else {
            return false;
        };
        match action {
            accesskit::Action::Click => self.activate(a),
            accesskit::Action::Focus => {
                self.move_focus(key, a);
                true
            }
            _ => false,
        }
    }
    pub(crate) fn revise(&self, r: &mut Revision) {
        r.uuid(self.owner).str(&format!(
            "{}/{}/{:?}/{}",
            self.opening, self.revision, self.focus, self.scroll
        ));
    }
    fn move_focus(&mut self, key: Id, a: Action) {
        self.focus = Some(a);
        if let Action::History(history::Move::Pick(koru_ui::date_grid::Control::Day(d))) = a
            && let Some(h) = &mut self.history
        {
            h.calendar = Some(d);
        }
        if let Some((_, offset)) = self.frame.as_ref().and_then(|f| f.reveal(key)) {
            self.scroll = offset.max(0.);
        }
    }
    fn hit(&self, x: f32, y: f32) -> Option<Action> {
        let key = self.frame.as_ref()?.hit_at(x, y)?;
        self.controls.iter().find(|c| c.0 == key).map(|c| c.1)
    }
    pub(super) fn capture_anchor(&mut self) {
        if self.current.is_some() || self.menu.is_some() {
            return;
        }
        let Some(frame) = &self.frame else { return };
        for &(key, action) in &self.controls {
            if let Action::View(id) = action
                && let Some(node) = frame.node(key)
                && node.rect.y + node.rect.h > 0.
            {
                self.anchor = Some((id, node.rect.y));
                return;
            }
        }
    }
    fn focused_field(&self) -> Option<(usize, Rect)> {
        let a @ Action::Input(i) = self.focus? else {
            return None;
        };
        let rect = self.frame.as_ref()?.node(self.key_for(a))?.rect;
        self.inputs.get(i)?;
        Some((i, rect))
    }
    fn step(&mut self, back: bool) -> bool {
        if self.controls.is_empty() {
            return false;
        }
        let n = self.controls.len();
        let index = self
            .controls
            .iter()
            .position(|(_, a)| Some(*a) == self.focus)
            .map_or(if back { n - 1 } else { 0 }, |i| {
                if back { (i + n - 1) % n } else { (i + 1) % n }
            });
        let (key, a) = self.controls[index];
        self.move_focus(key, a);
        true
    }
    fn menu_on(&mut self, action: Action) -> bool {
        match action {
            Action::Menu(_) | Action::More(_) => self.activate(action),
            Action::View(id @ CardId::Result(_)) => self.activate(Action::More(id)),
            _ => false,
        }
    }
    pub(super) fn layout(&mut self, l: Lang) -> (koru_draw::el::El, Frame) {
        let (tree, controls) = self.elements(l);
        let interaction = Interaction {
            hot: self.hot.map(|a| self.key_for(a)),
            pressed: None,
            focused: self.focus.map(|a| self.key_for(a)),
        };
        let (w, h) = self.viewport;
        let f = tree.layout(
            &mut self.engine,
            &mut self.cache,
            Rect::new(0., 0., w, h),
            FrameCx::root().with_interaction(interaction),
        );
        self.controls = controls;
        (tree, f)
    }
    pub(super) fn paint(&mut self, scene: &mut Scene, root: Affine, l: Lang) {
        let (mut tree, mut f) = self.layout(l);
        // A returned history row, or the day reached with a month key,
        // may be outside a short viewport. Reveal once after navigation.
        if self.history.is_some()
            && self.frame.is_none()
            && let Some(a) = self.focus
            && let Some((_, offset)) = f.reveal(self.key_for(a))
        {
            self.scroll = offset;
            (tree, f) = self.layout(l);
        }
        if let Some((id, y)) = self.anchor
            && !self.reading
            && !self.dirty
        {
            self.anchor = None;
            let key = self.key_for(Action::View(id));
            if f.node(key).is_none()
                && let Some(i) = self
                    .rows
                    .as_ref()
                    .and_then(|rows| rows.rows.iter().position(|r| r.first.order.id == id))
            {
                self.scroll = pitch() * i as f32;
                (tree, f) = self.layout(l);
            }
            if let Some(node) = f.node(key) {
                self.scroll = (self.scroll + node.rect.y - y).max(0.);
                (tree, f) = self.layout(l);
            }
        }
        if let Some((_, offset)) = f.node(LIST).and_then(|n| n.scroll) {
            self.scroll = offset;
        }
        f.paint(&tree, scene, root, &mut self.engine);
        self.frame = Some(f);
    }
}

impl View for QueueView {
    fn key(
        &mut self,
        _: &mut WorkspaceDoc,
        key: &Input,
        text: Option<&str>,
        mods: ModifiersState,
    ) -> bool {
        if let Some(Action::Input(i)) = self.focus
            && i < self.inputs.len()
            && (self.directory.is_some() || self.focused_field().is_some())
        {
            let handled = self.inputs[i]
                .borrow_mut()
                .key(&mut self.engine, key, text, mods);
            if matches!(handled, koru_ui::text_field::Typed::Handled) {
                self.input_changed(i);
                return true;
            }
        }
        if let Some(h) = &self.history {
            if matches!(key, Input::Named(NamedKey::Escape)) {
                return self.navigate(history::Move::Back);
            }
            if let Input::Named(
                n @ (NamedKey::ArrowLeft
                | NamedKey::ArrowRight
                | NamedKey::ArrowUp
                | NamedKey::ArrowDown
                | NamedKey::PageUp
                | NamedKey::PageDown),
            ) = key
                && h.calendar.is_some()
            {
                if let Some(day) = h
                    .grid(&self.zone)
                    .and_then(|g| g.navigation(*n, crate::format::lang().is_rtl()))
                {
                    self.calendar_focus(day);
                }
                return true;
            }
        }
        match key {
            Input::Named(NamedKey::Tab | NamedKey::ArrowDown | NamedKey::ArrowUp) => {
                self.step(mods.shift_key() || matches!(key, Input::Named(NamedKey::ArrowUp)))
            }
            Input::Named(NamedKey::Escape) if self.menu.is_some() => self.activate(Action::Cancel),
            Input::Named(NamedKey::Escape) if self.directory.is_some() => {
                self.activate(Action::Tab(None))
            }
            Input::Named(NamedKey::Escape) if self.current.is_some() || self.filter.is_some() => {
                self.activate(Action::Back)
            }
            Input::Named(NamedKey::Escape) => {
                self.target = Some(Target::Return);
                true
            }
            Input::Named(NamedKey::ContextMenu) => self.focus.is_some_and(|a| self.menu_on(a)),
            Input::Named(NamedKey::Enter | NamedKey::Space) => self
                .focus
                .is_some_and(|a| self.controls.iter().any(|c| c.1 == a) && self.activate(a)),
            Input::Named(NamedKey::Home) => {
                self.scroll = 0.;
                true
            }
            Input::Named(NamedKey::End) => {
                self.scroll = f32::MAX;
                true
            }
            Input::Named(NamedKey::PageUp | NamedKey::PageDown) => {
                self.scroll = (self.scroll
                    + if matches!(key, Input::Named(NamedKey::PageUp)) {
                        -self.viewport.1
                    } else {
                        self.viewport.1
                    })
                .max(0.);
                true
            }
            _ => false,
        }
    }
    fn ime_target(&self) -> Option<ImeTarget> {
        let (i, rect) = self.focused_field()?;
        Some(ImeTarget {
            id: ImeTargetId {
                owner: self.owner.as_u128() as u64,
                control: self.focused_id()?,
            },
            cursor_area: self.inputs[i].borrow().ime_cursor_area(rect),
        })
    }
    fn ime(&mut self, _: &mut WorkspaceDoc, target: ImeTargetId, event: &Ime) -> bool {
        if self.ime_target().is_none_or(|t| t.id != target) {
            return false;
        }
        let Some((i, _)) = self.focused_field() else {
            return false;
        };
        let changed = self.inputs[i].borrow_mut().ime(&mut self.engine, event);
        if changed {
            self.input_changed(i);
        }
        changed
    }
    fn context_menu(&mut self, _: &mut WorkspaceDoc, x: f32, y: f32) -> bool {
        self.hit(x, y).is_some_and(|a| self.menu_on(a))
    }
    fn mouse_down(&mut self, _: &mut WorkspaceDoc, x: f32, y: f32, _: bool) -> bool {
        if let Some(g) = self.frame.as_ref().and_then(|f| f.scrollbar(LIST))
            && g.on_thumb(x, y)
        {
            self.drag = Some(y - g.thumb_top);
            return true;
        }
        let Some(a) = self.hit(x, y) else {
            return false;
        };
        self.focus = Some(a);
        if let Some((i, rect)) = self.focused_field() {
            self.inputs[i]
                .borrow_mut()
                .click(&mut self.engine, rect, x, y);
            return true;
        }
        self.activate(a)
    }
    fn mouse_move(&mut self, x: f32, y: f32) -> bool {
        if let Some(grab) = self.drag
            && let Some(v) = self
                .frame
                .as_ref()
                .and_then(|f| f.drag_offset(LIST, y, grab))
        {
            self.scroll = v;
            return true;
        }
        if let Some((i, rect)) = self.focused_field()
            && self.inputs[i].borrow_mut().drag(&mut self.engine, rect, x)
        {
            return true;
        }
        let hot = self.hit(x, y);
        let changed = hot != self.hot;
        self.hot = hot;
        changed
    }
    fn mouse_up(&mut self, _: &mut WorkspaceDoc) -> bool {
        for field in &self.inputs {
            field.borrow_mut().release();
        }
        self.drag.take().is_some()
    }
    fn mouse_double_click(&mut self, _: &WorkspaceDoc, _: f32, _: f32) -> bool {
        false
    }
    fn scroll_by(&mut self, d: MouseScrollDelta) {
        let dy = match d {
            MouseScrollDelta::LineDelta(_, y) => {
                y * koru_draw::theme::role::ui().metrics.line_height * 3.
            }
            MouseScrollDelta::PixelDelta(p) => p.y as f32,
        };
        self.scroll = (self.scroll - dy).max(0.);
        if self.directory.is_none()
            && !self.reading
            && !self.dirty
            && self.current.is_none()
            && self.menu.is_none()
        {
            if self.more
                && dy < 0.
                && self
                    .rows
                    .as_ref()
                    .is_some_and(|r| self.scroll + self.viewport.1 >= pitch() * r.rows.len() as f32)
            {
                self.activate(Action::MoreRows);
            } else if self.first > 0 && dy > 0. && self.scroll < pitch() {
                self.activate(Action::Earlier);
            }
        }
    }
    fn set_viewport(&mut self, w: f32, h: f32) {
        self.viewport = (w, h);
    }
    fn adopt(&mut self, _: &WorkspaceDoc) {}
    fn reseat(&mut self, _: &WorkspaceDoc) {
        self.invalidate_read();
    }
    fn invalidate(&mut self) {
        self.cache.clear();
        self.reset_controls();
    }
    fn maintenance_deadline(&self) -> Option<Instant> {
        self.deadline
    }
    fn maintain(&mut self, _: &mut WorkspaceDoc, now: Instant) -> bool {
        self.tick(now)
    }
    fn draw(
        &mut self,
        scene: &mut Scene,
        _: &Workspace,
        _: &ImageCache,
        root: Affine,
        _: bool,
        _: (f32, f32),
    ) {
        self.paint(scene, root, crate::format::lang());
    }
}
