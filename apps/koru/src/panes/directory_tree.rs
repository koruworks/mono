// SPDX-License-Identifier: MPL-2.0

//! **An external folder is a row like any other** (the user's 2026-12-02
//! note): a disk folder attached to the workspace, and what is inside it, are
//! rows of the Library's one tree, the same height, chevron and keyboard as a
//! page or a Koru folder. Only colour says it lives on disk:
//! [`EXTERNAL_FOLDER_ACCENT`].
//!
//! This module holds what the window knows about those rows — the flattened
//! listing [`Tree::rows`], whether this build can attach folders at all, and
//! what a press on one means ([`action_for`], [`menu_for`]). The tree draws
//! them (`ExploreView`), and the window performs every [`Action`] on a worker.
//! A row's target is never a document node.
use koru_api_client::directory_roots::{DirectoryEntryKind, DirectoryTarget};

/// The accent an external folder wears — its row's folder glyph in the tree
/// and its entry in the Library's `+` — so a folder on disk reads apart from a
/// Koru folder by colour alone (the user's 2026-12-02 note).
pub const EXTERNAL_FOLDER_ACCENT: &str = "blue";

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Add,
    Toggle(DirectoryTarget),
    Open(DirectoryTarget),
    OpenInApp(DirectoryTarget),
    RootMenu(DirectoryTarget, (f32, f32)),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub target: DirectoryTarget,
    pub name: String,
    pub depth: usize,
    pub kind: DirectoryEntryKind,
    pub expanded: bool,
    pub available: bool,
}

/// The attached folders of the workspace in front, flattened in tree order
/// (each expanded folder followed by its listing).
#[derive(Default)]
pub struct Tree {
    /// Whether the folder's entries may be renamed, moved or removed.
    pub can_mutate: bool,
    /// A workspace is in front.
    pub enabled: bool,
    /// This build can attach disk folders (the Library's `+` offers it).
    pub available: bool,
    pub rows: Vec<Row>,
}

impl Tree {
    pub fn set_rows(&mut self, rows: Vec<Row>) {
        self.rows = rows;
    }
}

/// What a press, Enter or a screen reader's invoke on `row` does: a folder
/// opens or shuts, a file opens, a link — and anything inside a folder that
/// is no longer there — opens in the system's own app.
pub fn action_for(row: &Row) -> Option<Action> {
    if !row.available {
        return (row.kind != DirectoryEntryKind::Directory)
            .then(|| Action::OpenInApp(row.target.clone()));
    }
    Some(match row.kind {
        DirectoryEntryKind::Directory => Action::Toggle(row.target.clone()),
        DirectoryEntryKind::File => Action::Open(row.target.clone()),
        DirectoryEntryKind::Link => Action::OpenInApp(row.target.clone()),
    })
}

/// The menu `row` raises at `at`, if it has one: an attached folder always
/// does (remove it, open it in the system's app); an entry inside one only
/// where its files may be changed and the folder is reachable.
pub fn menu_for(row: &Row, can_mutate: bool, at: (f32, f32)) -> Option<Action> {
    (row.depth == 0 || (can_mutate && row.available))
        .then(|| Action::RootMenu(row.target.clone(), at))
}

#[cfg(test)]
mod tests;
