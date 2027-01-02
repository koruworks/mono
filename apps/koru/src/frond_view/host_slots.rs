// SPDX-License-Identifier: MPL-2.0

//! The parts of a Frond's window that are Koru's own: the open documents' tabs
//! and the editor. A Frond says where they go and asks for a document to be
//! opened. **Which one is showing is decided here and nowhere else**, so a link
//! followed in the editor works while the script is busy or broken, and the
//! two cannot disagree about it.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use koru_app_shell::element::TabElement;
use koru_app_shell::tabstrip::TabStrip;
use koru_core::explore::{ExploreEntry, KIND_DOCUMENT, KIND_FOLDER, KIND_NOTE, KIND_TASK_LIST};
use koru_core::schema::WorkspaceDoc;
use koru_core::system::{ListNode, TagEntry};
use koru_core::{DocumentId, EntityRef, NodeId, WorkspaceId};
use koru_draw::geometry::Rect;
use koru_draw::pill::FolderTint;
use koru_draw::text::TextEngine;
use koru_draw::{ImageCache, icons, scene};
use koru_editor::{Editing, EditorCapabilities, OpenWhere};
use koru_frond_runtime::tree::{FrondTree, SlotName};
use koru_frond_runtime::{FrondEvent, OpenedBy};
use koru_i18n::{Key, Lang, t};
use koru_shell_chrome::tabs;
use koru_ui::Toast;
use koru_ui::toast::Outcome;
use koru_workspace::Workspace;
use koru_workspace_host::{ChildDocumentRequest, View};
use vello::Scene;
use vello::kurbo::Affine;

use crate::document_slot::DocumentSlot;
use crate::leaf::Leaf;

/// How far a pressed tab moves before it is being carried.
const CARRY_AFTER: f32 = 4.0;

/// The methods of `impl View for Leaf` a Frond's window does not pass on, and
/// why. The rest are passed on; a test holds the two to every method there is.
#[cfg(test)]
pub(super) const FROND_LEAF_VIEW_OFF: &[(&str, &str)] = &[
    ("take_wants_open", "followed here, never as a window"),
    ("document_root", "this window is not one document"),
    ("restore", "a Frond's tabs do not outlive it"),
    ("capture", "a Frond's tabs do not outlive it"),
    ("take_wants_task_view", "refused with a notice"),
    ("take_wants_task_list", "refused with a notice"),
    ("take_wants_global_settings", "refused with a notice"),
    ("take_wants_sharing_toggle", "refused with a notice"),
    ("take_wants_file_action", "refused with a notice"),
    ("take_wants_attachment", "not offered by the editor"),
    ("insert_attachment", "not offered by the editor"),
    ("attachment_cancelled", "not offered by the editor"),
    ("take_wants_dictation", "not offered by the editor"),
    ("dictate", "not offered by the editor"),
];

/// What an editor can ask for that [`EditorCapabilities::NONE`] keeps it from
/// asking.
#[cfg(test)]
pub(super) const NEVER_ASKED: &[&str] = &[
    "take_wants_chat",
    "take_wants_move_selection",
    "take_wants_new_page",
    "take_wants_place_chooser",
];

/// Pass a method of [`View`] on to an editor. `shown` ones go to the one on
/// screen; `over` ones are handed a document, and go to the editor over it.
macro_rules! forward_leaf_view {
    (
        shown { $(fn $name:ident(&mut $this:ident $(, $arg:ident: $ty:ty)*) $(-> $ret:ty)?;)* }
        over { $(fn $oname:ident(&mut $othis:ident, $ws:ident: $wty:ty $(, $oarg:ident: $oty:ty)*) $(-> $oret:ty)?;)* }
    ) => {
        $(fn $name(&mut $this $(, $arg: $ty)*) $(-> $ret)? {
            $this
                .slots
                .shown_mut()
                .map(|leaf| View::$name(leaf $(, $arg)*))
                .unwrap_or_default()
        })*
        $(fn $oname(&mut $othis, $ws: $wty $(, $oarg: $oty)*) $(-> $oret)? {
            $othis
                .slots
                .over_mut($ws)
                .map(|leaf| View::$oname(leaf, $ws $(, $oarg)*))
                .unwrap_or_default()
        })*
    };
}
pub(super) use forward_leaf_view;

pub(super) struct FrondTab {
    pub document: DocumentId,
    pub title: String,
    /// Measured when first drawn with this title.
    width: Option<f32>,
}

impl TabElement for FrondTab {}

/// Who asked for a document. Koru answers a Frond differently for each.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(super) enum Asked {
    Link,
    Command,
    /// A task pressed in the tasks view.
    Task,
    /// A tab was pressed, or came to the front when another closed.
    Tab,
}

/// What the pointer has hold of.
enum Held {
    Editor,
    Tab {
        document: DocumentId,
        /// From the tab's left edge to the pointer.
        grab: f32,
        from: f32,
        x: f32,
        carried: bool,
    },
    Close(DocumentId),
    Thumb,
}

/// What a press on the strip is on.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum OnStrip {
    Tab(usize),
    Close(usize),
    Thumb,
    Nothing,
}

pub(super) struct HostSlots {
    slot: Option<DocumentSlot>,
    surfaces: u64,
    asked: Asked,
    tabs: TabStrip<FrondTab>,
    /// Where the script put each, by its own ids. `None` when it did not.
    strip_id: Option<String>,
    editor_id: Option<String>,
    strip: Rect,
    editor: Rect,
    scroll_x: f32,
    /// The tab last brought into view.
    in_view: Option<DocumentId>,
    pointer: (f32, f32),
    held: Option<Held>,

