// SPDX-License-Identifier: MPL-2.0

//! **A window described by a script** (`koru --frond <folder>`).
//!
//! The script says what the window is made of and hears what a person did. It
//! never draws, never waits on this thread and never holds anything of
//! Koru's: it runs on its own thread (`koru-frond-runtime`), is sent a copy
//! of the workspace's listing, and answers with a tree. This module turns that
//! tree into Koru's own elements and keeps what must not depend on a script:
//! scrolling, the keyboard's place, the caption, and the way back to Classic
//! Koru.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use accesskit::{Action, Role};
use koru_core::explore::ExploreEntry;
use koru_core::schema::WorkspaceDoc;
use koru_core::{DocumentId, ProfileId, WorkspaceEntry, WorkspaceId};
use koru_draw::geometry::Rect;
use koru_draw::text::TextEngine;
use koru_draw::{ImageCache, el, theme};
use koru_frond_runtime::{
    Bundle, FromWorker, FrondError, FrondEvent, FrondSnapshot, FrondSource, FrondWorker,
    FsFrondSource, Scope, WorkspaceInfo,
};
use koru_i18n::{Key, Lang, t};
use koru_keys::ShortcutId;
use koru_shell_chrome::status_chip;
use koru_ui::caption;
use koru_ui::tooltip::{Tooltip, TooltipContent};
use koru_window::WindowRequest;
use koru_workspace::{StoreTrouble, Workspace};
use koru_workspace_host::accessibility::{
    self, CaptionGeometry, ControlPart, ObjectKey, Occurrence, Revision, SemanticNode, ViewSlot,
    WindowSlot,
};
use koru_workspace_host::cli::Rejected;
use koru_workspace_host::{PaneRequest, View};
use vello::Scene;
use vello::kurbo::Affine;
use winit::event::MouseScrollDelta;
use winit::keyboard::{Key as WinitKey, ModifiersState, NamedKey};
use winit::window::CursorIcon;

use crate::mainview::accessibility::Shell;
use chrome::{CLASSIC, COPY, OFFLINE, RETRY, SURFACE};
use lower::{Lists, Target};

mod chrome;
mod lower;
mod snapshot_bridge;

/// The window's first size, and the smallest it may be made.
const SIZE: ((f32, f32), (f32, f32)) = ((1100.0, 720.0), (520.0, 320.0));
const LINE_SCROLL: f32 = 40.0;

/// Opens the Frond's folder, again for each worker.
pub(crate) type OpenSource = Arc<dyn Fn() -> Box<dyn FrondSource> + Send + Sync>;
pub(crate) type Wake = Arc<dyn Fn() + Send + Sync>;

/// Which Frond a window is for: what its manifest said when Koru started.
#[derive(Clone)]
pub(crate) struct Frond {
    pub id: String,
    pub name: String,
    pub source: OpenSource,
}

/// The Frond `--frond` names, or what to say and exit with.
pub(crate) fn load(dir: &std::path::Path) -> Result<Frond, Rejected> {
    if !koru_features::frond() {
        return Err(Rejected::frond_disabled());
    }
    // Made absolute now: the folder is read again long after this.
    let dir = std::path::absolute(dir).map_err(|e| Rejected::frond_invalid(e.to_string()))?;
    let source: OpenSource = Arc::new(move || Box::new(FsFrondSource::new(dir.clone())));
    let bundle =
        Bundle::load(&*source()).map_err(|error| Rejected::frond_invalid(error.to_string()))?;
    Ok(Frond {
        id: bundle.manifest.id,
        name: bundle.manifest.name,
        source,
    })
}

pub struct FrondView {
    frond: Frond,
    wake: Wake,
    worker: Option<FrondWorker>,
    /// Whose listing `entries` is. The worker is for the same pair.
    scope: Option<(ProfileId, WorkspaceId)>,
    workspaces: Vec<WorkspaceEntry>,
    entries: Vec<ExploreEntry>,
    trashed: Vec<ExploreEntry>,
    lang: Lang,

    snapshot: Option<Arc<FrondSnapshot>>,
    failure: Option<FrondError>,
    lists: Lists,

    engine: TextEngine,
    cache: el::TextCache,
    tree: el::El,
    frame: el::Frame,
    targets: HashMap<el::Key, Target>,
    stops: Vec<el::Key>,

