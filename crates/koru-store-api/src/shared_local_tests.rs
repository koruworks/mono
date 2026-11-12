// SPDX-License-Identifier: MPL-2.0

//! A shared workspace through the routes the app already uses: the manifest
//! and document rooms, the snapshot and the closed routes, with the local
//! member installed through `AppState`'s seam over a real SQLite Store.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use koru_store_core::collaboration::*;
use koru_store_core::errors::Code;
use koru_store_core::ids::{DocumentId, ProfileId, WorkspaceId};
use koru_store_core::model::{Scope, Timestamp};
use koru_store_core::service::Store;
use koru_store_core::shared_local::{LocalMember, Refused};
use koru_store_core::text::Locale;
use koru_store_sqlite::{SqliteBackend, SqliteCatalog};
use loro_protocol::protocol::{
    BatchId, CrdtType, JoinErrorCode, Permission, ProtocolMessage, UpdateStatusCode,
};
use tower::ServiceExt;

use crate::auth::Caller;
use crate::protocol;
use crate::rooms::Room;
use crate::state::{AppState, KoruStore};

fn at() -> Timestamp {
    Timestamp::from_millis(1_770_000_000_000)
}

/// Not a signature scheme: verifiable, which is all the governance replay
/// needs from a test authority.
fn signature(message: &[u8]) -> Vec<u8> {
    message.iter().rev().take(64).copied().collect()
}

struct Keys {
    current: AtomicBool,
    actors: Mutex<Vec<Actor>>,
}

impl Authority for Keys {
    fn verify_history(
        &self,
        _: WorkspaceId,
        _: &Actor,
        message: &[u8],
        sig: &[u8],
    ) -> koru_store_core::Result<()> {
        if signature(message) == sig {
            Ok(())
        } else {
            Err(koru_store_core::Error::bare(Code::Forbidden))
        }
    }
    fn check_current(&self, _: WorkspaceId, actor: &Actor) -> koru_store_core::Result<()> {
        if self.current.load(Ordering::SeqCst) && self.actors.lock().unwrap().contains(actor) {
            Ok(())
        } else {
            Err(koru_store_core::Error::bare(Code::Forbidden))
        }
    }
    fn check_activation(&self, basis: &ActivationBasis) -> koru_store_core::Result<()> {
        self.check_current(basis.workspace, &basis.actor)
    }
    fn with_current(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> koru_store_core::Result<()>,
    ) -> koru_store_core::Result<()> {
        self.check_current(workspace, actor)?;
        effect()
    }
}

#[derive(Default)]
struct Members(Mutex<HashMap<ProfileId, Actor>>);

impl LocalMember for Members {
    fn acting(&self, _: WorkspaceId, placement: ProfileId) -> koru_store_core::Result<Actor> {
        self.0
            .lock()
            .unwrap()
            .get(&placement)
            .cloned()
            .ok_or_else(|| koru_store_core::Error::bare(Code::Forbidden))
    }
}

struct NoReferences;
impl koru_store_core::shared_blobs::ReferenceExtractor for NoReferences {
    fn extract(&self, _: &str, _: loro::LoroDoc) -> koru_store_core::Result<Vec<String>> {
        Ok(vec![])
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    state: Arc<AppState>,
    keys: Arc<Keys>,
    members: Arc<Members>,
    genesis: SignedGenesis,
    owner: Actor,
    workspace: WorkspaceId,
    private: WorkspaceId,
    page: DocumentId,
    private_page: DocumentId,
    source: loro::LoroDoc,
}

fn caller() -> Caller {
    Caller {
        scopes: Scope::ALL.to_vec(),
        label: "test".into(),
    }
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let catalog = SqliteCatalog::open(&dir.path().join("catalog.db")).unwrap();
        let mut store: KoruStore = Store::open(catalog, SqliteBackend::new(dir.path())).unwrap();
        let profile = store
            .create_profile("Owner", None, None, Locale::parse("en").unwrap(), at())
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
        let private_page = store
            .create_document(private, "Private page", "page", None, None, at())
            .unwrap()
            .0;
        let source = loro::LoroDoc::new();
        source.set_peer_id(101).unwrap();
        source.get_text("text").insert(0, "seed").unwrap();
        source.commit();
        for (workspace, document) in [(workspace, page), (private, private_page)] {
            store
                .apply_update(
                    workspace,
                    document,
                    source.export(loro::ExportMode::all_updates()).unwrap(),
                    at(),
                    koru_store_core::ports::UpdateOrigin::Store,
                )
                .unwrap();
            store.flush(workspace, document, at()).unwrap();
        }
        let owner = Actor {
            profile: profile.id,
            device: [2; 16],
            binding: BindingEvidenceId([3; 32]),
        };
        let keys = Arc::new(Keys {
            current: AtomicBool::new(true),
            actors: Mutex::new(vec![owner.clone()]),
        });
        let basis = ActivationBasis {
            workspace,
            actor: owner.clone(),
            authority_id: [1; 32],
        };
        let mut prep = store
            .begin_sealed_activation(
                basis.clone(),
                [4; 16],
                DocumentId::new(),
                keys.as_ref(),
                at(),
            )
            .unwrap()
            .decode()
            .unwrap();
        while let Some(id) = prep.next_resource() {
            let captured = store
                .capture_sealed_content(&basis, id, keys.as_ref())
                .unwrap();
            prep.extract(captured, &NoReferences).unwrap();
        }
        prep.enable_invitations();
        let body = prep.signing_body().unwrap();
        let genesis = SignedGenesis {
            signature: signature(&SignedGenesis::signing_bytes(&body).unwrap()),
            body,
        };
        let sealed = prep.stage(genesis.clone(), keys.as_ref(), at()).unwrap();
        store
            .commit_sealed_activation(&sealed, keys.as_ref())
            .unwrap();
        let state = Arc::new(AppState::new(
            store,
            "<root>".into(),
            "internal-debug".into(),
            1_770_000_000_000,
        ));
        let members = Arc::new(Members::default());
        members
            .0
            .lock()
            .unwrap()
            .insert(owner.profile, owner.clone());
        // The seam, in the order a host would install it.
        assert!(state.set_collaboration_authority(keys.clone()));
        assert!(state.set_local_member(members.clone()));
        Self {
            _dir: dir,
            state,
            keys,
            members,
            genesis,
            owner,
            workspace,
            private,
            page,
            private_page,
            source,
        }
    }

