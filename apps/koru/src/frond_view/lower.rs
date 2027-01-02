// SPDX-License-Identifier: MPL-2.0

//! A Frond's tree, as Koru's own elements.
//!
//! A Frond names what things are; every color, size and font is decided here.
//! **A list costs what is on screen**: only the rows in view, and a few either
//! side, become elements, however many the Frond sent.

use std::collections::{HashMap, HashSet};

use koru_draw::geometry::Rect;
use koru_draw::text::TextEngine;
use koru_draw::theme::{self, Ink, Line, Space, Surface, roles};
use koru_draw::{el, icons};
use koru_frond_runtime::tree::{
    AlignTo, Badge, Button, ButtonKind, Density, Fill, FrondTree, Gap, HostSlot, IconName,
    IconSize, Input, Node, Scroll, SlotName, Split, Stack, TabStrip, Text, TextInk, TextRole, Tone,
    VirtualList, VirtualRow,
};
use koru_ui::button::{ActionButton, ActionStyle, Lead};
use koru_ui::empty_state::{EmptyStateKeys, SidebarEmptyState};
use koru_ui::label_chip::{self, LabelChip};
use koru_ui::selectable_list::SelectableList;
use vello::Scene;
use vello::kurbo::Affine;

/// Boxes painted by the window rather than by a color role: no role reads
/// these two palette fields.
pub(super) const PANEL: &str = "Frond panel";
pub(super) const CHOSEN: &str = "Frond chosen";
/// Where the window draws its own parts.
pub(super) const TABS: &str = "Frond tabs";
pub(super) const EDITOR: &str = "Frond editor";
pub(super) const TASKS: &str = "Frond tasks";
pub(super) const INPUT: &str = "Frond input";

/// Rows built past each edge of the view, so a small scroll shows no gap.
const OVERSCAN: usize = 4;
const COMPACT_ROW: f32 = 28.0;
const COMFORTABLE_ROW: f32 = 44.0;
const INDENT: f32 = 16.0;
/// Deeper rows stop moving in, so a name always has room.
const DEEPEST_INDENT: u16 = 10;
/// The arrow's own lane, kept by rows without one so names line up.
const ARROW_LANE: theme::Metric = theme::Metric::new("Frond row arrow", 20.0);
const TABS_H: theme::Metric = theme::Metric::new("CAPTION_H", theme::CAPTION_H);
const INPUT_H: theme::Metric = theme::Metric::new("Frond input", ActionButton::H);
/// The narrowest a field is, where nothing stretches it.
const INPUT_MIN: theme::Metric = theme::Metric::new("Frond input width", 120.0);

static ROW_STATES: el::StateRecipe = el::StateRecipe {
    name: "frond row",
    base: el::Look::NONE,
    selected: el::Look::NONE,
    hover: el::Look::bg(Surface::Hover),
    pressed: el::Look::bg(Surface::Hover),
    selected_hover: el::Look::NONE,
    selected_pressed: el::Look::NONE,
    disabled: el::Look::NONE,
    focus: Some(el::Ring::Line(Line::Focus)),
};

static PANEL_STATES: el::StateRecipe = el::StateRecipe {
    name: "frond scroll",
    base: el::Look::NONE,
    selected: el::Look::NONE,
    hover: el::Look::NONE,
    pressed: el::Look::NONE,
    selected_hover: el::Look::NONE,
    selected_pressed: el::Look::NONE,
    disabled: el::Look::NONE,
    focus: Some(el::Ring::Line(Line::Focus)),
};

/// What a key on screen stands for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Button(String),
    List(String),
    Row { list: String, index: usize },
    Arrow { list: String, index: usize },
    Scroll(String),
    Input(String),
    Tabs,
    Editor,
    Tasks,
}

/// A key for something a Frond named. Its ids are its own strings.
pub(super) fn key(part: &'static str, ids: &[&str]) -> el::Key {
    let mut hash = blake3::Hasher::new();
    for id in ids {
        // The length keeps ("ab", "c") from being ("a", "bc").
        hash.update(&(id.len() as u64).to_le_bytes());
        hash.update(id.as_bytes());
    }
    let mut id = [0; 16];
    id.copy_from_slice(&hash.finalize().as_bytes()[..16]);
    el::Key::model(u128::from_le_bytes(id), part)
}

