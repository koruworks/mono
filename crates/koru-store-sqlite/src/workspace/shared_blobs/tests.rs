// SPDX-License-Identifier: MPL-2.0

//! Real SQLite activation/cut transactions. The application extractor and
//! cryptographic authority here are deliberate fakes; worker tests use Koru.
use super::*;
use koru_store_core::collaboration::*;
use koru_store_core::service::{Backend, Store};
use koru_store_core::shared_blobs::*;
use koru_store_core::{Locale, WorkspaceId};

struct Memory {
    first: koru_sqlite::MemoryName,
    names: std::sync::Mutex<std::collections::BTreeMap<WorkspaceId, koru_sqlite::MemoryName>>,
}
impl Backend for Memory {
    type Workspace = SqliteWorkspace;
    type Blobs = UploadObjects;
    fn open_workspace(&self, id: WorkspaceId) -> Result<SqliteWorkspace> {
        let mut names = self.names.lock().unwrap();
        let name = if names.is_empty() {
            self.first.clone()
        } else {
            koru_sqlite::MemoryName::fresh("attachment-copy-target")
        };
        SqliteWorkspace::in_named_memory(names.entry(id).or_insert(name))
    }
    fn create_workspace(&self, id: WorkspaceId) -> Result<SqliteWorkspace> {
        self.open_workspace(id)
    }
    fn delete_workspace(&self, _: WorkspaceId) -> Result<()> {
        panic!("no disk")
    }
    fn objects(&self) -> Result<Self::Blobs> {
        Ok(UploadObjects)
    }
}
struct UploadObjects;
struct UploadBytes(Vec<u8>);
impl koru_store_core::ports::PendingBlobUpload for UploadBytes {
    fn write_chunk(&mut self, bytes: &[u8]) -> Result<()> {
        self.0.extend_from_slice(bytes);
        Ok(())
    }
    fn finish(self: Box<Self>) -> Result<koru_store_core::ports::CompletedBlobUpload> {
        Ok(koru_store_core::ports::CompletedBlobUpload {
            hash: BlobHash::from_digest("b3", blake3::hash(&self.0).to_hex().as_str())?,
            size: self.0.len() as u64,
        })
    }
}
impl koru_store_core::ports::BlobStore for UploadObjects {
    fn begin(&self) -> Result<Box<dyn koru_store_core::ports::PendingBlobUpload>> {
        Ok(Box::new(UploadBytes(Vec::new())))
    }
    fn begin_scoped_attachment_upload(
        &self,
    ) -> Result<Box<dyn koru_store_core::ports::PendingBlobUpload>> {
        self.begin()
    }
    fn get(&self, hash: &BlobHash) -> Result<Vec<u8>> {
        if hash == &fixture_hash() {
            Ok(b"range".to_vec())
        } else {
            Err(Error::bare(Code::BlobNotFound))
        }
    }
    fn has(&self, hash: &BlobHash) -> Result<bool> {
        Ok(hash == &fixture_hash())
    }
    fn verify(&self, hash: &BlobHash) -> Result<bool> {
        self.has(hash)
    }
    fn release(&self, _: &BlobHash) -> Result<()> {
        panic!("the SQL fixture has no filesystem")
    }
    fn quarantine(&self, _: &BlobHash) -> Result<String> {
        panic!("the SQL fixture has no filesystem")
    }
}

