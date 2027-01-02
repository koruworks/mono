// SPDX-License-Identifier: MPL-2.0

//! **The Apps view of the sidebar**: the person's own apps, by name.
//!
//! One list under the column's heading, *On this computer*: a row per app,
//! its mark on its color and its name beside it. An app a newer Koru made is
//! listed and says so; it is not opened. A folder that cannot be read is
//! listed too, so that it can be deleted and so that it hides nothing.
//! Before there is any app, the column says so and offers *New app*.
//!
//! **The list does nothing to an app.** It draws, and it is pointed at and
//! walked with the keyboard. What a person asks for is kept as an [`Ask`]
//! for the window, which owns the apps (`mainview/apps.rs`) and answers on
//! its next pass.
//!
//! Every place is the element frame's, the one paint, the pointer and a
//! screen reader all read.

use std::cell::RefCell;

use koru_apps::AppId;
use koru_draw::el::{
    Action, El, ElState, Frame, FrameCx, Interaction, Key, Leaf, Look, Object, Ring, Role,
    StateRecipe, TextCache, col, leaf, row, scroll_y, spacer, text,
};
use koru_draw::geometry::Rect;
use koru_draw::icons;
use koru_draw::text::TextEngine;
use koru_draw::theme::{Ink, Line, Profile, Radius, Space, Surface, alias, metrics, roles};
use koru_i18n::{Key as Words, Lang, t};
use vello::Scene;
use vello::kurbo::Affine;

pub(crate) const SURFACE: &str = "apps";
/// The part of an app's own number that is its row.
pub(crate) const ROW_PART: &str = "app";
pub(crate) const LIST: Key = Key::surface(SURFACE, "list");
pub(crate) const SECTION: Key = Key::surface(SURFACE, "on-this-computer");
pub(crate) const EMPTY: Key = Key::surface(SURFACE, "empty");
/// *New app*, where the list is empty.
pub(crate) const NEW: Key = Key::surface(SURFACE, "new");

/// The side of the color an app's mark stands on.
const TILE: f32 = 20.0;

static ROW_STATES: StateRecipe = StateRecipe {
    name: "app row",
    base: Look::NONE,
    selected: Look::bg(Surface::Selected),
    hover: Look::bg(Surface::Hover),
    pressed: Look::bg(Surface::Hover),
    selected_hover: Look::bg(Surface::Selected),
    selected_pressed: Look::bg(Surface::Selected),
    disabled: Look::NONE,
    focus: Some(Ring::Line(Line::Focus)),
};

/// What a row is, which is what may be done with it.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RowState {
    /// An app: it opens.
    Ready,
    /// Made by a newer Koru. Listed, never opened and never changed.
    Newer,
    /// Its record cannot be read. Listed so it can be deleted.
    Broken,
}

/// One app, as the list shows it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AppRow {
    pub id: AppId,
    /// [`crate::apps::number`] of `id`.
    pub number: u128,
    /// What its record calls it. Empty where that cannot be read.
    pub name: String,
    pub glyph: char,
    /// `(red, green, blue)`. `None` draws the mark with no color under it.
    pub color: Option<(u8, u8, u8)>,
    pub state: RowState,
    /// The revision of the record this row was read from: what a rename
    /// asked from here starts from.
    pub revision: u64,
}

impl AppRow {
    fn key(&self) -> Key {
        Key::model(self.number, ROW_PART)
    }

    /// What the row says: the app's name, or what is the matter with it.
    pub(crate) fn label(&self, lang: Lang) -> String {
        match (self.state, self.name.is_empty()) {
            (RowState::Ready, _) => self.name.clone(),
            (RowState::Newer, true) => t(lang, Words::AppsNewer).to_owned(),
            (RowState::Newer, false) => format!("{} · {}", self.name, t(lang, Words::AppsNewer)),
            (RowState::Broken, _) => t(lang, Words::AppsBroken).to_owned(),
        }
    }
}

/// Something a person asked for, for the window to do.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Ask {
    Open(AppId),
    /// *New app*, from the empty list.
    New,
    /// The row's menu. `at` is where to raise it.
    Menu {
        id: AppId,
        at: (f32, f32),
    },
    Rename(AppId),
    Delete(AppId),
}

/// A key the list claims while it holds the keyboard.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Press {
    Up,
    Down,
    Home,
    End,
    Open,
    Rename,
    Delete,
    Menu,
    Escape,
}

