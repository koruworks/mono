// SPDX-License-Identifier: MPL-2.0

//! The task list, the text field and the caption, beside the editor.

use koru_workspace_host::ImeTargetId;
use koru_workspace_host::tasks::{Landed, TaskCommand};

use super::super::tasks::{TasksPane, Wants};
use super::slots::Desk;
use super::*;
use crate::manager_view::ManagerView;
use crate::tasks_view::Request;

/// Tabs in the caption, a field, and the task list beside the editor. Says
/// back everything it is told.
pub(super) const BENCH: [(&str, &str); 2] = [
    (
        "manifest.json",
        r#"{"manifest_version":1,"id":"koru.test","name":"T","version":"1","entry":"frond.js",
            "capabilities":["workspace:read","docs:read","host:document_editor","host:tasks_view"]}"#,
    ),
    (
        "frond.js",
        r#"
export function init() { return { log: [], token: 0, where: { bucket: "today" } } }
export function onEvent(state, event, koru) {
  if (event.type === "click" && event.id === "clear") return { ...state, token: state.token + 1 };
  if (event.type === "click") return { ...state, where: { listId: "no-such-list" } };
  if (event.type === "select") { koru.openDocument(event.itemId); return state }
  const said = [event.type, event.documentId ?? event.value, event.source].filter(Boolean).join(" ");
  return { ...state, log: [...state.log, `${said};`] };
}
export function render(state, koru) {
  const items = koru.documents().map((d) => ({ id: d.id, label: d.title }));
  return { caption: { type: "TabStrip", id: "strip" }, root: { type: "Split", width: 260, children: [
    { type: "Column", align: "stretch", children: [
      { type: "Text", text: state.log.join("|") },
      { type: "Input", id: "find", placeholder: "Find", resetToken: state.token },
      { type: "Button", id: "clear", label: "Clear" },
      { type: "Button", id: "astray", label: "Astray" },
      { type: "VirtualList", id: "documents", label: "Documents", items },
    ] },
    { type: "Split", children: [
      { type: "HostSlot", id: "editor", slot: "document_editor" },
      { type: "HostSlot", id: "todo", slot: "tasks_view", ...state.where },
    ] },
  ] } };
}
"#,
    ),
];

/// [`BENCH`] with Alpha open, and a task at the end of Beta in the task list.
pub(super) struct Bench {
    pub desk: Desk,
    task: NodeId,
}

impl Bench {
    pub fn new() -> Self {
        let mut desk = Desk::over(&BENCH);
        let beta = &mut desk.shelf[1];
        let root = koru_workspace::document_root(beta).unwrap();
        let task = beta
            .insert(
                koru_core::Parent::Node(root),
                koru_core::Node::paragraph("Call the clinic").unwrap(),
            )
            .unwrap();
        koru_core::tasks::ensure_task(beta, task, koru_core::attributes::TaskReason::Explicit)
            .unwrap();
        let a = desk.a.clone();
        desk.pick(&a);
        let mut bench = Self { desk, task };
        bench.seed();
        bench
    }

    /// More tasks than fit, and the wheel over them. How far they went.
    pub fn scroll_many_tasks(&mut self) -> f32 {
        self.seed_many(60);
        let r = self.view().tasks.rect();
        self.view().mouse_move(r.x + r.w * 0.5, r.y + r.h * 0.5);
        self.view().scroll_by(MouseScrollDelta::PixelDelta(
            winit::dpi::PhysicalPosition::new(0.0, -200.0),
        ));
        self.view().tasks.page().unwrap().scroll_for_test()
    }

    fn seed(&mut self) {
        self.seed_many(1);
    }