struct Evidence;
fn signature(bytes: &[u8]) -> Vec<u8> {
    blake3::hash(bytes).as_bytes().repeat(2)
}
impl Authority for Evidence {
    fn verify_history(&self, _: WorkspaceId, _: &Actor, bytes: &[u8], sig: &[u8]) -> Result<()> {
        if signature(bytes) == sig {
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
fn fixture_hash() -> BlobHash {
    BlobHash::from_digest("b3", blake3::hash(b"range").to_hex().as_str()).unwrap()
}

struct Extract;
impl ReferenceExtractor for Extract {
    fn extract(&self, _: &str, doc: loro::LoroDoc) -> Result<Vec<String>> {
        Ok(if doc.get_text("body").len_unicode() == 0 {
            vec![]
        } else {
            vec![fixture_hash().as_str().to_owned()]
        })
    }
}
fn at() -> Timestamp {
    Timestamp::from_millis(1000)
}
struct Fixture {
    name: koru_sqlite::MemoryName,
    store: Store<crate::SqliteCatalog, Memory>,
    repo: SqliteWorkspace,
    basis: ActivationBasis,
    document: DocumentId,
    source: loro::LoroDoc,
}
fn fixture() -> Fixture {
    let name = koru_sqlite::MemoryName::fresh("sealed-attachments");
    let mut repo = SqliteWorkspace::in_named_memory(&name).unwrap();
    let mut store = Store::open(
        crate::SqliteCatalog::in_memory().unwrap(),
        Memory {
            first: name.clone(),
            names: Default::default(),
        },
    )
    .unwrap();
    let profile = store
        .create_profile("Owner", None, None, Locale::default(), at())
        .unwrap();
    let workspace = store
        .create_workspace(profile.id, "Private", at())
        .unwrap()
        .id;
    let document = store
        .create_document(workspace, "Body", "page", None, None, at())
        .unwrap()
        .0;
    store
        .create_document(workspace, "Empty", "page", None, None, at())
        .unwrap();
    repo.put_blob(&Blob {
        hash: fixture_hash(),
        size: 5,
        mime: "image/png".to_owned(),
        filename: None,
        created_at: at(),
        attributes: Default::default(),
    })
    .unwrap();
    let source = loro::LoroDoc::new();
    source.get_text("body").insert(0, "content").unwrap();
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
    Fixture {
        name,
        store,
        repo,
        basis: ActivationBasis {
            workspace,
            authority_id: [1; 32],
            actor: Actor {
                profile: profile.id,
                device: [2; 16],
                binding: BindingEvidenceId([3; 32]),
            },
        },
        document,
        source,
    }
}
fn prepare(f: &mut Fixture) -> SealedActivation {
    let mut prep = f
        .store
        .begin_sealed_activation(f.basis.clone(), [4; 16], DocumentId::new(), &Evidence, at())
        .unwrap()
        .decode()
        .unwrap();
    while let Some(id) = prep.next_resource() {
        let source = f
            .store
            .capture_sealed_content(&f.basis, id, &Evidence)
            .unwrap();
        prep.extract(source, &Extract).unwrap();
    }
    let sources = f
        .store
        .capture_initial_attachment_sources(&f.basis, &prep.initial_hashes().unwrap(), &Evidence)
        .unwrap();
    prep.verify_initial_sources(sources, &Objects(true))
        .unwrap();
    let body = prep.signing_body().unwrap();
    let genesis = SignedGenesis {
        signature: signature(&SignedGenesis::signing_bytes(&body).unwrap()),
        body,
    };
    prep.stage(genesis, &Evidence, at()).unwrap()
}
fn count(f: &Fixture, table: &str) -> i64 {
    f.repo
        .connection
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .unwrap()
}

#[test]
fn sealed_activation_rolls_back_all_writes_and_commit_then_exact_retry_preserves_cut() {
    for phase in 0..9 {
        let mut f = fixture();
        let prepared = prepare(&mut f);
        let before = count(&f, "loro_updates");
        let sql = match phase {
            0 => {
                "CREATE TRIGGER fail BEFORE INSERT ON loro_documents WHEN NEW.kind='governance' BEGIN SELECT RAISE(ABORT,'fault'); END;"
            }
            1 => {
                "CREATE TRIGGER fail BEFORE INSERT ON resource_descriptors BEGIN SELECT RAISE(ABORT,'fault'); END;"
            }
            2 => {
                "CREATE TRIGGER fail BEFORE INSERT ON loro_updates BEGIN SELECT RAISE(ABORT,'fault'); END;"
            }
            3 => {
                "CREATE TRIGGER fail BEFORE UPDATE ON loro_documents BEGIN SELECT RAISE(ABORT,'fault'); END;"
            }
            4 => {
                "CREATE TRIGGER fail BEFORE INSERT ON shared_attachment_seal BEGIN SELECT RAISE(ABORT,'fault'); END;"
            }
            5 => {
                "CREATE TRIGGER fail BEFORE INSERT ON shared_attachment_grants BEGIN SELECT RAISE(ABORT,'fault'); END;"
            }
            6 => {
                "CREATE TRIGGER fail BEFORE INSERT ON shared_activation BEGIN SELECT RAISE(ABORT,'fault'); END;"
            }
            7 => {
                "CREATE TRIGGER fail BEFORE INSERT ON shared_attachment_local BEGIN SELECT RAISE(ABORT,'fault'); END;"
            }
            _ => {
                "PRAGMA foreign_keys=ON; CREATE TABLE fault_parent(id INTEGER PRIMARY KEY); CREATE TABLE fault_child(id INTEGER REFERENCES fault_parent(id) DEFERRABLE INITIALLY DEFERRED); CREATE TRIGGER fail AFTER INSERT ON shared_activation BEGIN INSERT INTO fault_child VALUES(9); END;"
            }
        };
        f.repo.connection.execute_batch(sql).unwrap();
        assert!(
            f.store
                .commit_sealed_activation(&prepared, &Evidence)
                .is_err(),
            "phase {phase}"
        );
        for table in [
            "shared_activation",
            "resource_descriptors",
            "shared_attachment_seal",
            "shared_attachment_grants",
            "shared_attachment_local",
        ] {
            assert_eq!(count(&f, table), 0, "{phase}/{table}");
        }
        assert_eq!(count(&f, "loro_updates"), before);
        f.repo
            .connection
            .execute_batch("DROP TRIGGER fail")
            .unwrap();
        let receipt = f
            .store
            .commit_sealed_activation(&prepared, &Evidence)
            .unwrap();
        assert_eq!(receipt.genesis.body.governance_format(), 2);
        assert_eq!(count(&f, "shared_attachment_seal"), 1);
        assert_eq!(count(&f, "shared_attachment_grants"), 1);
        assert_eq!(count(&f, "shared_attachment_local"), 1);
        let rows = count(&f, "loro_updates");
        assert_eq!(
            f.store
                .commit_sealed_activation(&prepared, &Evidence)
                .unwrap(),
            receipt
        );
        assert_eq!(count(&f, "loro_updates"), rows);
        f.repo.validate_attachment_seal(&receipt, None).unwrap();
    }
}

/// **The Share panel's count reads a private document as stored**, through
/// the read activation captures, and nothing else: an id the manifest does
/// not list is refused, and once the workspace is shared the read is gone,
/// so it can never become a way into a shared workspace's content.
#[test]
fn private_content_capture_reads_a_listed_document_and_closes_once_shared() {
    let mut f = fixture();
    let (_, doc) = f
        .store
        .capture_private_content(f.basis.workspace, f.document)
        .unwrap()
        .decode()
        .unwrap();
    assert_eq!(doc.get_text("body").to_string(), "content");
    assert_eq!(
        f.store
            .capture_private_content(f.basis.workspace, DocumentId::new())
            .err()
            .map(|error| error.code()),
        Some(Code::Forbidden)
    );
    let prepared = prepare(&mut f);
    f.store
        .commit_sealed_activation(&prepared, &Evidence)
        .unwrap();
    assert!(
        f.store
            .capture_private_content(f.basis.workspace, f.document)
            .is_err(),
        "a shared workspace's content is not read by the private path"
    );
}

#[test]
fn changed_head_or_pending_append_after_capture_refuses_without_partial_activation() {
    for pending in [false, true] {
        let mut f = fixture();
        let prepared = prepare(&mut f);
        let bytes = if pending {
            let remote = loro::LoroDoc::new();
            remote.get_text("body").insert(0, "ancestor").unwrap();
            remote.commit();
            let before = remote.oplog_vv();
            remote.get_text("body").insert(0, "late").unwrap();
            remote.commit();
            remote.export(loro::ExportMode::updates(&before)).unwrap()
        } else {
            f.source.get_text("body").insert(0, "changed").unwrap();
            f.source.commit();
            f.source.export(loro::ExportMode::all_updates()).unwrap()
        };
        let before = f.repo.document(f.document).unwrap().unwrap().version_vector;
        f.store
            .apply_update(
                f.basis.workspace,
                f.document,
                bytes,
                at(),
                UpdateOrigin::Store,
            )
            .unwrap();
        f.store.flush(f.basis.workspace, f.document, at()).unwrap();
        if pending {
            assert_eq!(
                loro::VersionVector::decode(&before).unwrap(),
                loro::VersionVector::decode(
                    &f.repo.document(f.document).unwrap().unwrap().version_vector
                )
                .unwrap()
            );
        }
        assert!(
            f.store
                .commit_sealed_activation(&prepared, &Evidence)
                .is_err()
        );
        assert_eq!(count(&f, "shared_attachment_seal"), 0);
        assert!(f.repo.shared_activation().unwrap().is_none());
    }
}

#[test]
fn grants_cannot_be_inserted_replaced_or_rewritten_after_seal() {
    let mut f = fixture();
    let prepared = prepare(&mut f);
    f.store
        .commit_sealed_activation(&prepared, &Evidence)
        .unwrap();
    for sql in [
        "UPDATE shared_attachment_grants SET hash='b3:ab'",
        "DELETE FROM shared_attachment_grants",
        "INSERT OR REPLACE INTO shared_attachment_grants SELECT resource_id,hash,seal FROM shared_attachment_grants",
        "INSERT INTO shared_attachment_grants SELECT resource_id,'b3:cd',seal FROM shared_attachment_grants",
        "UPDATE shared_attachment_seal SET digest=zeroblob(32)",
        "DELETE FROM shared_attachment_seal",
        "INSERT OR REPLACE INTO shared_attachment_seal SELECT * FROM shared_attachment_seal",
    ] {
        assert!(f.repo.connection.execute_batch(sql).is_err(), "{sql}");
    }
    assert_eq!(count(&f, "shared_attachment_grants"), 1);
}

#[test]
fn missing_extra_and_altered_grants_are_detected_by_complete_reopen_validation() {
    for damage in 0..3 {
        let mut f = fixture();
        let prepared = prepare(&mut f);
        let receipt = f
            .store
            .commit_sealed_activation(&prepared, &Evidence)
            .unwrap();
        f.repo.connection.execute_batch("DROP TRIGGER shared_attachment_grants_no_delete; DROP TRIGGER shared_attachment_grants_no_update; DROP TRIGGER shared_attachment_grants_content_only;").unwrap();
        let hash = format!("b3:{}", "cd".repeat(32));
        let sql = match damage {
            0 => "DELETE FROM shared_attachment_grants".to_owned(),
            1 => format!(
                "INSERT INTO shared_attachment_grants SELECT resource_id,'{hash}',seal FROM shared_attachment_grants"
            ),
            _ => format!("UPDATE shared_attachment_grants SET hash='{hash}'"),
        };
        f.repo.connection.execute_batch(&sql).unwrap();
        assert!(f.repo.validate_attachment_seal(&receipt, None).is_err());
        assert!(
            f.store
                .commit_sealed_activation(&prepared, &Evidence)
                .is_err()
        );
    }
}

#[test]
fn same_sequence_checkpoint_replacement_cannot_reuse_a_staged_cut() {
    let mut f = fixture();
    let snapshot = f.source.export(loro::ExportMode::Snapshot).unwrap();
    let seq = f
        .repo
        .updates_after(f.document, None)
        .unwrap()
        .last()
        .unwrap()
        .seq;
    f.repo
        .commit_checkpoint(
            f.document,
            &Checkpoint {
                seq,
                checksum: koru_store_core::lifecycle::checksum(&snapshot),
                snapshot,
                version_vector: f.source.oplog_vv().encode(),
                frontiers: f.source.state_frontiers().encode(),
                created_at: at(),
            },
        )
        .unwrap();
    let prepared = prepare(&mut f);
    let before = position(&f.repo.connection, f.document).unwrap();
    assert!(before.checkpoint.is_some());
    f.repo.connection.execute("UPDATE loro_checkpoints SET checksum='changed-checksum' WHERE document_id=?1 AND seq=?2",
        params![f.document.to_storage(),before.checkpoint.as_ref().unwrap().0 as i64]).unwrap();
    let after = position(&f.repo.connection, f.document).unwrap();
    assert_eq!(before.version, after.version);
    assert_eq!(before.journal_head, after.journal_head);
    assert_ne!(before.checkpoint, after.checkpoint);
    assert!(
        f.store
            .commit_sealed_activation(&prepared, &Evidence)
            .is_err()
    );
    assert_eq!(count(&f, "shared_attachment_seal"), 0);
}

#[test]
fn pending_input_at_capture_is_not_empty_and_completion_allows_a_new_preparation() {
    let mut f = fixture();
    let remote = loro::LoroDoc::new();
    remote.get_text("body").insert(0, "ancestor").unwrap();
    remote.commit();
    let ancestor = remote.export(loro::ExportMode::all_updates()).unwrap();
    let base = remote.oplog_vv();
    remote.get_text("body").insert(0, "descendant").unwrap();
    remote.commit();
    let pending = remote.export(loro::ExportMode::updates(&base)).unwrap();
    f.store
        .apply_update(
            f.basis.workspace,
            f.document,
            pending,
            at(),
            UpdateOrigin::Store,
        )
        .unwrap();
    f.store.flush(f.basis.workspace, f.document, at()).unwrap();
    assert!(
        f.repo
            .capture_attachment_source(f.document)
            .unwrap()
            .decode()
            .is_err()
    );
    assert_eq!(count(&f, "shared_attachment_seal"), 0);
    f.store
        .apply_update(
            f.basis.workspace,
            f.document,
            ancestor,
            at(),
            UpdateOrigin::Store,
        )
        .unwrap();
    f.store.flush(f.basis.workspace, f.document, at()).unwrap();
    f.repo
        .capture_attachment_source(f.document)
        .unwrap()
        .decode()
        .unwrap();
    let prepared = prepare(&mut f);
    f.store
        .commit_sealed_activation(&prepared, &Evidence)
        .unwrap();
}

#[test]
fn missing_authoritative_content_is_not_certified_as_an_empty_resource() {
    let mut f = fixture();
    f.repo.drop_document(f.document).unwrap();
    let mut preparation = f
        .store
        .begin_sealed_activation(f.basis.clone(), [4; 16], DocumentId::new(), &Evidence, at())
        .unwrap()
        .decode()
        .unwrap();
    while let Some(id) = preparation.next_resource() {
        let source = f.store.capture_sealed_content(&f.basis, id, &Evidence);
        if id == f.document {
            assert!(source.is_err());
            break;
        }
        preparation.extract(source.unwrap(), &Extract).unwrap();
    }
    assert!(preparation.signing_body().is_err());
    assert_eq!(count(&f, "shared_attachment_seal"), 0);
}

#[test]
fn scoped_publication_success_and_callback_error_leave_no_revisions_or_locks() {
    let mut f = fixture();
    let prepared = prepare(&mut f);
    let receipt = f
        .store
        .commit_sealed_activation(&prepared, &Evidence)
        .unwrap();
    let descriptor = f
        .repo
        .resource_descriptors()
        .unwrap()
        .into_iter()
        .find(|d| d.resource == f.document)
        .unwrap();
    let governance = receipt.genesis.body.governance;
    let check = BlobCheck {
        descriptor,
        governance,
        governance_version: loro::VersionVector::decode(
            &f.repo.document(governance).unwrap().unwrap().version_vector,
        )
        .unwrap(),
        reference_cut: position(&f.repo.connection, f.document).unwrap(),
        manifest_cut: position(&f.repo.connection, receipt.genesis.body.manifest).unwrap(),
        hash: fixture_hash(),
    };
    let rows = count(&f, "loro_updates");
    let content = f.repo.document(f.document).unwrap();
    let observer = SqliteWorkspace::in_named_memory(&f.name).unwrap();
    let before: i64 = observer
        .connection
        .query_row("PRAGMA data_version", [], |r| r.get(0))
        .unwrap();
    assert!(
        f.repo
            .publish_attachment(&check, &mut || Err(Error::bare(Code::Internal)))
            .is_err()
    );
    assert!(f.repo.connection.is_autocommit());
    let mut calls = 0;
    f.repo
        .publish_attachment(&check, &mut || {
            calls += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(calls, 1);
    assert_eq!(count(&f, "loro_updates"), rows);
    assert_eq!(f.repo.document(f.document).unwrap(), content);
    assert_eq!(
        observer
            .connection
            .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        before
    );
}

struct LocalActor(Actor);
impl koru_store_core::shared_local::LocalMember for LocalActor {
    fn acting(&self, _: WorkspaceId, placement: koru_store_core::ProfileId) -> Result<Actor> {
        if placement != self.0.profile {
            return Err(Error::bare(Code::Forbidden));
        }
        Ok(self.0.clone())
    }
}
struct LocalAuthority(std::sync::Arc<std::sync::atomic::AtomicBool>);
impl Authority for LocalAuthority {
    fn verify_history(&self, w: WorkspaceId, a: &Actor, b: &[u8], s: &[u8]) -> Result<()> {
        Evidence.verify_history(w, a, b, s)
    }
    fn check_current(&self, _: WorkspaceId, _: &Actor) -> Result<()> {
        if self.0.load(std::sync::atomic::Ordering::SeqCst) {
            Ok(())
        } else {
            Err(Error::bare(Code::Forbidden))
        }
    }
    fn check_activation(&self, b: &ActivationBasis) -> Result<()> {
        Evidence.check_activation(b)
    }
    fn with_current(
        &self,
        w: WorkspaceId,
        a: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.check_current(w, a)?;
        effect()
    }
}
struct Objects(bool);
impl ObjectReader for Objects {
    fn has(&self, _: &BlobHash) -> Result<bool> {
        if self.0 {
            Ok(true)
        } else {
            Err(Error::new(
                Code::StorageFailed,
                "fixture private object error",
            ))
        }
    }
    fn read_range(&self, _: &BlobHash, offset: u64, length: usize) -> Result<Vec<u8>> {
        let start = (offset as usize).min(5);
        Ok(b"range"[start..start + length.min(5 - start)].to_vec())
    }
}
fn local_fixture() -> (Fixture, std::sync::Arc<std::sync::atomic::AtomicBool>) {
    let mut f = fixture();
    let activation = prepare(&mut f);
    f.store
        .commit_sealed_activation(&activation, &Evidence)
        .unwrap();
    let active = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    f.store
        .set_local_access(koru_store_core::shared_local::LocalAccess {
            authority: std::sync::Arc::new(LocalAuthority(active.clone())),
            member: std::sync::Arc::new(LocalActor(f.basis.actor.clone())),
        });
    (f, active)
}
fn local_read(f: &mut Fixture, request: BlobRequest) -> PreparedLocalBlobRead {
    f.store
        .local_client()
        .prepare_local_shared_blob(f.basis.workspace, f.document, fixture_hash(), request)
        .unwrap()
}

#[test]
fn local_scoped_blob_read_requires_exact_grant_and_original_binding_at_publication() {
    let (mut f, active) = local_fixture();
    let hash = fixture_hash();
    assert!(
        f.store
            .prepare_local_shared_blob(
                f.basis.workspace,
                f.document,
                hash.clone(),
                BlobRequest::Presence
            )
            .is_err()
    );
    assert!(
        f.store
            .local_client()
            .prepare_local_shared_blob(
                f.basis.workspace,
                f.document,
                BlobHash::parse(&format!("b3:{}", "cd".repeat(32))).unwrap(),
                BlobRequest::Presence
            )
            .is_err()
    );
    let read = local_read(
        &mut f,
        BlobRequest::Range {
            offset: 0,
            length: 8,
        },
    )
    .read(&Objects(true), &Extract);
    // Ordinary local activity is not new scope or fresh admission.
    f.store
        .touch(f.basis.workspace, Timestamp::from_millis(2000));
    let value = f
        .store
        .publish_local_shared_blob(read, |value| value)
        .unwrap();
    assert_eq!(
        value,
        BlobValue::Range {
            hash: hash.clone(),
            offset: 0,
            bytes: Some(b"range".to_vec())
        }
    );
    let read = local_read(&mut f, BlobRequest::Presence).read(&Objects(true), &Extract);
    active.store(false, std::sync::atomic::Ordering::SeqCst);
    let mut called = false;
    assert!(
        f.store
            .publish_local_shared_blob(read, |_| {
                called = true;
                Ok(())
            })
            .is_err()
    );
    assert!(!called);
}

#[test]
fn local_scoped_blob_error_fills_only_an_authorized_ready_slot_and_catalog_change_blocks_it() {
    let (mut f, _) = local_fixture();
    let read = local_read(&mut f, BlobRequest::Presence).read(&Objects(false), &Extract);
    // Cosmetic identity text is unrelated catalog DML, not a new placement,
    // binding or lifecycle. The ORIGINAL permit remains usable after refresh.
    f.store
        .rename_profile(f.basis.actor.profile, "Cosmetic display name")
        .unwrap();
    let mut source_error = None;
    f.store
        .publish_local_shared_blob(read, |value| {
            source_error = Some(value.unwrap_err().code());
            Ok(())
        })
        .unwrap();
    assert_eq!(source_error, Some(Code::StorageFailed));
    let read = local_read(&mut f, BlobRequest::Presence).read(&Objects(false), &Extract);
    let mut calls = 0;
    let error = f
        .store
        .publish_local_shared_blob(read, |value| {
            calls += 1;
            assert!(value.is_err());
            Err::<(), _>(Error::bare(Code::Internal))
        })
        .unwrap_err();
    assert_eq!(calls, 1);
    assert_eq!(error.code(), Code::Internal); // Slot failure is not the object error.
    let read = local_read(&mut f, BlobRequest::Presence).read(&Objects(false), &Extract);
    let account = koru_store_core::ProfileAccountBinding::parse_identity_id(
        &uuid::Uuid::new_v4().to_string(),
    )
    .unwrap();
    f.store
        .bind_profile_account(f.basis.actor.profile, None, account)
        .unwrap();
    let mut called = false;
    assert!(
        f.store
            .publish_local_shared_blob(read, |_| {
                called = true;
                Ok(())
            })
            .is_err()
    );
    assert!(!called);
}

#[test]
fn workspace_fourteen_upgrades_empty_grants_and_older_or_future_readers_refuse() {
    let mut connection = db::open_in_memory().unwrap();
    let old = &MIGRATIONS[..MIGRATIONS
        .iter()
        .position(|migration| migration.to == 15)
        .unwrap()];
    db::migrate(&mut connection, "workspace.db", old, 14).unwrap();
    let mut repo = SqliteWorkspace::from_connection(connection).unwrap();
    assert_eq!(repo.schema_version().unwrap(), WORKSPACE_SCHEMA_VERSION);
    for table in ["shared_attachment_seal", "shared_attachment_grants"] {
        assert_eq!(
            repo.connection
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    assert!(db::migrate(&mut repo.connection, "workspace.db", old, 14).is_err());
    repo.connection
        .pragma_update(None, "user_version", WORKSPACE_SCHEMA_VERSION + 1)
        .unwrap();
    assert!(SqliteWorkspace::from_connection(repo.connection).is_err());
}

#[test]
fn orphan_attachment_rows_and_incomplete_tables_never_become_private_custody() {
    for damage in 0..3 {
        let f = fixture();
        match damage {
            0 => {
                f.repo.connection.execute("INSERT INTO shared_attachment_seal VALUES(1,1,zeroblob(32),zeroblob(32),x'01',0,0)",[]).unwrap();
            }
            1 => {
                f.repo.connection.execute_batch("PRAGMA foreign_keys=OFF; DROP TRIGGER shared_attachment_grants_content_only;").unwrap();
                f.repo.connection.execute("INSERT INTO shared_attachment_grants(resource_id,hash,seal) VALUES(?1,?2,1)",params![f.document.to_storage(),format!("b3:{}","ab".repeat(32))]).unwrap();
            }
            _ => {
                f.repo
                    .connection
                    .execute_batch("DROP TABLE shared_attachment_grants")
                    .unwrap();
            }
        }
        assert!(
            SqliteWorkspace::authority_metadata(&f.repo.connection, f.basis.workspace).is_err()
        );
        assert!(f.repo.inspect_retention(f.basis.workspace).is_err());
    }
    let f = fixture();
    f.repo.connection.execute_batch("DROP TABLE shared_unavailable_resources; DROP TABLE shared_attachment_local; DROP TABLE local_pending_branches; DROP TABLE admission_outbox; DROP TABLE admission_results; DROP TABLE admission_fence_history; DROP TABLE admission_resource_fence; DROP TABLE shared_attachment_grants; DROP TABLE shared_attachment_seal; DROP TABLE workspace_creation_custody; PRAGMA user_version=14;").unwrap();
    assert!(!SqliteWorkspace::authority_metadata(&f.repo.connection, f.basis.workspace).unwrap());
    assert!(matches!(
        f.repo.inspect_retention(f.basis.workspace).unwrap(),
        koru_store_core::service::WorkspaceRetentionInspection::Private
    ));
}

#[test]
fn existing_v1_shared_upgrade_preserves_identity_but_never_derives_attachment_grants() {
    use koru_store_core::scoped_content::*;
    let mut f = fixture();
    let body = f
        .store
        .prepare_shared_activation(f.basis.clone(), [9; 16], DocumentId::new(), &Evidence, at())
        .unwrap();
    let genesis = SignedGenesis {
        signature: signature(&SignedGenesis::signing_bytes(&body).unwrap()),
        body,
    };
    let receipt = f
        .store
        .activate_shared_workspace(&genesis, &Evidence, at())
        .unwrap();
    // Reconstruct schema14, including absence of the later creation table;
    // relabeling a current schema alone is not an old-database fixture.
    f.repo.connection.execute_batch("DROP TABLE shared_unavailable_resources; DROP TABLE shared_attachment_local; DROP TABLE local_pending_branches; DROP TABLE admission_outbox; DROP TABLE admission_results; DROP TABLE admission_fence_history; DROP TABLE admission_resource_fence; DROP TABLE shared_attachment_grants; DROP TABLE shared_attachment_seal; DROP TABLE workspace_creation_custody; PRAGMA user_version=14;").unwrap();
    db::migrate(
        &mut f.repo.connection,
        "workspace.db",
        MIGRATIONS,
        WORKSPACE_SCHEMA_VERSION,
    )
    .unwrap();
    assert_eq!(f.repo.shared_activation().unwrap(), Some(receipt.clone()));
    assert_eq!(count(&f, "shared_attachment_seal"), 0);
    assert_eq!(count(&f, "shared_attachment_grants"), 0);
    assert_eq!(count(&f, "workspace_creation_custody"), 0);
    assert!(SqliteWorkspace::authority_metadata(&f.repo.connection, f.basis.workspace).unwrap());
    let target = Target {
        workspace: f.basis.workspace,
        resource: f.document,
        genesis: receipt.genesis_id,
    };
    let context = Context {
        target,
        actor: f.basis.actor.clone(),
        generation: Generation::Initial,
        ceiling: Ceiling::Read,
        carrier: Carrier::Store {},
        fence: AccessFence::default(),
    };
    assert!(
        f.store
            .prepare_shared_blob(
                target,
                context,
                fixture_hash(),
                BlobRequest::Presence,
                &Evidence
            )
            .is_err()
    );
    f.repo.validate_attachment_seal(&receipt, None).unwrap();
}

#[test]
#[ignore = "manual in-memory resource-count timing, run alone with --nocapture"]
fn sealed_activation_transaction_capacity_measurement() {
    for resources in [20, 500] {
        let mut f = fixture();
        for index in 0..resources {
            f.store
                .create_document(
                    f.basis.workspace,
                    &format!("Empty {index}"),
                    "page",
                    None,
                    None,
                    at(),
                )
                .unwrap();
        }
        // Retained history, not merely a large current projection: repeated
        // replacement keeps the final text small but grows captured raw frames.
        for _ in 0..8 {
            f.source
                .get_text("body")
                .insert(0, &"x".repeat(64 * 1024))
                .unwrap();
            f.source.commit();
            let bytes = f.source.export(loro::ExportMode::all_updates()).unwrap();
            f.store
                .apply_update(
                    f.basis.workspace,
                    f.document,
                    bytes,
                    at(),
                    UpdateOrigin::Store,
                )
                .unwrap();
            f.store.flush(f.basis.workspace, f.document, at()).unwrap();
            f.source.get_text("body").delete(0, 64 * 1024).unwrap();
            f.source.commit();
        }
        MAX_CAPTURE_US.set(0);
        MAX_CAPTURE_BYTES.set(0);
        let start = std::time::Instant::now();
        let prepared = prepare(&mut f);
        let preparation = start.elapsed();
        let receipt = f
            .store
            .commit_sealed_activation(&prepared, &Evidence)
            .unwrap();
        let transaction = super::super::collaboration::LAST_ACTIVATION_TRANSACTION.get();
        println!(
            "sealed_resource_capacity resources={} preparation_us={} transaction_us={} max_capture_us={} max_capture_bytes={}",
            receipt.genesis.body.initial_attachments.unwrap().resources,
            preparation.as_micros(),
            transaction.as_micros(),
            MAX_CAPTURE_US.get(),
            MAX_CAPTURE_BYTES.get()
        );
    }
}

#[test]
fn capture_excludes_second_connection_writes_even_with_dirty_read_memory_mode() {
    let f = fixture();
    let other = SqliteWorkspace::in_named_memory(&f.name).unwrap();
    let id = f.document;
    let before: i64 = other
        .connection
        .query_row("PRAGMA data_version", [], |r| r.get(0))
        .unwrap();
    let attempted = std::rc::Rc::new(std::cell::Cell::new(false));
    let observed = attempted.clone();
    DURING_CAPTURE.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            observed.set(true);
            assert!(
                other
                    .connection
                    .execute(
                        "UPDATE loro_documents SET updated_at=updated_at+1 WHERE id=?1",
                        [id.to_storage()]
                    )
                    .is_err()
            );
            assert_eq!(
                other
                    .connection
                    .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
                    .unwrap(),
                before
            );
        }))
    });
    f.repo
        .capture_attachment_source(f.document)
        .unwrap()
        .decode()
        .unwrap();
    assert!(attempted.get());
    let other = SqliteWorkspace::in_named_memory(&f.name).unwrap();
    assert_eq!(
        other
            .connection
            .query_row("PRAGMA data_version", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        before
    );
    other
        .connection
        .execute(
            "UPDATE loro_documents SET updated_at=updated_at+1 WHERE id=?1",
            [id.to_storage()],
        )
        .unwrap();
}

#[test]
fn ordinary_isolation_capture_uses_read_snapshot_without_global_writer_reservation() {
    let f = fixture();
    f.repo
        .connection
        .pragma_update(None, "read_uncommitted", false)
        .unwrap();
    f.repo
        .connection
        .execute_batch("CREATE TABLE unrelated_writer_probe(value INTEGER)")
        .unwrap();
    let other = SqliteWorkspace::in_named_memory(&f.name).unwrap();
    let id = f.document;
    DURING_CAPTURE.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            // A deferred snapshot doesn't reserve the whole writer. Shared-cache
            // table locking still protects the captured tables in this fixture.
            other
                .connection
                .execute("INSERT INTO unrelated_writer_probe VALUES(1)", [])
                .unwrap();
            assert!(
                other
                    .connection
                    .execute(
                        "UPDATE loro_documents SET updated_at=updated_at+1 WHERE id=?1",
                        [id.to_storage()]
                    )
                    .is_err()
            );
        }))
    });
    let (_, doc) = f
        .repo
        .capture_attachment_source(f.document)
        .unwrap()
        .decode()
        .unwrap();
    assert_eq!(doc.oplog_vv(), f.source.oplog_vv());
    assert_eq!(
        f.repo
            .connection
            .query_row("PRAGMA read_uncommitted", [], |r| r.get::<_, bool>(0))
            .unwrap(),
        false
    );
}

