// SPDX-License-Identifier: MPL-2.0

//! **The delivery mark** (Q62): a small mark at the top right of a shared
//! document, in its pane's header beside the avatars, that appears only when
//! this person's work may not be reaching the other members — waiting,
//! offline, working offline, this document not syncing, or the workspace's
//! document list not syncing — and never while connected. Pointing at it
//! says what the Share panel says; pressing it opens the Share panel.
//!
//! Shown only for a document of a shared workspace this person is a current
//! member of (`Workspace::presence_scope_for_document`: Writable or
//! ReadOnly, never a private workspace or a former member's copy), and only
//! while the Store answers the delivery question, which it answers to a
//! current member alone.
//!
//! **What it costs.** The question is the Share panel's own read
//! (`GET /v1/workspaces/{id}/sharing/delivery`), asked on this window's
//! management worker, never on the drawing thread: once per workspace with a
//! document shown, however many of its documents, panes or tabs are shown;
//! every [`QUICK`] while the window is focused or something needs
//! attention, every [`SLOW`] otherwise; and not at all once no document of
//! it is shown. While the Share panel is open on that workspace the panel's
//! question is the only one. Drawing it reads what was answered and lays
//! out nothing but the icon.

use super::{MainView, panes::PanePath};
use koru_draw::geometry::Rect;
use koru_draw::{icons, theme};
use koru_i18n::{Key, fill, t};
use koru_store_core::{DocumentId as StoreDocumentId, WorkspaceId as StoreWorkspaceId};
use koru_ui::TooltipContent;
use koru_ui::icon_button::{IconButton, State};
use koru_workspace::Workspace;
use koru_workspaces_ui::sharing::{DeliveryMark, DeliveryState};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use vello::{Scene, kurbo::Affine};

/// How often a shown workspace's delivery is asked while the window is
/// focused or something about it needs attention: the Share panel's pace.
pub(super) const QUICK: Duration = Duration::from_secs(2);
/// …and while the window is in the background with nothing to attend to.
pub(super) const SLOW: Duration = Duration::from_secs(10);
/// The mark's width in its header: a tab strip button's.
pub(super) const MARK_W: f32 = theme::TAB_NEW_W;
/// The mark's tooltip, among the window's tooltip keys.
const TIP: u64 = 11;

/// What this window knows for its delivery marks.
#[derive(Default)]
pub(super) struct DeliveryMarks {
    /// Each shown pane whose document is in a shared workspace this person
    /// is a member of, with that workspace and document as the Store names
    /// them, as of the last frame.
    shown: Vec<(PanePath, StoreWorkspaceId, StoreDocumentId)>,
    /// When each shown workspace is next asked.
    due: BTreeMap<StoreWorkspaceId, Instant>,
    /// The window is in the background.
    unfocused: bool,
    /// What the log was last told about each shown workspace's delivery:
    /// `None` once asked and not yet answered. A line is written when the
    /// mark starts asking and whenever the answer's state moves, never per
    /// question.
    said: BTreeMap<StoreWorkspaceId, Option<DeliveryState>>,
}

impl DeliveryMarks {
    /// Each shown workspace once, in a stable order.
    fn workspaces(&self) -> Vec<StoreWorkspaceId> {
        let mut workspaces: Vec<_> = self.shown.iter().map(|(_, w, _)| *w).collect();
        workspaces.sort_unstable();
        workspaces.dedup();
        workspaces
    }

    /// When the window must next wake to ask: the earliest due question,
    /// and nothing while no shared document is shown. Its own clock, so a
    /// window-wide poll fallback being cleared never stops the marks.
    pub(super) fn deadline(&self) -> Option<Instant> {
        if self.shown.is_empty() {
            return None;
        }
        self.due.values().min().copied()
    }
}

/// When a shown workspace is next asked after a question now: the quick
/// pace while the window is focused or something needs attention, the slow
/// one otherwise.
pub(super) fn next_ask(now: Instant, focused: bool, attention: bool) -> Instant {
    now + if focused || attention { QUICK } else { SLOW }
}