    viewport: (f32, f32),
    pointer: (f32, f32),
    maximized: bool,
    pressed: Option<el::Key>,
    focus: Option<el::Key>,
    /// The last thing a person used was the keyboard, so its place is shown.
    by_keyboard: bool,
    /// The list whose scrollbar is held, and how far below its top.
    drag: Option<(String, f32)>,
    tooltip: Tooltip,
    trouble: Option<StoreTrouble>,
    trouble_open: bool,
    window: WindowSlot,

    leaving: bool,
    request: Option<PaneRequest>,
    outgoing: Option<WindowRequest>,
    debug: bool,
}

impl FrondView {
    pub(crate) fn new(frond: Frond, wake: Wake) -> Self {
        let mut engine = TextEngine::new();
        let mut cache = el::TextCache::default();
        let tree = el::col("Frond window");
        let frame = tree.layout(
            &mut engine,
            &mut cache,
            Rect::new(0.0, 0.0, 0.0, 0.0),
            el::FrameCx::root(),
        );
        let mut view = Self {
            frond,
            wake,
            worker: None,
            scope: None,
            workspaces: Vec::new(),
            entries: Vec::new(),
            trashed: Vec::new(),
            lang: crate::format::lang(),
            snapshot: None,
            failure: None,
            lists: Lists::default(),
            engine,
            cache,
            tree,
            frame,
            targets: HashMap::new(),
            stops: Vec::new(),
            viewport: SIZE.0,
            pointer: (-1.0, -1.0),
            maximized: false,
            pressed: None,
            focus: None,
            by_keyboard: false,
            drag: None,
            tooltip: Tooltip::default(),
            trouble: None,
            trouble_open: false,
            window: WindowSlot::from_raw(0),
            leaving: false,
            request: None,
            outgoing: None,
            debug: koru_env::switch(koru_env::name::KORU_FROND_DEBUG),
        };
        view.layout();
        view
    }

    // ------------------------------------------------------------ the script

    /// Send the script what it may read, starting it if it is not running.
    fn send_data(&mut self) {
        let Some((profile, workspace)) = self.scope else {
            return;
        };
        self.lang = crate::format::lang();
        if self.worker.is_none() {
            let wake = self.wake.clone();
            let scope = Scope {
                profile: profile.to_storage(),
                workspace: workspace.to_storage(),
            };
            match FrondWorker::spawn(scope, (self.frond.source)(), move || wake()) {
                Ok(worker) => self.worker = Some(worker),
                Err(error) => {
                    self.failed(
                        0,
                        FrondError::new(
                            koru_frond_runtime::Code::EngineUnavailable,
                            error.to_string(),
                        ),
                    );
                    return;
                }
            }
        }
        let info = WorkspaceInfo {
            id: workspace.to_storage(),
            name: self
                .workspaces
                .iter()
                .find(|entry| entry.id == workspace)
                .map(|entry| entry.name.clone())
                .unwrap_or_default(),
        };
        let data = snapshot_bridge::snapshot(info, &self.entries, &self.trashed, self.lang);
        if let Some(worker) = &self.worker {
            worker.set_data(Arc::new(data));
        }
    }

    fn drain(&mut self) -> bool {
        let said = self
            .worker
            .as_ref()
            .map_or_else(Vec::new, FrondWorker::drain);
        let changed = !said.is_empty();
        for message in said {
            match message {
                FromWorker::Snapshot(snapshot) => {
                    self.lists
                        .follow(&snapshot.tree, self.viewport.1 - theme::CAPTION_H);
                    self.failure = None;
                    if self.debug {
                        let timings = snapshot.timings;
                        tracing::info!(
                            target: "koru::frond",
                            generation = snapshot.generation,
                            start_ms = timings.start.map(|t| t.as_secs_f64() * 1000.0),
                            event_ms = timings.event.map(|t| t.as_secs_f64() * 1000.0),
                            render_ms = timings.render.as_secs_f64() * 1000.0,
                            nodes = timings.counts.nodes,
                            rows = timings.counts.rows,
                            "frond drew"
                        );
                    }
                    self.snapshot = Some(snapshot);
                }
                FromWorker::Failed { generation, error } => self.failed(generation, error),
            }
        }
        if changed {
            let shaped = self.cache.misses();
            self.layout();
            if self.debug {
                tracing::info!(
                    target: "koru::frond",
                    layouts = self.cache.misses() - shaped,
                    elements = self.frame.nodes.len(),
                    "frond laid out"
                );
            }
        }
        changed
    }