#[test]
fn reference_witness_cache_is_reused_and_final_publication_rechecks_both_cuts() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Counter(AtomicUsize);
    impl ReferenceExtractor for Counter {
        fn extract(&self, kind: &str, doc: loro::LoroDoc) -> Result<Vec<String>> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Extract.extract(kind, doc)
        }
    }
    let (mut f, _) = local_fixture();
    let counter = Counter(AtomicUsize::new(0));
    let first = local_read(&mut f, BlobRequest::Presence).read(&Objects(true), &counter);
    f.store
        .local_client()
        .publish_local_shared_blob(first, |value| value)
        .unwrap();
    let behind_manifest = local_read(&mut f, BlobRequest::Presence).read(&Objects(true), &counter);
    assert_eq!(counter.0.load(Ordering::Relaxed), 1);

    f.store
        .local_client()
        .rename_document_entry(f.basis.workspace, f.document, "Renamed", at())
        .unwrap();
    assert!(
        f.store
            .local_client()
            .publish_local_shared_blob::<()>(behind_manifest, |_| {
                panic!("no stale manifest publication")
            })
            .is_err()
    );

    let behind_reference = local_read(&mut f, BlobRequest::Presence).read(&Objects(true), &counter);
    assert_eq!(counter.0.load(Ordering::Relaxed), 2);
    let before = f.source.oplog_vv();
    let text = f.source.get_text("body");
    text.delete(0, text.len_unicode()).unwrap();
    let batch = koru_store_core::ports::UpdateBatch {
        document: f.document,
        updates: vec![f.source.export(loro::ExportMode::updates(&before)).unwrap()],
        version_vector: f.source.oplog_vv().encode(),
        frontiers: f.source.oplog_frontiers().encode(),
        received_at: at(),
        origins: vec![UpdateOrigin::Store],
    };
    super::super::collaboration::append(&f.repo.connection, &batch).unwrap();
    assert!(
        f.store
            .local_client()
            .publish_local_shared_blob::<()>(behind_reference, |_| {
                panic!("no stale content publication")
            })
            .is_err()
    );
    let removed = local_read(&mut f, BlobRequest::Presence).read(&Objects(true), &counter);
    assert!(
        f.store
            .local_client()
            .publish_local_shared_blob(removed, |value| value)
            .is_err()
    );
    assert_eq!(count(&f, "shared_attachment_local"), 1);
}

