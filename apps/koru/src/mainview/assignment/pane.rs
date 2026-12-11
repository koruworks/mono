// SPDX-License-Identifier: MPL-2.0

//! The assignment temporarily occupies the right chat slot. Move the live
//! surface between owners so the composer, uploads, reader and review target
//! travel together. A background read authorizes the target before any swap.

mod accessibility;
mod artifacts;
mod header;

use super::{MainView, Pending, background, poll, work};
use crate::{
    ai_chat_view::AiChatView,
    bots::roster::RosterBot,
    mainview::{OpenWhere, TabView},
};
use koru_ai_core::{
    ChatId,
    bots::{
        BotCommand, BotId, BotLifecycle, BotResponse,
        references::{ReferenceStatus, ReferenceSummary, ReferenceTarget},
    },
};
use koru_ai_ui::{ChatSurface, OwnedConversation};
use koru_api_client::bot_threads::{Command, Response};
use koru_app_shell::panel::Panel;
use koru_core::{DocumentId, NodeId, WorkspaceId};
use koru_editor::trigger::DocumentTarget;
use koru_i18n::Key;
use std::collections::HashMap;
use uuid::Uuid;

const NORMAL: f32 = 440.;
const ATTENTION: f32 = 480.;

#[derive(Default)]
pub(crate) struct Slot {
    current: Option<Box<Pane>>,
    gallery: artifacts::Gallery,
    // Only unsent work survives closure. Parked surfaces have no reader.
    drafts: HashMap<ChatId, Box<ChatSurface>>,
}

struct Pane {
    follow_up: bool,
    tab: u64,
    workspace: Option<WorkspaceId>,
    nonce: Uuid,
    thread: ChatId,
    job: Pending<Resolved>,
    error: Option<Key>,
    session: Option<Session>,
    list: Option<Box<artifacts::List>>,
    panel: Panel,
    context: bool,
    focused: bool,
    resized: bool,
    header: header::Header,
}

struct Resolved {
    bot: RosterBot,
    summary: ReferenceSummary,
    accounts: Vec<koru_ai_ui::AgentAccountsView>,
}

struct Session {
    ordinary: Box<ChatSurface>,
    borrowed: Option<u64>,
    bot: RosterBot,
    summary: ReferenceSummary,
}

impl Slot {
    pub(crate) fn take_draft(&mut self, thread: ChatId) -> Option<Box<ChatSurface>> {
        self.drafts.remove(&thread)
    }
    pub(crate) fn open(&self) -> bool {
        self.current.is_some()
    }
    pub(crate) fn mounted(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|pane| pane.session.is_some())
    }
    pub(crate) fn pending(&self) -> bool {
        self.current.as_ref().is_some_and(|pane| pane.job.is_some()) || self.artifact_pending()
    }
    pub(crate) fn waiting(&self) -> bool {
        self.open() && (!self.mounted() || self.showing_artifacts())
    }
    pub(crate) fn blocks_composer(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|p| p.session.is_none() || p.header.focus.is_some() || p.list.is_some())
    }
    pub(crate) fn thread(&self) -> Option<Uuid> {
        self.current
            .as_ref()
            .filter(|pane| pane.session.is_some())
            .map(|p| p.thread.as_uuid())
    }
    pub(crate) fn resized(&mut self) {
        if let Some(pane) = self.current.as_mut() {
            pane.resized = true;
        }
    }
}

fn resolve(thread: ChatId) -> Pending<Resolved> {
    background(move |client| {
        let target = ReferenceTarget::Conversation { thread };
        let Response::ReferenceSummaries { items } = client
            .ai()
            .bot_thread(&Command::ReferenceSummaries {
                targets: vec![target.clone()],
            })
            .map_err(|e| work::failure(&e.code))?
        else {
            return Err(Key::AssignUnavailable);
        };
        let summary = items
            .into_iter()
            .find(|s| s.target == target)
            .ok_or(Key::AssignUnavailable)?;
        let bot_id = BotId::from_uuid(
            summary
                .participants
                .first()
                .ok_or(Key::AssignUnavailable)?
                .bot_id,
        );
        let BotResponse::Bot { bot } = client
            .ai()
            .bots(&BotCommand::Read { bot_id })
            .map_err(|e| work::failure(&e.code))?
        else {
            return Err(Key::AssignUnavailable);
        };
        if bot.id != bot_id || bot.lifecycle == BotLifecycle::Trashed {
            return Err(Key::AssignUnavailable);
        }
        // Reading the local account registry can touch disk.
        let accounts =
            crate::agent_accounts::bot_chat_views(&bot_id.as_uuid().hyphenated().to_string());
        Ok(Resolved {
            bot: bot.into(),
            summary,
            accounts,
        })
    })
}