pub(super) fn row_key(list: &str, row: &str) -> el::Key {
    key("row", &[list, row])
}

/// What the window keeps about one list: where it is scrolled and where the
/// keyboard stands in it. Neither is the Frond's.
pub(super) struct ListState {
    pub list: SelectableList,
    /// The row the keyboard is on, by id: the rows may move under it.
    at: Option<String>,
    pub viewport_h: f32,
}

/// How far a panel is scrolled, and how far it can be.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub(super) struct PanelState {
    pub offset: f32,
    pub most: f32,
}

#[derive(Default)]
pub(super) struct Lists {
    lists: HashMap<String, ListState>,
    panels: HashMap<String, PanelState>,
}

/// Every list in a tree.
fn lists_of(tree: &FrondTree) -> impl Iterator<Item = &VirtualList> {
    tree.nodes().filter_map(|node| match node {
        Node::VirtualList(list) => Some(list),
        _ => None,
    })
}

fn panels_of(tree: &FrondTree) -> impl Iterator<Item = &Scroll> {
    tree.nodes().filter_map(|node| match node {
        Node::Scroll(scroll) => Some(scroll),
        _ => None,
    })
}

pub(super) fn find_list<'a>(tree: &'a FrondTree, id: &str) -> Option<&'a VirtualList> {
    lists_of(tree).find(|list| list.id == id)
}

fn row_height(list: &VirtualList) -> f32 {
    match list.density.unwrap_or(Density::Compact) {
        Density::Compact => COMPACT_ROW,
        Density::Comfortable => COMFORTABLE_ROW,
    }
}

impl Lists {
    /// Follow a new tree: lists it still has keep their place, lists it lost
    /// are forgotten. `viewport_h` is the most a list not yet drawn can show.
    pub fn follow(&mut self, tree: &FrondTree, viewport_h: f32) {
        let ids: HashSet<&str> = lists_of(tree).map(|list| list.id.as_str()).collect();
        self.lists.retain(|id, _| ids.contains(id.as_str()));
        let ids: HashSet<&str> = panels_of(tree).map(|panel| panel.id.as_str()).collect();
        self.panels.retain(|id, _| ids.contains(id.as_str()));
        for list in lists_of(tree) {
            let state = self
                .lists
                .entry(list.id.clone())
                .or_insert_with(|| ListState {
                    list: SelectableList::new(row_height(list)),
                    at: None,
                    viewport_h,
                });
            state.list.row_height = row_height(list);
            let place = |id: &str| list.items.iter().position(|row| row.id == id);
            state.list.selected = state
                .at
                .as_deref()
                .and_then(place)
                .or_else(|| list.items.iter().position(|row| row.selected))
                .unwrap_or(state.list.selected)
                .min(list.items.len().saturating_sub(1));
            state.list.clamp_scroll(list.items.len(), state.viewport_h);
        }
    }