impl Press {
    pub(crate) fn of(
        key: &winit::keyboard::Key,
        mods: winit::keyboard::ModifiersState,
    ) -> Option<Self> {
        use winit::keyboard::{Key, NamedKey};
        let Key::Named(named) = key else {
            return None;
        };
        Some(match named {
            NamedKey::F10 if mods.shift_key() => Self::Menu,
            NamedKey::ContextMenu => Self::Menu,
            _ if mods.control_key() || mods.alt_key() || mods.super_key() => return None,
            NamedKey::ArrowUp => Self::Up,
            NamedKey::ArrowDown => Self::Down,
            NamedKey::Home => Self::Home,
            NamedKey::End => Self::End,
            NamedKey::Enter | NamedKey::Space => Self::Open,
            NamedKey::F2 => Self::Rename,
            NamedKey::Delete => Self::Delete,
            NamedKey::Escape => Self::Escape,
            _ => return None,
        })
    }
}

pub(crate) struct AppList {
    rows: Vec<AppRow>,
    /// Whether the apps have been read at all. Until they have, the column
    /// is blank rather than saying there are none.
    loaded: bool,
    /// The app whose tab is in front.
    open: Option<AppId>,
    lang: Lang,
    scroll: f32,
    hover: Option<Key>,
    /// The row the keyboard is on.
    focus: Option<Key>,
    reveal_owed: bool,
    asks: Vec<Ask>,
    /// Moved by everything that changes what the list draws.
    stamp: u64,
    cache: RefCell<TextCache>,
    laid: RefCell<Option<Laid>>,
}

#[derive(Clone, PartialEq)]
struct LaidKey {
    band: [u32; 4],
    scroll: u32,
    interaction: Interaction,
    stamp: u64,
    theme: &'static str,
    contrast: koru_draw::theme::Contrast,
    profile: koru_draw::theme::tokens::Profile,
    font: koru_draw::theme::FontChoice,
    density: koru_draw::theme::Density,
    palette: usize,
}

struct Laid {
    key: LaidKey,
    tree: El,
    frame: Frame,
}

impl Default for AppList {
    fn default() -> Self {
        Self::new()
    }
}

impl AppList {
    pub(crate) fn new() -> Self {
        Self {
            rows: Vec::new(),
            loaded: false,
            open: None,
            lang: crate::format::lang(),
            scroll: 0.0,
            hover: None,
            focus: None,
            reveal_owed: false,
            asks: Vec::new(),
            stamp: 0,
            cache: RefCell::new(TextCache::default()),
            laid: RefCell::new(None),
        }
    }

    // ------------------------------------------------------- what it shows

    /// The apps there are, in the order to list them. Returns whether that
    /// is news.
    pub(crate) fn set_rows(&mut self, rows: Vec<AppRow>) -> bool {
        if self.loaded && self.rows == rows {
            return false;
        }
        self.rows = rows;
        self.loaded = true;
        self.stamp += 1;
        // The keyboard does not stay on a row that is gone.
        if self.focus.is_some_and(|focus| self.row_of(focus).is_none()) {
            self.focus = self.rows.first().map(AppRow::key);
        }
        if self.hover.is_some_and(|hover| self.row_of(hover).is_none()) {
            self.hover = None;
        }
        true
    }

    /// Nothing is known of the apps: the window shows another profile's.
    pub(crate) fn forget(&mut self) -> bool {
        let had = self.loaded || !self.rows.is_empty();
        self.rows.clear();
        self.loaded = false;
        self.focus = None;
        self.hover = None;
        self.scroll = 0.0;
        self.stamp += 1;
        had
    }

    /// Which app's tab is in front, if one is.
    pub(crate) fn set_open(&mut self, open: Option<AppId>) -> bool {
        if self.open == open {
            return false;
        }
        self.open = open;
        self.stamp += 1;
        true
    }

    pub(crate) fn set_lang(&mut self, lang: Lang) -> bool {
        if std::mem::replace(&mut self.lang, lang) == lang {
            return false;
        }
        self.stamp += 1;
        true
    }

    #[cfg(test)]
    pub(crate) fn rows(&self) -> &[AppRow] {
        &self.rows
    }

    pub(crate) fn row(&self, id: &AppId) -> Option<&AppRow> {
        self.rows.iter().find(|row| row.id == *id)
    }

    fn row_of(&self, key: Key) -> Option<&AppRow> {
        self.rows.iter().find(|row| row.key() == key)
    }

    /// What was asked for since this was last taken, oldest first.
    pub(crate) fn take_asks(&mut self) -> Vec<Ask> {
        std::mem::take(&mut self.asks)
    }

    // ------------------------------------------------------------ the tree