    kinds: HashMap<DocumentId, String>,
    trashed: HashSet<DocumentId>,
    titles: HashMap<String, String>,
    trashed_keys: HashSet<String>,
    live: HashSet<String>,
    folders: Arc<HashMap<String, FolderTint>>,
    tags: Vec<TagEntry>,
    lists: Vec<ListNode>,
    offline: bool,

    window_focused: bool,
    /// Another window's document is the active one, so this editor waits.
    paused: bool,
    task_caret: crate::tasks::TaskCaret,
    toast: Option<Toast>,
    events: Vec<FrondEvent>,
    released: Vec<DocumentId>,
}

impl HostSlots {
    pub fn new() -> Self {
        Self {
            slot: None,
            surfaces: 0,
            asked: Asked::Command,
            tabs: TabStrip::new_empty(),
            strip_id: None,
            editor_id: None,
            strip: Rect::new(0.0, 0.0, 0.0, 0.0),
            editor: Rect::new(0.0, 0.0, 0.0, 0.0),
            scroll_x: 0.0,
            in_view: None,
            pointer: (-1.0, -1.0),
            held: None,
            kinds: HashMap::new(),
            trashed: HashSet::new(),
            titles: HashMap::new(),
            trashed_keys: HashSet::new(),
            live: HashSet::new(),
            folders: Arc::default(),
            tags: Vec::new(),
            lists: Vec::new(),
            offline: false,
            window_focused: true,
            paused: false,
            task_caret: crate::tasks::TaskCaret::default(),
            toast: None,
            events: Vec::new(),
            released: Vec::new(),
        }
    }

    /// Another workspace: nothing of the last one is kept.
    pub fn reset(&mut self, workspace: Option<WorkspaceId>) {
        let ended = self.task_caret.gone();
        crate::tasks::content_changed(&ended);
        // Not the same surface twice, so a document still loading for the
        // last one cannot be taken for this one's.
        self.surfaces += 1;
        let offline = self.offline;
        let window_focused = self.window_focused;
        *self = Self {
            slot: workspace.map(|workspace| DocumentSlot::new(workspace, self.surfaces)),
            surfaces: self.surfaces,
            offline,
            window_focused,
            ..Self::new()
        };
    }

    // ------------------------------------------------------------ the editors

    pub fn shown(&self) -> Option<&Leaf> {
        self.slot.as_ref()?.leaf()
    }

    pub fn shown_mut(&mut self) -> Option<&mut Leaf> {
        self.slot.as_mut()?.leaf_mut()
    }

    pub fn owns(&self, ws: &WorkspaceDoc) -> bool {
        self.slot.as_ref().is_some_and(|slot| slot.owns(ws))
    }

    /// The editor over `ws`, on screen or not.
    pub fn over_mut(&mut self, ws: &WorkspaceDoc) -> Option<&mut Leaf> {
        let slot = self.slot.as_mut()?;
        if slot.owns(ws) {
            return slot.leaf.as_mut();
        }
        if ws.id() != Some(slot.workspace) {
            return None;
        }
        let document = ws.own_document_id()?;
        slot.inactive
            .iter_mut()
            .find(|(id, _)| *id == document)
            .map(|(_, leaf)| leaf)
    }

    /// Tell every editor, and answer whether the one on screen changed.
    fn every(&mut self, mut tell: impl FnMut(&mut Leaf) -> bool) -> bool {
        let Some(slot) = &mut self.slot else {
            return false;
        };
        for (_, leaf) in &mut slot.inactive {
            tell(leaf);
        }
        slot.leaf.as_mut().is_some_and(tell)
    }

    pub fn document(&self) -> Option<DocumentId> {
        self.slot.as_ref()?.document
    }

    pub fn editing(&self) -> Option<(WorkspaceId, DocumentId)> {
        let slot = self.slot.as_ref()?;
        Some((slot.workspace, slot.document?))
    }

    /// Nothing is open, nor about to be.
    pub fn is_empty(&self) -> bool {
        self.slot
            .as_ref()
            .is_none_or(|slot| slot.document.is_none() && slot.pending.is_none())
    }

    pub fn editor_id(&self) -> Option<&str> {
        self.editor_id.as_deref()
    }

    pub fn has_strip(&self) -> bool {
        self.strip_id.is_some()
    }

    #[cfg(test)]
    pub fn tabs(&self) -> &TabStrip<FrondTab> {
        &self.tabs
    }

    #[cfg(test)]
    pub fn said(&self) -> Option<&str> {
        self.toast.as_ref().map(Toast::message)
    }

    pub fn held_documents(&self) -> HashSet<DocumentId> {
        let editors = self.slot.iter().flat_map(DocumentSlot::retained_documents);
        self.tabs
            .iter()
            .map(|tab| tab.document)
            .chain(editors)
            .collect()
    }

    /// Give back the documents of `before` that nothing here has any more.
    fn let_go(&mut self, before: &HashSet<DocumentId>) {
        let now = self.held_documents();
        self.released.retain(|document| !now.contains(document));
        for document in before.difference(&now) {
            if !self.released.contains(document) {
                self.released.push(*document);
            }
        }
    }

    pub fn take_released(&mut self) -> Vec<DocumentId> {
        std::mem::take(&mut self.released)
    }

    pub fn take_events(&mut self) -> Vec<FrondEvent> {
        std::mem::take(&mut self.events)
    }

    // ---------------------------------------------------------------- opening

    pub fn say(&mut self, key: Key) {
        self.say_text(t(crate::format::lang(), key).to_owned());
    }

    fn say_text(&mut self, message: String) {
        self.toast = Some(Toast::new(message, None, Instant::now()));
    }

    fn position(&self, document: DocumentId) -> Option<usize> {
        self.tabs.position(|tab| tab.document == document)
    }

