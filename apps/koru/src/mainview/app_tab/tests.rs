// SPDX-License-Identifier: MPL-2.0

//! Apps in Koru's tabs, driven through Koru's own window.
//!
//! The pane is tested on its own, beside `frond_view`. These are about what
//! stands between the shell and the pane here: which app is told what, where
//! a press lands, whose names a screen reader is given, which app stops when
//! too many run, and where `F6` goes.
//!
//! **Nothing here touches disk.** The apps are held in memory, and the one
//! wait is for a script that never answers.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use accesskit::{Action, Node, NodeId as AccessId, Role, TreeUpdate};
use koru_core::explore::{ExploreEntry, KIND_DOCUMENT};
use koru_core::{DocumentId, ProfileId, WorkspaceId};
use koru_draw::geometry::Rect;
use koru_editor::SplitSide;
use koru_frond_runtime::MemoryFrondSource;
use koru_window::{AccessibilityPending as Pending, AccessibilityProvider as Provider};
use koru_workspace::Workspace;
use koru_workspace_host::View;
use koru_workspace_host::accessibility::{
    ObjectKey, Occurrence, PaneAccessibility, Scope, SemanticNode, ViewSlot, WindowSemantics,
    WindowSlot,
};
use koru_workspace_host::tasks::{Landed, TaskCommand};

use crate::frond_view::{Frond, FrondPane};
use crate::mainview::harness::*;
use crate::mainview::{MainView, TabView};

const WINDOW: WindowSlot = WindowSlot::from_raw(1);
const VIEW: ViewSlot = ViewSlot::from_raw(1);

/// A field, a button, the pages, an editor with its tabs and the tasks. Says
/// back everything it is told.
const SCRIPT: &str = r#"
export function init() { return { log: [] } }
export function onEvent(state, event, koru) {
  if (event.type === "select") { koru.openDocument(event.itemId); return state }
  const said = [event.type, event.documentId ?? event.value ?? event.id].filter(Boolean).join(" ");
  return { ...state, log: [...state.log, `${said};`] };
}
export function render(state, koru) {
  const items = koru.documents().map((d) => ({ id: d.id, label: d.title }));
  return { root: { type: "Split", width: 260, children: [
    { type: "Column", align: "stretch", children: [
      { type: "Text", text: "heard " + state.log.join("|") },
      { type: "Input", id: "find", placeholder: "Find" },
      { type: "Button", id: "ring", label: "Ring" },
      { type: "VirtualList", id: "documents", label: "Documents", items },
    ] },
    { type: "Split", children: [
      { type: "Column", align: "stretch", children: [
        { type: "TabStrip", id: "strip" },
        { type: "HostSlot", id: "editor", slot: "document_editor" },
      ] },
      { type: "HostSlot", id: "todo", slot: "tasks_view", bucket: "today" },
    ] },
  ] } };
}
"#;

fn entry(ordinal: u32, title: &str) -> ExploreEntry {
    ExploreEntry {
        id: DocumentId::new(),
        parent: None,
        ordinal,
        title: title.into(),
        kind: KIND_DOCUMENT.into(),
        mime: None,
        note: None,
        trashed_at: None,
        trashed_by: None,
    }
}

fn flatten(node: &SemanticNode, out: &mut Vec<SemanticNode>) {
    out.push(node.clone());
    for child in &node.children {
        flatten(child, out);
    }
}

/// Koru's window over a workspace with two pages, and somebody to be woken
/// when an app has something new.
struct Rig {
    v: MainView,
    w: Workspace,
    woken: Receiver<()>,
    profile: ProfileId,
    workspace: WorkspaceId,
    entries: Vec<ExploreEntry>,
}

impl Rig {
    fn new() -> Self {
        let (mut v, w) = container();
        v.seat_accessibility(WINDOW);
        let (wake, woken) = channel();
        let wake = Mutex::new(wake);
        v.app_wake = Arc::new(move || {
            let _ = wake.lock().unwrap().send(());
        });
        let profile = ProfileId::new();
        let workspace = w.ws.id().expect("a workspace");
        View::set_pane_context(&mut v, Vec::new(), profile, Vec::new(), Some(workspace));
        let mut rig = Self {
            v,
            w,
            woken,
            profile,
            workspace,
            entries: Vec::new(),
        };
        rig.list(&["Alpha", "Beta"]);
        rig
    }

