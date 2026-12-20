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
//! **P2: previews.** A page's card is a miniature of its first screen, a
//! canvas's a miniature of its layout ([`miniature`]), from a store preview
//! the container fetched off the frame thread; each is laid out once per
//! revision and kept as a `Scene`. Until a preview arrives, and for a file or
//! a folder, the card wears its kind's glyph. The rows are a
//! [`CardGrid`](koru_ui::card_grid::CardGrid): only the rows in view, and an
//! overscan, are built, between two spacers that keep the scroll honest.
//!
//! **An external folder is the same page** (PLAN.final rung 6; the user,
//! 2026-12-20: "External folders should also have previews"): the folder on
//! disk an attached folder or one inside it is, its files and folders as
//! cards. The container feeds it from the folder's listing as it feeds a
//! Koru folder from the manifest; an item says where it is on disk
//! ([`Item::disk`]) and what its card may show — a text file's first lines
//! as a page's miniature, a picture as its thumbnail, anything else its icon.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use koru_api_client::directory_roots::DirectoryTarget;
use koru_core::explore::{KIND_CANVAS, KIND_DOCUMENT, KIND_FILE, KIND_FOLDER};
use koru_core::schema::WorkspaceDoc;
use koru_core::{DocumentId, NodeId};
use koru_draw::geometry::Rect;
use koru_draw::text::TextEngine;
use koru_draw::theme::{self, Space};
use koru_draw::{ImageCache, el, icons};
use koru_i18n::{Key as Label, t};
use koru_store_wire::previews::DocumentPreview;
use koru_ui::card_grid::{CardGrid, GridLayout};
use koru_ui::preview_tile::PreviewTile;
use koru_workspace_host::View;
use vello::Scene;
use vello::kurbo::Affine;
use winit::event::MouseScrollDelta;
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::CursorIcon;

pub mod miniature;

/// The narrowest a card is allowed to get before the grid drops a column.
const CARD_MIN_W: f32 = 168.0;
/// A card's thumbnail height: a page's first screen at card size.
const PREVIEW_H: f32 = 132.0;
/// The gap between cards, across and down: [`Space::S3`], which the rows
/// are laid out with — the grid has to count in the same step.
const CARD_GAP: f32 = 12.0;
/// Rows built beyond the screen, above and below.
const OVERSCAN_ROWS: usize = 1;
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
    /// Where the item is on disk, for an item of an external folder; `None`
    /// for everything the workspace itself holds.
    pub disk: Option<DiskItem>,
}

/// An item of an external folder: a file or a folder on disk. Its
/// [`Item::id`] is a presentation identity the container derives from the
/// target — never a document, and never stored.
#[derive(Clone, Debug, PartialEq)]
pub struct DiskItem {
    pub target: DirectoryTarget,
    /// A click opens it here, as it opens a page: a text file. Any other
    /// file is chosen by a click and opened, in its app, by a double-click.
    pub opens_here: bool,
    /// What its card may show beyond its icon.
    pub preview: DiskPreview,
    /// Its size on disk, as its folder's listing said: a preview is read
    /// again when this moves.
    pub bytes: u64,
    /// Its text is Markdown, so its first lines are read as such.
    pub markdown: bool,
}

/// What an external file's card may show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskPreview {
    /// Its icon: a folder, a file Koru cannot read, one not on this device.
    Icon,
    /// Its first lines, laid out as a page's miniature.
    Text,
    /// Its picture, as a thumbnail.
    Picture,
}

/// A card's preview the container asks for by item: an external file's.
#[derive(Clone, Debug, PartialEq)]
pub struct DiskWant {
    pub id: DocumentId,
    pub target: DirectoryTarget,
    pub preview: DiskPreview,
    pub bytes: u64,
    pub markdown: bool,
}

impl Item {
    /// Whether a click opens the item where it was clicked, rather than only
    /// choosing it.
    fn opens_on_click(&self) -> bool {
        match &self.disk {
            Some(disk) => self.kind != KIND_FILE || disk.opens_here,
            None => self.kind != KIND_FILE,
        }
    }

