// SPDX-License-Identifier: MPL-2.0
//! One column in the companion. List and queue keep their existing owners.
//! The conversation and its addressed card share the 3.4 shell.
use super::*;
use crate::bots::queue::small::{Request, SmallChatView};
use koru_ai_ui::small_chat::{Control, Header, Host};
use koru_draw::{
    icons,
    theme::{Ink, Metric, Space, roles},
};
use koru_ui::icon_button::{self, Metrics, State, Tone};
use koru_workspace_host::FloatCommand;
use vello::{Scene, kurbo::Affine};
use winit::keyboard::{Key, ModifiersState, NamedKey};

const BUTTON: Metric = Metric::new("Compact chat action", 32.);
pub(super) const HEIGHT: Metric = Metric::new("Compact chat heading", 52.);
pub(super) struct Conversation {
    pub view: SmallChatView,
    pub bot: RosterBot,
    pub room: bool,
    room_revision: Option<u64>,
    origin: Option<crate::bots::view::assignment::Header>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Button {
    Back,
    Create,
    Open,
    Dock,
    Close,
}

impl Button {
    pub fn part(self) -> &'static str {
        match self {
            Self::Back => "back",
            Self::Open => "open",
            Self::Create => "create",
            Self::Dock => "dock",
            Self::Close => "close",
        }
    }
    pub fn label(self, queue: bool) -> Words {
        match self {
            Self::Back => Words::Back,
            Self::Open if queue => Words::InboxOpenMain,
            Self::Open => Words::ChatsOpenWindow,
            Self::Create => Words::BotsCreate,
            Self::Dock => Words::FloatChatDock,
            Self::Close => Words::ViewerClose,
        }
    }
    fn glyph(self, rtl: bool) -> char {
        match self {
            Self::Back if rtl => icons::CARET_RIGHT,
            Self::Back => icons::CARET_LEFT,
            Self::Open => icons::POP_OUT,
            Self::Create => icons::PLUS,
            Self::Dock => icons::WINDOW_RESTORE,
            Self::Close => icons::WINDOW_CLOSE,
        }
    }
    fn key(self) -> el::Key {
        el::Key::surface("compact-chat", self.part())
    }
}

impl Chats {
    pub(super) fn small(&self) -> Option<&Conversation> {
        let Visit::Small(s) = self.visits.get(&self.active?)? else {
            return None;
        };
        Some(s)
    }
    pub(super) fn small_mut(&mut self) -> Option<&mut Conversation> {
        let Visit::Small(s) = self.visits.get_mut(&self.active?)? else {
            return None;
        };
        Some(s)
    }
    pub(super) fn on_list(&self) -> bool {
        self.compact && self.active.is_none() && !self.in_queue
    }
    pub(super) fn compact_title(&self) -> Words {
        if self.in_queue {
            Words::QueueAllThreads
        } else {
            Words::ChatsTitle
        }
    }