    /// What the workspace holds now: the pages it had, and these after them.
    fn list(&mut self, more: &[&str]) {
        for title in more {
            let at = self.entries.len() as u32;
            self.entries.push(entry(at, title));
        }
        View::set_entries(&mut self.v, self.entries.clone(), None);
    }

    /// Open an app in a tab, in front, and wait for it. The tab it is in.
    fn open(&mut self, name: &str) -> u64 {
        let tab = self.start(name, SCRIPT);
        self.until("the app lists the pages", |rig| rig.shows(tab, "Alpha"));
        tab
    }

    /// Open an app over `script` in a tab, in front, without waiting for it.
    fn start(&mut self, name: &str, script: &str) -> u64 {
        let manifest = format!(
            r#"{{"manifest_version":1,"id":"koru.test.{id}","name":"{name}","version":"1",
                "entry":"frond.js","capabilities":["workspace:read","docs:read",
                "host:document_editor","host:tasks_view"]}}"#,
            id = name.to_lowercase(),
        );
        let source =
            MemoryFrondSource::new([("manifest.json", manifest.as_str()), ("frond.js", script)]);
        let frond = Frond::folder(
            format!("koru.test.{}", name.to_lowercase()),
            name.into(),
            Arc::new(move || Box::new(source.clone())),
        );
        assert!(self.v.open_app_tab(frond));
        self.v.tabs().active_tab().id
    }

    /// Put the tab in front of the focused pane in a pane of its own, on the
    /// right.
    fn beside(&mut self) {
        let at = self.v.tabs().active();
        assert!(self.v.move_tab_to_split(at, SplitSide::Right));
        self.v.size_visible_groups();
        self.pass();
    }

    /// The words of the page in one of Koru's own tabs.
    fn page_words(&self) -> String {
        self.v
            .panes
            .iter_groups()
            .find_map(|(_, group)| match &group.tabs().active_tab().view {
                TabView::Leaf(leaf) => Some(
                    koru_editor::Editing::body(leaf)
                        .rows
                        .iter()
                        .map(|row| row.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                ),
                _ => None,
            })
            .expect("a page in front of a pane")
    }

    fn pass(&mut self) {
        self.v.maintain(&mut self.w.ws, Instant::now());
    }

    /// Follow the apps until `done`.
    fn until(&mut self, what: &str, done: impl Fn(&Self) -> bool) {
        loop {
            self.pass();
            if done(self) {
                return;
            }
            self.woken
                .recv_timeout(Duration::from_secs(20))
                .unwrap_or_else(|_| panic!("never happened: {what}"));
        }
    }

    fn pane(&self, tab: u64) -> &FrondPane {
        self.v
            .panes
            .iter_groups()
            .flat_map(|(_, group)| group.tabs().iter())
            .find_map(|at| match &at.view {
                TabView::App(pane) if at.id == tab => Some(pane.as_ref()),
                _ => None,
            })
            .expect("an app in that tab")
    }

    fn pane_mut(&mut self, tab: u64) -> &mut FrondPane {
        let mut found = None;
        for (_, group) in self.v.panes.iter_groups_mut() {
            for at in group.tabs_mut().iter_mut() {
                if at.id == tab
                    && let TabView::App(pane) = &mut at.view
                {
                    found = Some(pane.as_mut());
                }
            }
        }
        found.expect("an app in that tab")
    }

    /// Bring a tab of the focused pane to the front.
    fn front(&mut self, tab: u64) {
        let at = self
            .v
            .tabs()
            .iter()
            .position(|at| at.id == tab)
            .expect("a tab of this pane");
        self.v.select(at);
    }

    /// Everything the app in `tab` gives a screen reader, its own node first.
    fn said(&self, tab: u64) -> Vec<SemanticNode> {
        let mut out = Vec::new();
        for node in View::semantics(self.pane(tab), VIEW, Scope::Whole) {
            flatten(&node, &mut out);
        }
        out
    }

    fn shows(&self, tab: u64, word: &str) -> bool {
        self.said(tab).iter().any(|node| {
            node.label
                .as_deref()
                .is_some_and(|label| label.contains(word))
        })
    }

    fn node(&self, tab: u64, role: Role) -> SemanticNode {
        self.said(tab)
            .into_iter()
            .find(|node| node.role == role)
            .unwrap_or_else(|| panic!("no {role:?} in the app"))
    }

    fn named(&self, tab: u64, label: &str) -> SemanticNode {
        self.said(tab)
            .into_iter()
            .find(|node| node.label.as_deref() == Some(label))
            .unwrap_or_else(|| panic!("nothing called {label} in the app"))
    }

    /// Everything Koru's window gives a screen reader.
    fn window(&self) -> Vec<SemanticNode> {
        let mut out = Vec::new();
        for node in self.v.semantics(VIEW, Scope::Whole) {
            flatten(&node, &mut out);
        }
        out
    }

    /// Press the middle of `r`, which is in the window's own coordinates.
    fn click(&mut self, r: Rect) {
        let (x, y) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
        View::mouse_move(&mut self.v, x, y);
        View::mouse_down(&mut self.v, &mut self.w.ws, x, y, false);
        View::mouse_up(&mut self.v, &mut self.w.ws);
    }

    fn type_(&mut self, words: &str) {
        for letter in words.chars() {
            let letter = letter.to_string();
            View::key(
                &mut self.v,
                &mut self.w.ws,
                &ch(&letter),
                Some(&letter),
                NONE,
            );
        }
    }

    fn focus(&self) -> Option<Occurrence> {
        self.v.accessibility_focus(VIEW)
    }

    /// Whether the keyboard is on something of the app in `tab`.
    fn keyboard_in(&self, tab: u64) -> bool {
        let at = self.focus();
        self.pane(tab).has_keyboard()
            && self
                .said(tab)
                .iter()
                .any(|node| Some(node.occurrence) == at)
    }

    /// One task, in both the app's list and the page it is on.
    fn seed(&mut self, tab: u64) -> koru_core::NodeId {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 11, 13).unwrap();
        let (workspace, document) = (self.workspace, self.entries[1].id);
        let node = koru_core::NodeId::new();
        let row = koru_store_wire::tasks::TaskRow {
            workspace: koru_store_core::ids::WorkspaceId::from_uuid(workspace.as_uuid()),
            document: koru_store_core::ids::DocumentId::from_uuid(document.as_uuid()),
            node: node.to_storage(),
            task: format!(
                "task:{}:{}:{}",
                workspace.to_storage(),
                document.to_storage(),
                node.to_storage()
            ),
            node_kind: "paragraph".into(),
            lifecycle: "open".into(),
            document_trashed: false,
            in_trash: false,
            breadcrumb: "Beta".into(),
            title: "Call the clinic".into(),
            attributes: vec![],
            bucket: None,
        };
        let row = crate::tasks_view::query::TaskEntry::of(&row, today, 0).unwrap();
        let page = self
            .pane_mut(tab)
            .tasks_page_for_test()
            .expect("the task list");
        page.seed_for_test(vec![row], today);
        node
    }

    fn echoes(&mut self, tab: u64) -> usize {
        let page = self.pane_mut(tab).tasks_page_for_test().unwrap();
        page.echoes_for_test()
    }

    fn asked_again(&mut self, tab: u64) -> usize {
        let page = self.pane_mut(tab).tasks_page_for_test().unwrap();
        page.panel_mut().wanted_for_test().len()
    }
}