    fn failed(&mut self, generation: u64, error: FrondError) {
        // The code and the place, never what the script said: that can hold a
        // document's title.
        tracing::warn!(
            target: "koru::frond",
            frond_id = %self.frond.id,
            generation,
            reason_code = error.code.as_str(),
            line = error.at.as_ref().map(|at| at.line),
            column = error.at.as_ref().map(|at| at.column),
            "frond failed"
        );
        self.failure = Some(error);
    }

    fn emit(&self, event: FrondEvent) {
        if let (Some(worker), Some(snapshot)) = (&self.worker, &self.snapshot) {
            worker.event(snapshot.generation, event);
        }
    }

    // ------------------------------------------------------------ the window

    fn build(&mut self) -> el::El {
        self.targets.clear();
        self.stops.clear();
        let width = self.viewport.0;
        let name = self
            .snapshot
            .as_ref()
            .map_or(&self.frond.name, |snapshot| &snapshot.name)
            .clone();
        let header = chrome::header(&mut self.engine, self.lang, &name, self.trouble.is_some());
        let body = if let Some(snapshot) = &self.snapshot {
            let lowered = lower::lower(&snapshot.tree, &self.lists, &mut self.engine, width);
            self.targets = lowered.targets;
            self.stops = lowered.stops;
            lowered.el
        } else if let Some(error) = &self.failure {
            self.stops = vec![RETRY, COPY];
            chrome::failed(&mut self.engine, self.lang, width, &error.to_string())
        } else if self.scope.is_none() {
            chrome::no_workspace(&mut self.engine, self.lang, width)
        } else {
            el::col("Frond starting").fill()
        };
        el::col("Frond window").child(header).child(body)
    }

