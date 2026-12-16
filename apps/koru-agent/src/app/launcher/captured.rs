// SPDX-License-Identifier: MPL-2.0

//! **What is made in the overlay itself**: a task, which is on the disk before
//! the overlay closes and is confirmed when the Store has it, and a document
//! with a name, which the overlay waits for.
//!
//! Where a window can float without taking the keyboard, a task is confirmed
//! in one ([`ToastWindowHost`](crate::toast_window::ToastWindowHost)).
//! Elsewhere the overlay itself says it, and closes.

use std::time::Duration;

use koru_draw::icons;
use koru_i18n::{Key as Word, fill, t};
use koru_search_ui::Progress;
use koru_ui::toast::{Outcome, Toast};

use super::*;
use crate::capture_spool::{Due, TaskCapture};
use crate::document_save::DocumentSave;
use crate::global_input::TargetDisplay;
use crate::task_capture::{Receipt, TakenBack};
use crate::toast_window::display_in_front;

/// How long a task may take before the person is told that it is safe here
/// and will be in Tasks later.
const NOTICE_AFTER: Duration = Duration::from_secs(3);
/// How long the overlay says that a task is saved, and that it is only on the
/// disk yet, before it closes.
const SAID_SAVED: Duration = Duration::from_secs(1);
const SAID_WAITING: Duration = Duration::from_secs(4);
/// The longest part of a title a message repeats.
const TITLE_MOST: usize = 60;

/// What was made here and what is still owed for it.
#[derive(Default)]
pub(in crate::app) struct Made {
    expected: Vec<Expected>,
    /// What the toast's *Open* and *Undo* are about.
    offered: Option<Offered>,
    /// A task being taken back.
    undoing: Option<Offered>,
    /// When the overlay has said what there was to say.
    overlay_until: Option<Instant>,
    /// A document the overlay is waiting for, and its workspace.
    document: Option<(Home, DocumentSave)>,
}

/// A task on its way to the Store.
struct Expected {
    id: Uuid,
    title: String,
    /// The name of the list it goes to.
    list: String,
    /// It opens in a window of its own once it is saved.
    open: bool,
    /// When to tell the person that it is safe on this computer, until that
    /// was due.
    notice: Option<Instant>,
    /// They were told.
    told: bool,
    display: Option<TargetDisplay>,
}

#[derive(Clone)]
struct Offered {
    receipt: Receipt,
    display: Option<TargetDisplay>,
}

impl Made {
    /// When the first task has taken too long without a word about it.
    fn overdue(&self) -> Option<Instant> {
        self.expected.iter().filter_map(|task| task.notice).min()
    }

    pub(in crate::app) fn deadline(&self) -> Option<Instant> {
        self.overdue().into_iter().chain(self.overlay_until).min()
    }
}

fn word(key: Word) -> &'static str {
    t(koru_i18n::current(), key)
}

fn shortened(title: &str) -> String {
    let mut short: String = title.chars().take(TITLE_MOST).collect();
    if short.len() < title.len() {
        short.truncate(short.trim_end().len());
        short.push('…');
    }
    short
}

impl Agent {
    /// Make `create` here. The overlay closes, or stays and says why.
    pub(super) fn make(&mut self, home: Home, create: Create, disposition: Disposition) {
        match create {
            Create::Task { title, due } => {
                let open = disposition == Disposition::NewWindow;
                self.capture_task(home, title, due, open);
            }
            Create::Document { title } => self.save_document(home, title),
            // Becomes an intent in `chosen`.
            Create::Ask { .. } => {}
        }
    }

    /// Write the task to the disk and hand it to the one that delivers it.
    /// When the disk refuses it the overlay stays, with the words in it.
    fn capture_task(
        &mut self,
        (profile, workspace): Home,
        title: String,
        due: Option<koru_when::When>,
        open: bool,
    ) {
        let stored = self.settings.authoritative();
        let list_id = stored
            .default_task_lists
            .get(&workspace.to_storage())
            .cloned();
        let list = defaults(&self.launching.facts, stored, Some(workspace)).task_list;
        let record = Record::new(
            profile,
            workspace,
            Captured::Task(TaskCapture {
                document_id: None,
                node_id: Uuid::new_v4(),
                title: title.clone(),
                due: due.and_then(Due::of),
                list_id,
            }),
        );
        if let Err(error) = self.launching.spool.write(&record) {
            tracing::warn!(error = %error.kind(), "a task could not be kept");
            self.warn_in_overlay(word(Word::LchNotKept));
            return;
        }
        self.launching.made.expected.push(Expected {
            id: record.id,
            title,
            list,
            open,
            notice: Some(Instant::now() + NOTICE_AFTER),
            told: false,
            // The overlay is in front: this is the display it is on.
            display: display_in_front(),
        });
        if let Some(captures) = &self.launching.captures {
            captures.save(record);
        }
        if self.launching.toasts {
            self.close_overlay();
        } else {
            self.say_in_overlay(icons::CLOCK, word(Word::LchSaving).to_owned(), None);
        }
    }

