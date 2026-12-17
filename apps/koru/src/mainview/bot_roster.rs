// SPDX-License-Identifier: MPL-2.0

//! Navigator actions use the same settings and archive confirmation as a Bot tab.
use super::*;
use koru_ai_core::bots::BotId;
use koru_chats_ui::inbox::ChatCommand;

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
        let mut items: Vec<_> = ChatCommand::menu(false)
            .iter()
            .copied()
            .map(MenuAction::Inbox)
            .collect();
        if let MenuSubject::BotChat { bot, .. } = &subject
            && let Some(word) = self.explore.bots().float_action(*bot)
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
        if let Some((bot, at)) = self.explore.bots_mut().take_menu() {
            let items = if let Some(bot) = bot {
                let row = self.explore.bots().menu_row(bot);
                let archived = row.as_ref().is_some_and(|row| row.archived);
                let paused = row.is_some_and(|row| row.paused);
                let mut items = context_menu::bot_action_items(archived, paused);
                if !archived {
                    items.insert(0, MenuAction::Divider);
                    items.insert(0, MenuAction::Inbox(ChatCommand::Find));
                    if let Some(word) = self.explore.bots().float_action(bot) {
                        items.insert(1, MenuAction::FloatChat(word));
                    }
                }
                items
            } else {
                let roster = self.explore.bots();
                let mut items = context_menu::bots_menu_items(
                    roster.archived_open(),
                    roster.team().control().map(|control| control.words),
                );
                items.splice(0..1, self.window_commands());
                items
            };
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