    fn tree(&self, area: Rect, engine: &mut TextEngine) -> El {
        let root = col("Apps list").id(Key::surface(SURFACE, "root"));
        if !self.loaded {
            return root;
        }
        if self.rows.is_empty() {
            return root
                .child(spacer())
                .child(
                    koru_ui::SidebarEmptyState::new(
                        icons::CUBE,
                        t(self.lang, Words::AppsNoneYet),
                        t(self.lang, Words::AppsNoneYetBody),
                    )
                    .with_action(t(self.lang, Words::AppsNewApp))
                    .compact_top()
                    .el(
                        engine,
                        area.w,
                        koru_ui::EmptyStateKeys {
                            container: EMPTY,
                            action: Some(NEW),
                        },
                        Some(Words::AppsNewApp),
                        false,
                    ),
                )
                .child(spacer());
        }
        root.child(
            row("Apps section")
                .pad_x(alias::ROW_PLATE_INSET)
                .pad_top(Space::S1)
                .pad_bottom(Space::S1)
                .child(
                    text(t(self.lang, Words::AppsOnThisComputer))
                        .named("Apps section heading")
                        .id(SECTION)
                        .role(roles::META)
                        .ink(Ink::Secondary)
                        .truncate(),
                ),
        )
        .child(
            scroll_y("Apps")
                .id(LIST)
                .pad_x(Space::S2)
                .fill()
                .offset(self.scroll)
                .scrollbar()
                .gap(Space::S0_5)
                .semantics(Role::List)
                .name(Words::AppsOnThisComputer)
                .children(self.rows.iter().map(|app| self.row_el(app))),
        )
    }

    fn row_el(&self, app: &AppRow) -> El {
        let opens = app.state == RowState::Ready;
        row("App row")
            .id(app.key())
            .pad_x(Space::S2)
            .gap(Space::S2)
            .min_h(metrics::NAV_ROW_MIN)
            .items_center()
            .radius(Radius::M)
            .states(&ROW_STATES)
            .hit()
            .focusable()
            .action(Action::Focus)
            .action(Action::Click)
            .semantics(Role::ListItem)
            .name_text(app.label(self.lang))
            .selected(opens && self.open.as_ref() == Some(&app.id))
            .child(
                leaf(
                    "App mark",
                    Mark {
                        glyph: app.glyph,
                        color: app.color.filter(|_| opens),
                    },
                )
                .decorative(),
            )
            .child(
                text(app.label(self.lang))
                    .named("App name")
                    .role(roles::UI)
                    .ink(if opens { Ink::Primary } else { Ink::Hint })
                    .truncate()
                    .fill(),
            )
    }

    // ----------------------------------------------------------- the frame

    fn band(area: Rect, top: f32) -> Rect {
        Rect::new(area.x, top, area.w, (area.y + area.h - top).max(0.0))
    }

    fn interaction(&self) -> Interaction {
        Interaction {
            hot: self.hover,
            pressed: None,
            focused: self.focus,
        }
    }

    fn laid_key(&self, area: Rect, top: f32) -> LaidKey {
        let band = Self::band(area, top);
        let cx = FrameCx::root();
        LaidKey {
            band: [
                band.x.to_bits(),
                band.y.to_bits(),
                band.w.to_bits(),
                band.h.to_bits(),
            ],
            scroll: self.scroll.to_bits(),
            interaction: self.interaction(),
            stamp: self.stamp,
            theme: cx.theme.key,
            contrast: cx.contrast,
            profile: cx.profile,
            font: koru_draw::theme::ui_font(),
            density: koru_draw::theme::density(),
            palette: koru_draw::theme::p() as *const _ as usize,
        }
    }

    fn with_frame<R>(
        &self,
        engine: &mut TextEngine,
        area: Rect,
        top: f32,
        read: impl FnOnce(&El, &Frame, &mut TextEngine) -> R,
    ) -> R {
        let key = self.laid_key(area, top);
        {
            let mut slot = self.laid.borrow_mut();
            if slot.as_ref().is_none_or(|laid| laid.key != key) {
                let tree = self.tree(area, engine);
                let frame = tree.layout(
                    engine,
                    &mut self.cache.borrow_mut(),
                    Self::band(area, top),
                    FrameCx::root().with_interaction(key.interaction),
                );
                *slot = Some(Laid { key, tree, frame });
            }
        }
        let slot = self.laid.borrow();
        let laid = slot.as_ref().expect("the list was just laid out");
        read(&laid.tree, &laid.frame, engine)
    }

    /// The frame as the pointer and a screen reader read it, laid out with
    /// the thread's own text engine: no paint is running when they ask.
    pub(crate) fn with_input_frame<R>(
        &self,
        area: Rect,
        top: f32,
        read: impl FnOnce(&El, &Frame) -> R,
    ) -> R {
        crate::input_engine::with(|engine| {
            self.with_frame(engine, area, top, |tree, frame, _| read(tree, frame))
        })
    }