// ------------------------------------------------------- a screen reader

/// The platform's side, with somebody listening.
#[derive(Clone, Default)]
struct Adapter(Arc<Mutex<(Pending, Vec<TreeUpdate>)>>);

impl Provider for Adapter {
    fn process_event(&mut self, _: &winit::window::Window, _: &winit::event::WindowEvent) {}

    fn take_pending(&mut self) -> Pending {
        std::mem::take(&mut self.0.lock().unwrap().0)
    }

    fn publish(&mut self, build: &mut dyn FnMut() -> TreeUpdate) -> bool {
        let update = build();
        self.0.lock().unwrap().1.push(update);
        true
    }
}

/// What a screen reader holds, kept the way one keeps it: a whole tree once,
/// and then differences.
struct Reader {
    access: PaneAccessibility,
    adapter: Adapter,
    nodes: HashMap<AccessId, Node>,
    root: Option<AccessId>,
}

impl Reader {
    fn attached() -> Self {
        let adapter = Adapter::default();
        adapter.0.lock().unwrap().0.initial_tree = true;
        Self {
            access: PaneAccessibility::new(WINDOW, VIEW, Some(Box::new(adapter.clone()))),
            adapter,
            nodes: HashMap::new(),
            root: None,
        }
    }

    /// One pass of the shell's, and every label the reader has after it.
    fn hears(&mut self, v: &MainView) -> Vec<String> {
        self.access.observe(v.semantics_revision());
        let poll = self.access.poll();
        assert!(poll.snapshot, "it changed, and nothing was sent");
        let scope = if poll.full {
            Scope::Whole
        } else {
            Scope::Delta
        };
        assert_eq!(poll.full, self.root.is_none(), "whole once, then changes");
        let children = v.semantics(VIEW, scope);
        self.access.publish(&WindowSemantics {
            window: self.access.slot(),
            label: "Koru".into(),
            scale: 1.0,
            client: Rect::new(0.0, 0.0, 1200.0, 700.0),
            focus: v.accessibility_focus(VIEW),
            children,
            scope,
            retired: v.accessibility_retired(),
        });
        for update in std::mem::take(&mut self.adapter.0.lock().unwrap().1) {
            self.nodes.extend(update.nodes);
            if let Some(tree) = update.tree {
                self.root = Some(tree.root);
            }
            self.walk(update.focus);
        }
        self.walk(self.root.unwrap())
    }

