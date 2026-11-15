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
    fn change_member(&self, _: WorkspaceId, _: ChangeMember) -> MemberFuture<'_> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(Error::bare(Code::WorkspaceNotFound)) })
    }
}

/// The scope sets a sharing mutation must refuse: everything an ordinary
/// Gateway token carries in the Store (the four ordinary scopes, management
/// among them), that set with both vouched workspace scopes besides, and the
/// sharing scope without the read scope.
fn refused_scope_sets() -> [Vec<Scope>; 3] {
    let ordinary = vec![
        Scope::ReadDocuments,
        Scope::EditDocuments,
        Scope::ReadTasks,
        Scope::ManageWorkspaces,
    ];
    let mut wider = ordinary.clone();
    wider.extend([Scope::DestroyWorkspaces, Scope::MigrateWorkspaces]);
    [ordinary, wider, vec![Scope::ManageSharing]]
}

fn forbidden<T>(answer: ApiResult<T>) -> bool {
    answer
        .err()
        .is_some_and(|error| error.0.code == Code::Forbidden)
}

/// **Every scope an ordinary token holds is not enough to share a workspace
/// or change a member.** Neither route reaches the host for any of
/// [`refused_scope_sets`]; `manage_sharing` with `read_documents` does.
#[tokio::test]
async fn sharing_and_member_changes_take_a_scope_no_ordinary_token_holds() {
    let store = Store::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let state = Arc::new(AppState::new(store, "memory".into(), "sharing".into(), 1));
    let calls = Arc::new(Unreachable(AtomicUsize::new(0)));
    assert!(state.set_sharing_service(calls.clone()));
    let caller = |scopes: Vec<Scope>| {
        Extension(Caller {
            scopes,
            label: "scope fixture".into(),
        })
    };
    let first_share = |scopes: Vec<Scope>| {
        share(
            State(state.clone()),
            caller(scopes),
            Path(WorkspaceId::new()),
            Json(ShareWorkspace::fresh(koru_store_core::ProfileId::new())),
        )
    };
    let member_change = |scopes: Vec<Scope>| {
        change_member(
            State(state.clone()),
            caller(scopes),
            Path(WorkspaceId::new()),
            Json(ChangeMember {
                expected_profile: koru_store_core::ProfileId::new(),
                action: koru_store_wire::MemberAction::Leave,
            }),
        )
    };
    for scopes in refused_scope_sets() {
        assert!(
            forbidden(first_share(scopes.clone()).await),
            "share: {scopes:?}"
        );
        assert!(
            forbidden(member_change(scopes.clone()).await),
            "member: {scopes:?}"
        );
    }
    assert_eq!(
        calls.0.load(Ordering::SeqCst),
        0,
        "a caller without manage_sharing reached the host"
    );
    // With it and the read scope, each route passes its scope check and the
    // host answers.
    let allowed = vec![Scope::ManageSharing, Scope::ReadDocuments];
    let shared = first_share(allowed.clone()).await.err();
    assert!(shared.is_some_and(|error| error.0.code == Code::WorkspaceNotFound));
    let changed = member_change(allowed).await.err();
    assert!(changed.is_some_and(|error| error.0.code == Code::WorkspaceNotFound));
    assert_eq!(calls.0.load(Ordering::SeqCst), 2);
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
