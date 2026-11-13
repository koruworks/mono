// SPDX-License-Identifier: MPL-2.0

//! Actual worker/service/router over held SQLite and memory objects. Current
//! local-member/binding authority is controlled, not a real Agent proof.
use super::*;
use koru_store_api::routes::workspaces::scoped_blobs::ScopedBlobService;
use koru_store_wire::scoped_blobs::*;

struct Member {
    workspace: WorkspaceId,
    actor: Actor,
}
impl koru_store_core::shared_local::LocalMember for Member {
    fn acting(
        &self,
        workspace: WorkspaceId,
        placement: koru_store_core::ProfileId,
    ) -> Result<Actor> {
        if workspace != self.workspace || placement != self.actor.profile {
            return Err(Error::bare(Code::Forbidden));
        }
        Ok(self.actor.clone())
    }
}
fn install(f: &Fixture) {
    assert!(f.state.set_local_member(Arc::new(Member {
        workspace: f.basis.workspace,
        actor: f.basis.actor.clone()
    })));
    assert!(f.state.set_scoped_blob_service(Arc::new(f.client.clone())));
}
async fn request(
    f: &Fixture,
    resource: Option<DocumentId>,
    mode: &str,
    hash: &BlobHash,
) -> axum::response::Response {
    let query = resource
        .map(|resource| format!("?resource={resource}&{mode}"))
        .unwrap_or_default();
    let (reply, receive) = tokio::sync::oneshot::channel();
    f.client
        .requests
        .send(WorkerCommand::Http {
            request: axum::http::Request::builder()
                .uri(format!(
                    "/v1/workspaces/{}/blobs/{}{query}",
                    f.basis.workspace,
                    hash.as_str()
                ))
                .body(axum::body::Body::empty())
                .unwrap(),
            caller: koru_store_api::auth::Caller {
                scopes: vec![koru_store_core::Scope::ReadDocuments],
                label: "not an actor".into(),
            },
            reply,
        })
        .await
        .unwrap();
    receive.await.unwrap()
}

#[tokio::test]
async fn actual_local_blob_worker_serves_only_initial_eligible_resource_and_keeps_generic_closed() {
    let f = fixture();
    activate(&f).await;
    install(&f);
    let presence = request(&f, Some(f.document), "mode=presence", &f.hash).await;
    assert_eq!(presence.status(), axum::http::StatusCode::OK);
    assert_eq!(presence.headers()[SCOPED_BLOB_VERSION_HEADER], "1");
    let value: SharedBlobPresence = serde_json::from_slice(
        &axum::body::to_bytes(presence.into_body(), 256)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        value,
        SharedBlobPresence {
            hash: f.hash.clone(),
            available: true
        }
    );
    let range = request(
        &f,
        Some(f.document),
        "mode=range&offset=1&length=7",
        &f.hash,
    )
    .await;
    assert_eq!(range.status(), axum::http::StatusCode::OK);
    assert_eq!(
        axum::body::to_bytes(range.into_body(), 7)
            .await
            .unwrap()
            .as_ref(),
        &b"initial attachment"[1..8]
    );
    assert_eq!(f.objects.ranges.lock().unwrap().last(), Some(&(1, 7)));
    let reads = f.objects.calls.load(Ordering::SeqCst);
    for (resource, hash) in [(f.empty, &f.hash), (f.document, &f.private_hash)] {
        assert_eq!(
            request(&f, Some(resource), "mode=presence", hash)
                .await
                .status(),
            axum::http::StatusCode::FORBIDDEN
        );
    }
    assert_eq!(f.objects.calls.load(Ordering::SeqCst), reads);
    let generic = request(&f, None, "", &f.hash).await;
    assert!(!generic.status().is_success());
    assert!(!generic.headers().contains_key(SCOPED_BLOB_VERSION_HEADER));
    let body = axum::body::to_bytes(generic.into_body(), 2048)
        .await
        .unwrap();
    let failure: koru_store_wire::Failure = serde_json::from_slice(&body).unwrap();
    assert_eq!(failure.code, Code::SharedWorkspaceUnsupported.as_str());
}

#[tokio::test]
async fn actual_local_blob_worker_fences_object_errors_after_io_before_response_slot() {
    for mode in 0..4 {
        let f = fixture();
        activate(&f).await;
        install(&f);
        f.objects.failure.store(1, Ordering::SeqCst);
        match mode {
            1 => {
                let authority = f.authority.clone();
                *f.objects.after_observation.lock().unwrap() = Some(Box::new(move || {
                    *authority.current.write().unwrap() = false
                }));
            }
            2 => {
                let state = f.state.clone();
                let profile = f.basis.actor.profile;
                let account = koru_store_core::ProfileAccountBinding::parse_identity_id(
                    &uuid::Uuid::new_v4().to_string(),
                )
                .unwrap();
                *f.objects.after_observation.lock().unwrap() = Some(Box::new(move || {
                    state
                        .store
                        .lock()
                        .unwrap()
                        .bind_profile_account(profile, None, account)
                        .unwrap();
                }));
            }
            3 => {
                let state = f.state.clone();
                let profile = f.basis.actor.profile;
                *f.objects.after_observation.lock().unwrap() = Some(Box::new(move || {
                    state
                        .store
                        .lock()
                        .unwrap()
                        .rename_profile(profile, "Cosmetic name")
                        .unwrap();
                }));
            }
            _ => {}
        }
        let result = ScopedBlobService::read(
            &f.client,
            f.basis.workspace,
            f.document,
            f.hash.clone(),
            BlobRequest::Presence,
        )
        .await;
        match mode {
            0 | 3 => assert_eq!(result.unwrap().unwrap_err().code(), Code::StorageFailed),
            1 => assert_eq!(result.unwrap_err().code(), Code::Forbidden),
            2 => assert_eq!(result.unwrap_err().code(), Code::IdempotencyConflict),
            _ => unreachable!(),
        }
    }
}

#[tokio::test]
async fn object_error_is_passed_into_the_actual_worker_publication_callback_once() {
    let f = fixture();
    activate(&f).await;
    install(&f);
    f.objects.failure.store(1, Ordering::SeqCst);
    let work = match f
        .client
        .blob_command(Command::PrepareLocalRead {
            workspace: f.basis.workspace,
            resource: f.document,
            hash: f.hash.clone(),
            request: BlobRequest::Presence,
        })
        .await
        .unwrap()
        .unwrap()
    {
        Reply::LocalRead(work) => work,
        _ => panic!("expected local work"),
    };
    let prepared = work.read().await.unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let result = f
        .client
        .blob_command(Command::PublishLocalRead {
            prepared,
            publish: Box::new(move |value| {
                assert_eq!(value.unwrap_err().code(), Code::StorageFailed);
                observed.fetch_add(1, Ordering::SeqCst);
                Err(Error::bare(Code::Internal)) // An unavailable ready slot, not source I/O.
            }),
        })
        .await
        .unwrap();
    assert!(matches!(result,Err(error) if error.code()==Code::Internal));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
