// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::collaboration::{
    Action, Actor, BindingEvidenceId, Expected, FactBody, FactId, Generation,
};
use koru_store_core::service::Store;
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Unreachable(AtomicUsize);
impl InvitationService for Unreachable {
    fn prepare(
        &self,
        _: WorkspaceId,
        _: PrepareInvitation,
    ) -> InvitationFuture<'_, PreparedInvitation> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(Error::bare(Code::WorkspaceNotFound)) })
    }
    fn commit(
        &self,
        _: WorkspaceId,
        _: CommitInvitation,
    ) -> InvitationFuture<'_, WorkspaceInvitation> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(Error::bare(Code::WorkspaceNotFound)) })
    }
    fn read(
        &self,
        _: WorkspaceId,
        _: AdmissionInvitationId,
    ) -> InvitationFuture<'_, WorkspaceInvitation> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(Error::bare(Code::WorkspaceNotFound)) })
    }
}

/// An exact-looking prepared body. Its contents never matter here: every
/// refusal below happens before the host could read it.
fn body(workspace: WorkspaceId, profile: ProfileId) -> FactBody {
    FactBody {
        workspace,
        governance: DocumentId::new(),
        genesis: FactId([1; 32]),
        actor: Actor {
            profile,
            device: [2; 16],
            binding: BindingEvidenceId([3; 32]),
        },
        issuer_generation: Generation::Initial,
        dependencies: Default::default(),
        action: Action::Leave {
            expected: Expected {
                generation: Generation::Initial,
                predecessor: None,
            },
        },
    }
}

/// **Issuing or cancelling an invitation takes the sharing scope.** Neither
/// prepare nor commit reaches the host for everything an ordinary token
/// carries in the Store, for that set with both vouched workspace scopes
/// besides, or for the sharing scope without the read scope; with
/// `manage_sharing` and `read_documents` both do. Reading an invitation
/// stays a read.
#[tokio::test]
async fn invitations_take_a_scope_no_ordinary_token_holds() {
    let store = Store::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let state = Arc::new(AppState::new(store, "memory".into(), "invite".into(), 1));
    let calls = Arc::new(Unreachable(AtomicUsize::new(0)));
    assert!(state.set_invitation_service(calls.clone()));
    let caller = |scopes: Vec<Scope>| {
        Extension(Caller {
            scopes,
            label: "scope fixture".into(),
        })
    };
    let (workspace, profile) = (WorkspaceId::new(), ProfileId::new());
    let prepare_cancel = |scopes: Vec<Scope>| {
        prepare(
            State(state.clone()),
            caller(scopes),
            Path(workspace),
            Json(PrepareInvitation::Cancel {
                expected_profile: profile,
                instance: AdmissionInvitationId::new(),
            }),
        )
    };
    let commit_prepared = |scopes: Vec<Scope>| {
        commit(
            State(state.clone()),
            caller(scopes),
            Path(workspace),
            Json(CommitInvitation {
                expected_profile: profile,
                body: body(workspace, profile),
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
            forbidden(prepare_cancel(scopes.clone()).await.err()),
            "prepare: {scopes:?}"
        );
        assert!(
            forbidden(commit_prepared(scopes.clone()).await.err()),
            "commit: {scopes:?}"
        );
    }
    assert_eq!(
        calls.0.load(Ordering::SeqCst),
        0,
        "a caller without manage_sharing reached the host"
    );
    let allowed = vec![Scope::ManageSharing, Scope::ReadDocuments];
    let prepared = prepare_cancel(allowed.clone()).await.err();
    assert!(prepared.is_some_and(|e| e.0.code == Code::WorkspaceNotFound));
    let committed = commit_prepared(allowed).await.err();
    assert!(committed.is_some_and(|e| e.0.code == Code::WorkspaceNotFound));
    assert_eq!(calls.0.load(Ordering::SeqCst), 2);
    // A read needs only the read scope.
    let read = read(
        State(state.clone()),
        caller(vec![Scope::ReadDocuments]),
        Path((workspace, AdmissionInvitationId::new())),
    )
    .await
    .err();
    assert!(read.is_some_and(|e| e.0.code == Code::WorkspaceNotFound));
    assert_eq!(calls.0.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn attachment_body_distinguishes_guarded_end_from_a_dropped_producer() {
    for clean in [false, true] {
        let (sender, receiver) = tokio::sync::mpsc::channel(2);
        assert!(
            sender
                .try_send(Ok(AttachmentStreamPiece::Bytes(
                    b"complete length".to_vec()
                )))
                .is_ok()
        );
        if clean {
            assert!(sender.try_send(Ok(AttachmentStreamPiece::End)).is_ok());
        }
        drop(sender);
        let result = axum::body::to_bytes(attachment_body(receiver), 128).await;
        if clean {
            assert_eq!(result.unwrap().as_ref(), b"complete length");
        } else {
            assert!(result.is_err());
        }
    }
}

#[test]
fn attachment_basis_is_optional_and_rejects_duplicate_or_overlong_headers() {
    let mut headers = axum::http::HeaderMap::new();
    let name = koru_store_wire::ATTACHMENT_BASIS_HEADER;
    assert!(expected_attachment_basis(&headers).unwrap().is_none());
    headers.insert(name, "{}".parse().unwrap());
    assert!(expected_attachment_basis(&headers).is_err());
    headers.insert(
        name,
        "a".repeat(koru_store_wire::MAX_ATTACHMENT_BASIS_HEADER + 1)
            .parse()
            .unwrap(),
    );
    assert!(expected_attachment_basis(&headers).is_err());
    headers.insert(name, "{}".parse().unwrap());
    headers.append(name, "{}".parse().unwrap());
    assert!(expected_attachment_basis(&headers).is_err());
}
