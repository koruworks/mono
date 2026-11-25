// SPDX-License-Identifier: MPL-2.0

//! **A Routine's instructions, as a note** (2026-11-24: "Don't display the
//! context of the routine in the context pane. Add a link to a note that
//! opens the tab and the user can edit it").
//!
//! The instructions live where the Routine lives, in the Bot's own
//! database: there is one copy, the Routine's objective, and the Bot edits
//! the same text with `edit_routine`. This tab opens it as a document —
//! the page a result opens as ([`ResultDocument`]): a private, in-memory
//! workspace nobody owns, built from the Markdown and exported back to it
//! — so it reads and types like a workspace document; only where it is
//! kept differs.
//!
//! **Saved by itself** (the person's choice, 2026-11-24): a moment after
//! the typing stops, and when the tab closes, at the revision it was read
//! at. A Bot's edit in between is not overwritten: the save is refused,
//! the tab reads the Routine again and shows the Bot's version, and says
//! so.
//!
//! Its link is its own: the Bot's tab may be closed while this one is open.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use koru_ai_core::bots::routines::RoutineDetailLive;
use koru_ai_core::bots::{BotCommand, BotId, BotResponse};
use koru_core::schema::WorkspaceDoc;
use koru_delegate_core::ScheduleId;
use koru_delegate_schedule::ScheduleName;
use koru_draw::ImageCache;
use koru_draw::scene;
use koru_draw::text::TextEngine;
use koru_draw::theme;
use koru_i18n::{Key as Words, Lang, t};
use koru_workspace_host::{Settings, View, WorkspaceStat};
use vello::Scene;
use vello::kurbo::Affine;
use winit::event::MouseScrollDelta;
use winit::keyboard::{Key, ModifiersState};
use winit::window::CursorIcon;

use super::link::{Answer, BotsLink, Command, Failure};
use crate::result_document::ResultDocument;

/// How long the typing has to stop before the note is saved.
const QUIET: Duration = Duration::from_millis(800);
/// How long after a save that got no answer the next one goes.
const RETRY: Duration = Duration::from_secs(5);
/// How often a note with nothing unsaved is read again, for a Bot's edit.
const RECHECK: Duration = Duration::from_secs(15);
/// The header above the page: the Routine's name and the note's state.
const HEADER_H: f32 = 72.0;

/// What the note's line under the name says.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum NoteState {
    Loading,
    Saved,
    Saving,
    /// A save got no answer; it goes again by itself.
    Unsaved,
    /// The Bot changed the instructions first: this is its version.
    ChangedByBot,
    /// The Routine is gone, or cannot be read.
    Gone,
}

/// The Routine as last read: what an edit is sent against.
#[derive(Clone)]
struct Held {
    name: ScheduleName,
    recurrence: koru_recurrence::RecurrenceRule,
    revision: u32,
    /// The instructions the owner holds, as last read or saved.
    text: String,
}

pub(crate) struct RoutineNoteView {
    pub bot: BotId,
    pub schedule: ScheduleId,
    /// The tab's own heading: the Routine's name when it was opened.
    title: String,
    root: Option<PathBuf>,
    link: Option<BotsLink>,
    started: bool,
    held: Option<Held>,
    document: Option<ResultDocument>,
    seq: u64,
    reading: Option<u64>,
    /// The save on its way: its `seq` and the text it carries.
    saving: Option<(u64, String)>,
    typed_at: Option<Instant>,
    retry_at: Option<Instant>,
    read_at: Option<Instant>,
    state: NoteState,
    viewport: (f32, f32),
    engine: TextEngine,
    lang: Lang,
}

impl RoutineNoteView {
    pub(crate) fn new(
        bot: BotId,
        schedule: ScheduleId,
        title: &str,
        root: Option<PathBuf>,
    ) -> Self {
        Self {
            bot,
            schedule,
            title: title.to_owned(),
            root,
            link: None,
            started: false,
            held: None,
            document: None,
            seq: 0,
            reading: None,
            saving: None,
            typed_at: None,
            retry_at: None,
            read_at: None,
            state: NoteState::Loading,
            viewport: (0.0, 0.0),
            engine: TextEngine::new(),
            lang: crate::format::lang(),
        }
    }

    /// A note over a link a test holds the other end of.
    #[cfg(test)]
    pub(crate) fn with_link(bot: BotId, schedule: ScheduleId, title: &str, link: BotsLink) -> Self {
        let mut view = Self::new(bot, schedule, title, None);
        view.started = true;
        view.link = Some(link);
        view
    }

