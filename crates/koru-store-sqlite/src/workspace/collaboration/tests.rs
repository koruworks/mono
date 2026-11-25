// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::collaboration::*;
use koru_store_core::service::{Backend, Store};
use koru_store_core::{Locale, ProfileId, WorkspaceId};
use std::cell::Cell;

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
        panic!("no disk deletion in fixtures")
    }
    fn objects(&self) -> Result<Self::Blobs> {
        panic!("no blob access in fixtures")
    }
}
struct Evidence(Cell<bool>);
struct Interleave<'a> {
    authority: &'a Evidence,
    before: std::cell::RefCell<Option<Box<dyn FnMut() -> Result<()> + 'a>>>,
}
impl Authority for Interleave<'_> {
    fn verify_history(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        message: &[u8],
        signature: &[u8],
    ) -> Result<()> {
        self.authority
            .verify_history(workspace, actor, message, signature)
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
        if self.0.get() {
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
fn at() -> Timestamp {
    Timestamp::from_millis(1000)
}
fn fixture() -> (
    Store<crate::SqliteCatalog, Memory>,
    Connection,
    SignedGenesis,
    Evidence,
) {
    let uri = format!("file:shared-{}?mode=memory&cache=shared", DocumentId::new());
    let connection = connect(&uri);
    let mut store = Store::open(crate::SqliteCatalog::in_memory().unwrap(), Memory(uri)).unwrap();
    let profile = store
        .create_profile("Owner", None, None, Locale::default(), at())
        .unwrap();
    let workspace = store
        .create_workspace(profile.id, "Private", at())
        .unwrap()
        .id;
    let authority = Evidence(Cell::new(true));
    let basis = ActivationBasis {
        workspace,
        authority_id: [1; 32],
        actor: Actor {
            profile: profile.id,
            device: [2; 16],
            binding: BindingEvidenceId([3; 32]),
        },
    };
    let body = store
        .prepare_shared_activation(basis, [4; 16], DocumentId::new(), &authority, at())
        .unwrap();
    let genesis = SignedGenesis {
        signature: signature(&SignedGenesis::signing_bytes(&body).unwrap()),
        body,
    };
    (store, connection, genesis, authority)
}
fn signed_fact(
    g: &SignedGenesis,
    actor: Actor,
    generation: Generation,
    deps: &[FactId],
    action: Action,
) -> SignedFact {
    let body = FactBody {
        workspace: g.body.basis.workspace,
        governance: g.body.governance,
        genesis: g.id().unwrap(),
        actor,
        issuer_generation: generation,
        dependencies: deps.iter().copied().collect(),
        action,
    };
    SignedFact {
        signature: signature(&SignedFact::signing_bytes(&body).unwrap()),
        body,
    }
}
fn count(connection: &Connection, table: &str) -> i64 {
    connection
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

#[test]
fn activation_rolls_back_every_write_boundary_and_retries_exactly_once() {
    for fault in 0..6 {
        let (mut store, connection, genesis, authority) = fixture();
        let initial_rows = count(&connection, "loro_updates");
        let sql = match fault {
            0 => {
                "CREATE TRIGGER fail BEFORE INSERT ON loro_documents WHEN NEW.kind = 'governance' BEGIN SELECT RAISE(ABORT, 'fault'); END;"
            }
            1 => {
                "CREATE TRIGGER fail BEFORE INSERT ON resource_descriptors BEGIN SELECT RAISE(ABORT, 'fault'); END;"
            }
            2 => {
                "CREATE TRIGGER fail BEFORE INSERT ON loro_updates BEGIN SELECT RAISE(ABORT, 'fault'); END;"
            }
            3 => {
                "CREATE TRIGGER fail BEFORE UPDATE ON loro_documents BEGIN SELECT RAISE(ABORT, 'fault'); END;"
            }
            4 => {
                "CREATE TRIGGER fail BEFORE INSERT ON shared_activation BEGIN SELECT RAISE(ABORT, 'fault'); END;"
            }
            _ => {
                "PRAGMA foreign_keys = ON; CREATE TABLE parent_fault(id INTEGER PRIMARY KEY); CREATE TABLE child_fault(id INTEGER REFERENCES parent_fault(id) DEFERRABLE INITIALLY DEFERRED); CREATE TRIGGER fail AFTER INSERT ON shared_activation BEGIN INSERT INTO child_fault VALUES(9); END;"
            }
        };
        connection.execute_batch(sql).unwrap();
        assert!(
            store
                .activate_shared_workspace(&genesis, &authority, at())
                .is_err(),
            "fault {fault}"
        );
        assert_eq!(count(&connection, "shared_activation"), 0);
        assert_eq!(count(&connection, "resource_descriptors"), 0);
        assert_eq!(count(&connection, "loro_updates"), initial_rows);
        assert_eq!(
            connection
                .query_row(
                    "SELECT count(*) FROM loro_documents WHERE kind = 'governance'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        connection.execute_batch("DROP TRIGGER fail").unwrap();
        let receipt = store
            .activate_shared_workspace(&genesis, &authority, at())
            .unwrap();
        let rows = count(&connection, "loro_updates");
        assert_eq!(
            store
                .activate_shared_workspace(&genesis, &authority, at())
                .unwrap(),
            receipt
        );
        assert_eq!(count(&connection, "loro_updates"), rows);
        let mut other = genesis.clone();
        other.body.request_id = [99; 16];
        other.signature = signature(&SignedGenesis::signing_bytes(&other.body).unwrap());
        assert_eq!(
            store
                .activate_shared_workspace(&other, &authority, at())
                .unwrap_err()
                .code(),
            Code::IdempotencyConflict
        );
    }
}

#[test]
fn owner_appearance_is_durable_editor_refused_and_legacy_paths_fenced() {
    let (mut store, connection, genesis, authority) = fixture();
    let workspace = genesis.body.basis.workspace;
    store
        .activate_shared_workspace(&genesis, &authority, at())
        .unwrap();
    let owner = genesis.body.basis.actor.clone();
    let editor = Actor {
        profile: ProfileId::new(),
        device: [8; 16],
        binding: BindingEvidenceId([8; 32]),
    };
    let grant = signed_fact(
        &genesis,
        owner.clone(),
        Generation::Initial,
        &[],
        Action::Grant {
            target: editor.profile,
            expected: None,
            role: Role::Editor,
            pin: None,
        },
    );
    store
        .apply_governance_fact(&grant, &authority, at())
        .unwrap();
    let edit = signed_fact(
        &genesis,
        editor,
        Generation::Granted(grant.id().unwrap()),
        &[grant.id().unwrap()],
        Action::SetAppearance(Appearance {
            name: "Forbidden".into(),
            icon: None,
            color: None,
        }),
    );
    assert_eq!(
        store
            .apply_governance_fact(&edit, &authority, at())
            .err()
            .unwrap()
            .code(),
        Code::Forbidden
    );
    let rename = signed_fact(
        &genesis,
        owner,
        Generation::Initial,
        &[grant.id().unwrap()],
        Action::SetAppearance(Appearance {
            name: "Signed owner".into(),
            icon: Some("🌿".into()),
            color: Some("future-color".into()),
        }),
    );
    let result = store
        .apply_governance_fact(&rename, &authority, at())
        .unwrap();
    assert_eq!(result.appearance.name, "Signed owner");
    let rows = count(&connection, "loro_updates");
    store
        .apply_governance_fact(&rename, &authority, at())
        .unwrap();
    assert_eq!(count(&connection, "loro_updates"), rows);
    assert_eq!(store.workspace(workspace).unwrap().name, "Signed owner");
    let before: i64 = connection
        .query_row("PRAGMA data_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        store
            .shared_governance_projection(workspace, &authority)
            .unwrap()
            .appearance
            .name,
        "Signed owner"
    );
    assert_eq!(
        connection
            .query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        before
    );
    assert!(store.rename_workspace(workspace, "Unsigned", at()).is_err());
    assert!(store.snapshot(workspace, genesis.body.manifest).is_err());
    assert!(store.snapshot(workspace, genesis.body.governance).is_err());
    // Nothing is queued, so a flush has nothing to refuse (W4: Profile open,
    // pinning and listing repair flush every placed manifest). A flush with
    // queued work from a caller that is not a local client still refuses.
    assert_eq!(
        store.flush(workspace, genesis.body.manifest, at()).unwrap(),
        None
    );
    assert!(store.workspace_usage(workspace).is_err());
    let delta: Vec<u8> = connection.query_row("SELECT update_bytes FROM loro_updates WHERE document_id = ?1 ORDER BY seq DESC LIMIT 1", [genesis.body.governance.to_storage()], |row| row.get(0)).unwrap();
    let partial = loro::LoroDoc::new();
    partial.import(&delta).unwrap();
    assert!(
        partial.oplog_vv().is_empty(),
        "last fact is a causal delta, not a full snapshot"
    );
    authority.0.set(false);
    assert!(
        store
            .shared_governance_projection(workspace, &authority)
            .is_ok()
    );
    assert!(
        store
            .apply_governance_fact(&rename, &authority, at())
            .is_err()
    );
}

#[test]
fn immutable_rows_refuse_update_delete_and_replace_without_recursive_triggers() {
    let (mut store, connection, genesis, authority) = fixture();
    store
        .activate_shared_workspace(&genesis, &authority, at())
        .unwrap();
    connection
        .execute_batch("PRAGMA recursive_triggers=OFF")
        .unwrap();
    for sql in [
        "UPDATE resource_descriptors SET format=99",
        "DELETE FROM resource_descriptors",
        "INSERT OR REPLACE INTO resource_descriptors SELECT * FROM resource_descriptors",
        "UPDATE shared_activation SET receipt=x'00'",
        "DELETE FROM shared_activation",
        "INSERT OR REPLACE INTO shared_activation SELECT * FROM shared_activation",
    ] {
        assert!(connection.execute_batch(sql).is_err(), "{sql}");
    }
    assert_eq!(count(&connection, "shared_activation"), 1);
    assert_eq!(count(&connection, "resource_descriptors"), 2);
}

#[test]
fn stale_preparation_and_revoked_binding_cannot_activate() {
    let (mut store, connection, genesis, authority) = fixture();
    authority.0.set(false);
    assert!(
        store
            .activate_shared_workspace(&genesis, &authority, at())
            .is_err()
    );
    authority.0.set(true);
    store
        .rename_workspace(genesis.body.basis.workspace, "Changed while signing", at())
        .unwrap();
    assert_eq!(
        store
            .activate_shared_workspace(&genesis, &authority, at())
            .unwrap_err()
            .code(),
        Code::IdempotencyConflict
    );
    assert_eq!(count(&connection, "shared_activation"), 0);
}

#[test]
fn retained_foreign_physical_rows_are_not_classified_or_modified() {
    let (mut store, connection, genesis, authority) = fixture();
    let foreign = DocumentId::new();
    connection.execute("INSERT INTO loro_documents(id,kind,version_vector,frontiers,updated_at) VALUES(?1,'document',x'1234',x'5678',1000)", [foreign.to_storage()]).unwrap();
    store
        .activate_shared_workspace(&genesis, &authority, at())
        .unwrap();
    assert!(descriptor(&connection, foreign).unwrap().is_none());
    let bytes: Vec<u8> = connection
        .query_row(
            "SELECT version_vector FROM loro_documents WHERE id=?1",
            [foreign.to_storage()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(bytes, [0x12, 0x34]);
    assert!(
        store
            .snapshot(genesis.body.basis.workspace, foreign)
            .is_err()
    );
}

#[test]
fn private_repository_cannot_manufacture_governance_kind() {
    let mut repo = SqliteWorkspace::in_memory().unwrap();
    assert_eq!(
        repo.create_document(DocumentId::new(), DocumentKind::Governance, at())
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
}

#[test]
fn schema_thirteen_creates_no_authority_and_fences_older_writers() {
    let mut connection = crate::db::open_in_memory().unwrap();
    let thirteen = MIGRATIONS
        .iter()
        .position(|migration| migration.to == 13)
        .unwrap();
    crate::db::migrate(&mut connection, "workspace.db", &MIGRATIONS[..thirteen], 12).unwrap();
    let mut repo = SqliteWorkspace::from_connection(connection).unwrap();
    assert_eq!(
        repo.schema_version().unwrap(),
        koru_store_core::version::WORKSPACE_SCHEMA_VERSION
    );
    assert!(repo.shared_activation().unwrap().is_none());
    assert!(repo.resource_descriptors().unwrap().is_empty());
    assert_eq!(
        crate::db::migrate(
            &mut repo.connection,
            "workspace.db",
            &MIGRATIONS[..thirteen],
            12
        )
        .unwrap_err()
        .code(),
        Code::SchemaTooNew
    );
    assert!(repo.shared_activation().unwrap().is_none());
}

#[test]
fn another_private_writer_serializes_before_activation_or_is_refused_afterward() {
    let name = koru_sqlite::MemoryName::fresh("shared-write-order");
    let _catalog_keeper = koru_sqlite::open_memory(&name).unwrap();
    let uri = format!(
        "file:shared-write-order-{}?mode=memory&cache=shared",
        DocumentId::new()
    );
    let control = connect(&uri);
    let mut store = Store::open(
        crate::SqliteCatalog::in_named_memory(&name).unwrap(),
        Memory(uri.clone()),
    )
    .unwrap();
    let owner = store
        .create_profile("Owner", None, None, Locale::default(), at())
        .unwrap();
    let workspace = store
        .create_workspace(owner.id, "Private", at())
        .unwrap()
        .id;
    let authority = Evidence(Cell::new(true));
    let basis = ActivationBasis {
        workspace,
        authority_id: [1; 32],
        actor: Actor {
            profile: owner.id,
            device: [2; 16],
            binding: BindingEvidenceId([3; 32]),
        },
    };
    let body = store
        .prepare_shared_activation(basis, [4; 16], DocumentId::new(), &authority, at())
        .unwrap();
    let mut genesis = SignedGenesis {
        signature: signature(&SignedGenesis::signing_bytes(&body).unwrap()),
        body,
    };
    let source = loro::LoroDoc::new();
    source
        .import(&store.snapshot(workspace, genesis.body.manifest).unwrap())
        .unwrap();
    source.set_peer_id(222).unwrap();
    let base = source.oplog_vv();
    source
        .get_map("meta")
        .insert("icon", "private write first")
        .unwrap();
    source.commit();
    let batch = UpdateBatch {
        document: genesis.body.manifest,
        updates: vec![source.export(loro::ExportMode::updates(&base)).unwrap()],
        version_vector: source.oplog_vv().encode(),
        frontiers: source.oplog_frontiers().encode(),
        received_at: at(),
        origins: vec![koru_store_core::ports::UpdateOrigin::Store],
    };
    control.execute_batch("BEGIN IMMEDIATE").unwrap();
    append(&control, &batch).unwrap();
    assert!(
        store
            .activate_shared_workspace(&genesis, &authority, at())
            .is_err()
    );
    assert_eq!(count(&control, "shared_activation"), 0);
    control.execute_batch("COMMIT").unwrap();
    assert_eq!(
        store
            .activate_shared_workspace(&genesis, &authority, at())
            .unwrap_err()
            .code(),
        Code::IdempotencyConflict
    );
    drop(store);
    let mut store = Store::open(
        crate::SqliteCatalog::in_named_memory(&name).unwrap(),
        Memory(uri.clone()),
    )
    .unwrap();
    genesis.body = store
        .prepare_shared_activation(
            genesis.body.basis.clone(),
            genesis.body.request_id,
            genesis.body.governance,
            &authority,
            at(),
        )
        .unwrap();
    assert_eq!(
        genesis.body.appearance.icon.as_deref(),
        Some("private write first")
    );
    genesis.signature = signature(&SignedGenesis::signing_bytes(&genesis.body).unwrap());
    let mut old_connection = SqliteWorkspace::from_connection(connect(&uri)).unwrap();
    store
        .activate_shared_workspace(&genesis, &authority, at())
        .unwrap();
    let rows = count(&control, "loro_updates");
    assert_eq!(
        old_connection.commit_updates(&batch).unwrap_err().code(),
        Code::Forbidden
    );
    assert_eq!(
        old_connection
            .create_document(DocumentId::new(), DocumentKind::Document, at())
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
    assert_eq!(
        old_connection
            .drop_document(genesis.body.manifest)
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
    assert_eq!(count(&control, "loro_updates"), rows);
    assert_eq!(count(&control, "shared_activation"), 1);
    // Another authority commit lands after candidate preparation but before
    // its current-authority fence. The precomputed permission must not survive
    // that semantic version change.
    let mut other = Store::open(
        crate::SqliteCatalog::in_named_memory(&name).unwrap(),
        Memory(uri),
    )
    .unwrap();
    let concurrent = signed_fact(
        &genesis,
        genesis.body.basis.actor.clone(),
        Generation::Initial,
        &[],
        Action::SetAppearance(Appearance {
            name: "Concurrent".into(),
            icon: None,
            color: None,
        }),
    );
    let stale = signed_fact(
        &genesis,
        genesis.body.basis.actor.clone(),
        Generation::Initial,
        &[],
        Action::SetAppearance(Appearance {
            name: "Stale candidate".into(),
            icon: None,
            color: None,
        }),
    );
    let interleave = Interleave {
        authority: &authority,
        before: std::cell::RefCell::new(Some(Box::new(|| {
            other
                .apply_governance_fact(&concurrent, &authority, at())
                .map(|_| ())
        }))),
    };
    assert_eq!(
        store
            .apply_governance_fact(&stale, &interleave, at())
            .err()
            .unwrap()
            .code(),
        Code::IdempotencyConflict
    );
    let projected = store
        .shared_governance_projection(workspace, &authority)
        .unwrap();
    assert_eq!(projected.appearance.name, "Concurrent");
    assert!(!projected.outcomes.contains_key(&stale.id().unwrap()));
}

#[test]
fn pending_manifest_and_content_frames_prevent_activation_until_ancestors_arrive() {
    for content in [false, true] {
        let (mut store, connection, mut genesis, authority) = fixture();
        let workspace = genesis.body.basis.workspace;
        let document = if content {
            store
                .create_document(workspace, "Content", "page", None, None, at())
                .unwrap()
                .0
        } else {
            genesis.body.manifest
        };
        // Capture stable IDs again after content registration/flush.
        genesis.body = store
            .prepare_shared_activation(
                genesis.body.basis.clone(),
                genesis.body.request_id,
                genesis.body.governance,
                &authority,
                at(),
            )
            .unwrap();
        genesis.signature = signature(&SignedGenesis::signing_bytes(&genesis.body).unwrap());
        let source = loro::LoroDoc::new();
        source
            .import(&store.snapshot(workspace, document).unwrap())
            .unwrap();
        source.set_peer_id(200).unwrap();
        let base = source.oplog_vv();
        source.get_map("meta").insert("icon", "ancestor").unwrap();
        source.commit();
        let ancestor = source.export(loro::ExportMode::updates(&base)).unwrap();
        let middle = source.oplog_vv();
        source.get_map("meta").insert("color", "pending").unwrap();
        source.commit();
        let pending = source.export(loro::ExportMode::updates(&middle)).unwrap();
        store
            .apply_update(
                workspace,
                document,
                pending.clone(),
                at(),
                koru_store_core::ports::UpdateOrigin::Store,
            )
            .unwrap();
        store.flush(workspace, document, at()).unwrap();
        let rows = count(&connection, "loro_updates");
        assert_eq!(
            store
                .activate_shared_workspace(&genesis, &authority, at())
                .unwrap_err()
                .code(),
            Code::IdempotencyConflict
        );
        assert_eq!(count(&connection, "loro_updates"), rows);
        assert_eq!(count(&connection, "shared_activation"), 0);
        if !content {
            assert!(
                store
                    .prepare_shared_activation(
                        genesis.body.basis.clone(),
                        genesis.body.request_id,
                        genesis.body.governance,
                        &authority,
                        at()
                    )
                    .is_err()
            );
        }
        store
            .apply_update(
                workspace,
                document,
                ancestor,
                at(),
                koru_store_core::ports::UpdateOrigin::Store,
            )
            .unwrap();
        genesis.body = store
            .prepare_shared_activation(
                genesis.body.basis.clone(),
                genesis.body.request_id,
                genesis.body.governance,
                &authority,
                at(),
            )
            .unwrap();
        genesis.signature = signature(&SignedGenesis::signing_bytes(&genesis.body).unwrap());
        store
            .activate_shared_workspace(&genesis, &authority, at())
            .unwrap();
    }
}

#[test]
fn forged_private_headers_do_not_activate_and_future_private_remains_readable() {
    for future in [false, true] {
        let (mut store, connection, genesis, authority) = fixture();
        let workspace = genesis.body.basis.workspace;
        let document = genesis.body.manifest;
        let source = loro::LoroDoc::new();
        source
            .import(&store.snapshot(workspace, document).unwrap())
            .unwrap();
        source.set_peer_id(201).unwrap();
        let base = source.oplog_vv();
        if future {
            source.get_map("meta").insert("schema_version", 99).unwrap();
        } else {
            source
                .get_map("meta")
                .insert("shared_governance", genesis.body.governance.to_storage())
                .unwrap();
        }
        source.commit();
        store
            .apply_update(
                workspace,
                document,
                source.export(loro::ExportMode::updates(&base)).unwrap(),
                at(),
                koru_store_core::ports::UpdateOrigin::Store,
            )
            .unwrap();
        store.flush(workspace, document, at()).unwrap();
        assert_eq!(count(&connection, "shared_activation"), 0);
        assert_eq!(count(&connection, "resource_descriptors"), 0);
        assert!(store.snapshot(workspace, document).is_ok());
        assert!(
            store
                .prepare_shared_activation(
                    genesis.body.basis.clone(),
                    genesis.body.request_id,
                    genesis.body.governance,
                    &authority,
                    at()
                )
                .is_err()
        );
        if future {
            assert!(
                store
                    .rename_workspace(workspace, "Older writer", at())
                    .is_err()
            );
        }
    }
}

#[test]
fn durable_activation_survives_catalog_repair_failure_and_cold_retry() {
    let name = koru_sqlite::MemoryName::fresh("shared-catalog-repair");
    let catalog_control = koru_sqlite::open_memory(&name).unwrap();
    let uri = format!(
        "file:shared-reopen-{}?mode=memory&cache=shared",
        DocumentId::new()
    );
    let workspace_control = connect(&uri);
    let mut store = Store::open(
        crate::SqliteCatalog::in_named_memory(&name).unwrap(),
        Memory(uri.clone()),
    )
    .unwrap();
    let profile = store
        .create_profile("Owner", None, None, Locale::default(), at())
        .unwrap();
    let workspace = store
        .create_workspace(profile.id, "Durable name", at())
        .unwrap()
        .id;
    let authority = Evidence(Cell::new(true));
    let basis = ActivationBasis {
        workspace,
        authority_id: [1; 32],
        actor: Actor {
            profile: profile.id,
            device: [2; 16],
            binding: BindingEvidenceId([3; 32]),
        },
    };
    let body = store
        .prepare_shared_activation(basis, [4; 16], DocumentId::new(), &authority, at())
        .unwrap();
    let genesis = SignedGenesis {
        signature: signature(&SignedGenesis::signing_bytes(&body).unwrap()),
        body,
    };
    let mut stale_reader = Store::open(
        crate::SqliteCatalog::in_named_memory(&name).unwrap(),
        Memory(uri.clone()),
    )
    .unwrap();
    let known = stale_reader
        .snapshot(workspace, genesis.body.manifest)
        .unwrap();
    catalog_control
        .execute(
            "UPDATE workspaces SET name='Stale projection' WHERE id=?1",
            [workspace.to_storage()],
        )
        .unwrap();
    catalog_control.execute_batch("CREATE TRIGGER fail_repair BEFORE UPDATE ON workspaces BEGIN SELECT RAISE(ABORT,'projection fault'); END;").unwrap();
    assert!(
        store
            .activate_shared_workspace(&genesis, &authority, at())
            .is_err()
    );
    assert_eq!(count(&workspace_control, "shared_activation"), 1);
    let receipt = activation(&workspace_control).unwrap().unwrap();
    // A private cache opened before another connection's activation must not
    // bypass the durable fence, including the known-frame early return.
    assert!(
        stale_reader
            .snapshot(workspace, genesis.body.manifest)
            .is_err()
    );
    assert!(
        stale_reader
            .apply_update(
                workspace,
                genesis.body.manifest,
                known,
                at(),
                koru_store_core::ports::UpdateOrigin::Store
            )
            .is_err()
    );
    assert!(
        stale_reader
            .flush(workspace, genesis.body.manifest, at())
            .is_err()
    );
    drop(stale_reader);
    let rows = count(&workspace_control, "loro_updates");
    drop(store);
    catalog_control
        .execute_batch("DROP TRIGGER fail_repair")
        .unwrap();
    let mut reopened = Store::open(
        crate::SqliteCatalog::in_named_memory(&name).unwrap(),
        Memory(uri.clone()),
    )
    .unwrap();
    // Cold metadata reads are fenced before the repository index/blob scan.
    assert!(reopened.workspace_usage(workspace).is_err());
    assert_eq!(
        reopened
            .activate_shared_workspace(&genesis, &authority, at())
            .unwrap(),
        receipt
    );
    assert_eq!(count(&workspace_control, "loro_updates"), rows);
    assert_eq!(reopened.workspace(workspace).unwrap().name, "Durable name");
    let before: i64 = catalog_control
        .query_row("PRAGMA data_version", [], |r| r.get(0))
        .unwrap();
    reopened
        .shared_governance_projection(workspace, &authority)
        .unwrap();
    assert_eq!(
        catalog_control
            .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        before
    );
    drop(reopened);
    // Simulate external corruption, not a permitted classification mutation.
    workspace_control.execute_batch("DROP TRIGGER resource_descriptors_no_delete; DELETE FROM resource_descriptors WHERE kind='manifest';").unwrap();
    let mut corrupted = Store::open(
        crate::SqliteCatalog::in_named_memory(&name).unwrap(),
        Memory(uri),
    )
    .unwrap();
    assert!(
        corrupted
            .shared_governance_projection(workspace, &authority)
            .is_err()
    );
}

/// **A rejoin rebuilds the copy's membership record from one snapshot**
/// (Q66): afterwards the governance document holds exactly the incoming
/// record, with no row, checkpoint or operation of the old one, its sequence
/// keeps rising, and no other document changes. A wrong activation or a moved
/// record refuses and changes nothing.
#[test]
fn a_rejoin_rebuilds_the_membership_record_from_one_snapshot_and_nothing_else() {
    use koru_store_core::ports::{UpdateBatch, UpdateOrigin, WorkspaceRepo};
    let uri = format!("file:rejoin-{}?mode=memory&cache=shared", DocumentId::new());
    let connection = connect(&uri);
    let mut store = Store::open(
        crate::SqliteCatalog::in_memory().unwrap(),
        Memory(uri.clone()),
    )
    .unwrap();
    let profile = store
        .create_profile("Owner", None, None, Locale::default(), at())
        .unwrap();
    let workspace = store
        .create_workspace(profile.id, "Private", at())
        .unwrap()
        .id;
    let authority = Evidence(Cell::new(true));
    let basis = ActivationBasis {
        workspace,
        authority_id: [1; 32],
        actor: Actor {
            profile: profile.id,
            device: [2; 16],
            binding: BindingEvidenceId([3; 32]),
        },
    };
    let body = store
        .prepare_shared_activation(basis, [4; 16], DocumentId::new(), &authority, at())
        .unwrap();
    let genesis = SignedGenesis {
        signature: signature(&SignedGenesis::signing_bytes(&body).unwrap()),
        body,
    };
    let receipt = store
        .activate_shared_workspace(&genesis, &authority, at())
        .unwrap();
    let governance = receipt.genesis.body.governance;
    let mut repo = SqliteWorkspace::from_connection(connect(&uri)).unwrap();
    let rows_of = |id: DocumentId| -> i64 {
        connection
            .query_row(
                "SELECT count(*) FROM loro_updates WHERE document_id = ?1",
                [id.to_storage()],
                |row| row.get(0),
            )
            .unwrap()
    };
    // A stored checkpoint of the old record, as an ordinary policy writes.
    let head: i64 = connection
        .query_row(
            "SELECT max(seq) FROM loro_updates WHERE document_id = ?1",
            [governance.to_storage()],
            |row| row.get(0),
        )
        .unwrap();
    let old = koru_store_core::recovery::open_document(&repo, governance)
        .unwrap()
        .into_value();
    let old_snapshot = old.export_snapshot().unwrap();
    connection
        .execute(
            "INSERT INTO loro_checkpoints (document_id, seq, snapshot, version_vector, frontiers, checksum, created_at) VALUES (?1, ?2, ?3, x'', x'', ?4, 1)",
            params![
                governance.to_storage(),
                head,
                old_snapshot,
                koru_store_core::lifecycle::checksum(&old_snapshot)
            ],
        )
        .unwrap();
    connection
        .execute(
            "UPDATE loro_documents SET latest_checkpoint_seq = ?2 WHERE id = ?1",
            params![governance.to_storage(), head],
        )
        .unwrap();
    let others: i64 = connection
        .query_row(
            "SELECT count(*) FROM loro_updates WHERE document_id != ?1",
            [governance.to_storage()],
            |row| row.get(0),
        )
        .unwrap();
    let stored = repo.document(governance).unwrap().unwrap().version_vector;
    let expected = loro::VersionVector::decode(&stored).unwrap();
    // The incoming record: any one snapshot (the repository checks storage,
    // not meaning; meaning was verified before the merge).
    let incoming = loro::LoroDoc::new();
    incoming.set_peer_id(77).unwrap();
    incoming.get_map("incoming").insert("record", 1).unwrap();
    incoming.commit();
    let snapshot = incoming.export(loro::ExportMode::Snapshot).unwrap();
    let batch = UpdateBatch {
        document: governance,
        updates: vec![snapshot],
        version_vector: incoming.oplog_vv().encode(),
        frontiers: incoming.oplog_frontiers().encode(),
        received_at: at(),
        origins: vec![UpdateOrigin::Store],
    };
    let before = rows_of(governance);
    // Another activation: refused, nothing changed.
    let mut wrong = receipt.clone();
    wrong.genesis_id = FactId([9; 32]);
    assert_eq!(
        repo.rebuild_governance(&wrong, &batch, &expected, &mut || Ok(()))
            .unwrap_err()
            .code(),
        Code::Forbidden
    );
    // The record moved since it was read: refused, nothing changed.
    assert_eq!(
        repo.rebuild_governance(
            &receipt,
            &batch,
            &loro::VersionVector::default(),
            &mut || Ok(())
        )
        .unwrap_err()
        .code(),
        Code::IdempotencyConflict
    );
    assert_eq!(rows_of(governance), before);
    repo.rebuild_governance(&receipt, &batch, &expected, &mut || Ok(()))
        .unwrap();
    assert_eq!(rows_of(governance), 1, "one row: the incoming record");
    let seq: i64 = connection
        .query_row(
            "SELECT seq FROM loro_updates WHERE document_id = ?1",
            [governance.to_storage()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(seq, head + 1, "the sequence keeps rising");
    let checkpoints: i64 = connection
        .query_row(
            "SELECT count(*) FROM loro_checkpoints WHERE document_id = ?1",
            [governance.to_storage()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(checkpoints, 0, "no checkpoint of the old record survives");
    let rebuilt = koru_store_core::recovery::open_document(&repo, governance).unwrap();
    let koru_store_core::ports::Opened::Normal(rebuilt) = rebuilt else {
        panic!("the rebuilt record opens normally");
    };
    assert_eq!(rebuilt.doc().get_deep_value(), incoming.get_deep_value());
    assert_eq!(rebuilt.doc().oplog_vv(), incoming.oplog_vv());
    let others_after: i64 = connection
        .query_row(
            "SELECT count(*) FROM loro_updates WHERE document_id != ?1",
            [governance.to_storage()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(others_after, others, "no other document changed");
}
