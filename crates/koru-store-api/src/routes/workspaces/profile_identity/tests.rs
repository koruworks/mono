// SPDX-License-Identifier: MPL-2.0

use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use koru_store_core::{Locale, service::Store};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use tower::ServiceExt;

#[tokio::test]
async fn confirmed_name_is_managed_and_independent_of_profile_label() {
    let mut store = Store::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let profile = store
        .create_profile("Work", None, None, Locale::default(), now())
        .unwrap();
    let state = Arc::new(AppState::new(
        store,
        "<memory>".into(),
        "identity-test".into(),
        42,
    ));
    let app = crate::router_for_trusted_requests(state.clone());
    for (method, id, scope, body, status, expected) in [
        (
            "GET",
            ProfileId::new(),
            Scope::ReadDocuments,
            "",
            StatusCode::FORBIDDEN,
            None,
        ),
        (
            "PUT",
            profile.id,
            Scope::ReadDocuments,
            r#"{"display_name":"Wrong"}"#,
            StatusCode::FORBIDDEN,
            None,
        ),
        (
            "GET",
            profile.id,
            Scope::ManageWorkspaces,
            "",
            StatusCode::OK,
            None,
        ),
        (
            "PUT",
            profile.id,
            Scope::ManageWorkspaces,
            r#"{"display_name":" Ana "}"#,
            StatusCode::OK,
            Some("Ana"),
        ),
        (
            "GET",
            profile.id,
            Scope::ManageWorkspaces,
            "",
            StatusCode::OK,
            Some("Ana"),
        ),
    ] {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/v1/profiles/{id}/collaboration-name"))
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap();
        request.extensions_mut().insert(Caller {
            scopes: vec![scope],
            label: "test".into(),
        });
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), status);
        if status == StatusCode::OK {
            let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            let object: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(object.as_object().unwrap().len(), 1);
            assert!(object.get("display_name").is_some());
            let value: CollaborationDisplayName = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(value.display_name.as_deref(), expected);
        }
    }
    assert_eq!(
        state
            .store
            .lock()
            .unwrap()
            .profile(profile.id)
            .unwrap()
            .name,
        "Work"
    );
}
