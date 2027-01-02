// SPDX-License-Identifier: MPL-2.0

//! **A pane described by a script**: a window of its own
//! (`koru --frond <folder>`), or an app in one of Koru's tabs.
//!
//! The script says what the pane is made of and hears what a person did. It
//! never draws, never waits on this thread and never holds anything of
//! Koru's: it runs on its own thread (`koru-frond-runtime`), is sent a copy
//! of the workspace's listing, and answers with a tree. This module turns that
//! tree into Koru's own elements and keeps what must not depend on a script:
//! scrolling, the keyboard's place, and the bar over it.
//!
//! **One pane, two hosts** ([`Host`]). Everything inside the rectangle is the
//! same code in both, so a tab cannot drift from a window. What stands round
//! the pane is the host's: a window has a caption, its buttons and the way
//! back to Classic Koru; a tab has Koru round it already.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use accesskit::{Action, Role};
use koru_core::explore::ExploreEntry;
use koru_core::schema::WorkspaceDoc;
use koru_core::{DocumentId, NodeId, ProfileId, WorkspaceEntry, WorkspaceId};
use koru_draw::geometry::Rect;
use koru_draw::text::TextEngine;
use koru_draw::{ImageCache, el, theme};
use koru_frond_runtime::{
    Bundle, Code, FromWorker, FrondError, FrondEvent, FrondSnapshot, FrondSource, FrondWorker,
    FsFrondSource, HostCommand, Scope, Stage, WorkspaceInfo,
};
use koru_i18n::{Key, Lang, t};
use koru_keys::ShortcutId;
use koru_shell_chrome::status_chip;
use koru_ui::caption;
use koru_ui::tooltip::{Tooltip, TooltipContent};
use koru_window::WindowRequest;
use koru_workspace::{StoreTrouble, Workspace};
use koru_workspace_host::accessibility::{
    self, CaptionGeometry, ControlPart, ObjectKey, Occurrence, Revision, SemanticNode, ViewSlot,
    WindowSlot,
};
use koru_workspace_host::cli::Rejected;
use koru_workspace_host::tasks::{Landed, TaskCommand};
use koru_workspace_host::{ChildDocumentRequest, PaneRequest, View};
use vello::Scene;
use vello::kurbo::Affine;
use winit::event::MouseScrollDelta;
use winit::keyboard::{Key as WinitKey, ModifiersState, NamedKey};
use winit::window::CursorIcon;

use crate::mainview::accessibility::Shell;
use chrome::{CLASSIC, COPY, LEAVE, OFFLINE, RETRY, SURFACE};
pub(crate) use host::{Host, TabFrame, WindowFrame};
use host_slots::{Asked, HostSlots, forward_leaf_view};
use inputs::Inputs;
pub(crate) use lower::glyph;
use lower::{Lists, Target};
use tasks::{TasksPane, Wants};

mod chrome;
mod host;
mod host_slots;
mod inputs;
mod limit;
mod lower;
mod snapshot_bridge;
mod tasks;

/// The window's first size, and the smallest it may be made.
const SIZE: ((f32, f32), (f32, f32)) = ((1100.0, 720.0), (520.0, 320.0));
const LINE_SCROLL: f32 = 40.0;

/// Opens the Frond's folder, again for each worker.
pub(crate) type OpenSource = Arc<dyn Fn() -> Box<dyn FrondSource> + Send + Sync>;
pub(crate) type Wake = Arc<dyn Fn() + Send + Sync>;

/// Which Frond a window is for: what its manifest said when Koru started.
#[derive(Clone)]
pub(crate) struct Frond {
    pub id: String,
    pub name: String,
    pub source: OpenSource,
    pub kind: Kind,
    /// Set by the source when it looks for the app and its folder is not
    /// there: deleted, here or in another window. A pane says that instead
    /// of calling it an error.
    pub gone: Arc<std::sync::atomic::AtomicBool>,
}

/// Where an app comes from, which is also who names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// A folder a developer named. It is called what its manifest says.
    Folder,
    /// One of the person's own apps. It is called what its record says, and
    /// a new name does not start it again.
    Saved(koru_apps::AppId),
    /// A page of Koru's own that is written as an app: the Apps page. It
    /// takes no seat among the running, and Koru hears its buttons.
    Page,
}

impl Frond {
    /// A folder a developer named.
    pub(crate) fn folder(id: String, name: String, source: OpenSource) -> Self {
        Self {
            id,
            name,
            source,
            kind: Kind::Folder,
            gone: Arc::default(),
        }
    }
}

/// The Frond `--frond` names, or what to say and exit with.
pub(crate) fn load(dir: &std::path::Path) -> Result<Frond, Rejected> {
    if !koru_features::frond() {
        return Err(Rejected::frond_disabled());
    }
    // Made absolute now: the folder is read again long after this.
    let dir = std::path::absolute(dir).map_err(|e| Rejected::frond_invalid(e.to_string()))?;
    let source: OpenSource = Arc::new(move || Box::new(FsFrondSource::new(dir.clone())));
    let bundle =
        Bundle::load(&*source()).map_err(|error| Rejected::frond_invalid(error.to_string()))?;
    Ok(Frond::folder(
        bundle.manifest.id,
        bundle.manifest.name,
        source,
    ))
}

/// What an app is let read of a workspace: what a tab over it is told, made
/// from the same listing the same way. For trying a change to an app over
/// the workspace it is shown in, before the change is kept.
pub(crate) fn workspace_snapshot(
    workspace: koru_core::WorkspaceId,
    name: String,
    entries: &[ExploreEntry],
    trashed: &[ExploreEntry],
    lang: Lang,
) -> koru_frond_runtime::FrondWorkspaceSnapshot {
    let info = WorkspaceInfo {
        id: workspace.to_storage(),
        name,
    };
    snapshot_bridge::snapshot(info, entries, trashed, lang)
}

/// `koru --frond-check <dir>`: try the Frond, print what came of it, and the
/// code to exit with. Nothing here is a log, so what the script said may be in
/// it: it goes to whoever asked.
pub(crate) fn check(dir: &std::path::Path) -> i32 {
    if !koru_features::frond() {
        Rejected::frond_disabled()
            .for_check()
            .report(&koru_workspace_host::cli::program_name());
        return 2;
    }
    let tongues = Lang::ALL.map(|lang| koru_frond_runtime::check::Tongue {
        tag: lang.tag(),
        rtl: lang.is_rtl(),
    });
    let report = koru_frond_runtime::check::check(&FsFrondSource::new(dir), &tongues);
    let json = serde_json::to_string_pretty(&report).unwrap_or_default();
    // Not `println!`: a reader that has gone is no reason to panic.
    let _ = std::io::Write::write_all(&mut std::io::stdout(), format!("{json}\n").as_bytes());
    i32::from(report.status != koru_frond_runtime::check::Status::Ok)
}

/// What is wrong with the Frond now. A folder that cannot be loaded and a
/// call that failed are two things, and each is over when it is over.
#[derive(Default)]
struct Faults {
    load: Option<FrondError>,
    run: Option<FrondError>,
    /// The last of them was one too many, and nothing runs now.
    halted: bool,
}

impl Faults {
    fn at(&mut self, stage: Stage) -> &mut Option<FrondError> {
        match stage {
            Stage::Load => &mut self.load,
            Stage::Run => &mut self.run,
        }
    }

    /// The one to show, and what it is called. The folder's first: mending
    /// that is what will mend the other.
    fn shown(&self) -> Option<(Key, &FrondError)> {
        let load = self.load.as_ref().map(|error| {
            let unreadable = error.code == Code::SourceUnreadable;
            let title = if unreadable {
                Key::FrondFolderUnreadable
            } else {
                Key::FrondChangeNotLoaded
            };
            (title, error)
        });
        let (title, error) = load.or_else(|| Some((Key::FrondHasError, self.run.as_ref()?)))?;
        Some((
            if self.halted {
                Key::FrondStopped
            } else {
                title
            },
            error,
        ))
    }
}

/// Copy `text`. **Never the desktop's clipboard under test**: `koru-ui` stands
/// one in for its own tests only, and a suite that runs beside a person would
/// take away what they had copied.
#[cfg(not(test))]
fn put_on_clipboard(text: &str) {
    koru_ui::clipboard::put_plain(text);
}

#[cfg(test)]
thread_local! {
    static COPIED: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn put_on_clipboard(text: &str) {
    COPIED.with(|copied| *copied.borrow_mut() = Some(text.to_owned()));
}

/// How long the caption says a change was loaded.
const SAY_RELOADED: Duration = Duration::from_secs(2);

/// Who has the keyboard. One of them at a time, and only that one is typed
/// into.
#[derive(Clone, Debug, PartialEq, Eq)]
enum FocusTarget {
    /// Something Koru draws around the Frond.
    Kernel(el::Key),
    FrondControl(el::Key),
    /// A part of Koru inside the Frond, by the id the Frond gave its place.
    Slot(String),
    /// The Frond's own strip of open pages. Only in a tab of Koru's, where
    /// `Ctrl+Tab` and `Ctrl+W` are Koru's and the strip needs keys of its own.
    Strip,
}

impl FocusTarget {
    fn at(key: el::Key) -> Self {
        if [CLASSIC, RETRY, COPY, LEAVE, OFFLINE].contains(&key) {
            Self::Kernel(key)
        } else {
            Self::FrondControl(key)
        }
    }
}

/// What the wheel or a held scrollbar moves.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Scrolls {
    List(String),
    Panel(String),
}

/// A tab, and its close box, for a screen reader.
const TAB: &str = "frond-tab";
const CLOSE_TAB: &str = "frond-tab-close";
const WORDS: &str = "frond-editor-words";

pub struct FrondPane {
    frond: Frond,
    host: Host,
    wake: Wake,
    worker: Option<FrondWorker>,
    /// The worker's place among the apps running in this process. A tab's
    /// only: a window of its own is a process of its own.
    seat: Option<limit::Seat>,
    /// Whether the pane is on screen. A window of its own always is; a tab is
    /// told ([`Self::set_shown`]). **A hidden app is told nothing and its
    /// folder is not read.**
    shown: bool,
    /// Something to tell the script came while it was hidden.
    owed: bool,
    /// Which state of Koru the pane was last given, by Koru's own count.
    fed: u64,
    /// Whose listing `entries` is. The worker is for the same pair.
    scope: Option<(ProfileId, WorkspaceId)>,
    workspaces: Vec<WorkspaceEntry>,
    entries: Vec<ExploreEntry>,
    trashed: Vec<ExploreEntry>,
    lang: Lang,

    snapshot: Option<Arc<FrondSnapshot>>,
    faults: Faults,
    /// Until when the caption says so.
    reloaded: Option<Instant>,
    lists: Lists,
    slots: HostSlots,
    tasks: TasksPane,
    inputs: Inputs,
    /// The load the fields were last told to, so the next hears them too.
    told: Option<u64>,
    /// The editor changed a task, which the task list has yet to hear.
    task_touched: bool,

    engine: TextEngine,
    cache: el::TextCache,
    tree: el::El,
    frame: el::Frame,
    targets: HashMap<el::Key, Target>,
    stops: Vec<el::Key>,
    reading: HashMap<el::Key, usize>,

    viewport: (f32, f32),
    pointer: (f32, f32),
    pressed: Option<el::Key>,
    focus: Option<FocusTarget>,
    /// The last thing a person used was the keyboard, so its place is shown.
    by_keyboard: bool,
    /// What has its scrollbar held, and how far below its top.
    drag: Option<(Scrolls, f32)>,
    tooltip: Tooltip,
    trouble: Option<StoreTrouble>,
    trouble_open: bool,
    window: WindowSlot,

