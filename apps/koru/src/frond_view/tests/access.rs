// SPDX-License-Identifier: MPL-2.0

//! What a screen reader holds, kept the way one keeps it: a whole tree once,
//! and then differences. A parent that names a child nobody sent ends the
//! program inside AccessKit, so every step is walked from the root.

use std::collections::HashMap as Map;
use std::sync::{Arc, Mutex};

use accesskit::{Node, NodeId, TreeUpdate};
use koru_window::{AccessibilityPending as Pending, AccessibilityProvider as Provider};
use koru_workspace_host::accessibility::{PaneAccessibility, WindowSemantics};

use super::slots::Desk;
use super::tasks::{BENCH, Bench};
use super::*;

const VIEW: ViewSlot = ViewSlot::from_raw(1);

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

struct Reader {
    access: PaneAccessibility,
    adapter: Adapter,
    nodes: Map<NodeId, Node>,
    root: Option<NodeId>,
}

impl Reader {
    fn attached() -> Self {
        let adapter = Adapter::default();
        adapter.0.lock().unwrap().0.initial_tree = true;
        let window = WindowSlot::from_raw(0);
        Self {
            access: PaneAccessibility::new(window, VIEW, Some(Box::new(adapter.clone()))),
            adapter,
            nodes: Map::new(),
            root: None,
        }
    }