    pub fn get(&self, id: &str) -> Option<&ListState> {
        self.lists.get(id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut ListState> {
        self.lists.get_mut(id)
    }

    pub fn panel(&self, id: &str) -> PanelState {
        self.panels.get(id).copied().unwrap_or_default()
    }

    /// Scroll a panel to `offset`, or as near as it goes. Whether it moved.
    pub fn scroll_panel(&mut self, id: &str, offset: f32) -> bool {
        let Some(panel) = self.panels.get_mut(id) else {
            return false;
        };
        let offset = offset.clamp(0.0, panel.most);
        std::mem::replace(&mut panel.offset, offset) != offset
    }

    /// Put the keyboard on a row, and bring it into view.
    pub fn stand_on(&mut self, list: &VirtualList, index: usize) {
        if let Some(state) = self.lists.get_mut(&list.id)
            && let Some(row) = list.items.get(index)
        {
            state.list.selected = index;
            state.at = Some(row.id.clone());
            let viewport_h = state.viewport_h;
            state.list.ensure_visible(list.items.len(), viewport_h);
        }
    }

    /// Take the heights a frame gave the lists. `true` when one differed, so
    /// the rows built for it may be too few.
    pub fn measure(&mut self, frame: &el::Frame, tree: &FrondTree) -> bool {
        let mut changed = false;
        for scroll in panels_of(tree) {
            let Some(node) = frame.node(key("scroll", &[&scroll.id])) else {
                continue;
            };
            let (content, offset) = node.scroll.unwrap_or_default();
            let most = (content - node.viewport.unwrap_or(node.rect).h).max(0.0);
            let now = PanelState { offset, most };
            let was = self.panels.insert(scroll.id.clone(), now);
            changed |= was.is_none_or(|was| (was.most > 0.0) != (most > 0.0));
        }
        for list in lists_of(tree) {
            let Some(state) = self.lists.get_mut(&list.id) else {
                continue;
            };
            let Some(node) = frame.node(key("list", &[&list.id])) else {
                continue;
            };
            let height = node.viewport.unwrap_or(node.rect).h;
            if (height - state.viewport_h).abs() > 0.5 {
                state.viewport_h = height;
                state.list.clamp_scroll(list.items.len(), height);
                changed = true;
            }
        }
        changed
    }
}

/// A tree of elements, and what its keys mean.
pub(super) struct Lowered {
    /// What the Frond put in the caption, if anything.
    pub caption: Option<el::El>,
    pub el: el::El,
    pub targets: HashMap<el::Key, Target>,
    /// Where Tab stops, in reading order. A list is one stop.
    pub stops: Vec<el::Key>,
    /// Each part's place when it is read out. The elements are in the order
    /// they stand in from the left, which is not that in Arabic.
    pub reading: HashMap<el::Key, usize>,
}

/// What Koru's own parts say when they have nothing to show.
#[derive(Copy, Clone, Default)]
pub(super) struct Vacant<'a> {
    /// The editor's two lines, when no document is open in it.
    pub editor: Option<(&'a str, &'a str)>,
    /// Why there is no task list.
    pub tasks: Option<&'a str>,
}

pub(super) fn lower(
    tree: &FrondTree,
    lists: &Lists,
    engine: &mut TextEngine,
    width: f32,
    vacant: Vacant<'_>,
    rtl: bool,
) -> Lowered {
    let mut lowering = Lowering {
        lists,
        engine,
        width,
        vacant,
        targets: HashMap::new(),
        stops: Vec::new(),
        words: 0,
        in_row: false,
        rtl,
        reading: HashMap::new(),
    };
    let caption = tree.caption.as_ref().map(|node| lowering.node(node).fill());
    let el = lowering.node(&tree.root).fill();
    Lowered {
        caption,
        el,
        targets: lowering.targets,
        stops: lowering.stops,
        reading: lowering.reading,
    }
}

struct Lowering<'a> {
    lists: &'a Lists,
    engine: &'a mut TextEngine,
    width: f32,
    vacant: Vacant<'a>,
    targets: HashMap<el::Key, Target>,
    stops: Vec<el::Key>,
    /// The node being made is one of a row's, side by side with others.
    in_row: bool,
    rtl: bool,
    reading: HashMap<el::Key, usize>,
    /// Texts so far: they carry no id, so each is known by its place.
    words: usize,
}

fn space(gap: Gap) -> Space {
    match gap {
        Gap::None => Space::S0,
        Gap::Small => Space::S1,
        Gap::Medium => Space::S2,
        Gap::Large => Space::S4,
        Gap::ExtraLarge => Space::S6,
    }
}

fn ink(ink: TextInk) -> Ink {
    match ink {
        TextInk::Primary => Ink::Primary,
        TextInk::Secondary => Ink::Secondary,
        TextInk::Hint => Ink::Hint,
        TextInk::Accent => Ink::Accent,
        TextInk::Notice => Ink::Notice,
    }
}

