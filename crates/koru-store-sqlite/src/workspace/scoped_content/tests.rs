// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::collaboration::*;
use koru_store_core::scoped_content::*;
use koru_store_core::service::{Backend, Store};
use koru_store_core::{Locale, ProfileId, WorkspaceId};
use std::cell::{Cell, RefCell};

mod live;

struct Memory(String);
fn connect(uri: &str) -> Connection {
    Connection::open_with_flags(
        uri,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE
            | rusqlite::OpenFlags::SQLITE_OPEN_CREATE
            | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .unwrap()
}
impl Backend for Memory {
    type Workspace = SqliteWorkspace;
    type Blobs = crate::blobs::SqliteBlobs;
    fn open_workspace(&self, _: WorkspaceId) -> Result<SqliteWorkspace> {
        SqliteWorkspace::from_connection(connect(&self.0))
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
struct Evidence {
    current: Cell<bool>,
    actors: RefCell<Vec<Actor>>,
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
impl Authority for Evidence {
    fn verify_history(&self, _: WorkspaceId, _: &Actor, message: &[u8], sig: &[u8]) -> Result<()> {
        if signature(message) == sig {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn check_current(&self, _: WorkspaceId, actor: &Actor) -> Result<()> {
        if self.current.get() && self.actors.borrow().contains(actor) {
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
struct Interleave<'a> {
    authority: &'a Evidence,
    before: RefCell<Option<Box<dyn FnMut() -> Result<()> + 'a>>>,
}
impl Authority for Interleave<'_> {
    fn verify_history(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        message: &[u8],
        sig: &[u8],
    ) -> Result<()> {
        self.authority
            .verify_history(workspace, actor, message, sig)
    }
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> Result<()> {
        self.authority.check_current(workspace, actor)
    }
    fn check_activation(&self, basis: &ActivationBasis) -> Result<()> {
        self.authority.check_activation(basis)
    }
    fn with_current(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        if let Some(mut before) = self.before.borrow_mut().take() {
            before()?;
        }
        self.authority.with_current(workspace, actor, effect)
    }
}
type TestStore = Store<crate::SqliteCatalog, Memory>;
struct Fixture {
    store: TestStore,
    connection: Connection,
    genesis: SignedGenesis,
    authority: Evidence,
    target: Target,
    source: loro::LoroDoc,
    catalog: koru_sqlite::MemoryName,
    uri: String,
}
fn at() -> Timestamp {
    Timestamp::from_millis(1000)
}

#[test]
fn governance_publication_reserves_writer_and_refuses_an_independent_late_cut() {
    let f = Fixture::format_three();
    let mut repo = SqliteWorkspace::from_connection(connect(&f.uri)).unwrap();
    let other = connect(&f.uri);
    let governance = f.genesis.body.governance;
    let genesis = f.genesis.id().unwrap();
    let inactive = repo
        .initialize_admission_fence_atomic(koru_store_core::admission::Target::Workspace(
            f.genesis.body.basis.workspace,
        ))
        .unwrap();
    let fence = repo
        .change_admission_fence_atomic(&koru_store_core::admission::Change::Activate {
            expected: inactive,
            generation: 1,
            transfer: koru_store_core::ids::AdmissionTransferId::new(),
        })
        .unwrap();
    let version = repo.document(governance).unwrap().unwrap().version_vector;
    let data_version: i64 = other
        .query_row("PRAGMA data_version", [], |row| row.get(0))
        .unwrap();
    let published = Cell::new(0);
    repo.publish_governance(
        genesis,
        governance,
        &version,
        &fence,
        &mut || Ok(()),
        &mut || {
            let error = other
                .execute(
                    "UPDATE loro_documents SET version_vector=?1 WHERE id=?2",
                    rusqlite::params![&version, governance.to_storage()],
                )
                .unwrap_err();
            assert!(matches!(
                error.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
            ));
            published.set(published.get() + 1);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(published.get(), 1);
    assert_eq!(
        other
            .query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        data_version
    );
    // Simulate an independently committed position after capture, before the
    // writer reservation. No callback and no queue publication may follow it.
    let mut changed = version.clone();
    changed.push(1);
    other
        .execute(
            "UPDATE loro_documents SET version_vector=?1 WHERE id=?2",
            rusqlite::params![changed, governance.to_storage()],
        )
        .unwrap();
    assert_eq!(
        repo.publish_governance(
            genesis,
            governance,
            &version,
            &fence,
            &mut || Ok(()),
            &mut || {
                published.set(published.get() + 1);
                Ok(())
            }
        )
        .unwrap_err()
        .code(),
        Code::IdempotencyConflict
    );
    assert_eq!(published.get(), 1);
    other
        .execute(
            "UPDATE loro_documents SET version_vector=?1 WHERE id=?2",
            rusqlite::params![version.clone(), governance.to_storage()],
        )
        .unwrap();
    assert!(
        repo.publish_governance(
            genesis,
            governance,
            &version,
            &fence,
            &mut || Err(Error::bare(Code::Forbidden)),
            &mut || {
                published.set(99);
                Ok(())
            }
        )
        .is_err()
    );
    assert_eq!(published.get(), 1);
}

#[test]
fn invitation_fact_rechecks_custody_and_expiry_after_acquiring_the_writer() {
    let mut f = Fixture::format_three();
    let mut repo = SqliteWorkspace::from_connection(connect(&f.uri)).unwrap();
    let other = connect(&f.uri);
    let target = koru_store_core::admission::Target::Workspace(f.genesis.body.basis.workspace);
    let inactive = repo.initialize_admission_fence_atomic(target).unwrap();
    let fence = repo
        .change_admission_fence_atomic(&koru_store_core::admission::Change::Activate {
            expected: inactive,
            generation: 1,
            transfer: koru_store_core::ids::AdmissionTransferId::new(),
        })
        .unwrap();
    let (receipt, held) = f
        .store
        .read_shared_governance_unit(f.genesis.body.basis.workspace, &f.authority)
        .unwrap();
    let expected = held.version();
    let body = FactBody {
        workspace: f.genesis.body.basis.workspace,
        governance: receipt.genesis.body.governance,
        genesis: receipt.genesis_id,
        actor: f.genesis.body.basis.actor.clone(),
        issuer_generation: Generation::Initial,
        dependencies: held.facts().unwrap().keys().copied().collect(),
        action: Action::Issue(InvitationPolicy {
            instance: koru_store_core::ids::AdmissionInvitationId::new(),
            mode: koru_store_core::admission::Mode::OneOff,
            role: Role::Viewer,
            disclosure: Disclosure {
                history: true,
                trash: true,
            },
            expires_at_ms: 2000,
            secret_digest: [7; 32],
            redeemer: Designation {
                generation: fence.generation,
                transfer: fence.transfer.unwrap(),
            },
        }),
    };
    let fact = SignedFact {
        signature: signature(&SignedFact::signing_bytes(&body).unwrap()),
        body,
    };
    let candidate = held.with_fact(&fact, &f.authority).unwrap();
    let batch = UpdateBatch {
        document: fact.body.governance,
        updates: vec![candidate.updates_since(&expected).unwrap()],
        version_vector: candidate.version().encode(),
        frontiers: candidate.frontiers(),
        received_at: at(),
        origins: vec![UpdateOrigin::Store],
    };
    let version = repo
        .document(batch.document)
        .unwrap()
        .unwrap()
        .version_vector;
    let now = Cell::new(1000);
    let checked = Cell::new(false);
    let result = repo.commit_invitation_fact(
        &batch,
        &expected,
        &fence,
        Some(2000),
        &mut || Ok(now.get()),
        &mut || {
            // The callback is after BEGIN IMMEDIATE: another writer cannot enter.
            let error = other
                .execute(
                    "UPDATE loro_documents SET version_vector=?1 WHERE id=?2",
                    rusqlite::params![&version, batch.document.to_storage()],
                )
                .unwrap_err();
            assert!(matches!(
                error.sqlite_error_code(),
                Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
            ));
            checked.set(true);
            now.set(2000);
            Ok(())
        },
        &mut || panic!("the ledger was asked although a check refused"),
    );
    assert!(checked.get());
    assert_eq!(result.unwrap_err().code(), Code::Forbidden);
    assert_eq!(
        repo.document(batch.document)
            .unwrap()
            .unwrap()
            .version_vector,
        version
    );
    now.set(1000);
    assert!(
        repo.commit_invitation_fact(
            &batch,
            &expected,
            &fence,
            Some(2000),
            &mut || Ok(now.get()),
            &mut || Err(Error::bare(Code::Forbidden)),
            &mut || panic!("the ledger was asked although a check refused"),
        )
        .is_err()
    );
    assert_eq!(
        repo.document(batch.document)
            .unwrap()
            .unwrap()
            .version_vector,
        version
    );
    // The governance ledger decides last: its refusal writes nothing.
    assert_eq!(
        repo.commit_invitation_fact(
            &batch,
            &expected,
            &fence,
            Some(2000),
            &mut || Ok(now.get()),
            &mut || Ok(()),
            &mut || Err(Error::bare(Code::StorageFailed)),
        )
        .unwrap_err()
        .code(),
        Code::StorageFailed
    );
    assert_eq!(
        repo.document(batch.document)
            .unwrap()
            .unwrap()
            .version_vector,
        version
    );
    let decided = std::cell::Cell::new(false);
    repo.commit_invitation_fact(
        &batch,
        &expected,
        &fence,
        Some(2000),
        &mut || Ok(now.get()),
        &mut || Ok(()),
        &mut || {
            decided.set(true);
            Ok(())
        },
    )
    .unwrap();
    assert!(decided.get());
    assert_ne!(
        repo.document(batch.document)
            .unwrap()
            .unwrap()
            .version_vector,
        version
    );
}
/// The page has no attachments for the sealed cut to classify.
struct NoReferences;
impl koru_store_core::shared_blobs::ReferenceExtractor for NoReferences {
    fn extract(&self, _: &str, _: loro::LoroDoc) -> Result<Vec<String>> {
        Ok(vec![])
    }
}
impl Fixture {
    fn new() -> Self {
        Self::build(false)
    }
    /// Governance format 3 (sealed, invitation-capable): the format that
    /// carries the Admin role.
    fn format_three() -> Self {
        Self::build(true)
    }
    fn build(format_three: bool) -> Self {
        let uri = format!("file:scoped-{}?mode=memory&cache=shared", DocumentId::new());
        let connection = connect(&uri);
        let catalog = koru_sqlite::MemoryName::fresh("scoped-catalog");
        let mut store = Store::open(
            crate::SqliteCatalog::in_named_memory(&catalog).unwrap(),
            Memory(uri.clone()),
        )
        .unwrap();
        let profile = store
            .create_profile("Owner", None, None, Locale::default(), at())
            .unwrap();
        let workspace = store
            .create_workspace(profile.id, "Shared", at())
            .unwrap()
            .id;
        let document = store
            .create_document(workspace, "Page", "page", None, None, at())
            .unwrap()
            .0;
        let source = loro::LoroDoc::new();
        source.set_peer_id(101).unwrap();
        source.get_text("text").insert(0, "seed").unwrap();
        source.commit();
        store
            .apply_update(
                workspace,
                document,
                source.export(loro::ExportMode::all_updates()).unwrap(),
                at(),
                UpdateOrigin::Store,
            )
            .unwrap();
        store.flush(workspace, document, at()).unwrap();
        let actor = bound(profile.id, [2; 16]);
        let authority = Evidence {
            current: Cell::new(true),
            actors: RefCell::new(vec![actor.clone()]),
        };
        let basis = ActivationBasis {
            workspace,
            actor,
            authority_id: [1; 32],
        };
        let genesis = if format_three {
            let mut prep = store
                .begin_sealed_activation(
                    basis.clone(),
                    [4; 16],
                    DocumentId::new(),
                    &authority,
                    at(),
                )
                .unwrap()
                .decode()
                .unwrap();
            while let Some(id) = prep.next_resource() {
                let source = store
                    .capture_sealed_content(&basis, id, &authority)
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
            let sealed = prep.stage(genesis.clone(), &authority, at()).unwrap();
            store.commit_sealed_activation(&sealed, &authority).unwrap();
            genesis
        } else {
            let body = store
                .prepare_shared_activation(basis, [4; 16], DocumentId::new(), &authority, at())
                .unwrap();
            let genesis = SignedGenesis {
                signature: signature(&SignedGenesis::signing_bytes(&body).unwrap()),
                body,
            };
            store
                .activate_shared_workspace(&genesis, &authority, at())
                .unwrap();
            genesis
        };
        let target = Target {
            workspace,
            resource: document,
            genesis: genesis.id().unwrap(),
        };
        Self {
            store,
            connection,
            genesis,
            authority,
            target,
            source,
            catalog,
            uri,
        }
    }
    fn context(&self) -> Context {
        Context {
            target: self.target,
            actor: self.genesis.body.basis.actor.clone(),
            generation: Generation::Initial,
            ceiling: Ceiling::Write,
            carrier: Carrier::Store {},
            fence: AccessFence::default(),
        }
    }
    fn other(&self) -> TestStore {
        Store::open(
            crate::SqliteCatalog::in_named_memory(&self.catalog).unwrap(),
            Memory(self.uri.clone()),
        )
        .unwrap()
    }
    fn update(&self, value: &str) -> Vec<u8> {
        let before = self.source.oplog_vv();
        self.source.get_text("text").insert(0, value).unwrap();
        self.source.commit();
        self.source
            .export(loro::ExportMode::updates(&before))
            .unwrap()
    }
    fn member(&mut self, role: Role) -> (Context, FactId) {
        let actor = bound(ProfileId::new(), [8; 16]);
        self.authority.actors.borrow_mut().push(actor.clone());
        // Governance format 3 pins the member's device in the Grant.
        let pinned = self.genesis.body.issues_invitations();
        let fact = signed_fact(
            &self.genesis,
            &[],
            Action::Grant {
                target: actor.profile,
                expected: None,
                role,
                pin: pinned.then_some(actor.binding),
            },
        );
        if pinned {
            self.store
                .apply_governance_grant(
                    &fact,
                    &reference(actor.profile, actor.device),
                    &self.authority,
                    at(),
                )
                .unwrap();
        } else {
            self.store
                .apply_governance_fact(&fact, &self.authority, at())
                .unwrap();
        }
        let id = fact.id().unwrap();
        (
            Context {
                actor,
                generation: Generation::Granted(id),
                ..self.context()
            },
            id,
        )
    }
    fn rows(&self) -> i64 {
        self.connection
            .query_row("SELECT count(*) FROM loro_updates", [], |row| row.get(0))
            .unwrap()
    }
}
fn signed_fact(g: &SignedGenesis, deps: &[FactId], action: Action) -> SignedFact {
    let body = FactBody {
        workspace: g.body.basis.workspace,
        governance: g.body.governance,
        genesis: g.id().unwrap(),
        actor: g.body.basis.actor.clone(),
        issuer_generation: Generation::Initial,
        dependencies: deps.iter().copied().collect(),
        action,
    };
    SignedFact {
        signature: signature(&SignedFact::signing_bytes(&body).unwrap()),
        body,
    }
}
fn batch(frame: Vec<u8>) -> ContentBatch {
    ContentBatch {
        frames: vec![frame],
        reported_author: None,
    }
}

#[test]
fn an_admin_writes_like_an_editor_and_a_viewer_still_cannot() {
    // The write check is `can_write_content`; an inline Owner|Editor test
    // would silently refuse an Admin.
    let mut f = Fixture::format_three();
    let (admin, _) = f.member(Role::Admin);
    let (viewer, _) = f.member(Role::Viewer);
    let frame = f.update("admin");
    f.store
        .commit_shared_content(f.target, &admin, batch(frame), &f.authority, at())
        .unwrap();
    let frame = f.update("viewer");
    assert_eq!(
        f.store
            .commit_shared_content(f.target, &viewer, batch(frame), &f.authority, at())
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
    // Formats 1 and 2 cannot even grant the role.
    let mut legacy = Fixture::new();
    let grant = signed_fact(
        &legacy.genesis,
        &[],
        Action::Grant {
            target: ProfileId::new(),
            expected: None,
            role: Role::Admin,
            pin: None,
        },
    );
    assert!(
        legacy
            .store
            .apply_governance_fact(&grant, &legacy.authority, at())
            .is_err()
    );
}

#[test]
fn current_editor_accepts_forwarded_bytes_with_delivery_provenance_and_viewer_reads() {
    let mut f = Fixture::new();
    let (mut editor, _) = f.member(Role::Editor);
    editor.carrier = Carrier::RemoteDevice {
        relationship_id: [10; 16],
        device_id: editor.actor.device,
        endpoint_id: [11; 32],
    };
    let (viewer, _) = f.member(Role::Viewer);
    let frame = f.update("forwarded");
    let mut request = batch(frame.clone());
    request.reported_author = Some(ReportedAuthor {
        profile: f.genesis.body.basis.actor.profile,
        device: Some([99; 16]),
    });
    f.store
        .commit_shared_content(f.target, &editor, request, &f.authority, at())
        .unwrap();
    let repo = SqliteWorkspace::from_connection(connect(&f.uri)).unwrap();
    let journal = repo.updates_after(f.target.resource, None).unwrap();
    let accepted = journal.last().unwrap();
    assert_eq!(accepted.bytes, frame);
    let UpdateOrigin::SharedContentV1 { delivery } = &accepted.origin else {
        panic!("versioned provenance")
    };
    assert_eq!(delivery.actor, editor.actor);
    assert_ne!(
        delivery.actor.profile,
        delivery.reported_author.as_ref().unwrap().profile
    );
    let data_version: i64 = f
        .connection
        .query_row("PRAGMA data_version", [], |r| r.get(0))
        .unwrap();
    let rows_before_read = f.rows();
    let position_before_read = repo
        .document(f.target.resource)
        .unwrap()
        .unwrap()
        .version_vector;
    f.store
        .with_shared_content_snapshot(f.target, &viewer, &f.authority, |snapshot| {
            let loaded = loro::LoroDoc::new();
            loaded.import(&snapshot.bytes).unwrap();
            assert_eq!(loaded.get_text("text").to_string(), "forwardedseed");
            Ok(())
        })
        .unwrap();
    assert_eq!(
        f.connection
            .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        data_version
    );
    assert_eq!(f.rows(), rows_before_read);
    assert_eq!(
        loro::VersionVector::decode(
            &repo
                .document(f.target.resource)
                .unwrap()
                .unwrap()
                .version_vector
        )
        .unwrap(),
        loro::VersionVector::decode(&position_before_read).unwrap()
    );
    let rows = f.rows();
    f.store
        .commit_shared_content(f.target, &editor, batch(frame.clone()), &f.authority, at())
        .unwrap();
    assert_eq!(f.rows(), rows, "known bytes add no journal row");
    assert_eq!(
        f.store
            .commit_shared_content(f.target, &viewer, batch(frame), &f.authority, at())
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
}

#[test]
fn exact_adapter_scope_binding_generation_and_current_key_precede_access() {
    let mut f = Fixture::new();
    let owner = f.context();
    let frame = f.update("denied");
    let rows = f.rows();
    let mut contexts = vec![];
    let mut wrong = owner.clone();
    wrong.target.resource = DocumentId::new();
    contexts.push(wrong);
    let mut wrong = owner.clone();
    wrong.target.workspace = WorkspaceId::new();
    contexts.push(wrong);
    let mut wrong = owner.clone();
    wrong.target.genesis = FactId([99; 32]);
    contexts.push(wrong);
    let mut wrong = owner.clone();
    wrong.actor.binding = BindingEvidenceId([99; 32]);
    contexts.push(wrong);
    let mut wrong = owner.clone();
    wrong.generation = Generation::Granted(FactId([99; 32]));
    contexts.push(wrong);
    let mut wrong = owner.clone();
    wrong.ceiling = Ceiling::Read;
    contexts.push(wrong);
    let wrong = owner.clone();
    wrong.fence.invalidate().unwrap();
    contexts.push(wrong);
    let mut wrong = f.context();
    wrong.carrier = Carrier::Cloud {
        logical_replica_id: [1; 16],
    };
    contexts.push(wrong);
    for context in contexts {
        assert_eq!(
            f.store
                .commit_shared_content(f.target, &context, batch(frame.clone()), &f.authority, at())
                .unwrap_err()
                .code(),
            Code::Forbidden
        );
    }
    f.authority.current.set(false);
    let context = f.context();
    assert_eq!(
        f.store
            .with_shared_content_snapshot(f.target, &context, &f.authority, |_| -> Result<()> {
                panic!("denied publication")
            })
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
    assert_eq!(f.rows(), rows);
}

#[test]
fn role_change_and_regrant_do_not_reuse_old_generation() {
    let mut f = Fixture::new();
    let (editor, grant) = f.member(Role::Editor);
    let remove = signed_fact(
        &f.genesis,
        &[grant],
        Action::Remove {
            target: editor.actor.profile,
            expected: Expected {
                generation: editor.generation,
                predecessor: Some(grant),
            },
        },
    );
    f.store
        .apply_governance_fact(&remove, &f.authority, at())
        .unwrap();
    let regrant = signed_fact(
        &f.genesis,
        &[remove.id().unwrap()],
        Action::Grant {
            target: editor.actor.profile,
            expected: Some(Expected {
                generation: editor.generation,
                predecessor: Some(remove.id().unwrap()),
            }),
            role: Role::Editor,
            pin: None,
        },
    );
    f.store
        .apply_governance_fact(&regrant, &f.authority, at())
        .unwrap();
    let frame = f.update("new generation");
    assert_eq!(
        f.store
            .commit_shared_content(f.target, &editor, batch(frame.clone()), &f.authority, at())
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
    let current = Context {
        generation: Generation::Granted(regrant.id().unwrap()),
        ..editor
    };
    f.store
        .commit_shared_content(f.target, &current, batch(frame), &f.authority, at())
        .unwrap();
}

#[test]
fn governance_and_content_cas_refuse_changes_between_staging_and_effect() {
    for governance in [true, false] {
        let mut f = Fixture::new();
        let context = f.context();
        let mut other = f.other();
        let concurrent = signed_fact(
            &f.genesis,
            &[],
            Action::SetAppearance(Appearance {
                name: "Concurrent".into(),
                icon: None,
                color: None,
            }),
        );
        let writer = loro::LoroDoc::new();
        writer.set_peer_id(987).unwrap();
        writer.get_text("text").insert(0, "other").unwrap();
        writer.commit();
        let concurrent_frame = writer.export(loro::ExportMode::all_updates()).unwrap();
        let frame = f.update("stale");
        let interleave = Interleave {
            authority: &f.authority,
            before: RefCell::new(Some(Box::new(|| {
                if governance {
                    other
                        .apply_governance_fact(&concurrent, &f.authority, at())
                        .map(|_| ())
                } else {
                    other
                        .commit_shared_content(
                            f.target,
                            &context,
                            batch(concurrent_frame.clone()),
                            &f.authority,
                            at(),
                        )
                        .map(|_| ())
                }
            }))),
        };
        assert_eq!(
            f.store
                .commit_shared_content(f.target, &context, batch(frame), &interleave, at())
                .unwrap_err()
                .code(),
            Code::IdempotencyConflict
        );
        drop(interleave);
        f.store
            .with_shared_content_snapshot(f.target, &context, &f.authority, |snapshot| {
                let doc = loro::LoroDoc::new();
                doc.import(&snapshot.bytes).unwrap();
                assert!(!doc.get_text("text").to_string().contains("stale"));
                Ok(())
            })
            .unwrap();
    }
}

#[test]
fn pending_malformed_and_failed_transactions_leave_no_accepted_bytes() {
    let mut f = Fixture::new();
    let context = f.context();
    let ancestor = f.update("ancestor");
    let pending = f.update("pending");
    let rows = f.rows();
    for frame in [vec![1, 2, 3], pending.clone()] {
        assert_eq!(
            f.store
                .commit_shared_content(f.target, &context, batch(frame), &f.authority, at())
                .unwrap_err()
                .code(),
            Code::CrdtRejected
        );
        assert_eq!(f.rows(), rows);
    }
    f.connection.execute_batch("CREATE TRIGGER fail BEFORE INSERT ON loro_updates BEGIN SELECT RAISE(ABORT, 'fault'); END;").unwrap();
    assert_eq!(
        f.store
            .commit_shared_content(
                f.target,
                &context,
                batch(ancestor.clone()),
                &f.authority,
                at()
            )
            .unwrap_err()
            .code(),
        Code::StorageFailed
    );
    assert_eq!(f.rows(), rows);
    f.connection.execute_batch("DROP TRIGGER fail;").unwrap();
    f.store
        .commit_shared_content(
            f.target,
            &context,
            ContentBatch {
                frames: vec![ancestor, pending],
                reported_author: None,
            },
            &f.authority,
            at(),
        )
        .unwrap();
    assert_eq!(f.rows(), rows + 2);
}

#[test]
fn authority_shaped_content_never_becomes_an_authority_resource() {
    let mut f = Fixture::new();
    let context = f.context();
    let forged = loro::LoroDoc::new();
    forged
        .get_map("meta")
        .insert("schema_version", 999_i64)
        .unwrap();
    forged.get_map("facts").insert("owner", "forged").unwrap();
    forged.commit();
    f.store
        .commit_shared_content(
            f.target,
            &context,
            batch(forged.export(loro::ExportMode::all_updates()).unwrap()),
            &f.authority,
            at(),
        )
        .unwrap();
    let projection = f
        .store
        .shared_governance_projection(f.target.workspace, &f.authority)
        .unwrap();
    assert_eq!(projection.members.len(), 1);
    let repo = SqliteWorkspace::from_connection(connect(&f.uri)).unwrap();
    assert_eq!(
        repo.resource_descriptor(f.target.resource)
            .unwrap()
            .unwrap()
            .kind,
        ResourceKind::Content
    );
    for resource in [
        f.genesis.body.manifest,
        f.genesis.body.governance,
        DocumentId::new(),
    ] {
        let target = Target {
            resource,
            ..f.target
        };
        let context = Context {
            target,
            ..f.context()
        };
        assert_eq!(
            f.store
                .with_shared_content_snapshot(target, &context, &f.authority, |_| -> Result<()> {
                    panic!("authority read by content route")
                })
                .unwrap_err()
                .code(),
            Code::Forbidden
        );
    }
}

#[test]
fn schema_fourteen_is_a_codec_fence_without_private_activation() {
    let mut connection = crate::db::open_in_memory().unwrap();
    let fourteen = MIGRATIONS
        .iter()
        .position(|migration| migration.to == 14)
        .unwrap();
    crate::db::migrate(&mut connection, "workspace.db", &MIGRATIONS[..fourteen], 13).unwrap();
    crate::db::migrate(
        &mut connection,
        "workspace.db",
        &MIGRATIONS[..=fourteen],
        14,
    )
    .unwrap();
    assert_eq!(crate::db::user_version(&connection).unwrap(), 14);
    let mut repo = SqliteWorkspace::from_connection(connection).unwrap();
    assert_eq!(repo.schema_version().unwrap(), WORKSPACE_SCHEMA_VERSION);
    assert!(repo.shared_activation().unwrap().is_none());
    assert!(repo.resource_descriptors().unwrap().is_empty());
    assert_eq!(
        crate::db::migrate(
            &mut repo.connection,
            "workspace.db",
            &MIGRATIONS[..fourteen],
            13
        )
        .unwrap_err()
        .code(),
        Code::SchemaTooNew
    );
}

#[test]
fn snapshot_callback_failure_releases_reservation_without_writing() {
    let mut f = Fixture::new();
    let context = f.context();
    let rows = f.rows();
    let data_version: i64 = f
        .connection
        .query_row("PRAGMA data_version", [], |r| r.get(0))
        .unwrap();
    assert_eq!(
        f.store
            .with_shared_content_snapshot(f.target, &context, &f.authority, |_| -> Result<()> {
                Err(Error::bare(Code::Forbidden))
            })
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
    assert_eq!(f.rows(), rows);
    assert_eq!(
        f.connection
            .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        data_version
    );
    let frame = f.update("after refused publication");
    f.store
        .commit_shared_content(f.target, &context, batch(frame), &f.authority, at())
        .unwrap();
}

#[test]
fn concurrent_governance_change_prevents_prepared_snapshot_publication() {
    let mut f = Fixture::new();
    let context = f.context();
    let mut other = f.other();
    let concurrent = signed_fact(
        &f.genesis,
        &[],
        Action::SetAppearance(Appearance {
            name: "Concurrent".into(),
            icon: None,
            color: None,
        }),
    );
    let interleave = Interleave {
        authority: &f.authority,
        before: RefCell::new(Some(Box::new(|| {
            other
                .apply_governance_fact(&concurrent, &f.authority, at())
                .map(|_| ())
        }))),
    };
    assert_eq!(
        f.store
            .with_shared_content_snapshot(f.target, &context, &interleave, |_| -> Result<()> {
                panic!("stale snapshot publication")
            })
            .unwrap_err()
            .code(),
        Code::IdempotencyConflict
    );
}

#[test]
fn commit_failure_rolls_back_bytes_provenance_and_position_then_retries() {
    let mut f = Fixture::new();
    let context = f.context();
    let rows = f.rows();
    let before: Vec<u8> = f
        .connection
        .query_row(
            "SELECT version_vector FROM loro_documents WHERE id=?1",
            [f.target.resource.to_storage()],
            |r| r.get(0),
        )
        .unwrap();
    // The deferred violation is raised at COMMIT, after journal and position
    // writes have both succeeded inside the transaction.
    f.connection.execute_batch("PRAGMA foreign_keys=ON; CREATE TABLE fault_parent(id INTEGER PRIMARY KEY); CREATE TABLE fault_child(id INTEGER REFERENCES fault_parent(id) DEFERRABLE INITIALLY DEFERRED); CREATE TRIGGER fail_commit AFTER UPDATE OF version_vector ON loro_documents BEGIN INSERT INTO fault_child VALUES(1); END;").unwrap();
    let frame = f.update("retry");
    assert_eq!(
        f.store
            .commit_shared_content(f.target, &context, batch(frame.clone()), &f.authority, at())
            .unwrap_err()
            .code(),
        Code::StorageFailed
    );
    assert_eq!(f.rows(), rows);
    let after: Vec<u8> = f
        .connection
        .query_row(
            "SELECT version_vector FROM loro_documents WHERE id=?1",
            [f.target.resource.to_storage()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        loro::VersionVector::decode(&before).unwrap(),
        loro::VersionVector::decode(&after).unwrap()
    );
    f.connection
        .execute_batch("DROP TRIGGER fail_commit;")
        .unwrap();
    f.store
        .commit_shared_content(f.target, &context, batch(frame), &f.authority, at())
        .unwrap();
    assert_eq!(f.rows(), rows + 1);
}
