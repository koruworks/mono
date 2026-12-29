// SPDX-License-Identifier: MPL-2.0

//! What a Frond is let read, made from what the window was told: the
//! workspace's pages and folders, in Koru's own order, and the language.

use std::collections::{HashMap, HashSet};

use koru_core::DocumentId;
use koru_core::explore::{ExploreEntry, KIND_DOCUMENT, KIND_FOLDER};
use koru_frond_runtime::{DocumentKind, DocumentRow, FrondWorkspaceSnapshot, WorkspaceInfo};
use koru_i18n::{Key, Lang, t};

/// The words a Frond can ask Koru for by name.
const HOST_LABELS: [(&str, Key); 1] = [("untitled", Key::DocUntitled)];

fn kind_of(entry: &ExploreEntry) -> Option<DocumentKind> {
    match entry.kind.as_str() {
        KIND_DOCUMENT => Some(DocumentKind::Page),
        KIND_FOLDER => Some(DocumentKind::Folder),
        _ => None,
    }
}

pub(super) fn snapshot(
    workspace: WorkspaceInfo,
    entries: &[ExploreEntry],
    trashed: &[ExploreEntry],
    lang: Lang,
) -> FrondWorkspaceSnapshot {
    let by_id: HashMap<DocumentId, &ExploreEntry> =
        entries.iter().map(|entry| (entry.id, entry)).collect();
    // A page kept under something that is not listed here, a file's note say,
    // stands under the nearest thing above it that is.
    let listed_parent = |entry: &ExploreEntry| {
        let mut seen = HashSet::from([entry.id]);
        let mut at = entry.parent;
        while let Some(id) = at {
            let parent = by_id.get(&id)?;
            if !seen.insert(id) {
                return None;
            }
            if kind_of(parent).is_some() {
                return Some(id.to_storage());
            }
            at = parent.parent;
        }
        None
    };
    FrondWorkspaceSnapshot {
        workspace,
        documents: entries
            .iter()
            .filter_map(|entry| {
                Some(DocumentRow {
                    id: entry.id.to_storage(),
                    parent_id: listed_parent(entry),
                    ordinal: entry.ordinal,
                    title: entry.title.clone(),
                    kind: kind_of(entry)?,
                })
            })
            .collect(),
        trashed: trashed.iter().map(|entry| entry.id.to_storage()).collect(),
        locale: lang.tag().to_owned(),
        rtl: lang.is_rtl(),
        host_labels: HOST_LABELS
            .iter()
            .map(|(token, key)| (*token, t(lang, *key).to_owned()))
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use koru_core::explore::KIND_FILE;

    fn entry(parent: Option<DocumentId>, title: &str, kind: &str) -> ExploreEntry {
        ExploreEntry {
            id: DocumentId::new(),
            parent,
            ordinal: 0,
            title: title.into(),
            kind: kind.into(),
            mime: None,
            note: None,
            trashed_at: None,
            trashed_by: None,
        }
    }

    #[test]
    fn pages_and_folders_only_and_a_page_under_a_file_keeps_a_place() {
        let folder = entry(None, "Folder", KIND_FOLDER);
        let file = entry(Some(folder.id), "scan.pdf", KIND_FILE);
        let page = entry(Some(file.id), "About the scan", KIND_DOCUMENT);
        let gone = entry(None, "Gone", KIND_DOCUMENT);
        let made = snapshot(
            WorkspaceInfo::default(),
            &[folder.clone(), file, page.clone()],
            std::slice::from_ref(&gone),
            Lang::Ar,
        );
        let rows: Vec<_> = made
            .documents
            .iter()
            .map(|row| (row.id.clone(), row.parent_id.clone(), row.kind))
            .collect();
        assert_eq!(
            rows,
            [
                (folder.id.to_storage(), None, DocumentKind::Folder),
                (
                    page.id.to_storage(),
                    Some(folder.id.to_storage()),
                    DocumentKind::Page
                ),
            ]
        );
        assert!(made.trashed.contains(&gone.id.to_storage()));
        assert_eq!((made.locale.as_str(), made.rtl), ("ar", true));
    }
}