    requests: VecDeque<PaneRequest>,
    /// The buttons pressed on a page of Koru's own, for Koru to act on.
    presses: Vec<String>,
    /// The mark the tab strip draws for the app, where it has one of its
    /// own: what its record names.
    mark: Option<char>,
    debug: bool,
}

impl FrondPane {
    /// A window of its own: `koru --frond`.
    pub(crate) fn in_window(frond: Frond, wake: Wake) -> Self {
        Self::new(frond, wake, Host::Window(WindowFrame::default()))
    }

    /// One of the person's own apps in a window of its own: `koru --app`.
    /// The window is for one workspace and shows the app no other.
    pub(crate) fn in_app_window(
        frond: Frond,
        wake: Wake,
        mut app: crate::apps::window::AppFrame,
    ) -> Self {
        // Its name and mark as they are now, and whether it is still there.
        app.refresh();
        let frame = WindowFrame {
            app: Some(Box::new(app)),
            ..WindowFrame::default()
        };
        Self::new(frond, wake, Host::Window(frame))
    }

    fn app_frame(&self) -> Option<&crate::apps::window::AppFrame> {
        self.host.window()?.app.as_deref()
    }

    fn app_frame_mut(&mut self) -> Option<&mut crate::apps::window::AppFrame> {
        self.host.window_mut()?.app.as_deref_mut()
    }

    /// Take in what the window found out about its app: another name or
    /// mark, or that it was deleted or brought back.
    fn maintain_app(&mut self) -> bool {
        use crate::apps::window::News;
        let name = self.frond.name.clone();
        let Some(app) = self.host.window_mut().and_then(|frame| frame.app.as_mut()) else {
            return false;
        };
        let before = app.mark();
        let news = app.poll(&name, &mut self.engine);
        let mut changed = app.mark() != before;
        for news in news {
            match news {
                News::Is(entry) => {
                    changed |= self.rename(&entry.record.name);
                    if self.is_gone() {
                        self.came_back();
                        changed = true;
                    }
                }
                News::Gone => changed |= self.went(),
            }
        }
        if changed {
            self.layout();
        }
        changed
    }

    /// An app in one of Koru's tabs. `tab` is that tab's own identity.
    pub(crate) fn in_tab(frond: Frond, wake: Wake, tab: u64) -> Self {
        let frame = TabFrame {
            tab,
            origin: (0.0, 0.0),
        };
        Self::new(frond, wake, Host::Tab(frame))
    }

    fn new(frond: Frond, wake: Wake, host: Host) -> Self {
        let mut engine = TextEngine::new();
        let mut cache = el::TextCache::default();
        let tree = el::col("Frond window");
        let frame = tree.layout(
            &mut engine,
            &mut cache,
            Rect::new(0.0, 0.0, 0.0, 0.0),
            el::FrameCx::root(),
        );
        let tasks = TasksPane::new(wake.clone());
        let mut view = Self {
            frond,
            host,
            wake,
            worker: None,
            seat: None,
            shown: true,
            owed: false,
            fed: 0,
            scope: None,
            workspaces: Vec::new(),
            entries: Vec::new(),
            trashed: Vec::new(),
            lang: crate::format::lang(),
            snapshot: None,
            faults: Faults::default(),
            reloaded: None,
            lists: Lists::default(),
            slots: HostSlots::new(),
            tasks,
            inputs: Inputs::new(),
            told: None,
            task_touched: false,
            engine,
            cache,
            tree,
            frame,
            targets: HashMap::new(),
            stops: Vec::new(),
            reading: HashMap::new(),
            viewport: SIZE.0,
            pointer: (-1.0, -1.0),
            pressed: None,
            focus: None,
            by_keyboard: false,
            drag: None,
            tooltip: Tooltip::default(),
            trouble: None,
            trouble_open: false,
            window: WindowSlot::from_raw(0),
            requests: VecDeque::new(),
            presses: Vec::new(),
            mark: None,
            debug: koru_env::switch(koru_env::name::KORU_FROND_DEBUG),
        };
        view.layout();
        view
    }

    // ------------------------------------------------------------ the script

    /// Send the script what it may read, starting it if it is not running.
    fn send_data(&mut self) {
        let Some((profile, workspace)) = self.scope else {
            return;
        };
        // Nothing is told to an app nobody is looking at. It is told the
        // newest of everything, once, when it is shown.
        if !self.shown {
            self.owed = true;
            return;
        }
        self.lang = crate::format::lang();
        // Nothing to run: its folder is in the Recycle Bin.
        if self.is_gone() {
            return;
        }
        if self.worker.is_none() {
            // A page of Koru's own is not one of the person's apps, and
            // does not cost them one of the seats theirs run in.
            if !self.host.is_window() && self.frond.kind != Kind::Page {
                self.seat = Some(limit::Seat::take(Instant::now(), self.wake.clone()));
            }
            let wake = self.wake.clone();
            let scope = Scope {
                profile: profile.to_storage(),
                workspace: workspace.to_storage(),
            };
            match FrondWorker::spawn(scope, (self.frond.source)(), move || wake()) {
                Ok(worker) => self.worker = Some(worker),
                Err(error) => {
                    self.failed(
                        0,
                        Stage::Load,
                        FrondError::new(
                            koru_frond_runtime::Code::EngineUnavailable,
                            error.to_string(),
                        ),
                    );
                    return;
                }
            }
        }
        let info = WorkspaceInfo {
            id: workspace.to_storage(),
            name: self
                .workspaces
                .iter()
                .find(|entry| entry.id == workspace)
                .map(|entry| entry.name.clone())
                .unwrap_or_default(),
        };
        let data = snapshot_bridge::snapshot(info, &self.entries, &self.trashed, self.lang);
        if let Some(worker) = &self.worker {
            worker.set_data(Arc::new(data));
        }
    }

    fn drain(&mut self) -> bool {
        let said = self
            .worker
            .as_ref()
            .map_or_else(Vec::new, FrondWorker::drain);
        let changed = !said.is_empty();
        let mut commands = Vec::new();
        for message in said {
            match message {
                FromWorker::Snapshot(snapshot) => {
                    self.lists
                        .follow(&snapshot.tree, self.viewport.1 - theme::CAPTION_H);
                    self.slots.follow(&snapshot.tree);
                    self.tasks.follow(&snapshot.tree);
                    self.inputs.follow(&mut self.engine, &snapshot.tree);
                    let changed_over = self
                        .snapshot
                        .as_ref()
                        .is_some_and(|before| before.generation != snapshot.generation);
                    if changed_over && self.faults.shown().is_none() {
                        self.reloaded = Some(Instant::now() + SAY_RELOADED);
                    }
                    // A save can bring another name or mark with it.
                    if changed_over && let Some(app) = self.app_frame_mut() {
                        app.refresh();
                    }
                    if self.debug {
                        let timings = snapshot.timings;
                        tracing::info!(
                            target: "koru::frond",
                            generation = snapshot.generation,
                            start_ms = timings.start.map(|t| t.as_secs_f64() * 1000.0),
                            event_ms = timings.event.map(|t| t.as_secs_f64() * 1000.0),
                            render_ms = timings.render.as_secs_f64() * 1000.0,
                            nodes = timings.counts.nodes,
                            rows = timings.counts.rows,
                            "frond drew"
                        );
                    }
                    self.faults.halted = false;
                    self.snapshot = Some(snapshot);
                }
                FromWorker::Commands(asked) => commands.extend(asked),
                FromWorker::Failed {
                    generation,
                    stage,
                    error,
                } => self.failed(generation, stage, error),
                FromWorker::Recovered(stage) => *self.faults.at(stage) = None,
                FromWorker::Halted => {
                    self.faults.halted = true;
                    tracing::warn!(
                        target: "koru::frond",
                        frond_id = %self.frond.id,
                        reason_code = "halted",
                        "frond stopped"
                    );
                }
            }
        }
        // After the tree that came with them, which may be the first to have
        // somewhere to show a document.
        for command in commands {
            match command {
                HostCommand::OpenDocument(id) => {
                    if let Some(document) = DocumentId::parse(&id) {
                        self.slots.open(document, None, Asked::Command);
                    }
                }
            }
        }
        self.tell_inputs();
        // A deleted app has nothing left to look for. It starts again if its
        // folder is brought back.
        if changed && self.is_gone() {
            self.end_worker();
        }
        if changed {
            let shaped = self.cache.misses();
            self.layout();
            if self.debug {
                tracing::info!(
                    target: "koru::frond",
                    layouts = self.cache.misses() - shaped,
                    elements = self.frame.nodes.len(),
                    "frond laid out"
                );
            }
        }
        changed
    }

    /// A script that starts again knows nothing of what is in the fields.
    fn tell_inputs(&mut self) {
        let now = self.snapshot.as_ref().map(|snapshot| snapshot.generation);
        if now.is_some() && std::mem::replace(&mut self.told, now) != now {
            for event in self.inputs.standing() {
                self.emit(event);
            }
        }
    }

    fn failed(&mut self, generation: u64, stage: Stage, error: FrondError) {
        // The same again, at every letter typed say, is not news.
        let known = self.faults.at(stage).as_ref();
        if known.is_none_or(|known| (known.code, &known.at) != (error.code, &error.at)) {
            // The code and the place, never what the script said: that can
            // hold a document's title.
            tracing::warn!(
                target: "koru::frond",
                frond_id = %self.frond.id,
                generation,
                reason_code = error.code.as_str(),
                line = error.at.as_ref().map(|at| at.line),
                column = error.at.as_ref().map(|at| at.column),
                "frond failed"
            );
        }
        *self.faults.at(stage) = Some(error);
        self.faults.halted = false;
        self.reloaded = None;
    }

    fn emit(&self, event: FrondEvent) {
        if let (Some(worker), Some(snapshot)) = (&self.worker, &self.snapshot) {
            worker.event(snapshot.generation, event);
        }
    }

    /// Answer what the editor asked for, and tell the script and the shell
    /// what came of it. After everything that can change a document or a tab.
    fn settle(&mut self, ws: &WorkspaceDoc) -> bool {
        let asked = self.slots.drain(ws);
        let wants = self.tasks.drain();
        let any = !wants.is_empty();
        for want in wants {
            match want {
                Wants::Open(document, node) => {
                    if !self.slots.open_task(ws, document, node) {
                        self.tasks.gone();
                    }
                }
                Wants::Refused => self.slots.say(Key::FrondNotAvailable),
            }
        }
        self.report() | asked | any
    }

    fn report(&mut self) -> bool {
        let events = self.slots.take_events();
        let any = !events.is_empty();
        for event in events {
            self.emit(event);
        }
        self.requests.extend(
            self.slots
                .take_released()
                .into_iter()
                .map(PaneRequest::CloseDocument),
        );
        any
    }

    pub(crate) fn take_task_activity(&mut self) -> Vec<koru_editor::tasks::TaskActivity> {
        let activity = self.slots.take_task_activity();
        self.task_touched |= !activity.is_empty();
        activity
    }

    pub(crate) fn content_bursts(&mut self, ws: &WorkspaceDoc) -> Vec<koru_core::EntityRef> {
        let ended = self.slots.content_bursts(ws);
        if std::mem::take(&mut self.task_touched) | !ended.is_empty() {
            self.tasks.edited(ws);
        }
        ended
    }

    // ------------------------------------------------- on screen, and not

    /// End the script. **Off this thread in a tab:** ending waits for a
    /// script that is in the middle of something, a quarter of a second at
    /// the most, and in a tab that would be all of Koru not answering.
    fn end_worker(&mut self) {
        self.seat = None;
        let Some(worker) = self.worker.take() else {
            return;
        };
        if self.host.is_window() {
            return;
        }
        // If no thread can be had, the worker ends here after all.
        let _ = std::thread::Builder::new()
            .name("koru-frond-end".into())
            .spawn(move || drop(worker));
    }

