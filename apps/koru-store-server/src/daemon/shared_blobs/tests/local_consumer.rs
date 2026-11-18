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

/// **The sharer's image loader, over the actual route.** A picture sealed
/// with the page is read whole in bounded ranges, ending on the short one;
/// the private picture's fingerprint, written into the shared page after
/// sharing, is refused although its bytes are in the object store and the
/// workspace's `blobs` table holds a row for it (Q11). The ordinary route
/// stays closed for the shared workspace, and the scoped one is refused for
/// a private workspace, which keeps its own read.
#[tokio::test]
async fn the_sharer_reads_a_sealed_picture_whole_and_a_later_fingerprint_is_refused_though_present()
{
    let mut f = fixture();
    let (receipt, _) = activate(&f).await;
    install(&f);
    let whole = request(
        &f,
        Some(f.document),
        &format!("mode=range&offset=0&length={MAX_RANGE}"),
        &f.hash,
    )
    .await;
    assert_eq!(whole.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(whole.into_body(), MAX_RANGE)
        .await
        .unwrap();
    assert_eq!(bytes.as_ref(), b"initial attachment");
    let end = request(
        &f,
        Some(f.document),
        &format!("mode=range&offset={}&length={MAX_RANGE}", bytes.len()),
        &f.hash,
    )
    .await;
    assert_eq!(end.status(), axum::http::StatusCode::OK);
    assert!(
        axum::body::to_bytes(end.into_body(), 1)
            .await
            .unwrap()
            .is_empty(),
        "a range at the end is empty, which is how a whole read knows it has finished"
    );

    // A writer writes the private picture's fingerprint into the page.
    use koru_core::{
        node::{BlobHash as AppHash, Node},
        schema::Parent,
    };
    f.page
        .insert(
            Parent::Root,
            Node::image(AppHash(f.private_hash.to_string()), "image/png", None, None).unwrap(),
        )
        .unwrap();
    let mut writer = context(&f, &receipt, f.document);
    writer.ceiling = Ceiling::Write;
    f.client
        .commit_shared_content(
            writer.target,
            writer,
            ContentBatch {
                frames: vec![
                    f.page
                        .doc()
                        .export(loro::ExportMode::all_updates())
                        .unwrap(),
                ],
                reported_author: None,
            },
            at(),
        )
        .await
        .unwrap()
        .unwrap();
    assert!(
        f.objects
            .bytes
            .lock()
            .unwrap()
            .contains_key(f.private_hash.as_str()),
        "the bytes are on this device"
    );
    let reads = f.objects.calls.load(Ordering::SeqCst);
    for mode in ["mode=presence", "mode=range&offset=0&length=8"] {
        assert_eq!(
            request(&f, Some(f.document), mode, &f.private_hash)
                .await
                .status(),
            axum::http::StatusCode::FORBIDDEN,
            "{mode}"
        );
    }
    assert_eq!(
        f.objects.calls.load(Ordering::SeqCst),
        reads,
        "nothing was read for a pair the seal does not hold"
    );
}

/// **The Share panel's count before sharing** reads the references sharing
/// seals, from content: the page, its Trash copy and the file's note all name
/// one picture, counted once. The workspace still has a row for the moved
/// picture, which counts only in the sibling once the moved page has a valid
/// stored version. This memory Store has no object store, so the pictures
/// count as absent. Once shared, the count is refused.
#[tokio::test]
async fn absent_files_counts_what_sharing_would_seal_and_is_refused_once_shared() {
    let f = fixture();
    let before = absent_files(&f.client, f.basis.workspace).await.unwrap();
    assert_eq!(before.referenced, 1);
    assert_eq!(before.absent, vec![f.hash.clone()]);
    assert_eq!(before.unread, 0);
    // Transfer writes a snapshot with an empty version vector. The same
    // strict capture used by sharing counts it as unread until opening
    // the page repairs the missing position.
    let sibling = absent_files(&f.client, f.sibling).await.unwrap();
    assert_eq!(sibling.referenced, 0);
    assert!(sibling.absent.is_empty());
    assert_eq!(sibling.unread, 1);

    let (workspace, moved) = (f.sibling, f.moved);
    f.client
        .with_store_async(move |store| store.snapshot(workspace, moved))
        .await
        .unwrap()
        .unwrap();
    let sibling = absent_files(&f.client, f.sibling).await.unwrap();
    assert_eq!(sibling.referenced, 1);
    assert_eq!(sibling.absent, vec![f.private_hash.clone()]);
    assert_eq!(sibling.unread, 0);

    activate(&f).await;
    assert_eq!(
        absent_files(&f.client, f.basis.workspace)
            .await
            .unwrap_err()
            .code(),
        Code::SharedWorkspaceUnsupported
    );
}

#[test]
fn absent_private_blobs_offers_legacy_objects_until_private_promotion() {
    let objects = Arc::new(MemoryBlobStore::default());
    let hash = objects.insert(b"legacy attachment");
    BlobStore::release(objects.as_ref(), &hash).unwrap();
    let catalog = koru_sqlite::MemoryName::fresh("private-blob-presence");
    let backend = SqliteBackend::in_memory();
    let mut store = koru_store_core::service::Store::open(
        SqliteCatalog::in_named_memory(&catalog).unwrap(),
        SetupBackend {
            sql: &backend,
            objects,
            legacy: Some((hash.clone(), b"legacy attachment".to_vec())),
        },
    )
    .unwrap();
    let profile = store
        .create_profile("Owner", None, None, Locale::default(), at())
        .unwrap();
    let workspace = store.create_workspace(profile.id, "A", at()).unwrap().id;
    let bystander = store.create_workspace(profile.id, "B", at()).unwrap().id;
    store
        .finish_blob_upload(
            workspace,
            CompletedBlobUpload {
                hash: hash.clone(),
                size: 17,
            },
            "image/png",
            None,
            at(),
            None,
        )
        .unwrap();

    assert_eq!(
        store
            .absent_private_blobs(workspace, vec![hash.clone()])
            .unwrap(),
        vec![hash.clone()],
        "the shared read cannot serve a legacy file and the count does not promote it"
    );
    assert!(!store.object_present(&hash).unwrap());

    // The private presence check uses the same promotion as get_blob, the
    // fetch called by the Share panel.
    assert!(store.workspace_has_blob(workspace, &hash).unwrap());
    assert!(
        store
            .absent_private_blobs(workspace, vec![hash.clone()])
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store
            .absent_private_blobs(bystander, vec![hash.clone()])
            .unwrap(),
        vec![hash.clone()],
        "a confirmed object cannot stand in for a workspace's association"
    );
}
