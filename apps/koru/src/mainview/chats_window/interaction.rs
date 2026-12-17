// SPDX-License-Identifier: MPL-2.0
//! Window chrome, hit testing and keyboard ownership. The three child
//! surfaces share their existing drawing, focus stops and input handlers.
use super::*;
use koru_ai_ui::DictationPress;
use koru_draw::{
    ImageCache, scene,
    theme::{Space, roles},
};
use koru_ui::caption;
use koru_workspace::Workspace;
use koru_workspace_host::{
    ImeTarget, ImeTargetId, Settings,
    accessibility::{CaptionGeometry, Occurrence, SemanticNode, ViewSlot, WindowSlot},
};
use vello::{Scene, kurbo::Affine};
use winit::{
    event::{Ime, MouseScrollDelta},
    keyboard::{Key, ModifiersState, NamedKey},
    window::CursorIcon,
};

const CAPTION: theme::Metric = theme::Metric::new("CAPTION_H", theme::CAPTION_H);
const BUTTONS: theme::Metric = theme::Metric::new("caption buttons", theme::CAPTION_BTN * 3.);
const TITLE: el::Key = el::Key::surface("chats-window", "title");

impl Chats {
    fn header(&self) -> Rect {
        let height = if self.compact {
            if self.active.is_none() {
                compact::HEIGHT.value
            } else {
                0.
            }
        } else {
            theme::CAPTION_H
        };
        Rect::new(0., 0., self.viewport.0, height)
    }
    pub(super) fn room_label(&self) -> Option<(String, String)> {
        let r = self.current_room()?;
        let l = crate::format::lang();
        let title = if r.title.trim().is_empty() {
            t(l, Words::QueueRoom).into()
        } else {
            r.title.clone()
        };
        let members = r
            .room
            .participants
            .iter()
            .filter(|p| !p.deleted)
            .map(|p| {
                if r.room.lead_bot == Some(p.bot_id) {
                    format!("{} ({})", p.name, t(l, Words::RoomPaneLead))
                } else {
                    p.name.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        Some((title, members))
    }
    pub(super) fn room_button(&self) -> Option<Rect> {
        let id = self.current_room()?.thread;
        Some(
            self.chrome
                .as_ref()?
                .1
                .node(el::Key::model(id.as_u128(), "room-chip"))?
                .rect,
        )
    }
    pub(super) fn focus_chip(&mut self) {
        self.focus_on(Focus::Chat);
        self.room_chip = true;
        self.layout();
    }
    fn shell(&self) -> el::El {
        if self.compact {
            return self.compact_shell();
        }
        let lang = crate::format::lang();
        let title = self.voice.notice.map_or(Words::ChatsTitle, |v| v.0);
        let name = t(lang, title);
        let mut header = el::row("Chats caption")
            .h(CAPTION)
            .pad_start(Space::S4)
            .items_center();
        if cfg!(target_os = "macos") {
            header = header.child(el::row("Traffic lights").w(theme::Metric::new(
                "traffic lights",
                koru_window::traffic_lights::LANE_W,
            )));
        }
        header = header
            .child(
                el::text(name.to_owned())
                    .role(roles::ROW)
                    .truncate()
                    .fill()
                    .id(TITLE)
                    .semantics(el::Role::Heading)
                    .name_text(name.to_owned()),
            )
            .child(el::row("Window buttons").w(BUTTONS));
        let list = el::col("Chats list").w(theme::Metric::new(
            "Chats width",
            (self.viewport.0 * 0.26).clamp(224., 328.),
        ));
        let mut body = el::col("Chat column").fill();
        if let Some(room) = self.current_room()
            && let Some((title, members)) = self.room_label()
        {
            let label = format!("{} · {title} · {members}", t(lang, Words::QueueRoom));
            let avatar = koru_chats_ui::inbox::RoomAvatar::new(room, 24)
                .map(|faces| el::leaf("Room faces", faces).decorative())
                .unwrap_or_else(|| {
                    el::icon(koru_draw::icons::CHATS_CIRCLE, theme::IconSize::M).decorative()
                });
            let chip = koru_chats_ui::inbox::name_chip(
                el::Key::model(room.thread.as_u128(), "room-chip"),
                avatar,
                &title,
                label,
                self.menu.is_some(),
                lang.is_rtl(),
            );
            let names = el::text(members).role(roles::HINT).truncate().fill();
            let parts = if lang.is_rtl() {
                vec![names, chip]
            } else {
                vec![chip, names]
            };
            body = body.child(
                el::row("Room header")
                    .pad_x(Space::S3)
                    .pad_y(Space::S1)
                    .items_center()
                    .gap(Space::S2)
                    .children(parts),
            );
        }
        let body = body.child(el::col("Chats content").fill());
        let panel = el::col("Chat details").w(theme::Metric::new("CONTEXT_W", theme::CONTEXT_W));
        let mut row = el::row("Chats panes").fill();
        let docked = self.section.is_some() && self.viewport.0 >= theme::CONTEXT_W + 760.;
        if lang.is_rtl() {
            if docked {
                row = row.child(panel);
            }
            row = row.child(body).child(list);
        } else {
            row = row.child(list).child(body);
            if docked {
                row = row.child(panel);
            }
        }
        el::col("Chats window").child(header).child(row)
    }

    pub(super) fn layout(&mut self) {
        let tree = self.shell();
        let bounds = Rect::new(0., 0., self.viewport.0, self.viewport.1);
        let focused = self
            .current_room()
            .filter(|_| self.room_chip)
            .map(|room| el::Key::model(room.thread.as_u128(), "room-chip"));
        let frame = tree.layout(
            &mut self.engine,
            &mut self.cache,
            bounds,
            el::FrameCx::root().with_interaction(el::Interaction {
                focused,
                pressed: None,
                hot: None,
            }),
        );
        let empty = Rect::new(0., 0., 0., 0.);
        self.list = frame.rect_of("Chats list").unwrap_or(empty);
        self.body = frame.rect_of("Chats content").unwrap_or(empty);
        let body = self.body;
        if let Some(view) = self.body_view_mut() {
            view.set_viewport(body.w, body.h);
        }
        if self.section.is_some() {
            let docked = frame.rect_of("Chat details");
            self.panel.floating = docked.is_none();
            self.panel.area = docked.unwrap_or_else(|| {
                let inset = theme::NAV_PAD;
                let w = theme::CONTEXT_W.min((body.w - 2. * inset).max(0.));
                let x = if crate::format::lang().is_rtl() {
                    body.x + inset
                } else {
                    body.x + body.w - w - inset
                };
                Rect::new(x, body.y + inset, w, (body.h - 2. * inset).max(0.))
            });
            self.sync_panel();
            if self.panel.floating {
                self.focus_on(Focus::Pane);
            }
        }
        self.chrome = Some((tree, frame));
    }

    pub(super) fn focus_on(&mut self, focus: Focus) {
        if std::mem::take(&mut self.room_chip) {
            self.layout();
        }
        self.focus = focus;
        if focus == Focus::List {
            if self.roster.focus().is_none() {
                self.roster.focus_first();
            }
        } else {
            self.roster.clear_focus();
        }
        if focus == Focus::Pane {
            if self.panel.focus.is_none() {
                self.panel.focus_first();
            }
        } else {
            self.panel.focus = None;
        }
        let focused = self.focused && focus == Focus::Chat;
        if let Some(chat) = self
            .active
            .and_then(|id| self.visits.get_mut(&id))
            .and_then(Visit::conversation_mut)
        {
            chat.set_window_focused(focused);
        } else if let Some(queue) = self.queue.as_mut() {
            queue.set_window_focused(focused);
        }
    }

    fn cycle(&mut self, reverse: bool) -> bool {
        if self.compact {
            self.compact_focus = if reverse {
                self.buttons().last()
            } else {
                self.buttons().first()
            }
            .copied();
            return true;
        }
        if self.panel.floating {
            return true;
        }
        let next = match (self.focus, reverse, self.section.is_some()) {
            (Focus::List, true, true) | (Focus::Chat, false, true) => Focus::Pane,
            (Focus::List, ..) | (Focus::Pane, true, _) => Focus::Chat,
            _ => Focus::List,
        };
        if next == Focus::Chat && self.current_room().is_some() {
            self.focus_chip();
            return true;
        }
        self.focus_on(next);
        if next == Focus::Chat
            && let Some(view) = self.active_bot()
        {
            view.focus_header();
        }
        true
    }
    fn region(&self, x: f32, y: f32) -> Focus {
        if self.section.is_some() && self.panel.area.contains(x, y) {
            Focus::Pane
        } else if self.list.contains(x, y) {
            Focus::List
        } else {
            Focus::Chat
        }
    }

    fn key_in(
        &mut self,
        ws: &mut WorkspaceDoc,
        key: &Key,
        text: Option<&str>,
        mods: ModifiersState,
    ) -> bool {
        if let Some(form) = self.roster.room_form_mut() {
            return form.key(&mut self.engine, key, text, mods);
        }
        if let Some(dialog) = self.voice.consent.as_mut() {
            let answer = dialog.key(key);
            return self.consent(answer);
        }
        if let Some(m) = self.menu.as_mut() {
            let enabled = vec![true; m.popup.items().len()];
            match key {
                Key::Named(NamedKey::ArrowUp) => m.popup.step(&enabled, -1),
                Key::Named(NamedKey::ArrowDown) => m.popup.step(&enabled, 1),
                Key::Named(NamedKey::Enter | NamedKey::Space) => {
                    let i = m.popup.hover;
                    return self.choose(i);
                }
                Key::Named(NamedKey::Escape) => self.menu = None,
                _ => {}
            }
            return true;
        }
        if crate::mainview::keys::resolve(key, text, mods)
            == Some(crate::mainview::keys::Chord::CloseTab)
        {
            if self.compact {
                return self.close_compact();
            }
            self.outgoing = Some(WindowRequest::Close);
            return true;
        }
        if self.compact {
            if self.compact_key(key, mods) {
                return true;
            }
            if self.small().is_some() && self.focus == Focus::Chat {
                return self
                    .body_view_mut()
                    .is_some_and(|v| v.key(ws, key, text, mods));
            }
        }
        if matches!(key, Key::Named(NamedKey::F6)) {
            return self.cycle(mods.shift_key());
        }
        if matches!(key, Key::Named(NamedKey::ContextMenu))
            || matches!(key, Key::Named(NamedKey::F10)) && mods.shift_key()
        {
            return match self.focus {
                Focus::List => self.roster.keyboard_menu(self.list, self.list.y),
                _ => {
                    self.current_menu((self.body.x + theme::NAV_PAD, self.body.y + theme::NAV_PAD))
                }
            };
        }
        let escape = matches!(key, Key::Named(NamedKey::Escape));
        if self.room_chip {
            if matches!(key, Key::Named(NamedKey::Enter | NamedKey::Space))
                && let Some(rect) = self.room_button()
            {
                return self.current_menu((rect.x, rect.y + rect.h));
            }
            self.focus_on(Focus::Chat);
            if escape || matches!(key, Key::Named(NamedKey::Tab)) {
                return true;
            }
        }
        match self.focus {
            Focus::List => {
                if self.roster.search_key(&mut self.engine, key, text, mods) {
                    return true;
                }
                if matches!(key, Key::Named(NamedKey::Tab)) {
                    return self.cycle(mods.shift_key());
                }
                if escape {
                    if self.compact {
                        return self.close_compact();
                    }
                    self.focus_on(Focus::Chat);
                    return true;
                }
                roster::Press::of(key).is_some_and(|p| self.roster.key(p))
            }
            Focus::Pane => {
                if escape {
                    return self.pane_action(library::Action::Escape);
                }
                match self.panel.key(key, mods) {
                    Some(Some(a)) => self.pane_action(a),
                    _ => true,
                }
            }
            Focus::Chat => {
                if (mods.control_key() || mods.super_key())
                    && matches!(key,Key::Character(c) if c.eq_ignore_ascii_case("f"))
                    && self.find_chat()
                {
                    return true;
                }
                if self
                    .body_view_mut()
                    .is_some_and(|v| v.key(ws, key, text, mods))
                {
                    return true;
                }
                if escape && self.in_queue {
                    return self.back_to_list();
                }
                if escape && self.section.is_some() {
                    return self.pane_action(library::Action::Escape);
                }
                if matches!(key, Key::Named(NamedKey::Tab)) {
                    return self.cycle(mods.shift_key());
                }
                false
            }
        }
    }
    fn caption_press(&mut self, x: f32, y: f32) -> bool {
        self.outgoing = Some(match caption::direct_hit(self.header(), x, y) {
            Some(caption::Action::Close) => WindowRequest::Close,
            Some(caption::Action::Minimise) => WindowRequest::Minimise,
            Some(caption::Action::ToggleMaximise) => WindowRequest::ToggleMaximise,
            _ => WindowRequest::Drag,
        });
        true
    }
}

impl View for Chats {
    fn window_family(&self) -> Option<&'static str> {
        (!self.compact).then_some("chats")
    }
    fn companion_item(&self) -> Option<koru_workspace_host::FloatingWindow> {
        let (scope, bot) = self.item?;
        Some(koru_workspace_host::FloatingWindow::Item {
            workspace: (!self.profile_item)
                .then(|| koru_core::WorkspaceId::from_uuid(scope.workspace.as_uuid())),
            id: bot.as_uuid(),
        })
    }
    fn profile_item_home(&self, id: uuid::Uuid) -> Option<koru_core::WorkspaceId> {
        if self.scope.is_none() || !self.visible_after_restore() {
            return None;
        }
        self.roster.global_home(id)
    }
    fn set_profile_item(&mut self, home: Option<koru_core::WorkspaceId>) {
        self.profile_item = home.is_some();
        self.awaiting_item = None;
    }
    fn is_auxiliary(&self) -> bool {
        // A parked companion exists only for draft recovery and cannot
        // keep the process alive after the last ordinary window closes.
        self.item.is_some() && !self.visible_after_restore()
    }
    fn visible_after_restore(&self) -> bool {
        self.item
            .is_none_or(|(home, _)| self.item_ready && self.scope == Some(home))
    }
    fn sync_workspace_float(&mut self, enabled: bool, _: bool, _: bool) -> bool {
        let Some((home, _)) = self.item else {
            return false;
        };
        if self.profile_item {
            if !enabled && self.scope == Some(home) {
                self.awaiting_item = Some(home);
                return self.bind(None);
            }
            if enabled && self.awaiting_item == Some(home) {
                self.awaiting_item = None;
                self.bind(Some(home));
                // A workspace switch returns to the list. Only a new click
                // on a face opens a conversation in the new workspace.
                self.selected = None;
            }
        }
        let ready = enabled && self.scope == Some(home);
        std::mem::replace(&mut self.item_ready, ready) != ready
    }
    fn sync_floating_items(&mut self, ids: &[uuid::Uuid]) -> bool {
        if self.scope.is_none() || !self.roster.set_floating(ids) {
            return false;
        }
        self.list_tip.clear();
        self.refresh_small();
        true
    }
    fn floating_companion(&self) -> bool {
        self.compact
    }
    fn preferred_window_size(&self) -> Option<((f32, f32), (f32, f32))> {
        if self.compact {
            return Some(((400., 614.), (320., 360.)));
        }
        Some(((1280., 760.), (720., 440.)))
    }
    fn take_wants_new_window(&mut self) -> Option<Box<dyn Any>> {
        Some(Box::new(self.pop_out.take()?))
    }
    fn take_float_command(&mut self) -> Option<koru_workspace_host::FloatCommand> {
        use koru_workspace_host::{FloatCommand, ItemAction};
        if let Some(cmd) = self.roster.take_float() {
            return Some(cmd);
        }
        let cmd = self.compact_command.take()?;
        if let Some((home, bot)) = self.item {
            if self.scope != Some(home) {
                return None;
            }
            let action = match cmd {
                FloatCommand::Dock => ItemAction::Dock,
                FloatCommand::CloseCompanion => ItemAction::Close,
                _ => return Some(cmd),
            };
            return Some(FloatCommand::Item {
                workspace: koru_core::WorkspaceId::from_uuid(home.workspace.as_uuid()),
                id: bot.as_uuid(),
                action,
            });
        }
        Some(cmd)
    }
    fn take_window_request(&mut self) -> Option<WindowRequest> {
        self.outgoing.take()
    }
    fn take_container_request(&mut self) -> Option<Box<dyn Any>> {
        Some(Box::new(self.outbox.pop_front()?))
    }
    fn set_window_focused(&mut self, focused: bool) {
        self.focused = focused;
        if !focused {
            self.list_tip.clear();
            self.menu = None;
            self.capture = None;
        }
        self.focus_on(self.focus);
    }
    fn set_maximized(&mut self, maximized: bool) {
        self.maximized = maximized;
    }
    fn set_viewport(&mut self, w: f32, h: f32) {
        self.viewport = (w, h);
        self.layout();
    }
    fn set_pane_context(
        &mut self,
        _: Vec<koru_core::ProfileSummary>,
        profile: koru_core::ProfileId,
        workspaces: Vec<koru_core::WorkspaceEntry>,
        current: Option<koru_core::WorkspaceId>,
    ) -> bool {
        let revision = crate::mainview::bot_workspace_names(profile, &workspaces);
        let renamed = self.workspace_names_revision != revision;
        self.workspace_names_revision = revision;
        let next = current.map(|workspace| Scope {
            owner: self.owner,
            profile: profile.as_uuid(),
            workspace: koru_store_core::ids::WorkspaceId::from_uuid(workspace.as_uuid()),
        });
        if self.profile_item
            && let Some((home, bot)) = self.item
        {
            let next = next.filter(|s| s.owner == home.owner && s.profile == home.profile);
            if let Some(scope) = next {
                self.item = Some((scope, bot));
            }
            if next != self.scope || next.is_none() {
                self.awaiting_item = next;
                return self.bind(None) || renamed;
            }
            return renamed;
        }
        self.bind(next.filter(|s| self.item.is_none_or(|(home, _)| home == *s))) || renamed
    }
    fn set_account_state(&mut self, state: koru_agent_wire::AccountState) -> bool {
        let changed = self.owner != state.active_scope
            || self
                .account
                .as_ref()
                .is_some_and(|id| *id != state.active_account_id);
        self.account = Some(state.active_account_id);
        if !changed {
            return false;
        }
        let previous = self.scope;
        self.awaiting_item = None;
        self.bind(None);
        self.parked.clear();
        self.sessions = Default::default();
        self.owner = state.active_scope;
        if let Some((scope, _)) = &mut self.item {
            scope.owner = self.owner;
        }
        self.bind(previous.map(|scope| Scope {
            owner: self.owner,
            ..scope
        }));
        true
    }
    fn reseat(&mut self, _: &WorkspaceDoc) {
        self.bind(None);
    }
    fn adopt(&mut self, _: &WorkspaceDoc) {}
    fn invalidate(&mut self) {
        if let Some(body) = self.body_view_mut() {
            body.invalidate();
        }
        self.layout();
    }
    fn capture(&self, settings: &mut Settings) {
        settings.chat_seen = super::super::chat_status::capture();
        settings.chat_replies = super::super::chat_status::capture_replies();
    }
    fn window_shown(&mut self) {
        self.deadline = Some(Instant::now());
    }
    fn maintenance_deadline(&self) -> Option<Instant> {
        [
            self.deadline,
            self.roster.activity_deadline(),
            self.list_tip.maintenance_deadline(),
            self.body_view().and_then(|v| v.maintenance_deadline()),
        ]
        .into_iter()
        .flatten()
        .min()
    }
    fn maintain(&mut self, ws: &mut WorkspaceDoc, now: Instant) -> bool {
        let mut changed = self.tick(ws, now) | self.list_tip.maintain(now);
        if self.voice.notice.is_some_and(|(_, at)| at <= now) {
            self.voice.notice = None;
            self.layout();
            changed = true;
        }
        changed
    }
    fn key(
        &mut self,
        ws: &mut WorkspaceDoc,
        key: &Key,
        text: Option<&str>,
        mods: ModifiersState,
    ) -> bool {
        let handled = self.key_in(ws, key, text, mods);
        self.requests() || handled
    }
    fn set_mods(&mut self, mods: ModifiersState) {
        if let Some(view) = self.body_view_mut() {
            view.set_mods(mods);
        }
    }
    fn ime_target(&self) -> Option<ImeTarget> {
        if let Some(form) = self.roster.room_form() {
            return form.ime_target();
        }
        if self.focus != Focus::Chat
            || self.menu.is_some()
            || self.voice.consent.is_some()
            || self.compact_focus.is_some()
            || self.room_chip
        {
            return None;
        }
        let mut target = self.body_view()?.ime_target()?;
        if let Some(rect) = &mut target.cursor_area {
            rect.x += self.body.x;
            rect.y += self.body.y;
        }
        Some(target)
    }
    fn ime(&mut self, ws: &mut WorkspaceDoc, target: ImeTargetId, event: &Ime) -> bool {
        if let Some(form) = self.roster.room_form_mut() {
            return form.ime(&mut self.engine, target, event);
        }
        self.ime_target().is_some_and(|t| t.id == target)
            && self
                .body_view_mut()
                .is_some_and(|v| v.ime(ws, target, event))
    }
    fn mouse_down(&mut self, ws: &mut WorkspaceDoc, x: f32, y: f32, ctrl: bool) -> bool {
        self.list_tip.clear();
        self.pointer = (x, y);
        if let Some(form) = self.roster.room_form_mut() {
            return form.press(&mut self.engine, x, y);
        }
        if let Some(dialog) = self.voice.consent.as_mut() {
            let answer = dialog.mouse_down(&mut self.engine, self.viewport, x, y);
            return self.consent(answer);
        }
        if let Some(menu) = self.menu.as_ref() {
            let i = menu.popup.item_at(self.viewport, x, y);
            return self.choose(i);
        }
        if self.compact {
            self.compact_focus = None;
            if let Some(b) = self
                .buttons()
                .iter()
                .copied()
                .find(|&b| self.button_bounds(b).is_some_and(|r| r.contains(x, y)))
            {
                return self.compact_action(b);
            }
            if self.active.is_none() && self.header().contains(x, y) {
                self.outgoing = Some(WindowRequest::Drag);
                return true;
            }
        }
        if self.room_button().is_some_and(|r| r.contains(x, y)) {
            self.focus_chip();
            return self.current_menu((x, y));
        }
        if !self.compact && self.header().contains(x, y) {
            return self.caption_press(x, y);
        }
        let zone = self.region(x, y);
        if self.panel.floating && zone != Focus::Pane {
            return self.pane_action(library::Action::Escape);
        }
        self.capture = Some(zone);
        self.focus_on(zone);
        let body = self.body;
        let handled = match zone {
            Focus::List => self.roster.mouse_down(self.list, self.list.y, x, y),
            Focus::Chat => self
                .body_view_mut()
                .is_some_and(|v| v.mouse_down(ws, x - body.x, y - body.y, ctrl)),
            Focus::Pane => {
                if !self.panel.press_scrollbar(x, y) {
                    self.panel.pressed = self.panel.hit(x, y);
                    self.panel.focus = self.panel.pressed;
                }
                true
            }
        };
        handled
    }
    fn mouse_move(&mut self, x: f32, y: f32) -> bool {
        self.pointer = (x, y);
        if let Some(form) = self.roster.room_form_mut() {
            return form.hover(&mut self.engine, x, y);
        }
        if let Some(dialog) = self.voice.consent.as_mut() {
            return dialog.mouse_move(&mut self.engine, self.viewport, x, y);
        }
        if let Some(menu) = self.menu.as_mut() {
            menu.popup.hover = menu.popup.item_at(self.viewport, x, y);
            return true;
        }
        if self.panel.drag.is_some() {
            return self.panel.drag_to(y);
        }
        let zone = self.capture.unwrap_or_else(|| self.region(x, y));
        let old = self.panel.hot;
        self.panel.hot = self.panel.hit(x, y);
        let body = self.body;
        let mut changed = old != self.panel.hot;
        if zone == Focus::List {
            changed |= self.roster.mouse_move(self.list, self.list.y, x, y);
        } else {
            changed |= self.roster.clear_hover();
        }
        if zone == Focus::Chat
            && let Some(v) = self.body_view_mut()
        {
            changed |= v.mouse_move(x - body.x, y - body.y);
        }
        let tip = if zone == Focus::List && self.capture.is_none() {
            self.roster
                .rail_tooltip(self.list, self.list.y, x, y)
                .map(|(id, r, label)| koru_ui::TooltipContent::new(id, r, label).wrapped())
        } else {
            None
        };
        changed |= self.list_tip.set_hover(tip, Instant::now());
        changed || self.header().contains(x, y)
    }
    fn mouse_up(&mut self, ws: &mut WorkspaceDoc) -> bool {
        if let Some(form) = self.roster.room_form_mut() {
            self.capture = None;
            return form.release();
        }
        if self.voice.consent.is_some() {
            return true;
        }
        let handled = match self.capture.take() {
            Some(Focus::List) => {
                self.roster.drop_outside(self.pointer, self.viewport) || self.roster.mouse_up()
            }
            Some(Focus::Chat) => self.body_view_mut().is_some_and(|v| v.mouse_up(ws)),
            Some(Focus::Pane) => {
                self.panel.drag = None;
                let (x, y) = self.pointer;
                self.panel
                    .pressed
                    .take()
                    .filter(|k| self.panel.hit(x, y) == Some(*k))
                    .and_then(|k| self.panel.action(k))
                    .is_some_and(|a| self.pane_action(a))
            }
            None => false,
        };
        self.requests() || handled
    }
    fn mouse_double_click(&mut self, ws: &WorkspaceDoc, x: f32, y: f32) -> bool {
        if self.voice.consent.is_some() || self.roster.room_form().is_some() {
            return true;
        }
        if !self.compact
            && self.header().contains(x, y)
            && caption::direct_hit(self.header(), x, y).is_none()
        {
            self.outgoing = Some(WindowRequest::ToggleMaximise);
            return true;
        }
        let r = self.body;
        self.menu.is_none()
            && !self.panel.floating
            && r.contains(x, y)
            && self
                .body_view_mut()
                .is_some_and(|v| v.mouse_double_click(ws, x - r.x, y - r.y))
    }
    fn context_menu(&mut self, ws: &mut WorkspaceDoc, x: f32, y: f32) -> bool {
        if self.voice.consent.is_some() || self.roster.room_form().is_some() {
            return true;
        }
        self.menu = None;
        if self.panel.floating {
            return true;
        }
        if self.room_button().is_some_and(|r| r.contains(x, y)) {
            return self.current_menu((x, y));
        }
        if self.list.contains(x, y) {
            self.focus_on(Focus::List);
            let handled = self.roster.context_menu(self.list, self.list.y, x, y);
            return self.menu_requests() || handled;
        }
        let r = self.body;
        if !r.contains(x, y) {
            return false;
        }
        self.focus_on(Focus::Chat);
        self.body_view_mut()
            .is_some_and(|v| v.context_menu(ws, x - r.x, y - r.y))
            || self.current_menu((x, y))
    }
    fn scroll_by(&mut self, d: MouseScrollDelta) {
        if self.voice.consent.is_some() {
            return;
        }
        if self.menu.is_some() {
            return;
        }
        let dy = match d {
            MouseScrollDelta::LineDelta(_, y) => y * theme::role::ui().metrics.line_height * 3.,
            MouseScrollDelta::PixelDelta(p) => p.y as f32,
        };
        if let Some(form) = self.roster.room_form_mut() {
            form.scroll(dy);
            return;
        }
        let (x, y) = self.pointer;
        if self.panel.floating {
            self.panel.scroll_by(dy);
            return;
        }
        match self.region(x, y) {
            Focus::List => self.roster.scroll_by(dy),
            Focus::Pane => self.panel.scroll_by(dy),
            Focus::Chat => {
                if let Some(body) = self.body_view_mut() {
                    body.scroll_by(d);
                }
            }
        }
    }
    fn cursor_icon(&self) -> CursorIcon {
        if let Some(form) = self.roster.room_form() {
            return form.cursor(self.pointer.0, self.pointer.1);
        }
        if let Some(dialog) = self.voice.consent.as_ref() {
            return dialog.cursor();
        }
        let (x, y) = self.pointer;
        if self.region(x, y) == Focus::Chat
            && self.menu.is_none()
            && let Some(body) = self.body_view()
        {
            body.cursor_icon()
        } else {
            CursorIcon::Default
        }
    }

    fn draw(
        &mut self,
        scene: &mut Scene,
        workspace: &Workspace,
        images: &ImageCache,
        root: Affine,
        caret: bool,
        pointer: (f32, f32),
    ) {
        let bounds = scene::rect(0., 0., self.viewport.0, self.viewport.1);
        let _scope = koru_draw::inspect::scope("Chats window", "container", root, bounds, |_| {});
        if self.compact {
            scene::floating_panel(
                scene,
                root,
                0.,
                0.,
                self.viewport.0,
                self.viewport.1,
                &scene::Panel::popover(theme::NAV_PAD),
            );
        } else {
            scene::fill(scene, root, theme::p().canvas, &bounds);
        }
        let header = self.header();
        if let Some((tree, frame)) = &self.chrome {
            frame.paint(tree, scene, root, &mut self.engine);
        }
        if self.compact {
            self.draw_buttons(scene, root);
        } else {
            caption::draw_direct_controls(
                scene,
                root,
                &mut self.engine,
                header,
                caption::State {
                    hovered: caption::direct_hit(header, pointer.0, pointer.1),
                    maximized: self.maximized,
                    menu: caption::MenuVisual::Static,
                },
            );
        }
        let list = self.list;
        if list.w > 0. {
            let bounds = scene::rect(list.x, list.y, list.w, list.h);
            let _list =
                koru_draw::inspect::scope("Chats sidebar", "navigation", root, bounds, |_| {});
            scene::fill(scene, root, theme::p().pane_bg, &bounds);
            self.roster
                .draw(scene, root, &mut self.engine, list, list.y);
        }
        let r = self.body;
        let caret = caret
            && self.focus == Focus::Chat
            && self.menu.is_none()
            && self.compact_focus.is_none();
        if let Some(body) = self.body_view_mut() {
            let bounds = scene::rect(r.x, r.y, r.w, r.h);
            let _body =
                koru_draw::inspect::scope("Selected chat", "container", root, bounds, |_| {});
            scene.push_clip_layer(vello::peniko::Fill::NonZero, root, &bounds);
            body.draw(
                scene,
                workspace,
                images,
                root * Affine::translate((r.x as f64, r.y as f64)),
                caret,
                (pointer.0 - r.x, pointer.1 - r.y),
            );
            scene.pop_layer();
        }
        if self.panel.data.is_some() {
            let a = self.panel.area;
            let bounds = scene::rect(a.x, a.y, a.w, a.h);
            let _pane =
                koru_draw::inspect::scope("Chat details", "container", root, bounds, |_| {});
            if self.panel.floating {
                scene::floating_panel(
                    scene,
                    root,
                    a.x,
                    a.y,
                    a.w,
                    a.h,
                    &scene::Panel::popover(theme::NAV_PAD),
                );
            } else {
                scene::fill(scene, root, theme::p().pane_bg, &bounds);
            }
            self.panel.paint(&mut self.engine, scene, root);
        }
        if let Some(form) = self.roster.room_form_mut() {
            form.draw(scene, root, &mut self.engine, self.viewport);
        } else if let Some(dialog) = self.voice.consent.as_ref() {
            dialog.draw(scene, root, &mut self.engine, self.viewport);
        } else if let Some(menu) = &self.menu {
            menu.popup.draw_inspected(
                scene,
                root,
                &mut self.engine,
                self.viewport,
                &vec![true; menu.popup.items().len()],
                None,
            );
        } else if self.roster.room_form().is_none() && (!self.compact || self.on_list()) {
            self.list_tip.draw(
                scene,
                root,
                &mut self.engine,
                Rect::new(0., 0., self.viewport.0, self.viewport.1),
                Instant::now(),
            );
        }
    }

    fn take_pane_request(&mut self) -> Option<koru_workspace_host::PaneRequest> {
        use koru_workspace_host::PaneRequest;
        if let Some(request) = self.voice.pending.pop_front() {
            return Some(request);
        }
        let id = self.active?;
        let scope = self.scope?;
        let surface = self.active_chat()?;
        if let Some(path) = surface.take_reveal_path_request() {
            return Some(PaneRequest::RevealPath(path));
        }
        if let Some((name, bytes)) = surface.take_picture_save() {
            return Some(PaneRequest::SavePicture {
                name,
                bytes: std::sync::Arc::from(&bytes[..]),
            });
        }
        if let Some(kind) = surface.take_computer_picker_request() {
            self.picker = Some((id, kind));
            return Some(crate::mainview::chat_requests::computer_picker(kind));
        }
        let import = surface.take_workspace_import_request()?;
        if import.chat != id || import.workspace != scope.workspace {
            surface.workspace_file_imported(import.op, Err("workspace_changed".into()));
            return None;
        }
        self.imports.insert(import.op, id);
        Some(PaneRequest::ImportAiWorkspaceFile {
            op: import.op,
            workspace: koru_core::WorkspaceId::from_uuid(import.workspace.as_uuid()),
            path: import.path,
        })
    }
    fn ai_computer_path_chosen(&mut self, chosen: std::path::PathBuf) -> bool {
        let Some((id, kind)) = self.picker.take() else {
            return false;
        };
        self.visits
            .get_mut(&id)
            .and_then(Visit::conversation_mut)
            .is_some_and(|view| view.computer_path_chosen(kind, chosen))
    }
    fn ai_workspace_file_imported(
        &mut self,
        op: uuid::Uuid,
        result: Result<koru_core::DocumentId, String>,
    ) -> bool {
        let Some(id) = self.imports.remove(&op) else {
            return false;
        };
        let result = result.map(|d| koru_ai_ui::DocumentId::from_uuid(d.as_uuid()));
        self.visits
            .get_mut(&id)
            .and_then(Visit::conversation_mut)
            .is_some_and(|view| view.workspace_file_imported(op, result))
    }
    fn voice_models_changed(&mut self) -> bool {
        self.active_chat()
            .is_some_and(|s| s.set_microphones(super::super::dictation::chat::microphones()))
    }
    fn voice_meter_wanted(&self) -> bool {
        self.active
            .and_then(|id| self.visits.get(&id))
            .and_then(Visit::conversation)
            .is_some_and(|v| v.microphone_meter_wanted())
    }
    fn voice_meter_level(&mut self, level: u8) -> bool {
        self.active_chat()
            .is_some_and(|s| s.set_microphone_level(level))
    }
    fn arm_chat_voice_download(&mut self) {
        self.voice.download = self.active;
    }
    fn show_voice_consent(
        &mut self,
        offer: koru_workspace_host::voice_install::VoiceOffer,
    ) -> bool {
        if self.voice.consent.is_some()
            || self.active.is_none()
            || self.roster.room_form().is_some()
        {
            return false;
        }
        let lang = crate::format::lang();
        self.capture = None;
        self.menu = None;
        // Each dialog retires the previous offer, even in the same chat.
        self.visit = self.visit.wrapping_add(1);
        self.voice.download = self.active;
        self.voice.consent = Some(koru_ui::Confirm::asking(
            t(lang, Words::VoiceConsentTitle),
            offer.consent_body(lang),
            t(lang, Words::VoiceConsentAccept),
            t(lang, Words::VoiceConsentCancel),
        ));
        true
    }
    fn show_voice_download(&mut self, _: String, fraction: Option<f32>) -> bool {
        self.transfer(Some(koru_ai_ui::DictationDownload { fraction }))
    }
    fn update_voice_download(&mut self, message: String, fraction: Option<f32>) -> bool {
        self.show_voice_download(message, fraction)
    }
    fn cancel_voice_download(&mut self, _: String) -> bool {
        self.transfer(None)
    }
    fn clear_voice_download(&mut self) -> bool {
        self.transfer(None)
    }
    fn take_wants_dictation(&mut self) -> bool {
        self.can_speak() && self.active_chat().is_some_and(|s| s.take_wants_dictation())
    }
    fn dictate(&mut self, _: &mut WorkspaceDoc, action: &koru_dictation::DictationAction) -> bool {
        self.speech(action)
    }
    fn dictation_status(&mut self, status: Option<koru_dictation::Status>) -> bool {
        self.status(status)
    }
    fn dictation_records(&self) -> bool {
        self.recording()
    }
    fn dictation_refused(&mut self, refusal: koru_dictation::Refusal) -> bool {
        self.voice.notice = Some((
            super::super::dictation::refusal_key(refusal),
            Instant::now() + Duration::from_secs(5),
        ));
        self.layout();
        true
    }
    fn dictation_hit(&self, x: f32, y: f32) -> bool {
        self.voice_press(x, y).is_some()
    }
    fn dictation_cancel_hit(&self, x: f32, y: f32) -> bool {
        self.voice_press(x, y) == Some(DictationPress::Cancel)
    }
    fn dictation_send_hit(&self, x: f32, y: f32) -> bool {
        self.voice_press(x, y) == Some(DictationPress::StopAndSend)
    }
    fn arm_dictation_send(&mut self) {
        self.arm_send()
    }
    fn dictation_switch_high_accuracy_hit(&self, x: f32, y: f32) -> bool {
        self.voice_press(x, y) == Some(DictationPress::SwitchToHighAccuracy)
    }

    fn window_command_bounds(&self) -> CaptionGeometry {
        if self.compact {
            return Default::default();
        }
        let [minimize, maximize, close] = caption::direct_controls(self.header()).map(|c| c.rect);
        CaptionGeometry {
            minimize: Some(minimize),
            maximize: Some(maximize),
            close: Some(close),
        }
    }
    fn seat_accessibility(&mut self, window: WindowSlot, view: ViewSlot) {
        self.window = window;
        self.slot = view;
    }
    fn semantics_revision(&self) -> u64 {
        self.revision()
    }
    fn semantics(
        &self,
        view: ViewSlot,
        _: koru_workspace_host::accessibility::Scope,
    ) -> Vec<SemanticNode> {
        self.nodes(view)
    }
    fn accessibility_focus(&self, view: ViewSlot) -> Option<Occurrence> {
        self.focused_control(view)
    }
    fn accessibility_action(
        &mut self,
        _: &mut WorkspaceDoc,
        target: Occurrence,
        action: accesskit::Action,
        data: Option<&accesskit::ActionData>,
    ) -> bool {
        let handled = self.perform(target, action, data);
        handled && (self.requests() || handled)
    }
}