    fn store(&self) -> std::sync::MutexGuard<'_, KoruStore> {
        self.state.store.lock().unwrap()
    }

    fn send(&self, message: ProtocolMessage) -> protocol::Outcome {
        protocol::handle(&mut self.store(), &caller(), message, at())
    }

    fn page_room(&self) -> String {
        Room::Document(self.page).to_id()
    }

    fn type_into_page(&self, text: &str) -> Vec<u8> {
        let before = self.source.oplog_vv();
        self.source.get_text("text").insert(0, text).unwrap();
        self.source.commit();
        self.source
            .export(loro::ExportMode::updates(&before))
            .unwrap()
    }

    fn update(&self, room: &str, bytes: Vec<u8>) -> protocol::Outcome {
        self.send(ProtocolMessage::DocUpdate {
            crdt: CrdtType::Loro,
            room_id: room.into(),
            updates: vec![bytes],
            batch_id: BatchId([7; 8]),
        })
    }

    fn join(&self, room: &str) -> protocol::Outcome {
        self.send(ProtocolMessage::JoinRequest {
            crdt: CrdtType::Loro,
            room_id: room.into(),
            auth: Vec::new(),
            version: Vec::new(),
        })
    }

    fn sign(&self, deps: &[FactId], action: Action) -> SignedFact {
        let body = FactBody {
            workspace: self.workspace,
            governance: self.genesis.body.governance,
            genesis: self.genesis.id().unwrap(),
            actor: self.owner.clone(),
            issuer_generation: Generation::Initial,
            dependencies: deps.iter().copied().collect(),
            action,
        };
        SignedFact {
            signature: signature(&SignedFact::signing_bytes(&body).unwrap()),
            body,
        }
    }

    fn member(&self, role: Role) -> (ProfileId, FactId) {
        let profile = self
            .store()
            .create_profile(
                &format!("{role:?}"),
                None,
                None,
                Locale::parse("en").unwrap(),
                at(),
            )
            .unwrap()
            .id;
        let actor = Actor {
            profile,
            device: [2; 16],
            binding: BindingEvidenceId([9; 32]),
        };
        self.keys.actors.lock().unwrap().push(actor.clone());
        self.members.0.lock().unwrap().insert(profile, actor);
        let fact = self.sign(
            &[],
            Action::Grant {
                target: profile,
                expected: None,
                role,
            },
        );
        self.store()
            .apply_governance_fact(&fact, self.keys.as_ref(), at())
            .unwrap();
        (profile, fact.id().unwrap())
    }

    fn act_as(&self, profile: ProfileId) {
        self.store()
            .move_workspace(self.workspace, profile)
            .unwrap();
    }
}

fn acked(outcome: &protocol::Outcome) -> UpdateStatusCode {
    match &outcome.reply {
        Some(ProtocolMessage::Ack { status, .. }) => *status,
        other => panic!("not an ack: {other:?}"),
    }
}

fn permission(outcome: &protocol::Outcome) -> Permission {
    match &outcome.reply {
        Some(ProtocolMessage::JoinResponseOk { permission, .. }) => *permission,
        other => panic!("not a join: {other:?}"),
    }
}

