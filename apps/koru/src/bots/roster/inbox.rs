// SPDX-License-Identifier: MPL-2.0
//! Projection of the Hub snapshot. Selection, search and visibility are local
//! to this window. Neither looking at a chat nor filtering touches a card.
use super::*;
use koru_ai_core::{ChatId, bots::references::RoomThread};
use koru_chats_ui::inbox::{ChatRow, Filters, Kind, RoomAvatar, Visibility};
use koru_draw::{el::leaf, theme::Metric};
use koru_ui::{
    el_leaves::TextInputLeaf,
    text_input::{InputStyle, TextInput},
};
use std::{collections::HashSet, rc::Rc};
use uuid::Uuid;
use winit::keyboard::{Key as Input, ModifiersState, NamedKey};

pub(crate) const SEARCH: Key = Key::surface(SURFACE, "search-chats");
pub(crate) const FIELD: Key = Key::surface(SURFACE, "search-field");
pub(crate) const ALL: Key = Key::surface(SURFACE, "all-chats");
pub(crate) const BOTS: Key = Key::surface(SURFACE, "bot-chats");
pub(crate) const ROOMS: Key = Key::surface(SURFACE, "rooms");
pub(crate) const UNREAD: Key = Key::surface(SURFACE, "only-unread");
pub(crate) const SHOW: Key = Key::surface(SURFACE, "show-all-chats");
pub(crate) const INFO: Key = Key::surface(SURFACE, "hidden-chats");
pub(crate) const NEW_ROOM: Key = Key::surface(SURFACE, "new-room");
pub(crate) const PARTS: [Key; 9] = [
    ALL, BOTS, ROOMS, SEARCH, UNREAD, FIELD, SHOW, INFO, NEW_ROOM,
];
pub(crate) const ROOM_PART: &str = "room-chat";
pub(super) fn thread_number(l: koru_i18n::Lang, n: u64) -> String {
    koru_i18n::time::LocaleFormat::for_system(Some(l.tag()), None)
        .whole_number_input(n.min(u32::MAX as u64) as u32)
}
pub(crate) fn room_key(id: Uuid) -> Key {
    Key::model(id.as_u128(), ROOM_PART)
}

#[derive(Default)]
pub(super) struct Inbox {
    pub filters: Filters,
    pub rail: Cell<bool>,
    pub input: Option<Rc<RefCell<TextInput>>>,
    pub open: Option<ChatId>,
    pub unread: HashSet<ChatId>,
    pub observe_replies: bool,
    pub request: Option<ChatId>,
    pub form: Option<Box<new_room::RoomForm>>,
    pub created: Option<ChatId>,
    pub menu: Option<(ChatId, (f32, f32))>,
}

enum Item<'a> {
    Bot(&'a RosterBot),
    Room(&'a RoomThread),
}
impl Item<'_> {
    fn recent(&self) -> i64 {
        match self {
            Self::Bot(b) => b.summary.as_ref().map_or(0, |s| s.active_at_ms),
            Self::Room(r) => r.updated_at_ms,
        }
    }
}

#[derive(Default)]
struct Selection<'a> {
    items: Vec<Item<'a>>,
    hidden: usize,
}

impl BotsRoster {
    pub(super) fn progress_label(&self) -> Option<String> {
        let n = self.snapshot.as_ref()?.progress.as_ref()?.in_progress;
        (n != 0).then(|| {
            koru_i18n::fill(
                t(self.lang, Words::ThreadProgressCount),
                &[&thread_number(self.lang, n)],
            )
        })
    }
    pub(crate) fn queue_label(&self) -> String {
        let mut label = format!(
            "{} · {}",
            t(self.lang, Words::QueueAllThreads),
            thread_number(self.lang, self.waiting_count().unwrap_or_default())
        );
        if let Some(line) = self.progress_label() {
            label.push_str(" · ");
            label.push_str(&line);
        }
        label
    }
    pub(crate) fn rooms(&self) -> &[RoomThread] {
        self.snapshot.as_ref().map_or(&[], |s| s.rooms.as_slice())
    }

    pub(crate) fn room_replies(&mut self) -> (&[(ChatId, u64)], bool) {
        let observe = std::mem::take(&mut self.inbox.observe_replies);
        let replies = self
            .snapshot
            .as_ref()
            .map_or(&[][..], |s| s.room_replies.as_slice());
        (replies, observe)
    }