    fn title(&self, document: DocumentId) -> String {
        self.titles
            .get(&document.to_storage())
            .filter(|title| !title.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| t(crate::format::lang(), Key::DocUntitled).to_owned())
    }

    /// Why `document` cannot be shown, in words for the person.
    fn refusal(&self, document: DocumentId) -> Option<Key> {
        if self.trashed.contains(&document) {
            return Some(Key::FrondDocumentInTrash);
        }
        match self.kinds.get(&document).map(String::as_str) {
            None => Some(Key::MiniAppOpenFailed),
            Some(KIND_DOCUMENT | KIND_NOTE | KIND_TASK_LIST) => None,
            Some(_) => Some(Key::FrondNotAvailable),
        }
    }

    /// Show `document`, at `node` if one is named. What is showing stays until
    /// the shell has it.
    pub fn open(&mut self, document: DocumentId, node: Option<NodeId>, asked: Asked) {
        if let Some(why) = self.refusal(document) {
            self.say(why);
            return;
        }
        self.ask(document, node, asked);
    }

    fn ask(&mut self, document: DocumentId, node: Option<NodeId>, asked: Asked) {
        let Some(slot) = &mut self.slot else {
            return;
        };
        if slot.document == Some(document) {
            slot.pending = None;
            if let (Some(node), Some(leaf)) = (node, &mut slot.leaf) {
                leaf.reveal_centered(node);
            }
            if let Some(tab) = self.position(document) {
                self.tabs.select(tab);
            }
            return;
        }
        self.asked = asked;
        slot.request(document, node);
    }

    fn follow_link(&mut self, document: DocumentId, node: Option<NodeId>, where_: OpenWhere) {
        if where_ == OpenWhere::BackgroundTab && self.has_strip() {
            if let Some(why) = self.refusal(document) {
                self.say(why);
            } else if self.position(document).is_none() {
                let tab = self.tab(document);
                self.tabs.insert_inactive(tab);
            }
            return;
        }
        self.open(document, node, Asked::Link);
    }

    fn tab(&self, document: DocumentId) -> FrondTab {
        FrondTab {
            document,
            title: self.title(document),
            width: None,
        }
    }

    pub fn request(&self) -> Option<ChildDocumentRequest> {
        self.slot
            .as_ref()?
            .pending
            .as_ref()
            .map(|(request, _)| *request)
    }

    pub fn failed(&mut self, request: ChildDocumentRequest, why: Key) {
        if self.request() != Some(request) {
            return;
        }
        if let Some(slot) = &mut self.slot {
            slot.pending = None;
        }
        self.say(why);
    }

    /// Whether the document the shell loaded is the one asked for and has what
    /// was asked for in it.
    pub fn accept(&mut self, request: ChildDocumentRequest, doc: &WorkspaceDoc) -> bool {
        if self.request() != Some(request) {
            return false;
        }
        if doc.id() != Some(request.workspace)
            || doc.own_document_id() != Some(request.document)
            || koru_workspace::document_root(doc).is_none()
        {
            self.failed(request, Key::MiniAppOpenFailed);
            return false;
        }
        let node = self
            .slot
            .as_ref()
            .and_then(|slot| slot.pending.as_ref()?.1)
            .filter(|_| self.asked == Asked::Task);
        if node.is_some_and(|node| task_is_gone(doc, request.workspace, request.document, node)) {
            self.failed(request, Key::MiniAppTaskGone);
            return false;
        }
        true
    }

    /// Show the task pressed in the tasks view, in its document. `false` when
    /// that document is on screen and the task is not in it any more.
    pub fn open_task(
        &mut self,
        ws: &WorkspaceDoc,
        document: DocumentId,
        node: Option<NodeId>,
    ) -> bool {
        if let (Some(node), Some((workspace, shown))) = (node, self.editing())
            && shown == document
            && self.owns(ws)
            && task_is_gone(ws, workspace, document, node)
        {
            self.say(Key::MiniAppTaskGone);
            return false;
        }
        self.open(document, node, Asked::Task);
        true
    }

    /// The shell has made `ws` the active document: show it.
    pub fn land(&mut self, request: ChildDocumentRequest, ws: &WorkspaceDoc) -> bool {
        if self.request() != Some(request) {
            return false;
        }
        let before = self.held_documents();
        let (w, h) = (self.editor.w, self.editor.h);
        let Some(slot) = &mut self.slot else {
            return false;
        };
        let node = slot.pending.take().and_then(|(_, node)| node);
        let Some(another) = slot.swap(ws, request.document) else {
            self.say(Key::MiniAppOpenFailed);
            return false;
        };
        slot.settle(ws, w, h);
        self.paused = false;
        self.dress(ws);
        if let (Some(node), Some(leaf)) = (node, self.shown_mut()) {
            leaf.reveal_centered(node);
        }
        self.held = None;
        self.keep_tab(request.document);
        if another {
            let document_id = request.document.to_storage();
            self.events.push(match (self.asked, &self.strip_id) {
                (Asked::Tab, Some(id)) => FrondEvent::TabSelected {
                    id: id.clone(),
                    document_id,
                },
                (asked, _) => FrondEvent::DocumentOpened {
                    slot_id: self.editor_id.clone().unwrap_or_default(),
                    document_id,
                    source: match asked {
                        Asked::Link => OpenedBy::EditorLink,
                        Asked::Task => OpenedBy::TasksView,
                        Asked::Command | Asked::Tab => OpenedBy::Command,
                    },
                },
            });
        }
        self.let_go(&before);
        true
    }

