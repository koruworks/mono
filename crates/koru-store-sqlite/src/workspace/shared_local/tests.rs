// SPDX-License-Identifier: MPL-2.0

//! A shared workspace on its own device, through the real Store over real
//! in-memory SQLite: who may read and write, what a manifest change may name,
//! what a crash leaves behind, and what stays closed.

use super::*;
use koru_store_core::collaboration::*;
use koru_store_core::manifest::Manifest;
use koru_store_core::service::{Backend, Store};
use koru_store_core::shared_local::{LocalAccess, LocalMember, Refused};
use koru_store_core::{Locale, ProfileId, WorkspaceId};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// One named shared-cache memory database per workspace, each held open by an
/// anchor connection so a second Store (a restart) finds the same bytes.
struct Inner {
    prefix: String,
    anchors: Mutex<HashMap<WorkspaceId, Connection>>,
}

#[derive(Clone)]
struct Memory(Arc<Inner>);

fn connect(uri: &str) -> Connection {
    Connection::open_with_flags(
        uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
            | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
            | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .unwrap()
}

impl Memory {
    fn uri(&self, id: WorkspaceId) -> String {
        format!("file:{}-{}?mode=memory&cache=shared", self.0.prefix, id)
    }
}

impl Backend for Memory {
    type Workspace = SqliteWorkspace;
    type Blobs = crate::blobs::SqliteBlobs;
    fn open_workspace(&self, id: WorkspaceId) -> Result<SqliteWorkspace> {
        let uri = self.uri(id);
        self.0
            .anchors
            .lock()
            .unwrap()
            .entry(id)
            .or_insert_with(|| connect(&uri));
        SqliteWorkspace::from_connection(connect(&uri))
    }
    fn create_workspace(&self, id: WorkspaceId) -> Result<SqliteWorkspace> {
        self.open_workspace(id)
    }
    fn delete_workspace(&self, _: WorkspaceId) -> Result<()> {
        panic!("memory fixture")
    }
    fn objects(&self) -> Result<Self::Blobs> {
        panic!("no blob access")
    }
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

/// Test authority: a key is the hash of the message; `check_current` vouches
/// for the listed actors while `current` holds.
struct Keys {
    current: AtomicBool,
    deny_effect: AtomicBool,
    actors: Mutex<Vec<Actor>>,
}

impl Authority for Keys {
    fn verify_history(&self, _: WorkspaceId, _: &Actor, message: &[u8], sig: &[u8]) -> Result<()> {
        if signature(message) == sig {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn check_current(&self, _: WorkspaceId, actor: &Actor) -> Result<()> {
        if self.current.load(Ordering::SeqCst) && self.actors.lock().unwrap().contains(actor) {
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
        if self.deny_effect.load(Ordering::SeqCst) {
            return Err(koru_store_core::local_pending::authoritative_denial(
                "test authoritative effect denial",
            ));
        }
        self.check_current(workspace, actor)?;
        effect()
    }
}

/// The local-actor seam under test: this device's Actor per local Profile,
/// and which of them acts (by default, the placement Profile's).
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

struct NoReferences;
impl koru_store_core::shared_blobs::ReferenceExtractor for NoReferences {
    fn extract(&self, _: &str, _: loro::LoroDoc) -> Result<Vec<String>> {
        Ok(vec![])
    }
}

type TestStore = Store<crate::SqliteCatalog, Memory>;

fn at() -> Timestamp {
    Timestamp::from_millis(1000)
}

struct Fixture {
    store: TestStore,
    backend: Memory,
    catalog: koru_sqlite::MemoryName,
    genesis: SignedGenesis,
    keys: Arc<Keys>,
    members: Arc<Members>,
    workspace: WorkspaceId,
    page: DocumentId,
    /// A client replica of the page, for typing into it.
    source: loro::LoroDoc,
    owner: Actor,
    pending: HashMap<DocumentId, koru_store_core::local_pending::LocalPublicationV1>,
}

impl Fixture {
    fn new() -> Self {
        Self::build(false)
    }

    fn format_three() -> Self {
        Self::build(true)
    }

    fn build(format_three: bool) -> Self {
        let backend = Memory(Arc::new(Inner {
            prefix: format!("shared-local-{}", DocumentId::new()),
            anchors: Mutex::new(HashMap::new()),
        }));
        let catalog = koru_sqlite::MemoryName::fresh("shared-local-catalog");
        let mut store = Store::open(
            crate::SqliteCatalog::in_named_memory(&catalog).unwrap(),
            backend.clone(),
        )
        .unwrap();
        let profile = store
            .create_profile("Owner", None, None, Locale::default(), at())
            .unwrap();
        let workspace = store
            .create_workspace(profile.id, "Shared", at())
            .unwrap()
            .id;
        let page = store
            .local_client()
            .create_document(workspace, "Page", "page", None, None, at())
            .unwrap()
            .0;
        let source = loro::LoroDoc::new();
        source.set_peer_id(101).unwrap();
        source.get_text("text").insert(0, "seed").unwrap();
        source.commit();
        store
            .local_client()
            .apply_update(
                workspace,
                page,
                source.export(loro::ExportMode::all_updates()).unwrap(),
                at(),
                UpdateOrigin::Store,
            )
            .unwrap();
        store.flush(workspace, page, at()).unwrap();
        let owner = bound(profile.id, [2; 16]);
        let keys = Arc::new(Keys {
            current: AtomicBool::new(true),
            deny_effect: AtomicBool::new(false),
            actors: Mutex::new(vec![owner.clone()]),
        });
        let basis = ActivationBasis {
            workspace,
            actor: owner.clone(),
            authority_id: [1; 32],
        };
        let genesis = if format_three {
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
                let source = store
                    .capture_sealed_content(&basis, id, keys.as_ref())
                    .unwrap();
                prep.extract(source, &NoReferences).unwrap();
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
            genesis
        } else {
            let body = store
                .prepare_shared_activation(basis, [4; 16], DocumentId::new(), keys.as_ref(), at())
                .unwrap();
            let genesis = SignedGenesis {
                signature: signature(&SignedGenesis::signing_bytes(&body).unwrap()),
                body,
            };
            store
                .activate_shared_workspace(&genesis, keys.as_ref(), at())
                .unwrap();
            genesis
        };
        let members = Arc::new(Members::default());
        members
            .0
            .lock()
            .unwrap()
            .insert(owner.profile, owner.clone());
        let mut fixture = Self {
            store,
            backend,
            catalog,
            genesis,
            keys,
            members,
            workspace,
            page,
            source,
            owner,
            pending: HashMap::new(),
        };
        fixture.install(true);
        fixture
    }

    fn access(&self) -> LocalAccess {
        LocalAccess {
            authority: self.keys.clone(),
            member: self.members.clone(),
        }
    }

    fn install(&mut self, yes: bool) {
        if yes {
            let access = self.access();
            self.store.set_local_access(access);
        }
    }

    /// A second Store over the same bytes: what a restart opens.
    fn reopen(&self) -> TestStore {
        let mut store = Store::open(
            crate::SqliteCatalog::in_named_memory(&self.catalog).unwrap(),
            self.backend.clone(),
        )
        .unwrap();
        store.set_local_access(self.access());
        store
    }

    fn repo(&self) -> SqliteWorkspace {
        SqliteWorkspace::from_connection(connect(&self.backend.uri(self.workspace))).unwrap()
    }

    fn rows(&self) -> i64 {
        connect(&self.backend.uri(self.workspace))
            .query_row("SELECT count(*) FROM loro_updates", [], |row| row.get(0))
            .unwrap()
    }

    fn data_version(&self, connection: &Connection) -> i64 {
        connection
            .query_row("PRAGMA data_version", [], |row| row.get(0))
            .unwrap()
    }

    fn type_into_page(&self, text: &str) -> Vec<u8> {
        let before = self.source.oplog_vv();
        self.source.get_text("text").insert(0, text).unwrap();
        self.source.commit();
        self.source
            .export(loro::ExportMode::updates(&before))
            .unwrap()
    }

    fn manifest_id(&mut self) -> DocumentId {
        self.store
            .local_client()
            .manifest_id(self.workspace)
            .unwrap()
    }

    /// A client replica of the manifest, as a room join would give one, told
    /// the sharing identity by its trusted source (here, the test).
    fn manifest_client(&mut self, peer: u64) -> Manifest {
        let id = self.manifest_id();
        let mut manifest = Manifest::from_snapshot(
            &self
                .store
                .local_client()
                .snapshot(self.workspace, id)
                .unwrap(),
        )
        .unwrap();
        manifest.set_peer_id(peer).unwrap();
        manifest
            .accept_sharing(self.genesis.body.governance, self.genesis.id().unwrap())
            .unwrap();
        manifest
    }

    /// Send one manifest change from a client, as the manifest room does.
    fn send_manifest(&mut self, client: &Manifest, before: &loro::VersionVector) -> Result<()> {
        let id = self.manifest_id();
        let delta = client.export_updates_since(before).unwrap();
        let publication = self.publication(id)?;
        self.store
            .local_client_with_publication(publication)
            .apply_update(self.workspace, id, delta, at(), UpdateOrigin::Store)?;
        self.store
            .local_client()
            .flush(self.workspace, id, at())
            .map(|_| ())
    }

    fn send_page(&mut self, bytes: Vec<u8>) -> Result<()> {
        let publication = self.publication(self.page)?;
        self.store
            .local_client_with_publication(publication)
            .apply_update(self.workspace, self.page, bytes, at(), UpdateOrigin::Store)?;
        self.store
            .local_client()
            .flush(self.workspace, self.page, at())
            .map(|_| ())
    }

    fn publication(
        &mut self,
        document: DocumentId,
    ) -> Result<koru_store_core::local_pending::LocalPublicationV1> {
        use koru_store_core::local_pending::*;
        let basis = self
            .store
            .local_client()
            .local_sharing(self.workspace)?
            .and_then(|sharing| sharing.publication_basis)
            .ok_or_else(|| authoritative_denial("fixture member cannot publish"))?;
        if let Some(publication) = self.pending.get(&document)
            && publication.basis == basis
        {
            return Ok(publication.clone());
        }
        let publication = LocalPublicationV1 {
            branch_id: LocalPendingBranchId::new(),
            basis,
        };
        let manifest = self.store.local_client().manifest_id(self.workspace)?;
        self.store.local_client().probe_local_pending(
            self.workspace,
            &[LocalPendingRegistration {
                branch_id: publication.branch_id,
                document,
                kind: if document == manifest {
                    LocalPendingResourceKind::Manifest
                } else {
                    LocalPendingResourceKind::Content
                },
                basis: Some(publication.basis.clone()),
                observed_held: false,
            }],
            true,
            true,
        )?;
        self.pending.insert(document, publication.clone());
        Ok(publication)
    }

    /// A local Profile granted `role`, with its own Actor on this device.
    fn member(&mut self, role: Role) -> (ProfileId, FactId) {
        let profile = self
            .store
            .create_profile(&format!("{role:?}"), None, None, Locale::default(), at())
            .unwrap()
            .id;
        let actor = bound(profile, [2; 16]);
        let actor_binding = actor.binding;
        self.keys.actors.lock().unwrap().push(actor.clone());
        self.members.0.lock().unwrap().insert(profile, actor);
        let fact = self.sign(
            &[],
            Action::Grant {
                target: profile,
                expected: None,
                role,
                pin: self.pinned().then_some(actor_binding),
            },
        );
        if self.pinned() {
            self.store
                .apply_governance_grant(
                    &fact,
                    &reference(profile, [2; 16]),
                    self.keys.as_ref(),
                    at(),
                )
                .unwrap();
        } else {
            self.store
                .apply_governance_fact(&fact, self.keys.as_ref(), at())
                .unwrap();
        }
        (profile, fact.id().unwrap())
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

    /// Governance format 3: Grants pin the member's device.
    fn pinned(&self) -> bool {
        self.genesis.body.issues_invitations()
    }

    /// Choose the acting member through the local-actor seam. A shared
    /// workspace cannot be moved to another Profile.
    fn act_as(&mut self, profile: ProfileId) {
        *self.members.1.lock().unwrap() = Some(profile);
    }

    fn descriptor(&self, id: DocumentId) -> Option<ResourceDescriptor> {
        self.repo().resource_descriptor(id).unwrap()
    }
}

fn code<T: std::fmt::Debug>(result: Result<T>) -> Code {
    result.unwrap_err().code()
}

#[test]
fn the_owner_edits_creates_renames_moves_deletes_and_reopens_cleanly() {
    let mut f = Fixture::new();
    // Edit the page through the room path: apply then flush.
    let frame = f.type_into_page("Hello ");
    f.send_page(frame.clone()).unwrap();
    let journal = f.repo().updates_after(f.page, None).unwrap();
    let last = journal.last().unwrap();
    assert_eq!(last.bytes, frame);
    let UpdateOrigin::SharedContentV1 { delivery } = &last.origin else {
        panic!("a member's write records its delivery")
    };
    assert_eq!(delivery.actor, f.owner);

    // Create one document over the HTTP shape and one seeded, as the app does.
    let (created, delta) = f
        .store
        .local_client()
        .create_document(f.workspace, "Created", "page", None, None, at())
        .unwrap();
    assert!(!delta.is_empty());
    let initial = {
        let doc = loro::LoroDoc::new();
        doc.get_text("text").insert(0, "first").unwrap();
        doc.commit();
        doc.export(loro::ExportMode::all_updates()).unwrap()
    };
    let candidate = DocumentId::new();
    let seed_publication = f.publication(candidate).unwrap();
    let seeded = f
        .store
        .local_client_with_publication(seed_publication.clone())
        .create_seeded_document(
            f.workspace,
            "Seeded",
            "page",
            None,
            None,
            "test",
            "key-1",
            "hash-1",
            Some(candidate),
            initial.clone(),
            at(),
        )
        .unwrap();
    assert!(!seeded.replayed);
    assert_eq!(seeded.initial_update, initial);
    let replay = f
        .store
        .local_client_with_publication(seed_publication)
        .create_seeded_document(
            f.workspace,
            "Seeded",
            "page",
            None,
            None,
            "test",
            "key-1",
            "hash-1",
            Some(candidate),
            initial.clone(),
            at(),
        )
        .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.document, seeded.document);
    assert!(replay.manifest_delta.is_none());

    // Rename and move from a client replica, through the manifest room.
    let mut client = f.manifest_client(777);
    let before = client.version();
    client.rename_document(created, "Renamed").unwrap();
    client.move_document(created, Some(f.page), 0).unwrap();
    f.send_manifest(&client, &before).unwrap();
    // Rename through the Store too, and trash the seeded one.
    f.store
        .local_client()
        .rename_document_entry(f.workspace, f.page, "Page renamed", at())
        .unwrap();
    f.store
        .local_client()
        .trash_document_entry(f.workspace, seeded.document, at(), None)
        .unwrap();
    // Delete for good (empty trash) from the client: not offered in a shared
    // workspace (Q55), and refused whoever sends it. The trashed document
    // stays, in the bin.
    let mut client = f.manifest_client(778);
    let before = client.version();
    client.remove_document(seeded.document).unwrap();
    let refused = f.send_manifest(&client, &before).unwrap_err();
    assert_eq!(Refused::of(&refused), Some(Refused::Purge), "{refused:?}");

    let entries = f.store.local_client().documents(f.workspace).unwrap();
    let renamed = entries.iter().find(|entry| entry.id == created).unwrap();
    assert_eq!(renamed.title, "Renamed");
    assert_eq!(renamed.parent, Some(f.page));
    assert!(
        entries
            .iter()
            .any(|entry| entry.id == seeded.document && entry.trashed_at.is_some()),
        "the refused purge removed the trashed document"
    );

    // Restart: the workspace opens, lists and reads, with no CorruptState.
    let mut reopened = f.reopen();
    let listed = reopened.local_client().documents(f.workspace).unwrap();
    assert_eq!(listed.len(), entries.len());
    let page = reopened
        .local_client()
        .snapshot(f.workspace, f.page)
        .unwrap();
    let loaded = loro::LoroDoc::new();
    loaded.import(&page).unwrap();
    assert_eq!(loaded.get_text("text").to_string(), "Hello seed");
    // Descriptors: every manifest resource has its own, and the deleted
    // document's stays, still content of this workspace.
    for entry in &listed {
        let descriptor = f.descriptor(entry.id).expect("described");
        assert_eq!(descriptor.kind, ResourceKind::Content);
        assert_eq!(descriptor.workspace, f.workspace);
        assert_eq!(descriptor.genesis, f.genesis.id().unwrap());
    }
    assert_eq!(
        f.descriptor(seeded.document).unwrap().kind,
        ResourceKind::Content
    );
    assert!(f.descriptor(created).is_some());
    // And the reopened Store keeps editing.
    let frame = f.type_into_page("again ");
    let publication = f.publication(f.page).unwrap();
    reopened
        .local_client_with_publication(publication)
        .apply_update(f.workspace, f.page, frame, at(), UpdateOrigin::Store)
        .unwrap();
    reopened
        .local_client()
        .flush(f.workspace, f.page, at())
        .unwrap();
}

#[test]
fn a_crash_inside_the_commit_leaves_neither_the_entry_nor_its_descriptor() {
    for point in [FailPoint::AfterDescriptors, FailPoint::AfterJournal] {
        // Store-side creation: entry, descriptor and row in one transaction.
        let mut f = Fixture::new();
        let entries_before = f.store.local_client().documents(f.workspace).unwrap().len();
        FAIL_LOCAL_COMMIT.with(|slot| slot.set(Some(point)));
        let failed =
            f.store
                .local_client()
                .create_document(f.workspace, "Lost", "page", None, None, at());
        FAIL_LOCAL_COMMIT.with(|slot| slot.set(None));
        assert_eq!(code(failed), Code::StorageFailed, "{point:?}");
        let mut reopened = f.reopen();
        let listed = reopened.local_client().documents(f.workspace).unwrap();
        assert_eq!(listed.len(), entries_before, "{point:?}");
        assert_eq!(
            f.repo().resource_descriptors().unwrap().len(),
            // manifest, governance and the page
            3,
            "{point:?}"
        );

        // Room-side: a client adds an entry; the flush crashes.
        let mut f = Fixture::new();
        let mut client = f.manifest_client(779);
        let before = client.version();
        let new = DocumentId::new();
        client.add_document(new, "Client", "page", None).unwrap();
        let id = f.manifest_id();
        let publication = f.publication(id).unwrap();
        f.store
            .local_client_with_publication(publication)
            .apply_update(
                f.workspace,
                id,
                client.export_updates_since(&before).unwrap(),
                at(),
                UpdateOrigin::Store,
            )
            .unwrap();
        FAIL_LOCAL_COMMIT.with(|slot| slot.set(Some(point)));
        let failed = f.store.local_client().flush(f.workspace, id, at());
        FAIL_LOCAL_COMMIT.with(|slot| slot.set(None));
        assert_eq!(code(failed), Code::StorageFailed, "{point:?}");
        let mut reopened = f.reopen();
        assert!(
            reopened
                .local_client()
                .documents(f.workspace)
                .unwrap()
                .iter()
                .all(|entry| entry.id != new),
            "{point:?}"
        );
        assert!(f.descriptor(new).is_none(), "{point:?}");
        // The retained window commits both once storage recovers.
        f.store.local_client().flush(f.workspace, id, at()).unwrap();
        let mut reopened = f.reopen();
        assert!(
            reopened
                .local_client()
                .documents(f.workspace)
                .unwrap()
                .iter()
                .any(|entry| entry.id == new)
        );
        assert!(f.descriptor(new).is_some());
    }
}

#[test]
fn writers_write_and_a_viewer_a_removed_member_or_a_stranger_cannot() {
    let mut f = Fixture::format_three();
    let (editor, _) = f.member(Role::Editor);
    let (admin, _) = f.member(Role::Admin);
    let (viewer, _) = f.member(Role::Viewer);
    for (profile, writes) in [(editor, true), (admin, true), (viewer, false)] {
        f.act_as(profile);
        let frame = f.type_into_page("x");
        let rows = f.rows();
        let result = f.send_page(frame);
        let manifest = f
            .store
            .local_client()
            .create_document(f.workspace, "By member", "page", None, None, at())
            .map(|_| ());
        let rename = f
            .store
            .local_client()
            .rename_document_entry(f.workspace, f.page, "Retitled", at())
            .map(|_| ());
        if writes {
            result.unwrap();
            manifest.unwrap();
            rename.unwrap();
        } else {
            assert_eq!(code(result), Code::Forbidden);
            assert_eq!(code(manifest), Code::Forbidden);
            assert_eq!(code(rename), Code::Forbidden);
            assert_eq!(f.rows(), rows, "a refused write adds no journal row");
            // The viewer's replica still matches durable state: it reads.
            f.store
                .local_client()
                .snapshot(f.workspace, f.page)
                .unwrap();
            assert!(!f.store.local_client().local_member_may_write(f.workspace));
            let mut client = f.manifest_client(780);
            let before = client.version();
            client.trash_document(f.page, at(), None).unwrap();
            assert_eq!(code(f.send_manifest(&client, &before)), Code::Forbidden);
        }
    }

    // A member removed in governance refuses on the next write.
    let mut f = Fixture::new();
    let (editor, grant) = f.member(Role::Editor);
    f.act_as(editor);
    f.send_page(f.type_into_page("before removal ")).unwrap();
    let remove = f.sign(
        &[grant],
        Action::Remove {
            target: editor,
            expected: Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(grant),
            },
        },
    );
    f.store
        .apply_governance_fact(&remove, f.keys.as_ref(), at())
        .unwrap();
    let frame = f.type_into_page("after removal ");
    assert_eq!(code(f.send_page(frame)), Code::Forbidden);
    assert_eq!(
        code(f.store.local_client().snapshot(f.workspace, f.page)),
        Code::Forbidden
    );

    // A local Profile that is not a member at all.
    let stranger = f
        .store
        .create_profile("Stranger", None, None, Locale::default(), at())
        .unwrap()
        .id;
    let actor = bound(stranger, [2; 16]);
    f.keys.actors.lock().unwrap().push(actor.clone());
    f.members.0.lock().unwrap().insert(stranger, actor);
    f.act_as(stranger);
    let frame = f.type_into_page("stranger ");
    assert_eq!(code(f.send_page(frame)), Code::Forbidden);
    assert_eq!(
        code(f.store.local_client().manifest_id(f.workspace)),
        Code::Forbidden
    );

    // An actor the authority no longer vouches for refuses, reads included.
    f.act_as(f.owner.profile);
    f.keys.current.store(false, Ordering::SeqCst);
    assert_eq!(
        code(f.store.local_client().snapshot(f.workspace, f.page)),
        Code::Forbidden
    );
    f.keys.current.store(true, Ordering::SeqCst);
    f.store
        .local_client()
        .snapshot(f.workspace, f.page)
        .unwrap();
}

#[test]
fn a_flush_after_losing_write_access_drops_the_refused_window() {
    let mut f = Fixture::new();
    let (editor, grant) = f.member(Role::Editor);
    f.act_as(editor);
    let frame = f.type_into_page("queued ");
    let publication = f.publication(f.page).unwrap();
    f.store
        .local_client_with_publication(publication)
        .apply_update(f.workspace, f.page, frame, at(), UpdateOrigin::Store)
        .unwrap();
    let remove = f.sign(
        &[grant],
        Action::Remove {
            target: editor,
            expected: Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(grant),
            },
        },
    );
    f.store
        .apply_governance_fact(&remove, f.keys.as_ref(), at())
        .unwrap();
    let rows = f.rows();
    assert_eq!(
        code(f.store.local_client().flush(f.workspace, f.page, at())),
        Code::Forbidden
    );
    assert_eq!(f.rows(), rows);
    // The refused bytes left the Store's replica too: the owner reads the
    // durable page, not the removed editor's queued edit.
    f.act_as(f.owner.profile);
    let loaded = loro::LoroDoc::new();
    loaded
        .import(
            &f.store
                .local_client()
                .snapshot(f.workspace, f.page)
                .unwrap(),
        )
        .unwrap();
    assert_eq!(loaded.get_text("text").to_string(), "seed");
    assert_eq!(
        f.store
            .local_client()
            .flush(f.workspace, f.page, at())
            .unwrap(),
        None
    );
}

#[test]
fn a_manifest_change_cannot_name_another_workspace_or_reuse_a_deleted_id() {
    let mut f = Fixture::new();
    // A document owned by another, private, workspace on this device.
    let other = f
        .store
        .create_workspace(f.owner.profile, "Private", at())
        .unwrap()
        .id;
    let foreign = f
        .store
        .local_client()
        .create_document(other, "Elsewhere", "page", None, None, at())
        .unwrap()
        .0;
    let mut client = f.manifest_client(781);
    let before = client.version();
    client
        .add_document(foreign, "Stolen", "page", None)
        .unwrap();
    assert_eq!(code(f.send_manifest(&client, &before)), Code::Forbidden);
    // Nothing of it reached the live manifest or the descriptors.
    assert!(
        f.store
            .local_client()
            .documents(f.workspace)
            .unwrap()
            .iter()
            .all(|entry| entry.id != foreign)
    );
    assert!(f.descriptor(foreign).is_none());

    // A document cannot be deleted for good (Q55). Bringing a purged id back
    // (one an older build deleted for good) is in `live_manifest`.
    let (gone, _) = f
        .store
        .local_client()
        .create_document(f.workspace, "Gone", "page", None, None, at())
        .unwrap();
    let mut client = f.manifest_client(782);
    let before = client.version();
    client.remove_document(gone).unwrap();
    assert_eq!(
        Refused::of(&f.send_manifest(&client, &before).unwrap_err()),
        Some(Refused::Purge)
    );
    assert!(
        f.store
            .local_client()
            .documents(f.workspace)
            .unwrap()
            .iter()
            .any(|entry| entry.id == gone)
    );

    // The manifest and governance ids are never content.
    let mut client = f.manifest_client(784);
    let before = client.version();
    client
        .add_document(f.genesis.body.governance, "Authority", "page", None)
        .unwrap();
    assert_eq!(code(f.send_manifest(&client, &before)), Code::Forbidden);

    // Workspace settings belong to governance once shared.
    let client = f.manifest_client(785);
    let before = client.version();
    client.set_name("Renamed through the manifest").unwrap();
    assert_eq!(
        Refused::of(&f.send_manifest(&client, &before).unwrap_err()),
        Some(Refused::Appearance)
    );

    // An update whose ancestors are missing is refused, not parked.
    let mut client = f.manifest_client(786);
    let first = client.version();
    client.rename_document(f.page, "One").unwrap();
    let middle = client.version();
    client.rename_document(f.page, "Two").unwrap();
    let id = f.manifest_id();
    let publication = f.publication(id).unwrap();
    assert_eq!(
        code(
            f.store
                .local_client_with_publication(publication)
                .apply_update(
                    f.workspace,
                    id,
                    client.export_updates_since(&middle).unwrap(),
                    at(),
                    UpdateOrigin::Store
                )
        ),
        Code::CrdtRejected
    );
    let _ = first;
    let rows = f.rows();
    let frame = {
        let before = f.source.oplog_vv();
        f.source.get_text("text").insert(0, "a").unwrap();
        f.source.commit();
        let skipped = f.source.oplog_vv();
        f.source.get_text("text").insert(0, "b").unwrap();
        f.source.commit();
        let _ = before;
        f.source
            .export(loro::ExportMode::updates(&skipped))
            .unwrap()
    };
    assert_eq!(code(f.send_page(frame)), Code::CrdtRejected);
    assert_eq!(f.rows(), rows);

    // Peer and Cloud delivery stay closed, with the old refusal.
    let frame = f.type_into_page("cloud");
    assert_eq!(
        code(f.store.local_client().apply_update(
            f.workspace,
            f.page,
            frame,
            at(),
            UpdateOrigin::Cloud {
                logical_replica_id: [9; 16]
            }
        )),
        Code::ReadOnly
    );
    // The workspace still opens cleanly after all of it.
    f.reopen().local_client().documents(f.workspace).unwrap();
}

#[test]
fn reads_by_a_member_write_nothing_and_publish_nothing() {
    let mut f = Fixture::new();
    let (viewer, _) = f.member(Role::Viewer);
    f.act_as(viewer);
    let _ = f.store.take_committed();
    let watcher = connect(&f.backend.uri(f.workspace));
    let data_version = f.data_version(&watcher);
    let rows = f.rows();
    let manifest = f.store.local_client().manifest_id(f.workspace).unwrap();
    f.store
        .local_client()
        .snapshot(f.workspace, manifest)
        .unwrap();
    f.store
        .local_client()
        .snapshot(f.workspace, f.page)
        .unwrap();
    f.store.local_client().version(f.workspace, f.page).unwrap();
    f.store
        .local_client()
        .updates_since(f.workspace, f.page, &loro::VersionVector::default())
        .unwrap();
    f.store.local_client().documents(f.workspace).unwrap();
    assert_eq!(
        f.store
            .local_client()
            .flush(f.workspace, f.page, at())
            .unwrap(),
        None
    );
    assert_eq!(f.data_version(&watcher), data_version);
    assert_eq!(f.rows(), rows);
    assert!(f.store.take_committed().is_empty());

    // A described page reads; retained bytes that are not described do not.
    let retained = DocumentId::new();
    {
        let connection = connect(&f.backend.uri(f.workspace));
        connection
            .execute(
                "INSERT INTO loro_documents (id, kind, latest_checkpoint_seq, version_vector, frontiers, updated_at)
                 VALUES (?1, 'document', NULL, x'', x'', 0)",
                [retained.to_storage()],
            )
            .unwrap();
    }
    assert_eq!(
        code(f.store.local_client().snapshot(f.workspace, retained)),
        Code::Forbidden
    );
}

#[test]
fn without_a_local_member_a_shared_workspace_refuses_as_before() {
    let mut f = Fixture::new();
    let mut store = Store::open(
        crate::SqliteCatalog::in_named_memory(&f.catalog).unwrap(),
        f.backend.clone(),
    )
    .unwrap();
    assert_eq!(code(store.manifest_id(f.workspace)), Code::ReadOnly);
    assert_eq!(code(store.snapshot(f.workspace, f.page)), Code::ReadOnly);
    let frame = f.type_into_page("refused");
    assert_eq!(
        code(store.apply_update(f.workspace, f.page, frame, at(), UpdateOrigin::Store)),
        Code::ReadOnly
    );
    assert_eq!(
        code(store.create_document(f.workspace, "No", "page", None, None, at())),
        Code::ReadOnly
    );
    // The fixture's own Store, which has one, still works.
    f.store
        .local_client()
        .snapshot(f.workspace, f.page)
        .unwrap();
}

#[test]
fn closed_features_answer_their_typed_refusal() {
    let mut f = Fixture::new();
    let refused = |error: Error| Refused::of(&error);
    assert_eq!(
        refused(
            f.store
                .history_entries(f.workspace, f.page, None, 10)
                .unwrap_err()
        ),
        Some(Refused::History)
    );
    assert_eq!(
        refused(f.store.blobs(f.workspace).unwrap_err()),
        Some(Refused::Blobs)
    );
    assert_eq!(
        refused(f.store.export_workspace(f.workspace, at()).unwrap_err()),
        Some(Refused::Export)
    );
    assert_eq!(
        refused(
            f.store
                .set_workspace_appearance(f.workspace, None, Some("red"), false, false)
                .unwrap_err()
        ),
        Some(Refused::Appearance)
    );
    assert_eq!(
        refused(
            f.store
                .import_document(f.workspace, "Imported", "page", None, vec![1], at())
                .unwrap_err()
        ),
        Some(Refused::Import)
    );
    assert_eq!(
        refused(
            f.store
                .ensure_file_note(f.workspace, f.page, at())
                .unwrap_err()
        ),
        Some(Refused::Blobs)
    );
    let frame = f.type_into_page("retained");
    assert_eq!(
        refused(
            f.store
                .apply_update_retained(f.workspace, f.page, frame, at(), UpdateOrigin::Store, ())
                .unwrap_err()
        ),
        Some(Refused::Blobs)
    );
    let other = f
        .store
        .create_workspace(f.owner.profile, "Private", at())
        .unwrap()
        .id;
    assert_eq!(
        refused(
            f.store
                .transfer_documents(f.workspace, other, f.page, None, 0, at())
                .unwrap_err()
        ),
        Some(Refused::Transfer)
    );
    // Events need the file-backed reservation; the server suite covers them.
    // The same calls on a private workspace keep their private behavior.
    let page = f
        .store
        .local_client()
        .create_document(other, "Private page", "page", None, None, at())
        .unwrap()
        .0;
    f.store.history_entries(other, page, None, 10).unwrap();
    // A page is not a file: the private refusal, not the shared one.
    assert_eq!(
        code(f.store.ensure_file_note(other, page, at())),
        Code::InvalidRequest
    );
}

mod adversarial;
mod big_document;
mod live_content;
mod live_manifest;
mod live_manifest_review;
mod live_session;
mod local_pending;
mod measure;
mod pinned;
mod read_publication;
mod refusals;
mod rereview;
mod unshared_kinds;