    fn warn_in_overlay(&mut self, words: &str) {
        if let Some(surface) = self.overlay.as_mut() {
            surface.set_progress(None);
            surface.set_host_warning(Some(words.to_owned()));
        }
    }

    /// Say it in the overlay, which closes after `then`, or at any key.
    fn say_in_overlay(&mut self, glyph: char, words: String, then: Option<Duration>) {
        self.launching.made.overlay_until = then.map(|then| Instant::now() + then);
        if let Some(surface) = self.overlay.as_mut() {
            surface.set_host_warning(None);
            surface.set_progress(Some(Progress::Said { glyph, words }));
        }
    }

    /// Whether the overlay is only there to say something.
    fn overlay_is_saying(&self) -> bool {
        self.overlay
            .as_ref()
            .is_some_and(|surface| matches!(surface.progress(), Some(Progress::Said { .. })))
    }

    /// Whether the Agent's one window is the toast now. Voice and the overlay
    /// come before it.
    pub(in crate::app) fn shows_a_toast(&self) -> bool {
        self.toast_window.visible() && self.overlay.is_none() && !self.voice_window.visible()
    }

    /// Float `toast`, unless something of Koru's is on the screen already: the
    /// Launcher shows the task itself, and Voice is listening.
    fn float(
        &mut self,
        toast: Toast,
        offered: Option<Offered>,
        display: Option<TargetDisplay>,
    ) -> bool {
        if !self.launching.toasts || self.overlay.is_some() || self.voice_window.visible() {
            return false;
        }
        self.launching.made.offered = offered;
        self.toast_window.show(toast, display);
        true
    }

    pub(in crate::app) fn dismiss_toast(&mut self) -> bool {
        self.launching.made.offered = None;
        self.toast_window.dismiss()
    }

    pub(in crate::app) fn capture_said(&mut self, event: CaptureEvent) -> bool {
        // Ids only: what was captured is nobody's business but its writer's.
        self.routing_log.event(format_args!("capture {event:?}"));
        match event {
            CaptureEvent::Saved(receipt) => self.task_saved(*receipt),
            // Its file is still here, which is what the person was or will be
            // told.
            CaptureEvent::SetAside(_) => return false,
            CaptureEvent::TakenBack(id, outcome) => self.task_taken_back(id, outcome),
        }
        true
    }

    fn task_saved(&mut self, receipt: Receipt) {
        let expected = &mut self.launching.made.expected;
        let found = expected.iter().position(|task| task.id == receipt.id);
        // Without one it was left by an earlier Agent: it is in Tasks, and
        // nobody is waiting to hear it.
        let Some(task) = found.map(|at| expected.remove(at)) else {
            self.refresh_recent();
            return;
        };
        // Not once they were told it would be in Tasks later: by then they are
        // at something else, and a window would come out of nowhere.
        if task.open && !task.told {
            return self.open_task(&receipt);
        }
        let list = match receipt.list {
            Some(_) => task.list,
            None => word(Word::HomeInbox).to_owned(),
        };
        if self.overlay_is_saying() {
            let words = fill(word(Word::LchSavedTo), &[&list]);
            return self.say_in_overlay(icons::CHECK, words, Some(SAID_SAVED));
        }
        self.refresh_recent();
        if task.told && !task.open {
            return;
        }
        let words = fill(word(Word::LchTaskSaved), &[&shortened(&task.title), &list]);
        let open = Some(word(Word::ReminderNotificationOpen));
        let toast = Toast::new(words, open, Instant::now())
            .with_secondary(word(Word::TrashUndo))
            .with_leading_icon(icons::CHECK);
        let display = task.display;
        self.float(toast, Some(Offered { receipt, display }), display);
    }

    fn refresh_recent(&mut self) {
        if let Some(surface) = self.overlay.as_mut() {
            surface.revisit();
        }
    }

    /// The task in a window of its own, once the overlay is out of the way.
    fn open_task(&mut self, receipt: &Receipt) {
        let home = (receipt.profile, receipt.workspace);
        let intent = LauncherIntent::OpenStandaloneTask {
            place: place(home),
            document: receipt.document.to_storage(),
            node: receipt.node().to_storage(),
        };
        let chosen = Chosen::Start(home, Uuid::new_v4(), intent);
        if self.overlay_is_saying() {
            self.leave_overlay_for(chosen);
        } else {
            self.open_chosen(chosen);
        }
    }

    fn task_taken_back(&mut self, id: Uuid, outcome: TakenBack) {
        let undoing = self.launching.made.undoing.take();
        let Some(undoing) = undoing.filter(|task| task.receipt.id == id) else {
            return;
        };
        self.refresh_recent();
        let now = Instant::now();
        let display = undoing.display;
        let open = Some(word(Word::ReminderNotificationOpen));
        let still_there =
            |words| Toast::new(word(words).to_owned(), open, now).with_leading_icon(icons::WARNING);
        let (toast, offered) = match outcome {
            TakenBack::Removed => (
                Toast::new(word(Word::LchTaskRemoved).to_owned(), None, now)
                    .with_leading_icon(icons::CHECK),
                None,
            ),
            TakenBack::Changed => (still_there(Word::LchTaskKept), Some(undoing)),
            TakenBack::Failed => (still_there(Word::LchTaskNotRemoved), Some(undoing)),
        };
        self.float(toast, offered, display);
    }

