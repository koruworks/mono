// SPDX-License-Identifier: MPL-2.0

use std::sync::{Arc, Mutex};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use koru_store_core::ids::{DocumentId, WorkspaceId};
use koru_store_core::service::Store;
use koru_store_core::{Locale, Scope, Timestamp};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use koru_store_wire::FileLocality;
use tower::ServiceExt;

use super::WorkspaceUsageService;
use crate::{AppState, auth::Caller};

fn at() -> Timestamp {
    Timestamp::from_millis(1_770_000_000_000)
}

/// The projection's pairing of a file with its content hash, as a test sets it.
#[derive(Default)]
struct Index(Mutex<Vec<(DocumentId, String)>>);

impl WorkspaceUsageService for Index {
    fn live_file_blob_hashes(&self, _: WorkspaceId) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    fn file_blob_hashes(&self, _: WorkspaceId) -> Result<Vec<(DocumentId, String)>, String> {
        Ok(self.0.lock().unwrap().clone())
    }
}

async fn ask(state: &Arc<AppState>, workspace: WorkspaceId, scope: Scope) -> (StatusCode, Vec<u8>) {
    let mut request = Request::get(format!("/v1/workspaces/{workspace}/file-locality"))
        .body(Body::empty())
        .unwrap();
    request.extensions_mut().insert(Caller {
        scopes: vec![scope],
        label: "test".into(),
    });
    let response = crate::router_for_trusted_requests(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    (
        status,
        to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
}

/// **One request says which files are elsewhere, and guesses nothing.** A
/// file whose bytes are here is in neither list, one whose bytes are not is
/// `remote`, and one the index has not reached is `unindexed`. A page and a
/// binned file are not files to ask about.
#[tokio::test]
async fn one_request_sorts_the_listed_files_and_guesses_nothing() {
    // On disk: a Store kept in memory holds no file bytes.
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(
        SqliteCatalog::open(&dir.path().join("catalog.db")).unwrap(),
        SqliteBackend::new(dir.path()),
    )
    .unwrap();
    let profile = store
        .create_profile("Owner", None, None, Locale::default(), at())
        .unwrap();
    let workspace = store
        .create_workspace(profile.id, "Files", at())
        .unwrap()
        .id;
    let file = |store: &mut Store<_, _>, title: &str, kind: &str| {
        store
            .create_document(workspace, title, kind, None, None, at())
            .unwrap()
            .0
    };
    let held = file(&mut store, "held.pdf", "file");
    let elsewhere = file(&mut store, "elsewhere.pdf", "file");
    let unindexed = file(&mut store, "new.pdf", "file");
    let binned = file(&mut store, "binned.pdf", "file");
    let page = file(&mut store, "Page", "page");
    store
        .trash_document_entry(workspace, binned, at(), None)
        .unwrap();
    let here = store
        .put_blob(
            workspace,
            b"held bytes",
            "application/pdf",
            None,
            at(),
            None,
        )
        .unwrap();
    let state = Arc::new(AppState::new(
        store,
        "<memory>".into(),
        "file-locality-test".into(),
        at().millis(),
    ));

    // Without an index nothing is known, and nothing is called remote.
    let (status, body) = ask(&state, workspace, Scope::ReadDocuments).await;
    assert_eq!(status, StatusCode::OK);
    let answer: FileLocality = serde_json::from_slice(&body).unwrap();
    assert!(answer.remote.is_empty());
    assert_eq!(answer.unindexed.len(), 3);

    let index = Arc::new(Index::default());
    *index.0.lock().unwrap() = vec![
        (held, here.hash.to_string()),
        (elsewhere, "blake3:not-on-this-device".into()),
        (binned, "blake3:not-on-this-device".into()),
        (page, "blake3:not-on-this-device".into()),
    ];
    assert!(state.set_workspace_usage_service(index));
    let (status, body) = ask(&state, workspace, Scope::ReadDocuments).await;
    assert_eq!(status, StatusCode::OK);
    let answer: FileLocality = serde_json::from_slice(&body).unwrap();
    assert_eq!(answer.remote, vec![elsewhere]);
    assert_eq!(answer.unindexed, vec![unindexed]);
}

#[tokio::test]
async fn the_question_needs_the_read_scope() {
    let store = Store::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let state = Arc::new(AppState::new(
        store,
        "<memory>".into(),
        "file-locality-test".into(),
        at().millis(),
    ));
    let (status, _) = ask(&state, WorkspaceId::new(), Scope::EditDocuments).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}