    /// The pane went on screen, or off it.
    pub(crate) fn set_shown(&mut self, shown: bool, now: Instant) {
        if let Some(seat) = &self.seat {
            seat.note(shown, now);
        }
        if std::mem::replace(&mut self.shown, shown) == shown {
            return;
        }
        if let Some(worker) = &self.worker {
            worker.set_watched(shown);
        }
        if shown && (std::mem::take(&mut self.owed) || self.worker.is_none()) {
            self.send_data();
        }
    }

    #[cfg(test)]
    pub(crate) fn is_shown(&self) -> bool {
        self.shown
    }

    /// Whether the app's script is running, on screen or not.
    #[cfg(test)]
    pub(crate) fn is_running(&self) -> bool {
        self.worker.is_some()
    }

    /// **Stop, if this is the app asked to:** too many run, and this one is
    /// hidden and was looked at longest ago. It starts again from its
    /// beginning when it is shown, with the page it had open still open.
    pub(crate) fn give_way(&mut self) -> bool {
        if !self.seat.as_ref().is_some_and(limit::Seat::asked) {
            return false;
        }
        tracing::info!(
            target: "koru::frond",
            frond_id = %self.frond.id,
            reason_code = "too_many_running",
            "paused the frond"
        );
        self.end_worker();
        // A script that starts again is told what the fields hold.
        self.told = None;
        self.owed = true;
        true
    }

    /// The task list the app shows, for a test that stands where the store
    /// does and says what the tasks are.
    #[cfg(test)]
    pub(crate) fn tasks_page_for_test(&mut self) -> Option<&mut crate::tasks_view::TasksView> {
        self.tasks.page_mut()
    }

    /// Which state of Koru the pane was last given.
    pub(crate) fn fed(&self) -> u64 {
        self.fed
    }

    pub(crate) fn set_fed(&mut self, fed: u64) {
        self.fed = fed;
    }

    // ------------------------------------------------------------ the window

    /// What the app is called. A folder a developer named: by itself once
    /// it has drawn, by its folder until then. One of the person's own: what
    /// its record says, which a rename changes without a new version.
    pub(crate) fn name(&self) -> &str {
        match (&self.frond.kind, &self.snapshot) {
            (Kind::Folder, Some(snapshot)) => &snapshot.name,
            _ => &self.frond.name,
        }
    }

    pub(crate) fn kind(&self) -> &Kind {
        &self.frond.kind
    }

    /// The app has another name now. Returns whether that is news.
    pub(crate) fn rename(&mut self, name: &str) -> bool {
        if self.frond.name == name {
            return false;
        }
        self.frond.name = name.to_owned();
        true
    }

    /// Whether the app's folder was looked for and is not there.
    pub(crate) fn is_gone(&self) -> bool {
        self.frond.gone.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The app's folder is not there any more: the window read what apps
    /// there are and this is not one. What it last drew is taken down now.
    /// Returns whether that is news.
    pub(crate) fn went(&mut self) -> bool {
        if self.is_gone() {
            return false;
        }
        self.frond
            .gone
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.end_worker();
        self.layout();
        true
    }

    /// The app's folder is there again: brought back from the Recycle Bin.
    pub(crate) fn came_back(&mut self) {
        if !self.is_gone() {
            return;
        }
        self.frond
            .gone
            .store(false, std::sync::atomic::Ordering::Relaxed);
        self.faults = Faults::default();
        self.end_worker();
        self.owed = true;
        if self.shown {
            self.send_data();
        }
        // What it last drew is back at once; the script starts beside it.
        self.layout();
    }

    /// The app's own mark, for the tab strip. `None` is Koru's mark for an
    /// app.
    pub(crate) fn mark(&self) -> Option<char> {
        self.mark
    }

    pub(crate) fn set_mark(&mut self, mark: char) {
        self.mark = Some(mark);
    }

    /// The buttons pressed on a page of Koru's own since this was last
    /// asked. Always empty for an app.
    pub(crate) fn take_presses(&mut self) -> Vec<String> {
        std::mem::take(&mut self.presses)
    }

    /// The page the app has open, for what Koru asks of the page in any tab.
    pub(crate) fn leaf(&self) -> Option<&crate::leaf::Leaf> {
        self.slots.shown()
    }

    pub(crate) fn leaf_mut(&mut self) -> Option<&mut crate::leaf::Leaf> {
        self.slots.shown_mut()
    }

    /// Whether the keyboard is in the page the app has open.
    pub(crate) fn document_focused(&self) -> bool {
        self.in_editor()
    }

    /// The page the app has open, while the keyboard is in it.
    pub(crate) fn focused_leaf(&mut self) -> Option<&mut crate::leaf::Leaf> {
        if self.in_editor() {
            self.slots.shown_mut()
        } else {
            None
        }
    }

    /// Whether `ws` is the page the app has open.
    pub(crate) fn owns(&self, ws: &WorkspaceDoc) -> bool {
        self.slots.owns(ws)
    }

    /// Every page the app keeps open, in front or not.
    pub(crate) fn retained_documents(&self) -> Vec<DocumentId> {
        self.slots.held_documents().into_iter().collect()
    }

    /// Whether something held in the pane follows the pointer out of it.
    pub(crate) fn is_dragging(&self) -> bool {
        self.drag.is_some()
            || self.inputs.held().is_some()
            || self.slots.is_dragging()
            || self.tasks.page().is_some_and(|page| page.holding_rows())
    }

    /// Take note of a change without doing anything about it: the pane is not
    /// on screen.
    pub(crate) fn adopt_cheap(&mut self, ws: &WorkspaceDoc) {
        self.slots.defer(ws);
    }

    /// Take in what changed under the pane, which is on screen.
    pub(crate) fn catch_up(&mut self, ws: &WorkspaceDoc) -> bool {
        View::adopt(self, ws);
        self.settle(ws)
    }

    /// Which window the pane's names are said in.
    pub(crate) fn seat_window(&mut self, window: WindowSlot) {
        self.window = window;
    }

    /// Where the pane's top left corner is in Koru's window, for a screen
    /// reader: the pane itself lays out from nothing.
    pub(crate) fn set_origin(&mut self, x: f32, y: f32) {
        if let Some(frame) = self.host.tab_mut() {
            frame.origin = (x, y);
        }
    }

    fn build(&mut self) -> el::El {
        self.targets.clear();
        self.stops.clear();
        let width = self.viewport.0;
        let name = self.name().to_owned();
        let gone = self.is_gone();
        let mut own = None;
        // What an app's own window says in its frame, where this is one.
        let framed = self
            .app_frame()
            .map(|app| (app.mark(), app.workspace_name().map(str::to_owned)));
        let missing = self.app_frame().is_some_and(|app| app.missing());
        // What a deleted app last drew is not shown: nothing on it answers.
        let body = if let Some(snapshot) = self.snapshot.as_ref().filter(|_| !gone) {
            let lowered = lower::lower(
                &snapshot.tree,
                &self.lists,
                &mut self.engine,
                width,
                lower::Vacant {
                    editor: self
                        .slots
                        .is_empty()
                        .then(|| host_slots::nothing_open(self.lang)),
                    tasks: self.tasks.notice().map(|key| t(self.lang, key)),
                },
                self.lang.is_rtl(),
            );
            own = lowered.caption;
            self.targets = lowered.targets;
            self.stops = lowered.stops;
            self.reading = lowered.reading;
            lowered.el
        } else if gone && framed.is_some() {
            // Its own window has nothing round it to go back to.
            self.stops = vec![LEAVE];
            chrome::deleted_in_window(&mut self.engine, self.lang, width)
        } else if gone {
            self.stops = Vec::new();
            chrome::deleted(&mut self.engine, self.lang, width)
        } else if let Some((_, error)) = self.faults.shown() {
            self.stops = vec![RETRY, COPY];
            chrome::failed(&mut self.engine, self.lang, width, error)
        } else if missing {
            self.stops = vec![LEAVE];
            chrome::workspace_gone(&mut self.engine, self.lang, width)
        } else if self.scope.is_none() {
            chrome::no_workspace(&mut self.engine, self.lang, width)
        } else {
            el::col("Frond starting").fill()
        };
        let offline = self.trouble.is_some();
        let reloaded = self.reloaded.is_some();
        let in_window = self.host.is_window();
        let mut window = el::col("Frond window");
        if let Some((mark, workspace)) = framed {
            window = window.child(chrome::app_header(
                &mut self.engine,
                self.lang,
                &name,
                mark,
                workspace.as_deref(),
                own,
                reloaded,
                offline,
            ));
        } else if in_window {
            window = window.child(chrome::header(
                &mut self.engine,
                self.lang,
                &name,
                own,
                reloaded,
                offline,
            ));
        } else if self.frond.kind != Kind::Page {
            // A page of Koru's own says what it is itself, under a tab that
            // says it too. A bar with the same word a third time is noise.
            window = window.child(chrome::app_bar(&name, own, reloaded, self.lang));
        }
        let mut window = window.child(body);
        if self.snapshot.is_some()
            && !gone
            && let Some((title, error)) = self.faults.shown()
        {
            self.stops.extend([RETRY, COPY]);
            // The way back to Classic Koru, which a tab is already in.
            if in_window {
                self.stops.push(LEAVE);
            }
            window = window.child(chrome::trouble(
                &mut self.engine,
                self.lang,
                title,
                error,
                in_window,
            ));
        }
        window
    }

    fn layout(&mut self) {
        let (w, h) = self.viewport;
        // Twice at most: a list is first built for the height it had, and
        // again when this frame gave it another.
        for _ in 0..2 {
            self.tree = self.build();
            let hot = self.frame.hit_at(self.pointer.0, self.pointer.1);
            let focused = self.shown_focus();
            self.frame = self.tree.layout(
                &mut self.engine,
                &mut self.cache,
                Rect::new(0.0, 0.0, w, h),
                el::FrameCx::root().with_interaction(el::Interaction {
                    hot: self.pressed.or(hot),
                    focused,
                    pressed: self.pressed,
                }),
            );
            let again = self
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| self.lists.measure(&self.frame, &snapshot.tree));
            if !again {
                break;
            }
        }
        let gone = match &self.focus {
            None | Some(FocusTarget::Kernel(CLASSIC)) => false,
            Some(FocusTarget::Kernel(key) | FocusTarget::FrondControl(key)) => {
                !self.stops.contains(key)
            }
            Some(FocusTarget::Slot(id)) => {
                let editor = self.slots.editor_id() == Some(id) && !self.slots.is_empty();
                !editor && !self.in_tasks()
            }
            Some(FocusTarget::Strip) => !self.has_strip_to_stand_on(),
        };
        if gone {
            self.focus = None;
        }
        self.slots.place(
            &mut self.engine,
            self.frame.rect_of(lower::TABS),
            self.frame.rect_of(lower::EDITOR),
        );
        self.tasks.place(self.frame.rect_of(lower::TASKS));
    }

    /// Lay out, and again if the control the keyboard went to is inside a
    /// panel that has to scroll to show it.
    fn layout_to_focus(&mut self) {
        self.layout();
        if self.reveal_focus() {
            self.layout();
        }
    }