#[test]
fn members_write_through_the_rooms_by_role_and_a_viewer_cannot() {
    let f = Fixture::new();
    let manifest_room = Room::Manifest(f.workspace).to_id();
    // The Owner joins both rooms with write permission and edits the page.
    assert_eq!(permission(&f.join(&manifest_room)), Permission::Write);
    assert_eq!(permission(&f.join(&f.page_room())), Permission::Write);
    let outcome = f.update(&f.page_room(), f.type_into_page("owner "));
    assert_eq!(acked(&outcome), UpdateStatusCode::Ok);
    assert!(outcome.broadcast.is_some() && outcome.durable_change);
    // A manifest change through its room: a new entry, described on commit.
    let manifest = {
        let mut store = f.store();
        let id = store.manifest_id(f.workspace).unwrap();
        koru_store_core::manifest::Manifest::from_snapshot(
            &store.snapshot(f.workspace, id).unwrap(),
        )
        .unwrap()
    };
    manifest.set_peer_id(900).unwrap();
    let mut manifest = manifest;
    let before = manifest.version();
    manifest
        .rename_document(f.page, "Renamed in the room")
        .unwrap();
    let outcome = f.update(
        &manifest_room,
        manifest.export_updates_since(&before).unwrap(),
    );
    assert_eq!(acked(&outcome), UpdateStatusCode::Ok);

    let (editor, editor_grant) = f.member(Role::Editor);
    let (admin, _) = f.member(Role::Admin);
    let (viewer, _) = f.member(Role::Viewer);
    for (profile, writes) in [(editor, true), (admin, true), (viewer, false)] {
        f.act_as(profile);
        let expected = if writes {
            Permission::Write
        } else {
            Permission::Read
        };
        assert_eq!(permission(&f.join(&f.page_room())), expected);
        let outcome = f.update(&f.page_room(), f.type_into_page("member "));
        if writes {
            assert_eq!(acked(&outcome), UpdateStatusCode::Ok);
            assert!(outcome.broadcast.is_some());
        } else {
            assert_eq!(acked(&outcome), UpdateStatusCode::PermissionDenied);
            assert!(outcome.broadcast.is_none() && !outcome.durable_change);
        }
    }

    // Removed in governance: the next write refuses.
    f.act_as(editor);
    let remove = f.sign(
        &[editor_grant],
        Action::Remove {
            target: editor,
            expected: Expected {
                generation: Generation::Granted(editor_grant),
                predecessor: Some(editor_grant),
            },
        },
    );
    f.store()
        .apply_governance_fact(&remove, f.keys.as_ref(), at())
        .unwrap();
    let outcome = f.update(&f.page_room(), f.type_into_page("removed "));
    assert_eq!(acked(&outcome), UpdateStatusCode::PermissionDenied);

    // A local Profile that is not a member cannot even join.
    let stranger = f
        .store()
        .create_profile("Stranger", None, None, Locale::parse("en").unwrap(), at())
        .unwrap()
        .id;
    let actor = Actor {
        profile: stranger,
        device: [2; 16],
        binding: BindingEvidenceId([10; 32]),
    };
    f.keys.actors.lock().unwrap().push(actor.clone());
    f.members.0.lock().unwrap().insert(stranger, actor);
    f.act_as(stranger);
    match f.join(&f.page_room()).reply {
        Some(ProtocolMessage::JoinError { code, app_code, .. }) => {
            assert_eq!(code, JoinErrorCode::AppError);
            assert_eq!(app_code.as_deref(), Some(Code::Forbidden.as_str()));
        }
        other => panic!("a stranger joined: {other:?}"),
    }
    let outcome = f.update(&f.page_room(), f.type_into_page("stranger "));
    assert_eq!(acked(&outcome), UpdateStatusCode::PermissionDenied);
}

#[test]
fn a_members_reads_publish_no_write_and_no_revision() {
    let f = Fixture::new();
    let (viewer, _) = f.member(Role::Viewer);
    f.act_as(viewer);
    let _ = f.store().take_committed();
    let before = f.store().version(f.workspace, f.page).unwrap();
    let outcome = f.join(&f.page_room());
    assert_eq!(permission(&outcome), Permission::Read);
    assert!(!outcome.durable_change);
    let Some(ProtocolMessage::DocUpdate { updates, .. }) = outcome.broadcast else {
        panic!("a fresh client gets the page as its catch-up")
    };
    let loaded = loro::LoroDoc::new();
    loaded.import(&updates[0]).unwrap();
    assert_eq!(loaded.get_text("text").to_string(), "seed");
    let outcome = f.join(&Room::Manifest(f.workspace).to_id());
    assert!(!outcome.durable_change);
    let snapshot = f.store().snapshot(f.workspace, f.page).unwrap();
    assert!(!snapshot.is_empty());
    assert_eq!(f.store().version(f.workspace, f.page).unwrap(), before);
    assert!(f.store().take_committed().is_empty());
}

