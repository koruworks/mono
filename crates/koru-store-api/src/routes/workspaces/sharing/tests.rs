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

/// **Every scope an ordinary token holds is not enough to change a member.**
/// The Gateway's default set carries the four ordinary Store scopes, the
/// management one among them; a caller holding all four (and both vouched
/// workspace scopes besides) never reaches the host. Only `manage_members`
/// with `read_documents` does.
#[tokio::test]
async fn changing_a_member_takes_a_scope_no_ordinary_token_holds() {
    let store = Store::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let state = Arc::new(AppState::new(store, "memory".into(), "members".into(), 1));
    let calls = Arc::new(Unreachable(AtomicUsize::new(0)));
    assert!(state.set_sharing_service(calls.clone()));
    let ask = |scopes: Vec<Scope>| {
        change_member(
            State(state.clone()),
            Extension(Caller {
                scopes,
                label: "scope fixture".into(),
            }),
            Path(WorkspaceId::new()),
            Json(ChangeMember {
                expected_profile: koru_store_core::ProfileId::new(),
                action: koru_store_wire::MemberAction::Leave,
            }),
        )
    };
    let ordinary = vec![
        Scope::ReadDocuments,
        Scope::EditDocuments,
        Scope::ReadTasks,
        Scope::ManageWorkspaces,
    ];
    let mut wider = ordinary.clone();
    wider.extend([Scope::DestroyWorkspaces, Scope::MigrateWorkspaces]);
    for scopes in [ordinary, wider, vec![Scope::ManageMembers]] {
        let refused = ask(scopes.clone()).await.err();
        assert!(
            refused.is_some_and(|error| error.0.code == Code::Forbidden),
            "{scopes:?} was not refused as forbidden"
        );
    }
    assert_eq!(
        calls.0.load(Ordering::SeqCst),
        0,
        "a caller without manage_members reached the host"
    );
    // With it, the scope check passes and the host answers.
    let answered = ask(vec![Scope::ManageMembers, Scope::ReadDocuments])
        .await
        .err();
    assert!(answered.is_some_and(|error| error.0.code == Code::WorkspaceNotFound));
    assert_eq!(calls.0.load(Ordering::SeqCst), 1);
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
