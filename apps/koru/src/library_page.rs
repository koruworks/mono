// SPDX-License-Identifier: MPL-2.0

//! **The library page** (Library PLAN.final §5.3): a folder opened as a grid of
//! what it holds. One view for every folder — and, from P3, for the Library's
//! Home — so the grid a person learns once is the grid everywhere.
//!
//! A folder is an ordinary document under the manifest kind
//! [`KIND_FOLDER`](koru_core::explore::KIND_FOLDER), opened the way a canvas
//! is: `MainView::document_view` builds this view for it, and the tab persists
//! as `TabRef::Document` exactly as a page's does.
//!
//! **Host-fed.** The page never reads the manifest, the Store or a document:
//! the container hands it the folder's title, the path above it and its
//! children ([`LibraryPage::set_contents`]), and every press comes back as a
//! [`Request`] the container answers. It owns only what it draws — the cards'
//! geometry, the pointer, the keyboard's card and the scroll.
//!
//! P1 draws each card as its title over the kind's glyph; P2 puts a preview
//! where the glyph is, and P2's `CardGrid` takes over the rows so only the
//! cards in view are built.

use std::time::Instant;

use koru_core::explore::{KIND_CANVAS, KIND_FILE, KIND_FOLDER};
use koru_core::schema::WorkspaceDoc;
use koru_core::{DocumentId, NodeId};
use koru_draw::geometry::Rect;
use koru_draw::text::TextEngine;
use koru_draw::theme::{self, Space};
use koru_draw::{ImageCache, el, icons};
use koru_i18n::{Key as Label, t};
use koru_ui::preview_tile::PreviewTile;
use koru_workspace_host::View;
use vello::Scene;
use vello::kurbo::Affine;
use winit::event::MouseScrollDelta;
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::CursorIcon;

/// The narrowest a card is allowed to get before the grid drops a column.
const CARD_MIN_W: f32 = 168.0;
/// The page's side margin, as the column count is decided before layout; the
/// layout itself pads with [`Space::S8`], which this mirrors.
const PAGE_PAD_W: f32 = 32.0;
/// The kind glyph's box on a title card.
const GLYPH: f32 = 28.0;
/// A wheel notch, in points, for a line-based scroll delta.
const LINE_SCROLL: f32 = 40.0;

/// One thing a folder holds, as the container read it from the manifest.
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub id: DocumentId,
    pub title: String,
    /// The manifest kind token: page, canvas, file or folder.
    pub kind: &'static str,
    pub mime: Option<String>,
}

/// What the page asks the container to do. It never opens anything itself.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// Open this item as the Library row would: a page, canvas or folder in a
    /// tab, a file in its app.
    Open(Item),
    /// A breadcrumb was pressed: open that folder.
    OpenFolder(DocumentId),
}

/// A card: the shared [`PreviewTile`] with the kind's glyph where P2's
/// preview goes.
struct Card {
    title: String,
    glyph: char,
    selected: bool,
}

impl el::Leaf for Card {
    fn measure(&self, _: Option<f32>) -> (f32, f32) {
        (CARD_MIN_W, PreviewTile::H)
    }

    fn paint(
        &self,
        scene: &mut Scene,
        root: Affine,
        engine: &mut TextEngine,
        at: Rect,
        _: &el::FrameCx,
        state: el::ElState,
    ) {
        PreviewTile::new(&self.title, self.selected || state.focused).draw(
            scene,
            root,
            engine,
            at,
            state.hovered,
            1.0,
            |_, _, _| {},
        );
        // The glyph over the preview area, drawn after the tile with the same
        // engine: the tile's closure cannot borrow it, and the ring and the
        // label never reach the middle of the preview.
        let area = PreviewTile::preview_rect(at);
        let size = GLYPH;
        let slot = Rect::new(
            area.x + (area.w - size) * 0.5,
            area.y + (area.h - size) * 0.5,
            size,
            size,
        );
        koru_shell_chrome::tabs::draw_icon(
            scene,
            root,
            engine,
            self.glyph,
            slot,
            theme::p().text_dim,
        );
    }
}

/// The glyph a card of `kind` wears until P2 gives it a preview — the same
/// marks the Library tree uses for each kind.
fn glyph_of(item: &Item) -> char {
    match item.kind {
        KIND_FOLDER => icons::FOLDER,
        KIND_CANVAS => icons::CANVAS,
        KIND_FILE => {
            koru_ui::file_icon::FileIcon::new(item.mime.as_deref(), Some(&item.title)).glyph()
        }
        _ => icons::DOCUMENT,
    }
}

pub struct LibraryPage {
    /// The folder this page shows.
    pub folder: DocumentId,
    /// The folder document's title root: what the tab's `root()` answers, so
    /// the container's document-tab bookkeeping holds for this tab too.
    root: NodeId,
    title: String,
    /// The path's first step: the workspace's own name (the user, 2026-12-02).
    root_label: String,
    /// The folders above this one, outermost first.
    path: Vec<(DocumentId, String)>,
    items: Vec<Item>,
    engine: TextEngine,
    cache: el::TextCache,
    frame: Option<el::Frame>,
    viewport: (f32, f32),
    scroll: f32,
    hot: Option<el::Key>,
    /// The card the keyboard is on.
    focus: Option<usize>,
    /// Columns at the last layout, for the arrow keys.
    columns: usize,
    pending: Option<Request>,
}

