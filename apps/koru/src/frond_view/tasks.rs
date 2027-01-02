// SPDX-License-Identifier: MPL-2.0

//! Koru's own task list inside a Frond. A Frond says where it goes and which
//! queue or list it shows. **What is done to a task goes to the store from
//! here**, by the same commands as Classic Koru's page, so it works whatever
//! the script is doing.

use std::collections::VecDeque;
use std::time::Instant;

use koru_core::ids::ListId;
use koru_core::schema::WorkspaceDoc;
use koru_core::system::ListNode;
use koru_core::tasks::Bucket;
use koru_core::{DocumentId, NodeId, WorkspaceId};
use koru_draw::geometry::Rect;
use koru_draw::{ImageCache, scene};
use koru_frond_runtime::tree::{BucketName, FrondTree, SlotName};
use koru_i18n::Key;
use koru_workspace::Workspace;
use koru_workspace_host::View;
use koru_workspace_host::tasks::{Landed, TaskCommand};
use vello::Scene;
use vello::kurbo::Affine;

use crate::mainview::tasks::TaskEvents;
use crate::panes::explore::rail::RailTarget;
use crate::tasks_view::query::{DayWatch, WriteRequirement};
use crate::tasks_view::{ListFace, Request, TasksView, commands};

/// What the pane needs its window for.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Wants {
    Open(DocumentId, Option<NodeId>),
    /// Something only Classic Koru does.
    Refused,
}

pub(super) struct TasksPane {
    /// The place's id, by the Frond. `None` when it shows no tasks.
    id: Option<String>,
    /// `None` for an id that is no list's.
    target: Option<RailTarget>,
    view: Option<TasksView>,
    place: Rect,
    enabled: bool,

    workspace: Option<WorkspaceId>,
    lists: Vec<ListFace>,
    /// The table has arrived, so a list that is not in it is not there.
    lists_known: bool,

    /// The store saying tasks changed, wherever they were changed.
    told: TaskEvents,
    day: DayWatch,
    commands: Vec<TaskCommand>,
    /// Sent and not answered, oldest first.
    owed: VecDeque<TaskCommand>,
    held: bool,
}

impl TasksPane {
    pub fn new(wake: super::Wake) -> Self {
        let mut told = TaskEvents::default();
        told.set_waker(wake);
        Self {
            id: None,
            target: None,
            view: None,
            place: Rect::new(0.0, 0.0, 0.0, 0.0),
            enabled: koru_features::tasks(),
            workspace: None,
            lists: Vec::new(),
            lists_known: false,
            told,
            day: DayWatch::default(),
            commands: Vec::new(),
            owed: VecDeque::new(),
            held: false,
        }
    }

    /// Another workspace: nothing of the last one is kept.
    pub fn reset(&mut self, workspace: Option<WorkspaceId>) {
        self.id = None;
        self.target = None;
        self.view = None;
        self.workspace = workspace;
        self.lists.clear();
        self.lists_known = false;
        self.commands.clear();
        self.owed.clear();
        self.held = false;
    }

    /// Follow a new tree. A pane that moved is the same pane; one that left is
    /// forgotten.
    pub fn follow(&mut self, tree: &FrondTree) {
        let slot = tree.slots().find(|slot| slot.slot == SlotName::TasksView);
        self.id = slot.map(|slot| slot.id.clone());
        let Some(slot) = slot.filter(|_| self.enabled) else {
            self.view = None;
            return;
        };
        self.target = match &slot.list_id {
            Some(list) => ListId::parse(list).map(RailTarget::List),
            None => Some(RailTarget::Bucket(match slot.bucket {
                None | Some(BucketName::Today) => Bucket::Today,
                Some(BucketName::Next) => Bucket::Next,
                Some(BucketName::Upcoming) => Bucket::Upcoming,
                Some(BucketName::Later) => Bucket::Later,
                Some(BucketName::Completed) => Bucket::Completed,
            })),
        };
        match (self.target, &mut self.view) {
            (None, view) => *view = None,
            (Some(target), Some(view)) => {
                view.set_target(target);
            }
            (Some(target), view) => {
                let mut fresh = TasksView::new(target).collection_only().without_menus();
                fresh.set_lists(self.lists.clone());
                View::set_viewport(&mut fresh, self.place.w, self.place.h);
                *view = Some(fresh);
            }
        }
    }

    pub fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    /// Why there is no list to show, if there is not.
    pub fn notice(&self) -> Option<Key> {
        self.id.as_ref()?;
        if !self.enabled {
            return Some(Key::FrondTasksOff);
        }
        match self.target {
            None => Some(Key::FrondTaskListNotFound),
            Some(RailTarget::List(id))
                if self.lists_known && !self.lists.iter().any(|list| list.id == id) =>
            {
                Some(Key::FrondTaskListNotFound)
            }
            Some(_) => None,
        }
    }

