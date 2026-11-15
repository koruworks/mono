// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::service::Store;
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Unreachable {
    reads: AtomicUsize,
    commands: AtomicUsize,
}
fn code() -> koru_store_core::admission::code::InvitationCodeText {
    let parsed=koru_store_core::admission::code::InvitationCode::parse("koru-invite:v1:bxwtPkpbTG2OfwobLD1OX5qLfG1eT0o7nC0eDyo7TF1af6TJ7hM4XYKnzPEWO2CFqs_0GT5jiK3S9xxBZouw1epKbGPinFIKvvVQexMuxfmVR3auvr57kkIe6mkURtIsAAAAIvLbpw").unwrap();
    koru_store_core::admission::code::InvitationCodeText::from_code(&parsed)
}
impl JoinService for Unreachable {
    fn preview(
        &self,
        _: ProfileId,
        _: PreviewWorkspaceJoin,
    ) -> JoinFuture<'_, WorkspaceJoinPreview> {
        self.commands.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }
    fn accept(
        &self,
        _: ProfileId,
        _: WorkspaceAdoptionId,
        _: AcceptWorkspaceJoin,
    ) -> JoinFuture<'_, WorkspaceJoinStatus> {
        self.commands.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }
    fn supersede(
        &self,
        _: ProfileId,
        _: WorkspaceAdoptionId,
        _: SupersedeWorkspaceJoin,
    ) -> JoinFuture<'_, WorkspaceJoinStatus> {
        self.commands.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }
    fn status(&self, _: ProfileId, _: WorkspaceAdoptionId) -> JoinFuture<'_, WorkspaceJoinStatus> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }
    fn list(&self, _: ProfileId, _: WorkspaceJoinQuery) -> JoinFuture<'_, WorkspaceJoinPage> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(Error::bare(Code::Forbidden)) })
    }
}
#[tokio::test]
async fn local_scope_and_profile_comparison_precede_host_evidence_and_get_never_calls_a_command() {
    let store = Store::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let state = Arc::new(AppState::new(store, "memory".into(), "Join".into(), 1));
    let calls = Arc::new(Unreachable {
        reads: AtomicUsize::new(0),
        commands: AtomicUsize::new(0),
    });
    assert!(state.set_join_service(calls.clone()));
    let caller = |scopes| Caller {
        scopes,
        label: "Join fixture".into(),
    };
    let profile = ProfileId::new();
    let operation = WorkspaceAdoptionId::new();
    let code = code();
    for scopes in [
        vec![],
        vec![Scope::ReadDocuments],
        vec![Scope::ManageWorkspaces],
    ] {
        assert!(
            preview(
                State(state.clone()),
                Extension(caller(scopes.clone())),
                Path(profile),
                Json(PreviewWorkspaceJoin {
                    expected_profile: profile,
                    code: code.clone()
                })
            )
            .await
            .is_err()
        );
        assert!(
            accept(
                State(state.clone()),
                Extension(caller(scopes.clone())),
                Path((profile, operation)),
                Json(AcceptWorkspaceJoin::Resume {
                    expected_profile: profile,
                    code: code.clone()
                })
            )
            .await
            .is_err()
        );
        assert!(
            supersede(
                State(state.clone()),
                Extension(caller(scopes)),
                Path((profile, operation)),
                Json(SupersedeWorkspaceJoin {
                    expected_profile: profile
                })
            )
            .await
            .is_err()
        );
    }
    let allowed = vec![
        Scope::ReadDocuments,
        Scope::ManageWorkspaces,
        Scope::ManageSharing,
    ];
    assert!(
        preview(
            State(state.clone()),
            Extension(caller(allowed.clone())),
            Path(profile),
            Json(PreviewWorkspaceJoin {
                expected_profile: ProfileId::new(),
                code: code.clone()
            })
        )
        .await
        .is_err()
    );
    assert!(
        accept(
            State(state.clone()),
            Extension(caller(allowed)),
            Path((profile, operation)),
            Json(AcceptWorkspaceJoin::Resume {
                expected_profile: ProfileId::new(),
                code
            })
        )
        .await
        .is_err()
    );
    assert!(
        supersede(
            State(state.clone()),
            Extension(caller(vec![Scope::ReadDocuments, Scope::ManageSharing])),
            Path((profile, operation)),
            Json(SupersedeWorkspaceJoin {
                expected_profile: ProfileId::new()
            })
        )
        .await
        .is_err()
    );
    assert!(
        status(
            State(state.clone()),
            Extension(caller(vec![])),
            Path((profile, operation))
        )
        .await
        .is_err()
    );
    assert!(
        list(
            State(state.clone()),
            Extension(caller(vec![])),
            Path(profile),
            Query(WorkspaceJoinQuery::default())
        )
        .await
        .is_err()
    );
    assert_eq!(calls.reads.load(Ordering::SeqCst), 0);
    assert_eq!(calls.commands.load(Ordering::SeqCst), 0);
    assert!(
        status(
            State(state.clone()),
            Extension(caller(vec![Scope::ReadDocuments])),
            Path((profile, operation))
        )
        .await
        .is_err()
    );
    assert!(
        list(
            State(state),
            Extension(caller(vec![Scope::ReadDocuments])),
            Path(profile),
            Query(WorkspaceJoinQuery::default())
        )
        .await
        .is_err()
    );
    assert_eq!(calls.reads.load(Ordering::SeqCst), 2);
    assert_eq!(calls.commands.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_uninstalled_join_consumer_is_unavailable_without_claiming_a_profile_denial() {
    let store = Store::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let state = Arc::new(AppState::new(
        store,
        "memory".into(),
        "Join unavailable".into(),
        1,
    ));
    let profile = ProfileId::new();
    let Json(view) = preview(
        State(state),
        Extension(Caller {
            scopes: vec![Scope::ReadDocuments, Scope::ManageSharing],
            label: "fixture".into(),
        }),
        Path(profile),
        Json(PreviewWorkspaceJoin {
            expected_profile: profile,
            code: code(),
        }),
    )
    .await
    .unwrap();
    assert!(matches!(
        view,
        WorkspaceJoinPreview::Refused {
            reason: koru_store_wire::WorkspaceJoinProblem::LocalUnavailable
        }
    ));
}

/// **Previewing, accepting and superseding a Join take the sharing scope.**
/// None reaches the host for everything an ordinary token carries in the
/// Store, for that set with both vouched workspace scopes besides, or for
/// the sharing scope without the read scope. Accepting also adds a workspace
/// to this device, so it keeps `manage_workspaces` and refuses the sharing
/// and read scopes without it. With what each needs, each reaches the host.
#[tokio::test]
async fn joins_take_a_scope_no_ordinary_token_holds() {
    let store = Store::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let state = Arc::new(AppState::new(store, "memory".into(), "Join".into(), 1));
    let calls = Arc::new(Unreachable {
        reads: AtomicUsize::new(0),
        commands: AtomicUsize::new(0),
    });
    assert!(state.set_join_service(calls.clone()));
    let caller = |scopes: Vec<Scope>| {
        Extension(Caller {
            scopes,
            label: "Join fixture".into(),
        })
    };
    let (profile, operation) = (ProfileId::new(), WorkspaceAdoptionId::new());
    let ask_preview = |scopes: Vec<Scope>| {
        preview(
            State(state.clone()),
            caller(scopes),
            Path(profile),
            Json(PreviewWorkspaceJoin {
                expected_profile: profile,
                code: code(),
            }),
        )
    };
    let ask_accept = |scopes: Vec<Scope>| {
        accept(
            State(state.clone()),
            caller(scopes),
            Path((profile, operation)),
            Json(AcceptWorkspaceJoin::Resume {
                expected_profile: profile,
                code: code(),
            }),
        )
    };
    let ask_supersede = |scopes: Vec<Scope>| {
        supersede(
            State(state.clone()),
            caller(scopes),
            Path((profile, operation)),
            Json(SupersedeWorkspaceJoin {
                expected_profile: profile,
            }),
        )
    };
    let forbidden = |error: Option<ApiError>| error.is_some_and(|e| e.0.code == Code::Forbidden);
    let ordinary = vec![
        Scope::ReadDocuments,
        Scope::EditDocuments,
        Scope::ReadTasks,
        Scope::ManageWorkspaces,
    ];
    let mut wider = ordinary.clone();
    wider.extend([Scope::DestroyWorkspaces, Scope::MigrateWorkspaces]);
    for scopes in [ordinary, wider, vec![Scope::ManageSharing]] {
        assert!(
            forbidden(ask_preview(scopes.clone()).await.err()),
            "preview: {scopes:?}"
        );
        assert!(
            forbidden(ask_accept(scopes.clone()).await.err()),
            "accept: {scopes:?}"
        );
        assert!(
            forbidden(ask_supersede(scopes.clone()).await.err()),
            "supersede: {scopes:?}"
        );
    }
    let sharing = vec![Scope::ManageSharing, Scope::ReadDocuments];
    assert!(
        forbidden(ask_accept(sharing.clone()).await.err()),
        "accept without manage_workspaces"
    );
    assert_eq!(
        calls.commands.load(Ordering::SeqCst),
        0,
        "a caller without what the route needs reached the host"
    );
    // The fixture host refuses every command as forbidden too, so reaching
    // it is counted rather than read from the answer.
    let _ = ask_preview(sharing.clone()).await;
    let _ = ask_supersede(sharing.clone()).await;
    let mut accepting = sharing;
    accepting.push(Scope::ManageWorkspaces);
    let _ = ask_accept(accepting).await;
    assert_eq!(calls.commands.load(Ordering::SeqCst), 3);
    assert_eq!(calls.reads.load(Ordering::SeqCst), 0);
}