    pub(crate) fn set_room_status(
        &mut self,
        open: Option<ChatId>,
        unread: HashSet<ChatId>,
    ) -> bool {
        if self.inbox.open == open && self.inbox.unread == unread {
            return false;
        }
        self.inbox.open = open;
        self.inbox.unread = unread;
        self.keep_focus();
        true
    }

    pub(crate) fn take_room_menu(&mut self) -> Option<(ChatId, (f32, f32))> {
        self.inbox.menu.take()
    }
    // A Room can be in the assignment slot or promoted to a Bot tab.
    // Only unread retains both conversations until their surfaces close.
    fn room_open(&self, id: ChatId) -> bool {
        self.inbox.open == Some(id) || self.navigation.current == Some(id)
    }

    pub(crate) fn visible_room(&self, chat: ChatId) -> bool {
        self.rooms().iter().any(|r| {
            r.thread == chat.as_uuid()
                && self.inbox.filters.visibility(
                    Kind::Rooms,
                    self.room_title(r),
                    self.inbox.unread.contains(&chat),
                    self.room_open(chat),
                ) == Visibility::Shown
        })
    }
    pub(super) fn room_menu(&mut self, key: Key, at: (f32, f32)) -> bool {
        if key.part != ROOM_PART || !self.focus_chat_control(key) {
            return false;
        }
        let koru_draw::el::Object::Model(id) = key.object else {
            return false;
        };
        self.inbox.menu = Some((ChatId::from_uuid(Uuid::from_u128(id)), at));
        true
    }
    pub(crate) fn keyboard_menu(&mut self, area: Rect, top: f32) -> bool {
        let Some(key) = self.focus else {
            return false;
        };
        let Some(r) = self.with_input_frame(area, top, |_, frame| frame.node(key).map(|n| n.rect))
        else {
            return false;
        };
        if self.thread_menu(key) || self.room_menu(key, (r.x, r.y + r.h)) {
            return true;
        }
        if matches!(key.part, ROW_PART | "bot-more") {
            let koru_draw::el::Object::Model(id) = key.object else {
                return false;
            };
            return self.press_key(more_key(BotId::from_uuid(Uuid::from_u128(id))));
        }
        false
    }

    pub(crate) fn take_room(&mut self) -> Option<ChatId> {
        // A creation receipt precedes the next Hub snapshot. Resolve the
        // new thread through the same authorized route as an existing row.
        if let Some(created) = self.inbox.created.take() {
            return Some(created);
        }
        let chat = self.inbox.request.take()?;
        self.visible_room(chat).then_some(chat)
    }