    /// Every label from the root, once each. `held` must be among them.
    fn walk(&self, held: AccessId) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut labels = Vec::new();
        let mut next = vec![self.root.expect("a root")];
        while let Some(id) = next.pop() {
            assert!(seen.insert(id), "{id:?} has two parents");
            let node = self.nodes.get(&id).expect("a child that was never sent");
            labels.extend(node.label().map(str::to_owned));
            next.extend(node.children().iter().rev());
        }
        assert!(seen.contains(&held), "the keyboard is on something unsent");
        labels
    }
}

fn count(labels: &[String], word: &str) -> usize {
    labels.iter().filter(|label| label.as_str() == word).count()
}

/// No name is given to two things.
fn no_name_twice(rig: &Rig) {
    let mut seen = HashSet::new();
    for node in rig.window() {
        let name = node.occurrence.locator();
        assert!(seen.insert(name.clone()), "{name} names two things");
    }
}

// ------------------------------------------------------------------ tests

/// An app's own picture starts at its own corner. What it tells a screen
/// reader, and where a press on it lands, are in the window's.
#[test]
fn an_app_in_a_tab_is_pressed_where_it_is_drawn() {
    let mut rig = Rig::new();
    let one = rig.open("One");
    let content = rig.v.content();
    let whole = rig.said(one)[0].clone();
    assert_eq!(whole.label.as_deref(), Some("One"));
    let place = whole.bounds.expect("a place");
    assert_eq!(place, content, "where Koru draws the tab in front");
    assert!(place.x > 0.0 && place.y > 0.0, "not at the window's corner");
    assert!(
        rig.window()
            .iter()
            .any(|node| node.occurrence == whole.occurrence),
        "the window's tree holds the app"
    );
    // Koru's own tab for it, by the app's name.
    assert!(
        rig.window()
            .iter()
            .any(|node| node.role == Role::Tab && node.label.as_deref() == Some("One"))
    );

    let ring = rig.named(one, "Ring").bounds.expect("a place");
    assert!(
        ring.x >= place.x && ring.y > place.y,
        "{ring:?} in {place:?}"
    );
    rig.click(ring);
    rig.until("the press reaches the app", |rig| {
        rig.shows(one, "click ring;")
    });
}

