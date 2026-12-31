// SPDX-License-Identifier: MPL-2.0

//! Tabs and the editor, with the shell's part played by [`Desk`]: it holds the
//! documents, hands over the one asked for and makes it the active one.

use koru_editor::trigger::DocumentTarget;
use koru_editor::{Editing, OpenWhere};

use super::super::host_slots::{FROND_LEAF_VIEW_OFF, NEVER_ASKED};
use super::*;

/// Says back everything it is told, and opens the row that is picked.
const RECORDER: [(&str, &str); 2] = [
    (
        "manifest.json",
        r#"{"manifest_version":1,"id":"koru.test","name":"T","version":"1","entry":"frond.js",
            "capabilities":["workspace:read","docs:read","host:document_editor"]}"#,
    ),
    (
        "frond.js",
        r#"
export function init() { return { log: [], tabs: true } }
export function onEvent(state, event, koru) {
  if (event.type === "click" && event.id === "tabs") return { ...state, tabs: !state.tabs };
  if (event.type === "click") return { ...state, broken: true };
  if (event.type === "select") { koru.openDocument(event.itemId); return state }
  return { ...state, log: [...state.log, [event.type, event.documentId, event.source].join(" ")] };
}
export function render(state, koru) {
  if (state.broken) throw new Error("broken");
  const items = koru.documents().map((d) => ({ id: d.id, label: d.title }));
  return { root: { type: "Split", width: 260, children: [
    { type: "Column", children: [
      { type: "Text", text: state.log.join("|") },
      { type: "Button", id: "tabs", label: "Tabs" },
      { type: "Button", id: "break", label: "Break" },
      { type: "VirtualList", id: "documents", label: "Documents", items },
    ] },
    { type: "Column", children: [
      ...(state.tabs ? [{ type: "TabStrip", id: "strip" }] : []),
      { type: "HostSlot", id: "editor", slot: "document_editor" },
    ] },
  ] } };
}
"#,
    ),
];

pub(super) struct Desk {
    pub f: Fixture,
    pub workspace: WorkspaceId,
    pub a: ExploreEntry,
    pub b: ExploreEntry,
    /// Every document but the active one, which is `f.ws`.
    pub shelf: Vec<WorkspaceDoc>,
}

fn paper(workspace: WorkspaceId, entry: &ExploreEntry, lines: usize) -> WorkspaceDoc {
    let mut doc = WorkspaceDoc::create(workspace, "fixture").unwrap();
    koru_workspace::document(&mut doc, &entry.title).unwrap();
    doc.stamp_document_id(entry.id).unwrap();
    let root = koru_workspace::document_root(&doc).unwrap();
    for at in 0..lines {
        doc.insert(
            koru_core::Parent::Node(root),
            koru_core::Node::paragraph(format!("Line {at}")).unwrap(),
        )
        .unwrap();
    }
    doc.enable_undo();
    doc
}

impl Desk {
    pub fn new() -> Self {
        Self::over(&RECORDER)
    }

    pub fn over(files: &[(&str, &str)]) -> Self {
        let workspace = WorkspaceId::new();
        let mut f = fixture(files);
        let a = entry(None, 0, "Alpha", KIND_DOCUMENT);
        let b = entry(None, 1, "Beta", KIND_DOCUMENT);
        f.view
            .set_pane_context(Vec::new(), f.profile, Vec::new(), Some(workspace));
        f.folder = entry(None, 2, "Folder", KIND_FOLDER);
        f.view
            .set_entries(vec![a.clone(), b.clone(), f.folder.clone()], None);
        let shelf = vec![paper(workspace, &a, 80), paper(workspace, &b, 80)];
        let row = a.clone();
        f.until(|f| f.shows(&row));
        Self {
            f,
            workspace,
            a,
            b,
            shelf,
        }
    }

