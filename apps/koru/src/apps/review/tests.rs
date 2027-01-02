// SPDX-License-Identifier: MPL-2.0

//! A change a chat sent, tried and kept on a disk held in memory, with a
//! stand-in for the AI service.
//!
//! What the tests hold to: **a change is kept only when it passed both
//! checks and the call still waited**, and whatever else happened the app
//! is as it was, byte for byte.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::Duration;

use koru_ai_core::InferenceAttemptId;
use koru_ai_core::app_calls::{CHECK_LIMIT, Outcome, Private, codes, refusal};
use koru_ai_ui::AppCall;
use koru_apps::{AppStore, Entry, Files, MemoryDisk};
use koru_frond_runtime::{DocumentKind, DocumentRow, FrondWorkspaceSnapshot, WorkspaceInfo};
use koru_i18n::Lang;
use serde_json::json;

use super::*;
use crate::apps::fresh_id;
use crate::apps::starters::BLANK;

/// A title of the person's, which nothing that goes back may hold.
const TITLE: &str = "Salary talk with Ana";
/// A word in what the agent sent, which no printed value may hold.
const MARKED: &str = "Quarterly-Otter-4471";

/// An app that lists the pages and opens the one chosen.
const GOOD: &str = "export const init = () => ({});
export const onEvent = (s, e, koru) => { if (e.type === 'select') koru.openDocument(e.itemId); return s; };
export const render = (s, koru) => ({ root: { type: 'Column', children: [
  { type: 'Text', text: 'Quarterly-Otter-4471' },
  { type: 'VirtualList', id: 'pages', items: koru.documents().filter((d) => d.kind === 'page').map((d) => ({ id: d.id, label: d.title })) },
  { type: 'HostSlot', id: 'editor', slot: 'document_editor' },
] } });";

/// One that throws on a title the made-up workspace has.
const BROKEN: &str = "export const init = () => ({});
export const onEvent = (s) => s;
export const render = (s, koru) => ({ root: { type: 'Text', text: koru.documents().map((d) => d.title[0].toUpperCase()).join('') } });";

/// One that throws only on a title of the person's.
const BROKEN_HERE: &str = "export const init = () => ({});
export const onEvent = (s) => s;
export const render = (s, koru) => {
  for (const d of koru.documents()) { if (d.title.includes('Salary')) throw new Error('bad title: ' + d.title); }
  return { root: { type: 'Spacer' } };
};";

/// What stands in for the AI service.
struct Fake {
    still_waits: bool,
    claims: Cell<u32>,
    answers: RefCell<Vec<Outcome>>,
}

impl Fake {
    fn new(still_waits: bool) -> Self {
        Self {
            still_waits,
            claims: Cell::new(0),
            answers: RefCell::default(),
        }
    }

    fn only_answer(&self) -> Outcome {
        let answers = self.answers.borrow();
        assert_eq!(answers.len(), 1, "one call, one answer");
        answers[0].clone()
    }
}

impl Service for Fake {
    fn claim(&self, _call: &AppCall) -> bool {
        self.claims.set(self.claims.get() + 1);
        self.still_waits
    }

    fn answer(&self, _call: &AppCall, outcome: Outcome) {
        assert!(outcome.valid(), "an answer the worker would pass on");
        self.answers.borrow_mut().push(outcome);
    }
}

struct Rig {
    disk: MemoryDisk,
    store: AppStore,
    app: Entry,
}

impl Rig {
    fn new() -> Self {
        let disk = MemoryDisk::new();
        let store = AppStore::new(Arc::new(disk.clone()), "apps/me");
        let app = store
            .create(&fresh_id(), BLANK.draft(Lang::En), 1)
            .expect("a new app");
        Self { disk, store, app }
    }

    fn files(&self) -> Files {
        let now = self.store.read(&self.app.id).expect("still there");
        self.store
            .files(&self.app.id, now.record.version)
            .expect("its files")
    }