impl LibraryPage {
    pub fn new(folder: DocumentId, root: NodeId) -> Self {
        Self {
            folder,
            root,
            title: String::new(),
            root_label: String::new(),
            path: Vec::new(),
            items: Vec::new(),
            engine: TextEngine::new(),
            cache: el::TextCache::default(),
            frame: None,
            viewport: (0.0, 0.0),
            scroll: 0.0,
            hot: None,
            focus: None,
            columns: 1,
            pending: None,
        }
    }

    /// The folder's title, the folders above it and what it holds, read by the
    /// container from the listing. Answers whether anything drawn changed, so
    /// an unchanged listing costs no layout.
    pub fn set_contents(
        &mut self,
        root_label: String,
        title: String,
        path: Vec<(DocumentId, String)>,
        items: Vec<Item>,
    ) -> bool {
        if self.root_label == root_label
            && self.title == title
            && self.path == path
            && self.items == items
        {
            return false;
        }
        self.root_label = root_label;
        self.title = title;
        self.path = path;
        self.items = items;
        self.focus = self.focus.filter(|&i| i < self.items.len());
        self.cache.clear();
        true
    }

    #[cfg(test)]
    pub fn title(&self) -> &str {
        &self.title
    }

    #[cfg(test)]
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    pub fn take_request(&mut self) -> Option<Request> {
        self.pending.take()
    }

    fn card_key(item: &Item) -> el::Key {
        el::Key::model(item.id.as_uuid().as_u128(), "card")
    }

    fn crumb_key(id: DocumentId) -> el::Key {
        el::Key::model(id.as_uuid().as_u128(), "crumb")
    }

    fn columns_for(width: f32) -> usize {
        let usable = (width - 2.0 * PAGE_PAD_W).max(CARD_MIN_W);
        let gap = PreviewTile::GAP;
        (((usable + gap) / (CARD_MIN_W + gap)).floor() as usize).max(1)
    }

    fn tree(&mut self) -> el::El {
        let lang = crate::format::lang();
        let untitled = t(lang, Label::DocUntitled);
        let name = |title: &str| {
            if title.is_empty() {
                untitled.to_owned()
            } else {
                title.to_owned()
            }
        };

        // The path: *Library*, then each folder above this one, pressable.
        let mut crumbs = el::row("Library breadcrumb")
            .gap(Space::S1)
            .items_center()
            .child(
                el::text(if self.root_label.is_empty() {
                    t(lang, Label::LibraryTitle).to_owned()
                } else {
                    self.root_label.clone()
                })
                .role(theme::roles::HINT),
            );
        for (id, title) in &self.path {
            crumbs = crumbs.child(el::text("/").role(theme::roles::HINT)).child(
                el::text(name(title))
                    .role(theme::roles::HINT)
                    .id(Self::crumb_key(*id))
                    .hit()
                    .semantics(el::Role::Button)
                    .name_text(name(title))
                    .action(el::Action::Click),
            );
        }

        let header = el::col("Library header")
            .gap(Space::S1)
            .child(crumbs)
            .child(
                el::text(name(&self.title))
                    .role(theme::roles::PAGE_TITLE)
                    .truncate()
                    .semantics(el::Role::Heading)
                    .name_text(name(&self.title)),
            );

        let columns = Self::columns_for(self.viewport.0);
        self.columns = columns;
        let mut grid = el::col("Library cards")
            .gap(Space::S3)
            .semantics(el::Role::List)
            .name(Label::LibraryContents);
        if self.items.is_empty() {
            grid =
                grid.child(el::text(t(lang, Label::LibraryFolderEmpty)).role(theme::roles::HINT));
        }
        for (r, chunk) in self.items.chunks(columns).enumerate() {
            let mut row = el::row("Library card row").gap(Space::S3);
            for (c, item) in chunk.iter().enumerate() {
                let index = r * columns + c;
                row = row.child(
                    el::leaf(
                        "Library card",
                        Card {
                            title: name(&item.title),
                            glyph: glyph_of(item),
                            selected: self.focus == Some(index),
                        },
                    )
                    .semantic()
                    .fill()
                    .id(Self::card_key(item))
                    .semantics(el::Role::ListItem)
                    .name_text(name(&item.title))
                    .hit()
                    .focusable()
                    .action(el::Action::Click),
                );
            }
            // A short last row keeps every card the width of the others.
            for _ in chunk.len()..columns {
                row = row.child(el::spacer().fill());
            }
            grid = grid.child(row);
        }

        el::col("Library page").child(
            el::scroll_y("Library scroll")
                .fill()
                .offset(self.scroll)
                .scrollbar()
                .child(
                    el::col("Library sheet")
                        .pad(Space::S8)
                        .gap(Space::S6)
                        .child(header)
                        .child(grid),
                ),
        )
    }