    /// Tell the editor on screen everything the window knows.
    fn dress(&mut self, ws: &WorkspaceDoc) {
        let Some(slot) = &mut self.slot else {
            return;
        };
        let workspace = slot.workspace;
        let Some(leaf) = &mut slot.leaf else {
            return;
        };
        leaf.set_capabilities(EditorCapabilities::NONE);
        leaf.set_read_only(!ws.compatibility().writable());
        leaf.set_images_offline(self.offline);
        View::set_workspace(leaf, Some(workspace));
        View::set_tag_table(leaf, &self.tags);
        View::set_list_table(leaf, &self.lists);
        leaf.set_entity_titles(&self.titles, &self.trashed_keys, &self.live);
        leaf.set_entity_folders(&self.folders);
    }

    // --------------------------------------------------------------- the tabs

    /// Give the document showing a tab, where the Frond has tabs.
    fn keep_tab(&mut self, document: DocumentId) {
        if !self.has_strip() {
            return;
        }
        match self.position(document) {
            Some(at) => {
                self.tabs.select(at);
            }
            None => {
                let tab = self.tab(document);
                self.tabs.push(tab);
            }
        }
    }

    fn select(&mut self, at: usize) {
        if let Some(document) = self.tabs.get(at).map(|tab| tab.document) {
            // Not through `open`: a page that has gone to the Trash since is
            // still in its tab.
            self.ask(document, None, Asked::Tab);
        }
    }

    /// Bring the tab `delta` along to the front, from the one on its way if
    /// one is.
    pub fn cycle(&mut self, delta: i32) -> bool {
        let count = self.tabs.len();
        if !self.has_strip() || count < 2 {
            return false;
        }
        let from = self
            .request()
            .and_then(|request| self.position(request.document))
            .unwrap_or_else(|| self.tabs.active());
        self.select((from as i32 + delta).rem_euclid(count as i32) as usize);
        true
    }

    pub fn close_shown(&mut self) -> bool {
        !self.tabs.is_empty() && self.close(self.tabs.active())
    }

    fn close(&mut self, at: usize) -> bool {
        let Some(document) = self.tabs.get(at).map(|tab| tab.document) else {
            return false;
        };
        let before = self.held_documents();
        let in_front = self.tabs.active() == at;
        self.tabs.close(at);
        if self.document() == Some(document) {
            let ended = self.task_caret.gone();
            crate::tasks::content_changed(&ended);
        }
        if let Some(slot) = &mut self.slot {
            slot.forget(document);
        }
        if let Some(id) = &self.strip_id {
            self.events.push(FrondEvent::TabClosed {
                id: id.clone(),
                document_id: document.to_storage(),
            });
        }
        if in_front && !self.tabs.is_empty() && self.request().is_none() {
            self.select(self.tabs.active());
        }
        self.let_go(&before);
        true
    }

    /// `document` is being deleted for good.
    pub fn purge(&mut self, document: DocumentId) -> bool {
        if let Some(at) = self.position(document) {
            return self.close(at);
        }
        let before = self.held_documents();
        let Some(slot) = &mut self.slot else {
            return false;
        };
        let had = slot.forget(document);
        self.let_go(&before);
        had
    }

    /// Follow a new tree: what it shows, and what it stopped showing.
    pub fn follow(&mut self, tree: &FrondTree) {
        self.strip_id = tree.tab_strip().map(|strip| strip.id.clone());
        self.editor_id = tree
            .slots()
            .find(|slot| slot.slot == SlotName::DocumentEditor)
            .map(|slot| slot.id.clone());
        if self.strip_id.is_none() {
            // No tabs to show is no tabs to keep: only what is on screen.
            if !self.tabs.is_empty() {
                let before = self.held_documents();
                self.tabs = TabStrip::new_empty();
                self.let_go(&before);
            }
        } else if let Some(document) = self.document()
            && self.position(document).is_none()
        {
            self.keep_tab(document);
        }
    }

    /// Take the places a frame gave them.
    pub fn place(&mut self, engine: &mut TextEngine, strip: Option<Rect>, editor: Option<Rect>) {
        let none = Rect::new(0.0, 0.0, 0.0, 0.0);
        self.strip = strip.unwrap_or(none);
        self.editor = editor.unwrap_or(none);
        if let Some(slot) = &mut self.slot {
            slot.resize(self.editor.w, self.editor.h);
        }
        for tab in self.tabs.iter_mut() {
            tab.width
                .get_or_insert_with(|| tabs::preferred_width(engine, &tab.title, true, true));
        }
        let widths = self.widths();
        let lane = tabs::without_new_tab(self.strip);
        self.scroll_x = tabs::clamp_scroll(lane, &widths, self.scroll_x);
        let front = (!self.tabs.is_empty()).then(|| self.tabs.active_tab().document);
        if front != self.in_view && self.strip.w > 0.0 {
            self.in_view = front;
            self.scroll_x = tabs::ensure_visible(lane, &widths, self.scroll_x, self.tabs.active());
        }
    }

    fn widths(&self) -> Vec<f32> {
        self.tabs
            .iter()
            .map(|tab| tab.width.unwrap_or(koru_draw::theme::TAB_MIN_W))
            .collect()
    }

    fn tab_rects(&self) -> Vec<tabs::TabRect> {
        tabs::layout(
            tabs::without_new_tab(self.strip),
            &self.widths(),
            self.scroll_x,
        )
    }

    /// Each tab: its document, title, place, close box and whether it is in
    /// front. For a screen reader.
    pub fn tab_places(&self) -> Vec<(DocumentId, &str, Rect, Rect, bool)> {
        let rects = self.tab_rects();
        let front = self.tabs.active();
        let none = Rect::new(0.0, 0.0, 0.0, 0.0);
        self.tabs
            .iter()
            .enumerate()
            .map(|(i, tab)| {
                let (body, close) = rects.get(i).map_or((none, none), |r| (r.body, r.close));
                (tab.document, tab.title.as_str(), body, close, i == front)
            })
            .collect()
    }