    fn layout(&mut self) {
        let (w, h) = self.viewport;
        // Twice at most: a list is first built for the height it had, and
        // again when this frame gave it another.
        for _ in 0..2 {
            self.tree = self.build();
            let hot = self.frame.hit_at(self.pointer.0, self.pointer.1);
            let focused = self.shown_focus();
            self.frame = self.tree.layout(
                &mut self.engine,
                &mut self.cache,
                Rect::new(0.0, 0.0, w, h),
                el::FrameCx::root().with_interaction(el::Interaction {
                    hot: self.pressed.or(hot),
                    focused,
                    pressed: self.pressed,
                }),
            );
            let again = self
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| self.lists.measure(&self.frame, &snapshot.tree));
            if !again {
                break;
            }
        }
        if self
            .focus
            .is_some_and(|key| key != CLASSIC && !self.stops.contains(&key))
        {
            self.focus = None;
        }
    }

    fn list(&self, id: &str) -> Option<&koru_frond_runtime::tree::VirtualList> {
        lower::find_list(&self.snapshot.as_ref()?.tree, id)
    }

    /// The row the keyboard is on, when a list has it.
    fn row_in_focus(&self) -> Option<(String, usize)> {
        let Target::List(list) = self.targets.get(&self.focus?)? else {
            return None;
        };
        Some((list.clone(), self.lists.get(list)?.list.selected))
    }

    /// The control the keyboard is on. In a list that is one of its rows.
    fn focused_control(&self) -> Option<el::Key> {
        match self.row_in_focus() {
            Some((list, index)) => {
                let row = self.list(&list)?.items.get(index)?;
                Some(lower::row_key(&list, &row.id))
            }
            None => self.focus,
        }
    }

    fn shown_focus(&self) -> Option<el::Key> {
        self.focused_control().filter(|_| self.by_keyboard)
    }

    fn caption(&self) -> Rect {
        Rect::new(0.0, 0.0, self.viewport.0, theme::CAPTION_H)
    }

    fn press_window_button(&mut self, action: caption::Action) {
        self.outgoing = Some(match action {
            caption::Action::Minimise => WindowRequest::Minimise,
            caption::Action::ToggleMaximise => WindowRequest::ToggleMaximise,
            caption::Action::Close | caption::Action::WindowMenu => WindowRequest::Close,
        });
    }

    /// **Back to Classic Koru**: a window of it on this workspace, and then
    /// this one goes ([`View::take_pane_request`] closes it, once the shell
    /// has the request).
    pub(crate) fn leave(&mut self) {
        if self.leaving {
            return;
        }
        self.leaving = true;
        tracing::info!(
            target: "koru::frond",
            frond_id = %self.frond.id,
            reason_code = "classic_koru",
            "left the frond"
        );
        match self.scope {
            Some((_, workspace)) => self.request = Some(PaneRequest::OpenInNewWindow(workspace)),
            None => self.outgoing = Some(WindowRequest::Close),
        }
    }

    /// Do what a control is for, however it was pressed.
    fn activate(&mut self, at: el::Key) -> bool {
        match at {
            CLASSIC => self.leave(),
            RETRY => {
                if let Some(worker) = &self.worker {
                    worker.reload();
                } else {
                    self.send_data();
                }
            }
            COPY => {
                if let Some(error) = &self.failure {
                    koru_ui::clipboard::put_plain(&error.to_string());
                }
            }
            OFFLINE => self.trouble_open = !self.trouble_open,
            _ => match self.targets.get(&at).cloned() {
                Some(Target::Button(id)) => self.emit(FrondEvent::Click { id }),
                Some(Target::Row { list, index }) => self.select(&list, index),
                Some(Target::Arrow { list, index }) => self.toggle(&list, index, None),
                Some(Target::List(_)) | None => return false,
            },
        }
        true
    }

    fn select(&mut self, list: &str, index: usize) {
        let Some(snapshot) = self.snapshot.clone() else {
            return;
        };
        let Some(shown) = lower::find_list(&snapshot.tree, list) else {
            return;
        };
        let Some(row) = shown.items.get(index) else {
            return;
        };
        self.lists.stand_on(shown, index);
        self.focus = Some(lower::key("list", &[list]));
        self.emit(FrondEvent::Select {
            id: list.to_owned(),
            item_id: row.id.clone(),
        });
    }

    /// Open or shut a row; to `to` if it is not that already.
    fn toggle(&mut self, list: &str, index: usize, to: Option<bool>) {
        let Some(row) = self.list(list).and_then(|list| list.items.get(index)) else {
            return;
        };
        let expanded = to.unwrap_or(!row.expanded);
        if row.has_children && row.expanded != expanded {
            self.emit(FrondEvent::ToggleExpand {
                id: list.to_owned(),
                item_id: row.id.clone(),
                expanded,
            });
        }
    }

    // ---------------------------------------------------------- the keyboard

    fn move_focus(&mut self, back: bool) -> bool {
        if self.stops.is_empty() {
            return false;
        }
        let count = self.stops.len();
        let at = self
            .focus
            .and_then(|key| self.stops.iter().position(|stop| *stop == key));
        let next = match (at, back) {
            (None, false) => 0,
            (None, true) => count - 1,
            (Some(at), false) => (at + 1) % count,
            (Some(at), true) => (at + count - 1) % count,
        };
        self.focus = Some(self.stops[next]);
        true
    }

    /// `F6`: between the caption and the Frond.
    fn next_region(&mut self) {
        self.focus = if self.focus == Some(CLASSIC) {
            self.stops.first().copied().or(Some(CLASSIC))
        } else {
            Some(CLASSIC)
        };
    }

    fn list_key(&mut self, key: NamedKey) -> bool {
        let Some((id, at)) = self.row_in_focus() else {
            return false;
        };
        let Some(snapshot) = self.snapshot.clone() else {
            return false;
        };
        let Some(list) = lower::find_list(&snapshot.tree, &id) else {
            return false;
        };
        let last = list.items.len().saturating_sub(1);
        let page = self.lists.get(&id).map_or(1, |state| {
            ((state.viewport_h / state.list.row_height) as usize).max(1)
        });
        let next = match key {
            NamedKey::ArrowUp => at.saturating_sub(1),
            NamedKey::ArrowDown => (at + 1).min(last),
            NamedKey::PageUp => at.saturating_sub(page),
            NamedKey::PageDown => (at + page).min(last),
            NamedKey::Home => 0,
            NamedKey::End => last,
            NamedKey::Enter | NamedKey::Space => {
                self.select(&id, at);
                return true;
            }
            NamedKey::ArrowRight | NamedKey::ArrowLeft => {
                self.toggle(&id, at, Some(key == NamedKey::ArrowRight));
                return true;
            }
            _ => return false,
        };
        self.lists.stand_on(list, next);
        true
    }

    // ------------------------------------------------------------- scrolling

    /// The list under a point, or the one with the keyboard.
    fn list_to_scroll(&self) -> Option<String> {
        let (x, y) = self.pointer;
        self.targets
            .iter()
            .find_map(|(key, target)| match target {
                Target::List(id) if self.frame.node(*key)?.rect.contains(x, y) => Some(id.clone()),
                _ => None,
            })
            .or_else(|| self.row_in_focus().map(|(list, _)| list))
    }

    fn drag_to(&mut self, y: f32) -> bool {
        let Some((id, grab)) = &self.drag else {
            return false;
        };
        let key = lower::key("list", &[id]);
        let Some(offset) = self.frame.drag_offset(key, y, *grab) else {
            return false;
        };
        let id = id.clone();
        if let Some(state) = self.lists.get_mut(&id) {
            state.list.scroll = offset;
        }
        true
    }

    fn point_tooltip(&mut self, hot: Option<el::Key>) -> bool {
        let content = (hot == Some(CLASSIC))
            .then(|| self.frame.node(CLASSIC))
            .flatten()
            .map(|node| {
                TooltipContent::new(1, node.rect, t(self.lang, Key::FrondClassicKoru))
                    .with_optional_shortcut(koru_keys::show_hint(
                        ShortcutId::ExitFrond,
                        koru_keys::Section::Tooltip,
                    ))
            });
        self.tooltip.set_hover(content, Instant::now())
    }

    // --------------------------------------------------------- accessibility

    fn shell(&self, view: ViewSlot) -> Shell {
        Shell {
            window: self.window,
            view,
            viewport: self.viewport,
            lang: accessibility::ui_lang(),
        }
    }

    fn published(&self, cx: &Shell, node: &el::SemNode) -> Option<SemanticNode> {
        let key = node.key?;
        let row = match self.targets.get(&key) {
            Some(Target::Row { list, index }) => {
                Some((*index, self.list(list).map_or(0, |list| list.items.len())))
            }
            _ => None,
        };
        let role = match node.role {
            el::Role::Button => Role::Button,
            el::Role::Heading => Role::Heading,
            el::Role::Image => Role::Image,
            el::Role::List => Role::List,
            el::Role::ListItem => Role::ListItem,
            // A sentence: a group with nothing under it is words to read.
            _ if node.children.is_empty() => Role::Label,
            _ => Role::Group,
        };
        let mut out = SemanticNode::new(occurrence(cx, key), role).with_bounds(node.bounds);
        out = match &node.name {
            Some(el::Name::Key(key)) => out.with_label(t(cx.lang, *key)),
            Some(el::Name::Text(text)) => out.with_label(text.clone()),
            None => out,
        };
        if let Some((index, count)) = row {
            out = out
                .with_position(index)
                .with_size_of_set(count)
                .with_selected(node.selected == Some(true));
        } else if role == Role::Button
            && let Some(on) = node.selected
        {
            out = out.with_toggled(on);
        }
        out = if node.disabled {
            out.disabled(true)
        } else {
            out.with_actions(node.actions.iter().map(|action| match action {
                el::Action::Click => Action::Click,
                el::Action::Focus => Action::Focus,
            }))
        };
        Some(
            out.with_children(
                node.children
                    .iter()
                    .filter_map(|child| self.published(cx, child))
                    .collect(),
            ),
        )
    }

    /// The control an occurrence names, if this frame shows it.
    fn control(&self, target: Occurrence) -> Option<el::Key> {
        let object = match target.object {
            ObjectKey::Surface(name) if name == SURFACE => el::Object::Surface(SURFACE),
            ObjectKey::Model(id) => el::Object::Model(id.as_u128()),
            _ => return None,
        };
        self.frame
            .nodes
            .iter()
            .filter_map(|node| node.key)
            .find(|key| key.object == object && key.part == target.part.name())
    }
}