    fn reveal_focus(&mut self) -> bool {
        let Some(key) = self.focus_key() else {
            return false;
        };
        let nodes = &self.frame.nodes;
        let Some(at) = nodes.iter().position(|node| node.key == Some(key)) else {
            return false;
        };
        let control = nodes[at].rect;
        let mut above = nodes[at].parent;
        while let Some(index) = above {
            let node = &nodes[index];
            above = node.parent;
            let Some(Target::Scroll(id)) = node.key.and_then(|key| self.targets.get(&key)) else {
                continue;
            };
            let view = node.viewport.unwrap_or(node.rect);
            let past_end = (control.y + control.h - view.y - view.h).max(0.0);
            let by = if control.y < view.y {
                control.y - view.y
            } else {
                past_end.min(control.y - view.y)
            };
            let offset = self.lists.panel(id).offset + by;
            return self.lists.scroll_panel(id, offset);
        }
        false
    }

    fn focus_key(&self) -> Option<el::Key> {
        match self.focus.as_ref()? {
            FocusTarget::Kernel(key) | FocusTarget::FrondControl(key) => Some(*key),
            FocusTarget::Slot(_) | FocusTarget::Strip => None,
        }
    }

    fn in_editor(&self) -> bool {
        self.has_focus(self.slots.editor_id())
    }

    fn in_tasks(&self) -> bool {
        self.tasks.page().is_some() && self.has_focus(self.tasks.id())
    }

    fn has_focus(&self, slot: Option<&str>) -> bool {
        matches!((&self.focus, slot), (Some(FocusTarget::Slot(id)), Some(slot)) if id == slot)
    }

    fn focus_tasks(&mut self) {
        if self.tasks.page().is_some()
            && let Some(id) = self.tasks.id()
        {
            self.focus = Some(FocusTarget::Slot(id.to_owned()));
        }
    }

    /// The text field with the keyboard, and where it is.
    fn input_in_focus(&self) -> Option<(String, Rect)> {
        let at = self.focus_key()?;
        let Target::Input(id) = self.targets.get(&at)? else {
            return None;
        };
        Some((id.clone(), self.frame.node(at)?.rect))
    }

    fn input_rect(&self, id: &str) -> Option<Rect> {
        let node = self.frame.node(lower::key("input", &[id]))?;
        Some(node.rect)
    }

    fn typed(&mut self, event: Option<FrondEvent>) {
        if let Some(event) = event {
            self.emit(event);
        }
    }

    /// Give the editor the keyboard, where the Frond has one.
    fn focus_editor(&mut self) {
        if let Some(id) = self.slots.editor_id() {
            self.focus = Some(FocusTarget::Slot(id.to_owned()));
        }
    }

    fn list(&self, id: &str) -> Option<&koru_frond_runtime::tree::VirtualList> {
        lower::find_list(&self.snapshot.as_ref()?.tree, id)
    }

    /// The row the keyboard is on, when a list has it.
    fn row_in_focus(&self) -> Option<(String, usize)> {
        let Target::List(list) = self.targets.get(&self.focus_key()?)? else {
            return None;
        };
        Some((list.clone(), self.lists.get(list)?.list.selected))
    }

    /// The control the keyboard is on. In a list that is one of its rows.
    fn focused_control(&self) -> Option<el::Key> {
        if self.focus == Some(FocusTarget::Strip) {
            return self.strip_at();
        }
        match self.row_in_focus() {
            Some((list, index)) => {
                let row = self.list(&list)?.items.get(index)?;
                Some(lower::row_key(&list, &row.id))
            }
            None => self.focus_key(),
        }
    }

    fn shown_focus(&self) -> Option<el::Key> {
        self.focused_control().filter(|_| self.by_keyboard)
    }

    fn caption(&self) -> Rect {
        Rect::new(0.0, 0.0, self.viewport.0, theme::CAPTION_H)
    }

    fn whole(&self) -> Rect {
        Rect::new(0.0, 0.0, self.viewport.0, self.viewport.1)
    }

    /// The strip of open pages, when the Frond has one with a page in it.
    fn has_strip_to_stand_on(&self) -> bool {
        self.slots.has_strip() && !self.slots.is_empty()
    }

    fn strip_at(&self) -> Option<el::Key> {
        self.targets
            .iter()
            .find_map(|(key, target)| (*target == Target::Tabs).then_some(*key))
    }

    /// The window's own button under a point. A tab has none.
    fn window_button(&self, x: f32, y: f32) -> Option<caption::Action> {
        self.host.window()?;
        caption::direct_hit(self.caption(), x, y)
    }

    fn press_window_button(&mut self, action: caption::Action) {
        let Some(frame) = self.host.window_mut() else {
            return;
        };
        frame.outgoing = Some(match action {
            caption::Action::Minimise => WindowRequest::Minimise,
            caption::Action::ToggleMaximise => WindowRequest::ToggleMaximise,
            caption::Action::Close | caption::Action::WindowMenu => WindowRequest::Close,
        });
    }

    /// **Back to Classic Koru**: a window of it on this workspace, and then
    /// this one goes ([`View::take_pane_request`] closes it, once the shell
    /// has the request).
    pub(crate) fn leave(&mut self) {
        // A tab is in Classic Koru already.
        let (gone, scoped) = (self.is_gone(), self.scope.is_some());
        let Some(frame) = self.host.window_mut() else {
            return;
        };
        // **An app's own window stays.** It is an application of its own,
        // and Koru is opened beside it. A window with nothing to show (its
        // app deleted, its workspace not there) goes as Koru comes.
        let stays = frame.app.is_some() && scoped && !gone;
        let opened = frame.app.as_ref().and_then(|app| app.opened());
        if !stays && std::mem::replace(&mut frame.leaving, true) {
            return;
        }
        tracing::info!(
            target: "koru::frond",
            frond_id = %self.frond.id,
            reason_code = "classic_koru",
            "left the frond"
        );
        match self.scope.map(|(_, workspace)| workspace).or(opened) {
            Some(workspace) => self
                .requests
                .push_back(PaneRequest::OpenInNewWindow(workspace)),
            None => frame.outgoing = Some(WindowRequest::Close),
        }
    }

    /// Do what a control is for, however it was pressed.
    fn activate(&mut self, at: el::Key) -> bool {
        match at {
            CLASSIC | LEAVE => self.leave(),
            RETRY => {
                if let Some(worker) = &self.worker {
                    worker.reload();
                } else {
                    self.send_data();
                }
            }
            COPY => {
                if let Some((_, error)) = self.faults.shown() {
                    put_on_clipboard(&error.to_string());
                }
            }
            OFFLINE => self.trouble_open = !self.trouble_open,
            _ => match self.targets.get(&at).cloned() {
                Some(Target::Button(id)) => {
                    // Koru acts on the buttons of its own page. An app's are
                    // the app's alone, whatever it calls them.
                    if self.frond.kind == Kind::Page {
                        self.presses.push(id.clone());
                    }
                    self.emit(FrondEvent::Click { id });
                }
                Some(Target::Row { list, index }) => self.select(&list, index),
                Some(Target::Arrow { list, index }) => self.toggle(&list, index, None),
                Some(
                    Target::List(_)
                    | Target::Scroll(_)
                    | Target::Input(_)
                    | Target::Tabs
                    | Target::Editor
                    | Target::Tasks,
                )
                | None => return false,
            },
        }
        true
    }

    fn select(&mut self, list: &str, index: usize) {
        let Some(snapshot) = self.snapshot.clone() else {
            return;
        };
        let Some(shown) = lower::find_list(&snapshot.tree, list) else {
            return;
        };
        let Some(row) = shown.items.get(index) else {
            return;
        };
        self.lists.stand_on(shown, index);
        self.focus = Some(FocusTarget::at(lower::key("list", &[list])));
        self.emit(FrondEvent::Select {
            id: list.to_owned(),
            item_id: row.id.clone(),
        });
    }

    /// Open or shut a row; to `to` if it is not that already.
    fn toggle(&mut self, list: &str, index: usize, to: Option<bool>) {
        let Some(row) = self.list(list).and_then(|list| list.items.get(index)) else {
            return;
        };
        let expanded = to.unwrap_or(!row.expanded);
        if row.has_children && row.expanded != expanded {
            self.emit(FrondEvent::ToggleExpand {
                id: list.to_owned(),
                item_id: row.id.clone(),
                expanded,
            });
        }
    }

    // ---------------------------------------------------------- the keyboard

    fn move_focus(&mut self, back: bool) -> bool {
        if self.stops.is_empty() {
            return false;
        }
        let count = self.stops.len();
        let at = self
            .focus_key()
            .and_then(|key| self.stops.iter().position(|stop| *stop == key));
        let next = match (at, back) {
            (None, false) => 0,
            (None, true) => count - 1,
            (Some(at), false) => (at + 1) % count,
            (Some(at), true) => (at + count - 1) % count,
        };
        self.focus = Some(FocusTarget::at(self.stops[next]));
        true
    }

    /// `F6`: round the caption, the Frond's controls and the parts of Koru in
    /// it.
    ///
    /// **A window goes round; a tab stops at each end**, and says so by
    /// answering `false` with the keyboard let go: Koru's own parts come next,
    /// and a pane that went round would never let a person out of it.
    fn next_region(&mut self, back: bool) -> bool {
        let in_window = self.host.is_window();
        let mut regions = Vec::new();
        if in_window {
            regions.push(FocusTarget::Kernel(CLASSIC));
        }
        let controls = self.stops.first().copied().map(FocusTarget::at);
        regions.extend(controls.clone());
        regions.extend(
            self.tasks
                .page()
                .and(self.tasks.id())
                .map(|id| FocusTarget::Slot(id.to_owned())),
        );
        // `Ctrl+Tab` and `Ctrl+W` are Koru's in a tab, so the strip is a place
        // to stand, with the arrows and `Delete` for what those did.
        if !in_window && self.has_strip_to_stand_on() {
            regions.push(FocusTarget::Strip);
        }
        // An empty editor has nothing to give the keyboard to.
        regions.extend(
            self.slots
                .editor_id()
                .filter(|_| self.slots.shown().is_some())
                .map(|id| FocusTarget::Slot(id.to_owned())),
        );
        // A Frond's controls are one region, whichever of them is focused; so
        // are the buttons on the page of one that failed.
        let at = match &self.focus {
            None => None,
            Some(FocusTarget::FrondControl(_) | FocusTarget::Kernel(RETRY | COPY)) => controls
                .as_ref()
                .and_then(|controls| regions.iter().position(|region| region == controls)),
            Some(other) => regions.iter().position(|region| region == other),
        };
        let count = regions.len();
        let next = match (at, back) {
            _ if count == 0 => None,
            (None, true) if !in_window => Some(count - 1),
            (None, _) => Some(0),
            (Some(at), false) if in_window => Some((at + 1) % count),
            (Some(at), true) if in_window => Some((at + count - 1) % count),
            (Some(at), false) => Some(at + 1).filter(|next| *next < count),
            (Some(at), true) => at.checked_sub(1),
        };
        self.focus = next.map(|next| regions.swap_remove(next));
        self.focus.is_some()
    }

    /// `F6` from Koru, which has the key in a tab: on to the pane's next part,
    /// or into its first or last when the keyboard was outside it. `false`
    /// when there was no further part, and the keyboard is Koru's again.
    pub(crate) fn step_region(&mut self, back: bool) -> bool {
        let moved = self.next_region(back);
        self.by_keyboard = true;
        self.tooltip.clear();
        self.layout_to_focus();
        moved
    }

    /// Whether the keyboard is on something in this pane.
    pub(crate) fn has_keyboard(&self) -> bool {
        self.focus.is_some()
    }

    /// The keyboard went to something of Koru's.
    pub(crate) fn drop_keyboard(&mut self) {
        if self.focus.take().is_some() {
            self.layout();
        }
    }