    /// The page, when it is what the pane shows.
    pub fn page(&self) -> Option<&TasksView> {
        self.view.as_ref().filter(|_| self.notice().is_none())
    }

    pub fn page_mut(&mut self) -> Option<&mut TasksView> {
        if self.notice().is_some() {
            return None;
        }
        self.view.as_mut()
    }

    pub fn rect(&self) -> Rect {
        self.place
    }

    pub fn place(&mut self, place: Option<Rect>) {
        let place = place.unwrap_or(Rect::new(0.0, 0.0, 0.0, 0.0));
        let resized = (place.w, place.h) != (self.place.w, self.place.h);
        self.place = place;
        if resized && let Some(view) = &mut self.view {
            View::set_viewport(view, place.w, place.h);
        }
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        self.id.is_some() && self.place.contains(x, y)
    }

    fn local(&self, x: f32, y: f32) -> (f32, f32) {
        (x - self.place.x, y - self.place.y)
    }

    // ------------------------------------------------------- pointer and keys

    pub fn mouse_down(&mut self, ws: &mut WorkspaceDoc, x: f32, y: f32, ctrl: bool) -> bool {
        if !self.contains(x, y) {
            return false;
        }
        let (x, y) = self.local(x, y);
        if let Some(page) = self.page_mut() {
            View::mouse_down(page, ws, x, y, ctrl);
            self.held = true;
        }
        true
    }

    pub fn mouse_move(&mut self, x: f32, y: f32) -> bool {
        let (x, y) = self.local(x, y);
        self.page_mut()
            .is_some_and(|page| View::mouse_move(page, x, y))
    }

    pub fn mouse_up(&mut self, ws: &mut WorkspaceDoc) -> bool {
        if !std::mem::take(&mut self.held) {
            return false;
        }
        if let Some(page) = self.page_mut() {
            View::mouse_up(page, ws);
        }
        true
    }

    pub fn double_click(&mut self, ws: &WorkspaceDoc, x: f32, y: f32) -> bool {
        if !self.contains(x, y) {
            return false;
        }
        let (x, y) = self.local(x, y);
        self.page_mut()
            .is_some_and(|page| View::mouse_double_click(page, ws, x, y))
    }

    pub fn context_menu(&mut self, ws: &mut WorkspaceDoc, x: f32, y: f32) -> bool {
        if !self.contains(x, y) {
            return false;
        }
        let (x, y) = self.local(x, y);
        self.page_mut()
            .is_some_and(|page| View::context_menu(page, ws, x, y))
    }

    pub fn scroll(&mut self, delta: winit::event::MouseScrollDelta, at: (f32, f32)) -> bool {
        if !self.contains(at.0, at.1) {
            return false;
        }
        if let Some(page) = self.page_mut() {
            View::scroll_by(page, delta);
        }
        true
    }

    pub fn key(
        &mut self,
        ws: &mut WorkspaceDoc,
        key: &winit::keyboard::Key,
        text: Option<&str>,
        mods: winit::keyboard::ModifiersState,
    ) -> bool {
        self.page_mut()
            .is_some_and(|page| View::key(page, ws, key, text, mods))
    }

    pub fn set_mods(&mut self, mods: winit::keyboard::ModifiersState) {
        if let Some(view) = &mut self.view {
            View::set_mods(view, mods);
        }
    }

    // ----------------------------------------------------- what a person asked

    /// Answer the page, and say what is left for the window to do. Called
    /// after everything that can make it ask.
    pub fn drain(&mut self) -> Vec<Wants> {
        let mut wants = Vec::new();
        let Some(page) = &mut self.view else {
            return wants;
        };
        let request = page.take_request();
        let refused = [
            page.take_assignment_open().is_some(),
            page.take_artifact_open().is_some(),
            page.take_link_request().is_some(),
        ];
        if refused.contains(&true) {
            wants.push(Wants::Refused);
        }
        wants.extend(request.and_then(|request| self.answer(request)));
        wants
    }

    pub(super) fn answer(&mut self, request: Request) -> Option<Wants> {
        match request {
            request @ (Request::Complete { .. }
            | Request::SetDue { .. }
            | Request::SetPriority { .. }
            | Request::SetColor { .. }
            | Request::SetList { .. }
            | Request::SetRank { .. }
            | Request::Retitle { .. }
            | Request::Many(_)) => {
                self.commands.extend(commands::of(request));
                None
            }
            Request::Open { document, node, .. } | Request::ChoosePlace { document, node, .. } => {
                Some(Wants::Open(document, Some(node)))
            }
            Request::OpenNote { document } => Some(Wants::Open(document, None)),
            Request::Capture { .. }
            | Request::PageMenu { .. }
            | Request::ListColor { .. }
            | Request::RenameList { .. }
            | Request::AttachmentMenu { .. }
            | Request::OpenAttachment { .. }
            | Request::LinkExisting { .. }
            | Request::RowMenu { .. }
            | Request::RowsMenu { .. }
            | Request::RemoveTasks { .. } => Some(Wants::Refused),
        }
    }

