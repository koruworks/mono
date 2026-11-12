// SPDX-License-Identifier: MPL-2.0

//! A shared workspace through the Store worker's typed queue: the operations
//! an embedded MCP edit uses (`ApplyDocumentUpdate`, `CreateDocument`) and the
//! worker's search, with the local member installed through `AppState`.

use super::*;
use koru_store_api::AppState;
use koru_store_core::collaboration::*;
use koru_store_core::shared_local::LocalMember;
use koru_store_core::{Code, DocumentId, Error, Locale, ProfileId, WorkspaceId};
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

fn at() -> Timestamp {
    Timestamp::from_millis(1000)
}

fn signature(message: &[u8]) -> Vec<u8> {
    message.iter().rev().take(64).copied().collect()
}

#[derive(Default)]
struct Keys(Mutex<Vec<Actor>>);

impl Authority for Keys {
    fn verify_history(&self, _: WorkspaceId, _: &Actor, message: &[u8], sig: &[u8]) -> Result<()> {
        if signature(message) == sig {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn check_current(&self, _: WorkspaceId, actor: &Actor) -> Result<()> {
        if self.0.lock().unwrap().contains(actor) {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn check_activation(&self, basis: &ActivationBasis) -> Result<()> {
        self.check_current(basis.workspace, &basis.actor)
    }
    fn with_current(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.check_current(workspace, actor)?;
        effect()
    }
}

#[derive(Default)]
struct Members(Mutex<HashMap<ProfileId, Actor>>, Mutex<Option<ProfileId>>);

impl LocalMember for Members {
    fn acting(&self, _: WorkspaceId, placement: ProfileId) -> Result<Actor> {
        let acting = self.1.lock().unwrap().unwrap_or(placement);
        self.0
            .lock()
            .unwrap()
            .get(&acting)
            .cloned()
            .ok_or_else(|| Error::bare(Code::Forbidden))
    }
}

struct Fixture {
    state: Arc<AppState>,
    keys: Arc<Keys>,
    members: Arc<Members>,
    genesis: SignedGenesis,
    owner: Actor,
    workspace: WorkspaceId,
    private: WorkspaceId,
    page: DocumentId,
    client: StoreWorkerClient,
    worker: tokio::task::JoinHandle<()>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

impl Fixture {
    fn new() -> Self {
        let mut store = koru_store_core::service::Store::open(
            SqliteCatalog::in_memory().unwrap(),
            SqliteBackend::in_memory(),
        )
        .unwrap();
        let profile = store
            .create_profile("Owner", None, None, Locale::default(), at())
            .unwrap();
        let workspace = store
            .create_workspace(profile.id, "Shared", at())
            .unwrap()
            .id;
        let private = store
            .create_workspace(profile.id, "Private", at())
            .unwrap()
            .id;
        let page = store
            .create_document(workspace, "Page", "page", None, None, at())
            .unwrap()
            .0;
        let owner = Actor {
            profile: profile.id,
            device: [2; 16],
            binding: BindingEvidenceId([3; 32]),
        };
        let keys = Arc::new(Keys(Mutex::new(vec![owner.clone()])));
        let basis = ActivationBasis {
            workspace,
            actor: owner.clone(),
            authority_id: [4; 32],
        };
        let body = store
            .prepare_shared_activation(basis, [5; 16], DocumentId::new(), keys.as_ref(), at())
            .unwrap();
        let genesis = SignedGenesis {
            signature: signature(&SignedGenesis::signing_bytes(&body).unwrap()),
            body,
        };
        store
            .activate_shared_workspace(&genesis, keys.as_ref(), at())
            .unwrap();
        let state = Arc::new(AppState::new(
            store,
            "<memory>".into(),
            "test".into(),
            at().millis(),
        ));
        let members = Arc::new(Members::default());
        members
            .0
            .lock()
            .unwrap()
            .insert(owner.profile, owner.clone());
        // The seam, in the order opposite to the room suite's.
        assert!(state.set_local_member(members.clone()));
        assert!(state.set_collaboration_authority(keys.clone()));
        let (requests, receiver) = tokio::sync::mpsc::channel(16);
        let client = StoreWorkerClient { requests };
        let worker = tokio::spawn(crate::daemon::dispatch::serve(receiver, state.clone()));
        Self {
            state,
            keys,
            members,
            genesis,
            owner,
            workspace,
            private,
            page,
            client,
            worker,
        }
    }

    fn member(&self, role: Role) -> (ProfileId, FactId) {
        let mut store = self.state.store.lock().unwrap();
        let profile = store
            .create_profile(&format!("{role:?}"), None, None, Locale::default(), at())
            .unwrap()
            .id;
        let actor = Actor {
            profile,
            device: [2; 16],
            binding: BindingEvidenceId([9; 32]),
        };
        self.keys.0.lock().unwrap().push(actor.clone());
        self.members.0.lock().unwrap().insert(profile, actor);
        let body = FactBody {
            workspace: self.workspace,
            governance: self.genesis.body.governance,
            genesis: self.genesis.id().unwrap(),
            actor: self.owner.clone(),
            issuer_generation: Generation::Initial,
            dependencies: Default::default(),
            action: Action::Grant {
                target: profile,
                expected: None,
                role,
                pin: None,
            },
        };
        let fact = SignedFact {
            signature: signature(&SignedFact::signing_bytes(&body).unwrap()),
            body,
        };
        store
            .apply_governance_fact(&fact, self.keys.as_ref(), at())
            .unwrap();
        (profile, fact.id().unwrap())
    }

    async fn edit(&self, workspace: WorkspaceId, document: DocumentId, text: &str) -> Result<()> {
        let source = loro::LoroDoc::new();
        source.get_text("text").insert(0, text).unwrap();
        source.commit();
        let update = source.export(loro::ExportMode::all_updates()).unwrap();
        let client = self.client.clone();
        tokio::task::spawn_blocking(move || {
            client
                .apply_document_update(workspace, document, update, at())
                .unwrap()
        })
        .await
        .unwrap()
    }

    async fn create(&self, workspace: WorkspaceId) -> Result<DocumentId> {
        let client = self.client.clone();
        tokio::task::spawn_blocking(move || {
            client
                .create_document(workspace, "By worker".into(), "page".into(), at())
                .unwrap()
        })
        .await
        .unwrap()
    }
}

/// The worker's typed commands are what Koru AI's embedded tools use. They
/// are not local-client entry points: a shared workspace refuses them with the
/// old `read_only`, whatever the acting member's role, until AI grant ceilings
/// exist. A private workspace beside it is untouched.
#[tokio::test]
async fn the_embedded_worker_path_keeps_refusing_a_shared_workspace() {
    let f = Fixture::new();
    let (editor, _) = f.member(Role::Editor);
    for acting in [None, Some(editor)] {
        *f.members.1.lock().unwrap() = acting;
        assert_eq!(
            f.edit(f.workspace, f.page, "embedded")
                .await
                .unwrap_err()
                .code(),
            Code::ReadOnly
        );
        assert_eq!(
            f.create(f.workspace).await.unwrap_err().code(),
            Code::ReadOnly
        );
    }
    let private_page = f.create(f.private).await.unwrap();
    f.edit(f.private, private_page, "private").await.unwrap();
}

/// Every non-local operation that walks a Profile's workspaces, or flushes a
/// workspace it was not asked about, keeps working for the private ones once
/// a local client has opened the shared workspace beside them.
#[tokio::test]
async fn an_open_shared_workspace_does_not_fail_operations_over_its_profile() {
    use koru_store_core::shared_local::Refused;
    let f = Fixture::new();
    let other = {
        let mut store = f.state.store.lock().unwrap();
        // A local client opens the shared workspace (any read does).
        store.local_client().documents(f.workspace).unwrap();
        store
            .create_profile("Other", None, None, Locale::default(), at())
            .unwrap()
            .id
    };
    let mut store = f.state.store.lock().unwrap();
    // Profile open: flushes and inspects every placed workspace.
    store
        .ensure_live_workspace(f.owner.profile, "", at())
        .unwrap();
    // Listing repair and pinning of the private workspace.
    store.reconcile_workspace_listing(f.private, at()).unwrap();
    store.set_workspace_pinned(f.private, true, at()).unwrap();
    // Pinning the shared one itself is a closed feature, by name.
    assert_eq!(
        Refused::of(
            &store
                .set_workspace_pinned(f.workspace, true, at())
                .unwrap_err()
        ),
        Some(Refused::Appearance)
    );
    // Usage: the private one answers, the shared one is refused by name.
    store.workspace_usage(f.private).unwrap();
    assert_eq!(
        Refused::of(&store.workspace_usage(f.workspace).unwrap_err()),
        Some(Refused::Usage)
    );
    // Replacement selection walks the Profile's other workspaces too: moving
    // the private one away flushes the open shared sibling.
    store
        .move_workspace_replacing(f.private, other, "", at())
        .unwrap();
    // Moving the shared one is refused by name.
    assert_eq!(
        Refused::of(&store.move_workspace(f.workspace, other).unwrap_err()),
        Some(Refused::Move)
    );
    drop(store);
    // The workspace manager's batch answers for the Profile without the
    // shared workspace instead of failing whole.
    let router = koru_store_api::router_for_trusted_requests(f.state.clone());
    let mut request = axum::http::Request::builder()
        .method("GET")
        .uri(format!(
            "/v1/profiles/{}/workspace-usage",
            f.owner.profile.to_storage()
        ))
        .body(axum::body::Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(koru_store_api::auth::Caller {
            scopes: koru_store_core::model::Scope::ALL.to_vec(),
            label: "fixture".into(),
        });
    use tower::ServiceExt;
    let response = router.oneshot(request).await.unwrap();
    assert!(response.status().is_success(), "{}", response.status());
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    let body = String::from_utf8(bytes.to_vec()).unwrap();
    assert!(!body.contains(&f.workspace.to_storage()), "{body}");
}