pub(crate) fn glyph(icon: IconName) -> char {
    match icon {
        IconName::Page => icons::DOCUMENT,
        // One folder mark for both: Koru's font has no open one, and its
        // own lists do not change the mark either.
        IconName::Folder | IconName::FolderOpen => icons::FOLDER,
        IconName::Task => icons::CHECK_SQUARE,
        IconName::Search => icons::SEARCH,
        IconName::Calendar => icons::DATE,
        IconName::Clock => icons::CLOCK,
        IconName::Star => icons::STAR,
        IconName::Tag => icons::TAG,
        IconName::Plus => icons::PLUS,
        IconName::Check => icons::CHECK,
        IconName::Close => icons::WINDOW_CLOSE,
        IconName::Info => icons::QUESTION,
        IconName::Warning => icons::WARNING,
    }
}

/// **The one place a Frond is mirrored.** Koru's elements are laid out left to
/// right, and the corners of a box are the only thing in them that says "start"
/// (`koru-draw/src/el/frame.rs`, `corners`, and `el.rs`, `pad_x`). So for a
/// language read from the right, what stands side by side is put in the other
/// way round here, and what a column holds against its start is held against
/// its end. When `el` learns to do this itself, this goes: both would turn a
/// Frond back to front.
///
/// The parts of Koru in a Frond, its editor, tasks, tabs and window caption, are as
/// they are in Classic Koru, which does not mirror them.
impl Lowering<'_> {
    /// `parts` side by side in reading order, each with whether it takes the
    /// room that is left.
    fn across(&self, el: el::El, mut parts: Vec<(el::El, bool)>) -> el::El {
        if self.rtl {
            // With nothing to fill it, a row starts at the far side.
            if !parts.iter().any(|(_, fills)| *fills) {
                parts.push((el::spacer(), true));
            }
            parts.reverse();
        }
        el.children(parts.into_iter().map(|(part, _)| part))
    }

    /// Words, held against the side they are read from however wide their box
    /// is.
    fn words(&self, words: el::El) -> el::El {
        if self.rtl {
            words.words_at_end()
        } else {
            words
        }
    }

    /// Hold what a column has, against the side reading starts from.
    fn held(&self, el: el::El, align: AlignTo, row: bool) -> el::El {
        match align {
            AlignTo::Center => el.items_center(),
            AlignTo::Stretch => el.items_stretch(),
            AlignTo::Start if self.rtl && !row => el.items_end(),
            AlignTo::End if self.rtl && !row => el.items_start(),
            AlignTo::Start => el.items_start(),
            AlignTo::End => el.items_end(),
        }
    }
}

/// Whether a node in a row takes the room that is left in it.
fn fills(node: &Node) -> bool {
    match node {
        Node::Column(stack) | Node::Row(stack) | Node::Box(stack) => stack.grow,
        Node::Text(text) => text.grow,
        Node::Spacer(_)
        | Node::Input(_)
        | Node::VirtualList(_)
        | Node::Scroll(_)
        | Node::TabStrip(_)
        | Node::HostSlot(_) => true,
        Node::Divider(_) | Node::Icon(_) | Node::Badge(_) | Node::Button(_) | Node::Split(_) => {
            false
        }
    }
}