/// The sentences the mark's tooltip says: those of the Share panel's lines
/// that need attention, in the panel's order.
pub(super) fn mark_sentences(mark: &DeliveryMark) -> Vec<String> {
    let lang = crate::format::lang();
    let mut lines = Vec::new();
    if let Some(state) = mark.state {
        let key = match state {
            DeliveryState::WaitingForMember => Key::SharingDeliveryWaiting,
            DeliveryState::WaitingForWriter => Key::SharingDeliveryWaitingForWriter,
            DeliveryState::Offline => Key::SharingDeliveryOffline,
            DeliveryState::WorkingOffline => Key::SharingDeliveryWorkingOffline,
            // Never marked; worded as the panel words them all the same.
            DeliveryState::Connected => Key::SharingDeliveryConnected,
            DeliveryState::Receiving => Key::SharingDeliveryReceiving,
        };
        lines.push(t(lang, key).to_owned());
    }
    if let Some(title) = &mark.document {
        let title = if title.trim().is_empty() {
            t(lang, Key::DocUntitled)
        } else {
            title.as_str()
        };
        lines.push(fill(
            t(lang, Key::SharingDeliveryNotSyncing),
            &[koru_editor::presence::public_name(title).as_str()],
        ));
    }
    if mark.list_not_syncing {
        lines.push(t(lang, Key::SharingDeliveryListNotSyncing).to_owned());
    }
    lines
}

impl MainView {
    /// Which shown panes carry a shared document this person is a member
    /// of, read once per frame from the workspace; the delivery question is
    /// asked for exactly their workspaces. Called where presence is.
    pub(super) fn refresh_delivery_marks(&mut self, workspace: &Workspace) {
        let shown: Vec<(PanePath, StoreWorkspaceId, StoreDocumentId)> =
            if self.profile_wait_visible() {
                Vec::new()
            } else {
                self.panes
                    .leaf_rects(self.content())
                    .into_iter()
                    .filter(|(_, rect)| rect.w > 0.0 && rect.h > 0.0)
                    .filter_map(|(path, _)| {
                        let tab = self.panes.group(&path)?.active_tab();
                        if !super::presence::shows_accepted_document(tab) {
                            return None;
                        }
                        let scope = workspace.presence_scope_for_document(tab.document?)?;
                        Some((
                            path,
                            StoreWorkspaceId::from_uuid(scope.workspace),
                            StoreDocumentId::from_uuid(scope.document),
                        ))
                    })
                    .collect()
            };
        if shown == self.delivery_marks.shown {
            return;
        }
        let before = self.delivery_marks.workspaces();
        self.delivery_marks.shown = shown;
        let now = self.delivery_marks.workspaces();
        if now != before {
            self.workspace_controller.borrow_mut().watch_delivery(&now);
            self.delivery_marks
                .due
                .retain(|workspace, _| now.contains(workspace));
            self.delivery_marks
                .said
                .retain(|workspace, _| now.contains(workspace));
            // A workspace newly shown is asked at the next tick.
            let at = Instant::now();
            for workspace in &now {
                self.delivery_marks.due.entry(*workspace).or_insert(at);
            }
        }
    }

    /// Ask the Store about each shown workspace's delivery when it is due,
    /// and set when each is asked next. The Share panel's
    /// own question stands in for the mark's while the panel is asking
    /// about that workspace. Answers whether a question was asked.
    pub(super) fn maintain_delivery_marks(&mut self, now: Instant) -> bool {
        let workspaces = self.delivery_marks.workspaces();
        if workspaces.is_empty() {
            self.delivery_marks.due.clear();
            return false;
        }
        let panel = self
            .workspace_share
            .as_ref()
            .is_some_and(|panel| panel.asks_delivery())
            .then(|| {
                self.workspace_controller
                    .borrow()
                    .sharing
                    .active()
                    .map(|draft| draft.workspace)
            })
            .flatten();
        let focused = !self.delivery_marks.unfocused;
        let mut asked = false;
        for workspace in workspaces {
            if panel == Some(workspace) {
                self.delivery_marks.due.remove(&workspace);
                continue;
            }
            let due = *self.delivery_marks.due.entry(workspace).or_insert(now);
            if now >= due {
                self.workspace_controller
                    .borrow_mut()
                    .ask_watched_delivery(workspace);
                asked = true;
                let view = self
                    .workspace_controller
                    .borrow()
                    .sharing
                    .watched_delivery(workspace);
                let attention = view.as_ref().is_some_and(|view| view.needs_attention());
                // The next failure of the mark is read from the log: that it
                // asks at all, and each state it was answered (ids only).
                let state = view.map(|view| view.state);
                match self.delivery_marks.said.get(&workspace) {
                    None => {
                        tracing::info!(target: "koru::workspaces", %workspace, "the delivery mark asks about a shown shared workspace");
                        self.delivery_marks.said.insert(workspace, state);
                    }
                    Some(said) if *said != state => {
                        tracing::info!(target: "koru::workspaces", %workspace, state = ?state, "the delivery mark's answer moved");
                        self.delivery_marks.said.insert(workspace, state);
                    }
                    Some(_) => {}
                }
                self.delivery_marks
                    .due
                    .insert(workspace, next_ask(now, focused, attention));
            }
        }
        if asked {
            // Collect the answer at the ordinary poll. The next question
            // is woken for by `DeliveryMarks::deadline`.
            self.arm_workspaces_poll_at(now);
        }
        asked
    }