async fn status_and_body(
    state: &Arc<AppState>,
    method: &str,
    uri: String,
    body: Option<serde_json::Value>,
) -> (axum::http::StatusCode, serde_json::Value) {
    let router = crate::router_for_trusted_requests(state.clone());
    let mut request = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(match body {
            Some(body) => axum::body::Body::from(serde_json::to_vec(&body).unwrap()),
            None => axum::body::Body::empty(),
        })
        .unwrap();
    request.extensions_mut().insert(caller());
    let response = router.oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null),
    )
}

fn assert_refused(status: axum::http::StatusCode, body: &serde_json::Value, refused: Refused) {
    assert!(!status.is_success(), "{refused:?}: {status}");
    assert_eq!(
        body["code"],
        Code::SharedWorkspaceUnsupported.as_str(),
        "{refused:?}: {body}"
    );
    assert!(
        body.to_string().contains(refused.as_str()),
        "{refused:?}: {body}"
    );
}

/// A search port that records which calls reached it.
#[derive(Default)]
struct Searches(Mutex<u32>);
impl crate::routes::search::SearchService for Searches {
    fn search(
        &self,
        _: &crate::routes::search::WorkspaceSearchScope,
        _: &koru_store_wire::search::SearchRequest,
    ) -> Result<koru_store_wire::search::SearchResponse, koru_store_core::Error> {
        *self.0.lock().unwrap() += 1;
        Err(koru_store_core::Error::new(
            Code::StorageFailed,
            "reached the index",
        ))
    }
    fn record_navigation(
        &self,
        _: &crate::routes::search::WorkspaceSearchScope,
        _: &koru_store_wire::search::Navigation,
    ) -> Result<(), koru_store_core::Error> {
        Ok(())
    }
}

#[tokio::test]
async fn closed_routes_answer_their_typed_refusal_and_private_ones_work() {
    let f = Fixture::new();
    let searches = Arc::new(Searches::default());
    assert!(f.state.set_search_service(searches.clone()));
    for (workspace, document) in [(f.workspace, f.page), (f.private, f.private_page)] {
        let shared = workspace == f.workspace;
        let id = workspace.to_storage();
        let doc = document.to_storage();
        // Search over a named workspace.
        let (status, body) = status_and_body(
            &f.state,
            "POST",
            "/v1/search".into(),
            Some(serde_json::json!({"text": "seed", "workspaces": [id]})),
        )
        .await;
        if shared {
            assert_refused(status, &body, Refused::Search);
        } else {
            assert_eq!(body["code"], Code::StorageFailed.as_str(), "{body}");
        }
        // Task queries.
        let tasks = koru_store_wire::tasks::TaskQuery {
            workspaces: vec![workspace],
            ..serde_json::from_value(serde_json::json!({})).unwrap()
        };
        let answer = crate::routes::tasks::answer(&f.state, tasks);
        if shared {
            let error = answer.err().unwrap().into_error();
            assert_eq!(Refused::of(&error), Some(Refused::Tasks));
        } else {
            answer.unwrap();
        }
        // History, blobs, export, file notes, appearance.
        for (method, uri, body, refused) in [
            (
                "GET",
                format!("/v1/workspaces/{id}/documents/{doc}/history"),
                None,
                Refused::History,
            ),
            (
                "GET",
                format!("/v1/workspaces/{id}/blobs"),
                None,
                Refused::Blobs,
            ),
            (
                "POST",
                format!("/v1/workspaces/{id}/export"),
                None,
                Refused::Export,
            ),
            (
                "PATCH",
                format!("/v1/workspaces/{id}/appearance"),
                Some(serde_json::json!({"color": "red"})),
                Refused::Appearance,
            ),
        ] {
            let (status, body) = status_and_body(&f.state, method, uri.clone(), body).await;
            if shared {
                assert_refused(status, &body, refused);
            } else {
                assert!(status.is_success(), "{uri}: {status} {body}");
            }
        }
        // Workspace-derived events.
        let prepared = f.store().prepare_private_workspace_read(workspace).unwrap();
        let reserved = prepared();
        if shared {
            assert_eq!(Refused::of(&reserved.err().unwrap()), Some(Refused::Events));
        } else {
            reserved.unwrap();
        }
        // The snapshot route reads for a member and as before otherwise.
        let (status, _) = status_and_body(
            &f.state,
            "POST",
            format!("/v1/workspaces/{id}/snapshot/{doc}"),
            None,
        )
        .await;
        assert!(status.is_success(), "snapshot {id}: {status}");
    }
    assert_eq!(
        *searches.0.lock().unwrap(),
        1,
        "only the private search reached the index"
    );
}