#[test]
fn v19_migration_preserves_existing_seal_and_never_backfills_provenance() {
    let (mut f, _) = local_fixture();
    let receipt = f.repo.shared_activation().unwrap().unwrap();
    assert_eq!(count(&f, "shared_attachment_local"), 1);
    f.repo
        .connection
        .execute_batch("DROP TABLE shared_unavailable_resources; DROP TABLE shared_attachment_local; PRAGMA user_version=19;")
        .unwrap();
    db::migrate(
        &mut f.repo.connection,
        "workspace.db",
        MIGRATIONS,
        WORKSPACE_SCHEMA_VERSION,
    )
    .unwrap();
    assert_eq!(f.repo.shared_activation().unwrap(), Some(receipt));
    assert_eq!(count(&f, "shared_attachment_grants"), 1);
    assert_eq!(count(&f, "blobs"), 1);
    assert_eq!(count(&f, "shared_attachment_local"), 0);
    let result = f.store.local_client().prepare_local_shared_blob(
        f.basis.workspace,
        f.document,
        fixture_hash(),
        BlobRequest::Presence,
    );
    assert_eq!(result.err().unwrap().code(), Code::Forbidden);
}

#[test]
fn shared_attachment_status_cannot_publish_after_original_actor_loses_authority() {
    use std::sync::atomic::Ordering;

    let (mut f, active) = local_fixture();
    let genesis = f.repo.shared_activation().unwrap().unwrap().genesis_id;
    let target = koru_store_core::scoped_content::Target {
        workspace: f.basis.workspace,
        resource: f.document,
        genesis,
    };
    let mut client = f.store.local_client();
    let permit = client
        .prepare_local_read_publication(target.workspace, target.resource)
        .unwrap();
    let (prepared, size) = client
        .prepare_local_attachment_interest(target, fixture_hash())
        .unwrap();
    let checked = prepared.check_interest(&Extract).unwrap();
    active.store(false, Ordering::SeqCst);
    assert!(
        client
            .publish_local_attachment_interest::<()>(&permit, checked, size, |_, _| {
                panic!("revoked actor must receive no status");
            })
            .is_err()
    );
}

