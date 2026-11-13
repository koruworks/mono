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
    let allowed = vec![Scope::ReadDocuments, Scope::ManageWorkspaces];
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
            Extension(caller(vec![Scope::ReadDocuments, Scope::ManageWorkspaces])),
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
            scopes: vec![Scope::ReadDocuments, Scope::ManageWorkspaces],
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