/// An app nobody is looking at is told nothing, however much changes. Looked
/// at again it is given the newest of everything, once.
#[test]
fn an_app_behind_another_is_told_nothing_until_it_is_looked_at() {
    let mut rig = Rig::new();
    let one = rig.open("One");
    let two = rig.open("Two");
    assert!(!rig.pane(one).is_shown() && rig.pane(two).is_shown());
    let told = rig.pane(one).fed();

    rig.list(&["Gamma"]);
    rig.until("the app in front hears", |rig| rig.shows(two, "Gamma"));
    rig.list(&["Delta"]);
    rig.until("and hears again", |rig| rig.shows(two, "Delta"));
    assert_eq!(
        rig.pane(one).fed(),
        told,
        "the app behind was handed nothing"
    );
    assert!(!rig.shows(one, "Gamma") && !rig.shows(one, "Delta"));

    rig.front(one);
    rig.until("the newest of everything", |rig| {
        rig.shows(one, "Gamma") && rig.shows(one, "Delta")
    });
    assert!(rig.pane(one).is_shown() && !rig.pane(two).is_shown());
    assert_eq!(rig.pane(one).fed(), rig.v.app_feed);
}

/// Two apps beside each other list the same pages and the same tasks. A
/// screen reader is given two of everything, never one thing in two places,
/// through the first whole tree and the changes after it — and what it asks
/// of one app is not done by the other.
#[test]
fn two_apps_side_by_side_are_two_things_to_a_screen_reader() {
    let mut rig = Rig::new();
    let one = rig.open("One");
    let two = rig.open("Two");
    let at = rig.v.tabs().active();
    assert!(rig.v.move_tab_to_split(at, SplitSide::Right));
    rig.until("both are on screen", |rig| {
        rig.pane(one).is_shown()
            && rig.pane(two).is_shown()
            && rig.shows(one, "Alpha")
            && rig.shows(two, "Alpha")
    });
    let (left, right) = (rig.said(one)[0].clone(), rig.said(two)[0].clone());
    let (left, right) = (left.bounds.unwrap(), right.bounds.unwrap());
    assert!(
        left.x + left.w <= right.x + 1.0,
        "{left:?} beside {right:?}"
    );

    let mut reader = Reader::attached();
    let first = reader.hears(&rig.v);
    assert_eq!(count(&first, "Alpha"), 2, "each app's own row: {first:?}");
    assert_eq!(count(&first, "Ring"), 2);
    no_name_twice(&rig);
    // Each has its task list, which calls itself the same thing in both.
    let tasks = |rig: &Rig, tab| {
        rig.said(tab)
            .into_iter()
            .filter(|node| node.occurrence.locator().contains("tasks"))
            .count()
    };
    assert!(tasks(&rig, one) > 0 && tasks(&rig, one) == tasks(&rig, two));

    rig.list(&["Gamma"]);
    rig.until("both hear of the new page", |rig| {
        rig.shows(one, "Gamma") && rig.shows(two, "Gamma")
    });
    assert_eq!(count(&reader.hears(&rig.v), "Gamma"), 2);
    no_name_twice(&rig);

    let ring = rig.named(two, "Ring").occurrence;
    assert!(
        rig.v
            .accessibility_action(&mut rig.w.ws, ring, Action::Click, None)
    );
    rig.until("the one that was asked", |rig| {
        rig.shows(two, "click ring;")
    });
    assert!(!rig.shows(one, "click ring;"));
    assert_eq!(count(&reader.hears(&rig.v), "Ring"), 2);

    // Koru's own Tasks page, in another pane of the window, is called by the
    // bare name an app's task list has inside the app. No app answers to it.
    let mut bare = rig
        .said(one)
        .into_iter()
        .find(|node| node.occurrence.locator().contains("tasks"))
        .unwrap()
        .occurrence;
    bare.object = ObjectKey::Surface("tasks");
    assert!(
        !rig.v
            .app_accessibility_action(&mut rig.w.ws, bare, Action::Focus, None)
    );
}

