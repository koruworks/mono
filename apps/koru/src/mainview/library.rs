// SPDX-License-Identifier: MPL-2.0

//! **The container's half of the Library** (Library PLAN.final §5.1–§5.3):
//! which document tab is a folder, how a folder is made, what a folder page is
//! fed, and what its cards ask for.
//!
//! A folder is an ordinary document under the manifest kind [`KIND_FOLDER`],
//! opened as a canvas is: every door that builds a document tab asks
//! `MainView::document_view`, which builds a [`LibraryPage`] for a folder, and
//! the tab persists as `TabRef::Document`. The page is host-fed — it reads no
//! manifest of its own — so this file is where it gets its title, its path and
//! its children, once per listing push.
//!
//! Kept out of `mod.rs`, which gets one-line arms that call in here.

use koru_core::explore::{ExploreEntry, KIND_CANVAS, KIND_DOCUMENT, KIND_FILE, KIND_FOLDER};
use koru_core::schema::WorkspaceDoc;
use koru_core::{DocumentId, NodeId};
use koru_workspace::Workspace;
use koru_workspace_host::{PaneRequest, View};

use super::MainView;

mod previews;
pub(super) use previews::LibraryPreviews;

/// `KORU_LIBRARY_DEBUG`: the Library's fetches, cache and miniature timings.
pub(crate) fn library_debug() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| koru_env::switch(koru_env::name::KORU_LIBRARY_DEBUG))
}
use super::new_document::NewDocument;
use super::tab::TabView;
use crate::library_page::{Item, LibraryPage, Request};

/// The kinds a folder page shows: everything a person files.
fn shown_in_a_folder(kind: &str) -> Option<&'static str> {
    match kind {
        KIND_DOCUMENT => Some(KIND_DOCUMENT),
        KIND_CANVAS => Some(KIND_CANVAS),
        KIND_FILE => Some(KIND_FILE),
        KIND_FOLDER => Some(KIND_FOLDER),
        _ => None,
    }
}

impl MainView {
    fn listed_entry(&self, document: DocumentId) -> Option<&ExploreEntry> {
        self.entries.as_ref()?.iter().find(|e| e.id == document)
    }

    /// Whether the listing this window was last handed names `document` as a
    /// folder.
    pub(super) fn is_folder_document(&self, document: DocumentId) -> bool {
        self.listed_entry(document)
            .is_some_and(|entry| entry.kind == KIND_FOLDER)
    }

    /// Whether the listing names this Library row as a **file** — asked of
    /// the listing rather than the drawn rows, which may not be rebuilt yet.
    pub(super) fn is_listed_file(&self, node: NodeId) -> bool {
        self.listed_entry(DocumentId::from_uuid(node.as_uuid()))
            .is_some_and(|entry| entry.kind == KIND_FILE)
    }

    /// **The folder whose page is in front**, where a new or imported item
    /// lands (PLAN.final Q6); `None` files it at the root.
    pub(super) fn folder_in_front(&self) -> Option<DocumentId> {
        match &self.tabs().active_tab().view {
            TabView::Library(page) => page.folder,
            _ => None,
        }
    }

    /// *New folder…*: ask for its name, then make it where the person is.
    pub(super) fn new_folder(&mut self) -> bool {
        self.menu = None;
        if self.new_document.is_some() {
            return false;
        }
        let parent = self.folder_in_front();
        self.new_document = Some(NewDocument::library_folder(&mut self.engine, parent));
        true
    }

    /// **The cards' previews, each maintenance pass**: take what has arrived,
    /// ask for what the folder in front has in view, and hand every folder
    /// page the previews it has. A folder coming to the front asks again, so
    /// a page edited elsewhere shows its new first screen. Nothing here waits.
    pub(super) fn maintain_library_previews(&mut self) -> bool {
        let mut changed = self.library_previews.poll();
        let front = match &self.tabs().active_tab().view {
            TabView::Library(page) => Some((page.folder, page.in_view().to_vec())),
            _ => None,
        };
        if front.as_ref().map(|(folder, _)| *folder) != self.library_front {
            self.library_front = front.as_ref().map(|(folder, _)| *folder);
            self.library_previews.refresh();
        }
        if let Some((_, wanted)) = front {
            self.library_previews.want(&wanted);
        }
        let previews = &self.library_previews;
        for (_, group) in self.panes.iter_groups_mut() {
            for tab in group.tabs_mut().iter_mut() {
                if let TabView::Library(page) = &mut tab.view {
                    changed |= page.set_previews(|id| previews.get(id));
                }
            }
        }
        changed
    }

