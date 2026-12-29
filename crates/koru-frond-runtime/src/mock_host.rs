// SPDX-License-Identifier: MPL-2.0

//! A workspace made up in memory, for running a Frond with no Koru around it.
//! The same content every time: the tests and `--frond-check` both rely on it.

use crate::host_data::{DocumentKind, DocumentRow, FrondWorkspaceSnapshot, WorkspaceInfo};

pub struct FrondMockHost {
    documents: Vec<DocumentRow>,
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
