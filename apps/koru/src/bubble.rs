// SPDX-License-Identifier: MPL-2.0
//! One passive workspace icon. Visibility is a hub subscription, not a
//! timer comparing activity dates. The companion is a separate key window.
use crate::bots_hub::{Groups, Interest, Listener, Problem, Scope, Snapshot, Update};
use koru_chats_ui::bubble::{Bubble as Icon, SIZE};
use koru_core::schema::WorkspaceDoc;
use koru_draw::{ImageCache, el, text::TextEngine};
use koru_i18n::{Key as Word, fill, t};
use koru_workspace_host::{
    FloatCommand, FloatingWindow, ItemAction, View,
    accessibility::{ControlPart, Occurrence, SemanticNode, ViewSlot, WindowSlot},
    hover_label::HoverLabel,
    menus::Popup,
    native_surface::{BackgroundIntent, SurfaceHost},
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use vello::{Scene, kurbo::Affine};
use winit::{
    event::MouseScrollDelta,
    keyboard::{Key, ModifiersState, NamedKey},
};

#[cfg(test)]
mod tests;

const OPEN: u32 = 1;
const DOCK: u32 = 2;
const HIDE: u32 = 3;
const COLLECT: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Visibility {
    Shown,
    Baseline,
    Hidden,
}

pub(crate) struct Bubble {
    scope: Scope,
    workspace: String,
    item: Option<uuid::Uuid>,
    /// Last saved profile item home. Restoration is not proof of visibility.
    profile_home: Option<koru_core::WorkspaceId>,
    admitted: Option<(koru_core::WorkspaceId, bool)>,
    away: bool,
    peers: Vec<uuid::Uuid>,
    listener: Option<Listener>,
    snapshot: Option<Arc<Snapshot>>,
    painted: Option<Arc<Snapshot>>,
    visibility: Visibility,
    reply: Option<(koru_ai_core::ChatId, u64)>,
    observed: (u64, u64),
    problem: Option<Problem>,
    command: Option<FloatCommand>,
    intent: Option<BackgroundIntent>,
    drag: bool,
    press: Option<(f32, f32)>,
    popup: Option<Popup>,
    tooltip: Option<HoverLabel>,
    host: Option<SurfaceHost>,
    due: Instant,
    viewport: (f32, f32),
    icon: Icon,
    label: String,
    cache: el::TextCache,
    engine: TextEngine,
    window: WindowSlot,
    slot: ViewSlot,
    generation: u64,
    revision: u64,
}

impl Bubble {
    pub(crate) fn new(scope: Scope) -> Self {
        let mut b = Self {
            scope,
            workspace: String::new(),
            item: None,
            profile_home: None,
            admitted: None,
            away: false,
            peers: vec![],
            listener: None,
            snapshot: None,
            painted: None,
            visibility: Visibility::Shown,
            reply: None,
            observed: (0, 0),
            problem: None,
            command: None,
            intent: None,
            drag: false,
            press: None,
            popup: None,
            tooltip: None,
            host: None,
            due: Instant::now(),
            viewport: (SIZE, SIZE),
            icon: Default::default(),
            label: String::new(),
            cache: Default::default(),
            engine: TextEngine::new(),
            window: WindowSlot::from_raw(0),
            slot: ViewSlot::from_raw(0),
            generation: 0,
            revision: 0,
        };
        b.describe();
        b
    }

    pub(crate) fn attach_item(&mut self, id: uuid::Uuid) {
        self.item = Some(id);
    }
    fn local(&self) -> koru_core::WorkspaceId {
        koru_core::WorkspaceId::from_uuid(self.scope.workspace.as_uuid())
    }
    fn authorized(
        &self,
        snapshot: &Snapshot,
        id: uuid::Uuid,
    ) -> Option<(koru_core::WorkspaceId, bool)> {
        let bot = snapshot
            .bots
            .iter()
            .find(|b| b.id.as_uuid() == id && b.lifecycle.is_active())?;
        let profile = snapshot.features.scope
            && bot
                .summary
                .as_ref()
                .is_some_and(|s| s.scope == koru_ai_core::bots::BotScope::Profile);
        if self
            .profile_home
            .is_some_and(|home| home.as_uuid() != bot.home_workspace.as_uuid())
        {
            return None;
        }
        (profile || bot.home_workspace == self.scope.workspace).then_some((
            koru_core::WorkspaceId::from_uuid(bot.home_workspace.as_uuid()),
            profile,
        ))
    }
    fn groups(&self) -> Groups {
        match self.item {
            Some(id) => Groups::One(Some(id)),
            None => Groups::SharedExcept(self.peers.clone()),
        }
    }
    fn route(&self, cmd: FloatCommand) -> FloatCommand {
        let Some(id) = self.item else { return cmd };
        let action = match cmd {
            FloatCommand::CloseCompanion => ItemAction::Close,
            FloatCommand::Dock => ItemAction::Dock,
            FloatCommand::Focus | FloatCommand::Show => ItemAction::Focus,
            FloatCommand::Item { .. } => return cmd,
        };
        FloatCommand::Item {
            workspace: self.local(),
            id,
            action,
        }
    }
    fn switch_item(&mut self, away: bool) -> bool {
        if self.away == away {
            return false;
        }
        self.away = away;
        self.admitted = None;
        self.intent = None;
        self.command = None;
        self.snapshot = None;
        self.painted = None;
        self.popup = None;
        self.press = None;
        self.drag = false;
        self.reply = None;
        self.problem = None;
        self.generation = self.generation.wrapping_add(1);
        if self.visibility == Visibility::Hidden {
            if let Some(listener) = self.listener.as_mut() {
                listener.park(away);
            }
        } else {
            self.listener = None;
        }
        self.due = Instant::now();
        self.describe();
        true
    }
    fn bind(&mut self, scope: Scope) {
        if self.visibility != Visibility::Shown {
            // A switch itself is quiet. Freeze the new workspace's first
            // complete summary before asking the hub for the marks there.
            self.visibility =
                if self.scope.owner == scope.owner && self.scope.profile == scope.profile {
                    Visibility::Baseline
                } else {
                    Visibility::Shown
                };
        }
        self.listener = None;
        self.intent = None;
        self.command = None;
        self.popup = None;
        self.press = None;
        self.drag = false;
        self.snapshot = None;
        self.painted = None;
        self.reply = None;
        self.problem = None;
        self.peers.clear();
        self.admitted = None;
        self.scope = scope;
        self.due = Instant::now();
        self.generation = self.generation.wrapping_add(1);
        self.describe();
    }

    fn describe(&mut self) {
        let lang = crate::format::lang();
        let mut words = vec![if self.workspace.is_empty() {
            t(lang, Word::BotsTitle).to_string()
        } else {
            fill(t(lang, Word::FloatChatWorkspace), &[&self.workspace])
        }];
        let snapshot = self.snapshot.as_deref();
        let groups = self.groups();
        self.icon.face = self.item.and_then(|id| {
            snapshot?
                .bots
                .iter()
                .find(|b| b.id.as_uuid() == id)
                .map(|bot| (bot.avatar(), bot.config.name.clone()))
        });
        if let Some((_, name)) = &self.icon.face {
            words.insert(0, name.clone());
        }
        let waiting = snapshot.and_then(|s| s.waiting.as_ref()).map(|r| {
            if self.item.is_none() && self.peers.is_empty() {
                return r.total;
            }
            let mut total = koru_ai_core::bots::queue::Count::default();
            for group in r.groups.iter().filter(|g| groups.includes(g.bot)) {
                total.to_answer = total.to_answer.saturating_add(group.count.to_answer);
                total.to_read = total.to_read.saturating_add(group.count.to_read);
            }
            total
        });
        self.icon.read_only_badge =
            self.item.is_some() && waiting.is_some_and(|c| c.to_answer == 0 && c.to_read > 0);
        let waiting = waiting.map(|c| c.to_answer.saturating_add(c.to_read));
        let count = waiting.map(|n| {
            koru_i18n::time::LocaleFormat::for_system(Some(lang.tag()), None)
                .whole_number_input(n.min(u32::MAX as u64) as u32)
        });
        if let Some(n) = &count {
            words.push(fill(t(lang, Word::FloatChatWaiting), &[n]));
        }
        self.icon.count = count.filter(|_| waiting != Some(0));
        self.icon.stale = self.problem.is_some();
        self.icon.rtl = lang.is_rtl();
        self.observed = crate::mainview::chat_status::read_revision();
        self.icon.unread = snapshot.is_some_and(|s| {
            crate::mainview::chat_status::bubble_unread_for(s, self.reply, &groups)
        });
        if self.icon.unread {
            words.push(t(lang, Word::ChatsStatusUnread).into());
        }
        self.icon.working = false;
        if let Some(problem) = self.problem {
            words.push(
                t(
                    lang,
                    match problem {
                        Problem::Denied => Word::BotsNoAccess,
                        Problem::Offline => Word::BotsQueueOffline,
                        Problem::Older => Word::BotsQueueRestart,
                        Problem::Update => Word::BotsUpdateRequired,
                    },
                )
                .into(),
            );
        } else if let Some(s) = snapshot {
            if let Some(active) = s.activity.entries.iter().find(|e| {
                groups.includes(Some(e.bot_id.as_uuid()))
                    && e.state == koru_ai_core::bots::BotActivityState::Running
            }) {
                self.icon.working = true;
                if let Some(bot) = s.bots.iter().find(|b| b.id == active.bot_id) {
                    words.push(fill(t(lang, Word::BotsChildWorking), &[&bot.config.name]));
                }
            }
        } else {
            words.push(t(lang, Word::BotsLoading).into());
        }
        if self.icon.open {
            words.push(t(lang, Word::ViewerClose).into());
        }
        let next = words.join(" · ");
        if next != self.label {
            self.label = next;
            self.tooltip = None;
            if let Some(host) = &self.host {
                self.tooltip = HoverLabel::new(host.window(), &self.label);
            }
        }
        self.revision = self.revision.wrapping_add(1);
    }
    fn arm(&mut self, snapshot: Option<&Snapshot>) -> bool {
        let Some((listener, rows)) = self
            .listener
            .as_ref()
            .zip(snapshot.and_then(|s| s.waiting.as_ref()))
        else {
            return false;
        };
        listener.hide(self.groups(), rows);
        self.visibility = Visibility::Hidden;
        true
    }
    fn hide(&mut self) -> bool {
        let painted = self.painted.clone();
        if self.problem.is_some() || !self.arm(painted.as_deref()) {
            return false;
        }
        self.generation = self.generation.wrapping_add(1);
        self.revision = self.revision.wrapping_add(1);
        self.intent = Some(BackgroundIntent::SetVisible(false));
        if self.icon.open {
            self.command = Some(FloatCommand::CloseCompanion);
        }
        tracing::debug!(target:"koru::bubble",workspace=%self.scope.workspace.as_uuid(),"workspace icon hidden");
        true
    }
    fn show(&mut self) {
        if let Some(l) = &self.listener {
            l.show();
        }
        self.visibility = Visibility::Shown;
        self.generation = self.generation.wrapping_add(1);
        self.revision = self.revision.wrapping_add(1);
        tracing::debug!(target:"koru::bubble",workspace=%self.scope.workspace.as_uuid(),"workspace icon returned");
    }
    fn receive(&mut self, update: Update) {
        if self.away {
            return;
        }
        let delivered = update.snapshot.is_some();
        let mut reason = update.wake;
        self.problem = update.problem;
        let invalid = matches!(
            self.problem,
            Some(Problem::Denied | Problem::Update | Problem::Older)
        );
        if let Some(id) = self.item {
            if reason == Some(crate::bots_hub::Wake::Unavailable) {
                // Denial and recovery may coalesce before the next draw.
                // The old marks were retired, not replaced by a new card.
                reason = None;
                if self.visibility == Visibility::Hidden {
                    self.visibility = Visibility::Baseline;
                }
            }
            if !invalid
                && self.problem.is_none()
                && let Some(snapshot) = &update.snapshot
            {
                self.admitted = self.authorized(snapshot, id);
                if self.admitted.is_some()
                    && matches!(
                        self.command,
                        Some(FloatCommand::Item {
                            action: ItemAction::Forget,
                            ..
                        })
                    )
                {
                    self.command = None;
                }
            }
            if invalid || self.admitted.is_none() {
                self.admitted = None;
                self.snapshot = None;
                self.painted = None;
                self.command = None;
                self.intent = None;
                self.reply = None;
                self.popup = None;
                self.press = None;
                self.drag = false;
                self.generation = self.generation.wrapping_add(1);
                if self.visibility == Visibility::Hidden {
                    if let Some(listener) = &self.listener {
                        listener.show();
                    }
                    self.visibility = Visibility::Baseline;
                }
                // Missing in a foreign workspace is not proof of deletion.
                // The same listener can authorize the item again on a later
                // revision. Do not wake it merely because access returned.
                if delivered
                    && self.problem.is_none()
                    && self.profile_home.is_none_or(|home| home == self.local())
                {
                    self.command = Some(FloatCommand::Item {
                        workspace: self.local(),
                        id,
                        action: ItemAction::Forget,
                    });
                }
                self.describe();
                return;
            }
        }
        if invalid {
            self.popup = None;
            self.painted = None;
            self.snapshot = None;
            self.reply = None;
        } else if update.snapshot.is_some() && (self.item.is_none() || self.problem.is_none()) {
            self.snapshot = update.snapshot;
        }
        let wake = self.visibility != Visibility::Shown && (reason.is_some() || invalid);
        if wake {
            if !invalid && let Some(crate::bots_hub::Wake::Reply { thread, position }) = update.wake
            {
                self.reply = Some((koru_ai_core::ChatId::from_uuid(thread), position));
            }
            tracing::debug!(target:"koru::bubble",reason=?update.wake, "returning workspace icon");
            self.show();
        } else if self.visibility == Visibility::Baseline && self.problem.is_none() {
            let snapshot = self.snapshot.clone();
            self.arm(snapshot.as_deref());
        }
        if (delivered || update.wake.is_some())
            && let Some(snapshot) = &self.snapshot
        {
            crate::mainview::chat_status::observe_bubble(snapshot, self.reply);
        }
        self.describe();
        if wake && self.visible_after_restore() {
            self.intent = Some(BackgroundIntent::SetVisible(true));
        }
    }
    fn toggle(&mut self) -> bool {
        if !self.visible_after_restore() || self.problem.is_some() && self.item.is_some() {
            return false;
        }
        self.command = Some(if self.icon.open {
            FloatCommand::CloseCompanion
        } else {
            FloatCommand::Focus
        });
        true
    }
    fn menu(&mut self) -> bool {
        if !self.visible_after_restore() {
            return false;
        }
        let Some(host) = &self.host else { return false };
        let l = crate::format::lang();
        let open = self
            .icon
            .face
            .as_ref()
            .map(|(_, name)| fill(t(l, Word::FloatBotOpen), &[name]));
        let mut rows = vec![
            (open.as_deref().unwrap_or(t(l, Word::FloatChatBots)), OPEN),
            (
                t(
                    l,
                    if self.item.is_some() {
                        Word::FloatBotBack
                    } else {
                        Word::FloatChatDock
                    },
                ),
                DOCK,
            ),
        ];
        if self.problem.is_none() && self.painted.as_ref().is_some_and(|s| s.waiting.is_some()) {
            rows.push((t(l, Word::FloatChatHide), HIDE));
        }
        let popup = Popup::new(&rows);
        popup.show(host.window());
        self.popup = Some(popup);
        true
    }
    fn target(&self, slot: ViewSlot) -> Occurrence {
        Occurrence::instance(
            self.window,
            slot,
            "workspace-bubble",
            self.generation,
            ControlPart::ROOT,
        )
    }
}

impl View for Bubble {
    fn is_auxiliary(&self) -> bool {
        true
    }
    fn preferred_window_size(&self) -> Option<((f32, f32), (f32, f32))> {
        Some(((SIZE, SIZE), (SIZE, SIZE)))
    }
    fn floating_window(&self) -> Option<FloatingWindow> {
        Some(if let Some(id) = self.item {
            FloatingWindow::Item {
                workspace: self.profile_home.is_none().then(|| self.local()),
                id,
            }
        } else {
            FloatingWindow::Workspace(self.local())
        })
    }
    fn profile_item_home(&self, id: uuid::Uuid) -> Option<koru_core::WorkspaceId> {
        if self.away || self.problem.is_some() || self.item.is_some() {
            return None;
        }
        let (home, profile) = self.authorized(self.snapshot.as_deref()?, id)?;
        profile.then_some(home)
    }
    fn floating_item_scope(&self) -> Option<(koru_core::WorkspaceId, bool)> {
        self.admitted
    }
    fn set_profile_item(&mut self, home: Option<koru_core::WorkspaceId>) {
        self.profile_home = home;
    }
    fn floating_shape(&self) -> Option<koru_window::FloatingShape> {
        let s = self.icon.shape(self.viewport);
        Some(koru_window::FloatingShape {
            body: s.body,
            badge: s.badge,
            radius: s.radius,
        })
    }
    fn set_account_state(&mut self, state: koru_agent_wire::AccountState) -> bool {
        if self.scope.owner == state.active_scope {
            return false;
        }
        self.bind(Scope {
            owner: state.active_scope,
            ..self.scope
        });
        true
    }
    fn set_pane_context(
        &mut self,
        _: Vec<koru_core::ProfileSummary>,
        profile: koru_core::ProfileId,
        workspaces: Vec<koru_core::WorkspaceEntry>,
        current: Option<koru_core::WorkspaceId>,
    ) -> bool {
        let mut resumed = false;
        if self.item.is_some() {
            let foreign = profile.as_uuid() != self.scope.profile;
            if foreign && (!self.away || self.listener.is_some()) {
                self.bind(self.scope);
                self.visibility = Visibility::Shown;
            }
            if foreign
                || current.is_none()
                || self.profile_home.is_none() && current != Some(self.local())
            {
                return self.switch_item(true);
            }
            resumed = self.switch_item(false);
        }
        let Some(current) = current else {
            self.listener = None;
            return false;
        };
        let scope = Scope {
            owner: self.scope.owner,
            profile: profile.as_uuid(),
            workspace: koru_store_core::ids::WorkspaceId::from_uuid(current.as_uuid()),
        };
        let name = workspaces
            .into_iter()
            .find(|w| w.id == current)
            .map(|w| w.name)
            .unwrap_or_default();
        if scope == self.scope && self.workspace == name {
            return resumed;
        }
        self.workspace = name;
        if self.scope != scope {
            self.bind(scope);
        } else {
            self.describe();
        }
        true
    }
    fn attach_surface_host(&mut self, host: SurfaceHost) {
        self.tooltip = HoverLabel::new(host.window(), &self.label);
        self.host = Some(host);
    }
    fn background_deadline(&self) -> Option<Instant> {
        (!self.away).then_some(self.due)
    }
    fn background_maintain(&mut self, now: Instant, _: bool) -> bool {
        if self.away || now < self.due {
            return false;
        }
        self.due = now + COLLECT;
        if self.listener.is_none() {
            self.listener = Listener::listen(self.scope, Interest::List);
        }
        if let Some(update) = self.listener.as_ref().and_then(Listener::take) {
            self.receive(update);
            return true;
        }
        // Reading elsewhere may clear the dot, even without a service change.
        // Idle ticks need only compare the two local read-book revisions.
        let observed = crate::mainview::chat_status::read_revision();
        if self.observed == observed {
            return false;
        }
        self.observed = observed;
        let unread = self.snapshot.as_deref().is_some_and(|s| {
            crate::mainview::chat_status::bubble_unread_for(s, self.reply, &self.groups())
        });
        if unread != self.icon.unread {
            self.describe();
            return true;
        }
        false
    }
    fn visible_after_restore(&self) -> bool {
        !self.away
            && self.visibility == Visibility::Shown
            && (self.item.is_none() || self.icon.face.is_some())
    }
    fn sync_floating_items(&mut self, ids: &[uuid::Uuid]) -> bool {
        if self.item.is_some() || self.peers == ids {
            return false;
        }
        self.peers = ids.to_vec();
        if self.visibility == Visibility::Hidden
            && let Some(l) = &self.listener
        {
            l.regroup(self.groups());
        }
        self.describe();
        true
    }
    fn take_background_intent(&mut self) -> Option<BackgroundIntent> {
        self.intent.take()
    }
    fn sync_workspace_float(&mut self, _: bool, open: bool, reveal: bool) -> bool {
        if reveal && !self.visible_after_restore() {
            self.show();
            self.intent = None;
        }
        if self.icon.open == open {
            return false;
        }
        self.icon.open = open;
        self.generation = self.generation.wrapping_add(1);
        self.describe();
        true
    }
    fn take_float_command(&mut self) -> Option<FloatCommand> {
        self.command.take().map(|cmd| self.route(cmd))
    }
    fn take_window_request(&mut self) -> Option<koru_window::WindowRequest> {
        std::mem::take(&mut self.drag).then_some(koru_window::WindowRequest::Drag)
    }
    fn key(
        &mut self,
        _: &mut WorkspaceDoc,
        key: &Key,
        _: Option<&str>,
        mods: ModifiersState,
    ) -> bool {
        match key {
            Key::Named(NamedKey::Enter | NamedKey::Space) => self.toggle(),
            Key::Named(NamedKey::ContextMenu) => self.menu(),
            Key::Named(NamedKey::F10) if mods.shift_key() => self.menu(),
            Key::Named(NamedKey::Escape) if self.icon.open => self.toggle(),
            _ => false,
        }
    }
    fn mouse_down(&mut self, _: &mut WorkspaceDoc, x: f32, y: f32, _: bool) -> bool {
        if !self.visible_after_restore() {
            return false;
        }
        self.press = self
            .icon
            .shape(self.viewport)
            .contains(x, y)
            .then_some((x, y));
        self.press.is_some()
    }
    fn mouse_move(&mut self, x: f32, y: f32) -> bool {
        if self.press.is_some_and(|(a, b)| (a - x).hypot(b - y) > 4.) {
            self.press = None;
            self.drag = true;
            return true;
        }
        let hover = self.icon.shape(self.viewport).contains(x, y);
        let moved = self.icon.hover != hover;
        self.icon.hover = hover;
        moved
    }
    fn mouse_up(&mut self, _: &mut WorkspaceDoc) -> bool {
        self.press.take().is_some() && self.toggle()
    }
    fn mouse_double_click(&mut self, _: &WorkspaceDoc, _: f32, _: f32) -> bool {
        false
    }
    fn context_menu(&mut self, _: &mut WorkspaceDoc, _: f32, _: f32) -> bool {
        self.menu()
    }
    fn popup_chosen(&mut self, id: &str) -> bool {
        match self.popup.as_ref().and_then(|p| p.tag_of_str(id)) {
            Some(OPEN)
                if self.visible_after_restore()
                    && (self.item.is_none() || self.problem.is_none()) =>
            {
                self.command = Some(FloatCommand::Focus)
            }
            Some(DOCK) => self.command = Some(FloatCommand::Dock),
            Some(HIDE) => {
                self.hide();
            }
            _ => return false,
        }
        self.popup = None;
        true
    }
    fn scroll_by(&mut self, _: MouseScrollDelta) {}
    fn set_viewport(&mut self, w: f32, h: f32) {
        self.viewport = (w, h);
    }
    fn adopt(&mut self, _: &WorkspaceDoc) {}
    fn reseat(&mut self, _: &WorkspaceDoc) {}
    fn invalidate(&mut self) {
        self.describe();
    }
    fn draw(
        &mut self,
        scene: &mut Scene,
        _: &koru_workspace::Workspace,
        _: &ImageCache,
        root: Affine,
        _: bool,
        _: (f32, f32),
    ) {
        let tree = self.icon.clone().element(self.label.clone());
        let bounds = koru_draw::geometry::Rect::new(0., 0., self.viewport.0, self.viewport.1);
        let frame = tree.layout(
            &mut self.engine,
            &mut self.cache,
            bounds,
            el::FrameCx::root(),
        );
        frame.paint(&tree, scene, root, &mut self.engine);
        self.painted = self.snapshot.clone();
    }
    fn seat_accessibility(&mut self, w: WindowSlot, s: ViewSlot) {
        self.window = w;
        self.slot = s;
    }
    fn semantics_revision(&self) -> u64 {
        self.revision
    }
    fn semantics(
        &self,
        slot: ViewSlot,
        _: koru_workspace_host::accessibility::Scope,
    ) -> Vec<SemanticNode> {
        if !self.visible_after_restore() {
            return Vec::new();
        }
        vec![
            SemanticNode::new(self.target(slot), accesskit::Role::Button)
                .with_label(self.label.clone())
                .with_bounds(self.icon.shape(self.viewport).body)
                .with_actions([accesskit::Action::Click, accesskit::Action::ShowContextMenu]),
        ]
    }
    fn accessibility_action(
        &mut self,
        _: &mut WorkspaceDoc,
        target: Occurrence,
        action: accesskit::Action,
        _: Option<&accesskit::ActionData>,
    ) -> bool {
        if target != self.target(self.slot) || !self.visible_after_restore() {
            return false;
        }
        match action {
            accesskit::Action::Click => self.toggle(),
            accesskit::Action::ShowContextMenu => self.menu(),
            _ => false,
        }
    }
}
