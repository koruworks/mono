// SPDX-License-Identifier: MPL-2.0
//! A page is the owner, independent of the workspace selected in Explore.
//! Reuse the pane's access read, live tab loan and draft store, without
//! mounting the thread in the AI pane.
mod input;
mod paint;
mod semantics;
#[cfg(test)]
mod tests;

use super::*;
use crate::{
    bots::queue::small::{Request, SmallChatView},
    bots_hub::Scope,
    mainview::{Editing, chat_requests::ChatHost, chat_status},
};
use koru_ai_core::bots::references::LinkState;
use koru_ai_ui::small_chat::{Control, Header, Host};
use koru_core::schema::WorkspaceDoc;
use koru_draw::{el::TextCache, geometry::Rect, theme::Ink};
use koru_i18n::{Lang, t};
use koru_workspace_host::View;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Owner {
    tab: u64,
    scope: Scope,
    document: Option<DocumentId>,
}

#[derive(Default)]
pub(super) struct Page {
    owner: Option<Owner>,
    rows: Vec<ReferenceSummary>,
    revision: Option<u64>,
    bubble: Option<Bubble>,
    visit: Option<Visit>,
    focus: Option<Focus>,
    hover: bool,
    pressed: bool,
    cache: TextCache,
    // Layout is committed by paint. Input never makes up a new rectangle.
    bounds: Option<paint::Bounds>,
    nonce: Uuid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    Bubble,
    Chat,
}

struct Visit {
    thread: ChatId,
    opening: Uuid,
    job: Pending<Resolved>,
    error: Option<Key>,
    live: Option<Live>,
}

struct Live {
    view: Box<SmallChatView>,
    bot: RosterBot,
    borrowed: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Bubble {
    thread: ChatId,
    avatar: u8,
    name: String,
    waiting: usize,
    working: bool,
    unread: bool,
}

fn newest(summary: &ReferenceSummary) -> u64 {
    summary.newest_reply.as_ref().map_or(0, |r| r.position)
}

fn belongs(
    summary: &ReferenceSummary,
    scope: Scope,
    mut present: impl FnMut(DocumentId, Uuid) -> bool,
) -> bool {
    let ReferenceTarget::Conversation { thread } = summary.target else {
        return false;
    };
    let Some(origin) = &summary.origin else {
        return false;
    };
    origin.workspace_id == scope.workspace.as_uuid()
        && summary.link_state != Some(LinkState::Unlinked)
        && origin
            .document_id
            .is_some_and(|doc| present(DocumentId::from_uuid(doc), thread.as_uuid()))
}

fn header(summary: &ReferenceSummary, bot: &RosterBot, lang: Lang) -> Header {
    let status = t(
        lang,
        match summary.status {
            ReferenceStatus::NeedsYou => Key::AssignmentNeedsYou,
            ReferenceStatus::Working => Key::AssignmentWorking,
            ReferenceStatus::Stopped => Key::AssignmentStopped,
            ReferenceStatus::Failed => Key::AssignmentFailed,
            ReferenceStatus::Replied => Key::AssignmentReplied,
            _ => Key::AssignmentPaneThread,
        },
    );
    let output = summary.primary_artifact.as_ref().map(|a| {
        let title = if a.title.trim().is_empty() {
            t(lang, Key::AssignmentUntitledDocument)
        } else {
            a.title.as_str()
        };
        if summary.artifact_count > 1 {
            format!("{title} +{}", summary.artifact_count - 1)
        } else {
            title.to_owned()
        }
    });
    let member = summary
        .participants
        .iter()
        .find(|p| p.bot_id == bot.id.as_uuid() && p.active && !p.deleted);
    let name = member.map_or(bot.name.as_str(), |p| p.name.as_str());
    Header {
        host: Host::Page { output },
        title: summary.title.clone(),
        bot: name.to_owned(),
        avatar: member.and_then(|p| p.avatar).unwrap_or(bot.avatar),
        status: format!("{name} · {status}"),
        ink: if summary.status == ReferenceStatus::NeedsYou {
            Ink::Accent
        } else {
            Ink::Secondary
        },
    }
}

impl Page {
    fn live(&self) -> Option<&SmallChatView> {
        Some(&self.visit.as_ref()?.live.as_ref()?.view)
    }
    fn live_mut(&mut self) -> Option<&mut SmallChatView> {
        Some(&mut self.visit.as_mut()?.live.as_mut()?.view)
    }