    fn room_title<'a>(&self, r: &'a RoomThread) -> &'a str {
        if r.title.trim().is_empty() {
            t(self.lang, Words::QueueRoom)
        } else {
            &r.title
        }
    }
    fn selection(&self) -> Selection<'_> {
        let mut out = Selection::default();
        let mut add = |item, visibility| match visibility {
            Visibility::Shown => out.items.push(item),
            Visibility::Read => out.hidden += 1,
            Visibility::Excluded => {}
        };
        for b in &self.bots {
            add(
                Item::Bot(b),
                self.inbox.filters.visibility(
                    Kind::Bots,
                    &b.name,
                    self.navigation.unread.contains(&b.id),
                    self.selected == Some(b.id),
                ),
            );
        }
        for r in self.rooms() {
            let chat = ChatId::from_uuid(r.thread);
            add(
                Item::Room(r),
                self.inbox.filters.visibility(
                    Kind::Rooms,
                    self.room_title(r),
                    self.inbox.unread.contains(&chat),
                    self.room_open(chat),
                ),
            );
        }
        if !self.rooms().is_empty() {
            out.items
                .sort_by_key(|item| std::cmp::Reverse(item.recent()));
        }
        out
    }
    pub(crate) fn visible_bot(&self, b: &RosterBot) -> bool {
        self.inbox.filters.visibility(
            Kind::Bots,
            &b.name,
            self.navigation.unread.contains(&b.id),
            self.selected == Some(b.id),
        ) == Visibility::Shown
    }
    pub(crate) fn is_filtered(&self) -> bool {
        let f = &self.inbox.filters;
        f.searching() || f.unread || f.kind != Kind::All
    }
    pub(super) fn chat_stops(&self, stops: &mut Vec<Key>) {
        if self.lane_expanded() {
            stops.extend(self.thread_keys());
            return;
        }
        if self.snapshot.is_some() && !self.inbox.rail.get() {
            stops.extend([ALL, BOTS, ROOMS, SEARCH, UNREAD]);
            if self.inbox.input.is_some() {
                stops.push(FIELD);
            }
            if self.offers_room() {
                stops.push(NEW_ROOM);
            }
        }
        for item in self.selection().items {
            match item {
                Item::Bot(b) if self.inbox.rail.get() => stops.push(row_key(b.id)),
                Item::Bot(b) => {
                    stops.extend([row_key(b.id), more_key(b.id)]);
                    if Some(b.id) == self.selected {
                        stops.extend(self.thread_keys());
                    }
                }
                Item::Room(r) => stops.push(room_key(r.thread)),
            }
        }
        if self.inbox.filters.unread && !self.inbox.rail.get() {
            stops.push(SHOW);
        }
    }

    pub(crate) fn focus_chat_control(&mut self, key: Key) -> bool {
        if !self.keyboard_stops().contains(&key) {
            return false;
        }
        self.focus = Some(key);
        self.reveal_owed = true;
        true
    }

    pub(super) fn press_chat(&mut self, key: Key) -> bool {
        if self.snapshot.is_none() {
            return false;
        }
        if key.part.starts_with("thread-") {
            return self.press_thread(key);
        }
        if self.lane_expanded() {
            return false;
        }
        if key.part == ROOM_PART {
            let Some(room) = self.rooms().iter().find(|r| room_key(r.thread) == key) else {
                return false;
            };
            let chat = ChatId::from_uuid(room.thread);
            if !self.focus_chat_control(key) {
                return false;
            }
            self.inbox.request = Some(chat);
            return true;
        }
        match key {
            NEW_ROOM => return self.begin_room(),
            ALL => self.inbox.filters.kind = Kind::All,
            BOTS => self.inbox.filters.kind = Kind::Bots,
            ROOMS => self.inbox.filters.kind = Kind::Rooms,
            UNREAD => self.inbox.filters.unread = !self.inbox.filters.unread,
            SHOW if self.inbox.filters.unread => self.inbox.filters.unread = false,
            SEARCH => {
                if self.inbox.input.take().is_some() {
                    self.inbox.filters.search("");
                } else {
                    let input = crate::input_engine::with(|e| {
                        TextInput::new(e, koru_draw::theme::role::row())
                    });
                    self.inbox.input = Some(Rc::new(RefCell::new(input)));
                }
            }
            FIELD if self.inbox.input.is_some() => {}
            _ => return false,
        }
        self.focus = Some(match key {
            SHOW => UNREAD,
            SEARCH if self.inbox.input.is_some() => FIELD,
            _ => key,
        });
        self.scroll = 0.;
        self.reveal_owed = true;
        true
    }

    pub(crate) fn search_key(
        &mut self,
        engine: &mut TextEngine,
        key: &Input,
        text: Option<&str>,
        mods: ModifiersState,
    ) -> bool {
        if self.snapshot.is_none() || self.focus.is_none() || self.inbox.rail.get() {
            return false;
        }
        if let Some(answer) = self.thread_key(engine, key, text, mods) {
            return answer;
        }
        if self.inbox.input.is_some() && matches!(key, Input::Named(NamedKey::Escape)) {
            return self.press_chat(SEARCH);
        }
        if self.focus != Some(FIELD) {
            if self.inbox.input.is_some()
                || mods.alt_key()
                || mods.control_key()
                || mods.super_key()
                || !text.is_some_and(|s| s.chars().any(|c| !c.is_whitespace() && !c.is_control()))
            {
                return false;
            }
            self.press_chat(SEARCH);
        }
        if matches!(key, Input::Named(NamedKey::Enter)) {
            let first = self
                .keyboard_stops()
                .into_iter()
                .find(|k| matches!(k.part, ROW_PART | ROOM_PART));
            if let Some(k) = first {
                self.press_key(k);
            }
            return true;
        }
        let Some(input) = &self.inbox.input else {
            return false;
        };
        let mut input = input.borrow_mut();
        if matches!(
            input.key(engine, key, text, mods),
            koru_ui::text_field::Typed::Passed
        ) {
            return false;
        }
        self.inbox.filters.search(input.raw_text());
        self.scroll = 0.;
        true
    }

    pub(crate) fn search_text(&self) -> String {
        self.inbox
            .input
            .as_ref()
            .map(|s| s.borrow().value())
            .unwrap_or_default()
    }

    pub(super) fn filter_control(
        &self,
        key: Key,
        words: Words,
        selected: bool,
        glyph: Option<char>,
    ) -> El {
        let label = t(self.lang, words);
        let mut e = row("Chat filter")
            .id(key)
            .items_center()
            .pad_x(Space::S1)
            .min_h(Metric::new("CHAT_FILTER_MIN", 28.))
            .radius(Radius::L)
            .states(&BOT_ROW_STATES)
            .selected(selected)
            .hit()
            .focusable()
            .action(Action::Click)
            .action(Action::Focus)
            .semantics(Role::Button)
            .name_text(label.to_owned());
        if let Some(g) = glyph {
            e = e.child(icon(g, IconSize::M).decorative().ink(if selected {
                Ink::Accent
            } else {
                Ink::Secondary
            }));
        } else {
            if key != SHOW {
                e = e.fill();
            }
            e = e.child(
                text(label)
                    .role(roles::ROW)
                    .fill()
                    .truncate()
                    .ink(if selected {
                        Ink::Primary
                    } else {
                        Ink::Secondary
                    }),
            );
        }
        e
    }
    pub(super) fn chat_filters(&self) -> Option<El> {
        self.snapshot.as_ref()?;
        let f = &self.inbox.filters;
        let mut controls = vec![
            self.filter_control(ALL, Words::QueueAll, f.kind == Kind::All, None),
            self.filter_control(BOTS, Words::BotsTitle, f.kind == Kind::Bots, None),
            self.filter_control(ROOMS, Words::RoomPaneRooms, f.kind == Kind::Rooms, None),
            self.filter_control(
                SEARCH,
                if self.inbox.input.is_some() {
                    Words::BotsDialogCancel
                } else {
                    Words::InboxSearch
                },
                self.inbox.input.is_some(),
                Some(if self.inbox.input.is_some() {
                    icons::WINDOW_CLOSE
                } else {
                    icons::SEARCH
                }),
            ),
            self.filter_control(
                UNREAD,
                if f.unread {
                    Words::InboxShowAll
                } else {
                    Words::InboxOnlyUnread
                },
                f.unread,
                Some(icons::FADERS),
            ),
        ];
        if self.lang.is_rtl() {
            controls.reverse();
        }
        let mut filters = col("Chat filters").gap(Space::S1).pad_x(Space::S1).child(
            row("Chat scopes")
                .items_center()
                .gap(Space::S0_5)
                .children(controls),
        );
        if let Some(input) = &self.inbox.input {
            let placeholder = t(self.lang, Words::InboxSearch);
            let focused = self.focus == Some(FIELD);
            filters = filters.child(
                leaf(
                    "Chat search",
                    TextInputLeaf {
                        input: input.clone(),
                        style: InputStyle::form(focused),
                        focused,
                        placeholder: placeholder.into(),
                        height: 32.,
                    },
                )
                .semantic()
                .id(FIELD)
                .hit()
                .focusable()
                .action(Action::Focus)
                .action(Action::Click)
                .semantics(Role::TextInput)
                .name_text(placeholder.to_owned()),
            );
        }
        if self.offers_room() {
            let label = t(self.lang, Words::RoomNew);
            let mut parts = vec![
                icon(icons::PLUS, IconSize::M).decorative(),
                text(label).role(roles::ROW).fill().truncate(),
            ];
            if self.lang.is_rtl() {
                parts.reverse();
            }
            filters = filters.child(
                row("New room")
                    .id(NEW_ROOM)
                    .min_h(metrics::NAV_ROW_MIN)
                    .items_center()
                    .gap(Space::S2)
                    .pad_x(Space::S2)
                    .radius(Radius::M)
                    .states(&BOT_ROW_STATES)
                    .hit()
                    .focusable()
                    .action(Action::Focus)
                    .action(Action::Click)
                    .semantics(Role::Button)
                    .name_text(label.to_owned())
                    .children(parts),
            );
        }
        Some(filters)
    }

    pub(super) fn rail_chats(&self) -> Vec<El> {
        self.selection()
            .items
            .into_iter()
            .map(|item| match item {
                Item::Bot(bot) => self.bot_rail_row(bot),
                Item::Room(room) => self.room_row(room, true),
            })
            .collect()
    }
    fn room_row(&self, r: &RoomThread, rail: bool) -> El {
        let id = ChatId::from_uuid(r.thread);
        let name = self.room_title(r);
        let unread = self.inbox.unread.contains(&id);
        let mut preview = r
            .room
            .participants
            .iter()
            .filter(|m| !m.deleted)
            .map(|m| m.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        if preview.is_empty() {
            preview = t(self.lang, Words::QueueRoom).into();
        }
        let avatar = if let Some(faces) = RoomAvatar::new(r, 36) {
            leaf("Room faces", faces).decorative()
        } else {
            icon(icons::CHATS_CIRCLE, IconSize::L)
                .decorative()
                .w(Metric::new("ROOM_FACE", 36.))
                .h(Metric::new("ROOM_FACE", 36.))
        };
        let label = format!(
            "{} · {name} · {preview}{}",
            t(self.lang, Words::QueueRoom),
            if unread {
                format!(" · {}", t(self.lang, Words::ChatsStatusUnread))
            } else {
                String::new()
            }
        );
        if rail {
            use koru_draw::el::spacer;
            return row("Room rail slot")
                .child(spacer())
                .child(
                    row("Room tile")
                        .id(room_key(r.thread))
                        .w(super::super::faces::RAIL_TILE)
                        .h(super::super::faces::RAIL_TILE)
                        .items_center()
                        .states(&BOT_ROW_STATES)
                        .radius(Radius::L)
                        .selected(self.room_open(id))
                        .hit()
                        .focusable()
                        .action(Action::Click)
                        .action(Action::Focus)
                        .semantics(Role::ListItem)
                        .name_text(label)
                        .child(spacer())
                        .child(avatar)
                        .child(spacer()),
                )
                .child(spacer());
        }
        ChatRow {
            kind: Kind::Rooms,
            key: room_key(r.thread),
            name,
            preview,
            label,
            selected: self.room_open(id),
            stale: self.writes_blocked(),
            rtl: self.lang.is_rtl(),
        }
        .element(avatar, unread.then(|| self.unread_mark()))
    }

    pub(super) fn chat_rows(&self) -> Vec<El> {
        let visible = self.selection();
        let mut rows = Vec::new();
        for item in &visible.items {
            match item {
                Item::Bot(b) => {
                    rows.push(self.bot_row(b));
                    if self.selected == Some(b.id) && self.lane_shown() {
                        rows.push(
                            col("Open Bot threads")
                                .pad_x(Space::S2)
                                .gap(Space::S0_5)
                                .children(self.thread_rows()),
                        );
                    }
                }
                Item::Room(r) => rows.push(self.room_row(r, false)),
            }
        }
        if self.inbox.filters.unread {
            let count = koru_i18n::time::LocaleFormat::for_system(Some(self.lang.tag()), None)
                .whole_number_input(visible.hidden.min(u32::MAX as usize) as u32);
            let message = if rows.is_empty() {
                t(self.lang, Words::InboxRead).into()
            } else {
                koru_i18n::fill(
                    t(
                        self.lang,
                        if visible.hidden == 1 {
                            Words::InboxHiddenOne
                        } else {
                            Words::InboxHidden
                        },
                    ),
                    &[&count],
                )
            };
            rows.push(
                Self::sentence("Unread filter summary", INFO, &message)
                    .semantics(Role::Group)
                    .name_text(message),
            );
            rows.push(self.filter_control(SHOW, Words::InboxShowAll, false, None));
        } else if rows.is_empty() && self.is_filtered() {
            let label = t(self.lang, Words::InboxNoMatch);
            rows.push(
                Self::sentence("No matching chats", INFO, label)
                    .semantics(Role::Group)
                    .name_text(label.to_owned()),
            );
        }
        rows
    }
    pub(crate) fn inbox_revision(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.snapshot.is_some().hash(&mut h);
        self.snapshot
            .as_ref()
            .and_then(|s| s.progress.as_ref().map(|p| p.in_progress))
            .hash(&mut h);
        self.offers_room().hash(&mut h);
        self.inbox.filters.hash(&mut h);
        self.thread_revision().hash(&mut h);
        for bot in &self.bots {
            self.navigation.unread.contains(&bot.id).hash(&mut h);
        }
        self.inbox.input.is_some().hash(&mut h);
        self.search_text().hash(&mut h);
        self.inbox.open.hash(&mut h);
        self.navigation.current.hash(&mut h);
        for r in self.rooms() {
            r.thread.hash(&mut h);
            r.title.hash(&mut h);
            r.updated_at_ms.hash(&mut h);
            self.inbox
                .unread
                .contains(&ChatId::from_uuid(r.thread))
                .hash(&mut h);
            for p in &r.room.participants {
                p.bot_id.hash(&mut h);
                p.avatar.hash(&mut h);
                p.name.hash(&mut h);
                p.deleted.hash(&mut h);
            }
        }
        h.finish()
    }
}