    /// Paint the list below the column's heading, from `top` down.
    pub(crate) fn draw(
        &mut self,
        scene: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        area: Rect,
        top: f32,
    ) {
        if std::mem::take(&mut self.reveal_owed) {
            let revealed = self.with_frame(engine, area, top, |_, frame, _| {
                self.focus.and_then(|key| frame.reveal(key))
            });
            if let Some((_, offset)) = revealed {
                self.scroll = offset;
            }
        }
        let clamped = self.with_frame(engine, area, top, |tree, frame, engine| {
            frame.paint(tree, scene, root, engine);
            frame
                .node(LIST)
                .and_then(|node| node.scroll)
                .map(|(_, offset)| offset)
        });
        // The layout knows how far the list goes; a wheel does not.
        if let Some(offset) = clamped
            && offset.to_bits() != self.scroll.to_bits()
        {
            self.scroll = offset;
            if let Some(laid) = self.laid.borrow_mut().as_mut() {
                laid.key.scroll = offset.to_bits();
            }
        }
    }

    // --------------------------------------------------------- the pointer

    fn hit(&self, area: Rect, top: f32, x: f32, y: f32) -> Option<Key> {
        self.with_input_frame(area, top, |_, frame| frame.hit_at(x, y))
    }

    /// A press in the list's band. Always the list's: a press on its
    /// background must not fall through to the view beside the column.
    pub(crate) fn mouse_down(&mut self, area: Rect, top: f32, x: f32, y: f32) {
        let Some(key) = self.hit(area, top, x, y) else {
            return;
        };
        // The pointer's row is tinted, not ringed.
        self.focus = None;
        if key == NEW {
            self.asks.push(Ask::New);
        } else {
            self.press(key);
        }
    }

    /// A right-click: the row's menu, where the pointer is.
    pub(crate) fn context_menu(&mut self, area: Rect, top: f32, x: f32, y: f32) -> bool {
        let Some(app) = self
            .hit(area, top, x, y)
            .and_then(|key| self.row_of(key))
            .filter(|app| app.state != RowState::Newer)
        else {
            return false;
        };
        self.asks.push(Ask::Menu {
            id: app.id.clone(),
            at: (x, y),
        });
        true
    }

    pub(crate) fn mouse_move(&mut self, area: Rect, top: f32, x: f32, y: f32) -> bool {
        let hover = self.hit(area, top, x, y);
        std::mem::replace(&mut self.hover, hover) != hover
    }

    pub(crate) fn clear_hover(&mut self) -> bool {
        self.hover.take().is_some()
    }

    pub(crate) fn scroll_by(&mut self, dy: f32) {
        // Clamped at the next layout, which knows the content's extent.
        self.scroll = (self.scroll - dy).max(0.0);
    }

    // -------------------------------------------------------- the keyboard

    pub(crate) fn has_keyboard(&self) -> bool {
        self.focus.is_some()
    }

    /// Take the keyboard: on the app in front when the list holds it, else
    /// on the first. `false` when there is no row to stand on.
    pub(crate) fn focus_first(&mut self) -> bool {
        let landing = self
            .open
            .as_ref()
            .and_then(|id| self.row(id))
            .or(self.rows.first())
            .map(AppRow::key);
        self.focus = landing;
        self.reveal_owed = landing.is_some();
        landing.is_some()
    }

    /// Give the keyboard back. `true` when the list had it.
    pub(crate) fn clear_focus(&mut self) -> bool {
        self.focus.take().is_some()
    }

    /// The row the keyboard is on.
    #[cfg(test)]
    pub(crate) fn focused(&self) -> Option<&AppRow> {
        self.focus.and_then(|key| self.row_of(key))
    }