    /// **The pictures the folder pages' cards show and nobody has asked the
    /// shell for yet** — each once per workspace; the shell keeps loading it
    /// from then on.
    pub(super) fn library_wanted_images(&mut self) -> Vec<String> {
        let workspace = self.current_workspace();
        let mut wanted = Vec::new();
        for (_, group) in self.panes.iter_groups() {
            for tab in group.tabs().iter() {
                if let TabView::Library(page) = &tab.view {
                    for hash in page.wanted_images() {
                        if self.library_images_asked.insert((workspace, hash.clone())) {
                            wanted.push(hash);
                        }
                    }
                }
            }
        }
        wanted
    }

    /// The Library `+` menu, hung under the button.
    pub(super) fn open_library_add_menu(&mut self, at: (f32, f32)) -> bool {
        let items = super::context_menu::library_add_items(self.explore.directory_tree.available);
        let mut menu = super::context_menu::ContextMenu::new(
            &mut self.engine,
            super::context_menu::MenuSubject::NewTab,
            at,
            items,
        );
        let enabled = self.enabled_items(&menu);
        menu.step(&enabled, 1);
        self.menu = Some(menu);
        true
    }

    /// *Document* from the Library `+`: a page inside the folder whose page
    /// is in front (Q6), else the ordinary new page.
    pub(super) fn new_document_here(&mut self) -> bool {
        match self.folder_in_front() {
            Some(parent) => self.ask_pane(PaneRequest::CreateDocumentIn {
                parent,
                title: String::new(),
            }),
            None => self.new_tab(),
        }
    }

    /// The folder page for `document`, already holding what the listing says
    /// is in it.
    pub(super) fn library_view(&self, document: DocumentId, root: NodeId) -> TabView {
        let mut page = LibraryPage::new(document, root);
        let (title, path, items) = self.folder_contents(Some(document));
        page.set_contents(self.library_root_label(), title, path, items);
        TabView::Library(Box::new(page))
    }

    /// [`library_view`](Self::library_view) for a tab coming back from the
    /// session file, when the workspace's own manifest says it is a folder.
    pub(super) fn restored_folder(
        &self,
        workspace: &Workspace,
        root: NodeId,
        document: DocumentId,
    ) -> Option<TabView> {
        let folder = match self.listed_entry(document) {
            Some(entry) => entry.kind == KIND_FOLDER,
            None => workspace
                .document_kind(document)
                .is_some_and(|kind| kind == KIND_FOLDER),
        };
        folder.then(|| self.library_view(document, root))
    }

    /// **Home** in a tab: the cards of the workspace's top level, under the
    /// workspace's name.
    pub(super) fn library_home_tab(&self) -> super::Tab {
        let mut page = LibraryPage::home();
        let (title, path, items) = self.folder_contents(None);
        page.set_contents(self.library_root_label(), title.clone(), path, items);
        let mut tab = super::Tab::welcome();
        tab.view = TabView::Library(Box::new(page));
        tab.label = title;
        tab
    }

    /// The first step of a folder page's path: the open workspace's name.
    fn library_root_label(&self) -> String {
        self.explore
            .current_workspace_name()
            .unwrap_or_default()
            .to_owned()
    }

    /// A folder's title, the folders above it (outermost first) and what it
    /// holds in the manifest's order, read off the listing.
    fn folder_contents(
        &self,
        folder: Option<DocumentId>,
    ) -> (String, Vec<(DocumentId, String)>, Vec<Item>) {
        let Some(entries) = self.entries.as_ref() else {
            let title = folder.map_or_else(|| self.library_root_label(), |_| String::new());
            return (title, Vec::new(), Vec::new());
        };
        let by_id: std::collections::HashMap<DocumentId, &ExploreEntry> =
            entries.iter().map(|e| (e.id, e)).collect();
        // Home's title is the workspace's name.
        let title = match folder {
            Some(folder) => by_id
                .get(&folder)
                .map(|e| e.title.clone())
                .unwrap_or_default(),
            None => self.library_root_label(),
        };
        let mut path = Vec::new();
        let mut above = folder
            .and_then(|folder| by_id.get(&folder))
            .and_then(|e| e.parent);
        // Bounded by the listing: a parent chain is data, and a cycle must
        // not hang the window.
        for _ in 0..entries.len() {
            let Some(id) = above else { break };
            let Some(entry) = by_id.get(&id) else { break };
            path.push((id, entry.title.clone()));
            above = entry.parent;
        }
        path.reverse();
        let items = entries
            .iter()
            .filter(|e| e.parent == folder && e.trashed_at.is_none())
            .filter_map(|e| {
                Some(Item {
                    id: e.id,
                    title: e.title.clone(),
                    kind: shown_in_a_folder(&e.kind)?,
                    mime: e.mime.clone(),
                })
            })
            .collect();
        (title, path, items)
    }