/// At most four run. The fifth to start stops the one that is hidden and was
/// looked at longest ago, and that one starts again when it is looked at.
#[test]
fn a_fifth_app_stops_the_one_looked_at_longest_ago() {
    let mut rig = Rig::new();
    let first: Vec<u64> = ["One", "Two", "Three", "Four"]
        .into_iter()
        .map(|name| rig.open(name))
        .collect();
    assert!(first.iter().all(|tab| rig.pane(*tab).is_running()));

    let five = rig.open("Five");
    rig.pass();
    assert!(!rig.pane(first[0]).is_running(), "looked at longest ago");
    assert!(first[1..].iter().all(|tab| rig.pane(*tab).is_running()));
    assert!(rig.pane(five).is_running());

    let again = first[0];
    rig.front(again);
    rig.until("it starts again", |rig| {
        rig.pane(again).is_running() && rig.shows(again, "heard")
    });
    rig.pass();
    assert!(rig.shows(again, "Alpha"));
    assert!(!rig.pane(first[1]).is_running(), "and the next gives way");
    assert!(rig.pane(five).is_running());
}

/// Letters and an input method write in the app's own field. Koru's keys for
/// its tabs stay Koru's while the keyboard is there.
#[test]
fn typing_reaches_the_apps_field_and_korus_tab_keys_stay_korus() {
    use winit::event::Ime;
    let mut rig = Rig::new();
    let one = rig.open("One");
    let field = rig.node(one, Role::TextInput).bounds.expect("a place");
    rig.click(field);
    assert!(rig.keyboard_in(one));
    rig.type_("lab");
    assert_eq!(rig.node(one, Role::TextInput).value.as_deref(), Some("lab"));
    rig.until("the app hears what was typed", |rig| {
        rig.shows(one, "input lab;")
    });

    let target = View::ime_target(&rig.v).expect("the field takes an input method");
    let commit = Ime::Commit("你".into());
    assert!(View::ime(&mut rig.v, &mut rig.w.ws, target.id, &commit));
    assert_eq!(
        rig.node(one, Role::TextInput).value.as_deref(),
        Some("lab你")
    );

    // Ctrl+Tab is read from the key itself before any tab is asked, and
    // opens Koru's list of tabs with the app in it.
    assert!(View::cycle_tab(&mut rig.v, 1));
    assert!(rig.v.quick_switch.is_some());
    rig.v.quick_switch = None;
    // Ctrl+W closes Koru's tab, the app with it.
    let tabs = rig.v.tabs().len();
    assert!(View::key(
        &mut rig.v,
        &mut rig.w.ws,
        &ch("w"),
        None,
        PRIMARY
    ));
    assert_eq!(rig.v.tabs().len(), tabs - 1);
    assert!(
        !rig.v
            .tabs()
            .iter()
            .any(|tab| matches!(tab.view, TabView::App(_)))
    );
}

/// `F6` goes through the parts of the app one at a time and leaves it from
/// the last; `Shift+F6` comes back in at the last and leaves from the first.
#[test]
fn f6_walks_the_parts_of_an_app_and_leaves_it_both_ways() {
    let mut rig = Rig::new();
    let one = rig.open("One");
    let mut inside = Vec::new();
    for _ in 0..40 {
        assert!(rig.v.focus_chrome(), "F6 always goes somewhere");
        if rig.keyboard_in(one) {
            inside.push(rig.focus().unwrap());
        } else if !inside.is_empty() {
            break;
        }
    }
    assert!(
        inside.len() >= 2,
        "the field and the tasks at least: {inside:?}"
    );
    let distinct: HashSet<String> = inside.iter().map(Occurrence::locator).collect();
    assert_eq!(distinct.len(), inside.len(), "each part once: {inside:?}");
    assert!(!rig.keyboard_in(one), "out of the app after its last part");

    let mut back = Vec::new();
    for _ in 0..40 {
        assert!(rig.v.focus_chrome_back());
        if rig.keyboard_in(one) {
            back.push(rig.focus().unwrap());
        } else if !back.is_empty() {
            break;
        }
    }
    back.reverse();
    assert_eq!(back, inside, "the same parts, the other way");
    assert!(!rig.keyboard_in(one), "and out at the first");
}

