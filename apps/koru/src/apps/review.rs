// SPDX-License-Identifier: MPL-2.0

//! A change to an app that a chat sent: tried, kept and answered.
//!
//! The window takes a `save_app` call (`mainview/app_calls.rs`), settles on
//! its own thread what only it knows (that the app is open here), and hands
//! the rest to [`run`], **away from the window**: trying an app runs its
//! script for as long as ten seconds, and keeping it writes the disk.
//!
//! In order, and each one ends the call when it fails:
//!
//! 1. What was sent is read and held to what an app may be.
//! 2. The revision it names is the one the app is at.
//! 3. The app is tried over a made-up workspace in every language, then over
//!    the workspace it is shown in (`koru_frond_runtime::check::review`).
//! 4. **The service is asked whether the call still waits.** A call that
//!    ended, because the person cancelled or time ran out, was already
//!    answered *nothing was saved*. So nothing is written unless the service
//!    says the call is this window's to finish.
//! 5. The app is written, under the store's lock, against the same
//!    revision. Two changes at once: one is kept and the other is told the
//!    app changed.
//! 6. The window answers: shown, with the new revision.
//!
//! **A broken app is never kept, so it is never shown**: the tab shows what
//! the store holds, and a change reaches the store only past step 3.
//!
//! **Nothing of the app or of the workspace is logged**: the ids of the turn
//! and the call, the code of the answer, and how long it took. What goes
//! back to the agent about the person's own workspace is a place in the
//! script and never a title (`Review::problems`).

use std::sync::Arc;
use std::time::{Duration, Instant};

use koru_ai_core::app_calls::{AppState, MAX_MESSAGE_BYTES, Outcome, codes, refusal};
use koru_ai_ui::{AppCall, AppCallDoor};
use koru_apps::{AppId, AppStore, Entry, Files, MANIFEST_FILE, Sent, StoreError};
use koru_frond_runtime::check::{self, Tongue};
use koru_frond_runtime::{FrondWorkspaceSnapshot, MemoryFrondSource};
use koru_i18n::Lang;

/// One call, and everything the work needs that only the window has.
pub(crate) struct Job {
    pub call: AppCall,
    pub id: AppId,
    pub store: AppStore,
    /// The workspace the app is shown in, as the app is let read it.
    pub here: FrondWorkspaceSnapshot,
}

/// The AI service, as this work needs it. A test stands in for it.
pub(crate) trait Service {
    /// Whether the call still waits. When it does, the service holds it for
    /// this window's answer.
    fn claim(&self, call: &AppCall) -> bool;
    fn answer(&self, call: &AppCall, outcome: Outcome);
}

impl Service for AppCallDoor {
    fn claim(&self, call: &AppCall) -> bool {
        AppCallDoor::claim(self, call)
    }

    fn answer(&self, call: &AppCall, outcome: Outcome) {
        AppCallDoor::answer(self, call, outcome);
    }
}

/// What the window is told when the work is done.
#[derive(Debug, PartialEq)]
pub(crate) struct Ended {
    pub id: AppId,
    /// The app as it is now, where the change was kept: what the chat's
    /// next message starts from.
    pub kept: Option<Arc<AppState>>,
    /// The app passed and the disk refused it. The person is told.
    pub disk_refused: bool,
}

enum End {
    Kept(Entry, Files, Vec<String>),
    Refused(Outcome),
    /// The call ended before anything was written. It was answered already.
    Left,
}

/// An app as a chat is given it: its record and the files of the version in
/// use. `None` when a file is not text, which no app Koru wrote has.
pub(crate) fn state(entry: &Entry, files: &Files) -> Option<AppState> {
    let files = files
        .iter()
        .map(|(path, bytes)| Some((path.clone(), String::from_utf8(bytes.clone()).ok()?)))
        .collect::<Option<_>>()?;
    let state = AppState {
        revision: entry.record.revision,
        name: entry.record.name.clone(),
        icon: entry.record.icon.clone(),
        files,
    };
    state.valid().then_some(state)
}

/// [`state`] of the app as the store holds it now.
pub(crate) fn kept(store: &AppStore, id: &AppId) -> Option<AppState> {
    let entry = store.read(id).ok()?;
    let files = store.files(id, entry.record.version).ok()?;
    state(&entry, &files)
}

