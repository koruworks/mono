// SPDX-License-Identifier: MPL-2.0

//! The work on a person's apps that touches the disk, done away from the
//! window.
//!
//! Listing reads every app's folder, a save writes one, and a delete asks
//! Windows to move one to the Recycle Bin. None of that may hold up a
//! window, so a window asks for it here and is woken when it is done.
//!
//! **One thread, one thing at a time, in the order asked.** A rename and the
//! list that follows it cannot pass each other, so the list a window is
//! given last is the newest. The thread is started by the first thing asked
//! and ends when the window goes.

use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};

use koru_apps::{AppId, Change, Draft, Entry, Listed, StoreError};

use super::Shelf;
use crate::frond_view::Wake;

/// Something to do to the apps of the window's profile.
#[derive(Debug)]
pub(crate) enum Work {
    /// Read what apps there are.
    List,
    /// Make a new app.
    Create { id: AppId, draft: Draft },
    /// Call an app something else. `base` is the revision the person was
    /// looking at when they asked.
    Rename { id: AppId, base: u64, name: String },
    /// Make a copy of an app, called `name`.
    Duplicate {
        from: AppId,
        to: AppId,
        name: String,
    },
    /// Move an app to the Recycle Bin.
    Delete { id: AppId },
    /// Keep the workspace an app was opened with in a window of its own:
    /// what its pin opens.
    Keep { id: AppId, workspace: String },
    /// Read an app whole, for the chat that is open over it: what its
    /// agent is given to change.
    Files { id: AppId },
    /// Write the taskbar's picture of an app, if it is not there yet.
    Icon {
        id: AppId,
        look: String,
        bytes: Vec<u8>,
    },
}

/// What came of it.
#[derive(Debug, PartialEq)]
pub(crate) enum Done {
    Listed(Vec<Listed>),
    Created(Result<Entry, StoreError>),
    Renamed(Result<Entry, StoreError>),
    Duplicated(Result<Entry, StoreError>),
    Deleted(AppId, Result<(), StoreError>),
    /// An app as a chat is given it. `None` when it cannot be read.
    Files(AppId, Option<koru_ai_core::app_calls::AppState>),
    /// Where the picture is, for the taskbar to be told.
    Icon(Result<std::path::PathBuf, StoreError>),
}

type Finished = Arc<Mutex<Vec<Done>>>;

pub(crate) struct Desk {
    shelf: Shelf,
    finished: Finished,
    wake: Wake,
    /// Where work is sent. `None` until something is asked, and in a test
    /// that does the work where it stands.
    queue: Option<Sender<Work>>,
    /// Do the work on the caller's thread: a test's, over a disk that is
    /// only memory.
    inline: bool,
}

impl Desk {
    pub(crate) fn new(shelf: Shelf, wake: Wake) -> Self {
        Self {
            shelf,
            finished: Finished::default(),
            wake,
            queue: None,
            inline: false,
        }
    }

    /// Work is done before `ask` returns. For a test.
    #[cfg(test)]
    pub(crate) fn inline(shelf: Shelf) -> Self {
        Self {
            inline: true,
            ..Self::new(shelf, Arc::new(|| {}))
        }
    }

    pub(crate) fn set_wake(&mut self, wake: Wake) {
        self.wake = wake;
        // The thread holds the old one.
        self.queue = None;
    }

    /// Have `work` done. What came of it is in [`Self::take`] once the
    /// window is woken; every change is followed by the list as it is then.
    pub(crate) fn ask(&mut self, work: Work) {
        if self.inline {
            perform(&self.shelf, work, &self.finished);
            return;
        }
        let work = match self.sender() {
            Some(queue) => match queue.send(work) {
                Ok(()) => return,
                // The thread is gone. Start another and ask once more.
                Err(unsent) => unsent.0,
            },
            None => work,
        };
        self.queue = None;
        if let Some(queue) = self.sender() {
            let _ = queue.send(work);
        }
    }

    fn sender(&mut self) -> Option<&Sender<Work>> {
        if self.queue.is_none() {
            let (send, receive) = channel::<Work>();
            let (shelf, finished, wake) =
                (self.shelf.clone(), self.finished.clone(), self.wake.clone());
            std::thread::Builder::new()
                .name("koru-apps".into())
                .spawn(move || {
                    for work in receive {
                        perform(&shelf, work, &finished);
                        wake();
                    }
                })
                .ok()?;
            self.queue = Some(send);
        }
        self.queue.as_ref()
    }

    /// The apps this works on, once the window knows whose they are.
    #[cfg(windows)]
    pub(crate) fn store(&self) -> Option<koru_apps::AppStore> {
        self.shelf.store()
    }

    /// Everything finished since this was last asked, oldest first.
    pub(crate) fn take(&self) -> Vec<Done> {
        self.finished
            .lock()
            .map(|mut finished| std::mem::take(&mut *finished))
            .unwrap_or_default()
    }
}

fn perform(shelf: &Shelf, work: Work, finished: &Finished) {
    // No profile: there are no apps to list and nothing to change.
    let Some(store) = shelf.store() else {
        return;
    };
    let now = super::now_ms();
    let done = match work {
        Work::List => None,
        Work::Create { id, draft } => Some(Done::Created(store.create(&id, draft, now))),
        Work::Rename { id, base, name } => {
            let change = Change {
                name: Some(name),
                ..Change::default()
            };
            Some(Done::Renamed(store.save(&id, base, change, now)))
        }
        Work::Duplicate { from, to, name } => {
            Some(Done::Duplicated(store.duplicate(&from, &to, &name, now)))
        }
        Work::Delete { id } => {
            let result = store.remove(&id);
            Some(Done::Deleted(id, result))
        }
        Work::Keep { id, workspace } => {
            // Nothing waits on it: a pin that opens the workspace before
            // this one is the whole cost of it failing.
            let _ = store.set_last_workspace(&id, &workspace);
            None
        }
        Work::Files { id } => {
            let state = super::review::kept(&store, &id);
            Some(Done::Files(id, state))
        }
        Work::Icon { id, look, bytes } => Some(Done::Icon(store.put_icon(&id, &look, &bytes))),
    };
    let listed = Done::Listed(store.list());
    if let Ok(mut finished) = finished.lock() {
        // The list first: what a change opens is then already in it.
        finished.push(listed);
        finished.extend(done);
    }
}