    /// The rows the store would have answered with: this one, and others of
    /// the same page after it.
    fn seed_many(&mut self, count: usize) {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 11, 13).unwrap();
        let (workspace, document) = (self.desk.workspace, self.desk.b.id);
        let row = koru_store_wire::tasks::TaskRow {
            workspace: koru_store_core::ids::WorkspaceId::from_uuid(workspace.as_uuid()),
            document: koru_store_core::ids::DocumentId::from_uuid(document.as_uuid()),
            node: self.task.to_storage(),
            task: format!(
                "task:{}:{}:{}",
                workspace.to_storage(),
                document.to_storage(),
                self.task.to_storage()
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
        let mut rows = vec![row];
        for at in 1..count {
            let mut other = rows[0].clone();
            other.node = NodeId::new();
            other.title = format!("Task {at}");
            rows.push(other);
        }
        let page = self.view().tasks.page_mut().expect("the task list");
        page.seed_for_test(rows, today);
    }

    pub fn view(&mut self) -> &mut FrondView {
        &mut self.desk.f.view
    }

    fn act(&mut self, part: ControlPart, action: Action) -> bool {
        let slot = ViewSlot::from_raw(1);
        let window = self.view().window;
        let target = Occurrence::model(window, slot, self.task.as_uuid(), part);
        self.desk
            .f
            .view
            .accessibility_action(&mut self.desk.f.ws, target, action, None)
    }

    fn open_task(&mut self) {
        assert!(self.act(crate::tasks_view::accessibility::parts::ROW, Action::Click));
    }

    fn tick(&mut self) -> TaskCommand {
        assert!(self.act(
            crate::tasks_view::accessibility::parts::CHECK,
            Action::Click
        ));
        let mut commands = self.view().take_wants_task_commands();
        assert_eq!(commands.len(), 1);
        assert!(
            self.view().take_wants_task_commands().is_empty(),
            "asked once"
        );
        commands.remove(0)
    }

    fn echoes(&mut self) -> usize {
        self.view().tasks.page().unwrap().echoes_for_test()
    }

    fn landed(&self, workspace: WorkspaceId) -> Landed {
        Landed {
            workspace: Some(workspace),
            document: self.desk.b.id,
            node: Some(self.task),
            caret: None,
            receipt: Some(koru_workspace::tasks::WriteReceipt {
                peer: 7,
                counter: 9,
            }),
            published: true,
            planted: None,
        }
    }

    fn wanted(&mut self) -> usize {
        let page = self.view().tasks.page_mut().unwrap();
        page.panel_mut().wanted_for_test().len()
    }

    fn click(&mut self, r: Rect) {
        let (x, y) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
        let f = &mut self.desk.f;
        f.view.mouse_move(x, y);
        f.view.mouse_down(&mut f.ws, x, y, false);
        f.view.mouse_up(&mut f.ws);
    }

    pub fn click_field(&mut self) {
        let r = self.view().input_rect("find").expect("the field");
        assert!(r.w > 200.0, "as wide as its column: {r:?}");
        self.click(r);
    }

    pub fn field(&mut self) -> String {
        self.view().inputs.text("find").to_owned()
    }

    pub fn type_(&mut self, words: &str) {
        for letter in words.chars() {
            self.desk
                .typed(&letter.to_string(), ModifiersState::empty());
        }
    }

    pub fn hears(&mut self, line: &str) {
        let line = format!("{line};");
        self.desk
            .f
            .until(|f| format!("{:?}", f.view.snapshot.as_ref().unwrap().tree).contains(&line));
    }
}

/// All of them, by name, so a new one is decided here before it compiles
/// into a click that does nothing.
#[test]
fn every_request_of_the_task_list_is_a_command_an_opened_page_or_a_notice() {
    let (document, node) = (DocumentId::new(), NodeId::new());
    let list = koru_core::ids::ListId::new();
    let at = (0.0, 0.0);
    let title = String::from("Call");
    let edits = vec![
        Request::Complete {
            document,
            node,
            completed: true,
        },
        Request::SetList {
            document,
            node,
            list: Some(list),
        },
        Request::SetDue {
            document,
            node,
            due: None,
        },
        Request::SetPriority {
            document,
            node,
            priority: None,
        },
        Request::SetColor {
            document,
            node,
            color: None,
        },
        Request::SetRank {
            document,
            node,
            rank: Some(1),
        },
        Request::Retitle {
            document,
            node,
            title: title.clone(),
        },
    ];
    let opens = vec![
        (
            Request::Open {
                document,
                node,
                new_tab: true,
            },
            Some(node),
        ),
        (Request::ChoosePlace { document, node, at }, Some(node)),
        (Request::OpenNote { document }, None),
    ];
    let refused = vec![
        Request::Capture {
            rank: None,
            title: title.clone(),
            due: None,
            list: None,
            priority: None,
        },
        Request::RowMenu {
            document,
            node,
            completed: false,
            native: false,
            list: None,
            pinned_today: false,
            at,
        },
        Request::RowsMenu {
            tasks: vec![(document, node)],
            native: Vec::new(),
            completed: false,
            at,
        },
        Request::RemoveTasks {
            tasks: vec![(document, node)],
        },
        Request::ListColor { list, at },
        Request::RenameList { list, name: title },
        Request::PageMenu { at, lane: false },
        Request::AttachmentMenu { file: document, at },
        Request::OpenAttachment { file: document },
        Request::LinkExisting { document },
    ];
    // `Many` is the one left: a run of the edits.
    assert_eq!(edits.len() + opens.len() + refused.len() + 1, 21);

    let mut pane = TasksPane::new(Arc::new(|| {}));
    for edit in edits.clone() {
        assert_eq!(pane.answer(edit.clone()), None, "{edit:?}");
        assert_eq!(pane.take_commands().len(), 1, "{edit:?}");
    }
    assert_eq!(pane.answer(Request::Many(edits.clone())), None);
    assert_eq!(pane.take_commands().len(), edits.len());
    for (open, node) in opens {
        assert_eq!(pane.answer(open), Some(Wants::Open(document, node)));
    }
    for request in refused {
        assert_eq!(
            pane.answer(request.clone()),
            Some(Wants::Refused),
            "{request:?}"
        );
    }
    assert!(pane.take_commands().is_empty());
}

#[test]
fn a_task_opens_its_page_at_the_task_and_tells_the_frond() {
    let mut bench = Bench::new();
    let b = bench.desk.b.clone();
    bench.open_task();
    let request = bench
        .view()
        .child_document_request()
        .expect("asked at once");
    assert_eq!(request.document, b.id);
    bench.desk.load();
    assert_eq!(bench.desk.shown(), Some(b.id));
    let leaf = bench.view().slots.shown().unwrap();
    let scroll = koru_editor::Editing::view(leaf).scroll;
    assert!(scroll > 0.0, "the task is at the end of a long page");
    bench.desk.hears("document_opened", &b, "tasks_view;");

    // Pressed again with its page on screen, the page goes to it again.
    let leaf = bench.view().slots.shown_mut().unwrap();
    koru_editor::Editing::view_mut(leaf).scroll = 0.0;
    bench.open_task();
    assert!(bench.view().child_document_request().is_none());
    let leaf = bench.view().slots.shown().unwrap();
    assert!(koru_editor::Editing::view(leaf).scroll > 0.0);
}

#[test]
fn a_task_that_is_gone_says_so_and_leaves_the_page() {
    let mut bench = Bench::new();
    let (a, b) = (bench.desk.a.id, bench.desk.b.id);
    let task = std::mem::replace(&mut bench.task, NodeId::new());
    bench.seed();
    bench.open_task();
    let request = bench.view().child_document_request().unwrap();
    let doc = &bench.desk.shelf[1];
    assert_eq!(doc.own_document_id(), Some(b));
    assert!(!bench.desk.f.view.accept_child_document(request, doc));
    assert!(bench.desk.notice(Key::MiniAppTaskGone));
    assert_eq!(bench.desk.shown(), Some(a));
    assert!(bench.view().child_document_request().is_none());
    assert_ne!(task, bench.task);
}

#[test]
fn a_tick_goes_to_the_store_and_comes_back_when_it_does_not_happen() {
    let mut bench = Bench::new();
    let workspace = bench.desk.workspace;
    let command = bench.tick();
    let node = bench.task;
    assert!(matches!(command, TaskCommand::Complete { node: n, completed: true, .. } if n == node));
    assert_eq!(bench.echoes(), 1, "ticked on screen before the store says");
    let landed = bench.landed(workspace);
    assert!(bench.view().task_command_landed(&landed));
    assert_eq!(bench.wanted(), 1, "waits to be told of its own write");

    for refused_before_it_was_tried in [false, true] {
        let mut bench = Bench::new();
        let command = bench.tick();
        assert!(if refused_before_it_was_tried {
            bench.view().task_command_rejected(&command, "full")
        } else {
            bench.view().task_command_failed(&command, "no")
        });
        assert_eq!(bench.echoes(), 0, "the row is as the store has it");
        assert!(bench.desk.notice(Key::MiniAppTaskFailed));
    }
}

/// What another window did in another workspace, or this one did in the last,
/// is not about the tasks on screen.
#[test]
fn news_of_another_workspace_changes_nothing_here() {
    let mut bench = Bench::new();
    let elsewhere = bench.landed(WorkspaceId::new());
    assert!(!bench.view().task_command_observed(&elsewhere));
    assert_eq!(bench.wanted(), 0);
    let command = bench.tick();
    assert!(!bench.view().task_command_landed(&elsewhere));
    assert_eq!((bench.wanted(), bench.echoes()), (0, 1));
    let here = bench.landed(bench.desk.workspace);
    assert!(bench.view().task_command_observed(&here));
    assert_eq!(bench.wanted(), 1);

    // The same documents under another profile are another place: nothing of
    // the last one is kept, and an answer still on its way finds nothing.
    let workspace = bench.desk.workspace;
    let profile = ProfileId::new();
    let view = bench.view();
    view.set_pane_context(Vec::new(), profile, Vec::new(), Some(workspace));
    assert!(view.tasks.page().is_none());
    view.task_command_failed(&command, "late");
    assert!(view.take_wants_task_commands().is_empty());
}

/// Exactly one place is typed into, whichever it is.
#[test]
fn typing_goes_to_one_of_the_field_the_tasks_and_the_editor() {
    let mut bench = Bench::new();
    let page = bench.desk.words();
    bench.click_field();
    bench.type_("lab q");
    assert_eq!(bench.field(), "lab q");
    assert_eq!(bench.desk.words(), page);
    assert_eq!(bench.echoes(), 0, "the space ticked nothing");
    bench.hears("input lab q");
    assert!(
        !bench
            .desk
            .heard()
            .contains("input l;|input la;|input lab;|"),
        "quick typing is said once"
    );

    let tasks = bench.view().tasks.rect();
    bench.click(Rect::new(tasks.x, tasks.y + tasks.h - 40.0, tasks.w, 20.0));
    assert!(bench.view().in_tasks());
    bench.type_("zz");
    assert_eq!(bench.field(), "lab q");
    assert_eq!(bench.desk.words(), page);
    assert!(View::ime_target(bench.view()).is_none());

    bench.desk.click_editor();
    bench.type_("Q");
    assert!(bench.desk.words().contains('Q'));
    assert_eq!(bench.field(), "lab q");

    // Round them all with one key, and back.
    let mut seen = Vec::new();
    for _ in 0..4 {
        assert!(bench.desk.f.key(NamedKey::F6));
        seen.push(bench.view().focus.clone().unwrap());
    }
    let slot = |id: &str| FocusTarget::Slot(id.into());
    assert_eq!(seen[0], FocusTarget::Kernel(CLASSIC));
    assert_eq!(seen[1], FocusTarget::at(lower::key("input", &["find"])));
    assert_eq!(seen[2..], [slot("todo"), slot("editor")]);
}

#[test]
fn an_input_method_writes_where_the_keyboard_is_and_nowhere_else() {
    use winit::event::Ime;
    let mut bench = Bench::new();
    let page = bench.desk.words();
    let ime = |bench: &mut Bench, target: ImeTargetId, event: Ime| {
        let f = &mut bench.desk.f;
        View::ime(&mut f.view, &mut f.ws, target, &event)
    };
    bench.click_field();
    let field = View::ime_target(bench.view()).expect("the field").id;
    ime(&mut bench, field, Ime::Preedit("ni".into(), Some((2, 2))));
    ime(&mut bench, field, Ime::Commit("你".into()));
    assert_eq!(bench.field(), "你");
    bench.hears("input 你");
    assert_eq!(bench.desk.words(), page);

    bench.desk.click_editor();
    let editor = View::ime_target(bench.view()).expect("the editor").id;
    assert_ne!(field, editor);
    // Late words for the field do not land in it, nor in the page.
    ime(&mut bench, field, Ime::Commit("好".into()));
    assert_eq!(bench.field(), "你");
    assert_eq!(bench.desk.words(), page);
    ime(&mut bench, editor, Ime::Commit("好".into()));
    assert!(bench.desk.words().contains('好'));
}

#[test]
fn a_field_keeps_its_words_until_the_frond_clears_it() {
    let mut bench = Bench::new();
    bench.click_field();
    bench.type_("lab");
    bench.hears("input lab");

    // Loaded again, the script starts with nothing and is told.
    bench.view().worker.as_ref().unwrap().reload();
    let before = bench.view().snapshot.as_ref().unwrap().generation;
    bench
        .desk
        .f
        .until(|f| f.view.snapshot.as_ref().unwrap().generation > before);
    assert_eq!(bench.field(), "lab");
    bench.hears("input lab");

    bench.desk.f.press(lower::key("button", &["clear"]));
    bench
        .desk
        .f
        .until(|f| f.view.inputs.text("find").is_empty());
    bench.click_field();
    bench.type_("x");
    assert!(bench.desk.f.key(NamedKey::Escape), "Escape empties it");
    assert_eq!(bench.field(), "");
}

#[test]
fn tabs_in_the_caption_are_pressed_and_the_room_beside_them_moves_the_window() {
    let mut bench = Bench::new();
    let (a, b) = (bench.desk.a.clone(), bench.desk.b.clone());
    bench.desk.pick(&b);
    let strip = bench.view().slots.strip_rect();
    assert!(strip.w > 300.0 && strip.y + strip.h <= theme::CAPTION_H);
    let classic = bench.view().frame.node(CLASSIC).unwrap().rect;
    assert!(strip.x + strip.w <= classic.x, "beside Koru's own controls");
    bench.desk.click_tab(a.id, false);
    assert!(bench.view().take_window_request().is_none());
    bench.desk.load();
    assert_eq!(bench.desk.shown(), Some(a.id));

    let f = &mut bench.desk.f;
    let x = strip.x + strip.w - 4.0;
    f.view.mouse_down(&mut f.ws, x, 10.0, false);
    assert!(matches!(
        f.view.take_window_request(),
        Some(WindowRequest::Drag)
    ));
}

#[test]
fn a_task_list_there_is_none_of_says_so() {
    let mut bench = Bench::new();
    let said = |bench: &mut Bench| format!("{:?}", bench.view().frame.semantics());
    let missing = t(crate::format::lang(), Key::FrondTaskListNotFound);
    assert!(!said(&mut bench).contains(missing));
    bench.desk.f.press(lower::key("button", &["astray"]));
    bench.desk.f.until(|f| f.view.tasks.notice().is_some());
    assert!(said(&mut bench).contains(missing));
    assert!(bench.view().tasks.page().is_none());
    // Nothing to give the keyboard to.
    let r = bench.view().tasks.rect();
    bench.click(r);
    assert!(!bench.view().in_tasks());
}

#[test]
fn a_screen_reader_finds_the_field_and_the_tasks_with_no_id_twice() {
    fn all<'a>(node: &'a SemanticNode, out: &mut Vec<&'a SemanticNode>) {
        out.push(node);
        node.children.iter().for_each(|child| all(child, out));
    }
    let mut bench = Bench::new();
    let root = bench.desk.f.said();
    let mut nodes = Vec::new();
    all(&root, &mut nodes);
    let mut ids: Vec<_> = nodes
        .iter()
        .map(|node| format!("{:?}", node.occurrence))
        .collect();
    let count = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), count, "an id was used twice");
    assert!(nodes.iter().any(|node| {
        node.label
            .as_deref()
            .is_some_and(|l| l.starts_with("Call the clinic"))
    }));
    let field = nodes
        .iter()
        .find(|node| node.role == Role::TextInput)
        .expect("the field");
    assert_eq!(field.label.as_deref(), Some("Find"));
    let field = field.occurrence;
    let before = bench.view().semantics_revision();
    let value = accesskit::ActionData::Value("lab".into());
    let f = &mut bench.desk.f;
    assert!(
        f.view
            .accessibility_action(&mut f.ws, field, Action::SetValue, Some(&value))
    );
    assert_eq!(bench.field(), "lab");
    assert_ne!(bench.view().semantics_revision(), before);
    bench.hears("input lab");
}