    // -------------------------------------------------------------- the store

    pub fn take_commands(&mut self) -> Vec<TaskCommand> {
        let commands = std::mem::take(&mut self.commands);
        self.owed.extend(commands.iter().cloned());
        commands
    }

    /// The answer to one of this window's own commands.
    pub fn landed(&mut self, landed: &Landed) -> bool {
        if landed.workspace.is_some() && landed.workspace != self.workspace {
            return false;
        }
        let command = self.owed.pop_front();
        if let Some(view) = &mut self.view {
            view.echo_landed_command(landed, command.as_ref());
        }
        self.observed(landed)
    }

    /// A write to a task landed, from here or from another window.
    pub fn observed(&mut self, landed: &Landed) -> bool {
        if landed.workspace.is_some() && landed.workspace != self.workspace {
            return false;
        }
        self.ask_again(WriteRequirement::of_landed(landed));
        self.view.is_some()
    }

    /// A command did not happen. The row goes back to what the store has.
    /// `newest` for one that was refused before it was tried.
    pub fn failed(&mut self, command: &TaskCommand, newest: bool) {
        // One sent for the workspace shown before is not in the list.
        let mut owed = self.owed.iter();
        let at = if newest {
            owed.rposition(|owed| owed == command)
        } else {
            owed.position(|owed| owed == command)
        };
        let Some(at) = at else {
            return;
        };
        self.owed.remove(at);
        if let Some(view) = &mut self.view {
            view.echo_failed_command(Some(command), newest);
        }
        self.ask_again(None);
    }

    /// The document on screen changed a task: the list must include it.
    pub fn edited(&mut self, ws: &WorkspaceDoc) {
        self.ask_again(WriteRequirement::of_document(ws));
    }

    fn ask_again(&mut self, wanted: Option<WriteRequirement>) {
        let Some(view) = &mut self.view else {
            return;
        };
        match wanted {
            Some(wanted) => view.panel_mut().require(wanted),
            None => view.panel_mut().invalidate(),
        }
        view.mark_stale();
    }

    /// The task pressed is not in its document any more.
    pub fn gone(&mut self) {
        self.ask_again(None);
    }

    pub fn set_lists(&mut self, table: &[ListNode]) -> bool {
        let before = self.notice();
        self.lists = ListFace::all(table);
        self.lists_known = true;
        let lists = self.lists.clone();
        let renamed = self.view.as_mut().is_some_and(|view| view.set_lists(lists));
        renamed || before != self.notice()
    }

    pub fn adopt(&mut self, ws: &WorkspaceDoc) {
        if let Some(view) = &mut self.view {
            View::adopt(view, ws);
        }
    }

    // ------------------------------------------------------------------- time

    pub fn deadline(&self) -> Option<Instant> {
        self.page()?.panel().deadline()
    }

    pub fn animating(&self) -> bool {
        self.page().is_some_and(View::animating)
    }

    pub fn maintain(&mut self, ws: &WorkspaceDoc, now: Instant) -> bool {
        // Read even with nothing on screen: what waited is not news later.
        let changed = self.told.take_changed(self.workspace);
        let rolled = self.day.rolled(chrono::Local::now().date_naive());
        if changed || rolled {
            self.ask_again(None);
        }
        let live = self.told.live();
        let workspace = self.workspace;
        let shown = self.notice().is_none();
        let Some(view) = &mut self.view else {
            return false;
        };
        let target = view.target();
        let panel = view.panel_mut();
        panel.set_event_driven(live);
        if panel.maintain(workspace, Some(target), shown, now) {
            view.mark_stale();
        }
        // A row being dragged stays where the hand has it.
        !view.holding_rows() && view.catch_up(ws)
    }

    pub fn invalidate(&mut self) {
        if let Some(view) = &mut self.view {
            View::invalidate(view);
            View::set_viewport(view, self.place.w, self.place.h);
        }
    }

    pub fn draw(
        &mut self,
        scene: &mut Scene,
        root: Affine,
        workspace: &Workspace,
        images: &ImageCache,
        caret_on: bool,
        pointer: (f32, f32),
    ) {
        let r = self.place;
        let pointer = self.local(pointer.0, pointer.1);
        if self.view.is_some() {
            // The one place the store's client is in reach. No request is
            // made here.
            self.told.set_client(workspace.store_client());
        }
        let Some(page) = self.page_mut() else {
            return;
        };
        page.panel_mut().set_client(workspace.store_client());
        page.set_task_documents(workspace.task_list_documents());
        scene.push_clip_layer(
            vello::peniko::Fill::NonZero,
            root,
            &scene::rect(r.x, r.y, r.w, r.h),
        );
        View::draw(
            page,
            scene,
            workspace,
            images,
            root * Affine::translate((f64::from(r.x), f64::from(r.y))),
            caret_on,
            pointer,
        );
        scene.pop_layer();
    }
}
