// SPDX-License-Identifier: MPL-2.0

//! The window, driven as the shell drives it, over the starter Frond that
//! ships in `examples/`, held in memory.

use std::sync::Mutex;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

use koru_core::explore::{KIND_DOCUMENT, KIND_FOLDER};
use koru_frond_runtime::MemoryFrondSource;
use koru_workspace_host::accessibility::Scope as Reach;

use super::*;

const STARTER: [(&str, &str); 3] = [
    (
        "manifest.json",
        include_str!("../../../../examples/fronds/research-lab/manifest.json"),
    ),
    (
        "frond.js",
        include_str!("../../../../examples/fronds/research-lab/frond.js"),
    ),
    (
        "locales/en.json",
        include_str!("../../../../examples/fronds/research-lab/locales/en.json"),
    ),
];

mod access;
mod app_window;
mod reload;
mod slots;
mod tab;
mod tasks;

struct Fixture {
    view: FrondPane,
    ws: WorkspaceDoc,
    source: MemoryFrondSource,
    profile: ProfileId,
    woken: Receiver<()>,
    folder: ExploreEntry,
    page: ExploreEntry,
}

fn entry(parent: Option<DocumentId>, ordinal: u32, title: &str, kind: &str) -> ExploreEntry {
    ExploreEntry {
        id: DocumentId::new(),
        parent,
        ordinal,
        title: title.into(),
        kind: kind.into(),
        mime: None,
        note: None,
        trashed_at: None,
        trashed_by: None,
    }
}

fn fixture(files: &[(&str, &str)]) -> Fixture {
    fixture_in(files, None)
}

/// In a window of its own, or in the tab of Koru's that is named.
fn fixture_in(files: &[(&str, &str)], tab: Option<u64>) -> Fixture {
    let source = MemoryFrondSource::new(files.iter().copied());
    let (wake, woken) = channel();
    let wake = Mutex::new(wake);
    let held = source.clone();
    let frond = Frond::folder(
        "koru.test".into(),
        "Test".into(),
        Arc::new(move || Box::new(held.clone())),
    );
    let wake: Wake = Arc::new(move || {
        let _ = wake.lock().unwrap().send(());
    });
    let mut view = match tab {
        Some(tab) => FrondPane::in_tab(frond, wake, tab),
        None => FrondPane::in_window(frond, wake),
    };
    view.set_viewport(900.0, 600.0);
    let folder = entry(None, 0, "Field notes", KIND_FOLDER);
    let page = entry(Some(folder.id), 0, "Interviews", KIND_DOCUMENT);
    Fixture {
        view,
        ws: WorkspaceDoc::create(WorkspaceId::new(), "t").unwrap(),
        source,
        profile: ProfileId::new(),
        woken,
        folder,
        page,
    }
}

impl Fixture {
    fn open(&mut self, workspace: WorkspaceId) {
        self.view
            .set_pane_context(Vec::new(), self.profile, Vec::new(), Some(workspace));
        let entries = vec![self.folder.clone(), self.page.clone()];
        self.view.set_entries(entries, None);
    }

    /// Follow the script until `done`. The wait is only for a script that
    /// never answers.
    fn until(&mut self, done: impl Fn(&Self) -> bool) {
        while !done(self) {
            self.woken
                .recv_timeout(Duration::from_secs(20))
                .expect("the script answers");
            self.view.maintain(&mut self.ws, Instant::now());
        }
    }

    fn row(&self, entry: &ExploreEntry) -> el::Key {
        lower::row_key("documents", &entry.id.to_storage())
    }

    fn shows(&self, entry: &ExploreEntry) -> bool {
        self.view.frame.contains(self.row(entry))
    }

    fn press(&mut self, at: el::Key) {
        let r = self.view.frame.node(at).expect("on screen").rect;
        let (x, y) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
        self.view.mouse_move(x, y);
        self.view.mouse_down(&mut self.ws, x, y, false);
        self.view.mouse_up(&mut self.ws);
    }

    fn key(&mut self, key: NamedKey) -> bool {
        self.view.key(
            &mut self.ws,
            &WinitKey::Named(key),
            None,
            ModifiersState::empty(),
        )
    }