/// A checkbox ticked in the editor is the task list's news at once.
#[test]
fn a_task_changed_in_the_editor_is_asked_about_again() {
    let mut bench = Bench::new();
    let f = &mut bench.desk.f;
    f.view.task_touched = true;
    f.view.content_bursts(&f.ws);
    assert!(bench.wanted() > 0);
}

/// Through the enum the shipping window holds, which passes each call on by
/// hand: one it left out is a click that does nothing in the real application.
#[test]
fn the_window_koru_ships_carries_a_task_from_its_row_to_the_store_and_back() {
    let Bench { mut desk, task } = Bench::new();
    let slot = ViewSlot::from_raw(1);
    let target =
        |view: &FrondView, part| Occurrence::model(view.window, slot, task.as_uuid(), part);
    let check = target(&desk.f.view, crate::tasks_view::accessibility::parts::CHECK);
    let row = target(&desk.f.view, crate::tasks_view::accessibility::parts::ROW);
    let blank = fixture(&BENCH).view;
    let mut shipped = ManagerView::Frond(Box::new(std::mem::replace(&mut desk.f.view, blank)));
    let ws = &mut desk.f.ws;

    assert!(View::accessibility_action(
        &mut shipped,
        ws,
        row,
        Action::Click,
        None
    ));
    assert!(View::accessibility_action(
        &mut shipped,
        ws,
        check,
        Action::Click,
        None
    ));
    let command = View::take_wants_task_commands(&mut shipped).remove(0);
    assert!(View::task_command_rejected(&mut shipped, &command, "full"));

    let request = View::child_document_request(&shipped).expect("the page is asked for");
    assert_eq!(request.document, desk.b.id);
    let doc = &mut desk.shelf[1];
    assert!(View::accept_child_document(&mut shipped, request, doc));
    assert!(View::child_document_loaded(&mut shipped, request, doc));
    assert_eq!(
        View::editing_document(&shipped),
        Some((desk.workspace, desk.b.id))
    );

    // The real script hears of it, wakes the window, and draws again.
    let line = format!("document_opened {} tasks_view;", desk.b.id.to_storage());
    loop {
        View::maintain(&mut shipped, doc, Instant::now());
        let ManagerView::Frond(view) = &shipped else {
            panic!()
        };
        if format!("{:?}", view.snapshot.as_ref().unwrap().tree).contains(&line) {
            break;
        }
        desk.f
            .woken
            .recv_timeout(Duration::from_secs(20))
            .expect("the script answers");
    }
}

/// The starter's own filter and its button.
#[test]
fn the_starter_finds_a_page_by_name_and_hides_its_tasks() {
    let mut f = Fixture::started();
    let field = lower::key("input", &["filter"]);
    let r = f.view.frame.node(field).unwrap().rect;
    f.view.mouse_down(&mut f.ws, r.x + 40.0, r.y + 8.0, false);
    f.view.mouse_up(&mut f.ws);
    for letter in ["i", "N", "t"] {
        let key = WinitKey::Character(letter.into());
        f.view
            .key(&mut f.ws, &key, Some(letter), ModifiersState::empty());
    }
    // The page is inside a shut folder, and the folder's name does not match.
    f.until(|f| f.shows(&f.page) && !f.shows(&f.folder));
    assert!(f.view.tasks.page().is_some());
    f.press(lower::key("button", &["show-tasks"]));
    f.until(|f| f.view.tasks.page().is_none());
    assert_eq!(f.view.inputs.text("filter"), "iNt");
}