    /// Whether the card draws a miniature laid out from a preview.
    fn has_miniature(&self) -> bool {
        match &self.disk {
            Some(disk) => disk.preview == DiskPreview::Text,
            None => matches!(self.kind, KIND_DOCUMENT | KIND_CANVAS),
        }
    }
}

/// What the page asks the container to do. It never opens anything itself.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// Open this item as the Library row would: a page, canvas or folder in a
    /// tab, a file in its app.
    Open(Item),
    /// A breadcrumb was pressed: open that folder.
    OpenFolder(DocumentId),
    /// A card was right-clicked: the menu its row in the Library tree has,
    /// at the pointer.
    Menu(Item),
}

/// A card: the shared [`PreviewTile`] at card size, its preview area showing
/// the item's miniature once there is one, its kind's glyph until then.
struct Card {
    title: String,
    glyph: char,
    selected: bool,
    miniature: Option<Arc<miniature::Miniature>>,
    /// Its miniature's pictures the image cache has decoded.
    pictures: Vec<miniature::Picture>,
    /// An external picture's thumbnail, once it is decoded.
    thumbnail: Option<Arc<vello::peniko::ImageBrush>>,
}

fn card_tile(title: &str, selected: bool, glyph: char) -> PreviewTile<'_> {
    PreviewTile::new(title, selected)
        .with_preview_height(PREVIEW_H)
        .with_glyph(glyph)
}

/// A card's height, from the tile it draws.
fn card_h() -> f32 {
    card_tile("", false, icons::DOCUMENT).height()
}

impl el::Leaf for Card {
    fn measure(&self, _: Option<f32>) -> (f32, f32) {
        (CARD_MIN_W, card_h())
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
        let tile = card_tile(&self.title, self.selected, self.glyph).focused(state.focused);
        let miniature = self.miniature.clone();
        let pictures = &self.pictures;
        let thumbnail = self.thumbnail.clone();
        tile.draw(
            scene,
            root,
            engine,
            at,
            state.hovered,
            1.0,
            |scene, root, area| {
                if let Some(miniature) = &miniature {
                    miniature::paint(miniature, scene, root, area, pictures);
                } else if let Some(thumbnail) = &thumbnail {
                    miniature::paint_cover(scene, root, area, thumbnail);
                }
            },
        );
        if self.miniature.is_some() || self.thumbnail.is_some() {
            return;
        }
        // The glyph over the preview area, drawn after the tile with the same
        // engine: the tile's closure cannot borrow it, and the ring and the
        // label never reach the middle of the preview.
        let area = tile.preview_area(at);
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

/// The glyph a card of `kind` wears beside its name, and over its preview
/// area until a preview arrives — the same marks the Library tree uses.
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
    /// The folder this page shows; `None` is **Home**, the workspace's own
    /// top level (Library PLAN.final piece 5).
    pub folder: Option<DocumentId>,
    /// **The folder on disk this page shows**, for an external folder's
    /// page; `folder` is `None` then, and the page is not Home
    /// ([`is_home`](Self::is_home)).
    pub disk: Option<DirectoryTarget>,
    /// Where Back finds this external folder again: the container's key for
    /// [`disk`](Self::disk), kept here so a place can be named without it.
    pub disk_place: Option<u32>,
    /// An external folder whose listing has not arrived: nothing is said
    /// about its being empty until it has.
    waiting: bool,
    /// The folder document's title root: what the tab's `root()` answers, so
    /// the container's document-tab bookkeeping holds for this tab too. Home
    /// is over no document and has none.
    root: Option<NodeId>,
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
    /// The store previews the container has handed this page, by item.
    previews: HashMap<DocumentId, Arc<DocumentPreview>>,
    /// Miniatures laid out from them, kept until the revision moves.
    miniatures: HashMap<DocumentId, (String, Arc<miniature::Miniature>)>,
    /// Where the grid starts inside the scrolled sheet, from the last frame —
    /// what turns the scroll offset into the grid's visible band.
    grid_top: f32,
    /// The items the last layout built — what the container fetches for.
    in_view: Vec<DocumentId>,
    /// The external files the last layout built that draw a preview.
    disk_in_view: Vec<DiskWant>,
    /// External pictures' thumbnails the container has handed this page,
    /// each with the revision of the file it was made from.
    thumbnails: HashMap<DocumentId, (String, Arc<vello::peniko::ImageBrush>)>,
}

impl LibraryPage {
    pub fn new(folder: DocumentId, root: NodeId) -> Self {
        Self::over(Some(folder), Some(root))
    }