    fn identity(&self, bot: &RosterBot, id: ChatId, room: bool) -> Header {
        let lang = crate::format::lang();
        let (title, status, ink) = if room {
            let r = self
                .roster
                .rooms()
                .iter()
                .find(|r| r.thread == id.as_uuid());
            let name = r
                .map(|r| r.title.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(t(lang, Words::QueueRoom));
            let mut members = vec![t(lang, Words::QueueRoom).to_string()];
            if let Some(r) = r {
                for p in r.room.participants.iter().filter(|p| !p.deleted) {
                    members.push(if Some(p.bot_id) == r.room.lead_bot {
                        format!("{} ({})", p.name, t(lang, Words::RoomPaneLead))
                    } else {
                        p.name.clone()
                    });
                }
            }
            (name.into(), members.join(" · "), Ink::Secondary)
        } else {
            let pill = self.pill.pill(bot.id.as_uuid());
            let active = self.roster.activity_of(bot.id);
            let (status, ink) = if pill.count > 0 {
                (t(lang, Words::ChatsStatusNeedsYou), Ink::Accent)
            } else if bot.paused {
                (t(lang, Words::BotsPaused), Ink::Hint)
            } else if active.get(&id) == Some(&koru_chats_ui::ChatStatus::Working) {
                (t(lang, Words::ChatsStatusWorking), Ink::Success)
            } else {
                ("", Ink::Secondary)
            };
            (
                self.roster.known_title(id).unwrap_or(&bot.name).to_owned(),
                status.into(),
                ink,
            )
        };
        Header {
            host: Host::Desktop {
                can_float: !room && self.roster.float_action(bot.id) == Some(Words::SmallChatFloat),
            },
            title,
            bot: bot.display_name(lang),
            avatar: bot.avatar,
            status,
            ink,
        }
    }

    pub(super) fn open_small(
        &mut self,
        bot: RosterBot,
        chat: ChatId,
        room: bool,
        origin: Option<crate::bots::view::assignment::Header>,
    ) -> bool {
        let Some(scope) = self.scope else {
            return false;
        };
        if room || self.lane.as_ref().is_some_and(|v| v.bot() != Some(bot.id)) {
            self.lane = None;
        }
        if let Some(lane) = self.lane.as_mut() {
            lane.release_conversation();
        }
        if !self.visits.contains_key(&chat) {
            let owned = koru_ai_ui::OwnedConversation {
                chat,
                destination: bot.home,
                provider: bot.provider.clone(),
                offers: crate::bots::view::BOT_OFFERS,
                refusals: crate::bots::view::BOT_REFUSALS,
            };
            let surface = crate::ai_chat_view::AiChatView::owned(owned).into_surface();
            let view = SmallChatView::new(
                self.identity(&bot, chat, room),
                surface,
                scope,
                self.sessions.clone(),
            );
            self.visits.insert(
                chat,
                Visit::Small(Box::new(Conversation {
                    view,
                    bot,
                    room,
                    room_revision: None,
                    origin: None,
                })),
            );
        }
        if let Some(Visit::Small(v)) = self.visits.get_mut(&chat) {
            v.origin = origin;
        }
        self.select_chat(chat);
        self.refresh_small();
        true
    }
    pub(super) fn refresh_small(&mut self) {
        let Some(chat) = self.active else { return };
        let Some(s) = self.small() else { return };
        let bot = self.roster.row(s.bot.id).unwrap_or(&s.bot).clone();
        let mut header = self.identity(&bot, chat, s.room);
        if let Some(origin) = &s.origin
            && !self.roster.writes_blocked()
        {
            let label = format!(
                "{} · {}",
                t(crate::format::lang(), Words::AssignmentOriginOpen),
                origin.title
            );
            if origin.source.is_some() {
                header.host = Host::Page {
                    output: Some(label),
                };
            } else {
                header.status = origin.title.to_string();
            }
        }
        let pill = (!s.room).then(|| self.pill.pill(bot.id.as_uuid()));
        let room = self
            .roster
            .rooms()
            .iter()
            .find(|r| r.thread == chat.as_uuid());
        let revision = room.map(|r| r.revision);
        let names = room.map(|r| {
            r.room
                .participants
                .iter()
                .filter(|p| !p.deleted)
                .map(|p| (p.bot_id, p.name.clone()))
                .collect()
        });
        if let Some(s) = self.small_mut() {
            s.bot = bot;
            s.view.update(header, pill);
            if let Some(names) = names {
                s.view.surface_mut().set_mention_names(&names);
                if s.room_revision != revision {
                    if s.room_revision.is_some() {
                        s.view.surface_mut().refresh_room();
                    }
                    s.room_revision = revision;
                }
            }
        }
    }
    pub(super) fn small_requests(&mut self) -> bool {
        let Some(id) = self.active else { return false };
        let Some(s) = self.small_mut() else {
            return false;
        };
        match s.view.take_request() {
            Some(Request::Header(Control::Back)) => self.back_to_list(),
            Some(Request::Header(Control::Close)) => self.close_compact(),
            Some(Request::Header(Control::Open)) => {
                let destination = if s.room {
                    Forward::Room(id)
                } else {
                    Forward::Chat(s.bot.clone(), id)
                };
                self.forward(destination)
            }
            Some(Request::Header(Control::Output)) => {
                let Some(source) = s.origin.as_ref().and_then(|h| h.source.clone()) else {
                    return false;
                };
                if self.roster.writes_blocked()
                    || self
                        .scope
                        .is_none_or(|s| s.workspace.as_uuid() != source.workspace.as_uuid())
                {
                    return false;
                }
                self.handle_chat_request(ChatRequest::Page(koru_editor::trigger::DocumentTarget {
                    document: source.document,
                    node: Some(source.node),
                }))
            }
            Some(Request::Header(Control::Float)) => {
                let bot = s.bot.id;
                !s.room && self.roster.request_float(bot, Words::SmallChatFloat, None)
            }
            None => false,
            Some(Request::Queue(request)) => self.queue_target(Some(request)),
            Some(Request::Chat(request)) => self.handle_chat_request(request),
        }
    }
    pub(super) fn back_to_list(&mut self) -> bool {
        if self.lane.is_none()
            && let Some(s) = self.small().filter(|s| !s.room)
        {
            self.lane = Some(Box::new(BotView::opened_on(&s.bot, s.bot.main_chat, None)));
        }
        self.leave();
        self.active = None;
        self.origin = None;
        self.in_queue = false;
        if let Some(q) = self.queue.as_mut() {
            q.visibility(self.scope, false);
        }
        self.sync_selection();
        self.layout();
        self.focus_on(Focus::List);
        true
    }
    pub(super) fn close_compact(&mut self) -> bool {
        self.compact_command = Some(FloatCommand::CloseCompanion);
        true
    }
    pub(super) fn compact_label(&self, b: Button) -> Words {
        if b == Button::Dock && self.item.is_some() {
            Words::FloatBotBack
        } else {
            b.label(self.in_queue)
        }
    }
    pub(super) fn buttons(&self) -> &'static [Button] {
        if !self.compact || self.active.is_some() {
            return &[];
        }
        if self.in_queue {
            &[Button::Back, Button::Open, Button::Dock, Button::Close]
        } else {
            &[Button::Create, Button::Open, Button::Dock, Button::Close]
        }
    }
    pub(super) fn button_bounds(&self, b: Button) -> Option<Rect> {
        self.chrome.as_ref()?.1.node(b.key()).map(|n| n.rect)
    }
    pub(super) fn compact_shell(&self) -> el::El {
        let mut frame = el::col("Floating chat");
        if self.active.is_none() {
            let l = crate::format::lang();
            let mut parts = vec![];
            for &b in self.buttons() {
                if b != Button::Back && parts.len() == usize::from(self.in_queue) {
                    let label = t(l, self.voice.notice.map_or(self.compact_title(), |v| v.0));
                    parts.push(
                        el::text(label)
                            .role(roles::UI)
                            .fill()
                            .truncate()
                            .id(el::Key::surface("compact-chat", "heading"))
                            .semantics(el::Role::Heading)
                            .name_text(label),
                    );
                }
                parts.push(
                    el::row("Compact action")
                        .id(b.key())
                        .w(BUTTON)
                        .h(BUTTON)
                        .focusable()
                        .hit()
                        .semantics(el::Role::Button)
                        .name_text(t(l, self.compact_label(b)))
                        .action(el::Action::Click),
                );
            }
            if l.is_rtl() {
                parts.reverse();
            }
            frame = frame.child(
                el::row("Compact toolbar")
                    .h(HEIGHT)
                    .pad_x(Space::S2)
                    .gap(Space::S1)
                    .items_center()
                    .children(parts),
            );
        }
        frame.child(
            el::col(if self.on_list() {
                "Chats list"
            } else {
                "Chats content"
            })
            .fill(),
        )
    }
    pub(super) fn draw_buttons(&mut self, scene: &mut Scene, root: Affine) {
        for &b in self.buttons() {
            if let Some(r) = self.button_bounds(b) {
                let _button = koru_draw::inspect::scope(
                    "Compact action",
                    "button",
                    root,
                    koru_draw::scene::rect(r.x, r.y, r.w, r.h),
                    |_| {},
                );
                icon_button::draw_focused(
                    scene,
                    root,
                    &mut self.engine,
                    r,
                    b.glyph(crate::format::lang().is_rtl()),
                    State {
                        hovered: r.contains(self.pointer.0, self.pointer.1),
                        active: false,
                        disabled: false,
                    },
                    Metrics::INLINE,
                    Tone::Default,
                    self.compact_focus == Some(b),
                );
            }
        }
    }
    pub(super) fn compact_action(&mut self, b: Button) -> bool {
        if !self.buttons().contains(&b) {
            return false;
        }
        match b {
            Button::Back => self.back_to_list(),
            Button::Open if self.in_queue => self.forward(Forward::AllThreads),
            Button::Open => {
                self.pop_out = self.scope.map(|scope| Open {
                    scope,
                    selected: None,
                });
                true
            }
            Button::Dock => {
                self.compact_command = Some(FloatCommand::Dock);
                true
            }
            Button::Create => self.forward(Forward::Create),
            Button::Close => self.close_compact(),
        }
    }
    pub(super) fn compact_key(&mut self, key: &Key, mods: ModifiersState) -> bool {
        let controls = self.buttons();
        if controls.is_empty() {
            return false;
        }
        if matches!(key, Key::Named(NamedKey::F6)) {
            self.compact_focus = if self.compact_focus.is_some() {
                None
            } else {
                controls.first().copied()
            };
            return true;
        }
        let Some(b) = self.compact_focus else {
            return false;
        };
        match key {
            Key::Named(NamedKey::Enter | NamedKey::Space) => return self.compact_action(b),
            Key::Named(NamedKey::Tab | NamedKey::ArrowLeft | NamedKey::ArrowRight) => {
                let reverse = if matches!(key, Key::Named(NamedKey::Tab)) {
                    mods.shift_key()
                } else {
                    matches!(key, Key::Named(NamedKey::ArrowLeft)) != crate::format::lang().is_rtl()
                };
                let i = controls.iter().position(|x| *x == b).unwrap_or_default();
                let next = if reverse {
                    i.checked_sub(1)
                } else {
                    Some(i + 1)
                };
                self.compact_focus = next.and_then(|at| controls.get(at).copied());
            }
            Key::Named(NamedKey::Escape) => self.compact_focus = None,
            _ => {}
        }
        true
    }
}