    /// A selection being drawn in the page follows the pointer out of it.
    pub(crate) fn is_dragging(&self) -> bool {
        self.document
            .as_ref()
            .is_some_and(ResultDocument::is_dragging)
    }

    #[cfg(test)]
    pub(crate) fn state(&self) -> NoteState {
        self.state
    }

    /// The text on the page now, as it would be saved.
    pub(crate) fn text(&self) -> Option<String> {
        self.document.as_ref().and_then(ResultDocument::markdown)
    }

    fn link(&mut self) -> Option<&BotsLink> {
        if !self.started {
            self.started = true;
            self.link = BotsLink::start(self.root.clone());
        }
        self.link.as_ref()
    }

    fn next_seq(&mut self) -> u64 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }

    /// Read the Routine: its instructions, name, timing and revision.
    fn read(&mut self, now: Instant) -> bool {
        if self.reading.is_some() {
            return false;
        }
        let seq = self.next_seq();
        let (bot, schedule) = (self.bot, self.schedule);
        let sent = self.link().is_some_and(|link| {
            link.send(Command::ReadRoutineDetail {
                seq,
                bot,
                schedule,
                native_before: None,
            })
        });
        self.read_at = Some(now);
        if sent {
            self.reading = Some(seq);
        }
        sent
    }

    /// Whether the page holds text the owner does not.
    fn dirty(&self) -> bool {
        match (&self.held, self.text()) {
            (Some(held), Some(text)) => text.trim() != held.text.trim(),
            _ => false,
        }
    }

    /// Build the page over `text`, editable.
    fn rebuild(&mut self, text: &str) {
        let source = if text.trim().is_empty() { "\n" } else { text };
        self.document = koru_artifacts_ui::MarkdownDocument::of(source)
            .ok()
            .and_then(|document| ResultDocument::of(document.snapshot(), true));
        let (w, h) = self.viewport;
        if let Some(document) = self.document.as_mut() {
            document.set_viewport(w, (h - HEADER_H).max(0.0));
        }
    }

    /// Send the page as the Routine's instructions, at the revision read.
    fn save(&mut self, now: Instant) -> bool {
        let Some(held) = self.held.clone() else {
            return false;
        };
        let Some(text) = self.text() else {
            return false;
        };
        if text.trim() == held.text.trim() {
            self.typed_at = None;
            return false;
        }
        let seq = self.next_seq();
        let (bot, schedule) = (self.bot, self.schedule);
        let command = BotCommand::EditRoutine {
            bot_id: bot,
            schedule_id: schedule,
            expected_definition_revision: held.revision,
            expected_name: held.name.clone(),
            name: held.name,
            recurrence: held.recurrence,
            objective: Some(text.clone()),
        };
        let sent = self.link().is_some_and(|link| {
            link.send(Command::RoutineControl {
                seq,
                bot,
                schedule,
                command: Box::new(command),
            })
        });
        self.typed_at = None;
        if sent {
            self.saving = Some((seq, text));
            self.state = NoteState::Saving;
        } else {
            self.state = NoteState::Unsaved;
            self.retry_at = Some(now + RETRY);
        }
        true
    }

    /// **Answers, and what is due**: a save once the typing has stopped, a
    /// retry after a lost answer, a fresh read while nothing is unsaved.
    /// Run for every open note, in front or not, so a note left right after
    /// typing is still saved. `true` when what the tab shows changed.
    pub(crate) fn background(&mut self, now: Instant) -> bool {
        let mut changed = self.fold_answers();
        if self.held.is_none() && self.reading.is_none() && self.state == NoteState::Loading {
            changed |= self.read(now);
        }
        if self.saving.is_none() && self.reading.is_none() && self.held.is_some() {
            let quiet = self.typed_at.is_some_and(|at| now >= at + QUIET);
            let retry = self.retry_at.is_some_and(|at| now >= at);
            if quiet || retry {
                self.retry_at = None;
                changed |= self.save(now);
            } else if self.typed_at.is_none()
                && self.retry_at.is_none()
                && self.state != NoteState::Gone
                && self.read_at.is_none_or(|at| now >= at + RECHECK)
                && !self.dirty()
            {
                self.read(now);
            }
        }
        changed
    }

    /// When [`Self::background`] has something to do next.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        if self.reading.is_some() || self.saving.is_some() {
            // An answer is on its way: soon, to collect it.
            return Some(Instant::now() + Duration::from_millis(100));
        }
        [
            self.typed_at.map(|at| at + QUIET),
            self.retry_at,
            (self.state != NoteState::Gone)
                .then(|| self.read_at.map(|at| at + RECHECK))
                .flatten(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn fold_answers(&mut self) -> bool {
        let Some(link) = &self.link else {
            return false;
        };
        let mut changed = false;
        for answer in link.drain() {
            match answer {
                Answer::NativeRoutineDetail { seq, result, .. } if Some(seq) == self.reading => {
                    self.reading = None;
                    changed |= self.read_answer(result);
                }
                Answer::RoutineControl { seq, result, .. }
                    if self.saving.as_ref().is_some_and(|(asked, _)| *asked == seq) =>
                {
                    let (_, text) = self.saving.take().expect("checked just above");
                    changed |= self.save_answer(text, result);
                }
                _ => {}
            }
        }
        changed
    }

    fn read_answer(
        &mut self,
        result: Result<koru_api_client::bot_routines::Snapshot, super::routines::ReadFailure>,
    ) -> bool {
        let Ok(snapshot) = result else {
            if self.held.is_none() {
                self.state = NoteState::Gone;
            }
            return true;
        };
        let detail = snapshot.detail;
        let RoutineDetailLive::Current {
            name,
            definition_revision,
            recurrence,
            ..
        } = detail.live
        else {
            self.state = NoteState::Gone;
            return true;
        };
        let text = detail.objective.unwrap_or_default();
        let first = self.held.is_none();
        let theirs = self
            .held
            .as_ref()
            .is_some_and(|held| held.text.trim() != text.trim());
        // Typing that has not been saved is never replaced by a read: its
        // save is what finds out whether the Bot came first.
        if self.dirty() || self.typed_at.is_some() {
            return false;
        }
        self.held = Some(Held {
            name,
            recurrence,
            revision: definition_revision,
            text: text.clone(),
        });
        if first || theirs {
            self.rebuild(&text);
        }
        // Read again after a refused save, it is the Bot's version: the
        // line says so rather than *Saved*.
        if first && self.state != NoteState::ChangedByBot {
            self.state = NoteState::Saved;
        } else if theirs {
            self.state = NoteState::ChangedByBot;
        }
        true
    }

    fn save_answer(
        &mut self,
        text: String,
        result: Result<BotResponse, super::routines::control::Refusal>,
    ) -> bool {
        match result {
            Ok(BotResponse::RoutineControl { control }) => {
                if let Some(held) = self.held.as_mut() {
                    held.revision = control.definition_revision;
                    held.text = text;
                }
                self.state = if self.dirty() {
                    NoteState::Saving
                } else {
                    NoteState::Saved
                };
                if self.dirty() {
                    self.typed_at = Some(Instant::now() - QUIET);
                }
            }
            Ok(_) => {
                self.state = NoteState::Unsaved;
                self.retry_at = Some(Instant::now() + RETRY);
            }
            Err(refusal) if refusal.failure == Failure::Unanswered => {
                self.state = NoteState::Unsaved;
                self.retry_at = Some(Instant::now() + RETRY);
            }
            Err(_) => {
                // Refused: the Routine moved on (the Bot edited it, or it
                // was deleted). Read it again and show what it is now.
                self.held = None;
                self.state = NoteState::Loading;
                self.document = None;
                self.reading = None;
                self.read(Instant::now());
                self.state = NoteState::ChangedByBot;
            }
        }
        true
    }

    /// The line under the name.
    fn state_words(&self) -> &'static str {
        t(
            self.lang,
            match self.state {
                NoteState::Loading => Words::BotsRoutineNoteLoading,
                NoteState::Saved => Words::BotsRoutineNoteSaved,
                NoteState::Saving => Words::BotsRoutineNoteSaving,
                NoteState::Unsaved => Words::BotsRoutineNoteUnsaved,
                NoteState::ChangedByBot => Words::BotsRoutineNoteChangedByBot,
                NoteState::Gone => Words::BotsRoutineNoteGone,
            },
        )
    }

    /// Whatever was typed and not yet saved goes now: the tab is closing.
    fn flush(&mut self) {
        if self.saving.is_none() && self.dirty() {
            self.save(Instant::now());
        }
    }

    fn typed(&mut self) {
        self.typed_at = Some(Instant::now());
        if matches!(self.state, NoteState::Saved | NoteState::ChangedByBot) {
            self.state = NoteState::Saving;
        }
    }
}

