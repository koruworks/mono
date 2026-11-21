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
mod former_copy;
mod own_copy;
pub(crate) mod room_publication;

fn at() -> Timestamp {
    Timestamp::from_millis(1_770_000_000_000)
}

/// One test key signs for every device here. Ed25519 is deterministic, so a
/// host check that compares `signature(message)` still works for formats 1
/// and 2; governance format 3 checks each signature against the pinned
/// reference's key, which names this key.
fn test_key() -> koru_device::DeviceSigningKey {
    koru_device::DeviceSigningKey::from_secret_bytes([5; 32])
}
fn signature(message: &[u8]) -> Vec<u8> {
    test_key().sign_message(message).as_bytes().to_vec()
}
/// `profile`'s zero-edge origin reference on `device`, under the test key.
fn reference(
    profile: koru_store_core::ProfileId,
    device: [u8; 16],
) -> koru_store_core::profile_units::binding::BindingReference {
    let identity = koru_store_core::profile_units::binding::DeviceIdentity {
        device,
        public_key: *test_key().public_key().as_bytes(),
        endpoint: [device[0]; 32],
    };
    koru_store_core::profile_units::binding::BindingReference::device_chain(
        profile,
        identity,
        identity,
        vec![],
    )
    .unwrap()
}
/// The Actor of `profile` on `device`, bound by its origin reference.
fn bound(profile: koru_store_core::ProfileId, device: [u8; 16]) -> Actor {
    Actor {
        profile,
        device,
        binding: reference(profile, device).id().unwrap(),
    }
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
struct Members(Mutex<HashMap<ProfileId, Actor>>, Mutex<Option<ProfileId>>);

impl LocalMember for Members {
    fn acting(&self, _: WorkspaceId, placement: ProfileId) -> koru_store_core::Result<Actor> {
        let acting = self.1.lock().unwrap().unwrap_or(placement);
        self.0
            .lock()
            .unwrap()
            .get(&acting)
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
        let catalog = SqliteCatalog::in_memory().unwrap();
        let mut store: KoruStore = Store::open(catalog, SqliteBackend::in_memory()).unwrap();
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
        let owner = bound(profile.id, [2; 16]);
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
        prep.enable_invitations(reference(profile.id, [2; 16]))
            .unwrap();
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
        // These transport-neutral positive fixtures explicitly establish a
        // fresh admitted branch. Route tests below exercise retained contexts.
        let room = match &message {
            ProtocolMessage::JoinRequest { room_id, .. }
            | ProtocolMessage::DocUpdate { room_id, .. } => Room::parse(room_id),
            _ => None,
        };
        let mut guard = self.store();
        let publication = room.as_ref().and_then(|room| {
            let target = protocol::resolve(&mut guard.local_client(), room)
                .ok()
                .flatten()?;
            let basis = guard
                .local_client()
                .local_sharing(target.workspace)
                .ok()
                .flatten()?
                .publication_basis?;
            let publication = koru_store_core::local_pending::LocalPublicationV1 {
                branch_id: koru_store_core::local_pending::LocalPendingBranchId::new(),
                basis,
            };
            guard
                .local_client()
                .admit_local_pending_room(
                    &publication,
                    matches!(room, Room::Document(_)).then_some(target.document),
                    true,
                    true,
                )
                .unwrap();
            Some(publication)
        });
        match publication {
            Some(publication) => protocol::handle(
                &mut guard.local_client_with_publication(publication),
                &caller(),
                message,
                at(),
            ),
            None => protocol::handle(&mut guard.local_client(), &caller(), message, at()),
        }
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
        let actor = bound(profile, [2; 16]);
        let pin = actor.binding;
        self.keys.actors.lock().unwrap().push(actor.clone());
        self.members.0.lock().unwrap().insert(profile, actor);
        let fact = self.sign(
            &[],
            Action::Grant {
                target: profile,
                expected: None,
                role,
                pin: Some(pin),
            },
        );
        self.store()
            .apply_governance_grant(
                &fact,
                &reference(profile, [2; 16]),
                self.keys.as_ref(),
                at(),
            )
            .unwrap();
        (profile, fact.id().unwrap())
    }

    /// Choose the acting member through the seam; a shared workspace cannot
    /// be moved to another Profile.
    fn act_as(&self, profile: ProfileId) {
        *self.members.1.lock().unwrap() = Some(profile);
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
fn pending_room_auth_rechecks_current_access_and_replaces_subscriptions() {
    use crate::routes::sync::handle_and_register;
    use koru_store_core::local_pending::*;
    let f = Fixture::new();
    let room = Room::Document(f.page);
    let who = f.state.rooms.next_connection();
    let (outgoing, mut received) = tokio::sync::mpsc::unbounded_channel();
    let mut publications = HashMap::new();
    let update = || ProtocolMessage::DocUpdate {
        crdt: CrdtType::Loro,
        room_id: room.to_id(),
        updates: vec![f.type_into_page("retained")],
        batch_id: BatchId([77; 8]),
    };
    let unjoined = handle_and_register(
        &f.state,
        &caller(),
        update(),
        who,
        &outgoing,
        &mut publications,
    )
    .unwrap();
    assert_eq!(acked(&unjoined), UpdateStatusCode::PermissionDenied);
    let join = |auth| ProtocolMessage::JoinRequest {
        crdt: CrdtType::Loro,
        room_id: room.to_id(),
        auth,
        version: vec![],
    };
    handle_and_register(
        &f.state,
        &caller(),
        join(vec![]),
        who,
        &outgoing,
        &mut publications,
    )
    .unwrap();
    let first = received.try_recv().unwrap();
    assert!(matches!(
        loro_protocol::encoding::try_decode(&first),
        Some(ProtocolMessage::JoinResponseOk {
            permission: Permission::Read,
            ..
        })
    ));
    while received.try_recv().is_ok() {}
    let readonly = handle_and_register(
        &f.state,
        &caller(),
        update(),
        who,
        &outgoing,
        &mut publications,
    )
    .unwrap();
    assert_eq!(acked(&readonly), UpdateStatusCode::PermissionDenied);
    let basis = f
        .store()
        .local_client()
        .local_sharing(f.workspace)
        .unwrap()
        .unwrap()
        .publication_basis
        .unwrap();
    let publication = LocalPublicationV1 {
        branch_id: LocalPendingBranchId::new(),
        basis,
    };
    let auth = serde_json::to_vec(&LocalPendingAuthV1 {
        version: AUTH_VERSION,
        publication: publication.clone(),
    })
    .unwrap();
    handle_and_register(
        &f.state,
        &caller(),
        join(auth.clone()),
        who,
        &outgoing,
        &mut publications,
    )
    .unwrap();
    let first = received.try_recv().unwrap();
    assert!(matches!(
        loro_protocol::encoding::try_decode(&first),
        Some(ProtocolMessage::JoinResponseOk {
            permission: Permission::Write,
            ..
        })
    ));
    while received.try_recv().is_ok() {}
    // A retained source must be dependency complete after earlier refusals.
    let bytes = f.source.export(loro::ExportMode::all_updates()).unwrap();
    let accepted = handle_and_register(
        &f.state,
        &caller(),
        ProtocolMessage::DocUpdate {
            crdt: CrdtType::Loro,
            room_id: room.to_id(),
            updates: vec![bytes],
            batch_id: BatchId([78; 8]),
        },
        who,
        &outgoing,
        &mut publications,
    )
    .unwrap();
    assert_eq!(acked(&accepted), UpdateStatusCode::Ok);
    let held = f
        .store()
        .local_client()
        .hold_registered_publication(
            f.workspace,
            &publication,
            LocalPendingHoldReason::ObservedDenied,
        )
        .unwrap();
    assert_eq!(
        held.status,
        LocalPendingStatus::Held(LocalPendingHoldReason::ObservedDenied)
    );
    let before = f
        .store()
        .local_client()
        .snapshot(f.workspace, f.page)
        .unwrap();
    // A historical hold does not override the Owner's current write access.
    // Rejoin keeps the exact capture identity and does not rewrite content.
    handle_and_register(
        &f.state,
        &caller(),
        join(auth.clone()),
        who,
        &outgoing,
        &mut publications,
    )
    .unwrap();
    let rejoined = received.try_recv().unwrap();
    assert!(matches!(
        loro_protocol::encoding::try_decode(&rejoined),
        Some(ProtocolMessage::JoinResponseOk {
            permission: Permission::Write,
            ..
        })
    ));
    assert_eq!(publications.get(&room), Some(&publication));
    assert_eq!(f.state.rooms.subscribers(&room), 1);
    assert_eq!(
        f.store()
            .local_client()
            .snapshot(f.workspace, f.page)
            .unwrap(),
        before
    );
    while received.try_recv().is_ok() {}
    // Losing actual current binding authority must refuse that same rejoin
    // and remove both the old read subscription and publication context.
    f.keys.current.store(false, Ordering::SeqCst);
    let failed = handle_and_register(
        &f.state,
        &caller(),
        join(auth),
        who,
        &outgoing,
        &mut publications,
    )
    .unwrap();
    assert!(matches!(
        failed.reply,
        Some(ProtocolMessage::JoinError { .. })
    ));
    assert!(publications.is_empty());
    assert_eq!(f.state.rooms.subscribers(&room), 0);
    f.state
        .rooms
        .broadcast(&room, f.state.rooms.next_connection(), vec![42]);
    assert!(received.try_recv().is_err());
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
    let mut manifest = {
        let mut guard = f.store();
        let mut store = guard.local_client();
        let id = store.manifest_id(f.workspace).unwrap();
        koru_store_core::manifest::Manifest::from_snapshot(
            &store.snapshot(f.workspace, id).unwrap(),
        )
        .unwrap()
    };
    manifest.set_peer_id(900).unwrap();
    // The client is told the sharing identity by a trusted source (here the
    // test); the manifest's own stamp never makes it writable.
    manifest
        .accept_sharing(f.genesis.body.governance, f.genesis.id().unwrap())
        .unwrap();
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
    let actor = bound(stranger, [2; 16]);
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
    let before = f
        .store()
        .local_client()
        .version(f.workspace, f.page)
        .unwrap();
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
    let snapshot = f
        .store()
        .local_client()
        .snapshot(f.workspace, f.page)
        .unwrap();
    assert!(!snapshot.is_empty());
    assert_eq!(
        f.store()
            .local_client()
            .version(f.workspace, f.page)
            .unwrap(),
        before
    );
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

#[tokio::test]
async fn pending_http_seed_keeps_original_bytes_but_rechecks_current_access() {
    use koru_store_core::local_pending::*;
    let f = Fixture::new();
    let candidate = DocumentId::new();
    let basis = f
        .store()
        .local_client()
        .local_sharing(f.workspace)
        .unwrap()
        .unwrap()
        .publication_basis
        .unwrap();
    let publication = LocalPublicationV1 {
        branch_id: LocalPendingBranchId::new(),
        basis,
    };
    let document = loro::LoroDoc::new();
    document
        .get_text("text")
        .insert(0, "retained seed")
        .unwrap();
    document.commit();
    let mut seed = koru_store_wire::SeedDocumentWithCandidateRequest {
        publication: None,
        candidate,
        title: "Seed".into(),
        kind: "page".into(),
        parent: None,
        index: None,
        idempotency_key: "pending-seed".into(),
        request_hash: "same-semantic-request".into(),
        initial_update: document.export(loro::ExportMode::all_updates()).unwrap(),
    };
    let route = format!("/v2/internal/workspaces/{}/documents/seeded", f.workspace);
    let (status, _) = status_and_body(
        &f.state,
        "POST",
        route.clone(),
        Some(serde_json::to_value(&seed).unwrap()),
    )
    .await;
    assert_eq!(status, axum::http::StatusCode::FORBIDDEN);
    let mut registration = LocalPendingRegistration {
        branch_id: publication.branch_id,
        document: candidate,
        kind: LocalPendingResourceKind::Content,
        basis: None, // Legacy capture: current access still permits publication.
        observed_held: true,
    };
    let probe = format!("/v1/workspaces/{}/local-pending/probe", f.workspace);
    let (status, reply) = status_and_body(
        &f.state,
        "POST",
        probe.clone(),
        Some(
            serde_json::to_value(koru_store_wire::LocalPendingProbeRequest {
                branches: vec![registration.clone()],
            })
            .unwrap(),
        ),
    )
    .await;
    assert!(status.is_success(), "{reply}");
    let reply: koru_store_wire::LocalPendingProbeReply = serde_json::from_value(reply).unwrap();
    assert_eq!(reply.branches[0].status, LocalPendingStatus::Pending);
    seed.publication = Some(publication.clone());
    let (status, _) = status_and_body(
        &f.state,
        "POST",
        route.clone(),
        Some(serde_json::to_value(&seed).unwrap()),
    )
    .await;
    assert!(status.is_success());
    let original = seed.initial_update.clone();
    document.get_text("text").insert(0, "different ").unwrap();
    document.commit();
    seed.initial_update = document.export(loro::ExportMode::all_updates()).unwrap();
    let (status, _) = status_and_body(
        &f.state,
        "POST",
        route.clone(),
        Some(serde_json::to_value(&seed).unwrap()),
    )
    .await;
    assert_eq!(
        status,
        axum::http::StatusCode::CONFLICT,
        "changed retained bytes were falsely acknowledged"
    );
    seed.initial_update = original;
    seed.candidate = DocumentId::new();
    let (status, _) = status_and_body(
        &f.state,
        "POST",
        route.clone(),
        Some(serde_json::to_value(&seed).unwrap()),
    )
    .await;
    assert_eq!(
        status,
        axum::http::StatusCode::CONFLICT,
        "branch rebound to another candidate"
    );
    seed.candidate = candidate;
    registration.observed_held = true;
    let (status, reply) = status_and_body(
        &f.state,
        "POST",
        probe,
        Some(
            serde_json::to_value(koru_store_wire::LocalPendingProbeRequest {
                branches: vec![registration],
            })
            .unwrap(),
        ),
    )
    .await;
    assert!(status.is_success(), "{reply}");
    let reply: koru_store_wire::LocalPendingProbeReply = serde_json::from_value(reply).unwrap();
    assert_eq!(reply.branches[0].status, LocalPendingStatus::Pending);
    let (status, _) = status_and_body(
        &f.state,
        "POST",
        route,
        Some(serde_json::to_value(&seed).unwrap()),
    )
    .await;
    assert!(status.is_success());
}

#[tokio::test]
async fn closed_routes_answer_their_typed_refusal_and_private_ones_work() {
    let f = Fixture::new();
    // Search, task and attribute queries refuse in the server's ports, after
    // their own scope checks; see `legacy_private` and `search` there.
    for (workspace, document) in [(f.workspace, f.page), (f.private, f.private_page)] {
        let shared = workspace == f.workspace;
        let id = workspace.to_storage();
        let doc = document.to_storage();
        // History, blobs, export, file notes, appearance. The appearance is
        // the Owner's signed governance fact once shared, and this Store has
        // no sharing service to sign one, so it answers the refusal by name;
        // the rule itself (the Owner changes it, nobody else) is pinned with
        // the real signer in koru-store-server's `first_share` member tests.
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
        // An internal reader of the same Store, which never states a local
        // client, keeps the old refusal even with the seam installed.
        if shared {
            assert_eq!(
                f.store().snapshot(workspace, document).unwrap_err().code(),
                Code::ReadOnly
            );
        }
    }
}

/// A room keeps relaying updates to a connection that joined while its member
/// could read and was later removed. Every local client acts as the one
/// member the seam names today, so no other person is behind that socket;
/// the next slice that admits more than one acting member per device must
/// re-check membership at relay time (`routes::sync`, where a broadcast is
/// fanned out) and close the room for a member who lost read access.
#[test]
#[ignore = "pending: relay-time membership re-check belongs to the slice that adds per-client members"]
fn a_member_removed_after_joining_stops_receiving_room_updates() {
    let f = Fixture::new();
    let (viewer, grant) = f.member(Role::Viewer);
    f.act_as(viewer);
    assert_eq!(permission(&f.join(&f.page_room())), Permission::Read);
    let remove = f.sign(
        &[grant],
        Action::Remove {
            target: viewer,
            expected: Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(grant),
            },
        },
    );
    f.store()
        .apply_governance_fact(&remove, f.keys.as_ref(), at())
        .unwrap();
    // Expected: the room no longer relays to the removed viewer's socket.
    // `protocol::handle` has no per-connection membership to consult yet.
    panic!("no relay-time membership check exists yet");
}

/// A room batch `[good, gapped]`: the gapped update is refused, which drops
/// the document's queued window with the good update in it, and the whole
/// batch is answered refused. Deliberate: a batch is acknowledged as one, and
/// the client resends the good update with its next attempt.
#[test]
fn a_room_batch_with_a_gapped_update_is_refused_whole() {
    let f = Fixture::new();
    let before = f
        .store()
        .local_client()
        .version(f.workspace, f.page)
        .unwrap();
    let good = f.type_into_page("good ");
    let r = f.source.fork();
    r.set_peer_id(201).unwrap();
    r.get_text("text").insert(0, "RRRRRR").unwrap();
    r.commit();
    let q = r.fork();
    q.set_peer_id(301).unwrap();
    q.get_text("text").insert(0, "Q").unwrap();
    q.commit();
    let gapped = q
        .export(loro::ExportMode::updates_in_range(vec![
            loro::IdSpan::new(201, 0, 2),
            loro::IdSpan::new(301, 0, 1),
        ]))
        .unwrap();
    let outcome = f.send(ProtocolMessage::DocUpdate {
        crdt: CrdtType::Loro,
        room_id: f.page_room(),
        updates: vec![good.clone(), gapped],
        batch_id: BatchId([9; 8]),
    });
    assert_eq!(acked(&outcome), UpdateStatusCode::InvalidUpdate);
    assert!(outcome.broadcast.is_none() && !outcome.durable_change);
    // Neither update is durable or visible: the good one went with the window.
    assert_eq!(
        f.store()
            .local_client()
            .version(f.workspace, f.page)
            .unwrap(),
        before
    );
    let loaded = loro::LoroDoc::new();
    loaded
        .import(
            &f.store()
                .local_client()
                .snapshot(f.workspace, f.page)
                .unwrap(),
        )
        .unwrap();
    assert_eq!(loaded.get_text("text").to_string(), "seed");
    // Resent alone, the good update commits.
    let outcome = f.update(&f.page_room(), good);
    assert_eq!(acked(&outcome), UpdateStatusCode::Ok);
}