    pub fn press_tab(&mut self, document: DocumentId, close: bool) -> bool {
        let Some(at) = self.position(document) else {
            return false;
        };
        if close {
            self.close(at);
        } else {
            self.select(at);
        }
        true
    }

    fn on_strip(&self, x: f32, y: f32) -> Option<OnStrip> {
        if !self.strip.contains(x, y) {
            return None;
        }
        let lane = tabs::without_new_tab(self.strip);
        let on_thumb = tabs::scroll_track(lane, &self.widths()).is_some_and(|r| r.contains(x, y));
        if on_thumb {
            return Some(OnStrip::Thumb);
        }
        Some(
            self.tab_rects()
                .iter()
                .find(|r| r.body.contains(x, y))
                .map_or(OnStrip::Nothing, |r| {
                    if r.close.contains(x, y) {
                        OnStrip::Close(r.index)
                    } else {
                        OnStrip::Tab(r.index)
                    }
                }),
        )
    }

    // ------------------------------------------------------------ the pointer

    /// Whether a press here is on a tab, and not on the room beside them.
    pub fn on_tab(&self, x: f32, y: f32) -> bool {
        self.on_strip(x, y).is_some_and(|on| on != OnStrip::Nothing)
    }

    pub fn in_editor(&self, x: f32, y: f32) -> bool {
        self.editor.contains(x, y)
    }

    pub fn editor_rect(&self) -> Rect {
        self.editor
    }

    pub fn strip_rect(&self) -> Rect {
        self.strip
    }

    fn local(&self, x: f32, y: f32) -> (f32, f32) {
        (x - self.editor.x, y - self.editor.y)
    }

    /// A press on the tabs or on the editor. `None` when it was on neither;
    /// otherwise whether the editor now has the keyboard.
    pub fn mouse_down(
        &mut self,
        ws: &mut WorkspaceDoc,
        x: f32,
        y: f32,
        ctrl: bool,
    ) -> Option<bool> {
        self.pointer = (x, y);
        if let Some(on) = self.on_strip(x, y) {
            match on {
                OnStrip::Tab(at) => {
                    let body = self.tab_rects()[at].body;
                    self.held = self.tabs.get(at).map(|tab| Held::Tab {
                        document: tab.document,
                        grab: x - body.x,
                        from: x,
                        x,
                        carried: false,
                    });
                    self.select(at);
                    return Some(true);
                }
                OnStrip::Close(at) => {
                    self.held = self.tabs.get(at).map(|tab| Held::Close(tab.document));
                }
                OnStrip::Thumb => {
                    self.held = Some(Held::Thumb);
                    self.scroll_to(x);
                }
                OnStrip::Nothing => {}
            }
            return Some(false);
        }
        if !self.in_editor(x, y) {
            return None;
        }
        if self.owns(ws) {
            let (x, y) = self.local(x, y);
            if let Some(leaf) = self.shown_mut() {
                leaf.mouse_down(ws, x, y, ctrl);
                self.held = Some(Held::Editor);
            }
        } else if let Some(slot) = &mut self.slot {
            slot.reactivate();
        }
        Some(true)
    }

    fn scroll_to(&mut self, x: f32) {
        self.scroll_x =
            tabs::scroll_from_pointer(tabs::without_new_tab(self.strip), &self.widths(), x);
    }

    /// Whether anything here looks different for it.
    pub fn mouse_move(&mut self, x: f32, y: f32) -> bool {
        let was = std::mem::replace(&mut self.pointer, (x, y));
        let widths = self.widths();
        let lane = tabs::without_new_tab(self.strip);
        match &mut self.held {
            Some(Held::Thumb) => {
                self.scroll_to(x);
                return true;
            }
            Some(Held::Tab {
                document,
                grab,
                from,
                x: at,
                carried,
            }) => {
                *at = x;
                *carried |= (x - *from).abs() > CARRY_AFTER;
                if !*carried {
                    return false;
                }
                let (document, grab) = (*document, *grab);
                if let Some(index) = self.position(document) {
                    let w = widths[index];
                    let centre = tabs::carry_x(lane, w, x - grab) + w * 0.5;
                    let to = tabs::drop_index(lane, &widths, self.scroll_x, index, centre);
                    self.tabs.move_tab(index, to);
                }
                return true;
            }
            Some(Held::Editor | Held::Close(_)) | None => {}
        }
        let strip = self.on_strip(x, y) != self.on_strip(was.0, was.1);
        let editor = matches!(self.held, Some(Held::Editor))
            || self.in_editor(x, y)
            || self.in_editor(was.0, was.1);
        let (x, y) = self.local(x, y);
        let moved = editor && self.shown_mut().is_some_and(|leaf| leaf.mouse_move(x, y));
        strip || moved
    }

    pub fn mouse_up(&mut self, ws: &mut WorkspaceDoc) -> bool {
        match self.held.take() {
            None => false,
            Some(Held::Editor) => {
                if self.owns(ws)
                    && let Some(leaf) = self.shown_mut()
                {
                    leaf.mouse_up(ws);
                }
                true
            }
            Some(Held::Close(document)) => {
                let (x, y) = self.pointer;
                if let Some(OnStrip::Close(at)) = self.on_strip(x, y)
                    && self.position(document) == Some(at)
                {
                    self.close(at);
                }
                true
            }
            Some(Held::Tab { .. } | Held::Thumb) => true,
        }
    }