    /// **Every open folder page is handed the new listing** — its title, its
    /// path and its children — and answers whether it changed, so a push that
    /// moved nothing in a folder costs that folder nothing. Called from
    /// `set_entries`; answers whether anything drawn changed.
    pub(super) fn refresh_library_pages(&mut self) -> bool {
        let mut folders = Vec::new();
        for (_, group) in self.panes.iter_groups() {
            for tab in group.tabs().iter() {
                if let TabView::Library(page) = &tab.view {
                    folders.push(page.folder);
                }
            }
        }
        if folders.is_empty() {
            return false;
        }
        let contents: std::collections::HashMap<Option<DocumentId>, _> = folders
            .into_iter()
            .map(|folder| (folder, self.folder_contents(folder)))
            .collect();
        let root = self.library_root_label();
        let mut changed = false;
        for (_, group) in self.panes.iter_groups_mut() {
            for tab in group.tabs_mut().iter_mut() {
                if let TabView::Library(page) = &mut tab.view
                    && let Some((title, path, items)) = contents.get(&page.folder).cloned()
                {
                    changed |= page.set_contents(root.clone(), title, path, items);
                }
            }
        }
        changed
    }

    /// **Tabs built before the listing knew they were folders become folder
    /// pages when it does** — `adopt_canvas_kinds`'s rule for a folder. A tab
    /// opened before the listing that names the kind arrived was built as a
    /// page over the folder's title root; it keeps its place and only what it
    /// is looked at through changes. Called from `set_entries`.
    pub(super) fn adopt_folder_kinds(&mut self) {
        let Some(entries) = self.entries.as_ref() else {
            return;
        };
        let folders: std::collections::HashSet<DocumentId> = entries
            .iter()
            .filter(|entry| entry.kind == KIND_FOLDER)
            .map(|entry| entry.id)
            .collect();
        if folders.is_empty() {
            return;
        }
        let mut adopt = Vec::new();
        for (path, group) in self.panes.iter_groups() {
            for (index, tab) in group.tabs().iter().enumerate() {
                let Some(document) = tab.document.filter(|d| folders.contains(d)) else {
                    continue;
                };
                if tab.draft.is_some() || tab.whats_new.is_some() {
                    continue;
                }
                let TabView::Leaf(leaf) = &tab.view else {
                    continue;
                };
                if let Some(root) = View::document_root(leaf) {
                    adopt.push((path.clone(), index, document, root));
                }
            }
        }
        if adopt.is_empty() {
            return;
        }
        for (path, index, document, root) in adopt {
            let view = self.library_view(document, root);
            if let Some(tab) = self
                .panes
                .group_mut(&path)
                .and_then(|group| group.tabs_mut().get_mut(index))
            {
                tab.view = view;
                tab.invalidate_size();
            }
        }
        self.mark_tab_widths_stale();
    }

    /// **What a folder page's card asked for**, answered the way the Library
    /// row would: a page, a canvas or a folder opens in a tab, a file in its
    /// app. Drained with the Trash's and the canvas's asks.
    pub(super) fn drain_library_request(&mut self, ws: &WorkspaceDoc) -> bool {
        let request = match &mut self.tabs_mut().active_mut().view {
            TabView::Library(page) => page.take_request(),
            _ => None,
        };
        match request {
            Some(Request::Open(item)) if item.kind == KIND_FILE => {
                self.ask_pane(PaneRequest::OpenFile(item.id))
            }
            Some(Request::Open(item)) => {
                self.open_from_explore(ws, NodeId::from_uuid(item.id.as_uuid()))
            }
            Some(Request::OpenFolder(folder)) => {
                self.open_from_explore(ws, NodeId::from_uuid(folder.as_uuid()))
            }
            // The row's own menu, built the way the tree builds it, so a
            // card and its row can never offer different things.
            Some(Request::Menu(item)) => {
                let node = NodeId::from_uuid(item.id.as_uuid());
                let opened = self.open_node_menu(vec![node], self.pointer, false);
                self.card_menu = opened;
                opened
            }
            None => false,
        }
    }
}

#[cfg(test)]
mod tests;