    fn started() -> Self {
        let mut f = fixture(&STARTER);
        f.open(WorkspaceId::new());
        f.until(|f| f.shows(&f.folder));
        f
    }

    fn said(&self) -> SemanticNode {
        let mut roots = self.view.semantics(ViewSlot::from_raw(1), Reach::Whole);
        assert_eq!(roots.len(), 1, "everything hangs from one node");
        roots.remove(0)
    }
}

#[test]
fn the_starter_lists_the_workspace_and_opens_a_folder_by_its_arrow() {
    let mut f = Fixture::started();
    assert!(!f.shows(&f.page), "a folder starts shut");
    let arrow = lower::key("arrow", &["documents", &f.folder.id.to_storage()]);
    f.press(arrow);
    f.until(|f| f.shows(&f.page));
}

#[test]
fn a_press_on_a_folder_opens_it_and_puts_the_keyboard_there() {
    let mut f = Fixture::started();
    let row = f.row(&f.folder);
    f.press(row);
    f.until(|f| f.shows(&f.page));
    assert_eq!(f.view.focused_control(), Some(row));
    assert_eq!(f.view.shown_focus(), None, "no ring for a pointer");
}

#[test]
fn the_keyboard_reaches_the_list_opens_a_folder_and_picks_what_is_in_it() {
    let mut f = Fixture::started();
    // The button, the field, and then the list, which is one stop.
    for _ in 0..3 {
        assert!(f.key(NamedKey::Tab));
    }
    assert_eq!(f.view.shown_focus(), Some(f.row(&f.folder)));
    assert!(f.key(NamedKey::ArrowRight));
    f.until(|f| f.shows(&f.page));
    assert!(f.key(NamedKey::ArrowDown));
    let page = f.row(&f.page);
    assert_eq!(f.view.shown_focus(), Some(page));
    assert!(f.key(NamedKey::Enter));
    f.until(|f| f.view.child_document_request().is_some());
    let request = f.view.child_document_request().unwrap();
    assert_eq!(request.document, f.page.id);
    let node = f.view.frame.node(page).unwrap();
    assert_ne!(node.selected, Some(true), "not marked before it is open");
    assert!(f.key(NamedKey::F6));
    assert!(f.view.in_tasks());
    assert!(f.key(NamedKey::F6));
    assert_eq!(f.view.shown_focus(), Some(CLASSIC));
}

/// The process ends with its window, so the window waits for the shell to
/// have taken the request that starts the next one.
#[test]
fn leaving_asks_for_classic_koru_before_it_closes() {
    let mut f = Fixture::started();
    let workspace = f.view.scope.unwrap().1;
    f.press(CLASSIC);
    assert!(f.view.take_window_request().is_none());
    assert!(matches!(
        f.view.take_pane_request(),
        Some(PaneRequest::OpenInNewWindow(id)) if id == workspace
    ));
    assert!(matches!(
        f.view.take_window_request(),
        Some(WindowRequest::Close)
    ));
    f.press(CLASSIC);
    assert!(f.view.take_pane_request().is_none(), "asked for once");
}

#[test]
fn the_registered_shortcut_leaves() {
    let mut f = Fixture::started();
    let chord = koru_keys::registry::get(ShortcutId::ExitFrond).chord;
    let koru_keys::On::Letter(letter) = chord.on else {
        panic!("a letter");
    };
    let text = letter.to_uppercase().to_string();
    let key = WinitKey::Character(text.as_str().into());
    assert!(f.view.key(&mut f.ws, &key, Some(&text), chord.mods));
    assert!(f.view.take_pane_request().is_some());
}