fn occurrence(cx: &Shell, key: el::Key) -> Occurrence {
    let part = ControlPart::new(key.part);
    match key.object {
        el::Object::Model(id) => {
            Occurrence::model(cx.window, cx.view, uuid::Uuid::from_u128(id), part)
        }
        el::Object::Surface(name) => cx.surface(name, part),
    }
}

impl View for FrondView {
    fn preferred_window_size(&self) -> Option<((f32, f32), (f32, f32))> {
        Some(SIZE)
    }

    fn set_viewport(&mut self, w: f32, h: f32) {
        self.viewport = (w, h);
        self.layout();
    }

    fn set_maximized(&mut self, maximized: bool) {
        self.maximized = maximized;
    }

    fn set_store_trouble(&mut self, trouble: Option<StoreTrouble>) -> bool {
        let changed = trouble.is_some() != self.trouble.is_some();
        self.trouble = trouble;
        self.trouble_open &= self.trouble.is_some();
        if changed {
            self.layout();
        }
        changed
    }

    /// **Another workspace is another worker.** What was shown was the last
    /// one's, so nothing of it is kept; its listing follows this call.
    fn set_pane_context(
        &mut self,
        _profiles: Vec<koru_core::ProfileSummary>,
        current_profile: ProfileId,
        workspaces: Vec<WorkspaceEntry>,
        current: Option<WorkspaceId>,
    ) -> bool {
        let scope = current.map(|workspace| (current_profile, workspace));
        let renamed = {
            let name = |entries: &[WorkspaceEntry]| {
                entries
                    .iter()
                    .find(|entry| Some(entry.id) == current)
                    .map(|entry| entry.name.clone())
            };
            name(&workspaces) != name(&self.workspaces)
        };
        self.workspaces = workspaces;
        if scope == self.scope {
            if renamed {
                self.send_data();
            }
            return false;
        }
        if self.scope.is_some() {
            self.entries.clear();
            self.trashed.clear();
        }
        self.scope = scope;
        self.worker = None;
        self.snapshot = None;
        self.failure = None;
        self.lists = Lists::default();
        self.focus = None;
        self.send_data();
        self.layout();
        true
    }

