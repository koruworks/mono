// SPDX-License-Identifier: MPL-2.0

//! A shared workspace through the Store worker's typed queue: the operations
//! an embedded MCP edit uses (`ApplyDocumentUpdate`, `CreateDocument`) and the
//! worker's search, with the local member installed through `AppState`.

use super::*;
use koru_store_api::AppState;
use koru_store_core::collaboration::*;
use koru_store_core::shared_local::{LocalMember, Refused};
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
struct Members(Mutex<HashMap<ProfileId, Actor>>);

impl LocalMember for Members {
    fn acting(&self, _: WorkspaceId, placement: ProfileId) -> Result<Actor> {
        self.0
            .lock()
            .unwrap()
            .get(&placement)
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

    fn act_as(&self, profile: ProfileId) {
        self.state
            .store
            .lock()
            .unwrap()
            .move_workspace(self.workspace, profile)
            .unwrap();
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

#[tokio::test]
async fn the_embedded_edit_path_admits_by_role() {
    let f = Fixture::new();
    f.edit(f.workspace, f.page, "owner").await.unwrap();
    let created = f.create(f.workspace).await.unwrap();
    f.edit(f.workspace, created, "into the new page")
        .await
        .unwrap();

    let (editor, _) = f.member(Role::Editor);
    let (viewer, _) = f.member(Role::Viewer);
    f.act_as(editor);
    f.edit(f.workspace, f.page, "editor").await.unwrap();
    f.create(f.workspace).await.unwrap();
    f.act_as(viewer);
    assert_eq!(
        f.edit(f.workspace, f.page, "viewer")
            .await
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
    assert_eq!(
        f.create(f.workspace).await.unwrap_err().code(),
        Code::Forbidden
    );
    // The viewer still reads what the writers wrote.
    let snapshot = f
        .state
        .store
        .lock()
        .unwrap()
        .snapshot(f.workspace, f.page)
        .unwrap();
    let loaded = loro::LoroDoc::new();
    loaded.import(&snapshot).unwrap();
    assert!(loaded.get_text("text").to_string().contains("editor"));
    // A private workspace beside it is untouched by any of this.
    let private_page = f.create(f.private).await.unwrap();
    f.edit(f.private, private_page, "private").await.unwrap();
}

#[tokio::test]
async fn the_worker_search_names_its_refusal_for_a_shared_workspace() {
    let f = Fixture::new();
    let request = |workspace: WorkspaceId| -> koru_store_wire::search::SearchRequest {
        serde_json::from_value(serde_json::json!({
            "text": "anything",
            "workspaces": [workspace.to_storage()],
        }))
        .unwrap()
    };
    let refused = crate::daemon::search_for_test(&f.state, &request(f.workspace)).unwrap_err();
    assert_eq!(Refused::of(&refused), Some(Refused::Search));
    // A private scope reaches the (absent) index exactly as before.
    let private = crate::daemon::search_for_test(&f.state, &request(f.private)).unwrap_err();
    assert_eq!(private.code(), Code::SearchUnavailable);
}