#[test]
fn a_frond_that_cannot_start_says_why_and_starts_once_mended() {
    let mut files = STARTER;
    files[1].1 = "export function init() { throw new Error('mislaid') }\n\
                  export function onEvent(s) { return s }\n\
                  export function render() { return {} }";
    let mut f = fixture(&files);
    f.open(WorkspaceId::new());
    f.until(|f| f.view.faults.shown().is_some());
    let said = format!("{:?}", f.view.frame.semantics());
    assert!(
        said.contains("script_threw") && said.contains("mislaid"),
        "{said}"
    );

    f.press(COPY);
    let copied = COPIED.take().expect("copied");
    assert!(copied.contains("frond.js:1"), "{copied}");

    f.source.write("frond.js", STARTER[1].1);
    f.press(RETRY);
    f.until(|f| f.shows(&f.folder));
    assert!(f.view.faults.shown().is_none());
}

/// Nothing of the workspace that was left stays on screen, and the window
/// works again on the next one, and on the first when it comes back.
#[test]
fn another_workspace_starts_the_frond_again_with_nothing_kept() {
    let mut f = Fixture::started();
    let first = f.view.scope.unwrap().1;
    let row = f.row(&f.folder);
    f.press(row);
    for workspace in [WorkspaceId::new(), first] {
        f.view
            .set_pane_context(Vec::new(), f.profile, Vec::new(), Some(workspace));
        assert!(!f.shows(&f.folder));
        assert!(f.view.entries.is_empty());
        f.open(workspace);
        f.until(|f| f.shows(&f.folder));
        assert_eq!(f.view.frame.node(row).unwrap().selected, Some(false));
    }
}

#[test]
fn a_screen_reader_is_given_the_rows_and_no_id_twice() {
    fn ids(node: &SemanticNode, out: &mut Vec<Occurrence>) {
        out.push(node.occurrence);
        node.children.iter().for_each(|child| ids(child, out));
    }
    fn find(node: &SemanticNode, role: Role) -> Vec<&SemanticNode> {
        let mut out: Vec<_> = node.children.iter().flat_map(|c| find(c, role)).collect();
        if node.role == role {
            out.push(node);
        }
        out
    }
    let mut f = Fixture::started();
    let before = f.view.semantics_revision();
    let root = f.said();
    let mut seen = Vec::new();
    ids(&root, &mut seen);
    let count = seen.len();
    seen.sort_by_key(|id| format!("{id:?}"));
    seen.dedup();
    assert_eq!(seen.len(), count, "an id was used twice");
    let rows = find(&root, Role::ListItem);
    assert_eq!(rows.len(), 1);
    let target = rows[0].occurrence;
    assert!(
        f.view
            .accessibility_action(&mut f.ws, target, Action::Click, None)
    );
    f.until(|f| f.shows(&f.page));
    assert_ne!(f.view.semantics_revision(), before);
    assert_eq!(f.said().occurrence, root.occurrence, "the same root");
}

/// Every language Koru speaks, with every word the English one has.
#[test]
fn the_starter_speaks_every_language_koru_does() {
    let locale = |tag: &str| -> Option<&str> {
        Some(match tag {
            "en" => include_str!("../../../../examples/fronds/research-lab/locales/en.json"),
            "es" => include_str!("../../../../examples/fronds/research-lab/locales/es.json"),
            "pt-BR" => include_str!("../../../../examples/fronds/research-lab/locales/pt-BR.json"),
            "de" => include_str!("../../../../examples/fronds/research-lab/locales/de.json"),
            "fr" => include_str!("../../../../examples/fronds/research-lab/locales/fr.json"),
            "ar" => include_str!("../../../../examples/fronds/research-lab/locales/ar.json"),
            "zh-Hans" => {
                include_str!("../../../../examples/fronds/research-lab/locales/zh-Hans.json")
            }
            "ja" => include_str!("../../../../examples/fronds/research-lab/locales/ja.json"),
            _ => return None,
        })
    };
    let words = |tag: &str| -> Vec<String> {
        let text = locale(tag).unwrap_or_else(|| panic!("no {tag}"));
        let map: std::collections::BTreeMap<String, String> = serde_json::from_str(text).unwrap();
        assert!(map.values().all(|word| !word.trim().is_empty()), "{tag}");
        map.into_keys().collect()
    };
    for lang in Lang::ALL {
        assert_eq!(words(lang.tag()), words("en"), "{}", lang.tag());
    }
}