    /// Load what the window waits for, as the shell does between frames.
    pub fn load(&mut self) {
        while let Some(request) = self.f.view.child_document_request() {
            assert_eq!(request.workspace, self.workspace);
            if self.f.ws.own_document_id() != Some(request.document) {
                let at = self
                    .shelf
                    .iter()
                    .position(|doc| doc.own_document_id() == Some(request.document))
                    .expect("a document the shell has");
                std::mem::swap(&mut self.f.ws, &mut self.shelf[at]);
            }
            assert!(self.f.view.accept_child_document(request, &self.f.ws));
            assert!(self.f.view.child_document_loaded(request, &self.f.ws));
            self.f.view.document_is_back(request.document);
        }
        self.f.view.maintain(&mut self.f.ws, Instant::now());
    }

    /// Pick a row in the Frond's list, and wait for the document.
    pub fn pick(&mut self, entry: &ExploreEntry) {
        let row = self.f.row(entry);
        self.f.press(row);
        self.f.until(|f| f.view.child_document_request().is_some());
        self.load();
    }

    pub fn both() -> Self {
        let mut desk = Self::new();
        let (a, b) = (desk.a.clone(), desk.b.clone());
        desk.pick(&a);
        desk.pick(&b);
        desk
    }

    pub fn tabs(&self) -> Vec<DocumentId> {
        let tabs = self.f.view.slots.tabs();
        tabs.iter().map(|tab| tab.document).collect()
    }

    pub fn shown(&self) -> Option<DocumentId> {
        self.f.view.slots.document()
    }

    pub fn heard(&self) -> String {
        format!("{:?}", self.f.view.snapshot.as_ref().unwrap().tree)
    }

    pub fn hears(&mut self, what: &str, entry: &ExploreEntry, source: &str) {
        let line = format!("{what} {} {source}", entry.id.to_storage());
        let line = line.trim_end().to_owned();
        self.f
            .until(|f| format!("{:?}", f.view.snapshot.as_ref().unwrap().tree).contains(&line));
    }

    pub fn follow(&mut self, document: DocumentId, where_: OpenWhere) {
        let leaf = self.f.view.slots.shown_mut().unwrap();
        let target = DocumentTarget {
            document,
            node: None,
        };
        Editing::view_mut(leaf).wants_entity_open = Some((target, where_));
        self.f.view.maintain(&mut self.f.ws, Instant::now());
    }

    pub fn chord(&mut self, id: ShortcutId) -> bool {
        let chord = koru_keys::registry::get(id).chord;
        let koru_keys::On::Letter(letter) = chord.on else {
            panic!("a letter");
        };
        self.typed(&letter.to_string(), chord.mods)
    }

    pub fn typed(&mut self, text: &str, mods: ModifiersState) -> bool {
        let key = WinitKey::Character(text.into());
        self.f.view.key(&mut self.f.ws, &key, Some(text), mods)
    }

    pub fn click_editor(&mut self) {
        let r = self.f.view.slots.editor_rect();
        let (x, y) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
        self.f.view.mouse_move(x, y);
        self.f.view.mouse_down(&mut self.f.ws, x, y, false);
        self.f.view.mouse_up(&mut self.f.ws);
    }

    pub fn click_tab(&mut self, document: DocumentId, close: bool) {
        let places = self.f.view.slots.tab_places();
        let (_, _, body, x_box, _) = places
            .into_iter()
            .find(|(id, ..)| *id == document)
            .expect("a tab");
        let r = if close { x_box } else { body };
        let (x, y) = (r.x + if close { r.w * 0.5 } else { 14.0 }, r.y + r.h * 0.5);
        self.f.view.mouse_move(x, y);
        self.f.view.mouse_down(&mut self.f.ws, x, y, false);
        self.f.view.mouse_up(&mut self.f.ws);
    }

    pub fn words(&self) -> String {
        self.f.view.slots.words()
    }

