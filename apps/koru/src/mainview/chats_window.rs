// SPDX-License-Identifier: MPL-2.0
//! A normal peer of the main window. Keep one composer per visited chat in
//! this window. Nothing handed to another window owns or borrows a composer.

mod accessibility;
mod compact;
mod interaction;
mod panel;
#[cfg(test)]
mod tests;
mod voice;

use super::{
    MainView,
    bot_queue::QueueHost,
    chat_requests::{ChatHost, ChatRequest},
    context_menu::{ContextMenu, MenuAction, MenuSubject},
};
use crate::{
    bots::{
        BotView, BotsRoster,
        queue::{self, QueueView},
        roster::{self, RosterBot},
        routine_note::NoteSource,
        routines::control::TimingSeed,
        view::{OpenRequest, context_library as library, context_routines},
    },
    bots_hub::Scope,
    panes::context::Section,
};
use koru_ai_core::{
    ChatId,
    bots::{BotId, BotRequestId},
};
use koru_chats_ui::inbox::ChatCommand;
use koru_core::schema::WorkspaceDoc;
use koru_delegate_core::ScheduleId;
use koru_draw::{el, geometry::Rect, text::TextEngine, theme};
use koru_i18n::{Key as Words, t};
use koru_window::WindowRequest;
use koru_workspace_host::View;
use std::{
    any::Any,
    collections::{HashMap, VecDeque},
    time::{Duration, Instant},
};

pub(crate) struct Open {
    scope: Scope,
    selected: Option<BotId>,
}

enum Forward {
    Request(ChatRequest),
    AllThreads,
    Chat(RosterBot, ChatId),
    Room(ChatId),
    Trash(RosterBot, ChatId, String),
    Create,
    Routine(RosterBot),
    Abandon(BotRequestId, String),
    Pause,
    Timing(RosterBot, TimingSeed),
    Delete(RosterBot, ScheduleId, String),
}

impl MainView {
    pub(super) fn ask_chats_window(&mut self) -> bool {
        let Some(scope) = self.current_workspace().and_then(|w| self.bots_scope(w)) else {
            return false;
        };
        self.launched.chats = Some(Open {
            scope,
            selected: self.explore.bots().selected(),
        });
        true
    }