impl Lowering<'_> {
    /// `at` comes next when the window is read out.
    fn read(&mut self, at: el::Key) -> el::Key {
        let next = self.reading.len();
        self.reading.entry(at).or_insert(next);
        at
    }

    fn node(&mut self, node: &Node) -> el::El {
        match node {
            Node::Column(stack) => self.stack(el::col("Frond column"), stack, false),
            Node::Row(stack) => self.stack(el::row("Frond row stack"), stack, true),
            Node::Box(stack) => self.stack(el::col("Frond box"), stack, false),
            Node::Spacer(_) => el::spacer(),
            Node::Divider(_) => el::divider(Line::Divider),
            Node::Text(text) => self.text(text),
            Node::Icon(icon) => el::icon(
                glyph(icon.icon),
                match icon.size.unwrap_or(IconSize::Medium) {
                    IconSize::Small => theme::IconSize::S,
                    IconSize::Medium => theme::IconSize::M,
                    IconSize::Large => theme::IconSize::L,
                },
            )
            .decorative()
            .ink(ink(icon.ink.unwrap_or(TextInk::Secondary))),
            Node::Badge(badge) => self.badge(badge),
            Node::Button(button) => self.button(button),
            Node::Input(input) => self.input(input),
            Node::VirtualList(list) => self.list(list),
            Node::Split(split) => self.split(split),
            Node::Scroll(scroll) => self.scroll(scroll),
            Node::TabStrip(strip) => self.tabs(strip),
            Node::HostSlot(slot) => match slot.slot {
                SlotName::DocumentEditor => self.editor(slot),
                SlotName::TasksView => self.tasks(slot),
            },
        }
    }

    fn stack(&mut self, mut el: el::El, stack: &Stack, row: bool) -> el::El {
        el = el.gap(space(stack.gap.unwrap_or(Gap::None)));
        el = el.pad(space(stack.pad.unwrap_or(Gap::None)));
        if let Some(align) = stack.align {
            el = self.held(el, align, row);
        }
        el = match stack.fill {
            None => el,
            Some(Fill::Ground) => el.bg(Surface::Ground),
            Some(Fill::Panel) => el.named(PANEL),
            Some(Fill::Raised) => el.bg(Surface::Raised),
        };
        if let Some(width) = stack.width {
            el = el.w(el::Length::Runtime(width, "frond width"));
        }
        if let Some(height) = stack.height {
            el = el.h(el::Length::Runtime(height, "frond height"));
        }
        if stack.grow {
            el = el.fill();
        }
        let mut children = Vec::with_capacity(stack.children.len() + 1);
        for child in &stack.children {
            self.in_row = row;
            children.push((self.node(child), fills(child)));
        }
        if row {
            self.across(el, children)
        } else {
            el.children(children.into_iter().map(|(child, _)| child))
        }
    }

    fn split(&mut self, split: &Split) -> el::El {
        // Under other parts in a column, the panes take the height that is
        // left: panes as tall as what happens to be in them are no panes.
        let in_row = self.in_row;
        let mut sides = Vec::with_capacity(3);
        for (index, child) in split.children.iter().enumerate() {
            self.in_row = false;
            let side = el::col("Frond split side")
                .items_stretch()
                .child(self.node(child).fill());
            let side = match (index, split.width, split.ratio) {
                (0, Some(width), _) => side.w(el::Length::Runtime(width, "frond width")),
                (_, Some(_), _) | (_, _, None) => side.fill(),
                (0, None, Some(ratio)) => side.fill_weight(ratio),
                (_, None, Some(ratio)) => side.fill_weight(1.0 - ratio),
            };
            sides.push((side, true));
            if index == 0 && split.divider {
                sides.push((el::divider(Line::Divider), false));
            }
        }
        let panes = el::row("Frond split").items_stretch();
        let panes = if in_row { panes } else { panes.fill() };
        self.across(panes, sides)
    }

    fn scroll(&mut self, scroll: &Scroll) -> el::El {
        let at = self.read(key("scroll", &[&scroll.id]));
        let state = self.lists.panel(&scroll.id);
        self.targets.insert(at, Target::Scroll(scroll.id.clone()));
        let mut el = el::scroll_y("Frond scroll")
            .fill()
            .id(at)
            .offset(state.offset)
            .scrollbar()
            .states(&PANEL_STATES)
            .semantics(el::Role::Group)
            .name_text(scroll.label.clone().unwrap_or_default());
        // One that does not scroll is not somewhere to stop.
        if state.most > 0.0 {
            self.stops.push(at);
            el = el.focusable().action(el::Action::Focus);
        }
        let mut inside = el::col("Frond scrolled")
            .items_stretch()
            .gap(space(scroll.gap.unwrap_or(Gap::None)))
            .pad(space(scroll.pad.unwrap_or(Gap::None)));
        for child in &scroll.children {
            self.in_row = false;
            let child = self.node(child);
            inside = inside.child(child);
        }
        el.child(inside)
    }

    fn tabs(&mut self, strip: &TabStrip) -> el::El {
        let at = self.read(key("tabs", &[&strip.id]));
        self.targets.insert(at, Target::Tabs);
        let el = el::row(TABS)
            .h(TABS_H)
            .id(at)
            .semantics(el::Role::Group)
            .name(koru_i18n::Key::A11yTabs);
        if self.in_row { el.fill() } else { el }
    }

    fn editor(&mut self, slot: &HostSlot) -> el::El {
        let at = self.read(key("editor", &[&slot.id]));
        self.targets.insert(at, Target::Editor);
        let el = el::col(EDITOR)
            .fill()
            .id(at)
            .semantics(el::Role::Group)
            .name_text("");
        match self.vacant.editor {
            None => el,
            Some((title, body)) => {
                let at = key("nothing-open", &[&slot.id]);
                el.child(self.nothing(icons::DOCUMENT, title, body, at))
            }
        }
    }

    fn tasks(&mut self, slot: &HostSlot) -> el::El {
        let at = self.read(key("tasks", &[&slot.id]));
        self.targets.insert(at, Target::Tasks);
        let el = el::col(TASKS)
            .fill()
            .id(at)
            .semantics(el::Role::Group)
            .name(koru_i18n::Key::A11yTasksHeading);
        match self.vacant.tasks {
            None => el,
            Some(why) => {
                let at = key("no-tasks", &[&slot.id]);
                el.child(self.nothing(icons::CHECK_SQUARE, why, "", at))
            }
        }
    }

    fn nothing(&mut self, icon: char, title: &str, body: &str, container: el::Key) -> el::El {
        SidebarEmptyState::new(icon, title, body).el(
            self.engine,
            self.width,
            EmptyStateKeys {
                container,
                action: None,
            },
            None,
            false,
        )
    }

    /// The window draws the field and its words here.
    fn input(&mut self, input: &Input) -> el::El {
        let at = self.read(key("input", &[&input.id]));
        self.targets.insert(at, Target::Input(input.id.clone()));
        self.stops.push(at);
        let el = el::row(INPUT)
            .h(INPUT_H)
            .min_w(INPUT_MIN)
            .id(at)
            .hit()
            .focusable()
            .action(el::Action::Click)
            .action(el::Action::Focus)
            .semantics(el::Role::TextInput)
            .name_text(input.placeholder.clone().unwrap_or_default());
        if self.in_row { el.fill() } else { el }
    }

    fn text(&mut self, text: &Text) -> el::El {
        let role = text.role.unwrap_or(TextRole::Body);
        let mut el = el::text(text.text.clone())
            .role(match role {
                TextRole::Title => roles::PAGE_TITLE,
                TextRole::Heading => roles::PANE_TITLE,
                TextRole::Body => roles::UI,
                TextRole::Label => roles::ROW,
                TextRole::Meta => roles::META,
            })
            .ink(ink(text.ink.unwrap_or(TextInk::Primary)));
        el = if text.wrap { el.wrap() } else { el.truncate() };
        self.words += 1;
        let at = self.read(key("text", &[&self.words.to_string()]));
        el = el
            .id(at)
            .semantics(match role {
                TextRole::Title | TextRole::Heading => el::Role::Heading,
                TextRole::Body | TextRole::Label | TextRole::Meta => el::Role::Group,
            })
            .name_text(text.text.clone());
        let el = self.words(el);
        if text.grow { el.fill() } else { el }
    }

    fn badge(&mut self, badge: &Badge) -> el::El {
        self.words += 1;
        let at = self.read(key("text", &[&self.words.to_string()]));
        chip(
            self.engine,
            &badge.label,
            badge.tone.unwrap_or(Tone::Neutral),
        )
        .semantic()
        .id(at)
        .semantics(el::Role::Group)
        .name_text(badge.label.clone())
    }

    fn button(&mut self, button: &Button) -> el::El {
        let at = self.read(key("button", &[&button.id]));
        self.targets.insert(at, Target::Button(button.id.clone()));
        if !button.disabled {
            self.stops.push(at);
        }
        let el = press_button(
            self.engine,
            at,
            &button.label,
            match button.kind.unwrap_or(ButtonKind::Secondary) {
                ButtonKind::Primary => ActionStyle::Primary,
                ButtonKind::Secondary => ActionStyle::Secondary,
                ButtonKind::Ghost => ActionStyle::Ghost,
            },
            button.icon.map(glyph),
        )
        .disabled(button.disabled);
        if button.selected {
            el::row(CHOSEN).child(el.selected(true))
        } else {
            el
        }
    }

    fn list(&mut self, list: &VirtualList) -> el::El {
        let at = self.read(key("list", &[&list.id]));
        if list.items.is_empty() {
            return self.empty(list, at);
        }
        let Some(state) = self.lists.get(&list.id) else {
            return el::col("Frond list").fill();
        };
        self.targets.insert(at, Target::List(list.id.clone()));
        self.stops.push(at);
        let count = list.items.len();
        let band = state.list.visible_band(count, state.viewport_h, OVERSCAN);
        let gap = |name, height| el::row(name).h(el::Length::Runtime(height, "rows not in view"));
        let mut rows = el::col("Frond list rows").child(gap("Rows above", band.space_above));
        for index in band.rows.clone() {
            let row = self.row(list, index);
            rows = rows.child(row);
        }
        el::scroll_y("Frond list")
            .fill()
            .id(at)
            .offset(state.list.scroll)
            .scrollbar()
            .semantics(el::Role::List)
            .name_text(list.label.clone().unwrap_or_default())
            .child(rows.child(gap("Rows below", band.space_below)))
    }

    fn empty(&mut self, list: &VirtualList, at: el::Key) -> el::El {
        let title = list.empty_title.as_deref().unwrap_or_default();
        let body = list.empty_body.as_deref().unwrap_or_default();
        let el = el::col("Frond list").fill();
        if title.is_empty() && body.is_empty() {
            return el;
        }
        el.child(self.nothing(icons::DOCUMENT, title, body, at))
    }

    fn row(&mut self, list: &VirtualList, index: usize) -> el::El {
        let row: &VirtualRow = &list.items[index];
        let at = self.read(row_key(&list.id, &row.id));
        self.targets.insert(
            at,
            Target::Row {
                list: list.id.clone(),
                index,
            },
        );
        let depth = f32::from(row.depth.min(DEEPEST_INDENT));
        let el = el::row(if row.selected {
            CHOSEN
        } else {
            "Frond list row"
        })
        .h(el::Length::Runtime(row_height(list), "list density"))
        .pad_x(Space::S2)
        .gap(Space::S1_5)
        .items_center()
        .radius(theme::Radius::M)
        .states(&ROW_STATES)
        .id(at)
        .hit()
        .focusable()
        .action(el::Action::Click)
        .action(el::Action::Focus)
        .selected(row.selected)
        .semantics(el::Role::ListItem)
        .name_text(match &row.secondary {
            Some(more) => format!("{}, {more}", row.label),
            None => row.label.clone(),
        });
        let mut parts = Vec::with_capacity(6);
        if row.depth > 0 {
            let indent = el::Length::Runtime(depth * INDENT, "row depth");
            parts.push((el::row("Row indent").w(indent), false));
        }
        let mut lane = el::row("Row arrow").w(ARROW_LANE).items_center();
        if row.has_children {
            let arrow = self.read(key("arrow", &[&list.id, &row.id]));
            self.targets.insert(
                arrow,
                Target::Arrow {
                    list: list.id.clone(),
                    index,
                },
            );
            lane = lane
                .h(el::Length::Runtime(row_height(list), "list density"))
                .id(arrow)
                .hit()
                .action(el::Action::Click)
                .semantics(el::Role::Button)
                .name(if row.expanded {
                    koru_i18n::Key::FrondCollapse
                } else {
                    koru_i18n::Key::FrondExpand
                })
                .child(
                    el::icon(
                        if row.expanded {
                            icons::CARET_DOWN
                        } else if self.rtl {
                            icons::CARET_LEFT
                        } else {
                            icons::CARET_RIGHT
                        },
                        theme::IconSize::XS,
                    )
                    .decorative()
                    .ink(Ink::Secondary),
                );
        }
        parts.push((lane, false));
        if let Some(icon) = row.icon {
            let icon = el::icon(glyph(icon), theme::IconSize::S)
                .decorative()
                .ink(Ink::Secondary);
            parts.push((icon, false));
        }
        let label = el::text(row.label.clone())
            .role(roles::ROW)
            .ink(Ink::Primary)
            .truncate();
        let label = self.words(label);
        match (&row.secondary, list.density.unwrap_or(Density::Compact)) {
            (None, _) => parts.push((label.fill(), true)),
            (Some(more), density) => {
                let more = el::text(more.clone())
                    .role(roles::META)
                    .ink(Ink::Hint)
                    .truncate();
                match density {
                    Density::Compact => {
                        parts.push((label.fill(), true));
                        parts.push((more, false));
                    }
                    Density::Comfortable => {
                        let both = el::col("Row words").fill().child(label);
                        parts.push((both.child(self.words(more)), true));
                    }
                }
            }
        }
        if let Some(badge) = &row.badge {
            let badge = chip(self.engine, badge, Tone::Neutral).decorative();
            parts.push((badge, false));
        }
        self.across(el, parts)
    }
}

