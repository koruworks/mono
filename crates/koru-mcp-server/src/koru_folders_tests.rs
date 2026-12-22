// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::test_support::MemoryStore;

/// **A workspace's Koru folders are listed, empty ones included.** Before,
/// an agent could only guess at folders from the `parent` of the pages in
/// them: an empty folder was invisible and no folder had a name. `documents`
/// is still pages only, so nothing that read it changes.
#[test]
fn list_documents_names_the_workspace_folders_and_keeps_documents_as_pages() {
    let store = MemoryStore::new();
    let research = store.add_document(koru_core::explore::KIND_FOLDER, "Research", "");
    let empty = store.add_document(koru_core::explore::KIND_FOLDER, "Someday", "");
    let page = store.add_document(koru_core::explore::KIND_DOCUMENT, "Findings", "A line");
    let loose = store.add_document(koru_core::explore::KIND_DOCUMENT, "Inbox", "A line");
    store.add_document(koru_core::explore::KIND_FILE, "scan.pdf", "");
    {
        let mut entries = store.entries.lock().unwrap();
        // A folder inside a folder, and a page inside the first.
        entries.iter_mut().find(|e| e.id == empty).unwrap().parent = Some(research);
        entries.iter_mut().find(|e| e.id == page).unwrap().parent = Some(research);
    }
    let listed = store
        .backend()
        .invoke(
            &RequestContext::local(),
            "list_documents",
            json!({ "workspace_id": store.workspace().to_storage() }),
        )
        .unwrap();
    let ids = |key: &str| {
        listed[key]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["id"].as_str().unwrap().to_owned())
            .collect::<std::collections::BTreeSet<_>>()
    };
    assert_eq!(
        ids("folders"),
        [research, empty].iter().map(|id| id.to_storage()).collect()
    );
    assert_eq!(
        ids("documents"),
        [page, loose].iter().map(|id| id.to_storage()).collect()
    );
    let entry = |key: &str, id: StoreDocumentId| {
        listed[key]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == id.to_storage())
            .unwrap()
            .clone()
    };
    // A folder is read as a page is: its name, its kind and where it sits.
    assert_eq!(entry("folders", research)["title"], "Research");
    assert_eq!(entry("folders", research)["kind"], "folder");
    assert!(entry("folders", research).get("parent").is_none());
    assert_eq!(entry("folders", empty)["parent"], research.to_storage());
    assert_eq!(entry("documents", page)["parent"], research.to_storage());
    assert!(entry("documents", loose).get("parent").is_none());
}