impl MainView {
    pub(crate) fn assignment_pane_follow_up(&mut self, thread: ChatId) -> bool {
        if !self.open_assignment_pane(thread) {
            return false;
        }
        self.show_assignment_thread();
        if let Some(p) = self.assignment_slot.current.as_mut() {
            p.follow_up = true;
            if p.session.is_some() {
                self.ai_chat.focus_assignment_composer();
            }
        }
        true
    }

    pub(crate) fn open_assignment_pane(&mut self, thread: ChatId) -> bool {
        if !crate::bots::shown() {
            return false;
        }
        let tab = self.tabs().active_tab().id;
        let workspace = self.current_workspace();
        if let Some(pane) = self.assignment_slot.current.as_mut()
            && pane.thread == thread
            && pane.tab == tab
            && pane.workspace == workspace
        {
            self.chrome_focus = None;
            self.ai_focused = true;
            pane.header.focus = None;
            if pane.list.take().is_some() {
                pane.header.invalidate();
            }
            pane.follow_up = false;
            if pane
                .session
                .as_ref()
                .is_some_and(|s| s.summary.status == ReferenceStatus::NeedsYou)
            {
                self.ai_chat.show_assignment_attention(thread);
            }
            return true;
        }
        self.close_assignment_pane();
        self.assignment_slot.current = Some(Box::new(Pane {
            follow_up: false,
            tab,
            workspace,
            nonce: Uuid::new_v4(),
            thread,
            job: resolve(thread),
            error: None,
            session: None,
            list: None,
            panel: std::mem::replace(&mut self.ai_panel, Panel::new(NORMAL, true)),
            context: self.context.is_open(),
            focused: self.ai_focused,
            resized: false,
            header: Default::default(),
        }));
        self.context.set_immediately(false);
        self.explore.clear_focus();
        self.ai_focused = true;
        self.ai_drag = None;
        self.chrome_focus = None;
        self.relayout();
        true
    }

    pub(crate) fn dismiss_stale_assignment_pane(&mut self) -> bool {
        self.assignment_slot.current.as_ref().is_some_and(|p| {
            p.tab != self.tabs().active_tab().id
                || p.workspace != self.current_workspace()
                || !self.ai_panel.is_open()
        }) && self.close_assignment_pane()
    }

    pub(crate) fn maintain_assignment_pane(&mut self) -> bool {
        if self.dismiss_stale_assignment_pane() {
            return true;
        }
        let artifacts_changed = self.maintain_assignment_artifacts();
        let Some(p) = self.assignment_slot.current.as_mut() else {
            return artifacts_changed;
        };
        match poll(&mut p.job) {
            None => artifacts_changed,
            Some(Err(key)) => {
                p.error = Some(match key {
                    Key::AssignDenied => Key::AssignmentPaneDenied,
                    Key::AssignOffline => key,
                    _ => Key::BotsConversationUnavailable,
                });
                p.header.invalidate();
                true
            }
            Some(Ok(data)) => self.install_assignment_pane(data),
        }
    }

    fn install_assignment_pane(&mut self, data: Resolved) -> bool {
        let Resolved {
            bot,
            summary,
            accounts,
        } = data;
        let Some(p) = self.assignment_slot.current.as_mut() else {
            return false;
        };
        if summary.target != (ReferenceTarget::Conversation { thread: p.thread })
            || p.session.is_some()
            || !summary
                .participants
                .first()
                .is_some_and(|b| b.bot_id == bot.id.as_uuid())
        {
            return false;
        }
        let thread = p.thread;
        let follow_up = p.follow_up;
        let owned = OwnedConversation {
            chat: thread,
            destination: bot.home,
            provider: bot.provider.clone(),
            offers: crate::bots::view::BOT_OFFERS,
            refusals: crate::bots::view::BOT_REFUSALS,
        };
        let mut borrowed = None;
        let mut session = None;
        // A second visible split must not draw an empty copy of a borrowed
        // chat. Focus its existing editor instead.
        if self.panes.iter_groups().any(|(_,g)|matches!(&g.active_tab().view,TabView::Bot(v) if v.bot()==Some(bot.id) && v.chat_id()==thread)) {
            self.close_assignment_pane();
            self.open_bot_conversation(bot,thread);
            if let Some(chat)=self.active_view().chat_view_mut() {
                if follow_up {
                    chat.dictation_surface_mut().focus_assignment_composer();
                } else if summary.status==ReferenceStatus::NeedsYou {
                    chat.dictation_surface_mut().show_assignment_attention(thread);
                }
            }
            return true;
        }
        for (_, group) in self.panes.iter_groups_mut() {
            if let Some(tab) = group
                .tabs_mut()
                .iter_mut()
                .find(|tab| tab.view.chat_id() == Some(thread))
                && let TabView::Bot(view) = &mut tab.view
                && view.bot() == Some(bot.id)
                && let Some(chat) = view.conversation_mut()
            {
                let mut replacement = AiChatView::owned(owned.clone()).into_surface();
                chat.swap_surface(&mut replacement);
                session = Some(replacement);
                borrowed = Some(tab.id);
                break;
            }
        }
        let mut session = session
            .or_else(|| self.assignment_slot.drafts.remove(&thread))
            .unwrap_or_else(|| AiChatView::owned(owned.clone()).into_surface());
        session.bind_owned(owned);
        session.set_agent_accounts(accounts);
        let needs_you = !follow_up && summary.status == ReferenceStatus::NeedsYou;
        if follow_up {
            session.focus_assignment_composer();
        } else if needs_you {
            session.show_assignment_attention(thread);
        }
        session.activate();
        p.session = Some(Session {
            ordinary: std::mem::replace(&mut self.ai_chat, session),
            borrowed,
            bot,
            summary,
        });
        p.header.invalidate();
        if needs_you && !p.resized {
            self.ai_panel.set_full(ATTENTION);
            self.ai_panel.commit_width();
            self.relayout();
        }
        true
    }