    pub fn released(&mut self) -> Vec<DocumentId> {
        std::iter::from_fn(|| self.f.view.take_pane_request())
            .map(|request| match request {
                PaneRequest::CloseDocument(document) => document,
                _ => panic!("only documents are given back"),
            })
            .collect()
    }

    pub fn notice(&self, key: Key) -> bool {
        self.f.view.slots.said() == Some(t(crate::format::lang(), key))
    }
}

#[test]
fn picking_a_page_opens_it_in_a_tab_and_tells_the_frond() {
    let mut desk = Desk::new();
    assert!(desk.f.view.slots.is_empty());
    let (a, b) = (desk.a.clone(), desk.b.clone());
    desk.pick(&a);
    assert_eq!(desk.shown(), Some(a.id));
    assert_eq!(desk.f.view.editing_document(), Some((desk.workspace, a.id)));
    desk.hears("document_opened", &a, "command");
    desk.pick(&b);
    assert_eq!(desk.tabs(), [a.id, b.id]);
    assert_eq!(desk.f.view.slots.tabs().active_tab().title, "Beta");
    let r = desk.f.view.slots.editor_rect();
    assert!(r.w > 300.0 && r.h > 300.0, "the editor has the room: {r:?}");
}

/// The script never hears that a link was followed before it is asked for the
/// first page again, and still gets it.
#[test]
fn a_page_picked_again_after_a_link_led_away_comes_back() {
    let mut desk = Desk::new();
    let (a, b) = (desk.a.clone(), desk.b.clone());
    desk.pick(&a);
    desk.follow(b.id, OpenWhere::SameTab);
    desk.load();
    assert_eq!(desk.shown(), Some(b.id));
    desk.hears("document_opened", &b, "editor_link");
    desk.pick(&a);
    assert_eq!(desk.shown(), Some(a.id));
    assert_eq!(desk.tabs(), [a.id, b.id], "one tab each");
}

#[test]
fn a_link_still_opens_when_the_script_has_failed() {
    let mut desk = Desk::new();
    let (a, b) = (desk.a.clone(), desk.b.clone());
    desk.pick(&a);
    desk.f.press(lower::key("button", &["break"]));
    desk.f.until(|f| f.view.faults.shown().is_some());
    desk.follow(b.id, OpenWhere::SameTab);
    desk.load();
    assert_eq!(desk.shown(), Some(b.id));
    assert_eq!(desk.tabs(), [a.id, b.id]);
}

#[test]
fn a_link_opened_behind_adds_a_tab_and_leaves_the_page() {
    let mut desk = Desk::new();
    let (a, b) = (desk.a.clone(), desk.b.clone());
    desk.pick(&a);
    desk.follow(b.id, OpenWhere::BackgroundTab);
    assert_eq!(desk.f.view.child_document_request(), None);
    assert_eq!(desk.shown(), Some(a.id));
    assert_eq!(desk.tabs(), [a.id, b.id]);
    desk.click_tab(b.id, false);
    desk.load();
    assert_eq!(desk.shown(), Some(b.id));
    desk.hears("tab_selected", &b, "");
}

#[test]
fn what_cannot_be_shown_is_refused_in_words_and_changes_nothing() {
    let mut desk = Desk::new();
    let (a, b) = (desk.a.clone(), desk.b.clone());
    desk.pick(&a);
    let folder = desk.f.folder.id;
    desk.f.view.set_trashed(vec![b.clone()]);
    for (document, why) in [
        (DocumentId::new(), Key::MiniAppOpenFailed),
        (b.id, Key::FrondDocumentInTrash),
        (folder, Key::FrondNotAvailable),
    ] {
        desk.follow(document, OpenWhere::SameTab);
        assert!(desk.notice(why), "{why:?}");
        assert_eq!(desk.f.view.child_document_request(), None);
        assert_eq!(desk.shown(), Some(a.id));
    }
}