    fn project(&mut self, force: bool) -> bool {
        let open = self.visit.as_ref().map(|v| v.thread);
        if !force && self.rows.is_empty() {
            return false;
        }
        let next = chat_status::with_replies(|book, revision| {
            if !force && self.revision == Some(revision) {
                return None;
            }
            self.revision = Some(revision);
            let mut waiting = 0;
            let mut working = false;
            let mut unread = false;
            let mut top = None;
            for s in &self.rows {
                let thread = s.target.thread();
                let fresh = book.unread(thread, newest(s));
                let needs = s.status == ReferenceStatus::NeedsYou;
                let busy = s.status == ReferenceStatus::Working;
                waiting += usize::from(needs);
                working |= busy;
                unread |= fresh;
                if !(needs || busy || fresh || open == Some(thread)) {
                    continue;
                }
                let rank = (needs, busy, fresh, s.updated_at_ms, thread.as_uuid());
                if top.is_none_or(|(previous, _)| rank > previous) {
                    top = Some((rank, s));
                }
            }
            Some(top.map(|(_, s)| {
                let member = s.participants.iter().find(|b| b.active && !b.deleted);
                Bubble {
                    thread: s.target.thread(),
                    avatar: member.and_then(|b| b.avatar).unwrap_or_default(),
                    name: member.map_or_else(|| s.title.clone(), |b| b.name.clone()),
                    waiting,
                    working,
                    unread,
                }
            }))
        });
        let Some(next) = next else { return false };
        if next == self.bubble {
            return false;
        }
        if next.as_ref().map(|x| x.thread) != self.bubble.as_ref().map(|x| x.thread) {
            self.nonce = Uuid::new_v4();
            self.bounds = None;
            self.hover = false;
            if next.is_none() {
                self.focus = None;
            }
        }
        self.bubble = next;
        true
    }
}

impl MainView {
    fn page_owner_current(&self) -> bool {
        let Some(owner) = self.assignment_slot.page.owner else {
            return false;
        };
        let tab = self.tabs().active_tab();
        owner.tab == tab.id
            && owner.document == tab.edits().or_else(|| tab.view.tasks()?.page_document())
            && self.bots_scope(WorkspaceId::from_uuid(owner.scope.workspace.as_uuid()))
                == Some(owner.scope)
            && matches!(&tab.view, TabView::Leaf(_) | TabView::Tasks(_))
            && !self.assignment_slot.open()
    }

    fn page_present(&self, owner: Owner, summary: &ReferenceSummary) -> bool {
        belongs(summary, owner.scope, |document, thread| {
            (owner.document == Some(document)
                && self.active_editing_leaf_ref().is_some_and(|leaf| {
                    Editing::body(leaf)
                        .assignment_threads()
                        .any(|id| id == thread)
                }))
                || self.tabs().active_tab().view.tasks().is_some_and(|tasks| {
                    tasks.assignment_sources().into_iter().any(|(w, d, id)| {
                        w.as_uuid() == owner.scope.workspace.as_uuid()
                            && d == document
                            && id == thread
                    })
                })
        })
    }

    pub(crate) fn dismiss_stale_page_chat(&mut self) -> bool {
        if self.assignment_slot.page.owner.is_none() || self.page_owner_current() {
            return false;
        }
        self.finish_page_chat(false, false);
        *self.assignment_slot.page = Page::default();
        true
    }

    /// Drop links as soon as the local page changes, even when another
    /// pill is still waiting for the next summary read. Never add a link
    /// until its own authorized summary arrives.
    pub(crate) fn recheck_page_sources(&mut self) -> bool {
        let p = &self.assignment_slot.page;
        let Some(owner) = p.owner else { return false };
        if p.rows.is_empty() || owner.tab != self.tabs().active_tab().id {
            return false;
        }
        let rows = std::mem::take(&mut self.assignment_slot.page.rows);
        self.sync_page_chat(Some(owner.scope), owner.document, Some(&rows))
    }

    pub(crate) fn page_summary(&self, thread: Uuid) -> Option<&ReferenceSummary> {
        if !self.page_owner_current() {
            return None;
        }
        self.assignment_slot
            .page
            .rows
            .iter()
            .find(|s| s.target.thread().as_uuid() == thread)
    }

    /// Any entry point that opens this conversation in a tab transfers
    /// the same editor, even a second gesture outside the compact header.
    pub(crate) fn page_showing(&self, chat: ChatId) -> bool {
        self.assignment_slot
            .page
            .visit
            .as_ref()
            .is_some_and(|v| v.thread == chat && v.live.is_some())
    }