    pub fn double_click(&mut self, ws: &WorkspaceDoc, x: f32, y: f32) -> bool {
        if !self.in_editor(x, y) || !self.owns(ws) {
            return false;
        }
        let (x, y) = self.local(x, y);
        self.shown_mut()
            .is_some_and(|leaf| leaf.mouse_double_click(ws, x, y))
    }

    pub fn context_menu(&mut self, ws: &mut WorkspaceDoc, x: f32, y: f32) -> bool {
        if !self.in_editor(x, y) || !self.owns(ws) {
            return false;
        }
        let (x, y) = self.local(x, y);
        self.shown_mut()
            .is_some_and(|leaf| View::context_menu(leaf, ws, x, y))
    }

    /// The wheel over the tabs moves them sideways, over the editor the page.
    pub fn scroll(&mut self, delta: winit::event::MouseScrollDelta, dx: f32, dy: f32) -> bool {
        let (x, y) = self.pointer;
        if self.strip.contains(x, y) {
            let along = if dx.abs() > dy.abs() { dx } else { dy };
            self.scroll_x = tabs::clamp_scroll(
                tabs::without_new_tab(self.strip),
                &self.widths(),
                self.scroll_x - along,
            );
            return true;
        }
        if self.in_editor(x, y)
            && let Some(leaf) = self.shown_mut()
        {
            leaf.scroll_by(delta);
            return true;
        }
        false
    }

    pub fn zoom_wheel(&mut self, delta: winit::event::MouseScrollDelta, x: f32, y: f32) -> bool {
        if !self.in_editor(x, y) {
            return false;
        }
        let (x, y) = self.local(x, y);
        self.shown_mut()
            .is_some_and(|leaf| View::zoom_wheel(leaf, delta, x, y))
    }

    // ----------------------------------------------------------- the keyboard

    pub fn key(
        &mut self,
        ws: &mut WorkspaceDoc,
        key: &winit::keyboard::Key,
        text: Option<&str>,
        mods: winit::keyboard::ModifiersState,
    ) -> bool {
        if self.owns(ws) {
            return self
                .shown_mut()
                .is_some_and(|leaf| leaf.key(ws, key, text, mods));
        }
        if let Some(slot) = &mut self.slot {
            slot.reactivate();
        }
        false
    }

    pub fn ime_target(&self) -> Option<koru_workspace_host::ImeTarget> {
        let leaf = self.shown().filter(|_| self.editor.w > 0.0)?;
        Some(koru_workspace_host::ImeTarget {
            id: koru_workspace_host::ImeTargetId {
                owner: leaf.native_ime_owner(),
                control: leaf.native_ime_target()?,
            },
            cursor_area: leaf
                .native_ime_rect()
                .map(|r| Rect::new(self.editor.x + r.x, self.editor.y + r.y, r.w, r.h)),
        })
    }

    /// `current` is the target the window has now.
    pub fn ime(
        &mut self,
        ws: &mut WorkspaceDoc,
        target: koru_workspace_host::ImeTargetId,
        current: Option<koru_workspace_host::ImeTargetId>,
        event: &winit::event::Ime,
    ) -> bool {
        let ends = matches!(event, winit::event::Ime::Disabled);
        if ends
            && let Some(slot) = &mut self.slot
            && let Some(cancelled) = slot.cancel_inactive_ime(ws, target.owner)
        {
            return cancelled;
        }
        if !self.owns(ws) {
            return false;
        }
        let Some(leaf) = self.shown_mut() else {
            return false;
        };
        if leaf.native_ime_owner() != target.owner {
            return false;
        }
        if ends {
            return leaf.native_ime_cancel(ws);
        }
        current == Some(target) && leaf.native_ime(ws, event)
    }

    // -------------------------------------------------- what the editor asked

    /// Answer what a person asked of the editor. Called after everything that
    /// can make it ask.
    pub fn drain(&mut self, ws: &WorkspaceDoc) -> bool {
        let Some(leaf) = self.shown_mut() else {
            return false;
        };
        // Read by the parts of Classic Koru a Frond does not have.
        let _ = leaf.take_committed_mentions();
        let _ = leaf.take_structure_dirty();
        // A link's card is drawn without a picture of the page.
        let _ = leaf.take_wants_page_preview();
        let words = leaf.take_wants_toast();
        let linked = leaf.take_wants_entity_open();
        let node = leaf.take_wants_open_where();
        let refused = [
            leaf.take_wants_directory_open().is_some(),
            leaf.take_wants_chat_open().is_some(),
            leaf.take_wants_run_open().is_some(),
            leaf.take_wants_run_menu().is_some(),
            leaf.take_wants_schedule_open().is_some(),
            leaf.take_wants_schedule_menu().is_some(),
            leaf.take_wants_object_open().is_some(),
            leaf.take_wants_assignment_open().is_some(),
            leaf.take_wants_artifact_open().is_some(),
            View::take_wants_file_action(leaf).is_some(),
            View::take_wants_task_view(leaf).is_some(),
            View::take_wants_task_list(leaf).is_some(),
            View::take_wants_sharing_toggle(leaf),
            View::take_wants_global_settings(leaf),
        ]
        .contains(&true);
        let any = words.is_some() || linked.is_some() || node.is_some() || refused;
        if let Some(words) = words {
            self.say_text(words);
        }
        if refused {
            self.say(Key::FrondNotAvailable);
        }
        if let Some((target, where_)) = linked {
            self.follow_link(target.document, target.node, where_);
        }
        if let Some((node, where_)) = node {
            // An older link names a node: a place in this document, or another
            // document by the id it shares with its first node.
            if self.owns(ws) && ws.read(node).is_ok() {
                if let Some(leaf) = self.shown_mut() {
                    leaf.reveal_centered(node);
                }
            } else {
                self.follow_link(DocumentId::from_uuid(node.as_uuid()), None, where_);
            }
        }
        any
    }