    /// The window came to the front or went to the back: in front, each
    /// shown workspace is asked again at once.
    pub(super) fn delivery_marks_focused(&mut self, focused: bool) {
        self.delivery_marks.unfocused = !focused;
        if focused {
            let at = Instant::now();
            for due in self.delivery_marks.due.values_mut() {
                *due = (*due).min(at);
            }
        }
    }

    /// The mark the pane at `path` shows, with its workspace, or `None`.
    fn delivery_mark_of(&self, path: &PanePath) -> Option<(StoreWorkspaceId, DeliveryMark)> {
        let (_, workspace, document) = self
            .delivery_marks
            .shown
            .iter()
            .find(|(shown, _, _)| shown == path)?;
        // Asked from layout too: a controller another surface holds right
        // now shows no mark this once rather than panicking.
        let mark = self
            .workspace_controller
            .try_borrow()
            .ok()?
            .sharing
            .delivery_mark(*workspace, *document)?;
        Some((*workspace, mark))
    }

    /// Whether the pane at `path` shows a mark now, wherever it fits.
    pub(super) fn delivery_mark_shown(&self, path: &PanePath) -> bool {
        self.delivery_mark_of(path).is_some()
    }

    /// Where the pane at `path` draws its mark, window space: the right end
    /// of its tab header (`MainView::header_slots`). Workspace avatars live
    /// separately in the window caption. `None` when it shows none, or when the
    /// header cannot spare the room beside its tabs.
    pub(super) fn delivery_mark_slot(&self, path: &PanePath) -> Option<Rect> {
        self.header_slots(path)?.1
    }

    fn delivery_mark_button(&self, path: &PanePath) -> Option<IconButton> {
        let slot = self.delivery_mark_slot(path)?;
        Some(IconButton::new(icons::WARNING, slot).with_state(State {
            hovered: slot.contains(self.pointer.0, self.pointer.1),
            // The glyph's heavier, "on" drawing: it stands out from the
            // strip's resting controls without a color of its own.
            active: true,
            disabled: false,
        }))
    }

    /// Draw the pane's mark, when it shows one, in the header it lives in.
    pub(super) fn draw_delivery_mark(&mut self, scene: &mut Scene, root: Affine, path: &PanePath) {
        if let Some(button) = self.delivery_mark_button(path) {
            button.draw(scene, root, &mut self.engine);
        }
    }

    /// The pane and mark under the window point `(x, y)`, if any.
    fn delivery_mark_at(&self, x: f32, y: f32) -> Option<(Rect, StoreWorkspaceId, DeliveryMark)> {
        self.delivery_marks.shown.iter().find_map(|(path, _, _)| {
            let slot = self.delivery_mark_slot(path)?;
            if !slot.contains(x, y) {
                return None;
            }
            let (workspace, mark) = self.delivery_mark_of(path)?;
            Some((slot, workspace, mark))
        })
    }

    /// Whether the pointer is on a mark, for the cursor.
    pub(super) fn delivery_mark_hovered(&self) -> bool {
        self.delivery_mark_at(self.pointer.0, self.pointer.1)
            .is_some()
    }

    /// A press on a mark opens the Share panel for its workspace. `true`
    /// when the press was on one.
    pub(super) fn delivery_mark_press(&mut self, x: f32, y: f32) -> bool {
        let Some((_, workspace, _)) = self.delivery_mark_at(x, y) else {
            return false;
        };
        if self.workspace_share.is_none() {
            self.start_workspace_sharing(koru_core::WorkspaceId::from_uuid(workspace.as_uuid()));
        }
        true
    }

    /// The mark's tooltip: the panel's sentences for what needs attention.
    pub(super) fn delivery_mark_tooltip(&self) -> Option<TooltipContent> {
        if self.menu.is_some() || self.group_drag().is_some() {
            return None;
        }
        let (slot, _, mark) = self.delivery_mark_at(self.pointer.0, self.pointer.1)?;
        Some(TooltipContent::new(TIP, slot, mark_sentences(&mark).join(" ")).wrapped())
    }
}