    pub(crate) fn receive_chat_window(&mut self, request: Box<dyn Any>) -> bool {
        let Ok(request) = request.downcast::<(Scope, Forward)>() else {
            return false;
        };
        let (scope, request) = *request;
        if self.current_workspace().and_then(|w| self.bots_scope(w)) != Some(scope) {
            return false;
        }
        match request {
            Forward::Request(request) => self.handle_chat_request(request),
            Forward::AllThreads => self.open_queue(Default::default()),
            Forward::Chat(row, id) => self.open_bot_conversation(row, id),
            Forward::Room(id) => self.open_workspace_room(id),
            Forward::Trash(row, chat, title) => {
                let bot = row.id;
                self.open_bot_conversation(row, chat)
                    && self.ask_named_trash(bot, self.tabs().active_tab().id, chat, Some(&title))
            }
            Forward::Create => self.open_new_bot_dialog(),
            Forward::Routine(row) => {
                let id = row.id;
                self.open_bot_tab(row)
                    && self.begin_routine_creation(id, self.tabs().active_tab().id)
            }
            Forward::Pause => self.ask_pause_all_bots(),
            Forward::Abandon(id, name) => {
                self.ask_abandon_creation(name, super::trash::AbandonFrom::Roster(id))
            }
            Forward::Timing(row, seed) => {
                let id = row.id;
                self.open_bot_tab(row)
                    && self.begin_routine_timing(id, self.tabs().active_tab().id, seed)
            }
            Forward::Delete(row, schedule, name) => {
                let id = row.id;
                self.open_bot_tab(row)
                    && self.ask_delete_routine(id, self.tabs().active_tab().id, schedule, &name)
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    List,
    Chat,
    Pane,
}

struct Menu {
    popup: ContextMenu,
    chat: ChatId,
    bot: Option<BotId>,
    from_list: bool,
}

// A Room's owner supplies the provider and workspace only. It is not the
// recipient of a send and never supplies the Room's header or context pane.
enum Visit {
    Bot(Box<BotView>),
    Small(Box<compact::Conversation>),
    Room(
        Box<crate::ai_chat_view::AiChatView>,
        Box<koru_ai_core::bots::references::RoomThread>,
    ),
}

impl Visit {
    fn conversation(&self) -> Option<&koru_ai_ui::ChatSurface> {
        match self {
            Self::Bot(v) => Some(v.conversation()?.dictation_surface()),
            Self::Room(v, _) => Some(v.dictation_surface()),
            Self::Small(v) => Some(v.view.surface()),
        }
    }
    fn conversation_mut(&mut self) -> Option<&mut koru_ai_ui::ChatSurface> {
        match self {
            Self::Bot(v) => Some(v.conversation_mut()?.dictation_surface_mut()),
            Self::Room(v, _) => Some(v.dictation_surface_mut()),
            Self::Small(v) => Some(v.view.surface_mut()),
        }
    }
    fn conversation_visible(&self) -> bool {
        match self {
            Self::Bot(v) => v.conversation_visible(),
            Self::Room(..) => true,
            Self::Small(v) => !v.view.showing_card(),
        }
    }
    fn body(&self) -> &dyn View {
        match self {
            Self::Bot(v) => v.as_ref(),
            Self::Room(v, _) => v.as_ref(),
            Self::Small(v) => &v.view,
        }
    }
    fn body_mut(&mut self) -> &mut dyn View {
        match self {
            Self::Bot(v) => v.as_mut(),
            Self::Room(v, _) => v.as_mut(),
            Self::Small(v) => &mut v.view,
        }
    }
    fn bot(&self) -> Option<&BotView> {
        match self {
            Self::Bot(v) => Some(v),
            Self::Room(..) | Self::Small(..) => None,
        }
    }
}

pub(crate) struct Chats {
    scope: Option<Scope>,
    compact: bool,
    item: Option<(Scope, BotId)>,
    // Only rebind a profile companion after the icon has authorized this
    // visit. The old visit's unsent editor stays parked in its own scope.
    profile_item: bool,
    workspace_names_revision: u64,
    awaiting_item: Option<Scope>,
    // A returning companion must wait for its own icon's fresh access check.
    item_ready: bool,
    in_queue: bool,
    // Only the selected Bot has a lane. In the companion its list is
    // visible on Back, while the actual conversation stays parked.
    lane: Option<Box<BotView>>,
    compact_focus: Option<compact::Button>,
    compact_command: Option<koru_workspace_host::FloatCommand>,
    pop_out: Option<Open>,
    owner: u64,
    account: Option<Option<String>>,
    parked: HashMap<Scope, HashMap<ChatId, Visit>>,
    sessions: queue::Sessions,
    selected: Option<BotId>,
    // A creation receipt can precede the shared Room directory.
    opening_room: Option<ChatId>,
    roster: BotsRoster,
    active: Option<ChatId>,
    origin: Option<ChatId>,
    visits: HashMap<ChatId, Visit>,
    visit: u64,
    queue: Option<Box<QueueView>>,
    pill: QueueHost,
    outbox: VecDeque<(Scope, Forward)>,
    outgoing: Option<WindowRequest>,
    panel: library::Surface,
    section: Option<Section>,
    menu: Option<Menu>,
    list_tip: koru_ui::Tooltip,
    focus: Focus,
    room_chip: bool,
    focused: bool,
    maximized: bool,
    viewport: (f32, f32),
    list: Rect,
    body: Rect,
    pointer: (f32, f32),
    capture: Option<Focus>,
    engine: TextEngine,
    cache: el::TextCache,
    chrome: Option<(el::El, el::Frame)>,
    window: koru_workspace_host::accessibility::WindowSlot,
    slot: koru_workspace_host::accessibility::ViewSlot,
    deadline: Option<Instant>,
    voice: voice::Voice,
    picker: Option<(ChatId, koru_ai_ui::ComputerPickerKind)>,
    imports: HashMap<uuid::Uuid, ChatId>,
}

impl Chats {
    pub(crate) fn attach_item(&mut self, id: uuid::Uuid) {
        if let Some(scope) = self.scope {
            let bot = BotId::from_uuid(id);
            self.item = Some((scope, bot));
            self.item_ready = true;
            self.selected = Some(bot);
        }
    }
    pub(crate) fn compact(scope: Scope) -> Self {
        let mut view = Self::new(Open {
            scope,
            selected: None,
        });
        view.compact = true;
        view.set_viewport(400., 614.);
        view
    }
    pub(crate) fn new(open: Open) -> Self {
        let mut view = Self {
            scope: None,
            compact: false,
            item: None,
            profile_item: false,
            workspace_names_revision: 0,
            awaiting_item: None,
            item_ready: false,
            in_queue: false,
            lane: None,
            compact_focus: None,
            compact_command: None,
            pop_out: None,
            owner: open.scope.owner,
            account: None,
            parked: HashMap::new(),
            sessions: Default::default(),
            selected: None,
            opening_room: None,
            roster: BotsRoster::default(),
            active: None,
            origin: None,
            visits: HashMap::new(),
            visit: 0,
            queue: None,
            pill: QueueHost::default(),
            outbox: VecDeque::new(),
            outgoing: None,
            panel: library::Surface::default(),
            section: None,
            menu: None,
            list_tip: Default::default(),
            focus: Focus::List,
            room_chip: false,
            focused: false,
            maximized: false,
            viewport: (1280., 760.),
            list: Rect::new(0., 0., 0., 0.),
            body: Rect::new(0., 0., 0., 0.),
            pointer: (-1., -1.),
            capture: None,
            engine: TextEngine::new(),
            deadline: None,
            voice: Default::default(),
            picker: None,
            imports: HashMap::new(),
            cache: Default::default(),
            chrome: None,
            window: koru_workspace_host::accessibility::WindowSlot::from_raw(0),
            slot: koru_workspace_host::accessibility::ViewSlot::from_raw(0),
        };
        view.bind(Some(open.scope));
        view.selected = open.selected;
        view
    }

    fn bind(&mut self, scope: Option<Scope>) -> bool {
        if self.scope == scope {
            return false;
        }
        self.cancel_recording();
        self.picker = None;
        // Settle pending draft chips as retryable in their original scope.
        // A receipt that arrives after this point cannot enter a new scope.
        for (op, id) in self.imports.drain() {
            if let Some(view) = self.visits.get_mut(&id).and_then(Visit::conversation_mut) {
                view.workspace_file_imported(op, Err("workspace_changed".into()));
            }
        }
        self.leave();
        // Park only deactivated visits with an unsent composer. A switch
        // never carries the active selection, an open menu or a reader.
        if let Some(previous) = self.scope {
            let mut drafts = std::mem::take(&mut self.visits);
            drafts.retain(|_, view| view.conversation().is_some_and(|c| c.has_unsent_draft()));
            if !drafts.is_empty() {
                self.parked.insert(previous, drafts);
            }
        }
        self.visits = scope
            .and_then(|s| self.parked.remove(&s))
            .unwrap_or_default();
        let pending = self.voice.consent.is_some();
        self.voice = Default::default();
        if pending {
            self.voice
                .pending
                .push_back(koru_workspace_host::PaneRequest::VoiceConsent(false));
        }
        self.in_queue = false;
        self.lane = None;
        self.compact_focus = None;
        self.compact_command = None;
        self.pop_out = None;
        self.origin = None;
        self.active = None;
        self.selected = self
            .item
            .filter(|(home, _)| Some(*home) == scope)
            .map(|(_, bot)| bot);
        self.opening_room = None;
        self.outbox.clear();
        self.scope = scope;
        self.item_ready = false;
        self.focus = Focus::List;
        self.pill = QueueHost::default();
        self.roster = BotsRoster::default();
        self.roster.set_scope(scope);
        self.roster.set_lang(crate::format::lang());
        self.roster.set_shown(scope.is_some());
        self.queue = scope.map(|scope| {
            Box::new(QueueView::new(
                scope,
                self.sessions.clone(),
                queue::Open::default(),
            ))
        });
        self.deadline = scope.map(|_| Instant::now());
        self.layout();
        true
    }

    fn body_view(&self) -> Option<&dyn View> {
        match self.active {
            Some(chat) => Some(self.visits.get(&chat)?.body()),
            None if self.compact && !self.in_queue => None,
            None => Some(self.queue.as_deref()?),
        }
    }
    fn body_view_mut(&mut self) -> Option<&mut dyn View> {
        match self.active {
            Some(chat) => Some(self.visits.get_mut(&chat)?.body_mut()),
            None if self.compact && !self.in_queue => None,
            None => Some(self.queue.as_deref_mut()?),
        }
    }

    fn leave(&mut self) {
        self.list_tip.clear();
        self.menu = None;
        self.capture = None;
        self.visit = self.visit.wrapping_add(1);
        self.compact_focus = None;
        self.set_section(None);
        match self.active.and_then(|id| self.visits.get_mut(&id)) {
            Some(Visit::Bot(view)) => {
                view.sync_scope(None);
                view.hidden();
                view.release_conversation();
            }
            Some(Visit::Room(view, _)) => {
                view.deactivate();
            }
            Some(Visit::Small(v)) => {
                v.view.visibility(self.scope, false);
                v.view.surface_mut().deactivate();
            }
            None => {}
        }
    }

    fn open(&mut self, row: RosterBot, chat: ChatId) -> bool {
        let Some(scope) = self.scope else {
            return false;
        };
        if self
            .roster
            .rooms()
            .iter()
            .any(|r| r.thread == chat.as_uuid())
        {
            return self.open_room(chat);
        }
        // Keep an opened assignment's source even if a filtered row on
        // page two is absent from the new visit's first page.
        use crate::bots::view::assignment::Header;
        let workspace = scope.workspace.as_uuid();
        let header = if self.active.is_none() {
            self.queue
                .as_ref()
                .and_then(|q| q.directory_row(chat.as_uuid()))
                .and_then(|r| Header::from_thread(r, workspace))
        } else {
            self.active_bot()
                .and_then(|v| v.thread_list().activity.get(&chat))
                .and_then(|r| Header::from_thread(r, workspace))
        };
        if self.compact {
            let source = self
                .lane
                .as_mut()
                .filter(|v| v.bot() == Some(row.id))
                .and_then(|v| v.thread_list().activity.get(&chat))
                .and_then(|r| Header::from_thread(r, workspace))
                .or(header);
            return self.open_small(row, chat, false, source);
        }
        let visit = self
            .visits
            .entry(chat)
            .or_insert_with(|| Visit::Bot(Box::new(BotView::opened_on(&row, chat, None))));
        if let Visit::Bot(view) = visit {
            view.set_assignment_header(header);
        }
        self.select_chat(chat)
    }
    fn select_chat(&mut self, chat: ChatId) -> bool {
        self.selected = None;
        self.opening_room = None;
        if self.active != Some(chat) {
            self.leave();
            self.active = Some(chat);
            self.in_queue = false;
            if let Some(queue) = self.queue.as_mut() {
                queue.visibility(self.scope, false);
            }
            self.sync_selection();
            self.layout();
        }
        if let Some(Visit::Small(v)) = self.visits.get_mut(&chat) {
            v.view.visibility(self.scope, true);
            v.view.surface_mut().activate();
            v.view.focus_composer();
        }
        if let Some(Visit::Room(view, room)) = self.visits.get_mut(&chat) {
            Self::sync_room_names(view, room);
            view.activate();
        }
        self.focus_on(Focus::Chat);
        true
    }
    fn open_room(&mut self, chat: ChatId) -> bool {
        let Some(room) = self
            .roster
            .rooms()
            .iter()
            .find(|r| r.thread == chat.as_uuid())
        else {
            return false;
        };
        let Some(row) = room
            .bot
            .and_then(|id| self.roster.row(BotId::from_uuid(id)))
        else {
            // Retained Rooms without a live owner use the main history reader.
            return self.forward(Forward::Room(chat));
        };
        if self.compact {
            return self.open_small(row.clone(), chat, true, None);
        }
        let owned = koru_ai_ui::OwnedConversation {
            chat,
            destination: row.home,
            provider: row.provider.clone(),
            offers: crate::bots::view::BOT_OFFERS,
            refusals: crate::bots::view::BOT_REFUSALS,
        };
        self.visits.entry(chat).or_insert_with(|| {
            Visit::Room(
                Box::new(crate::ai_chat_view::AiChatView::owned(owned)),
                Box::new(room.clone()),
            )
        });
        self.select_chat(chat);
        self.refresh_room();
        true
    }
    fn current_room(&self) -> Option<&koru_ai_core::bots::references::RoomThread> {
        let Visit::Room(_, room) = self.visits.get(&self.active?)? else {
            return None;
        };
        Some(room)
    }
    fn sync_room_names(
        view: &mut crate::ai_chat_view::AiChatView,
        room: &koru_ai_core::bots::references::RoomThread,
    ) {
        view.set_mention_names(
            &room
                .room
                .participants
                .iter()
                .filter(|p| !p.deleted)
                .map(|p| (p.bot_id, p.name.clone()))
                .collect(),
        );
    }
    fn refresh_room(&mut self) -> bool {
        let Some(id) = self.active else { return false };
        let Some(Visit::Room(view, current)) = self.visits.get_mut(&id) else {
            return false;
        };
        let Some(room) = self
            .roster
            .rooms()
            .iter()
            .find(|r| r.thread == id.as_uuid())
        else {
            return false;
        };
        if **current == *room {
            return false;
        }
        **current = room.clone();
        Self::sync_room_names(view, room);
        view.dictation_surface_mut().refresh_room();
        self.layout();
        true
    }
    fn find_chat(&mut self) -> bool {
        if let Some(bot) = self.active_bot() {
            return bot.find_in_chat();
        }
        self.active_chat().is_some_and(|s| s.open_find())
    }
    fn show_queue(&mut self, open: queue::Open) -> bool {
        self.opening_room = None;
        let Some(scope) = self.scope else {
            return false;
        };
        self.selected = None;
        if self.compact {
            self.in_queue = true;
        }
        if self.active.is_some() || self.compact {
            self.leave();
            self.origin = self.active.take();
            self.sync_selection();
            self.layout();
        }
        if let Some(queue) = self.queue.as_mut() {
            queue.open(scope, open);
            queue.visibility(Some(scope), true);
        }
        self.focus_on(Focus::Chat);
        true
    }

    fn sync_selection(&mut self) -> bool {
        let chat = self.active;
        // The roster consumes the exact Room thread as the pin under Unread.
        // No participant is selected as the current Bot for a Room.
        let bot = self
            .active_bot()
            .and_then(|b| b.bot())
            .or_else(|| self.current_room()?.bot.map(BotId::from_uuid));
        let bot = bot.or_else(|| self.small().map(|v| v.bot.id));
        let selected = bot.zip(chat).or_else(|| {
            let lane = self.lane.as_ref().filter(|_| self.on_list())?;
            Some((lane.bot()?, lane.chat_id()))
        });
        self.roster.set_current_conversation(selected)
    }
    fn forward(&mut self, value: Forward) -> bool {
        let Some(scope) = self.scope else {
            return false;
        };
        self.outbox.push_back((scope, value));
        true
    }
    fn page(&mut self, document: uuid::Uuid) -> bool {
        self.handle_chat_request(ChatRequest::Page(koru_editor::trigger::DocumentTarget {
            document: koru_core::DocumentId::from_uuid(document),
            node: None,
        }))
    }
    fn queue_request(&mut self) -> bool {
        if self.small().is_some() {
            return self.small_requests();
        }
        if let Some(id) = self.active_chat().and_then(|chat| chat.queue_bot()) {
            let pill = self.pill.pill(id.as_uuid());
            let chat = self.active_chat().unwrap();
            let changed = chat.set_queue_pill(Some(pill));
            if let Some(request) = chat.take_queue_request() {
                return self.show_queue(queue::Open::pill(id.as_uuid(), request));
            }
            return changed;
        }
        if self.active.is_some() {
            return false;
        }
        let target = self.queue.as_mut().and_then(|v| v.take_target());
        self.queue_target(target)
    }
    fn queue_target(&mut self, target: Option<queue::Target>) -> bool {
        match target {
            Some(queue::Target::Return) => {
                if let Some(id) = self.origin.take().filter(|id| self.visits.contains_key(id)) {
                    self.select_chat(id);
                } else if self.compact {
                    self.back_to_list();
                } else {
                    self.focus_on(Focus::List);
                }
                true
            }
            Some(queue::Target::Room(chat)) => {
                self.open_room(chat) || self.forward(Forward::Room(chat))
            }
            Some(queue::Target::Thread(row, chat)) => self.open(row, chat),
            Some(queue::Target::Metrics(id)) => {
                self.handle_chat_request(ChatRequest::Metrics(ScheduleId::from_uuid(id)))
            }
            Some(queue::Target::Edit(bot, id, name)) => {
                self.handle_chat_request(ChatRequest::Note {
                    bot,
                    source: NoteSource::Instructions(ScheduleId::from_uuid(id)),
                    name,
                })
            }
            Some(queue::Target::Document(id)) => self.page(id),
            None => false,
        }
    }

    fn thread_requests(&mut self) -> bool {
        use roster::threads::Request;
        let view = if self.on_list() {
            let Some(view) = self.lane.as_mut() else {
                return false;
            };
            view
        } else if let Some(Visit::Bot(view)) =
            self.active.and_then(|chat| self.visits.get_mut(&chat))
        {
            view
        } else {
            return false;
        };
        let (mut changed, request) = self.roster.sync_threads(view);
        if self.compact
            && let Some(OpenRequest::Conversation(target)) = view.take_open_request()
        {
            return self
                .roster
                .row(target.bot)
                .cloned()
                .is_some_and(|row| self.open(row, target.chat));
        }
        use crate::bots::view::assignment;
        let chat = view.chat_id();
        if !view.ranked_threads() || self.roster.writes_blocked() {
            changed |= view.set_assignment_header(None);
        } else if let Some(activity) = view.thread_list().activity.get(&chat) {
            let header = self
                .scope
                .and_then(|s| assignment::Header::from_thread(activity, s.workspace.as_uuid()));
            changed |= view.set_assignment_header(header);
        }
        if let Some(assignment::Request::Open(source)) = view.take_assignment_request()
            && self
                .scope
                .is_some_and(|s| s.workspace.as_uuid() == source.workspace.as_uuid())
        {
            return self.handle_chat_request(ChatRequest::Page(
                koru_editor::trigger::DocumentTarget {
                    document: source.document,
                    node: Some(source.node),
                },
            ));
        }
        let title = if let Some(Request::Trash(chat)) = request.as_ref() {
            view.thread_list().title_of(*chat)
        } else {
            None
        };
        let row = request
            .as_ref()
            .and_then(|_| view.bot())
            .and_then(|id| self.roster.row(id))
            .cloned();
        if self.section == Some(Section::Threads) && view.ranked_threads() {
            self.set_section(Some(Section::Routines));
            self.layout();
            changed = true;
        }
        changed
            | match request {
                Some(Request::Open(chat)) => row.is_some_and(|row| self.open(row, chat)),
                Some(Request::Tab(chat)) => {
                    row.is_some_and(|row| self.forward(Forward::Chat(row, chat)))
                }
                Some(Request::Trash(chat)) => row
                    .zip(title)
                    .is_some_and(|(row, title)| self.forward(Forward::Trash(row, chat, title))),
                Some(Request::Origin(target)) => {
                    self.handle_chat_request(ChatRequest::Page(target))
                }
                Some(Request::Room(chat)) => {
                    self.open_room(chat) || self.forward(Forward::Room(chat))
                }
                None => false,
            }
    }

    fn requests(&mut self) -> bool {
        if self.voice.consent.is_some() || self.roster.room_form().is_some() {
            return false;
        }
        if self.voice_request() {
            return true;
        }
        if let Some(step) = self.active_chat().and_then(|s| s.take_wants_chat_step()) {
            let items: Vec<_> = self
                .roster
                .keyboard_stops()
                .into_iter()
                .filter_map(|key| {
                    let el::Object::Model(id) = key.object else {
                        return None;
                    };
                    let uuid = uuid::Uuid::from_u128(id);
                    if key == roster::inbox::room_key(uuid) {
                        return Some(ChatId::from_uuid(uuid));
                    }
                    let bot = BotId::from_uuid(uuid);
                    if key != roster::row_key(bot) {
                        return None;
                    }
                    self.roster.row(bot).map(|row| row.main_chat)
                })
                .collect();
            if let Some(at) = items.iter().position(|&id| Some(id) == self.active)
                && let Some(id) = match step {
                    koru_chats_ui::ChatStep::Next => items.get(at + 1),
                    koru_chats_ui::ChatStep::Previous => {
                        at.checked_sub(1).and_then(|i| items.get(i))
                    }
                }
                .copied()
            {
                if let Some(row) = self.roster.bot_for_chat(id).cloned() {
                    return self.open(row, id);
                }
                return self.open_room(id);
            }
        }
        if let Some(row) = self.roster.take_wants_open() {
            let id = row.main_chat;
            return self.open(row, id);
        }
        if self.roster.take_queue() {
            return self.show_queue(Default::default());
        }
        if let Some(chat) = self.roster.take_room() {
            self.selected = None;
            self.opening_room = Some(chat);
        }
        if self.roster.writes_blocked() {
            self.opening_room = None;
        }
        if let Some(chat) = self.opening_room
            && self.open_room(chat)
        {
            self.opening_room = None;
            return true;
        }
        if self.roster.take_wants_create() {
            return self.forward(Forward::Create);
        }
        if let Some((id, name)) = self.roster.take_abandon_ask() {
            return self.forward(Forward::Abandon(id, name));
        }
        if self.roster.take_team_pause_ask() {
            return self.forward(Forward::Pause);
        }
        if let Some(page) = self.roster.take_open_page() {
            return self.page(page.document.as_uuid());
        }
        if self.menu_requests() {
            return true;
        }
        if self.thread_requests() {
            return true;
        }
        if self.active_bot().is_some_and(BotView::take_chat_context) {
            self.set_section(self.section.is_none().then_some(Section::Threads));
            self.layout();
            return true;
        }
        if let Some(request) = self.active_bot().and_then(ChatRequest::take_restore_memory) {
            return self.handle_chat_request(request);
        }
        if let Some((seed, bot)) = self
            .active_bot()
            .and_then(|v| v.take_routine_timing_request().zip(v.bot()))
            && let Some(row) = self.roster.row(bot).cloned()
        {
            return self.forward(Forward::Timing(row, seed));
        }
        if let Some(((schedule, name), bot)) = self
            .active_bot()
            .and_then(|v| v.take_routine_delete_request().zip(v.bot()))
            && let Some(row) = self.roster.row(bot).cloned()
        {
            return self.forward(Forward::Delete(row, schedule, name));
        }
        if let Some(bot) = self
            .active_bot()
            .and_then(|v| v.take_routine_create_request().then(|| v.bot()).flatten())
            && let Some(row) = self.roster.row(bot).cloned()
        {
            return self.forward(Forward::Routine(row));
        }
        self.open_routine_notes();
        self.queue_request()
            || self.open_chat_target()
            || self.open_pending_ai_document()
            || self.open_pending_ai_attachment()
            || self.open_pending_forward()
            || self.open_pending_bot_role()
            || self.open_pending_bot_providers()
            || self.open_pending_terminal()
            || self.open_pending_routine_edit()
            || self.open_chat_settings()
    }

    fn tick(&mut self, ws: &mut WorkspaceDoc, now: Instant) -> bool {
        let Some(scope) = self.scope else {
            return false;
        };
        self.roster.set_lang(crate::format::lang());
        self.roster.start(crate::search::gateway_root());
        let mut changed = self.roster.maintain();
        if changed && self.focused && self.focus == Focus::List && self.roster.focus().is_none() {
            self.roster.focus_first();
        }
        if let Some(row) = self.selected.and_then(|b| self.roster.row(b)).cloned() {
            let id = row.main_chat;
            changed |= self.open(row, id);
        }
        if let Some(chat) = self.active
            && let Some(Visit::Bot(view)) = self.visits.get_mut(&chat)
        {
            changed |= view.sync_scope(Some(scope));
            changed |= view.know_mention_roster(self.roster.bots());
        }
        if self.on_list()
            && let Some(lane) = self.lane.as_mut()
        {
            if lane
                .bot()
                .and_then(|id| self.roster.row(id))
                .is_some_and(|r| self.roster.visible_bot(r))
                && !self.roster.writes_blocked()
            {
                changed |= lane.directory_pass(crate::search::gateway_root());
            } else {
                self.lane = None;
                changed |= self.sync_selection();
            }
        }
        if changed {
            changed |= self.refresh_room();
        }
        if let Some(queue) = self.queue.as_mut() {
            changed |= queue.visibility(
                Some(scope),
                self.active.is_none() && (!self.compact || self.in_queue),
            );
        }
        changed |= self.pill.poll(
            self.scope.filter(|_| self.active.is_some()),
            crate::bots_hub::Interest::List,
        );
        if let Some(body) = self.body_view_mut() {
            changed |= body.maintain(ws, now)
        }
        // A newly loaded conversation can first become eligible for its
        // waiting pill here, even if the hub snapshot has not changed.
        if self.compact && changed {
            self.refresh_small();
        }
        changed |= self.requests();
        changed |= self.sync_selection();
        changed |= super::chat_status::for_peer(
            &mut self.roster,
            self.active,
            self.active
                .and_then(|id| self.visits.get(&id))
                .filter(|v| v.conversation_visible())
                .and_then(Visit::conversation),
        );
        changed |= self.sync_panel();
        self.deadline = Some(now + Duration::from_millis(400));
        changed
    }
}

impl ChatHost for Chats {
    fn active_bot(&mut self) -> Option<&mut BotView> {
        let Visit::Bot(view) = self.visits.get_mut(&self.active?)? else {
            return None;
        };
        Some(view)
    }
    fn active_chat(&mut self) -> Option<&mut koru_ai_ui::ChatSurface> {
        let view = self.visits.get_mut(&self.active?)?;
        if let Visit::Small(v) = view {
            return v.view.active_chat();
        }
        view.conversation_mut()
    }
    fn handle_chat_request(&mut self, request: ChatRequest) -> bool {
        if let ChatRequest::Bot(target) = &request {
            let (bot, chat) = match target {
                OpenRequest::Conversation(t) if t.result.is_none() => (t.bot, Some(t.chat)),
                OpenRequest::Bot { bot } => (*bot, None),
                _ => return self.forward(Forward::Request(request)),
            };
            if let Some(row) = self.roster.row(bot).cloned() {
                let chat = chat.unwrap_or(row.main_chat);
                return self.open(row, chat);
            }
        }
        self.forward(Forward::Request(request))
    }
}