#[test]
fn queued_shared_attachment_cannot_adopt_a_restored_local_access_epoch() {
    let (mut f, active) = local_fixture();
    let genesis = f.repo.shared_activation().unwrap().unwrap().genesis_id;
    let target = koru_store_core::scoped_content::Target {
        workspace: f.basis.workspace,
        resource: f.document,
        genesis,
    };
    let original = f
        .store
        .local_client()
        .prepare_local_read_publication(target.workspace, target.resource)
        .unwrap();

    active.store(false, std::sync::atomic::Ordering::SeqCst);
    f.store
        .set_local_access(koru_store_core::shared_local::LocalAccess {
            authority: std::sync::Arc::new(LocalAuthority(std::sync::Arc::new(
                std::sync::atomic::AtomicBool::new(true),
            ))),
            member: std::sync::Arc::new(LocalActor(f.basis.actor.clone())),
        });
    let mut client = f.store.local_client();
    let restored = client
        .prepare_local_read_publication(target.workspace, target.resource)
        .unwrap();
    assert!(original.same_reader(&restored));
    assert!(!original.same_original_shared_reader(&restored));

    let (fresh, size) = client
        .prepare_local_attachment_interest(target, fixture_hash())
        .unwrap();
    let fresh = fresh.check_interest(&Extract).unwrap();
    assert!(
        client
            .publish_local_attachment_interest::<()>(&original, fresh, size, |_, _| {
                panic!("queued work must not borrow the restored access epoch");
            })
            .is_err()
    );
    let (fresh, size) = client
        .prepare_local_attachment_interest(target, fixture_hash())
        .unwrap();
    let fresh = fresh.check_interest(&Extract).unwrap();
    assert_eq!(
        client
            .publish_local_attachment_interest(&restored, fresh, size, |_, size| size)
            .unwrap(),
        size
    );
}