/// A document that does not load leaves the tabs and the page alone, and the
/// Frond, which was told nothing, is right.
#[test]
fn a_page_that_does_not_load_leaves_the_window_as_it_was() {
    let mut desk = Desk::new();
    let (a, b) = (desk.a.clone(), desk.b.clone());
    desk.pick(&a);
    desk.follow(b.id, OpenWhere::SameTab);
    let request = desk.f.view.child_document_request().unwrap();
    // The wrong document is no answer either.
    let mut next = request;
    next.document = a.id;
    assert!(!desk.f.view.accept_child_document(next, &desk.f.ws));
    desk.f.view.child_document_failed(request);
    assert!(desk.notice(Key::MiniAppOpenFailed));
    assert_eq!(desk.f.view.child_document_request(), None);
    assert_eq!(desk.shown(), Some(a.id));
    assert_eq!(desk.tabs(), [a.id]);
    let told = format!("document_opened {}", b.id.to_storage());
    assert!(!desk.heard().contains(&told));
}

/// The rest of a Leaf's picking and handing off belongs to Classic Koru. What
/// a page already has in it still answers a click.
#[test]
fn a_thing_only_classic_koru_opens_says_so() {
    let mut desk = Desk::new();
    let a = desk.a.clone();
    desk.pick(&a);
    let leaf = desk.f.view.slots.shown_mut().unwrap();
    assert_eq!(
        Editing::view(leaf).capabilities,
        koru_editor::EditorCapabilities::NONE
    );
    Editing::view_mut(leaf).wants_directory_open = Some(("C:/x".into(), OpenWhere::SameTab));
    desk.f.view.maintain(&mut desk.f.ws, Instant::now());
    assert!(desk.notice(Key::FrondNotAvailable));
}

#[test]
fn a_tab_keeps_its_page_as_it_was_left() {
    let mut desk = Desk::new();
    let (a, b) = (desk.a.clone(), desk.b.clone());
    desk.pick(&a);
    desk.click_editor();
    assert!(desk.typed("Q", ModifiersState::empty()));
    assert!(desk.words().contains('Q'));
    desk.f.view.scroll_by(MouseScrollDelta::PixelDelta(
        winit::dpi::PhysicalPosition::new(0.0, -300.0),
    ));
    let scroll = Editing::view(desk.f.view.slots.shown().unwrap()).scroll;
    assert!(scroll > 0.0);

    desk.pick(&b);
    assert!(!desk.words().contains('Q'));
    assert!(desk.f.view.cycle_tab(1), "round to the first");
    desk.load();
    assert_eq!(desk.shown(), Some(a.id));
    desk.hears("tab_selected", &a, "");
    let leaf = desk.f.view.slots.shown().unwrap();
    assert_eq!(Editing::view(leaf).scroll, scroll);
    desk.click_editor();
    assert!(desk.typed("z", koru_keys::PRIMARY));
    assert!(!desk.words().contains('Q'), "undone after coming back");
}

#[test]
fn closing_the_last_tab_empties_the_editor_and_never_the_window() {
    let mut desk = Desk::both();
    let (a, b) = (desk.a.clone(), desk.b.clone());
    desk.click_editor();
    assert!(desk.chord(ShortcutId::CloseTab));
    desk.load();
    desk.hears("tab_closed", &b, "");
    desk.hears("tab_selected", &a, "");
    assert_eq!(desk.shown(), Some(a.id), "the other comes to the front");
    assert_eq!(desk.released(), [b.id]);

    desk.click_tab(a.id, true);
    assert!(desk.tabs().is_empty());
    assert_eq!(desk.shown(), None);
    assert_eq!(desk.f.view.editing_document(), None);
    assert_eq!(desk.released(), [a.id]);
    let said = format!("{:?}", desk.f.view.frame.semantics());
    let (title, _) = host_slots::nothing_open(desk.f.view.lang);
    assert!(said.contains(title), "{said}");

    // With no tabs, none of the keys for them does harm.
    assert!(desk.chord(ShortcutId::CloseTab), "still not the window's");
    assert!(!desk.f.view.cycle_tab(1));
    assert!(desk.f.view.take_window_request().is_none());
    desk.pick(&b);
    assert_eq!(desk.tabs(), [b.id]);
}