    fn set_entries(&mut self, entries: Vec<ExploreEntry>, _active: Option<DocumentId>) -> bool {
        if entries != self.entries {
            self.entries = entries;
            self.send_data();
        }
        // Nothing to draw until the script has answered.
        false
    }

    fn set_trashed(&mut self, trashed: Vec<ExploreEntry>) -> bool {
        if trashed != self.trashed {
            self.trashed = trashed;
            self.send_data();
        }
        false
    }

    fn reseat(&mut self, _ws: &WorkspaceDoc) {}

    fn adopt(&mut self, _ws: &WorkspaceDoc) {}

    fn maintain(&mut self, _ws: &mut WorkspaceDoc, now: Instant) -> bool {
        if self.lang != crate::format::lang() {
            self.send_data();
        }
        // Both, always: neither may wait for the other to have nothing.
        self.drain() | self.tooltip.maintain(now)
    }

    fn maintenance_deadline(&self) -> Option<Instant> {
        self.tooltip.maintenance_deadline()
    }

    fn animating(&self) -> bool {
        self.tooltip.animating(Instant::now())
    }

    fn key(
        &mut self,
        _ws: &mut WorkspaceDoc,
        key: &WinitKey,
        text: Option<&str>,
        mods: ModifiersState,
    ) -> bool {
        if koru_keys::registry::get(ShortcutId::ExitFrond)
            .chord
            .matches(key, text, mods)
        {
            self.leave();
            return true;
        }
        let WinitKey::Named(key) = key else {
            return false;
        };
        let shift = mods.shift_key();
        if !(mods - ModifiersState::SHIFT).is_empty() {
            return false;
        }
        let used = match key {
            NamedKey::Tab => self.move_focus(shift),
            NamedKey::F6 => {
                self.next_region();
                true
            }
            NamedKey::Escape if self.trouble_open => {
                self.trouble_open = false;
                true
            }
            _ if shift => false,
            NamedKey::Enter | NamedKey::Space if self.row_in_focus().is_none() => {
                self.focus.is_some_and(|at| self.activate(at))
            }
            other => self.list_key(*other),
        };
        if used {
            self.by_keyboard = true;
            self.tooltip.clear();
            self.layout();
        }
        used
    }

    fn mouse_down(&mut self, _ws: &mut WorkspaceDoc, x: f32, y: f32, _ctrl: bool) -> bool {
        self.pointer = (x, y);
        self.by_keyboard = false;
        self.tooltip.clear();
        if let Some(action) = caption::direct_hit(self.caption(), x, y) {
            self.press_window_button(action);
            return true;
        }
        let hit = self.frame.hit_at(x, y);
        if hit != Some(OFFLINE) {
            self.trouble_open = false;
        }
        match hit {
            Some(at) => {
                if let Some(Target::List(id)) = self.targets.get(&at) {
                    // Only the scrollbar's gutter is the list's own to press.
                    if let Some(bar) = self.frame.scrollbar(at) {
                        let on_thumb = y >= bar.thumb_top && y < bar.thumb_top + bar.thumb_h;
                        let grab = if on_thumb {
                            y - bar.thumb_top
                        } else {
                            bar.thumb_h * 0.5
                        };
                        self.drag = Some((id.clone(), grab));
                        self.drag_to(y);
                    }
                }
                self.pressed = Some(at);
            }
            None if self.caption().contains(x, y) => self.outgoing = Some(WindowRequest::Drag),
            None => {}
        }
        self.layout();
        true
    }