    fn press(&mut self, key: el::Key) -> bool {
        if let Some(item) = self.items.iter().find(|i| Self::card_key(i) == key) {
            self.pending = Some(Request::Open(item.clone()));
            return true;
        }
        if let Some((id, _)) = self.path.iter().find(|(id, _)| Self::crumb_key(*id) == key) {
            self.pending = Some(Request::OpenFolder(*id));
            return true;
        }
        false
    }

    fn move_focus(&mut self, by: isize) -> bool {
        if self.items.is_empty() {
            return false;
        }
        let last = self.items.len() as isize - 1;
        let next = match self.focus {
            None => 0,
            Some(i) => (i as isize + by).clamp(0, last),
        } as usize;
        let changed = self.focus != Some(next);
        self.focus = Some(next);
        changed
    }
}

impl View for LibraryPage {
    fn key(&mut self, _: &mut WorkspaceDoc, key: &Key, _: Option<&str>, _: ModifiersState) -> bool {
        let columns = self.columns.max(1) as isize;
        match key {
            Key::Named(NamedKey::ArrowRight) => self.move_focus(1),
            Key::Named(NamedKey::ArrowLeft) => self.move_focus(-1),
            Key::Named(NamedKey::ArrowDown) => self.move_focus(columns),
            Key::Named(NamedKey::ArrowUp) => self.move_focus(-columns),
            Key::Named(NamedKey::Home) => {
                self.focus = (!self.items.is_empty()).then_some(0);
                true
            }
            Key::Named(NamedKey::End) => {
                self.focus = self.items.len().checked_sub(1);
                true
            }
            Key::Named(NamedKey::Enter | NamedKey::Space) => match self.focus {
                Some(i) => match self.items.get(i) {
                    Some(item) => {
                        self.pending = Some(Request::Open(item.clone()));
                        true
                    }
                    None => false,
                },
                None => false,
            },
            Key::Named(NamedKey::Escape) => {
                let had = self.focus.is_some();
                self.focus = None;
                had
            }
            _ => false,
        }
    }

    fn mouse_down(&mut self, _: &mut WorkspaceDoc, x: f32, y: f32, _: bool) -> bool {
        let Some(hit) = self.frame.as_ref().and_then(|f| f.hit_at(x, y)) else {
            return false;
        };
        if let Some(i) = self.items.iter().position(|i| Self::card_key(i) == hit) {
            self.focus = Some(i);
        }
        self.press(hit)
    }

    fn mouse_move(&mut self, x: f32, y: f32) -> bool {
        let hot = self.frame.as_ref().and_then(|f| f.hit_at(x, y));
        let changed = self.hot != hot;
        self.hot = hot;
        changed
    }

    fn mouse_up(&mut self, _: &mut WorkspaceDoc) -> bool {
        false
    }

    fn mouse_double_click(&mut self, _: &WorkspaceDoc, _: f32, _: f32) -> bool {
        false
    }

    fn scroll_by(&mut self, delta: MouseScrollDelta) {
        let dy = match delta {
            MouseScrollDelta::LineDelta(_, y) => y * LINE_SCROLL,
            MouseScrollDelta::PixelDelta(p) => p.y as f32,
        };
        // Layout clamps the offset to the content; here it only stops at the
        // top so a long upward fling does not have to be undone.
        self.scroll = (self.scroll - dy).max(0.0);
    }

    fn cursor_icon(&self) -> CursorIcon {
        CursorIcon::Default
    }

    fn set_viewport(&mut self, w: f32, h: f32) {
        self.viewport = (w, h);
    }

    fn adopt(&mut self, _: &WorkspaceDoc) {}

    fn reseat(&mut self, _: &WorkspaceDoc) {}

    fn invalidate(&mut self) {
        self.cache.clear();
    }

    fn animating(&self) -> bool {
        false
    }

    fn maintenance_deadline(&self) -> Option<Instant> {
        None
    }

    fn maintain(&mut self, _: &mut WorkspaceDoc, _: Instant) -> bool {
        false
    }

    fn document_root(&self) -> Option<NodeId> {
        Some(self.root)
    }

    fn draw(
        &mut self,
        scene: &mut Scene,
        _: &koru_workspace::Workspace,
        _: &ImageCache,
        root: Affine,
        _: bool,
        _: (f32, f32),
    ) {
        let _scope = koru_draw::inspect::scope(
            "Library page",
            "container",
            root,
            koru_draw::scene::rect(0.0, 0.0, self.viewport.0, self.viewport.1),
            |_| {},
        );
        let focused = self
            .focus
            .and_then(|i| self.items.get(i))
            .map(Self::card_key);
        let tree = self.tree();
        let frame = tree.layout(
            &mut self.engine,
            &mut self.cache,
            Rect::new(0.0, 0.0, self.viewport.0, self.viewport.1),
            el::FrameCx::root().with_interaction(el::Interaction {
                hot: self.hot,
                focused,
                pressed: None,
            }),
        );
        frame.paint(&tree, scene, root, &mut self.engine);
        self.frame = Some(frame);
    }
}

#[cfg(test)]
mod tests;