    fn job(&self, arguments: serde_json::Value) -> Job {
        Job {
            call: AppCall {
                attempt: InferenceAttemptId::new(),
                call: uuid::Uuid::new_v4(),
                app: self.app.id.as_str().to_owned(),
                workspace: koru_store_core::ids::WorkspaceId::new(),
                arguments: Private(arguments),
            },
            id: self.app.id.clone(),
            store: self.store.clone(),
            here: theirs(),
        }
    }

    /// Send `arguments`; what the service was told, and what the window is.
    fn send(&self, arguments: serde_json::Value, still_waits: bool) -> (Fake, Ended) {
        let fake = Fake::new(still_waits);
        let ended = run(self.job(arguments), &fake, CHECK_LIMIT);
        (fake, ended)
    }

    /// The app is as it was made: nothing was written.
    fn untouched(&self, before: &Files) {
        assert_eq!(self.store.read(&self.app.id).as_ref(), Ok(&self.app));
        assert_eq!(&self.files(), before);
        assert_eq!(self.store.versions(&self.app.id), [self.app.record.version]);
    }
}

/// The person's workspace: a folder, and a page whose title is theirs.
fn theirs() -> FrondWorkspaceSnapshot {
    FrondWorkspaceSnapshot {
        workspace: WorkspaceInfo {
            id: "w".into(),
            name: "Theirs".into(),
        },
        documents: vec![
            DocumentRow {
                id: "f".into(),
                parent_id: None,
                ordinal: 0,
                title: "Private folder".into(),
                kind: DocumentKind::Folder,
            },
            DocumentRow {
                id: "p".into(),
                parent_id: Some("f".into()),
                ordinal: 0,
                title: TITLE.into(),
                kind: DocumentKind::Page,
            },
        ],
        locale: "en".into(),
        ..FrondWorkspaceSnapshot::default()
    }
}

fn sent(script: &str, base: u64) -> serde_json::Value {
    json!({"files": {"frond.js": script}, "base_revision": base})
}

fn code(outcome: &Outcome) -> &str {
    match outcome {
        Outcome::Refused { code, .. } => code,
        Outcome::Shown { .. } => "shown",
    }
}

fn message(outcome: &Outcome) -> &str {
    match outcome {
        Outcome::Refused { message, .. } => message,
        Outcome::Shown { .. } => "",
    }
}

#[test]
fn an_app_that_passes_is_kept_and_answered_with_its_new_revision() {
    let rig = Rig::new();
    let (fake, ended) = rig.send(
        json!({
            "name": "Reading list",
            "icon": "star",
            "files": {"frond.js": GOOD},
            "base_revision": 1,
        }),
        true,
    );
    assert_eq!(fake.only_answer(), Outcome::shown(2));
    assert_eq!(fake.claims.get(), 1, "asked once, before the write");

    let now = rig.store.read(&rig.app.id).expect("kept");
    assert_eq!(now.record.revision, 2);
    assert_eq!(now.record.name, "Reading list");
    assert_eq!(now.record.icon, "star");
    // The color is the person's: a chat does not change it.
    assert_eq!(now.record.color, rig.app.record.color);
    assert_eq!(
        rig.files(),
        Files::from([("frond.js".to_owned(), GOOD.as_bytes().to_vec())])
    );

    // The window is given the app as it is now, for the chat's next message.
    let kept = ended.kept.as_ref().expect("the change was kept");
    assert_eq!(kept.revision, 2);
    assert_eq!(kept.name, "Reading list");
    assert_eq!(kept.files["frond.js"], GOOD);
    assert!(!ended.disk_refused);
    // And what it is given prints none of the app.
    assert!(!format!("{ended:?}").contains(MARKED));
    assert!(!format!("{:?}", fake.only_answer()).contains(MARKED));
}

#[test]
fn a_name_and_an_icon_that_are_not_sent_stay() {
    let rig = Rig::new();
    let (fake, _) = rig.send(sent(GOOD, 1), true);
    assert_eq!(fake.only_answer(), Outcome::shown(2));
    let now = rig.store.read(&rig.app.id).expect("kept");
    assert_eq!(now.record.name, rig.app.record.name);
    assert_eq!(now.record.icon, rig.app.record.icon);
}