struct ChipLeaf {
    label: String,
    tone: Tone,
    width: f32,
    height: f32,
}

fn dressed(label: &str, tone: Tone) -> LabelChip<'_> {
    LabelChip::new(label).tone(match tone {
        Tone::Neutral => label_chip::Tone::Neutral,
        Tone::Accent => label_chip::Tone::Accent("blue"),
        Tone::Attention => label_chip::Tone::Accent("orange"),
    })
}

fn chip(engine: &mut TextEngine, label: &str, tone: Tone) -> el::Unclassified {
    let chip = dressed(label, tone);
    let (width, height) = (chip.width(engine), chip.height());
    el::leaf(
        "Frond badge",
        ChipLeaf {
            label: label.to_owned(),
            tone,
            width,
            height,
        },
    )
}

impl el::Leaf for ChipLeaf {
    fn measure(&self, _width: Option<f32>) -> (f32, f32) {
        (self.width, self.height)
    }

    fn paint(
        &self,
        scene: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        at: Rect,
        _cx: &el::FrameCx,
        _state: el::ElState,
    ) {
        dressed(&self.label, self.tone).draw(scene, root, engine, at, label_chip::State::default());
    }
}

struct ButtonLeaf {
    label: String,
    style: ActionStyle,
    lead: Option<Lead>,
    width: f32,
}