    /// The arrows and `Delete`, on the strip of open pages.
    fn strip_key(&mut self, key: NamedKey) -> bool {
        if self.focus != Some(FocusTarget::Strip) {
            return false;
        }
        let onward = if self.lang.is_rtl() {
            NamedKey::ArrowLeft
        } else {
            NamedKey::ArrowRight
        };
        match key {
            NamedKey::ArrowLeft | NamedKey::ArrowRight => {
                self.slots.cycle(if key == onward { 1 } else { -1 });
            }
            NamedKey::Delete => {
                self.slots.close_shown();
                self.report();
            }
            _ => return false,
        }
        true
    }

    /// The arrows, on a panel that has the keyboard itself.
    fn panel_key(&mut self, key: NamedKey) -> bool {
        let Some(at) = self.focus_key() else {
            return false;
        };
        let Some(Target::Scroll(id)) = self.targets.get(&at) else {
            return false;
        };
        let state = self.lists.panel(id);
        let page = self.frame.node(at).map_or(0.0, |node| node.rect.h * 0.9);
        let to = match key {
            NamedKey::ArrowUp => state.offset - LINE_SCROLL,
            NamedKey::ArrowDown => state.offset + LINE_SCROLL,
            NamedKey::PageUp => state.offset - page,
            NamedKey::PageDown => state.offset + page,
            NamedKey::Home => 0.0,
            NamedKey::End => state.most,
            _ => return false,
        };
        self.lists.scroll_panel(id, to);
        true
    }

    fn list_key(&mut self, key: NamedKey) -> bool {
        let Some((id, at)) = self.row_in_focus() else {
            return false;
        };
        let Some(snapshot) = self.snapshot.clone() else {
            return false;
        };
        let Some(list) = lower::find_list(&snapshot.tree, &id) else {
            return false;
        };
        let last = list.items.len().saturating_sub(1);
        let page = self.lists.get(&id).map_or(1, |state| {
            ((state.viewport_h / state.list.row_height) as usize).max(1)
        });
        let next = match key {
            NamedKey::ArrowUp => at.saturating_sub(1),
            NamedKey::ArrowDown => (at + 1).min(last),
            NamedKey::PageUp => at.saturating_sub(page),
            NamedKey::PageDown => (at + page).min(last),
            NamedKey::Home => 0,
            NamedKey::End => last,
            NamedKey::Enter | NamedKey::Space => {
                self.select(&id, at);
                return true;
            }
            NamedKey::ArrowRight | NamedKey::ArrowLeft => {
                // The way the arrow of a shut folder points.
                let onward = if self.lang.is_rtl() {
                    NamedKey::ArrowLeft
                } else {
                    NamedKey::ArrowRight
                };
                self.toggle(&id, at, Some(key == onward));
                return true;
            }
            _ => return false,
        };
        self.lists.stand_on(list, next);
        true
    }

    // ------------------------------------------------------------- scrolling

    /// The list or panel under the pointer, or the list with the keyboard.
    fn to_scroll(&self) -> Option<Scrolls> {
        let (x, y) = self.pointer;
        self.targets
            .iter()
            .filter(|(key, _)| {
                self.frame
                    .node(**key)
                    .is_some_and(|node| node.rect.contains(x, y))
            })
            .find_map(|(_, target)| match target {
                Target::List(id) => Some(Scrolls::List(id.clone())),
                Target::Scroll(id) => Some(Scrolls::Panel(id.clone())),
                _ => None,
            })
            .or_else(|| self.row_in_focus().map(|(list, _)| Scrolls::List(list)))
    }

    /// Take hold of a scrollbar, if the press at `x, y` is on one.
    fn grab_scrollbar(&mut self, x: f32, y: f32) -> bool {
        let found = self.targets.iter().find_map(|(key, target)| {
            let what = match target {
                Target::List(id) => Scrolls::List(id.clone()),
                Target::Scroll(id) => Scrolls::Panel(id.clone()),
                _ => return None,
            };
            let bar = self.frame.scrollbar(*key)?;
            let gutter = Rect::new(
                bar.gutter_x,
                bar.track_top,
                bar.gutter_w,
                bar.track_bottom - bar.track_top,
            );
            gutter.contains(x, y).then(|| {
                let on_thumb = y >= bar.thumb_top && y < bar.thumb_top + bar.thumb_h;
                let grab = if on_thumb {
                    y - bar.thumb_top
                } else {
                    bar.thumb_h * 0.5
                };
                (what, grab)
            })
        });
        self.drag = found;
        self.drag_to(y)
    }

    fn drag_to(&mut self, y: f32) -> bool {
        let Some((what, grab)) = &self.drag else {
            return false;
        };
        let key = match what {
            Scrolls::List(id) => lower::key("list", &[id]),
            Scrolls::Panel(id) => lower::key("scroll", &[id]),
        };
        let Some(offset) = self.frame.drag_offset(key, y, *grab) else {
            return false;
        };
        match what {
            Scrolls::List(id) => {
                if let Some(state) = self.lists.get_mut(id) {
                    state.list.scroll = offset;
                }
            }
            Scrolls::Panel(id) => {
                self.lists.scroll_panel(id, offset);
            }
        }
        true
    }

    fn point_tooltip(&mut self, hot: Option<el::Key>) -> bool {
        let content = (hot == Some(CLASSIC))
            .then(|| self.frame.node(CLASSIC))
            .flatten()
            .map(|node| {
                TooltipContent::new(1, node.rect, t(self.lang, Key::FrondClassicKoru))
                    .with_optional_shortcut(koru_keys::show_hint(
                        ShortcutId::ExitFrond,
                        koru_keys::Section::Tooltip,
                    ))
            });
        self.tooltip.set_hover(content, Instant::now())
    }

    // --------------------------------------------------------- accessibility

    fn shell(&self, view: ViewSlot) -> Shell {
        Shell {
            window: self.window,
            view,
            viewport: self.viewport,
            lang: accessibility::ui_lang(),
        }
    }

    fn published(&self, cx: &Shell, node: &el::SemNode) -> Option<SemanticNode> {
        let key = node.key?;
        match self.targets.get(&key) {
            Some(Target::Tabs) => return Some(self.published_tabs(cx, key)),
            Some(Target::Editor) if !self.slots.is_empty() => {
                return Some(self.published_editor(cx, key));
            }
            Some(Target::Tasks) => {
                if let Some(page) = self.tasks.page() {
                    return Some(page.semantics(&self.tasks_context(cx)));
                }
            }
            _ => {}
        }
        let row = match self.targets.get(&key) {
            Some(Target::Row { list, index }) => {
                Some((*index, self.list(list).map_or(0, |list| list.items.len())))
            }
            _ => None,
        };
        let role = match node.role {
            el::Role::Button => Role::Button,
            el::Role::Heading => Role::Heading,
            el::Role::Image => Role::Image,
            el::Role::List => Role::List,
            el::Role::ListItem => Role::ListItem,
            el::Role::TextInput => Role::TextInput,
            // A sentence: a group with nothing under it is words to read.
            _ if node.children.is_empty() => Role::Label,
            _ => Role::Group,
        };
        let mut out = SemanticNode::new(occurrence(cx, key), role).with_bounds(node.bounds);
        out = match &node.name {
            Some(el::Name::Key(key)) => out.with_label(t(cx.lang, *key)),
            Some(el::Name::Text(text)) => out.with_label(text.clone()),
            None => out,
        };
        if let Some(Target::Input(id)) = self.targets.get(&key) {
            out = out
                .with_value(self.inputs.text(id))
                .with_action(Action::SetValue);
        }
        if let Some((index, count)) = row {
            out = out
                .with_position(index)
                .with_size_of_set(count)
                .with_selected(node.selected == Some(true));
        } else if role == Role::Button
            && let Some(on) = node.selected
        {
            out = out.with_toggled(on);
        }
        out = if node.disabled {
            out.disabled(true)
        } else {
            out.with_actions(node.actions.iter().map(|action| match action {
                el::Action::Click => Action::Click,
                el::Action::Focus => Action::Focus,
            }))
        };
        Some(
            out.with_children(
                self.in_reading_order(&node.children)
                    .filter_map(|child| self.published(cx, child))
                    .collect(),
            ),
        )
    }

    /// **The words of a message that fills the pane**: the app was deleted,
    /// could not start, or has no workspace to be about. The shared empty
    /// state names its words and gives them no identity, so without this a
    /// screen reader is told the app's name and nothing else.
    fn published_message(&self, cx: &Shell, node: &el::SemNode) -> Option<SemanticNode> {
        if !self.frame.contains(chrome::MESSAGE) {
            return None;
        }
        let words = match node.name.as_ref()? {
            el::Name::Key(key) => t(cx.lang, *key).to_owned(),
            el::Name::Text(text) => text.clone(),
        };
        (!words.is_empty()).then(|| {
            SemanticNode::new(occurrence(cx, chrome::MESSAGE), Role::Label)
                .with_label(words)
                .with_bounds(node.bounds)
        })
    }

    /// The parts of a Frond as they are read, which in Arabic is not the order
    /// they stand in. What Koru draws around them stays where it is.
    fn in_reading_order<'a>(
        &self,
        nodes: &'a [el::SemNode],
    ) -> impl Iterator<Item = &'a el::SemNode> {
        let place = |node: &el::SemNode| self.reading.get(&node.key?).copied();
        let mut own: Vec<_> = nodes.iter().filter(|node| place(node).is_some()).collect();
        own.sort_by_key(|node| place(node));
        let mut own = own.into_iter();
        let mut out = Vec::with_capacity(nodes.len());
        for node in nodes {
            out.push(match place(node) {
                Some(_) => own.next().unwrap_or(node),
                None => node,
            });
        }
        out.into_iter()
    }

    fn tasks_context(&self, cx: &Shell) -> crate::tasks_view::accessibility::Context {
        crate::tasks_view::accessibility::Context {
            window: cx.window,
            view: cx.view,
            area: self.tasks.rect(),
            lang: cx.lang,
        }
    }

    fn published_tabs(&self, cx: &Shell, key: el::Key) -> SemanticNode {
        let tabs = self.slots.tab_places();
        let count = tabs.len();
        let part = |document: DocumentId, part| {
            Occurrence::model(
                cx.window,
                cx.view,
                document.as_uuid(),
                ControlPart::new(part),
            )
        };
        let children = tabs
            .into_iter()
            .enumerate()
            .map(|(index, (document, title, body, close, front))| {
                let mut tab = SemanticNode::new(part(document, TAB), Role::Tab)
                    .with_label(title.to_owned())
                    .with_bounds(body)
                    .with_actions([Action::Click, Action::Focus])
                    .with_selected(front)
                    .with_position(index);
                if close.w > 0.0 {
                    tab = tab.with_children(vec![
                        SemanticNode::new(part(document, CLOSE_TAB), Role::Button)
                            .with_label(t(cx.lang, Key::A11yCloseTab))
                            .with_bounds(close)
                            .with_action(Action::Click),
                    ]);
                }
                tab
            })
            .collect();
        SemanticNode::new(occurrence(cx, key), Role::TabList)
            .with_label(t(cx.lang, Key::A11yTabs))
            .with_bounds(self.slots.strip_rect())
            .with_size_of_set(count)
            .with_children(children)
    }

    /// The editor, with its words to read. It publishes no paragraphs of its
    /// own outside Classic Koru's window, as in a document's own window.
    fn published_editor(&self, cx: &Shell, key: el::Key) -> SemanticNode {
        let bounds = self.slots.editor_rect();
        let mut words = occurrence(cx, key);
        words.part = ControlPart::new(WORDS);
        SemanticNode::new(occurrence(cx, key), Role::Group)
            .with_label(self.slots.shown_title().unwrap_or_default())
            .with_bounds(bounds)
            .with_action(Action::Focus)
            .with_children(vec![
                SemanticNode::new(words, Role::Label)
                    .with_label(self.slots.words())
                    .with_bounds(bounds),
            ])
    }

    /// The control an occurrence names, if this frame shows it.
    fn control(&self, target: Occurrence) -> Option<el::Key> {
        let object = match target.object {
            ObjectKey::Surface(name) if name == SURFACE => el::Object::Surface(SURFACE),
            ObjectKey::Model(id) => el::Object::Model(id.as_u128()),
            _ => return None,
        };
        self.frame
            .nodes
            .iter()
            .filter_map(|node| node.key)
            .find(|key| key.object == object && key.part == target.part.name())
    }
}

