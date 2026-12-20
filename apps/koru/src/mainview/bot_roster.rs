// SPDX-License-Identifier: MPL-2.0

//! Navigator actions use the same settings and archive confirmation as a Bot tab.
use super::*;
use crate::bots::roster::inbox;
use koru_ai_core::bots::BotId;
use koru_chats_ui::inbox::ChatCommand;

pub(super) fn room_menu_items(
    roster: &crate::bots::roster::BotsRoster,
    chat: koru_ai_core::ChatId,
    detached: bool,
) -> Vec<MenuAction> {
    let mut items = Vec::new();
    if roster
        .listed_room(chat)
        .is_some_and(|r| r.lifecycle == "active")
    {
        items.push(MenuAction::Inbox(ChatCommand::Find));
    }
    if detached {
        items.push(MenuAction::Inbox(ChatCommand::OpenMain));
    }
    if roster.can_float_room(chat) {
        items.push(MenuAction::FloatChat(koru_i18n::Key::SmallChatFloat));
    }
    let actions = roster.room_actions(chat);
    if !actions.is_empty() && !items.is_empty() {
        items.push(MenuAction::Divider);
    }
    items.extend(actions.into_iter().map(MenuAction::Room));
    items
}

pub(super) fn confirm_room_trash(revision: u64) -> Vec<MenuAction> {
    vec![
        MenuAction::Room(inbox::RoomAction::Cancel),
        MenuAction::Room(inbox::RoomAction::ConfirmTrash(revision)),
    ]
}

/// The full thread list already has a + and names the bot in its bubble action.
pub(super) fn bot_menu_items(
    roster: &mut crate::bots::roster::BotsRoster,
    bot: BotId,
) -> Vec<MenuAction> {
    let Some(row) = roster.menu_row(bot) else {
        return vec![];
    };
    let mut items = context_menu::bot_action_items(row.archived, row.paused);
    if roster.thread_options(bot).is_some() {
        if let Some(key) = roster.bubble_menu_key(bot) {
            items.splice(0..0, [MenuAction::ShowBotBubble(key), MenuAction::Divider]);
        }
    } else if !row.archived {
        items.splice(0..0, [MenuAction::BotNewConversation, MenuAction::Divider]);
        if let Some(word @ koru_i18n::Key::SmallChatFloat) = roster.float_action(bot) {
            items.insert(1, MenuAction::FloatChat(word));
        }
    }
    items
}

pub(super) fn chat_create_items(room: bool) -> Vec<MenuAction> {
    use koru_i18n::Key;
    let mut items = vec![MenuAction::ChatList(Key::BotsNewBot)];
    if room {
        items.push(MenuAction::ChatList(Key::RoomNew));
    }
    items
}

pub(crate) fn bot_workspace_names(
    profile: koru_core::ProfileId,
    workspaces: &[koru_core::WorkspaceEntry],
) -> u64 {
    koru_ai_ui::ChatSurface::set_bot_workspace_names(
        profile.as_uuid(),
        workspaces
            .iter()
            .filter(|w| w.deleted_at.is_none())
            .map(|w| (w.id.as_uuid(), w.name.as_str())),
    )
}

impl MainView {
    pub(crate) fn global_home(&self, id: uuid::Uuid) -> Option<koru_core::WorkspaceId> {
        self.explore.bots().global_home(id)
    }
    pub(super) fn open_inbox_menu(&mut self, subject: MenuSubject, at: (f32, f32)) -> bool {
        if let MenuSubject::RoomChat { chat, visit: None } = &subject {
            let items = room_menu_items(self.explore.bots(), *chat, false);
            return !items.is_empty() && self.open_subject_menu(subject, items, at);
        }
        let mut items: Vec<_> = ChatCommand::menu(false)
            .iter()
            .copied()
            .map(MenuAction::Inbox)
            .collect();
        if let MenuSubject::RoomChat { chat, .. } = &subject
            && self.explore.bots().can_float_room(*chat)
        {
            items.push(MenuAction::FloatChat(koru_i18n::Key::SmallChatFloat));
        }
        if let MenuSubject::BotChat { bot, .. } = &subject
            && let Some(word @ koru_i18n::Key::SmallChatFloat) =
                self.explore.bots().float_action(*bot)
        {
            items.push(MenuAction::FloatChat(word));
        }
        self.open_subject_menu(subject, items, at)
    }
    pub(super) fn window_commands(&self) -> Vec<MenuAction> {
        use koru_i18n::Key;
        let mut items = vec![MenuAction::ChatsWindow];
        if koru_window::non_activating::is_supported() {
            if self.launched.floating {
                items.extend([
                    MenuAction::FloatChat(Key::FloatChatOn),
                    MenuAction::FloatChat(Key::FloatChatFocus),
                ]);
            } else {
                items.push(MenuAction::FloatChat(Key::FloatChatOpen));
            }
        }
        items
    }