#[test]
fn an_app_that_fails_is_never_kept_and_is_told_what_failed() {
    let rig = Rig::new();
    let before = rig.files();
    let (fake, ended) = rig.send(sent(BROKEN, 1), true);
    let answer = fake.only_answer();
    assert_eq!(code(&answer), codes::INVALID);
    let said = message(&answer);
    assert!(said.contains("made-up workspace"), "{said}");
    assert!(
        said.contains("script_threw at frond.js:3 during render"),
        "{said}"
    );
    assert!(said.contains("Nothing was saved."), "{said}");
    assert_eq!(fake.claims.get(), 0, "nothing to write: nothing is claimed");
    assert_eq!(ended.kept, None);
    rig.untouched(&before);
}

#[test]
fn what_fails_over_the_person_s_workspace_goes_back_without_a_title() {
    let rig = Rig::new();
    let before = rig.files();
    let (fake, _) = rig.send(sent(BROKEN_HERE, 1), true);
    let answer = fake.only_answer();
    assert_eq!(code(&answer), codes::INVALID);
    let said = message(&answer);
    assert!(
        said.contains("- script_threw at frond.js:4 during render"),
        "{said}"
    );
    for word in ["Salary", "Ana", "bad title", "Private folder", "Theirs"] {
        assert!(!said.contains(word), "{word} went back: {said}");
    }
    rig.untouched(&before);
}

#[test]
fn what_is_not_an_app_is_refused_before_anything_is_tried() {
    let rig = Rig::new();
    let before = rig.files();
    for (arguments, word) in [
        (json!({"files": {"frond.js": GOOD}}), "base_revision"),
        (json!({"base_revision": 1}), "files"),
        (
            json!({"files": {"frond.js": GOOD, "../frond.js": GOOD}, "base_revision": 1}),
            "../frond.js",
        ),
        (
            json!({"files": {"frond.js": GOOD, "manifest.json": "{}"}, "base_revision": 1}),
            "manifest.json",
        ),
        (
            json!({"files": {"app.js": GOOD}, "base_revision": 1}),
            "frond.js",
        ),
        (
            json!({"files": {"frond.js": GOOD}, "base_revision": 1, "icon": "rocket"}),
            "icon",
        ),
        (
            json!({"files": {"frond.js": GOOD}, "base_revision": 1, "app": "another-app"}),
            "app",
        ),
        (
            json!({"files": {"frond.js": "x".repeat(koru_apps::MAX_APP_BYTES + 1)}, "base_revision": 1}),
            "bytes",
        ),
    ] {
        let (fake, ended) = rig.send(arguments, true);
        let answer = fake.only_answer();
        assert_eq!(code(&answer), codes::INVALID, "{word}");
        assert!(
            message(&answer).contains(word),
            "{word}: {}",
            message(&answer)
        );
        assert_eq!(fake.claims.get(), 0);
        assert_eq!(ended.kept, None);
    }
    rig.untouched(&before);
    // Nothing was written beside the app either.
    assert!(
        rig.disk
            .paths()
            .iter()
            .all(|path| path.starts_with(rig.store.dir(&rig.app.id))),
        "{:?}",
        rig.disk.paths()
    );
}

#[test]
fn a_change_made_on_an_older_revision_is_refused() {
    let rig = Rig::new();
    // The person renamed the app after the message was sent.
    let renamed = rig
        .store
        .save(
            &rig.app.id,
            1,
            koru_apps::Change {
                name: Some("Mine".into()),
                ..Default::default()
            },
            2,
        )
        .expect("a rename");
    let before = rig.files();
    let (fake, ended) = rig.send(sent(GOOD, 1), true);
    assert_eq!(fake.only_answer(), refusal(codes::STALE));
    assert_eq!(fake.claims.get(), 0);
    assert_eq!(ended.kept, None);
    assert_eq!(rig.store.read(&rig.app.id), Ok(renamed));
    assert_eq!(rig.files(), before);
}