    fn mouse_move(&mut self, x: f32, y: f32) -> bool {
        let button = caption::direct_hit(self.caption(), self.pointer.0, self.pointer.1);
        let before = self.frame.cx.interaction.hot;
        self.pointer = (x, y);
        if self.drag_to(y) {
            self.layout();
            return true;
        }
        let hot = self.frame.hit_at(x, y);
        let changed = before != hot || button != caption::direct_hit(self.caption(), x, y);
        if changed {
            self.layout();
        }
        self.point_tooltip(hot) | changed
    }

    fn mouse_up(&mut self, _ws: &mut WorkspaceDoc) -> bool {
        let dragged = self.drag.take().is_some();
        let Some(pressed) = self.pressed.take() else {
            return dragged;
        };
        if !dragged && self.frame.hit_at(self.pointer.0, self.pointer.1) == Some(pressed) {
            if self.stops.contains(&pressed) {
                self.focus = Some(pressed);
            }
            self.activate(pressed);
        }
        self.layout();
        true
    }

    fn mouse_double_click(&mut self, _ws: &WorkspaceDoc, x: f32, y: f32) -> bool {
        if self.caption().contains(x, y)
            && caption::direct_hit(self.caption(), x, y).is_none()
            && self.frame.hit_at(x, y).is_none()
        {
            self.outgoing = Some(WindowRequest::ToggleMaximise);
            return true;
        }
        false
    }

    fn scroll_by(&mut self, delta: MouseScrollDelta) {
        let dy = match delta {
            MouseScrollDelta::LineDelta(_, y) => y * LINE_SCROLL,
            MouseScrollDelta::PixelDelta(at) => at.y as f32,
        };
        let Some(id) = self.list_to_scroll() else {
            return;
        };
        let Some(count) = self.list(&id).map(|list| list.items.len()) else {
            return;
        };
        if let Some(state) = self.lists.get_mut(&id) {
            let viewport_h = state.viewport_h;
            state.list.scroll_by(-dy, count, viewport_h);
            self.layout();
        }
    }

    fn cursor_icon(&self) -> CursorIcon {
        koru_ui::cursor::IDLE
    }

    fn invalidate(&mut self) {
        self.cache.clear();
        self.layout();
    }

    fn take_window_request(&mut self) -> Option<WindowRequest> {
        self.outgoing.take()
    }

    fn take_pane_request(&mut self) -> Option<PaneRequest> {
        let request = self.request.take()?;
        // Not before: the process ends with its last window, and the request
        // is what starts the one that follows.
        self.outgoing = Some(WindowRequest::Close);
        Some(request)
    }

    fn draw(
        &mut self,
        scene: &mut Scene,
        _workspace: &Workspace,
        _images: &ImageCache,
        root: Affine,
        _caret_on: bool,
        pointer: (f32, f32),
    ) {
        let (w, h) = self.viewport;
        let whole = koru_draw::scene::rect(0.0, 0.0, w, h);
        let _scope = koru_draw::inspect::scope("KoruFrondWindow", "container", root, whole, |_| {});
        self.layout();
        koru_draw::scene::fill(scene, root, theme::p().bg, &whole);
        self.frame.paint_with_host(
            &self.tree,
            scene,
            root,
            &mut self.engine,
            |node, scene, at, _| {
                let r = node.rect;
                match node.name {
                    lower::PANEL => koru_draw::scene::fill(
                        scene,
                        at,
                        theme::p().pane_bg,
                        &koru_draw::scene::rect(r.x, r.y, r.w, r.h),
                    ),
                    lower::CHOSEN => koru_draw::scene::fill(
                        scene,
                        at,
                        theme::p().row_chosen,
                        &vello::kurbo::RoundedRect::from_rect(
                            koru_draw::scene::rect(r.x, r.y, r.w, r.h),
                            6.0,
                        ),
                    ),
                    _ => {}
                }
            },
        );
        let caption = self.caption();
        caption::draw_direct_controls(
            scene,
            root,
            &mut self.engine,
            caption,
            caption::State {
                hovered: caption::direct_hit(caption, pointer.0, pointer.1),
                maximized: self.maximized,
                menu: caption::MenuVisual::Static,
            },
        );
        if let Some(trouble) = &self.trouble
            && let Some(node) = self.frame.node(OFFLINE)
        {
            status_chip::draw(
                scene,
                root,
                &mut self.engine,
                status_chip::chip(node.rect),
                status_chip::Text {
                    label: t(self.lang, Key::StoreOfflineChip),
                    title: t(self.lang, Key::StoreOfflineTitle),
                    detail: &crate::mainview::draw::store_detail(self.lang, trouble),
                },
                self.trouble_open,
            );
        }
        self.tooltip.draw(
            scene,
            root,
            &mut self.engine,
            Rect::new(0.0, 0.0, w, h),
            Instant::now(),
        );
    }