impl Drop for RoutineNoteView {
    /// The link's thread still answers what was queued before it was let
    /// go, so the last edit is sent rather than dropped with the tab.
    fn drop(&mut self) {
        self.flush();
    }
}

impl View for RoutineNoteView {
    fn key(
        &mut self,
        _ws: &mut WorkspaceDoc,
        key: &Key,
        text: Option<&str>,
        mods: ModifiersState,
    ) -> bool {
        let Some(document) = self.document.as_mut() else {
            return false;
        };
        let handled = document.key(key, text, mods);
        if handled {
            self.typed();
        }
        handled
    }

    fn mouse_down(&mut self, _ws: &mut WorkspaceDoc, x: f32, y: f32, ctrl: bool) -> bool {
        match self.document.as_mut() {
            Some(document) if y >= HEADER_H => document.mouse_down(x, y - HEADER_H, ctrl),
            _ => false,
        }
    }

    fn mouse_move(&mut self, x: f32, y: f32) -> bool {
        match self.document.as_mut() {
            Some(document) if y >= HEADER_H || document.is_dragging() => {
                document.mouse_move(x, y - HEADER_H)
            }
            _ => false,
        }
    }

    fn mouse_up(&mut self, _ws: &mut WorkspaceDoc) -> bool {
        self.document.as_mut().is_some_and(ResultDocument::mouse_up)
    }