impl Drop for FrondPane {
    fn drop(&mut self) {
        self.end_worker();
    }
}

fn occurrence(cx: &Shell, key: el::Key) -> Occurrence {
    let part = ControlPart::new(key.part);
    match key.object {
        el::Object::Model(id) => {
            Occurrence::model(cx.window, cx.view, uuid::Uuid::from_u128(id), part)
        }
        el::Object::Surface(name) => cx.surface(name, part),
    }
}

impl View for FrondPane {
    fn preferred_window_size(&self) -> Option<((f32, f32), (f32, f32))> {
        Some(SIZE)
    }

    fn set_viewport(&mut self, w: f32, h: f32) {
        self.viewport = (w, h);
        self.layout();
    }

    fn set_maximized(&mut self, maximized: bool) {
        if let Some(frame) = self.host.window_mut() {
            frame.maximized = maximized;
        }
    }

    fn set_store_trouble(&mut self, trouble: Option<StoreTrouble>) -> bool {
        let changed = trouble.is_some() != self.trouble.is_some();
        self.trouble = trouble;
        self.slots.set_offline(self.trouble.is_some());
        self.trouble_open &= self.trouble.is_some();
        if changed {
            self.layout();
        }
        changed
    }

    /// **Another workspace is another worker.** What was shown was the last
    /// one's, so nothing of it is kept; its listing follows this call.
    fn set_pane_context(
        &mut self,
        _profiles: Vec<koru_core::ProfileSummary>,
        current_profile: ProfileId,
        workspaces: Vec<WorkspaceEntry>,
        current: Option<WorkspaceId>,
    ) -> bool {
        // An app's own window is for one workspace, whatever Koru opened.
        let framed = self.app_frame().is_some();
        let current = match self.app_frame_mut() {
            Some(app) => app.fixed(current, &workspaces),
            None => current,
        };
        let scope = current.map(|workspace| (current_profile, workspace));
        let renamed = {
            let name = |entries: &[WorkspaceEntry]| {
                entries
                    .iter()
                    .find(|entry| Some(entry.id) == current)
                    .map(|entry| entry.name.clone())
            };
            name(&workspaces) != name(&self.workspaces)
        };
        self.workspaces = workspaces;
        if scope == self.scope {
            if renamed {
                self.send_data();
            }
            // The frame says the workspace's name, and whether it is there.
            if framed {
                self.layout();
            }
            return framed;
        }
        if self.scope.is_some() {
            self.entries.clear();
            self.trashed.clear();
        }
        self.scope = scope;
        self.end_worker();
        self.snapshot = None;
        self.faults = Faults::default();
        self.reloaded = None;
        self.lists = Lists::default();
        self.slots.reset(scope.map(|(_, workspace)| workspace));
        self.tasks.reset(scope.map(|(_, workspace)| workspace));
        self.inputs = Inputs::new();
        self.told = None;
        self.focus = None;
        self.drag = None;
        self.send_data();
        self.layout();
        true
    }

    fn set_entries(&mut self, entries: Vec<ExploreEntry>, _active: Option<DocumentId>) -> bool {
        if entries != self.entries {
            self.entries = entries;
            self.send_data();
            return self.slots.set_listing(&self.entries, &self.trashed);
        }
        false
    }

    fn set_trashed(&mut self, trashed: Vec<ExploreEntry>) -> bool {
        if trashed != self.trashed {
            self.trashed = trashed;
            self.send_data();
            return self.slots.set_listing(&self.entries, &self.trashed);
        }
        false
    }

    fn set_tag_table(&mut self, tags: &[koru_core::system::TagEntry]) -> bool {
        self.slots.set_tags(tags)
    }

    fn set_list_table(&mut self, lists: &[koru_core::system::ListNode]) -> bool {
        let changed = self.slots.set_lists(lists) | self.tasks.set_lists(lists);
        self.layout();
        changed
    }

    /// An editor belongs to the workspace it was opened in, which
    /// [`set_pane_context`](View::set_pane_context) says.
    fn set_workspace(&mut self, _workspace: Option<WorkspaceId>) -> bool {
        false
    }

    fn set_window_focused(&mut self, focused: bool) {
        self.slots.set_window_focused(focused);
        // The app may have been renamed or deleted in Koru meanwhile.
        if focused && let Some(app) = self.app_frame_mut() {
            app.refresh();
        }
    }

    fn window_title(&self) -> Option<String> {
        let app = self.app_frame()?;
        Some(crate::apps::window::title(
            &self.frond.name,
            app.workspace_name(),
        ))
    }

    fn draws_window_icon(&self) -> bool {
        cfg!(windows) && self.app_frame().is_some()
    }

    fn attach_surface_host(&mut self, host: koru_workspace_host::native_surface::SurfaceHost) {
        #[cfg(windows)]
        if let Some(app) = self.app_frame_mut() {
            app.attach(host);
        }
        #[cfg(not(windows))]
        let _ = host;
    }

    fn set_mods(&mut self, mods: ModifiersState) {
        self.slots.set_mods(mods);
        self.tasks.set_mods(mods);
    }

    fn reseat(&mut self, ws: &WorkspaceDoc) {
        self.slots.reseat(ws);
    }

    fn adopt(&mut self, ws: &WorkspaceDoc) {
        self.slots.adopt(ws);
        self.tasks.adopt(ws);
    }

    // ------------------------------------------------------- its one document

    fn editing_document(&self) -> Option<(WorkspaceId, DocumentId)> {
        self.slots.editing()
    }

    fn document_is_back(&mut self, document: DocumentId) {
        self.slots.is_back(document);
    }

    // ------------------------------------------------------- what tasks became

    fn take_wants_task_commands(&mut self) -> Vec<TaskCommand> {
        self.tasks.take_commands()
    }

    fn task_command_landed(&mut self, landed: &Landed) -> bool {
        self.tasks.landed(landed)
    }

    fn task_command_observed(&mut self, landed: &Landed) -> bool {
        self.tasks.observed(landed)
    }

    fn task_command_failed(&mut self, command: &TaskCommand, _error: &str) -> bool {
        self.tasks.failed(command, false);
        self.slots.say(Key::MiniAppTaskFailed);
        true
    }

    fn task_command_rejected(&mut self, command: &TaskCommand, _error: &str) -> bool {
        self.tasks.failed(command, true);
        self.slots.say(Key::MiniAppTaskFailed);
        true
    }

    fn child_document_request(&self) -> Option<ChildDocumentRequest> {
        self.slots.request()
    }

    fn accept_child_document(&mut self, request: ChildDocumentRequest, doc: &WorkspaceDoc) -> bool {
        let accepted = self.slots.accept(request, doc);
        if !accepted {
            self.tasks.gone();
        }
        accepted
    }

    fn child_document_loaded(&mut self, request: ChildDocumentRequest, ws: &WorkspaceDoc) -> bool {
        let landed = self.slots.land(request, ws);
        self.report();
        self.layout();
        landed
    }

    fn child_document_failed(&mut self, request: ChildDocumentRequest) {
        self.slots.failed(request, Key::MiniAppOpenFailed);
        self.layout();
    }

    fn quiesce_purged_document(&mut self, document: DocumentId, _root: Option<NodeId>) -> bool {
        let closed = self.slots.purge(document);
        if closed {
            self.report();
            self.layout();
        }
        closed
    }

    fn cycle_tab(&mut self, delta: i32) -> bool {
        self.slots.cycle(delta)
    }

    forward_leaf_view! {
        shown {
            fn take_wants_image(&mut self) -> Option<NodeId>;
            fn take_wants_copy_image(&mut self) -> Option<String>;
            fn take_wants_save_image_as(&mut self) -> Option<koru_workspace_host::SaveDocumentImage>;
            fn show_document_image(&mut self, node: NodeId, title: String, image: Arc<koru_ui::media_viewer::ViewerImage>) -> bool;
            fn take_wants_copy_diagram(&mut self) -> Option<koru_workspace_host::CopyDiagram>;
            fn zoom_key(&mut self, intent: koru_workspace_host::ZoomIntent) -> bool;
            fn take_wants_create_tag(&mut self) -> Option<(Vec<NodeId>, String)>;
            fn take_wants_join_new_list(&mut self) -> Option<(Vec<NodeId>, String, Option<String>)>;
            fn take_wants_workspace_word(&mut self) -> Option<(String, String)>;
            fn take_wants_save_reading(&mut self) -> Option<String>;
            fn take_wants_reading_offers(&mut self) -> Option<String>;
            fn take_wants_read_again(&mut self) -> Option<String>;
            fn set_reading_offers(&mut self, target: &koru_workspace_host::reading_file::ReadingTarget, offers: Option<koru_workspace_host::reading_requests::ReadingOffers>) -> bool;
            fn take_wants_picture_texts(&mut self) -> Vec<String>;
            fn take_wants_copy_html(&mut self) -> Option<(String, String)>;
            fn take_wants_paste_image(&mut self) -> Option<koru_workspace_host::PasteTarget>;
            fn take_wants_paste_rich(&mut self) -> Option<(koru_workspace_host::PasteTarget, String)>;
        }
        over {
            fn take_wants_open_image(&mut self, ws: &WorkspaceDoc) -> Option<koru_workspace_host::OpenDocumentImage>;
            fn take_wants_save_diagram_as(&mut self, ws: &WorkspaceDoc) -> Option<koru_workspace_host::SaveDiagram>;
            fn apply_pending_image_cut(&mut self, ws: &mut WorkspaceDoc) -> bool;
            fn insert_image(&mut self, ws: &mut WorkspaceDoc, node: NodeId, hash: &str, mime: &str, width: Option<u32>, height: Option<u32>);
            fn append_image(&mut self, ws: &mut WorkspaceDoc, hash: &str, mime: &str, width: Option<u32>, height: Option<u32>);
            fn paste_images(&mut self, ws: &mut WorkspaceDoc, target: Option<koru_workspace_host::PasteTarget>, images: &[koru_workspace_host::PastedImage]);
            fn paste_text(&mut self, ws: &mut WorkspaceDoc, text: &str);
            fn paste_rich(&mut self, ws: &mut WorkspaceDoc, target: Option<koru_workspace_host::PasteTarget>, blocks: &[koru_workspace_host::RichBlock]);
            fn begin_image_import(&mut self, ws: &WorkspaceDoc, ticket: koru_workspace_host::ImageTicket, place: &koru_workspace_host::ImagePlace);
            fn finish_image_import(&mut self, ws: &mut WorkspaceDoc, ticket: koru_workspace_host::ImageTicket, place: koru_workspace_host::ImagePlace, images: &[koru_workspace_host::PastedImage]);
        }
    }

    // A picture may still be on its way to a document whose tab is not in
    // front, so these reach every editor.
    fn size_image_import(
        &mut self,
        ticket: koru_workspace_host::ImageTicket,
        sizes: &[(u32, u32)],
    ) {
        self.slots.size_image(ticket, sizes);
    }

    fn end_image_import(&mut self, ticket: koru_workspace_host::ImageTicket) -> bool {
        self.slots.end_image(ticket)
    }