/// One of Koru's compact buttons, named by its label.
pub(super) fn press_button(
    engine: &mut TextEngine,
    at: el::Key,
    label: &str,
    style: ActionStyle,
    icon: Option<char>,
) -> el::El {
    // A primary action is filled, and no ink role is read on that fill: there
    // the words stand alone.
    let lead = icon
        .filter(|_| style != ActionStyle::Primary)
        .map(|glyph| Lead {
            glyph,
            ink: Ink::Secondary,
            label: None,
        });
    let width = ActionButton::new(label, style, None).width_led(engine, lead);
    el::leaf(
        "Frond button",
        ButtonLeaf {
            label: label.to_owned(),
            style,
            lead,
            width,
        },
    )
    .semantic()
    .id(at)
    .semantics(el::Role::Button)
    .name_text(label.to_owned())
    .hit()
    .focusable()
    .action(el::Action::Click)
    .action(el::Action::Focus)
}

impl el::Leaf for ButtonLeaf {
    fn measure(&self, width: Option<f32>) -> (f32, f32) {
        (
            width.map_or(self.width, |room| self.width.min(room)),
            ActionButton::H,
        )
    }

    fn paint(
        &self,
        scene: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        at: Rect,
        _cx: &el::FrameCx,
        state: el::ElState,
    ) {
        let button = ActionButton::new(&self.label, self.style, None);
        if state.disabled {
            button.draw_disabled_led(scene, root, engine, at, self.lead);
        } else {
            button.draw_led(
                scene,
                root,
                engine,
                at,
                state.hovered,
                state.focused,
                self.lead,
            );
        }
    }
}

#[cfg(test)]
mod tests;