#[test]
fn original_attachment_stream_cannot_publish_eof_after_local_revocation() {
    let (mut f, active) = local_fixture();
    let target = koru_store_core::scoped_content::Target {
        workspace: f.basis.workspace,
        resource: f.document,
        genesis: f.repo.shared_activation().unwrap().unwrap().genesis_id,
    };
    let mut client = f.store.local_client();
    let original = client
        .prepare_local_read_publication(target.workspace, target.resource)
        .unwrap();
    let terminal = client
        .prepare_original_local_shared_blob(
            &original,
            target,
            fixture_hash(),
            BlobRequest::Presence,
        )
        .unwrap()
        .read(&Objects(true), &Extract);
    active.store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(
        client
            .publish_local_shared_blob::<()>(terminal, |_| {
                panic!("the original stream must not emit its terminal marker");
            })
            .is_err()
    );
}

#[test]
fn shared_attachment_writer_reserves_one_original_binding_barrier() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    struct NonRecursive {
        active: LocalAuthority,
        entered: AtomicBool,
    }
    impl Authority for NonRecursive {
        fn verify_history(
            &self,
            w: WorkspaceId,
            a: &Actor,
            bytes: &[u8],
            sig: &[u8],
        ) -> Result<()> {
            self.active.verify_history(w, a, bytes, sig)
        }
        fn check_current(&self, w: WorkspaceId, a: &Actor) -> Result<()> {
            self.active.check_current(w, a)
        }
        fn check_activation(&self, basis: &ActivationBasis) -> Result<()> {
            self.active.check_activation(basis)
        }
        fn with_current(
            &self,
            w: WorkspaceId,
            a: &Actor,
            effect: &mut dyn FnMut() -> Result<()>,
        ) -> Result<()> {
            if self.entered.swap(true, Ordering::SeqCst) {
                return Err(Error::bare(Code::Internal));
            }
            let answer = self.active.with_current(w, a, effect);
            self.entered.store(false, Ordering::SeqCst);
            answer
        }
    }

    let (mut f, active) = local_fixture();
    let receipt = f.repo.shared_activation().unwrap().unwrap();
    let target = koru_store_core::scoped_content::Target {
        workspace: f.basis.workspace,
        resource: f.document,
        genesis: receipt.genesis_id,
    };
    f.store
        .set_local_access(koru_store_core::shared_local::LocalAccess {
            authority: Arc::new(NonRecursive {
                active: LocalAuthority(active),
                entered: AtomicBool::new(false),
            }),
            member: Arc::new(LocalActor(f.basis.actor.clone())),
        });
    let plan = f
        .store
        .local_client()
        .prepare_local_attachment_upload(target, None)
        .unwrap();
    let receipt = plan
        .start()
        .unwrap()
        .write(b"new shared bytes")
        .unwrap()
        .finish()
        .unwrap();
    let supplied = f
        .store
        .local_client()
        .commit_local_attachment_upload(receipt, "image/png", None, at())
        .unwrap();
    assert!(supplied.became_available);
    assert_eq!(supplied.target.resource, f.document);
    assert_eq!(count(&f, "shared_attachment_local"), 2);
}

