// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::service::Store;
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Unreachable(AtomicUsize);
impl SharingService for Unreachable {
    fn status(&self, _: WorkspaceId) -> SharingFuture<'_> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(Error::bare(Code::WorkspaceNotFound)) })
    }
    fn share(&self, _: WorkspaceId, _: ShareWorkspace) -> SharingFuture<'_> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(Error::bare(Code::WorkspaceNotFound)) })
    }
}
#[tokio::test]
async fn sharing_checks_every_scope_before_calling_the_host_or_reading_an_id() {
    let store = Store::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let state = Arc::new(AppState::new(store, "memory".into(), "sharing".into(), 1));
    let calls = Arc::new(Unreachable(AtomicUsize::new(0)));
    assert!(state.set_sharing_service(calls.clone()));
    let caller = |scopes| Caller {
        scopes,
        label: "scope fixture".into(),
    };
    assert!(
        status(
            State(state.clone()),
            Extension(caller(vec![])),
            Path(WorkspaceId::new())
        )
        .await
        .is_err()
    );
    for scopes in [
        vec![Scope::ReadDocuments],
        vec![Scope::ManageWorkspaces],
        vec![],
    ] {
        assert!(
            share(
                State(state.clone()),
                Extension(caller(scopes)),
                Path(WorkspaceId::new()),
                Json(ShareWorkspace::fresh(koru_store_core::ProfileId::new()))
            )
            .await
            .is_err()
        );
    }
    assert_eq!(
        calls.0.load(Ordering::SeqCst),
        0,
        "unauthorized caller reached host evidence"
    );
    assert!(
        status(
            State(state),
            Extension(caller(vec![Scope::ReadDocuments])),
            Path(WorkspaceId::new())
        )
        .await
        .is_err()
    );
    assert_eq!(calls.0.load(Ordering::SeqCst), 1);
}