    pub(super) fn choose_bot_roster_action(
        &mut self,
        bot: Option<BotId>,
        action: MenuAction,
    ) -> bool {
        if let (None, MenuAction::ChatUnread { unread, .. }) = (bot, action) {
            return self.explore.bots_mut().set_unread_filter(unread);
        }
        if let (None, MenuAction::ChatList(word)) = (bot, action) {
            use koru_i18n::Key;
            return match word {
                Key::BotsNewBot => self.open_new_bot_dialog(),
                Key::RoomNew => self.explore.bots_mut().press_key(inbox::NEW_ROOM),
                Key::InboxSearch => self.explore.bots_mut().press_key(inbox::SEARCH),
                _ => false,
            };
        }
        if let (Some(id), MenuAction::ShowBotBubble(key)) = (bot, action) {
            return self.explore.bots().can_show_bubble(id, key)
                && self
                    .explore
                    .bots_mut()
                    .request_float(id, koru_i18n::Key::SmallChatFloat, None);
        }
        if let Some(id) = bot
            && let MenuAction::FloatChat(word) = action
        {
            return self
                .explore
                .bots()
                .row(id)
                .is_some_and(|row| self.explore.bots().visible_bot(row))
                && self.explore.bots_mut().request_float(id, word, None);
        }
        if bot.is_none()
            && let MenuAction::FloatChat(word) = action
        {
            use koru_i18n::Key;
            use koru_workspace_host::FloatCommand;
            let Some(workspace) = self.current_workspace() else {
                return false;
            };
            if !self.window_commands().contains(&action) {
                return false;
            }
            let command = match word {
                Key::FloatChatOpen => FloatCommand::Show,
                Key::FloatChatOn => FloatCommand::Dock,
                Key::FloatChatFocus => FloatCommand::Focus,
                _ => return false,
            };
            self.launched.float_request = Some((workspace, command));
            return true;
        }
        if bot.is_none() && action == MenuAction::ChatsWindow {
            return self.ask_chats_window();
        }
        if self.explore.bots().writes_blocked() {
            return false;
        }
        if action == MenuAction::BotMetrics {
            use koru_ai_core::bots::MetricsScope;
            return self.open_metrics(bot.map_or(MetricsScope::Workspace, MetricsScope::Bot));
        }
        let Some(bot) = bot else {
            return match action {
                MenuAction::BotTeamPause(_) => self.explore.bots_mut().press_team(),
                MenuAction::BotArchived(_) => self.explore.bots_mut().toggle_archived(),
                MenuAction::BotRooms => self.open_workspace_rooms(false),
                MenuAction::OpenTrash => self.open_trash_tab(),
                _ => false,
            };
        };
        if !matches!(
            action,
            MenuAction::EditBotIdentity
                | MenuAction::Inbox(ChatCommand::Find)
                | MenuAction::EditBotRole
                | MenuAction::MoveBotFolder
                | MenuAction::SwitchBotModel
                | MenuAction::BotSettings
                | MenuAction::PauseBot
                | MenuAction::ResumeBot
                | MenuAction::BotNewConversation
                | MenuAction::ArchiveBot
                | MenuAction::TrashBot
                | MenuAction::UnarchiveBot
        ) {
            return false;
        }
        let Some(row) = self.explore.bots().menu_row(bot) else {
            return false;
        };
        if matches!(action, MenuAction::Inbox(_))
            && (row.archived || !self.explore.bots().visible_bot(&row))
        {
            return false;
        }
        self.open_bot_tab(row);
        let tab = self.tabs().active_tab();
        if !matches!(&tab.view, TabView::Bot(view) if view.bot() == Some(bot)) {
            return false;
        }
        self.bot_roster_action = Some((bot, tab.id, action));
        true
    }