    /// Only the active projection participates. The editor index includes
    /// off-screen pills. A pasted copy still opens via the ordinary pill.
    pub(crate) fn sync_page_chat(
        &mut self,
        scope: Option<Scope>,
        document: Option<DocumentId>,
        items: Option<&[ReferenceSummary]>,
    ) -> bool {
        let owner = scope.map(|scope| Owner {
            tab: self.tabs().active_tab().id,
            scope,
            document,
        });
        let mut changed = self.dismiss_stale_page_chat();
        if owner != self.assignment_slot.page.owner {
            self.finish_page_chat(false, false);
            *self.assignment_slot.page = Page {
                owner,
                ..Default::default()
            };
            changed = true;
        }
        let Some(owner) = owner.filter(|_| self.page_owner_current()) else {
            return changed;
        };
        let Some(items) = items else {
            return self.assignment_slot.page.project(false) | changed;
        };
        let mut present = std::collections::HashSet::new();
        if let Some(doc) = document
            && let Some(leaf) = self.active_editing_leaf_ref()
        {
            present.extend(Editing::body(leaf).assignment_threads().map(|id| (doc, id)));
        }
        if let Some(tasks) = self.tabs().active_tab().view.tasks() {
            present.extend(
                tasks
                    .assignment_sources()
                    .into_iter()
                    .filter(|(w, _, _)| w.as_uuid() == owner.scope.workspace.as_uuid())
                    .map(|(_, d, id)| (d, id)),
            );
        }
        let rows: Vec<_> = items
            .iter()
            .filter(|s| belongs(s, owner.scope, |d, id| present.remove(&(d, id))))
            .cloned()
            .collect();
        for summary in &rows {
            chat_status::reply_unread(summary.target.thread(), newest(summary), false);
        }
        if let Some(v) = self.assignment_slot.page.visit.as_mut() {
            if let Some(s) = rows.iter().find(|s| s.target.thread() == v.thread)
                && v.live.as_ref().is_none_or(|live| {
                    s.participants
                        .iter()
                        .any(|p| p.active && !p.deleted && p.bot_id == live.bot.id.as_uuid())
                })
            {
                if let Some(live) = v.live.as_mut() {
                    live.view
                        .update(header(s, &live.bot, crate::format::lang()), None);
                    changed = true;
                }
            } else {
                changed |= self.finish_page_chat(false, false);
            }
        }
        self.assignment_slot.page.rows = rows;
        self.assignment_slot.page.project(true) | changed
    }

    fn start_page_chat(&mut self) -> bool {
        if !self.page_owner_current() {
            return false;
        }
        let page = &self.assignment_slot.page;
        let Some(thread) = page.bubble.as_ref().map(|b| b.thread) else {
            return false;
        };
        if !page
            .rows
            .iter()
            .any(|s| s.target.thread() == thread && self.page_present(page.owner.unwrap(), s))
        {
            return false;
        }
        self.finish_page_chat(false, false);
        self.focus_page(Focus::Chat);
        let p = &mut self.assignment_slot.page;
        p.visit = Some(Visit {
            thread,
            opening: Uuid::new_v4(),
            job: resolve(thread),
            error: None,
            live: None,
        });
        p.bounds = None;
        tracing::debug!(target:"koru_bots::page",thread=%thread.as_uuid(),"opening");
        true
    }

    fn install_page_chat(&mut self, data: Resolved) -> bool {
        if !self.page_owner_current() {
            return false;
        }
        let page = &self.assignment_slot.page;
        let Some(v) = page.visit.as_ref() else {
            return false;
        };
        let thread = v.thread;
        let owner = page.owner.unwrap();
        if v.live.is_some() || data.summary.target != (ReferenceTarget::Conversation { thread }) {
            return false;
        }
        if !self.page_present(owner, &data.summary) {
            return self.finish_page_chat(false, false);
        }
        let Some(bot) = data.bot else {
            // A held room has no live composer. Never displace the AI chat.
            self.assignment_slot.page.visit.as_mut().unwrap().error = Some(Key::AssignUnavailable);
            return true;
        };
        if !data
            .summary
            .participants
            .iter()
            .any(|p| p.active && !p.deleted && p.bot_id == bot.id.as_uuid())
        {
            self.assignment_slot.page.visit.as_mut().unwrap().error = Some(Key::AssignUnavailable);
            return true;
        }
        if self.panes.iter_groups().any(|(_,g)|matches!(&g.active_tab().view,TabView::Bot(v) if v.chat_id()==thread && v.bot()==Some(bot.id))){
            self.finish_page_chat(false,false);
            self.open_bot_conversation(bot,thread);
            return true;
        }
        let owned = OwnedConversation {
            chat: thread,
            destination: bot.home,
            provider: bot.provider.clone(),
            offers: crate::bots::view::BOT_OFFERS,
            refusals: crate::bots::view::BOT_REFUSALS,
        };
        let (mut chat, borrowed) =
            self.borrow_assignment_chat(owned, &bot, &data.names, data.accounts);
        chat.set_context_workspace(Some(owner.scope.workspace));
        chat.focus_assignment_composer();
        chat.set_reduced_motion(self.reduced_motion);
        chat.activate();
        let mut view = Box::new(SmallChatView::new(
            header(&data.summary, &bot, crate::format::lang()),
            chat,
            owner.scope,
            self.queue.sessions.clone(),
        ));
        view.visibility(Some(owner.scope), true);
        view.set_window_focused(self.window_focused);
        self.assignment_slot.page.bounds = None;
        let v = self.assignment_slot.page.visit.as_mut().unwrap();
        v.live = Some(Live {
            view,
            bot,
            borrowed,
        });
        true
    }