    /// A key while the list holds the keyboard. `false` for one it does not
    /// claim here, which falls through.
    pub(crate) fn key(&mut self, area: Rect, top: f32, press: Press) -> bool {
        let Some(focus) = self.focus else {
            return false;
        };
        let Some(index) = self.rows.iter().position(|row| row.key() == focus) else {
            // What it was on left: land on the first row there is.
            self.focus = self.rows.first().map(AppRow::key);
            self.reveal_owed = self.focus.is_some();
            return true;
        };
        let last = self.rows.len().saturating_sub(1);
        let app = &self.rows[index];
        let to = match press {
            Press::Up => index.saturating_sub(1),
            Press::Down => (index + 1).min(last),
            Press::Home => 0,
            Press::End => last,
            Press::Open => {
                self.press(focus);
                return true;
            }
            Press::Rename => {
                if app.state == RowState::Ready {
                    self.asks.push(Ask::Rename(app.id.clone()));
                }
                return true;
            }
            Press::Delete => {
                if app.state != RowState::Newer {
                    self.asks.push(Ask::Delete(app.id.clone()));
                }
                return true;
            }
            Press::Menu => {
                if app.state != RowState::Newer {
                    let id = app.id.clone();
                    // Under the row, at its leading edge.
                    let at = self
                        .with_input_frame(area, top, |_, frame| {
                            frame.node(focus).map(|node| {
                                (
                                    node.rect.x + Space::S2.px(Profile::Desktop),
                                    node.rect.y + node.rect.h,
                                )
                            })
                        })
                        .unwrap_or((area.x, top));
                    self.asks.push(Ask::Menu { id, at });
                }
                return true;
            }
            Press::Escape => {
                self.focus = None;
                return true;
            }
        };
        self.focus = Some(self.rows[to].key());
        self.reveal_owed = true;
        true
    }

    /// What a press of `key` does: a row that is an app opens it.
    fn press(&mut self, key: Key) -> bool {
        let Some(app) = self.row_of(key) else {
            return false;
        };
        if app.state != RowState::Ready {
            return false;
        }
        self.asks.push(Ask::Open(app.id.clone()));
        true
    }

    // ------------------------------------------------------ a screen reader

    /// The row a screen reader's focus is on, as the element key it is
    /// published under.
    pub(crate) fn focus_key(&self) -> Option<Key> {
        self.focus
    }

    /// Everything that changes what a screen reader is told.
    pub(crate) fn revise(&self, rev: &mut koru_workspace_host::accessibility::Revision) {
        rev.u64(self.stamp);
        rev.u64(u64::from(self.scroll.to_bits()));
        rev.bool(self.focus.is_some());
        if let Some(Key {
            object: Object::Model(number),
            ..
        }) = self.focus
        {
            rev.u64(number as u64);
            rev.u64((number >> 64) as u64);
        }
    }

    /// Do what a screen reader asked of the row numbered `number`. `None`
    /// when the list has no such row.
    pub(crate) fn accessibility_action(
        &mut self,
        number: u128,
        action: accesskit::Action,
    ) -> Option<bool> {
        let key = Key::model(number, ROW_PART);
        self.row_of(key)?;
        Some(match action {
            accesskit::Action::Focus | accesskit::Action::ScrollIntoView => {
                self.focus = Some(key);
                self.reveal_owed = true;
                true
            }
            accesskit::Action::Click => self.press(key),
            _ => false,
        })
    }

    /// *New app* in the empty list, pressed by a screen reader.
    pub(crate) fn accessibility_new(&mut self) -> bool {
        if !self.loaded || !self.rows.is_empty() {
            return false;
        }
        self.asks.push(Ask::New);
        true
    }
}

/// An app's mark on its color.
struct Mark {
    glyph: char,
    color: Option<(u8, u8, u8)>,
}

impl Leaf for Mark {
    fn measure(&self, _width: Option<f32>) -> (f32, f32) {
        (TILE, TILE)
    }

    fn paint(
        &self,
        scene: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        at: Rect,
        cx: &FrameCx,
        _state: ElState,
    ) {
        let side = at.w.min(at.h);
        let tile = Rect::new(
            at.x + (at.w - side) * 0.5,
            at.y + (at.h - side) * 0.5,
            side,
            side,
        );
        let palette = cx.palette();
        let ink = match self.color {
            Some((red, green, blue)) => {
                koru_draw::scene::fill(
                    scene,
                    root,
                    vello::peniko::Color::from_rgb8(red, green, blue),
                    &koru_draw::scene::rrect(
                        tile.x,
                        tile.y,
                        tile.w,
                        tile.h,
                        Radius::S.px(cx.profile, tile.w, tile.h),
                    ),
                );
                on_color(red, green, blue)
            }
            None => palette.text_dim,
        };
        koru_shell_chrome::tabs::draw_icon(scene, root, engine, self.glyph, tile, ink);
    }
}

/// White on a color dark enough to carry it, near-black on one that is not:
/// the mark is read on every color a person's record may name.
fn on_color(red: u8, green: u8, blue: u8) -> vello::peniko::Color {
    let light = 0.299 * f32::from(red) + 0.587 * f32::from(green) + 0.114 * f32::from(blue);
    if light > 160.0 {
        vello::peniko::Color::from_rgb8(0x1A, 0x1A, 0x1A)
    } else {
        vello::peniko::Color::from_rgb8(0xFF, 0xFF, 0xFF)
    }
}

#[cfg(test)]
mod tests;