#[test]
fn a_dragged_tab_changes_places() {
    let mut desk = Desk::both();
    let (a, b) = (desk.a.id, desk.b.id);
    let (_, _, body, ..) = desk.f.view.slots.tab_places()[0];
    let y = body.y + body.h * 0.5;
    desk.f.view.mouse_move(body.x + 14.0, y);
    desk.f
        .view
        .mouse_down(&mut desk.f.ws, body.x + 14.0, y, false);
    desk.f.view.mouse_move(body.x + 14.0 + body.w * 1.2, y);
    desk.f.view.mouse_up(&mut desk.f.ws);
    assert_eq!(desk.tabs(), [b, a]);
}

/// Without a strip there are no tabs to keep: the page on screen stays, the
/// others go.
#[test]
fn a_frond_that_takes_its_tabs_away_keeps_the_page() {
    let mut desk = Desk::both();
    let b = desk.b.id;
    desk.f.press(lower::key("button", &["tabs"]));
    desk.f.until(|f| !f.view.slots.has_strip());
    assert_eq!(desk.shown(), Some(b));
    assert!(desk.tabs().is_empty());
    desk.f.press(lower::key("button", &["tabs"]));
    desk.f.until(|f| f.view.slots.has_strip());
    assert_eq!(desk.tabs(), [b]);
}

#[test]
fn a_page_deleted_for_good_closes_its_tab() {
    let mut desk = Desk::both();
    let (a, b) = (desk.a.id, desk.b.id);
    assert!(desk.f.view.quiesce_purged_document(b, None));
    desk.load();
    assert_eq!(desk.tabs(), [a]);
    assert_eq!(desk.shown(), Some(a));
    assert_eq!(desk.released(), [b]);
}

/// Only the part with the keyboard is typed into, and `F6` goes round them.
#[test]
fn the_keyboard_is_in_one_place_at_a_time() {
    let mut desk = Desk::new();
    let a = desk.a.clone();
    desk.pick(&a);
    let before = desk.words();
    assert!(desk.f.key(NamedKey::Tab));
    desk.typed("Q", ModifiersState::empty());
    assert_eq!(desk.words(), before, "a list has the keyboard");
    assert!(View::ime_target(&desk.f.view).is_none());

    let slot = Some(FocusTarget::Slot("editor".into()));
    desk.f.view.focus = Some(FocusTarget::Kernel(CLASSIC));
    let mut seen = Vec::new();
    for _ in 0..3 {
        assert!(desk.f.key(NamedKey::F6));
        seen.push(desk.f.view.focus.clone());
    }
    assert_eq!(seen[1], slot);
    assert_eq!(seen[2], Some(FocusTarget::Kernel(CLASSIC)));

    desk.f.view.focus = slot;
    desk.typed("Q", ModifiersState::empty());
    assert!(desk.words().contains('Q'));
    assert!(View::ime_target(&desk.f.view).is_some());
}

#[test]
fn what_the_shell_pastes_and_asks_reaches_the_editor_on_screen() {
    let mut desk = Desk::new();
    let a = desk.a.clone();
    desk.pick(&a);
    desk.click_editor();
    View::paste_text(&mut desk.f.view, &mut desk.f.ws, "from elsewhere");
    assert!(desk.words().contains("from elsewhere"));

    let nodes = desk.f.ws.walk().unwrap().len();
    View::append_image(
        &mut desk.f.view,
        &mut desk.f.ws,
        "00",
        "image/png",
        Some(10),
        Some(10),
    );
    assert!(
        desk.f.ws.walk().unwrap().len() > nodes,
        "a picture is a new node"
    );

    // A paste for a page that is not the one in front goes nowhere.
    let before = desk.words();
    let mut other = paper(desk.workspace, &desk.b, 1);
    View::paste_text(&mut desk.f.view, &mut other, "astray");
    assert_eq!(desk.words(), before);
}