    pub(crate) fn finish_page_chat(&mut self, promote: bool, restore: bool) -> bool {
        let p = &mut self.assignment_slot.page;
        let Some(visit) = p.visit.take() else {
            return false;
        };
        let thread = visit.thread;
        p.bounds = None;
        p.focus = None;
        p.pressed = false;
        p.project(true);
        if let Some(Live {
            view,
            bot,
            borrowed,
        }) = visit.live
        {
            let mut chat = view.into_chat();
            if self
                .dictation
                .as_ref()
                .is_some_and(|live| live.page == Some(visit.opening))
            {
                self.dictation = None;
                koru_ui::dictation::ComposeInto::Held(chat.dictation_composer()).cancel();
            }
            chat.show_dictation(None, Instant::now());
            chat.clear_dictation_send();
            self.return_assignment_chat(thread, chat, borrowed, bot, promote);
        }
        if restore && self.page_owner_current() {
            self.ai_focused = false;
            self.assignment_slot.gallery.split_focus = self
                .assignment_halves()
                .iter()
                .find(|s| s.thread == thread.as_uuid())
                .map(|s| self.half_id(s, false));
            if self.assignment_slot.gallery.split_focus.is_none()
                && self.assignment_slot.page.bubble.is_some()
            {
                self.focus_page(Focus::Bubble);
            }
        }
        tracing::debug!(target:"koru_bots::page",thread=%thread.as_uuid(),promote,"closed");
        true
    }

    fn page_requests(&mut self) -> bool {
        let mut changed = false;
        while let Some(request) = self
            .assignment_slot
            .page
            .live_mut()
            .and_then(SmallChatView::take_request)
        {
            match request {
                Request::Header(Control::Open) => return self.finish_page_chat(true, false),
                Request::Header(Control::Close | Control::Back) => {
                    return self.finish_page_chat(false, true);
                }
                Request::Header(Control::Output) => {
                    let page = &self.assignment_slot.page;
                    if let (Some(v), Some(layout)) = (&page.visit, page.bounds) {
                        let thread = v.thread.as_uuid();
                        if self
                            .assignment_summary(thread)
                            .is_some_and(|s| s.artifact_count > 1)
                        {
                            changed |= self.request_artifact(thread, layout.chat);
                        } else {
                            changed |= self.open_assignment_artifact(thread);
                        }
                    }
                }
                Request::Chat(request) => changed |= self.handle_chat_request(request),
                Request::Header(Control::Float) | Request::Queue(_) => {}
            }
        }
        changed
    }

    pub(crate) fn page_deadline(&self) -> Option<Instant> {
        let v = self.assignment_slot.page.visit.as_ref()?;
        if v.job.is_some() {
            return Some(Instant::now() + Duration::from_millis(40));
        }
        v.live.as_ref()?.view.maintenance_deadline()
    }

    pub(crate) fn maintain_page_chat(&mut self, ws: &mut WorkspaceDoc, now: Instant) -> bool {
        if self.dismiss_stale_page_chat() {
            return true;
        }
        let page = &mut self.assignment_slot.page;
        let mut changed = page.project(false);
        let Some(v) = page.visit.as_mut() else {
            return changed;
        };
        match poll(&mut v.job) {
            Some(Ok(data)) => return self.install_page_chat(data),
            Some(Err(error)) => {
                v.error = Some(error);
                return true;
            }
            None => {}
        }
        if let Some(live) = v.live.as_mut() {
            live.view.set_window_focused(self.window_focused);
            changed |= live.view.maintain(ws, now);
            changed |= self.page_requests();
        }
        changed
    }
}