    pub(super) fn maintain_bot_roster_actions(&mut self) -> bool {
        let mut changed = false;
        if let Some((bot, tab, action)) = self.bot_roster_action {
            match self.asking_bot_tab_mut(tab, bot) {
                None => self.bot_roster_action = None,
                Some(view) if action == MenuAction::Inbox(ChatCommand::Find) => {
                    if view.find_in_chat() {
                        self.bot_roster_action = None;
                        changed = true;
                    }
                }
                Some(view) if action == MenuAction::EditBotIdentity => {
                    view.edit_identity();
                    self.bot_roster_action = None;
                    changed = true;
                }
                Some(view) if action == MenuAction::BotSettings => {
                    view.set_settings_open(true);
                    self.bot_roster_action = None;
                    changed = true;
                }
                Some(view) if view.identity_loaded() => {
                    // The Role page opens as its own tab once the Bot has
                    // said which page it is.
                    if action == MenuAction::EditBotRole {
                        changed |= view.open_role();
                        self.bot_roster_action = None;
                        return changed;
                    }
                    // The folder dialog, over the Bot's settings so the
                    // move's progress shows where it is asked for.
                    if action == MenuAction::MoveBotFolder {
                        view.set_settings_open(true);
                        changed |= view.choose_folder();
                        self.bot_roster_action = None;
                        return changed;
                    }
                    // The conversation's model picker, once its chat is
                    // read; until then the action waits.
                    if action == MenuAction::SwitchBotModel {
                        view.set_settings_open(false);
                        if view.switch_model() {
                            self.bot_roster_action = None;
                            changed = true;
                        }
                        return changed;
                    }
                    if action == MenuAction::BotNewConversation {
                        view.set_settings_open(false);
                        changed |= view.new_conversation();
                        self.bot_roster_action = None;
                        return changed;
                    }
                    if matches!(action, MenuAction::PauseBot | MenuAction::ResumeBot) {
                        changed |= view.set_paused(action == MenuAction::PauseBot);
                        self.bot_roster_action = None;
                        return changed;
                    }
                    self.bot_roster_action = None;
                    changed |= self.choose_bot_lifecycle(bot, tab, action);
                }
                _ => {}
            }
        }
        if let Some((chat, at)) = self.explore.bots_mut().take_room_menu()
            && self.room_can_find(chat, None)
        {
            changed |= self.open_inbox_menu(MenuSubject::RoomChat { chat, visit: None }, at);
        }
        if self.explore.bots_mut().take_filter_menu() {
            changed |= self.open_subject_menu_hung(
                MenuSubject::BotRoster { bot: None },
                vec![MenuAction::ChatStatus(self.explore.bots().only_unread())],
                self.explore
                    .chat_header_anchor(self.explore_area(), inbox::FILTER),
                MenuAnchor::Cursor,
            );
        }
        if self.explore.bots_mut().take_add_menu() {
            changed |= self.open_subject_menu_hung(
                MenuSubject::BotRoster { bot: None },
                chat_create_items(self.explore.bots().offers_room()),
                self.explore
                    .chat_header_anchor(self.explore_area(), inbox::ADD),
                MenuAnchor::Cursor,
            );
        }
        if let Some((bot, at)) = self.explore.bots_mut().take_menu() {
            let items = if let Some(bot) = bot {
                bot_menu_items(self.explore.bots_mut(), bot)
            } else {
                let roster = self.explore.bots();
                let mut items = context_menu::bots_menu_items(
                    roster.archived_open(),
                    roster.team().control().map(|control| control.words),
                );
                items.splice(0..1, self.window_commands());
                if roster.has_chat_header() {
                    items.insert(0, MenuAction::ChatList(koru_i18n::Key::InboxSearch));
                }
                items
            };
            if items.is_empty() {
                return changed;
            }
            let at = at.unwrap_or_else(|| self.explore.bots_menu_anchor(self.explore_area(), bot));
            changed |= self.open_subject_menu_hung(
                MenuSubject::BotRoster { bot },
                items,
                at,
                MenuAnchor::Cursor,
            );
        }
        changed
    }
}
