// SPDX-License-Identifier: MPL-2.0

use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use koru_store_core::{Scope, service::Store};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use std::sync::atomic::{AtomicUsize, Ordering};
use tower::ServiceExt;

struct Service {
    calls: AtomicUsize,
    outcome: AtomicUsize,
}
impl ScopedBlobService for Service {
    fn read(
        &self,
        _: WorkspaceId,
        _: DocumentId,
        hash: BlobHash,
        request: BlobRequest,
    ) -> ScopedBlobFuture<'_> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let outcome = self.outcome.load(Ordering::SeqCst);
        Box::pin(async move {
            if outcome == 1 {
                return Ok(Err(Error::new(
                    Code::StorageFailed,
                    "private fixture object path",
                )));
            }
            if outcome == 2 {
                return Err(Error::bare(Code::Forbidden));
            }
            Ok(Ok(match request {
                BlobRequest::Presence => BlobValue::Presence {
                    hash,
                    available: outcome != 3,
                },
                BlobRequest::Range { offset, length } => BlobValue::Range {
                    hash,
                    offset,
                    bytes: if outcome == 3 {
                        None
                    } else {
                        Some(b"bytes"[..length.min(5)].to_vec())
                    },
                },
            }))
        })
    }
}
fn fixture() -> (Arc<AppState>, Arc<Service>, String) {
    let store = Store::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let state = Arc::new(AppState::new(
        store,
        "memory".into(),
        "scoped blob route".into(),
        1,
    ));
    let service = Arc::new(Service {
        calls: AtomicUsize::new(0),
        outcome: AtomicUsize::new(0),
    });
    assert!(state.set_scoped_blob_service(service.clone()));
    let (token, _) = state.mint_session("fixture", vec![Scope::ReadDocuments]);
    (state, service, token)
}
fn hash() -> BlobHash {
    BlobHash::parse(&format!("b3:{}", "ab".repeat(32))).unwrap()
}
fn path(workspace: WorkspaceId) -> String {
    format!("/v1/workspaces/{workspace}/blobs/{}", hash().as_str())
}
async fn get(state: Arc<AppState>, token: &str, path: String) -> Response {
    crate::router(state)
        .oneshot(
            Request::builder()
                .uri(path)
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn actual_get_checks_scope_and_closed_query_before_calling_scoped_port() {
    let (state, service, token) = fixture();
    let (denied, _) = state.mint_session("denied", vec![]);
    let document = DocumentId::new();
    let base = path(WorkspaceId::new());
    assert_eq!(
        get(
            state.clone(),
            &denied,
            format!("{base}?resource={document}&mode=presence")
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
    for query in [
        format!("resource={document}"),
        "mode=presence".into(),
        format!("resource={document}&mode=range&offset=0"),
        format!("resource={document}&mode=range&offset=0&length=0"),
        format!("resource={document}&mode=presence&actor=spoof"),
        format!(
            "resource={document}&mode=range&offset=0&length={}",
            MAX_RANGE + 1
        ),
    ] {
        assert_eq!(
            get(state.clone(), &token, format!("{base}?{query}"))
                .await
                .status(),
            StatusCode::BAD_REQUEST,
            "{query}"
        );
    }
    assert_eq!(service.calls.load(Ordering::SeqCst), 0);
    let legacy = get(state, &token, base).await;
    assert_eq!(legacy.status(), StatusCode::NOT_FOUND);
    assert!(!legacy.headers().contains_key(SCOPED_BLOB_VERSION_HEADER));
    assert_eq!(service.calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn actual_get_marks_only_exact_scoped_presence_and_bounded_range_responses() {
    let (state, _, token) = fixture();
    let document = DocumentId::new();
    let base = path(WorkspaceId::new());
    let presence = get(
        state.clone(),
        &token,
        format!("{base}?resource={document}&mode=presence"),
    )
    .await;
    assert_eq!(presence.status(), StatusCode::OK);
    assert_eq!(presence.headers()[SCOPED_BLOB_VERSION_HEADER], "1");
    assert_eq!(
        presence.headers()[SCOPED_BLOB_RESOURCE_HEADER],
        document.to_storage()
    );
    assert_eq!(presence.headers()[SCOPED_BLOB_HASH_HEADER], hash().as_str());
    assert_eq!(
        presence.headers()[axum::http::header::CONTENT_TYPE],
        "application/json"
    );
    let body = to_bytes(presence.into_body(), MAX_SHARED_BLOB_PRESENCE_REPLY_BYTES)
        .await
        .unwrap();
    let decoded: SharedBlobPresence = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        decoded,
        SharedBlobPresence {
            hash: hash(),
            available: true
        }
    );
    let range = get(
        state,
        &token,
        format!("{base}?resource={document}&mode=range&offset=7&length=3"),
    )
    .await;
    assert_eq!(range.status(), StatusCode::OK);
    assert_eq!(
        range.headers()[axum::http::header::CONTENT_TYPE],
        "application/octet-stream"
    );
    assert_eq!(
        to_bytes(range.into_body(), 3).await.unwrap().as_ref(),
        b"byt"
    );
}

#[tokio::test]
async fn authorized_absence_and_io_error_remain_distinct_without_private_details_or_fallback() {
    let (state, service, token) = fixture();
    let document = DocumentId::new();
    let base = path(WorkspaceId::new());
    service.outcome.store(3, Ordering::SeqCst);
    let absent = get(
        state.clone(),
        &token,
        format!("{base}?resource={document}&mode=presence"),
    )
    .await;
    assert_eq!(absent.status(), StatusCode::OK);
    let decoded: SharedBlobPresence =
        serde_json::from_slice(&to_bytes(absent.into_body(), 256).await.unwrap()).unwrap();
    assert!(!decoded.available);
    assert_eq!(
        get(
            state.clone(),
            &token,
            format!("{base}?resource={document}&mode=range&offset=0&length=3")
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    service.outcome.store(1, Ordering::SeqCst);
    let error = get(
        state.clone(),
        &token,
        format!("{base}?resource={document}&mode=presence"),
    )
    .await;
    assert_eq!(error.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body =
        String::from_utf8(to_bytes(error.into_body(), 1024).await.unwrap().to_vec()).unwrap();
    assert!(!body.contains("private fixture"));
    service.outcome.store(2, Ordering::SeqCst);
    assert_eq!(
        get(
            state,
            &token,
            format!("{base}?resource={document}&mode=presence")
        )
        .await
        .status(),
        StatusCode::FORBIDDEN
    );
}