#[test]
fn shared_attachment_upload_cannot_publish_after_its_target_manifest_moves() {
    let (mut f, _) = local_fixture();
    let receipt = f.repo.shared_activation().unwrap().unwrap();
    let target = koru_store_core::scoped_content::Target {
        workspace: f.basis.workspace,
        resource: f.document,
        genesis: receipt.genesis_id,
    };
    let plan = f
        .store
        .local_client()
        .prepare_local_attachment_upload(target, None)
        .unwrap();
    let upload = plan
        .start()
        .unwrap()
        .write(b"a later upload")
        .unwrap()
        .finish()
        .unwrap();
    f.store
        .local_client()
        .rename_document_entry(target.workspace, target.resource, "Changed", at())
        .unwrap();
    assert_eq!(
        f.store
            .local_client()
            .commit_local_attachment_upload(upload, "image/png", None, at())
            .err()
            .unwrap()
            .code(),
        Code::IdempotencyConflict
    );
    assert_eq!(count(&f, "shared_attachment_local"), 1);
}

#[test]
fn shared_attachment_copy_requires_the_exact_current_source_reference_and_scope() {
    let (mut f, _) = local_fixture();
    let workspace = f.basis.workspace;
    let genesis = f.repo.shared_activation().unwrap().unwrap().genesis_id;
    let document = f
        .store
        .local_client()
        .documents(workspace)
        .unwrap()
        .into_iter()
        .find(|entry| entry.id != f.document && entry.kind == "page")
        .unwrap()
        .id;
    let source = AttachmentCopyLocation {
        workspace,
        document: f.document,
        genesis: Some(genesis),
    };
    let destination = AttachmentCopyLocation {
        workspace,
        document,
        genesis: Some(genesis),
    };
    let mut claimed_private = source;
    claimed_private.genesis = None;
    assert_eq!(
        f.store
            .local_client()
            .prepare_local_attachment_copy(claimed_private, destination, fixture_hash(), None)
            .err()
            .unwrap()
            .code(),
        Code::Forbidden
    );

    let plan = f
        .store
        .local_client()
        .prepare_local_attachment_copy(source, destination, fixture_hash(), None)
        .unwrap();
    let copy = plan.verify(&Extract).unwrap();
    let result = f
        .store
        .local_client()
        .commit_local_attachment_copy(copy, at())
        .unwrap();
    assert!(result.became_available);
    assert_eq!(result.target.unwrap().resource, document);
    assert_eq!(count(&f, "shared_attachment_local"), 2);
    let proof: String = f
        .repo
        .connection
        .query_row(
            "SELECT source FROM shared_attachment_local WHERE resource_id=?1 AND hash=?2",
            params![document.to_storage(), fixture_hash().as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(proof, "copied");

    let stale = f
        .store
        .local_client()
        .prepare_local_attachment_copy(source, destination, fixture_hash(), None)
        .unwrap()
        .verify(&Extract)
        .unwrap();
    let before = f.source.oplog_vv();
    let text = f.source.get_text("body");
    text.delete(0, text.len_unicode()).unwrap();
    super::super::collaboration::append(
        &f.repo.connection,
        &koru_store_core::ports::UpdateBatch {
            document: f.document,
            updates: vec![f.source.export(loro::ExportMode::updates(&before)).unwrap()],
            version_vector: f.source.oplog_vv().encode(),
            frontiers: f.source.oplog_frontiers().encode(),
            received_at: at(),
            origins: vec![UpdateOrigin::Store],
        },
    )
    .unwrap();
    assert_eq!(
        f.store
            .local_client()
            .commit_local_attachment_copy(stale, at())
            .err()
            .unwrap()
            .code(),
        Code::IdempotencyConflict
    );
    assert_eq!(count(&f, "shared_attachment_local"), 2);
}

#[test]
fn shared_attachment_file_creation_rolls_back_the_complete_file_and_replays_idempotently() {
    use super::super::shared_local::{FAIL_LOCAL_COMMIT, FailPoint};

    struct FileSeed;
    impl ReferenceExtractor for FileSeed {
        fn extract(&self, _: &str, doc: loro::LoroDoc) -> Result<Vec<String>> {
            Ok(vec![doc.get_text("file").to_string()])
        }
    }

    let (mut f, active) = local_fixture();
    let workspace = f.basis.workspace;
    let genesis = f.repo.shared_activation().unwrap().unwrap().genesis_id;
    let prepare = |fixture: &mut Fixture, key: &str, bytes: &[u8], wrong: bool| {
        let intent = AttachmentFileIntent {
            name: "report.pdf".into(),
            mime: "application/pdf".into(),
            parent: None,
            index: None,
            idempotency_key: key.into(),
        };
        let plan = fixture
            .store
            .local_client()
            .prepare_local_attachment_file(workspace, genesis, intent, None)
            .unwrap();
        let upload = plan
            .start()
            .unwrap()
            .write(bytes)
            .unwrap()
            .finish()
            .unwrap();
        let (_, _, hash) = upload.file_seed().unwrap();
        let seed = loro::LoroDoc::new();
        seed.get_text("file")
            .insert(
                0,
                if wrong {
                    "different hash"
                } else {
                    hash.as_str()
                },
            )
            .unwrap();
        upload.validate_file_seed(
            seed.export(loro::ExportMode::all_updates()).unwrap(),
            &FileSeed,
        )
    };

    let rows = |f: &Fixture| {
        [
            count(f, "loro_documents"),
            count(f, "resource_descriptors"),
            count(f, "blobs"),
            count(f, "shared_attachment_local"),
            count(f, "document_creations"),
        ]
    };
    let before = rows(&f);
    assert_eq!(
        prepare(&mut f, "wrong seed", b"file contents", true)
            .err()
            .unwrap()
            .code(),
        Code::CrdtRejected
    );
    assert_eq!(rows(&f), before);

    let complete = prepare(&mut f, "same request", b"file contents", false).unwrap();
    FAIL_LOCAL_COMMIT.with(|slot| slot.set(Some(FailPoint::AfterDescriptors)));
    let aborted = f
        .store
        .local_client()
        .commit_local_attachment_file(complete, at());
    FAIL_LOCAL_COMMIT.with(|slot| slot.set(None));
    assert_eq!(aborted.err().unwrap().code(), Code::StorageFailed);
    assert_eq!(rows(&f), before);
    assert!(
        f.store
            .local_client()
            .documents(workspace)
            .unwrap()
            .iter()
            .all(|entry| entry.title != "report.pdf")
    );

    let complete = prepare(&mut f, "same request", b"file contents", false).unwrap();
    let first = f
        .store
        .local_client()
        .commit_local_attachment_file(complete, at())
        .unwrap();
    assert!(!first.creation.replayed);
    let committed = rows(&f);
    let repeat = prepare(&mut f, "same request", b"file contents", false).unwrap();
    let replay = f
        .store
        .local_client()
        .commit_local_attachment_file(repeat, at())
        .unwrap();
    assert!(replay.creation.replayed);
    assert_eq!(replay.creation.document, first.creation.document);
    assert_eq!(replay.blob.hash, first.blob.hash);
    let entries = f.store.local_client().documents(workspace).unwrap();
    let entry = entries
        .iter()
        .find(|entry| entry.id == replay.creation.document)
        .unwrap();
    assert_eq!(entry.mime.as_deref(), Some("application/pdf"));
    assert_eq!(rows(&f), committed);

    let conflict = prepare(&mut f, "same request", b"other contents", false).unwrap();
    assert_eq!(
        f.store
            .local_client()
            .commit_local_attachment_file(conflict, at())
            .err()
            .unwrap()
            .code(),
        Code::IdempotencyConflict
    );
    let stale = prepare(&mut f, "new after move", b"file contents", false).unwrap();
    f.store
        .local_client()
        .rename_document_entry(workspace, f.document, "Renamed while staging", at())
        .unwrap();
    assert_eq!(
        f.store
            .local_client()
            .commit_local_attachment_file(stale, at())
            .err()
            .unwrap()
            .code(),
        Code::IdempotencyConflict
    );
    let revoked = prepare(&mut f, "new after revoke", b"file contents", false).unwrap();
    active.store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(
        f.store
            .local_client()
            .commit_local_attachment_file(revoked, at())
            .is_err()
    );
    assert_eq!(rows(&f), committed);
}

#[test]
fn shared_attachment_cross_workspace_copy_requires_original_source_authority_and_proof() {
    let (mut f, active) = local_fixture();
    let workspace = f.basis.workspace;
    let genesis = f.repo.shared_activation().unwrap().unwrap().genesis_id;
    let source = AttachmentCopyLocation {
        workspace,
        document: f.document,
        genesis: Some(genesis),
    };
    let other = f
        .store
        .create_workspace(f.basis.actor.profile, "Private target", at())
        .unwrap()
        .id;
    let document = f
        .store
        .create_document(other, "Target", "page", None, None, at())
        .unwrap()
        .0;
    let target = AttachmentCopyLocation {
        workspace: other,
        document,
        genesis: None,
    };
    let copy = f
        .store
        .local_client()
        .prepare_local_attachment_copy(source, target, fixture_hash(), None)
        .unwrap()
        .verify(&Extract)
        .unwrap();
    active.store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(
        f.store
            .local_client()
            .commit_local_attachment_copy(copy, at())
            .is_err()
    );
    active.store(true, std::sync::atomic::Ordering::SeqCst);
    f.repo
        .connection
        .execute("DELETE FROM shared_attachment_local", [])
        .unwrap();
    assert!(koru_store_core::ports::BlobStore::has(&UploadObjects, &fixture_hash()).unwrap());
    assert!(f.repo.blob(&fixture_hash()).unwrap().is_some());
    assert_eq!(
        f.store
            .local_client()
            .prepare_local_attachment_copy(source, target, fixture_hash(), None)
            .err()
            .unwrap()
            .code(),
        Code::Forbidden
    );
}

#[test]
fn deferred_attachment_requires_the_original_writer_membership_before_staging() {
    let (mut f, _) = local_fixture();
    let workspace = f.basis.workspace;
    let basis = f
        .store
        .local_client()
        .local_sharing(workspace)
        .unwrap()
        .unwrap()
        .publication_basis
        .unwrap();
    let mut stale = basis.clone();
    stale.membership = Expected {
        generation: Generation::Granted(FactId([93; 32])),
        predecessor: Some(FactId([94; 32])),
    };
    let target = koru_store_core::scoped_content::Target {
        workspace,
        resource: f.document,
        genesis: basis.genesis,
    };
    let endpoint = AttachmentCopyLocation {
        workspace,
        document: f.document,
        genesis: Some(basis.genesis),
    };
    let intent = || AttachmentFileIntent {
        name: "deferred.pdf".into(),
        mime: "application/pdf".into(),
        parent: None,
        index: None,
        idempotency_key: "deferred original admission".into(),
    };
    let mut client = f.store.local_client();
    assert_eq!(
        client
            .prepare_local_attachment_upload(target, Some(&stale))
            .err()
            .unwrap()
            .code(),
        Code::Forbidden
    );
    assert_eq!(
        client
            .prepare_local_attachment_file(workspace, basis.genesis, intent(), Some(&stale))
            .err()
            .unwrap()
            .code(),
        Code::Forbidden
    );
    assert_eq!(
        client
            .prepare_local_attachment_copy(endpoint, endpoint, fixture_hash(), Some(&stale))
            .err()
            .unwrap()
            .code(),
        Code::Forbidden
    );
    assert!(
        client
            .prepare_local_attachment_upload(target, Some(&basis))
            .is_ok()
    );
    assert!(
        client
            .prepare_local_attachment_file(workspace, basis.genesis, intent(), Some(&basis))
            .is_ok()
    );
    assert!(
        client
            .prepare_local_attachment_copy(endpoint, endpoint, fixture_hash(), Some(&basis))
            .is_ok()
    );
}
