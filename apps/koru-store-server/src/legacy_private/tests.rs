// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_projection::model::{DocumentProjection, ListedDocument, ProjectedAttr, ProjectedNode};
use koru_projection::worker::Sweeps;
use koru_store_api::routes::attributes::{AttributeService, AttributeServiceError};
use koru_store_api::routes::tasks::{TaskService, TaskServiceError};
use koru_store_core::collaboration::*;
use koru_store_core::{DocumentId, Locale, Timestamp};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use std::sync::Arc;

struct Evidence;
fn signature(message: &[u8]) -> Vec<u8> {
    blake3::hash(message).as_bytes().repeat(2)
}
impl Authority for Evidence {
    fn verify_history(&self, _: WorkspaceId, _: &Actor, message: &[u8], sig: &[u8]) -> Result<()> {
        if signature(message) == sig {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn check_current(&self, _: WorkspaceId, _: &Actor) -> Result<()> {
        Ok(())
    }
    fn check_activation(&self, _: &ActivationBasis) -> Result<()> {
        Ok(())
    }
    fn with_current(
        &self,
        _: WorkspaceId,
        _: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        effect()
    }
}
struct Fixture {
    state: Arc<AppState>,
    private: WorkspaceId,
    shared: WorkspaceId,
    tasks: Arc<crate::tasks::TaskPort>,
    attributes: Arc<crate::attributes::AttributePort>,
    _derived: crate::derived::Derived,
}
fn fixture() -> Fixture {
    let at = Timestamp::from_millis(1000);
    let mut store = crate::WorkerStore::open(
        SqliteCatalog::in_memory().unwrap(),
        SqliteBackend::in_memory(),
    )
    .unwrap();
    let profile = store
        .create_profile("Owner", None, None, Locale::default(), at)
        .unwrap();
    let private = store
        .create_workspace(profile.id, "Private", at)
        .unwrap()
        .id;
    let shared = store
        .create_workspace(profile.id, "secret-canary", at)
        .unwrap()
        .id;
    let derived =
        crate::derived::Derived::Memory(Arc::new(crate::derived::MemoryDerived::open().unwrap()));
    let mut projections = derived.projections().unwrap();
    for (workspace, title) in [(private, "visible task"), (shared, "secret-canary")] {
        let document = store
            .create_document(workspace, title, "page", None, None, at)
            .unwrap()
            .0;
        projections
            .set_listing(
                workspace,
                title,
                &[ListedDocument {
                    document,
                    parent: None,
                    ordinal: 0,
                    title: title.into(),
                    kind: "page".into(),
                    mime: None,
                    trashed_at: None,
                    trashed_by: None,
                }],
                at.millis(),
            )
            .unwrap();
        projections
            .replace(
                &DocumentProjection {
                    workspace,
                    document,
                    source_revision: loro::VersionVector::default().encode(),
                    nodes: vec![ProjectedNode {
                        id: koru_core::ids::NodeId::new().to_storage(),
                        parent: None,
                        ordinal: 0,
                        depth: 0,
                        kind: "paragraph".into(),
                        text: title.into(),
                        heading: None,
                        list_style: None,
                        done: false,
                        level_name: None,
                        name: None,
                        icon: None,
                        colour: None,
                        language: None,
                        blob: None,
                        mime: None,
                        embed: None,
                        in_trash: false,
                        runs: vec![],
                        attrs: vec![ProjectedAttr {
                            id: DocumentId::new().to_storage(),
                            role: "koru.task".into(),
                            kind: "text".into(),
                            value: "manual".into(),
                            zone: None,
                            label: None,
                        }],
                    }],
                },
                at.millis(),
                None,
            )
            .unwrap();
    }
    let body = store
        .prepare_shared_activation(
            ActivationBasis {
                workspace: shared,
                authority_id: [1; 32],
                actor: Actor {
                    profile: profile.id,
                    device: [2; 16],
                    binding: BindingEvidenceId([3; 32]),
                },
            },
            [4; 16],
            DocumentId::new(),
            &Evidence,
            at,
        )
        .unwrap();
    let genesis = SignedGenesis {
        signature: signature(&SignedGenesis::signing_bytes(&body).unwrap()),
        body,
    };
    store
        .activate_shared_workspace(&genesis, &Evidence, at)
        .unwrap();
    let state = Arc::new(AppState::new(
        store,
        "<memory>".into(),
        "test".into(),
        at.millis(),
    ));
    let tasks = crate::tasks::task_port(&derived, Sweeps::default(), &state).unwrap();
    let attributes =
        crate::attributes::attribute_port(&derived, Sweeps::default(), &state).unwrap();
    state.set_task_service(tasks.clone());
    state.set_attribute_service(attributes.clone());
    Fixture {
        state,
        private,
        shared,
        tasks,
        attributes,
        _derived: derived,
    }
}

#[test]
fn stale_shared_task_and_attribute_rows_never_enter_rows_groups_or_counts() {
    let f = fixture();
    let tasks = f
        .tasks
        .query(&koru_store_wire::tasks::TaskQuery {
            group_by: Some("list".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(tasks.rows.len(), 1);
    assert_eq!(tasks.rows[0].workspace, f.private);
    let encoded = serde_json::to_string(&tasks).unwrap();
    assert!(!encoded.contains("secret-canary"));
    assert!(!encoded.contains(&f.shared.to_storage()));
    let attributes = f
        .attributes
        .query(&koru_store_wire::attributes::AttributeQuery::default())
        .unwrap();
    assert_eq!(attributes.rows.len(), 1);
    assert_eq!(attributes.rows[0].workspace, f.private);
    let encoded = serde_json::to_string(&attributes).unwrap();
    assert!(!encoded.contains("secret-canary"));
    assert!(!encoded.contains(&f.shared.to_storage()));
    for workspace in [f.shared, WorkspaceId::new()] {
        // A shared workspace is refused by name (W4); an unknown one stays a
        // plain refusal, so nothing is learned about what cannot be seen.
        let expected = if workspace == f.shared {
            Code::SharedWorkspaceUnsupported
        } else {
            Code::Forbidden
        };
        assert!(matches!(
            f.tasks.query(&koru_store_wire::tasks::TaskQuery {
                workspaces: vec![workspace],
                ..Default::default()
            }),
            Err(TaskServiceError::Refused(code)) if code == expected
        ));
        assert!(matches!(
            f.attributes
                .query(&koru_store_wire::attributes::AttributeQuery {
                    workspaces: vec![workspace],
                    ..Default::default()
                }),
            Err(AttributeServiceError::Refused(code)) if code == expected
        ));
        // A valid private member must not turn a partly unavailable explicit
        // selection into a complete-looking answer about only that member.
        assert!(matches!(
            f.tasks.query(&koru_store_wire::tasks::TaskQuery {
                workspaces: vec![f.private, workspace],
                ..Default::default()
            }),
            Err(TaskServiceError::Refused(code)) if code == expected
        ));
        assert!(matches!(
            f.attributes
                .query(&koru_store_wire::attributes::AttributeQuery {
                    workspaces: vec![f.private, workspace],
                    ..Default::default()
                }),
            Err(AttributeServiceError::Refused(code)) if code == expected
        ));
    }
    // A shared and an unknown workspace together: the unknown one decides.
    assert!(matches!(
        f.tasks.query(&koru_store_wire::tasks::TaskQuery {
            workspaces: vec![f.shared, WorkspaceId::new()],
            ..Default::default()
        }),
        Err(TaskServiceError::Refused(Code::Forbidden))
    ));
}

#[test]
fn a_known_private_unswept_workspace_is_reported_without_hiding_ready_rows() {
    let f = fixture();
    let unswept = {
        let mut store = f.state.store.lock().unwrap();
        let owner = store.workspace(f.private).unwrap().owner;
        store
            .create_workspace(owner, "Not projected yet", Timestamp::from_millis(1001))
            .unwrap()
            .id
    };
    // Sweeps::default has no worker: this is real positively private storage
    // with a deterministically absent listing, not a nonexistent workspace ID.
    let answer = f
        .tasks
        .query(&koru_store_wire::tasks::TaskQuery {
            workspaces: vec![f.private, unswept],
            ..Default::default()
        })
        .unwrap();
    assert_eq!(answer.updating_workspaces, vec![unswept]);
    assert!(!answer.projected);
    assert_eq!(answer.rows.len(), 1);
    assert_eq!(answer.rows[0].workspace, f.private);
    let ready = f
        .tasks
        .query(&koru_store_wire::tasks::TaskQuery {
            workspaces: vec![f.private],
            ..Default::default()
        })
        .unwrap();
    assert!(ready.projected && ready.updating_workspaces.is_empty());
}

#[tokio::test]
async fn http_task_and_attribute_adapters_refuse_shared_and_return_private_rows() {
    use tower::ServiceExt;
    let f = fixture();
    let router = koru_store_api::router_for_trusted_requests(f.state.clone());
    for path in ["/v1/tasks/query", "/v1/attributes/query"] {
        for (workspaces, refused) in [
            (vec![f.shared], true),
            (vec![f.private], false),
            (vec![f.private, f.shared], true),
            (vec![f.private, WorkspaceId::new()], true),
            (vec![], false),
        ] {
            let body = serde_json::json!({"workspaces": workspaces}).to_string();
            let mut request = axum::http::Request::builder()
                .method("POST")
                .uri(path)
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body))
                .unwrap();
            request
                .extensions_mut()
                .insert(koru_store_api::auth::Caller {
                    scopes: koru_store_core::model::Scope::ALL.to_vec(),
                    label: "fixture".into(),
                });
            let response = router.clone().oneshot(request).await.unwrap();
            if refused && workspaces.iter().all(|w| *w == f.private || *w == f.shared) {
                // A task or attribute query naming a shared workspace (and
                // nothing it may not see) answers the typed refusal, after
                // the port's own scope check; both routes alike.
                assert_eq!(response.status(), axum::http::StatusCode::CONFLICT);
                let bytes = axum::body::to_bytes(response.into_body(), 4096)
                    .await
                    .unwrap();
                let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(
                    body["code"],
                    koru_store_core::Code::SharedWorkspaceUnsupported.as_str()
                );
                let feature = if path == "/v1/tasks/query" {
                    "tasks"
                } else {
                    "attributes"
                };
                assert!(body.to_string().contains(feature), "{path}: {body}");
            } else if refused {
                assert_eq!(response.status(), axum::http::StatusCode::FORBIDDEN);
            } else {
                assert!(
                    response.status().is_success(),
                    "{path}: {}",
                    response.status()
                );
            }
        }
    }
}

#[test]
fn metadata_scope_never_walks_open_documents() {
    let f = fixture();
    let before = f.state.store.lock().unwrap().open_workspaces();
    let start = std::time::Instant::now();
    for _ in 0..100 {
        let allowed = resolve(&f.state, None).unwrap();
        assert_eq!(allowed, [f.private].into_iter().collect());
        validate(&f.state.store.lock().unwrap(), &allowed).unwrap();
    }
    eprintln!(
        "100 warm metadata scope/recheck iterations: {:?}",
        start.elapsed()
    );
    assert_eq!(f.state.store.lock().unwrap().open_workspaces(), before);
}