/// Another workspace is another place: the app starts again over it, and
/// nothing of the one before is left on screen.
#[test]
fn another_workspace_leaves_no_title_of_the_one_before() {
    let mut rig = Rig::new();
    let one = rig.open("One");
    assert!(rig.shows(one, "Alpha") && rig.shows(one, "Beta"));
    rig.click(rig.named(one, "Ring").bounds.unwrap());
    rig.until("it has something to forget", |rig| {
        rig.shows(one, "click ring;")
    });

    let profile = rig.profile;
    View::set_pane_context(
        &mut rig.v,
        Vec::new(),
        profile,
        Vec::new(),
        Some(WorkspaceId::new()),
    );
    rig.entries.clear();
    rig.list(&["Gamma"]);
    rig.until("the other workspace's pages", |rig| rig.shows(one, "Gamma"));
    for gone in ["Alpha", "Beta", "click ring;"] {
        assert!(!rig.shows(one, gone), "{gone} is of the workspace before");
    }
}

/// Two apps side by side, each with the same task in its list.
fn two_with_a_task() -> (Rig, u64, u64, koru_core::NodeId) {
    let mut rig = Rig::new();
    let one = rig.open("One");
    let two = rig.open("Two");
    let at = rig.v.tabs().active();
    assert!(rig.v.move_tab_to_split(at, SplitSide::Right));
    rig.until("both are on screen", |rig| {
        rig.pane(one).is_shown() && rig.pane(two).is_shown()
    });
    let task = rig.seed(one);
    rig.seed(two);
    (rig, one, two, task)
}

/// Tick the task in the app in `tab`. What is asked of the store.
fn tick(rig: &mut Rig, tab: u64) -> TaskCommand {
    let check = rig.node(tab, Role::CheckBox).occurrence;
    assert!(
        rig.v
            .accessibility_action(&mut rig.w.ws, check, Action::Click, None)
    );
    let mut asked = View::take_wants_task_commands(&mut rig.v);
    assert_eq!(asked.len(), 1, "asked of the store once");
    asked.remove(0)
}

/// A tick in an app's task list is asked of the store in that app's name.
/// When it does not happen, the row goes back in the app that asked and the
/// app beside it, which showed nothing, is left alone.
#[test]
fn a_tick_that_does_not_happen_goes_back_in_the_app_that_asked() {
    for refused_before_it_was_tried in [false, true] {
        let (mut rig, one, two, _) = two_with_a_task();
        let command = tick(&mut rig, two);
        assert_eq!((rig.echoes(one), rig.echoes(two)), (0, 1));
        assert!(if refused_before_it_was_tried {
            View::task_command_rejected(&mut rig.v, &command, "full")
        } else {
            View::task_command_failed(&mut rig.v, &command, "no")
        });
        assert_eq!((rig.echoes(one), rig.echoes(two)), (0, 0));
    }
}

/// When it happens, the app that asked waits for its own write, and the app
/// beside it asks what the tasks are now.
#[test]
fn a_tick_that_lands_is_heard_by_the_app_beside_it_too() {
    let (mut rig, one, two, task) = two_with_a_task();
    let command = tick(&mut rig, two);
    let TaskCommand::Complete { document, .. } = &command else {
        panic!("a tick completes a task: {command:?}");
    };
    let landed = Landed {
        workspace: Some(rig.workspace),
        document: *document,
        node: Some(task),
        caret: None,
        receipt: Some(koru_workspace::tasks::WriteReceipt {
            peer: 7,
            counter: 9,
        }),
        published: true,
        planted: None,
    };
    View::task_command_landed(&mut rig.v, &landed);
    assert_eq!((rig.asked_again(one), rig.asked_again(two)), (1, 1));
    assert_eq!(rig.echoes(two), 1, "still ticked, until the store says");
}

