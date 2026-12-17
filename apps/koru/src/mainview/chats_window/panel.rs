// SPDX-License-Identifier: MPL-2.0
//! The same contextual pane as the main Bot tab. The menu retains its
//! subject (not an index into the filtered roster) until the person chooses.
use super::*;

impl Chats {
    pub(super) fn set_section(&mut self, section: Option<Section>) {
        let section = match section {
            Some(Section::Threads) if self.active_bot().is_some_and(|v| v.ranked_threads()) => {
                Some(Section::Routines)
            }
            _ => section,
        };
        self.section = section;
        self.panel = library::Surface::default();
        if let Some(view) = self.active_bot() {
            view.set_chat_context_visible(section.is_some());
            if section == Some(Section::Threads) {
                view.conversation_list_moved();
            }
            view.show_context_library(section == Some(Section::Artifacts));
            let bot = view.bot();
            view.routines.show(bot, section == Some(Section::Routines));
        }
        if section.is_none() && self.focus == Focus::Pane {
            self.focus_on(Focus::Chat);
        }
    }

    pub(super) fn sync_panel(&mut self) -> bool {
        let Some(section) = self.section else {
            return false;
        };
        let data = self
            .active
            .and_then(|id| self.visits.get(&id))
            .and_then(Visit::bot)
            .and_then(|view| match section {
                Section::Threads => view.context_threads(self.visit),
                Section::Routines => {
                    let mut data = view.context_subject(self.visit)?;
                    data.section = Section::Routines;
                    data.routines = Some(
                        context_routines::Data::from_state(&view.routines)
                            .with_creation(view.can_create_routine()),
                    );
                    Some(data)
                }
                _ => view.context_library_data(self.visit),
            });
        self.panel
            .update(data, self.panel.area, self.panel.floating)
    }

    pub(super) fn pane_action(&mut self, action: library::Action) -> bool {
        use library::Action;
        match action {
            Action::Escape => {
                self.set_section(None);
                self.layout();
                true
            }
            Action::Section(s) => {
                self.set_section(Some(s));
                self.layout();
                self.focus_on(Focus::Pane);
                true
            }
            Action::ChatMenu => {
                let at = self
                    .panel
                    .with_frame(|f| {
                        f.node(library::CHAT_MENU)
                            .map(|n| (n.rect.x, n.rect.y + n.rect.h))
                    })
                    .flatten()
                    .unwrap_or(self.pointer);
                self.current_menu(at)
            }
            Action::Routine(context_routines::Action::Metrics(id)) => {
                self.handle_chat_request(ChatRequest::Metrics(id))
            }
            Action::Open(page) => self.page(page.document.as_uuid()),
            Action::Routine(action) => self
                .active_bot()
                .is_some_and(|v| v.perform_context_routine(action)),
            action => self
                .active_bot()
                .is_some_and(|v| v.perform_context_library(action)),
        }
    }

    fn show_menu(
        &mut self,
        bot: Option<BotId>,
        chat: ChatId,
        at: (f32, f32),
        from_list: bool,
    ) -> bool {
        let mut items: Vec<_> = ChatCommand::menu(true)
            .iter()
            .copied()
            .map(MenuAction::Inbox)
            .collect();
        if let Some(word) = bot.and_then(|b| self.roster.float_action(b)) {
            items.push(MenuAction::FloatChat(word));
        }
        let mut popup =
            ContextMenu::new(&mut self.engine, MenuSubject::BotRoster { bot }, at, items);
        let enabled = vec![true; popup.items().len()];
        popup.step(&enabled, 1);
        self.menu = Some(Menu {
            popup,
            bot,
            chat,
            from_list,
        });
        true
    }
    pub(super) fn current_menu(&mut self, at: (f32, f32)) -> bool {
        let Some(chat) = self.active else {
            return false;
        };
        let bot = self
            .active_bot()
            .and_then(|v| v.bot())
            .or_else(|| self.small().filter(|s| !s.room).map(|s| s.bot.id));
        self.show_menu(bot, chat, at, false)
    }
    pub(super) fn menu_requests(&mut self) -> bool {
        if let Some((chat, at)) = self.roster.take_room_menu() {
            return self.show_menu(None, chat, at, true);
        }
        if let Some((Some(bot), at)) = self.roster.take_menu()
            && let Some(row) = self.roster.row(bot)
        {
            return self.show_menu(Some(bot), row.main_chat, at.unwrap_or(self.pointer), true);
        }
        if let Some((chat, (x, y))) = self.active_bot().and_then(BotView::take_chat_menu) {
            let bot = self.active_bot().and_then(|v| v.bot());
            return self.show_menu(bot, chat, (self.body.x + x, self.body.y + y), false);
        }
        false
    }

    pub(super) fn choose(&mut self, index: Option<usize>) -> bool {
        let Some(menu) = self.menu.take() else {
            return false;
        };
        let Some(action) = index.and_then(|i| menu.popup.items().get(i)).copied() else {
            return true;
        };
        let id = menu.chat;
        let row = menu.bot.and_then(|b| self.roster.row(b)).cloned();
        let room = self.roster.rooms().iter().any(|r| r.thread == id.as_uuid());
        if menu.from_list
            && !(if room {
                self.roster.visible_room(id)
            } else {
                row.as_ref()
                    .is_some_and(|row| row.main_chat == id && self.roster.visible_bot(row))
            })
        {
            return true;
        }
        if !menu.from_list && self.active != Some(id) {
            return true;
        }
        if let MenuAction::FloatChat(word) = action
            && let Some(row) = row.as_ref()
        {
            self.roster.request_float(row.id, word, None);
            return true;
        }
        let MenuAction::Inbox(action) = action else {
            return true;
        };
        match action {
            ChatCommand::Find => {
                if room {
                    self.open_room(id);
                } else if let Some(row) = row {
                    self.open(row, id);
                }
                if self.active == Some(id) {
                    if self.panel.floating {
                        self.set_section(None);
                        self.layout();
                    }
                    self.focus_on(Focus::Chat);
                    self.find_chat();
                }
            }
            ChatCommand::OpenMain => {
                if room {
                    self.forward(Forward::Room(id));
                } else if let Some(row) = row {
                    self.forward(Forward::Chat(row, id));
                }
            }
        }
        true
    }
}