    fn seat_accessibility(&mut self, window: WindowSlot, _view: ViewSlot) {
        self.window = window;
    }

    fn accessibility_focus(&self, view: ViewSlot) -> Option<Occurrence> {
        let at = self.focused_control()?;
        self.frame
            .contains(at)
            .then(|| occurrence(&self.shell(view), at))
    }

    fn window_command_bounds(&self) -> CaptionGeometry {
        let [minimize, maximize, close] =
            caption::direct_controls(self.caption()).map(|control| control.rect);
        CaptionGeometry {
            minimize: Some(minimize),
            maximize: Some(maximize),
            close: Some(close),
        }
    }

    fn semantics_revision(&self) -> u64 {
        fn revise(rev: &mut Revision, node: &el::SemNode) {
            if let Some(key) = node.key {
                rev.str(key.part);
                match key.object {
                    el::Object::Model(id) => rev.str(&id.to_string()),
                    el::Object::Surface(name) => rev.str(name),
                };
            }
            match &node.name {
                Some(el::Name::Text(text)) => rev.str(text),
                Some(el::Name::Key(key)) => rev.str(t(accessibility::ui_lang(), *key)),
                None => rev.str(""),
            };
            rev.bool(node.selected == Some(true))
                .bool(node.disabled)
                .f32(node.bounds.x)
                .f32(node.bounds.y)
                .f32(node.bounds.w)
                .f32(node.bounds.h);
            for child in &node.children {
                revise(rev, child);
            }
        }
        let mut rev = Revision::new();
        for node in self.frame.semantics() {
            revise(&mut rev, &node);
        }
        rev.f32(self.viewport.0).f32(self.viewport.1);
        rev.finish()
    }

    /// **One node that is always there, with the rest under it.** After the
    /// first tree a screen reader is sent only what changed, and a node whose
    /// parent is not in that ends the process.
    fn semantics(&self, view: ViewSlot, _scope: accessibility::Scope) -> Vec<SemanticNode> {
        let cx = self.shell(view);
        let children = self
            .frame
            .semantics()
            .iter()
            .filter_map(|node| self.published(&cx, node))
            .collect();
        vec![
            SemanticNode::new(cx.surface(SURFACE, ControlPart::ROOT), Role::Group)
                .with_bounds(Rect::new(0.0, 0.0, self.viewport.0, self.viewport.1))
                .with_children(children),
        ]
    }

    fn accessibility_action(
        &mut self,
        _ws: &mut WorkspaceDoc,
        target: Occurrence,
        action: Action,
        _data: Option<&accesskit::ActionData>,
    ) -> bool {
        let Some(at) = self.control(target) else {
            return false;
        };
        let done = match action {
            Action::Click => self.activate(at),
            Action::Focus => {
                if let Some(Target::Row { list, index }) = self.targets.get(&at).cloned()
                    && let Some(snapshot) = self.snapshot.clone()
                    && let Some(shown) = lower::find_list(&snapshot.tree, &list)
                {
                    self.lists.stand_on(shown, index);
                    self.focus = Some(lower::key("list", &[&list]));
                } else {
                    self.focus = Some(at);
                }
                true
            }
            _ => false,
        };
        if done {
            self.layout();
        }
        done
    }
}

#[cfg(test)]
mod tests;