/// One page, open in one of Koru's tabs and in an app beside it, is one page:
/// what is typed in either shows in the other, and one undo takes back the
/// last of it wherever it was typed.
#[test]
fn a_page_open_in_a_tab_and_in_an_app_beside_it_is_one_page() {
    let mut rig = Rig::new();
    // The page in front, as the store hands it over.
    let alpha = rig.entries[0].id;
    let root = a_document(&mut rig.w.ws, "Alpha");
    rig.w.ws.stamp_document_id(alpha).unwrap();
    rig.w
        .ws
        .insert(
            koru_core::Parent::Node(root),
            koru_core::Node::paragraph("Fern notes").unwrap(),
        )
        .unwrap();
    rig.w.ws.enable_undo();
    assert!(rig.v.open_node(&rig.w.ws, root));
    rig.v.active_document = Some(alpha);
    assert!(rig.page_words().contains("Fern notes"));

    let one = rig.open("One");
    rig.beside();
    rig.until("both are on screen", |rig| rig.pane(one).is_shown());
    rig.click(rig.named(one, "Alpha").bounds.unwrap());
    rig.until("the app asks for the page", |rig| {
        View::child_document_request(&rig.v).is_some()
    });
    let request = View::child_document_request(&rig.v).unwrap();
    assert_eq!(request.document, alpha);
    assert!(View::accept_child_document(&mut rig.v, request, &rig.w.ws));
    assert!(View::child_document_loaded(&mut rig.v, request, &rig.w.ws));
    rig.pass();
    assert!(
        rig.shows(one, "Fern notes"),
        "the app's editor shows the page"
    );

    // Typed in the app, read in Koru's tab.
    let editor = rig
        .said(one)
        .into_iter()
        .find(|node| node.role == Role::Group && node.label.as_deref() == Some("Alpha"))
        .expect("the app's editor")
        .bounds
        .unwrap();
    rig.click(editor);
    rig.type_("Q");
    rig.pass();
    assert!(rig.shows(one, "Q"));
    assert!(rig.page_words().contains('Q'), "{}", rig.page_words());

    // Typed in Koru's tab, read in the app.
    let content = rig.v.content();
    rig.click(Rect::new(
        content.x + 40.0,
        content.y + row_y(1) - 10.0,
        40.0,
        20.0,
    ));
    rig.type_("Z");
    rig.pass();
    assert!(rig.page_words().contains('Z'), "{}", rig.page_words());
    assert!(rig.shows(one, "Z"), "the app's editor follows");

    // One history: undo in Koru's tab takes back what was typed there, and
    // again what was typed in the app.
    for gone in ['Z', 'Q'] {
        assert!(View::key(
            &mut rig.v,
            &mut rig.w.ws,
            &ch("z"),
            None,
            PRIMARY
        ));
        rig.pass();
        assert!(!rig.page_words().contains(gone), "{}", rig.page_words());
        assert!(!rig.shows(one, &gone.to_string()));
    }
    assert!(rig.shows(one, "Fern notes"));
}

/// An app's script runs away from the window. One that never ends costs the
/// page beside it nothing: every key typed there lands.
#[test]
fn a_script_that_never_ends_costs_the_page_beside_it_no_keys() {
    let mut rig = Rig::new();
    let root = a_document(&mut rig.w.ws, "Notes");
    assert!(rig.v.open_node(&rig.w.ws, root));
    let spin = rig.start(
        "Spin",
        "export const init = () => ({});\nexport const onEvent = (s) => s;\n\
         export function render() { for (;;) {} }",
    );
    rig.beside();
    assert!(rig.pane(spin).is_shown() && rig.pane(spin).is_running());

    let content = rig.v.content();
    rig.click(Rect::new(
        content.x + 40.0,
        content.y + row_y(1) - 10.0,
        40.0,
        20.0,
    ));
    let started = Instant::now();
    for letter in "thequickbrownfoxjumpsoverthelazydog".chars() {
        rig.type_(&letter.to_string());
        rig.pass();
    }
    assert!(
        rig.page_words()
            .contains("thequickbrownfoxjumpsoverthelazydog"),
        "{}",
        rig.page_words()
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the window waited for the script"
    );
    assert!(!rig.shows(spin, "Alpha"), "it never drew");
}