    fn set_picture_text(&mut self, hash: &str, text: Option<&str>) -> bool {
        self.slots.set_picture_text(hash, text)
    }

    fn image_mip_side(&self) -> Option<koru_workspace_host::ImageMipSide> {
        self.slots.shown().and_then(View::image_mip_side)
    }

    fn take_wants_stay_focused(&mut self) -> bool {
        self.slots
            .shown_mut()
            .is_some_and(crate::leaf::Leaf::take_wants_stay_focused)
    }

    fn ime_target(&self) -> Option<koru_workspace_host::ImeTarget> {
        if let Some((id, rect)) = self.input_in_focus() {
            return self.inputs.ime_target(&id, rect);
        }
        self.slots.ime_target().filter(|_| self.in_editor())
    }

    fn ime(
        &mut self,
        ws: &mut WorkspaceDoc,
        target: koru_workspace_host::ImeTargetId,
        event: &winit::event::Ime,
    ) -> bool {
        let current = View::ime_target(self).map(|target| target.id);
        if self.inputs.owns(target) {
            let current = current == Some(target);
            let (used, event) = self.inputs.ime(&mut self.engine, target, current, event);
            self.typed(event);
            return used;
        }
        let used = self.slots.ime(ws, target, current, event);
        self.settle(ws) | used
    }

    fn maintain(&mut self, ws: &mut WorkspaceDoc, now: Instant) -> bool {
        if self.lang != crate::format::lang() {
            self.send_data();
        }
        // All of them, always: none may wait for another to have nothing.
        let mut changed = self.drain();
        changed |= self.maintain_app();
        if self.reloaded.is_some_and(|until| now >= until) {
            self.reloaded = None;
            self.layout();
            changed = true;
        }
        changed |= self.tooltip.maintain(now);
        changed |= self.slots.maintain(ws, now);
        changed |= self.tasks.maintain(ws, now);
        changed | self.settle(ws)
    }

    fn maintenance_deadline(&self) -> Option<Instant> {
        self.maintenance_clock().map(|(at, _)| at)
    }

    fn maintenance_clock(&self) -> Option<(Instant, &'static str)> {
        self.tooltip
            .maintenance_deadline()
            .map(|at| (at, "frond:tooltip"))
            .into_iter()
            .chain(self.slots.clock())
            .chain(self.tasks.deadline().map(|at| (at, "frond:tasks")))
            .chain(self.reloaded.map(|at| (at, "frond:reloaded")))
            .min_by_key(|(at, _)| *at)
    }

    fn animating(&self) -> bool {
        self.tooltip.animating(Instant::now()) || self.slots.animating() || self.tasks.animating()
    }

    fn key(
        &mut self,
        ws: &mut WorkspaceDoc,
        key: &WinitKey,
        text: Option<&str>,
        mods: ModifiersState,
    ) -> bool {
        let is = |id| koru_keys::registry::get(id).chord.matches(key, text, mods);
        let in_window = self.host.is_window();
        // The key is taken in a tab too, where it does nothing: it must not
        // go on to mean something else in the page.
        if is(ShortcutId::ExitFrond) {
            self.leave();
            return true;
        }
        // Taken wherever there are tabs, the last one closed or not: what it
        // must never do is reach the window. In a tab the key is Koru's, and
        // closes the tab the app is in.
        if in_window && is(ShortcutId::CloseTab) && self.slots.has_strip() {
            self.slots.close_shown();
            self.report();
            self.layout();
            return true;
        }
        let shift = mods.shift_key();
        let plain = (mods - ModifiersState::SHIFT).is_empty();
        let round = plain && *key == WinitKey::Named(NamedKey::F6);
        let shut = self.trouble_open && *key == WinitKey::Named(NamedKey::Escape);
        if self.in_editor() && !round && !shut {
            let used = self.slots.key(ws, key, text, mods);
            return self.settle(ws) | used;
        }
        if self.in_tasks() && !round && !shut {
            let used = self.tasks.key(ws, key, text, mods);
            // What the list has no use for, as Tab, is the window's.
            if self.settle(ws) | used {
                return true;
            }
        }
        if let Some((id, _)) = self.input_in_focus().filter(|_| !round && !shut)
            && let Some(event) = self.inputs.key(&mut self.engine, &id, key, text, mods)
        {
            self.typed(event);
            return true;
        }
        let WinitKey::Named(key) = key else {
            return false;
        };
        if !plain {
            return false;
        }
        let used = match key {
            NamedKey::Tab => self.move_focus(shift),
            NamedKey::F6 => {
                if !self.next_region(shift) {
                    // Out of a tab's pane: the key is Koru's to go on with.
                    self.layout();
                    return false;
                }
                true
            }
            NamedKey::Escape if self.trouble_open => {
                self.trouble_open = false;
                true
            }
            _ if shift => false,
            other if self.strip_key(*other) => true,
            NamedKey::Enter | NamedKey::Space if self.row_in_focus().is_none() => {
                self.focus_key().is_some_and(|at| self.activate(at))
            }
            other => self.list_key(*other) || self.panel_key(*other),
        };
        if used {
            self.by_keyboard = true;
            self.tooltip.clear();
            self.layout_to_focus();
        }
        used
    }

    fn mouse_down(&mut self, ws: &mut WorkspaceDoc, x: f32, y: f32, ctrl: bool) -> bool {
        self.pointer = (x, y);
        self.by_keyboard = false;
        self.tooltip.clear();
        let whole = self.whole();
        if self.slots.press_toast(&mut self.engine, whole, x, y) {
            return true;
        }
        if let Some(action) = self.window_button(x, y) {
            self.press_window_button(action);
            return true;
        }
        let hit = self.frame.hit_at(x, y);
        if hit != Some(OFFLINE) {
            self.trouble_open = false;
        }
        if !self.grab_scrollbar(x, y) {
            let field = hit.and_then(|at| match self.targets.get(&at) {
                Some(Target::Input(id)) => Some((at, id.clone())),
                _ => None,
            });
            match (hit, field) {
                (_, Some((at, id))) => {
                    self.focus = Some(FocusTarget::at(at));
                    if let Some(rect) = self.input_rect(&id) {
                        self.inputs.click(&mut self.engine, &id, rect, x, y);
                    }
                }
                (Some(at), _) => self.pressed = Some(at),
                (None, _) if self.caption().contains(x, y) && !self.slots.on_tab(x, y) => {
                    // A window is moved by its caption. A tab's bar moves nothing.
                    if let Some(frame) = self.host.window_mut() {
                        frame.outgoing = Some(WindowRequest::Drag);
                    }
                }
                (None, _) => {
                    if self.tasks.mouse_down(ws, x, y, ctrl) {
                        self.focus_tasks();
                    } else if self.slots.mouse_down(ws, x, y, ctrl) == Some(true) {
                        self.focus_editor();
                    }
                    self.settle(ws);
                }
            }
        }
        self.layout();
        true
    }

    fn mouse_move(&mut self, x: f32, y: f32) -> bool {
        let button = self.window_button(self.pointer.0, self.pointer.1);
        let before = self.frame.cx.interaction.hot;
        self.pointer = (x, y);
        if self.drag_to(y) {
            self.layout();
            return true;
        }
        if let Some(rect) = self.inputs.held().and_then(|id| self.input_rect(id)) {
            return self.inputs.drag(&mut self.engine, rect, x);
        }
        let hot = self.frame.hit_at(x, y);
        let changed = before != hot || button != self.window_button(x, y);
        if changed {
            self.layout();
        }
        let inside = self.slots.mouse_move(x, y) | self.tasks.mouse_move(x, y);
        self.point_tooltip(hot) | changed | inside
    }

    fn mouse_up(&mut self, ws: &mut WorkspaceDoc) -> bool {
        if self.inputs.release() | self.slots.mouse_up(ws) | self.tasks.mouse_up(ws) {
            self.settle(ws);
            self.layout();
            return true;
        }
        let dragged = self.drag.take().is_some();
        let Some(pressed) = self.pressed.take() else {
            return dragged;
        };
        if !dragged && self.frame.hit_at(self.pointer.0, self.pointer.1) == Some(pressed) {
            if self.stops.contains(&pressed) {
                self.focus = Some(FocusTarget::at(pressed));
            }
            self.activate(pressed);
        }
        self.layout();
        true
    }

    fn mouse_double_click(&mut self, ws: &WorkspaceDoc, x: f32, y: f32) -> bool {
        if self.caption().contains(x, y)
            && !self.slots.on_tab(x, y)
            && self.window_button(x, y).is_none()
            && self.frame.hit_at(x, y).is_none()
            && let Some(frame) = self.host.window_mut()
        {
            frame.outgoing = Some(WindowRequest::ToggleMaximise);
            return true;
        }
        if let Some(at) = self.frame.hit_at(x, y)
            && let Some(Target::Input(id)) = self.targets.get(&at)
            && let Some(rect) = self.input_rect(id)
        {
            let id = id.clone();
            self.inputs.double_click(&mut self.engine, &id, rect, x, y);
            return true;
        }
        let used = self.slots.double_click(ws, x, y) || self.tasks.double_click(ws, x, y);
        self.settle(ws) | used
    }

    fn context_menu(&mut self, ws: &mut WorkspaceDoc, x: f32, y: f32) -> bool {
        let used = self.slots.context_menu(ws, x, y);
        if used {
            self.focus_editor();
        }
        let listed = !used && self.tasks.context_menu(ws, x, y);
        if listed {
            self.focus_tasks();
        }
        self.settle(ws) | used | listed
    }

    fn zoom_wheel(&mut self, delta: MouseScrollDelta, x: f32, y: f32) -> bool {
        self.slots.zoom_wheel(delta, x, y)
    }

    fn scroll_by(&mut self, delta: MouseScrollDelta) {
        let (dx, dy) = match delta {
            MouseScrollDelta::LineDelta(x, y) => (x * LINE_SCROLL, y * LINE_SCROLL),
            MouseScrollDelta::PixelDelta(at) => (at.x as f32, at.y as f32),
        };
        if self.slots.scroll(delta, dx, dy) || self.tasks.scroll(delta, self.pointer) {
            return;
        }
        match self.to_scroll() {
            Some(Scrolls::List(id)) => {
                let Some(count) = self.list(&id).map(|list| list.items.len()) else {
                    return;
                };
                if let Some(state) = self.lists.get_mut(&id) {
                    let viewport_h = state.viewport_h;
                    state.list.scroll_by(-dy, count, viewport_h);
                }
            }
            Some(Scrolls::Panel(id)) => {
                let offset = self.lists.panel(&id).offset - dy;
                self.lists.scroll_panel(&id, offset);
            }
            None => return,
        }
        self.layout();
    }

    fn cursor_icon(&self) -> CursorIcon {
        let (x, y) = self.pointer;
        let over = self.frame.hit_at(x, y).and_then(|at| self.targets.get(&at));
        if matches!(over, Some(Target::Input(_))) {
            return CursorIcon::Text;
        }
        if self.tasks.contains(x, y) {
            return self
                .tasks
                .page()
                .map_or(koru_ui::cursor::IDLE, View::cursor_icon);
        }
        self.slots
            .shown()
            .filter(|_| self.slots.in_editor(x, y))
            .map_or(koru_ui::cursor::IDLE, View::cursor_icon)
    }

    fn invalidate(&mut self) {
        self.cache.clear();
        self.slots.invalidate();
        self.tasks.invalidate();
        self.layout();
    }

    fn take_window_request(&mut self) -> Option<WindowRequest> {
        self.host.window_mut()?.outgoing.take()
    }