    pub(crate) fn refresh_assignment_pane(&mut self, summaries: &[ReferenceSummary]) -> bool {
        let Some(p) = self.assignment_slot.current.as_mut() else {
            return false;
        };
        let Some(session) = &mut p.session else {
            return false;
        };
        let Some(summary) = summaries
            .iter()
            .find(|s| s.target == session.summary.target)
        else {
            return false;
        };
        if summary == &session.summary {
            return false;
        }
        if summary.artifact_count == 0 {
            p.list = None;
            if matches!(
                p.header.focus,
                Some(header::Control::Thread | header::Control::Artifacts)
            ) {
                p.header.focus = None;
            }
        }
        session.summary = summary.clone();
        p.header.invalidate();
        true
    }

    pub(crate) fn close_assignment_pane(&mut self) -> bool {
        self.finish_assignment_pane(false)
    }

    pub(super) fn finish_assignment_pane(&mut self, promote: bool) -> bool {
        let Some(p) = self.assignment_slot.current.take() else {
            return false;
        };
        self.ai_drag = None;
        self.ai_panel = p.panel;
        self.ai_focused = p.focused && !promote && self.ai_panel.is_open();
        self.context.set_immediately(p.context);
        if let Some(Session {
            ordinary,
            borrowed,
            bot,
            ..
        }) = p.session
        {
            let mut session = std::mem::replace(&mut self.ai_chat, ordinary);
            let mut returned = false;
            if let Some(id) = borrowed {
                for (_, group) in self.panes.iter_groups_mut() {
                    if let Some(tab) = group.tabs_mut().iter_mut().find(|t| t.id == id)
                        && let TabView::Bot(view) = &mut tab.view
                        && view.bot() == Some(bot.id)
                        && view.chat_id() == p.thread
                        && let Some(chat) = view.conversation_mut()
                    {
                        chat.swap_surface(&mut session);
                        returned = true;
                        break;
                    }
                }
            }
            if !returned {
                if !promote {
                    session.dismiss_assignment_attention();
                    session.deactivate();
                }
                if promote || session.has_unsent_draft() {
                    self.assignment_slot.drafts.insert(p.thread, session);
                }
            }
            if promote {
                self.open_bot_conversation(bot, p.thread);
                // If a second door opened the tab during resolution, keep
                // its own draft intact and stop the parked session's reader.
                if let Some(unclaimed) = self.assignment_slot.drafts.get_mut(&p.thread) {
                    unclaimed.deactivate();
                }
            }
        }
        self.relayout();
        true
    }

    fn assignment_origin(&self) -> Option<DocumentTarget> {
        let p = self.assignment_slot.current.as_ref()?;
        // A pinned document can live outside the workspace showing in
        // Explore. Only the authorized thread summary names the source.
        // The window workspace guards session changes, not navigation.
        let session = p.session.as_ref()?;
        let origin = session.summary.origin.as_ref()?;
        if session.bot.home.as_uuid() != origin.workspace_id {
            return None;
        }
        Some(DocumentTarget {
            document: DocumentId::from_uuid(origin.document_id?),
            node: origin.node_id.map(NodeId::from_uuid),
        })
    }
}

#[cfg(test)]
mod tests;