#[test]
fn a_screen_reader_finds_the_tabs_and_the_words_and_can_press_them() {
    let mut desk = Desk::both();
    let (a, b) = (desk.a.clone(), desk.b.clone());
    fn all<'a>(node: &'a SemanticNode, out: &mut Vec<&'a SemanticNode>) {
        out.push(node);
        node.children.iter().for_each(|child| all(child, out));
    }
    let said = desk.f.said();
    let mut nodes = Vec::new();
    all(&said, &mut nodes);
    let tabs: Vec<_> = nodes.iter().filter(|node| node.role == Role::Tab).collect();
    assert_eq!(tabs.len(), 2);
    assert_eq!(tabs[0].label.as_deref(), Some("Alpha"));
    assert!(nodes.iter().any(|node| {
        node.role == Role::Label
            && node
                .label
                .as_deref()
                .is_some_and(|label| label.contains("Line 3"))
    }));
    let first = tabs[0].occurrence;
    let close = tabs[1].children[0].occurrence;

    let ws = &mut desk.f.ws;
    assert!(
        desk.f
            .view
            .accessibility_action(ws, first, Action::Click, None)
    );
    desk.load();
    assert_eq!(desk.shown(), Some(a.id));
    let ws = &mut desk.f.ws;
    assert!(
        desk.f
            .view
            .accessibility_action(ws, close, Action::Click, None)
    );
    assert_eq!(desk.tabs(), [a.id]);
    assert_eq!(desk.released(), [b.id]);
}

/// Everything an editor can ask its window for is answered here or is never
/// asked: a request nobody takes is a click that does nothing.
#[test]
fn every_request_of_an_editor_is_answered_or_never_made() {
    let editor = include_str!("../../../../../crates/koru-editor/src/editor.rs");
    let here = [include_str!("../host_slots.rs"), include_str!("../mod.rs")].concat();
    let mut count = 0;
    for name in editor
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("fn take_wants_"))
        .filter_map(|line| line.split('(').next())
        .map(|name| format!("take_wants_{name}"))
    {
        count += 1;
        assert_ne!(
            here.contains(&format!("{name}(")),
            NEVER_ASKED.contains(&name.as_str()),
            "`{name}`"
        );
    }
    assert!(count > 10, "{count}");
}

/// The methods of `impl View for Leaf`: each is one this window has too, or is
/// listed as one it does without. A new one fails here until it is decided.
#[test]
fn every_method_of_an_editor_is_passed_on_or_accounted_for() {
    fn methods(source: &str, of: &str) -> Vec<String> {
        let at = source.find(of).expect("the implementation");
        let body = &source[at..];
        let end = body.find("\n}\n").expect("its end");
        body[..end]
            .lines()
            .filter_map(|line| line.trim_start().strip_prefix("fn "))
            .filter_map(|line| line.split(['(', '<']).next())
            .map(str::to_owned)
            .collect()
    }
    let leaf = include_str!("../../leaf.rs").replace("\r\n", "\n");
    let window = include_str!("../mod.rs").replace("\r\n", "\n");
    let leaf = methods(&leaf, "impl View for Leaf {");
    let window = methods(&window, "impl View for FrondView {");
    assert_eq!(leaf.len(), 67, "decide what a Frond does with the new one");
    for method in &leaf {
        let off = FROND_LEAF_VIEW_OFF.iter().any(|(name, _)| name == method);
        assert_ne!(
            off,
            window.contains(method),
            "`{method}` is passed on or listed, and not both"
        );
    }
    for (name, why) in FROND_LEAF_VIEW_OFF {
        assert!(leaf.iter().any(|method| method == name), "{name}: {why}");
    }
}