    fn take_pane_request(&mut self) -> Option<PaneRequest> {
        let request = self.requests.pop_front()?;
        // Not before: the process ends with its last window, and the request
        // is what starts the one that follows.
        if matches!(request, PaneRequest::OpenInNewWindow(_))
            && let Some(frame) = self.host.window_mut()
            && frame.leaving
        {
            frame.outgoing = Some(WindowRequest::Close);
        }
        Some(request)
    }

    fn draw(
        &mut self,
        scene: &mut Scene,
        workspace: &Workspace,
        images: &ImageCache,
        root: Affine,
        caret_on: bool,
        pointer: (f32, f32),
    ) {
        let (w, h) = self.viewport;
        let whole = koru_draw::scene::rect(0.0, 0.0, w, h);
        let named = match self.host {
            Host::Window(_) => "KoruFrondWindow",
            Host::Tab(_) => "KoruApp",
        };
        let _scope = koru_draw::inspect::scope(named, "container", root, whole, |_| {});
        self.layout();
        // **An app in a tab draws inside its tab and nowhere else.** What it
        // lays out can be taller than the room it has: a fixed height, or a
        // message in a pane too short for it. In a window that falls off the
        // window's edge; in a tab it would fall on the pane beside it.
        let clipped = !self.host.is_window();
        if clipped {
            scene.push_clip_layer(vello::peniko::Fill::NonZero, root, &whole);
        }
        koru_draw::scene::fill(scene, root, theme::p().bg, &whole);
        let in_editor = caret_on && self.in_editor();
        let in_tasks = caret_on && self.in_tasks();
        let typing = self.input_in_focus().map(|(id, _)| id);
        let slots = &mut self.slots;
        let tasks = &mut self.tasks;
        let inputs = &mut self.inputs;
        let targets = &self.targets;
        let shown = self.snapshot.as_deref();
        self.frame.paint_with_host(
            &self.tree,
            scene,
            root,
            &mut self.engine,
            |node, scene, at, engine| {
                let r = node.rect;
                match node.name {
                    lower::PANEL => koru_draw::scene::fill(
                        scene,
                        at,
                        theme::p().pane_bg,
                        &koru_draw::scene::rect(r.x, r.y, r.w, r.h),
                    ),
                    lower::CHOSEN => koru_draw::scene::fill(
                        scene,
                        at,
                        theme::p().row_chosen,
                        &vello::kurbo::RoundedRect::from_rect(
                            koru_draw::scene::rect(r.x, r.y, r.w, r.h),
                            6.0,
                        ),
                    ),
                    lower::TABS => slots.draw_strip(scene, at, engine),
                    lower::EDITOR => {
                        slots.draw_editor(scene, at, workspace, images, in_editor, pointer);
                    }
                    lower::TASKS => tasks.draw(scene, at, workspace, images, in_tasks, pointer),
                    lower::INPUT => {
                        let Some(Target::Input(id)) = node.key.and_then(|key| targets.get(&key))
                        else {
                            return;
                        };
                        let focused = typing.as_deref() == Some(id);
                        if let Some(input) = shown.and_then(|shown| inputs::find(&shown.tree, id)) {
                            inputs.draw(scene, at, engine, input, r, focused);
                        }
                    }
                    _ => {}
                }
            },
        );
        if let Some(frame) = self.host.window() {
            let caption = self.caption();
            caption::draw_direct_controls(
                scene,
                root,
                &mut self.engine,
                caption,
                caption::State {
                    hovered: caption::direct_hit(caption, pointer.0, pointer.1),
                    maximized: frame.maximized,
                    menu: caption::MenuVisual::Static,
                },
            );
        }
        // Where the keyboard is on the strip: round the page in front.
        if self.focus == Some(FocusTarget::Strip)
            && self.by_keyboard
            && let Some((.., body, _, _)) = self
                .slots
                .tab_places()
                .into_iter()
                .find(|(.., front)| *front)
        {
            koru_draw::scene::stroke(
                scene,
                root,
                theme::p().focus_ring,
                theme::BORDER_W * 2.0,
                &koru_draw::scene::rrect(body.x, body.y, body.w, body.h, 6.0),
            );
        }
        if let Some(trouble) = &self.trouble
            && let Some(node) = self.frame.node(OFFLINE)
        {
            status_chip::draw(
                scene,
                root,
                &mut self.engine,
                status_chip::chip(node.rect),
                status_chip::Text {
                    label: t(self.lang, Key::StoreOfflineChip),
                    title: t(self.lang, Key::StoreOfflineTitle),
                    detail: &crate::mainview::draw::store_detail(self.lang, trouble),
                },
                self.trouble_open,
            );
        }
        self.slots
            .draw_toast(scene, root, &mut self.engine, Rect::new(0.0, 0.0, w, h));
        self.tooltip.draw(
            scene,
            root,
            &mut self.engine,
            Rect::new(0.0, 0.0, w, h),
            Instant::now(),
        );
        if clipped {
            scene.pop_layer();
        }
    }

    fn seat_accessibility(&mut self, window: WindowSlot, _view: ViewSlot) {
        self.window = window;
    }

    fn accessibility_focus(&self, view: ViewSlot) -> Option<Occurrence> {
        let cx = self.shell(view);
        let at = match &self.focus {
            Some(FocusTarget::Slot(_)) if self.in_tasks() => {
                let page = self.tasks.page()?;
                Some(page.accessible_focus(&self.tasks_context(&cx)))
            }
            // The page in front, which is what the arrows change.
            Some(FocusTarget::Strip) => {
                let (document, ..) = self
                    .slots
                    .tab_places()
                    .into_iter()
                    .find(|(.., front)| *front)?;
                Some(Occurrence::model(
                    cx.window,
                    cx.view,
                    document.as_uuid(),
                    ControlPart::new(TAB),
                ))
            }
            Some(FocusTarget::Slot(id)) => Some(lower::key("editor", &[id]))
                .filter(|at| self.frame.contains(*at))
                .map(|at| occurrence(&cx, at)),
            _ => self
                .focused_control()
                .filter(|at| self.frame.contains(*at))
                .map(|at| occurrence(&cx, at)),
        }?;
        Some(match &self.host {
            Host::Window(_) => at,
            Host::Tab(frame) => frame.told(at),
        })
    }

    fn window_command_bounds(&self) -> CaptionGeometry {
        if !self.host.is_window() {
            return CaptionGeometry::default();
        }
        let [minimize, maximize, close] =
            caption::direct_controls(self.caption()).map(|control| control.rect);
        CaptionGeometry {
            minimize: Some(minimize),
            maximize: Some(maximize),
            close: Some(close),
        }
    }

    fn semantics_revision(&self) -> u64 {
        fn revise(rev: &mut Revision, node: &el::SemNode) {
            if let Some(key) = node.key {
                rev.str(key.part);
                match key.object {
                    el::Object::Model(id) => rev.str(&id.to_string()),
                    el::Object::Surface(name) => rev.str(name),
                };
            }
            match &node.name {
                Some(el::Name::Text(text)) => rev.str(text),
                Some(el::Name::Key(key)) => rev.str(t(accessibility::ui_lang(), *key)),
                None => rev.str(""),
            };
            rev.bool(node.selected == Some(true))
                .bool(node.disabled)
                .f32(node.bounds.x)
                .f32(node.bounds.y)
                .f32(node.bounds.w)
                .f32(node.bounds.h);
            for child in &node.children {
                revise(rev, child);
            }
        }
        let mut rev = Revision::new();
        for node in self.frame.semantics() {
            revise(&mut rev, &node);
        }
        for (_, title, body, _, front) in self.slots.tab_places() {
            rev.str(title).f32(body.x).f32(body.w).bool(front);
        }
        rev.str(&self.slots.words());
        if let Some(page) = self.tasks.page() {
            page.revise(&mut rev);
        }
        for event in self.inputs.standing() {
            if let FrondEvent::Input { id, value } = event {
                rev.str(&id).str(&value);
            }
        }
        rev.f32(self.viewport.0).f32(self.viewport.1);
        // Its names hold the tab, and its places where the tab is.
        if let Host::Tab(frame) = &self.host {
            rev.u64(frame.tab).f32(frame.origin.0).f32(frame.origin.1);
        }
        rev.finish()
    }

    /// **One node that is always there, with the rest under it.** After the
    /// first tree a screen reader is sent only what changed, and a node whose
    /// parent is not in that ends the process.
    fn semantics(&self, view: ViewSlot, _scope: accessibility::Scope) -> Vec<SemanticNode> {
        let cx = self.shell(view);
        let mut message = None;
        let children = self
            .in_reading_order(&self.frame.semantics())
            .filter_map(|node| match node.key {
                Some(_) => self.published(&cx, node),
                // One message at the most fills a pane, so one at the most
                // is given the message's name.
                None if message.is_none() => {
                    message = self.published_message(&cx, node);
                    message.clone()
                }
                None => None,
            })
            .collect();
        let mut tree = vec![
            SemanticNode::new(cx.surface(SURFACE, ControlPart::ROOT), Role::Group)
                .with_bounds(Rect::new(0.0, 0.0, self.viewport.0, self.viewport.1))
                .with_children(children),
        ];
        // In a tab: the pane's own name and place, and the app's name on the
        // whole of it, which in a window is the window's title.
        if let Host::Tab(frame) = &self.host {
            tree[0].label = Some(self.name().to_owned());
            frame.place(&mut tree);
        }
        tree
    }

    fn accessibility_action(
        &mut self,
        ws: &mut WorkspaceDoc,
        target: Occurrence,
        action: Action,
        data: Option<&accesskit::ActionData>,
    ) -> bool {
        let target = match &self.host {
            Host::Window(_) => target,
            Host::Tab(frame) => match frame.own(target) {
                Some(target) => target,
                None => return false,
            },
        };
        if let ObjectKey::Model(id) = target.object
            && let close = target.part.name() == CLOSE_TAB
            && (close || target.part.name() == TAB)
            && matches!(action, Action::Click | Action::Focus)
        {
            let pressed = self.slots.press_tab(DocumentId::from_uuid(id), close);
            self.settle(ws);
            self.layout();
            return pressed;
        }
        if let Some(page) = self.tasks.page_mut()
            && page.accessibility_action(target, action)
        {
            if matches!(action, Action::Click | Action::Focus) {
                self.focus_tasks();
            }
            self.settle(ws);
            self.layout();
            return true;
        }
        let Some(at) = self.control(target) else {
            return false;
        };
        let field = match self.targets.get(&at) {
            Some(Target::Input(id)) => Some(id.clone()),
            _ => None,
        };
        let done = match action {
            Action::Click if field.is_some() => {
                self.focus = Some(FocusTarget::at(at));
                true
            }
            Action::SetValue => match (field, data) {
                (Some(id), Some(accesskit::ActionData::Value(value))) => {
                    let event = self.inputs.set(&mut self.engine, &id, value);
                    self.typed(event);
                    true
                }
                _ => false,
            },
            Action::Click => self.activate(at),
            Action::Focus => {
                if let Some(Target::Row { list, index }) = self.targets.get(&at).cloned()
                    && let Some(snapshot) = self.snapshot.clone()
                    && let Some(shown) = lower::find_list(&snapshot.tree, &list)
                {
                    self.lists.stand_on(shown, index);
                    self.focus = Some(FocusTarget::at(lower::key("list", &[&list])));
                } else if self.targets.get(&at) == Some(&Target::Editor) {
                    self.focus_editor();
                } else if self.targets.get(&at) == Some(&Target::Tasks) {
                    self.focus_tasks();
                } else {
                    self.focus = Some(FocusTarget::at(at));
                }
                true
            }
            _ => false,
        };
        if done {
            self.layout_to_focus();
        }
        done
    }
}

#[cfg(test)]
mod tests;