    /// **Home**: the cards of what sits at the workspace's top level — where
    /// the window lands when its last tab is closed (the user's 2026-12-03
    /// note; PLAN.final: "Home opens … when no tab is open").
    pub fn home() -> Self {
        Self::over(None, None)
    }

    /// **An external folder's page**: the folder at `target` on disk. Its
    /// contents come when its listing does ([`set_contents`](Self::set_contents)).
    pub fn disk(target: DirectoryTarget, place: u32) -> Self {
        let mut page = Self::over(None, None);
        page.disk = Some(target);
        page.disk_place = Some(place);
        page.waiting = true;
        page
    }

    /// Whether this is **Home**: the workspace's own top level — no Koru
    /// folder and no folder on disk.
    pub fn is_home(&self) -> bool {
        self.folder.is_none() && self.disk.is_none()
    }

    fn over(folder: Option<DocumentId>, root: Option<NodeId>) -> Self {
        Self {
            folder,
            disk: None,
            disk_place: None,
            waiting: false,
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
            previews: HashMap::new(),
            miniatures: HashMap::new(),
            grid_top: 0.0,
            in_view: Vec::new(),
            disk_in_view: Vec::new(),
            thumbnails: HashMap::new(),
        }
    }

    /// **The external files the last layout built that draw a preview** —
    /// first lines or a picture — which the container reads off the frame
    /// thread. Never a folder, a file Koru cannot read, or one that is not
    /// on this device.
    pub fn disk_in_view(&self) -> &[DiskWant] {
        &self.disk_in_view
    }

    /// Hand the page the thumbnails it has: `thumbnail_of` answers, for an
    /// external picture, the revision it was made from and its pixels.
    /// Answers whether a card will draw differently.
    pub fn set_thumbnails(
        &mut self,
        thumbnail_of: impl Fn(DocumentId) -> Option<(String, Arc<vello::peniko::ImageBrush>)>,
    ) -> bool {
        let mut changed = false;
        for item in &self.items {
            if !item
                .disk
                .as_ref()
                .is_some_and(|disk| disk.preview == DiskPreview::Picture)
            {
                continue;
            }
            let Some((revision, pixels)) = thumbnail_of(item.id) else {
                continue;
            };
            let same = self
                .thumbnails
                .get(&item.id)
                .is_some_and(|(had, _)| *had == revision);
            if !same {
                self.thumbnails.insert(item.id, (revision, pixels));
                changed = true;
            }
        }
        changed
    }

    /// **The items the last layout built** — the cards in view and the
    /// overscan — whose previews the container fetches. Pages and canvases
    /// only: a file and a folder draw no miniature yet.
    pub fn in_view(&self) -> &[DocumentId] {
        &self.in_view
    }

    /// **The pictures the cards in view show**, by content hash — what the
    /// container asks the shell to load into the image cache.
    ///
    /// Read from the previews, never from the miniatures: a miniature is laid
    /// out while drawing, and the shell asks for pictures *before* it draws.
    /// Asked from the miniatures, the frame that brought a preview found no
    /// picture, drew the placeholder, and nothing asked again until the next
    /// event — the picture appeared only after a click elsewhere.
    pub fn wanted_images(&self) -> Vec<String> {
        self.in_view
            .iter()
            .filter_map(|id| self.previews.get(id))
            .flat_map(|preview| preview.nodes.iter().filter_map(miniature::picture_of))
            .cloned()
            .collect()
    }

    /// Hand the page the previews it has: `preview_of` answers for each item.
    /// Answers whether a card will draw differently.
    pub fn set_previews(
        &mut self,
        preview_of: impl Fn(DocumentId) -> Option<Arc<DocumentPreview>>,
    ) -> bool {
        let mut changed = false;
        for item in &self.items {
            if !item.has_miniature() {
                continue;
            }
            let Some(preview) = preview_of(item.id) else {
                continue;
            };
            let same = self
                .previews
                .get(&item.id)
                .is_some_and(|had| had.revision == preview.revision);
            if !same {
                self.previews.insert(item.id, preview);
                changed = true;
            }
        }
        changed
    }