/// A refusal in words of the window's own, within what an answer may hold.
fn refused(code: &'static str, mut words: String) -> Outcome {
    if words.len() > MAX_MESSAGE_BYTES {
        let mut end = MAX_MESSAGE_BYTES;
        while !words.is_char_boundary(end) {
            end -= 1;
        }
        words.truncate(end);
    }
    Outcome::refused(code, words)
}

/// Try, keep and answer one call. `limit` is how long the trying may take.
pub(crate) fn run(job: Job, service: &dyn Service, limit: Duration) -> Ended {
    let began = Instant::now();
    let Job {
        call,
        id,
        store,
        here,
    } = job;
    let end = settle(&call, &id, &store, &here, service, began + limit);
    let mut ended = Ended {
        id,
        kept: None,
        disk_refused: false,
    };
    let outcome = match end {
        End::Left => {
            tracing::info!(
                target: "koru::apps",
                event = "app_call.left",
                attempt = %call.attempt,
                call = %call.call,
                elapsed_ms = began.elapsed().as_millis() as u64,
                "an app call ended before the app was written, and nothing was"
            );
            return ended;
        }
        End::Kept(entry, files, notes) => {
            let revision = entry.record.revision;
            ended.kept = state(&entry, &files).map(Arc::new);
            Outcome::Shown { revision, notes }
        }
        End::Refused(outcome) => {
            ended.disk_refused =
                matches!(&outcome, Outcome::Refused { code, .. } if code == codes::NOT_SAVED);
            outcome
        }
    };
    tracing::info!(
        target: "koru::apps",
        event = "app_call.answered",
        attempt = %call.attempt,
        call = %call.call,
        outcome = ?outcome,
        elapsed_ms = began.elapsed().as_millis() as u64,
        "the window answered an app call"
    );
    service.answer(&call, outcome);
    ended
}

fn settle(
    call: &AppCall,
    id: &AppId,
    store: &AppStore,
    here: &FrondWorkspaceSnapshot,
    service: &dyn Service,
    until: Instant,
) -> End {
    let sent = match Sent::parse(&call.arguments.0) {
        Ok(sent) => sent,
        Err(words) => {
            return End::Refused(refused(
                codes::INVALID,
                format!("{words} Nothing was saved."),
            ));
        }
    };
    let entry = match store.read(id) {
        Ok(entry) => entry,
        // Deleted since the message was sent.
        Err(StoreError::Missing) => return End::Refused(refusal(codes::NOT_OPEN)),
        Err(_) => return End::Refused(refusal(codes::NOT_SAVED)),
    };
    // Before the trying, which is the long part. The store asks again under
    // its lock: this one only saves ten seconds.
    if entry.record.revision != sent.base_revision {
        return End::Refused(refusal(codes::STALE));
    }

    let source = MemoryFrondSource::default();
    for (path, bytes) in &sent.files {
        // What was sent was a string: it is text.
        source.write(path, &String::from_utf8_lossy(bytes));
    }
    let name = sent.name.as_deref().unwrap_or(&entry.record.name);
    let manifest = koru_apps::manifest(id, name, entry.record.version + 1);
    source.write(MANIFEST_FILE, &String::from_utf8_lossy(&manifest));
    let tongues = Lang::ALL.map(|lang| Tongue {
        tag: lang.tag(),
        rtl: lang.is_rtl(),
    });
    let review = check::review(&source, &tongues, here, until);
    if review.slow {
        return End::Refused(refused(
            codes::TOO_SLOW,
            "Koru tried the app and it did not finish in time: drawing it and pressing \
             what it shows took too long. Nothing was saved. Make it do less each time \
             it draws."
                .into(),
        ));
    }
    if !review.passed() {
        let words = review
            .problems()
            .unwrap_or_else(|| "The app did not pass Koru's checks.".into());
        return End::Refused(refused(
            codes::INVALID,
            format!("{words}Nothing was saved. Fix it and send the whole app again."),
        ));
    }

    if !service.claim(call) {
        return End::Left;
    }
    let notes = review.notes();
    let files = sent.files.clone();
    match store.save(id, sent.base_revision, sent.change(), crate::apps::now_ms()) {
        Ok(entry) => End::Kept(entry, files, notes),
        Err(StoreError::Stale { .. }) => End::Refused(refusal(codes::STALE)),
        Err(error) => {
            // Not the path: it can hold a person's name.
            tracing::warn!(
                target: "koru::apps",
                reason_code = "save_failed",
                error = %error,
                "an app a chat sent could not be written"
            );
            End::Refused(refusal(codes::NOT_SAVED))
        }
    }
}

#[cfg(test)]
mod tests;