    pub fn take_task_activity(&mut self) -> Vec<koru_editor::tasks::TaskActivity> {
        self.shown_mut()
            .map(|leaf| Editing::body_mut(leaf).take_task_activity())
            .unwrap_or_default()
    }

    pub fn content_bursts(&mut self, ws: &WorkspaceDoc) -> Vec<EntityRef> {
        let owns = self.owns(ws);
        let edits = self
            .shown_mut()
            .map(|leaf| Editing::body_mut(leaf).take_task_text_edits())
            .unwrap_or_default();
        let Self {
            slot, task_caret, ..
        } = self;
        task_caret.dispatched(edits, || {
            let leaf = slot.as_ref().filter(|_| owns)?.leaf()?;
            Editing::body(leaf).caret_task(ws)
        })
    }

    // ------------------------------------------------- what the window is told

    /// The workspace's listing changed. Whether something on screen did.
    pub fn set_listing(&mut self, entries: &[ExploreEntry], trashed: &[ExploreEntry]) -> bool {
        self.kinds = entries
            .iter()
            .map(|entry| (entry.id, entry.kind.clone()))
            .collect();
        self.trashed = trashed.iter().map(|entry| entry.id).collect();
        self.trashed_keys = trashed.iter().map(|entry| entry.id.to_storage()).collect();
        let every = || entries.iter().chain(trashed);
        self.live = every().map(|entry| entry.id.to_storage()).collect();
        self.titles = every()
            .map(|entry| (entry.id.to_storage(), entry.title.clone()))
            .collect();
        self.folders = Arc::new(
            entries
                .iter()
                .filter(|entry| entry.kind == KIND_FOLDER)
                .map(|entry| (entry.id.to_storage(), FolderTint::of(None)))
                .collect(),
        );
        let mut changed = false;
        let titles: Vec<String> = self
            .tabs
            .iter()
            .map(|tab| self.title(tab.document))
            .collect();
        for (tab, title) in self.tabs.iter_mut().zip(titles) {
            if tab.title != title {
                tab.title = title;
                tab.width = None;
                changed = true;
            }
        }
        let (titles, gone, live) = (&self.titles, &self.trashed_keys, &self.live);
        let folders = &self.folders;
        if let Some(slot) = &mut self.slot {
            for leaf in slot
                .leaf
                .iter_mut()
                .chain(slot.inactive.iter_mut().map(|(_, leaf)| leaf))
            {
                changed |= leaf.set_entity_titles(titles, gone, live);
                changed |= leaf.set_entity_folders(folders);
            }
        }
        changed
    }

    pub fn set_tags(&mut self, tags: &[TagEntry]) -> bool {
        self.tags = tags.to_vec();
        self.every(|leaf| View::set_tag_table(leaf, tags))
    }

    pub fn set_lists(&mut self, lists: &[ListNode]) -> bool {
        self.lists = lists.to_vec();
        self.every(|leaf| View::set_list_table(leaf, lists))
    }

    pub fn set_offline(&mut self, offline: bool) {
        self.offline = offline;
        self.every(|leaf| {
            leaf.set_images_offline(offline);
            false
        });
    }

    pub fn set_mods(&mut self, mods: winit::keyboard::ModifiersState) {
        if let Some(leaf) = self.shown_mut() {
            View::set_mods(leaf, mods);
        }
    }

    pub fn size_image(&mut self, ticket: koru_workspace_host::ImageTicket, sizes: &[(u32, u32)]) {
        self.every(|leaf| {
            View::size_image_import(leaf, ticket, sizes);
            false
        });
    }

    pub fn end_image(&mut self, ticket: koru_workspace_host::ImageTicket) -> bool {
        self.every(|leaf| View::end_image_import(leaf, ticket))
    }

    pub fn set_picture_text(&mut self, hash: &str, text: Option<&str>) -> bool {
        self.every(|leaf| View::set_picture_text(leaf, hash, text))
    }

    pub fn set_window_focused(&mut self, focused: bool) {
        self.window_focused = focused;
    }

    pub fn is_back(&mut self, document: DocumentId) {
        if self.document() == Some(document) {
            self.paused = false;
        }
    }

    pub fn adopt(&mut self, ws: &WorkspaceDoc) {
        if let Some(slot) = &mut self.slot {
            slot.defer_pending(ws);
            slot.catch_up(ws);
        }
    }

    /// Note what changed and leave it: nothing of this is on screen.
    pub fn defer(&mut self, ws: &WorkspaceDoc) {
        if let Some(slot) = &mut self.slot {
            slot.defer_pending(ws);
        }
    }

    /// Whether a tab, or something in the page, is held and follows the
    /// pointer.
    pub fn is_dragging(&self) -> bool {
        self.held.is_some()
            || self.shown().is_some_and(|leaf| {
                let view = leaf.view();
                view.dragging
                    || view.drag_row.is_some()
                    || view.drag_field
                    || view.scroll_drag.is_some()
                    || view.image_resize.is_some()
            })
    }

    /// The document on screen was replaced by another version of itself.
    pub fn reseat(&mut self, ws: &WorkspaceDoc) {
        if !self.owns(ws) {
            return;
        }
        let (w, h) = (self.editor.w, self.editor.h);
        if let Some(slot) = &mut self.slot {
            slot.reseat(ws);
            slot.settle(ws, w, h);
        }
        self.dress(ws);
    }

    pub fn invalidate(&mut self) {
        for tab in self.tabs.iter_mut() {
            tab.width = None;
        }
        if let Some(slot) = &mut self.slot {
            slot.invalidate();
        }
    }