#[test]
fn of_two_changes_on_one_revision_one_is_kept() {
    let rig = Rig::new();
    let (first, _) = rig.send(sent(GOOD, 1), true);
    assert_eq!(first.only_answer(), Outcome::shown(2));
    let second = GOOD.replace("Quarterly", "Yearly");
    let (fake, ended) = rig.send(sent(&second, 1), true);
    assert_eq!(fake.only_answer(), refusal(codes::STALE));
    assert_eq!(ended.kept, None);
    assert_eq!(rig.files()["frond.js"], GOOD.as_bytes());
    // On the revision the first answer gave, the second is kept.
    let (fake, _) = rig.send(sent(&second, 2), true);
    assert_eq!(fake.only_answer(), Outcome::shown(3));
    assert_eq!(rig.files()["frond.js"], second.as_bytes());
}

/// D8: the person cancelled, or time ran out, while the app was tried. The
/// agent was told nothing was saved, so nothing is.
#[test]
fn a_call_that_ended_while_the_app_was_tried_writes_nothing() {
    let rig = Rig::new();
    let before = rig.files();
    let (fake, ended) = rig.send(sent(GOOD, 1), false);
    assert_eq!(fake.claims.get(), 1);
    assert!(fake.answers.borrow().is_empty(), "it was answered already");
    assert_eq!(ended.kept, None);
    assert!(!ended.disk_refused);
    rig.untouched(&before);
}

#[test]
fn a_disk_that_refuses_is_said_and_the_app_is_as_it_was() {
    let rig = Rig::new();
    let before = rig.files();
    rig.disk.fail_after(0);
    let (fake, ended) = rig.send(sent(GOOD, 1), true);
    assert_eq!(fake.only_answer(), refusal(codes::NOT_SAVED));
    assert!(ended.disk_refused, "the person is told too");
    assert_eq!(ended.kept, None);
    assert_eq!(rig.store.read(&rig.app.id).as_ref(), Ok(&rig.app));
    assert_eq!(rig.files(), before);
}

#[test]
fn trying_that_runs_out_of_time_keeps_nothing() {
    let rig = Rig::new();
    let before = rig.files();
    let fake = Fake::new(true);
    let ended = run(rig.job(sent(GOOD, 1)), &fake, Duration::ZERO);
    let answer = fake.only_answer();
    assert_eq!(code(&answer), codes::TOO_SLOW);
    assert!(message(&answer).contains("Nothing was saved."));
    assert_eq!(fake.claims.get(), 0);
    assert_eq!(ended.kept, None);
    rig.untouched(&before);
}

#[test]
fn an_app_deleted_meanwhile_is_not_open() {
    let rig = Rig::new();
    rig.store.remove(&rig.app.id).expect("deleted");
    let (fake, ended) = rig.send(sent(GOOD, 1), true);
    assert_eq!(fake.only_answer(), refusal(codes::NOT_OPEN));
    assert_eq!(ended.kept, None);
    assert!(
        rig.store.read(&rig.app.id).is_err(),
        "and is not made again"
    );
}

#[test]
fn an_app_is_given_to_a_chat_as_its_record_and_its_files() {
    let rig = Rig::new();
    let state = kept(&rig.store, &rig.app.id).expect("a new app is text");
    assert_eq!(state.revision, 1);
    assert_eq!(state.name, rig.app.record.name);
    assert_eq!(state.icon, rig.app.record.icon);
    assert!(state.files.contains_key("frond.js"));
    // Koru's own file is not the agent's to send back.
    assert!(!state.files.contains_key("manifest.json"));
    // What it is given is an app it can send back as it is.
    let (fake, _) = rig.send(
        json!({"files": state.files, "base_revision": state.revision}),
        true,
    );
    assert_eq!(fake.only_answer(), Outcome::shown(2));
    // A file that is not text is no app a chat can be given.
    let mut files = rig.files();
    files.insert("frond.js".into(), vec![0xFF, 0xFE]);
    assert_eq!(state_of(&rig.app, &files), None);
}

fn state_of(entry: &Entry, files: &Files) -> Option<koru_ai_core::app_calls::AppState> {
    state(entry, files)
}