    fn mouse_double_click(&mut self, _ws: &WorkspaceDoc, x: f32, y: f32) -> bool {
        match self.document.as_mut() {
            Some(document) if y >= HEADER_H => document.mouse_double_click(x, y - HEADER_H),
            _ => false,
        }
    }

    fn set_mods(&mut self, mods: ModifiersState) {
        if let Some(document) = self.document.as_mut() {
            document.set_mods(mods);
        }
    }

    fn scroll_by(&mut self, delta: MouseScrollDelta) {
        if let Some(document) = self.document.as_mut() {
            document.scroll_by(delta);
        }
    }

    fn set_viewport(&mut self, w: f32, h: f32) {
        self.viewport = (w, h);
        if let Some(document) = self.document.as_mut() {
            document.set_viewport(w, (h - HEADER_H).max(0.0));
        }
    }

    fn cursor_icon(&self) -> CursorIcon {
        self.document
            .as_ref()
            .map_or(CursorIcon::Default, ResultDocument::cursor_icon)
    }

    /// Not the window's document: nothing there changes this note.
    fn adopt(&mut self, _ws: &WorkspaceDoc) {}

    fn reseat(&mut self, _ws: &WorkspaceDoc) {}

    fn invalidate(&mut self) {
        if let Some(document) = self.document.as_mut() {
            document.invalidate();
        }
    }

    fn set_workspace_stats(&mut self, _stats: Vec<WorkspaceStat>) -> bool {
        false
    }

    fn animating(&self) -> bool {
        self.document
            .as_ref()
            .is_some_and(ResultDocument::is_animating)
    }

    fn maintenance_deadline(&self) -> Option<Instant> {
        self.deadline()
    }

    fn maintain(&mut self, _ws: &mut WorkspaceDoc, now: Instant) -> bool {
        self.background(now)
    }

    fn draw(
        &mut self,
        scene_out: &mut Scene,
        _ws: &koru_workspace::Workspace,
        images: &ImageCache,
        root: Affine,
        caret_on: bool,
        pointer: (f32, f32),
    ) {
        let (w, h) = self.viewport;
        let p = theme::p();
        scene::fill(scene_out, root, p.pane_bg, &scene::rect(0.0, 0.0, w, h));
        // The header sits over the page's own column, so the name lines up
        // with the text under it.
        let (x, column) = ResultDocument::text_column(w);
        let title =
            self.engine
                .simple_layout_wrapped(&self.title, theme::role::title(), column.max(1.0));
        scene::draw_layout_first_line(scene_out, root, &title, x, 20.0, Some(p.text));
        let caption = format!(
            "{} · {}",
            t(self.lang, Words::BotsRoutineInstructions),
            self.state_words()
        );
        let caption = self.engine.simple_layout(&caption, theme::role::meta());
        scene::draw_layout(scene_out, root, &caption, x, 46.0, Some(p.text_dim));
        if let Some(document) = self.document.as_mut() {
            document.set_viewport(w, (h - HEADER_H).max(0.0));
            scene_out.push_clip_layer(
                vello::peniko::Fill::NonZero,
                root,
                &vello::kurbo::Rect::new(0.0, HEADER_H as f64, w as f64, h as f64),
            );
            document.draw(
                scene_out,
                images,
                root * Affine::translate((0.0, HEADER_H as f64)),
                caret_on,
                (pointer.0, pointer.1 - HEADER_H),
            );
            scene_out.pop_layer();
        }
    }

    fn restore(&mut self, _ws: &koru_workspace::Workspace, _settings: &Settings) {}

    fn capture(&self, _settings: &mut Settings) {}
}