    /// One pass of the shell's, and what the reader has after it.
    fn hears(&mut self, view: &FrondPane) -> Vec<String> {
        self.access.observe(view.semantics_revision());
        let poll = self.access.poll();
        assert!(poll.snapshot, "it changed, and nothing was sent");
        let scope = if poll.full {
            Reach::Whole
        } else {
            Reach::Delta
        };
        assert_eq!(poll.full, self.root.is_none(), "whole once, then changes");
        self.access.publish(&WindowSemantics {
            window: self.access.slot(),
            label: "Frond".into(),
            scale: 1.0,
            client: Rect::new(0.0, 0.0, 900.0, 600.0),
            focus: view.accessibility_focus(VIEW),
            children: view.semantics(VIEW, scope),
            scope,
            retired: Vec::new(),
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
    fn walk(&self, held: NodeId) -> Vec<String> {
        let mut seen = std::collections::HashSet::new();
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

fn has(labels: &[String], word: &str) -> bool {
    labels.iter().any(|label| label.contains(word))
}

/// A page opens, tabs come, the script replaces the whole tree, an error
/// comes and goes, and the last tab leaves.
#[test]
fn every_change_reaches_a_reader_that_has_the_tree_before_it() {
    let mut bench = Bench::new();
    let mut reader = Reader::attached();
    let first = reader.hears(bench.view());
    assert!(has(&first, "Alpha") && has(&first, "Call the clinic"));

    let b = bench.desk.b.clone();
    bench.desk.pick(&b);
    bench.desk.click_editor();
    assert!(has(&reader.hears(bench.view()), "Beta"));

    bench.desk.f.source.write("frond.js", "export const = 1");
    bench.desk.f.until(|f| f.view.faults.shown().is_some());
    assert!(has(&reader.hears(bench.view()), "script_invalid"));

    // Nothing but the editor, under ids that were never seen.
    let bare = r#"
export const init = () => ({});
export const onEvent = () => {};
export const render = () => ({ root: { type: "Column", align: "stretch", children: [
  { type: "Text", text: "Replaced" },
  { type: "HostSlot", id: "other", slot: "document_editor" },
] } });"#;
    bench.desk.f.source.write("frond.js", bare);
    bench
        .desk
        .f
        .until(|f| format!("{:?}", f.view.snapshot).contains("Replaced"));
    let replaced = reader.hears(bench.view());
    assert!(has(&replaced, "Replaced") && !has(&replaced, "Astray"));
    assert!(!has(&replaced, "script_invalid"));

    bench.desk.f.source.write("frond.js", BENCH[1].1);
    bench.desk.f.until(|f| f.view.tasks.page().is_some());
    assert!(!has(&reader.hears(bench.view()), "Replaced"));
    // Without a place for tabs there was only the page in the editor.
    for document in bench.desk.tabs() {
        bench.desk.click_tab(document, true);
        bench.desk.load();
    }
    assert_eq!(bench.desk.shown(), None);
    reader.hears(bench.view());
}

/// In Arabic the picture is turned round, and what is read out is not.
#[test]
fn arabic_is_read_in_the_same_order_and_opened_with_the_other_arrow() {
    fn labels(node: &SemanticNode, out: &mut Vec<String>) {
        out.extend(node.label.clone());
        node.children.iter().for_each(|child| labels(child, out));
    }
    let read = |f: &Fixture| {
        let mut out = Vec::new();
        labels(&f.said(), &mut out);
        out
    };
    let mut f = Fixture::started();
    let row = f.row(&f.folder);
    let latin = f.view.frame.node(row).unwrap().rect;
    // The words of the row, not Koru's own, which are in the language too.
    let of_the_frond = |all: Vec<String>| -> Vec<String> {
        let own = ["Tasks", "Find a page", "Field notes"];
        all.into_iter()
            .filter(|word| own.contains(&word.as_str()))
            .collect()
    };
    let before = of_the_frond(read(&f));
    assert_eq!(before.first().map(String::as_str), Some("Tasks"));

    f.view.lang = Lang::Ar;
    f.view.layout();
    let arabic = f.view.frame.node(row).unwrap().rect;
    assert!(arabic.x > latin.x + 400.0, "{latin:?} {arabic:?}");
    assert_eq!(of_the_frond(read(&f)), before);

    f.view.focus = Some(FocusTarget::FrondControl(lower::key(
        "list",
        &["documents"],
    )));
    f.key(NamedKey::ArrowRight);
    f.key(NamedKey::ArrowLeft);
    // The first says "shut", which it is, and the second opens it. Followed
    // by hand: a pass of the shell would put the window's language back.
    let shown = |f: &Fixture| format!("{:?}", f.view.snapshot).contains("Interviews");
    while !shown(&f) {
        f.woken.recv_timeout(Duration::from_secs(20)).unwrap();
        f.view.drain();
    }
}

/// F12 names what is under the pointer by what holds it.
#[test]
fn the_inspector_finds_the_editor_inside_the_frond_window() {
    let _theme = crate::tests::lock_theme();
    let mut desk = Desk::over(&BENCH);
    let a = desk.a.clone();
    desk.pick(&a);
    let blank = WorkspaceDoc::create(desk.workspace, "blank").unwrap();
    let workspace = Workspace::new(std::mem::replace(&mut desk.f.ws, blank));
    let frame = koru_draw::inspect::Frame::begin(
        1,
        Affine::IDENTITY,
        koru_draw::scene::rect(0.0, 0.0, 900.0, 600.0),
    );
    desk.f.view.draw(
        &mut Scene::new(),
        &workspace,
        &ImageCache::default(),
        Affine::IDENTITY,
        false,
        (-1.0, -1.0),
    );
    let seen = frame.finish();
    assert!(!seen.truncated);
    let held_by = |r: Rect| {
        let at = seen
            .pick(f64::from(r.x + r.w * 0.5), f64::from(r.y + r.h * 0.5))
            .expect("something is there");
        std::iter::successors(Some(at), |at| seen.records[*at].parent)
            .map(|at| seen.records[at].name)
            .collect::<Vec<_>>()
    };
    let input = desk.f.view.input_rect("find").unwrap();
    let tasks = desk.f.view.tasks.rect();
    let editor = desk.f.view.slots.editor_rect();
    for place in [input, tasks, editor] {
        let names = held_by(place);
        assert!(names.len() > 1, "{names:?}");
        assert_eq!(names.last(), Some(&"KoruFrondWindow"), "{names:?}");
    }
}

/// The thread goes with its window, and the same folder opens again.
#[test]
fn a_closed_window_lets_go_and_the_frond_opens_again() {
    let mut f = Fixture::started();
    let (frond, profile) = (f.view.frond.clone(), f.profile);
    let blank = fixture(&STARTER).view;
    let held = Arc::strong_count(&frond.source);
    drop(std::mem::replace(&mut f.view, blank));
    assert!(Arc::strong_count(&frond.source) < held);
    let (wake, woken) = channel();
    let wake = Mutex::new(wake);
    f.view = FrondPane::in_window(
        frond,
        Arc::new(move || {
            let _ = wake.lock().unwrap().send(());
        }),
    );
    f.view.set_viewport(900.0, 600.0);
    f.woken = woken;
    f.profile = profile;
    f.open(WorkspaceId::new());
    f.until(|f| f.shows(&f.folder));
}