    // ------------------------------------------------------------------- time

    fn awake(&self) -> Option<&Leaf> {
        self.shown()
            .filter(|_| self.window_focused && !self.paused && self.editor.w > 0.0)
    }

    pub fn clock(&self) -> Option<(Instant, &'static str)> {
        let toast = self
            .toast
            .as_ref()
            .map(|_| (Instant::now() + Duration::from_millis(250), "frond:toast"));
        let editor = self.awake().and_then(View::maintenance_clock);
        toast.into_iter().chain(editor).min_by_key(|(at, _)| *at)
    }

    pub fn animating(&self) -> bool {
        self.awake().is_some_and(View::animating)
    }

    pub fn maintain(&mut self, ws: &mut WorkspaceDoc, now: Instant) -> bool {
        self.paused = self.document().is_some() && !self.owns(ws);
        let expired = self
            .toast
            .as_ref()
            .is_some_and(|toast| toast.alpha(now).is_none());
        if expired {
            self.toast = None;
        }
        let mut changed = expired;
        if self.awake().is_some()
            && let Some(leaf) = self.shown_mut()
        {
            changed |= View::maintain(leaf, ws, now);
        }
        changed | self.drain(ws)
    }

    // ---------------------------------------------------------------- drawing

    pub fn press_toast(&mut self, engine: &mut TextEngine, over: Rect, x: f32, y: f32) -> bool {
        let Some(toast) = &mut self.toast else {
            return false;
        };
        match toast.mouse_down(engine, over, over.y + over.h, x, y) {
            Outcome::Miss => false,
            Outcome::Action | Outcome::Secondary | Outcome::Dismiss => {
                self.toast = None;
                true
            }
        }
    }

    pub fn draw_toast(&self, scene: &mut Scene, root: Affine, engine: &mut TextEngine, over: Rect) {
        let now = Instant::now();
        if let Some(toast) = &self.toast
            && let Some(alpha) = toast.alpha(now)
        {
            toast.draw(scene, root, engine, over, over.y + over.h, alpha, now);
        }
    }

    pub fn draw_strip(&self, scene: &mut Scene, root: Affine, engine: &mut TextEngine) {
        let (x, y) = self.pointer;
        let widths = self.widths();
        let lane = tabs::without_new_tab(self.strip);
        let on = self.on_strip(x, y);
        let (carried, slide) = match &self.held {
            Some(Held::Tab {
                document,
                grab,
                x,
                carried: true,
                ..
            }) => match self.position(*document) {
                Some(at) => {
                    let slot = self.tab_rects()[at].body;
                    (Some(at), tabs::carry_x(lane, slot.w, x - grab) - slot.x)
                }
                None => (None, 0.0),
            },
            _ => (None, 0.0),
        };
        let drawn: Vec<tabs::Tab<'_>> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(i, tab)| tabs::Tab {
                label: &tab.title,
                icon: Some(tabs::TabIcon::Glyph(icons::DOCUMENT)),
                closable: true,
                slide: if carried == Some(i) { slide } else { 0.0 },
                dragging: carried == Some(i),
                gap_after: 0.0,
                status: None,
            })
            .collect();
        tabs::draw_without_new_tab(
            scene,
            root,
            engine,
            self.strip,
            &drawn,
            &widths,
            self.scroll_x,
            self.tabs.active(),
            match on {
                Some(OnStrip::Tab(at) | OnStrip::Close(at)) => Some(at),
                _ => None,
            },
            match on {
                Some(OnStrip::Close(at)) => Some(at),
                _ => None,
            },
            on.is_some() || matches!(self.held, Some(Held::Thumb)),
            on == Some(OnStrip::Thumb) || matches!(self.held, Some(Held::Thumb)),
        );
    }

    pub fn draw_editor(
        &mut self,
        scene: &mut Scene,
        root: Affine,
        workspace: &Workspace,
        images: &ImageCache,
        caret_on: bool,
        pointer: (f32, f32),
    ) {
        let r = self.editor;
        let pointer = self.local(pointer.0, pointer.1);
        let Some(leaf) = self.shown_mut() else {
            return;
        };
        scene.push_clip_layer(
            vello::peniko::Fill::NonZero,
            root,
            &scene::rect(r.x, r.y, r.w, r.h),
        );
        View::draw(
            leaf,
            scene,
            workspace,
            images,
            root * Affine::translate((f64::from(r.x), f64::from(r.y))),
            caret_on,
            pointer,
        );
        scene.pop_layer();
    }

    /// The words in the editor, for a screen reader: the editor publishes no
    /// nodes of its own outside Classic Koru's window.
    pub fn words(&self) -> String {
        let Some(leaf) = self.shown() else {
            return String::new();
        };
        let rows = &Editing::body(leaf).rows;
        let words: Vec<&str> = rows.iter().map(|row| row.text.as_str()).collect();
        words.join("\n")
    }

    pub fn shown_title(&self) -> Option<String> {
        self.document().map(|document| self.title(document))
    }
}

fn task_is_gone(
    doc: &WorkspaceDoc,
    workspace: WorkspaceId,
    document: DocumentId,
    node: NodeId,
) -> bool {
    use koru_core::tasks::refs::{TaskRefResolution, resolve_task_ref};
    let task = EntityRef::task(workspace, document, node);
    resolve_task_ref(doc, &task) == TaskRefResolution::NotFound
}

/// The two lines an editor with nothing in it shows.
pub(super) fn nothing_open(lang: Lang) -> (&'static str, &'static str) {
    (
        t(lang, Key::FrondNothingOpen),
        t(lang, Key::FrondNothingOpenBody),
    )
}
