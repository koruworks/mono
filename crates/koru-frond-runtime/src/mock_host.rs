// SPDX-License-Identifier: MPL-2.0

//! A workspace made up in memory, for running a Frond with no Koru around it.
//! The same content every time: the tests and `--frond-check` both rely on it.

use crate::host_data::{DocumentKind, DocumentRow, FrondWorkspaceSnapshot, WorkspaceInfo};

pub struct FrondMockHost {
    documents: Vec<DocumentRow>,
}

/// How many pages [`FrondMockHost::rich`] has.
pub const RICH_PAGES: u32 = 40;

/// A listing as it is put together: each row gets the next place under what
/// it is in.
#[derive(Default)]
struct Made {
    documents: Vec<DocumentRow>,
    ordinals: std::collections::HashMap<Option<String>, u32>,
    pages: u32,
}

impl Made {
    fn add(&mut self, id: String, parent: Option<&str>, title: &str, kind: DocumentKind) {
        let parent = parent.map(str::to_owned);
        let ordinal = self.ordinals.entry(parent.clone()).or_default();
        self.documents.push(DocumentRow {
            id,
            parent_id: parent,
            ordinal: *ordinal,
            title: title.to_owned(),
            kind,
        });
        *ordinal += 1;
    }

    /// The next page, and its id.
    fn page(&mut self, parent: Option<&str>, title: &str) -> String {
        self.pages += 1;
        let id = format!("page-{}", self.pages);
        self.add(id.clone(), parent, title, DocumentKind::Page);
        id
    }

    fn folder(&mut self, number: u32, parent: Option<&str>, title: &str) {
        self.add(
            format!("folder-{number}"),
            parent,
            title,
            DocumentKind::Folder,
        );
    }
}

impl FrondMockHost {
    /// One folder with a page in it, and a page beside them.
    pub fn small() -> Self {
        let row = |id: &str, parent: Option<&str>, ordinal, title: &str, kind| DocumentRow {
            id: id.into(),
            parent_id: parent.map(Into::into),
            ordinal,
            title: title.into(),
            kind,
        };
        Self {
            documents: vec![
                row("folder-1", None, 0, "Field notes", DocumentKind::Folder),
                row(
                    "page-1",
                    Some("folder-1"),
                    0,
                    "Interviews",
                    DocumentKind::Page,
                ),
                row("page-2", None, 1, "Reading list", DocumentKind::Page),
            ],
        }
    }

    /// **More than most workspaces have**, so that an app that passes over
    /// it is not one that only works over three rows: folders inside
    /// folders, forty pages, a title that is very long, one that is empty,
    /// titles in other scripts and with marks a careless script trips on,
    /// two folders with one name, and a folder with nothing in it.
    ///
    /// `folder-1`, `page-1` and `page-2` are where [`Self::small`] has them.
    pub fn rich() -> Self {
        let mut made = Made::default();
        made.folder(1, None, "Field notes");
        made.page(Some("folder-1"), "Interviews");
        made.page(None, "Reading list");
        made.folder(2, Some("folder-1"), "Archive");
        made.folder(3, Some("folder-2"), "2019");
        made.page(Some("folder-3"), "");
        made.page(
            Some("folder-3"),
            &"A title that goes on for much longer than any column is wide ".repeat(5),
        );
        // Two folders a person called the same thing.
        made.folder(4, None, "Projects");
        for number in 1..=10 {
            made.page(Some("folder-4"), &format!("Project plan {number}"));
        }
        made.folder(5, None, "Projects");
        for title in [
            "مذكرات الاجتماع",
            "会議メモ",
            "Überblick: Größe & Maße",
            "Título com acentuação",
            "<b>not markup</b>",
            "Quote \"and\" 'apostrophe' \\ slash",
            "Launch 🚀 notes",
            "  spaces around  ",
        ] {
            made.page(Some("folder-5"), title);
        }
        made.folder(6, None, "Nothing in here");
        // A page that holds pages.
        let handbook = made.page(None, "Handbook");
        for number in 1..=4 {
            made.page(Some(&handbook), &format!("Chapter {number}"));
        }
        while made.pages < RICH_PAGES {
            made.page(None, &format!("Note {}", made.pages + 1));
        }
        Self {
            documents: made.documents,
        }
    }

    /// `count` pages side by side.
    pub fn flat(count: u32) -> Self {
        Self {
            documents: (0..count)
                .map(|n| DocumentRow {
                    id: format!("page-{n}"),
                    parent_id: None,
                    ordinal: n,
                    title: format!("Page {n}"),
                    kind: DocumentKind::Page,
                })
                .collect(),
        }
    }

    pub fn empty() -> Self {
        Self {
            documents: Vec::new(),
        }
    }

    pub fn snapshot(&self) -> FrondWorkspaceSnapshot {
        FrondWorkspaceSnapshot {
            workspace: WorkspaceInfo {
                id: "workspace-1".into(),
                name: "Research".into(),
            },
            documents: self.documents.clone(),
            trashed: ["page-9".to_owned()].into(),
            locale: "en".into(),
            rtl: false,
            host_labels: Vec::new(),
        }
    }
}