    /// A press on the toast.
    pub(in crate::app) fn toast_pressed(&mut self, outcome: Outcome) -> bool {
        if outcome == Outcome::Miss {
            return false;
        }
        let offered = self.launching.made.offered.take();
        self.toast_window.dismiss();
        match (outcome, offered) {
            (Outcome::Action, Some(offered)) => self.open_task(&offered.receipt),
            (Outcome::Secondary, Some(offered)) => {
                if let Some(captures) = &self.launching.captures {
                    captures.take_back(offered.receipt.clone());
                }
                self.launching.made.undoing = Some(offered);
            }
            _ => {}
        }
        true
    }

    /// What is due: a task that is taking long, and an overlay that has said
    /// what it had to say.
    pub(in crate::app) fn maintain_made(&mut self, now: Instant) -> bool {
        let mut changed = self.toast_window.maintain(now);
        if self.voice_window.visible() {
            changed |= self.dismiss_toast();
        }
        let until = self.launching.made.overlay_until;
        if until.is_some_and(|until| now >= until) {
            self.launching.made.overlay_until = None;
            if self.overlay_is_saying() {
                changed |= self.close_overlay();
            }
        }
        let overdue = self.launching.made.overdue();
        if overdue.is_some_and(|due| now >= due) {
            let mut late = Vec::new();
            let mut display = None;
            for task in &mut self.launching.made.expected {
                if task.notice.take_if(|due| now >= *due).is_some() {
                    late.push(task.id);
                    display = task.display;
                }
            }
            let words = word(Word::LchSavedHere).to_owned();
            let told = if self.overlay_is_saying() {
                self.say_in_overlay(icons::CLOCK, words, Some(SAID_WAITING));
                true
            } else {
                let toast = Toast::new(words, None, Instant::now())
                    .with_leading_icon(icons::CLOCK)
                    .without_close();
                self.float(toast, None, display)
            };
            for task in &mut self.launching.made.expected {
                task.told |= told && late.contains(&task.id);
            }
            changed = true;
        }
        changed
    }

    /// Whether the overlay stays whatever else is clicked or pressed.
    pub(in crate::app) fn waits_for_a_document(&self) -> bool {
        self.overlay
            .as_ref()
            .is_some_and(koru_search_ui::LauncherSurface::is_saving)
    }

    /// Make the document and keep the overlay until the Store has it.
    fn save_document(&mut self, home: Home, title: String) {
        let Some(waker) = self.event_waker.clone() else {
            return;
        };
        let started = DocumentSave::start(
            self.store_factory(),
            home.1,
            title.clone(),
            move |document, stored| {
                waker.wake(crate::event::AgentEvent::DocumentSaved { document, stored });
            },
        );
        match started {
            Ok(save) => self.wait_for_document(home, &title, save),
            Err(error) => {
                tracing::warn!(error = %error.kind(), "a document could not be saved");
                self.warn_in_overlay(word(Word::LchDocumentNotSaved));
            }
        }
    }

    fn wait_for_document(&mut self, home: Home, title: &str, save: DocumentSave) {
        let words = word(match self.store_running {
            Some(true) => Word::LchSavingDocument,
            _ => Word::LchSavingWhileStarting,
        });
        self.launching.made.document = Some((home, save));
        if let Some(surface) = self.overlay.as_mut() {
            let place = surface.workspace_name(home.1).unwrap_or_default();
            surface.set_host_warning(None);
            surface.set_progress(Some(Progress::Saving {
                title: fill(words, &[&shortened(title), &place]),
                detail: word(Word::LchClosesWhenSaved).to_owned(),
            }));
        }
    }

    /// Stop waiting. What is on its way may still arrive, and that is said.
    pub(super) fn stop_saving(&mut self) {
        if let Some((_, save)) = self.launching.made.document.take() {
            save.stop();
            self.warn_in_overlay(word(Word::LchSavingStopped));
        }
    }

    pub(in crate::app) fn document_saved(&mut self, document: DocumentId, stored: bool) -> bool {
        let waited_for = self
            .launching
            .made
            .document
            .take_if(|(_, save)| save.document == document);
        let Some((home, _)) = waited_for else {
            return false;
        };
        if !stored {
            self.warn_in_overlay(word(Word::LchDocumentNotSaved));
            return true;
        }
        let intent = LauncherIntent::OpenDocument {
            place: place(home),
            document: document.to_storage(),
        };
        self.leave_overlay_for(Chosen::Start(home, Uuid::new_v4(), intent));
        true
    }
}

#[cfg(test)]
mod tests;