    /// The miniature for `item`, laid out now if its preview moved since.
    fn miniature_of(&mut self, item: &Item, area_w: f32) -> Option<Arc<miniature::Miniature>> {
        let preview = self.previews.get(&item.id)?.clone();
        let sheet_h = miniature::sheet_h_for(area_w.max(1.0), PREVIEW_H);
        // Kept until the document moves — or the card's shape does enough
        // that the sheet would show a different amount of the page.
        if let Some((revision, made)) = self.miniatures.get(&item.id)
            && *revision == preview.revision
            && (made.sheet_h - sheet_h).abs() < miniature::SHEET_W * 0.1
        {
            return Some(made.clone());
        }
        let started = Instant::now();
        let made = if item.kind == KIND_CANVAS {
            miniature::canvas(&mut self.engine, &preview, sheet_h)?
        } else {
            miniature::page(&mut self.engine, &preview, sheet_h)
        };
        if crate::mainview::library_debug() {
            eprintln!(
                "[library] miniature laid out in {} us ({} nodes)",
                started.elapsed().as_micros(),
                preview.nodes.len()
            );
        }
        let made = Arc::new(made);
        self.miniatures
            .insert(item.id, (preview.revision.clone(), made.clone()));
        Some(made)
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

    /// An external folder's listing has arrived (or it cannot be reached):
    /// an empty page may now say it is empty. Answers whether that changed.
    pub fn set_listed(&mut self) -> bool {
        std::mem::take(&mut self.waiting)
    }

    #[cfg(test)]
    pub fn is_waiting(&self) -> bool {
        self.waiting
    }

    #[cfg(test)]
    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn items(&self) -> &[Item] {
        &self.items
    }

    /// Where `id`'s card shows its name, in this view's coordinates, while
    /// the card is on screen: where a rename field goes.
    pub fn card_label_rect(&self, id: DocumentId) -> Option<Rect> {
        let item = self.items.iter().find(|item| item.id == id)?;
        let rect = self.frame.as_ref()?.node(Self::card_key(item))?.rect;
        Some(card_tile(&item.title, false, glyph_of(item)).label_rect(rect))
    }

    /// Lay the page out as a draw would, so a test's pointer finds its cards.
    #[cfg(test)]
    pub(crate) fn lay_out_for_test(&mut self) {
        let tree = self.tree(&ImageCache::new());
        self.frame = Some(tree.layout(
            &mut self.engine,
            &mut self.cache,
            Rect::new(0.0, 0.0, self.viewport.0, self.viewport.1),
            el::FrameCx::root(),
        ));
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

    fn grid() -> CardGrid {
        CardGrid {
            min_card_w: CARD_MIN_W,
            gap: CARD_GAP,
            card_h: card_h(),
            overscan_rows: OVERSCAN_ROWS,
        }
    }

    fn grid_layout(&self) -> GridLayout {
        let width = (self.viewport.0 - 2.0 * PAGE_PAD_W).max(0.0);
        Self::grid().layout(
            width,
            self.items.len(),
            self.scroll - self.grid_top,
            self.viewport.1,
        )
    }

    #[cfg(test)]
    fn columns_for(width: f32) -> usize {
        Self::grid()
            .layout((width - 2.0 * PAGE_PAD_W).max(0.0), 0, 0.0, 0.0)
            .columns
    }

    fn tree(&mut self, images: &ImageCache) -> el::El {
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
        // Home is the top and has none: its title is the workspace's name.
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

        let mut header = el::col("Library header").gap(Space::S1);
        if !self.is_home() {
            header = header.child(crumbs);
        }
        let header = header.child(
            el::text(name(&self.title))
                .role(theme::roles::PAGE_TITLE)
                .truncate()
                .semantics(el::Role::Heading)
                .name_text(name(&self.title)),
        );

        let layout = self.grid_layout();
        let columns = layout.columns;
        self.columns = columns;
        // **The grid builds the rows in view**, and replaces its whole
        // accessibility subtree with them (`ATTENTION.document-delete.md`):
        // a row scrolled out is not patched, it is simply not built.
        let mut grid = el::col("Library cards")
            .semantics(el::Role::List)
            .name(Label::LibraryContents);
        if self.items.is_empty() && !self.waiting {
            grid =
                grid.child(el::text(t(lang, Label::LibraryFolderEmpty)).role(theme::roles::HINT));
        }
        if layout.space_above > 0.0 {
            grid = grid.child(el::boxed("Library rows above").h(el::Length::Runtime(
                layout.space_above,
                "card rows above the view",
            )));
        }
        let built = layout.items(self.items.len());
        self.in_view = self.items[built.clone()]
            .iter()
            .filter(|item| item.disk.is_none() && item.has_miniature())
            .map(|item| item.id)
            .collect();
        self.disk_in_view = self.items[built.clone()]
            .iter()
            .filter_map(|item| {
                let disk = item.disk.as_ref()?;
                (disk.preview != DiskPreview::Icon).then(|| DiskWant {
                    id: item.id,
                    target: disk.target.clone(),
                    preview: disk.preview,
                    bytes: disk.bytes,
                    markdown: disk.markdown,
                })
            })
            .collect();
        let card_w = layout.card_w;
        let items: Vec<Item> = self.items[built.clone()].to_vec();
        for chunk in items.chunks(columns) {
            let mut row = el::row("Library card row").gap(Space::S3);
            for item in chunk {
                let miniature = self.miniature_of(item, card_w);
                let pictures = miniature
                    .as_deref()
                    .map(|made| miniature::pictures(made, card_w, images))
                    .unwrap_or_default();
                row = row.child(
                    el::leaf(
                        "Library card",
                        Card {
                            title: name(&item.title),
                            glyph: glyph_of(item),
                            selected: false,
                            miniature,
                            pictures,
                            thumbnail: self
                                .thumbnails
                                .get(&item.id)
                                .map(|(_, pixels)| pixels.clone()),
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
            grid = grid.child(row.pad_bottom(Space::S3));
        }
        if layout.space_below > 0.0 {
            grid = grid.child(el::boxed("Library rows below").h(el::Length::Runtime(
                layout.space_below,
                "card rows below the view",
            )));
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
            // **A file is chosen by a click and opened by a double-click**:
            // it opens in another app, and a single click sending the person
            // out of Koru is the surprise the Library row never made either.
            // A text file on disk opens here, as its row in the tree does.
            if !self.items[i].opens_on_click() {
                return true;
            }
        }
        self.press(hit)
    }

    /// **A right-click on a card** asks for the menu the item's row in the
    /// Library tree has (the user, 2026-12-06: "Right click should have the
    /// same context as on the pane"). The card becomes the keyboard's, as a
    /// press makes it. Anywhere else on the page, no menu.
    fn context_menu(&mut self, _: &mut WorkspaceDoc, x: f32, y: f32) -> bool {
        let Some(hit) = self.frame.as_ref().and_then(|f| f.hit_at(x, y)) else {
            return false;
        };
        let Some(i) = self.items.iter().position(|i| Self::card_key(i) == hit) else {
            return false;
        };
        self.focus = Some(i);
        self.pending = Some(Request::Menu(self.items[i].clone()));
        true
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

    fn mouse_double_click(&mut self, _: &WorkspaceDoc, x: f32, y: f32) -> bool {
        let Some(hit) = self.frame.as_ref().and_then(|f| f.hit_at(x, y)) else {
            return false;
        };
        // The file a click only chose. Anything else opened on the first
        // click, and opening it again would be a second tab's worth of work.
        match self.items.iter().find(|i| Self::card_key(i) == hit) {
            Some(item) if !item.opens_on_click() => {
                self.pending = Some(Request::Open(item.clone()));
                true
            }
            _ => false,
        }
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
        // Colours and fonts are baked into a miniature's scene.
        self.miniatures.clear();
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
        self.root
    }

    fn draw(
        &mut self,
        scene: &mut Scene,
        _: &koru_workspace::Workspace,
        images: &ImageCache,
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
        let tree = self.tree(images);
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
        if let Some(grid) = frame.rect_of("Library cards") {
            self.grid_top = grid.y + self.scroll;
        }
        self.frame = Some(frame);
    }
}

#[cfg(test)]
mod tests;
