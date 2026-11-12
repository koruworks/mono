// SPDX-License-Identifier: MPL-2.0

//! Real catalog/workspace publication in named memory. Only the protected key
//! and host attempt fence are test inputs; neither persistence owner is fake.
use super::{root_catalog::Root, *};
use koru_device::DeviceSigningKey;
use koru_store_core::creation::{
    Allocation, Disposition, Intent, ProfileFields, PublicationAuthority, Request, Retry, Seal,
    WorkspaceFields,
};
use koru_store_core::profile_units::binding::DeviceIdentity;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

struct Permit {
    allocation: Allocation,
    active: AtomicBool,
    before: Mutex<Option<Box<dyn FnOnce() + Send>>>,
}
impl Permit {
    fn new(seal: &Seal) -> Self {
        Self {
            allocation: seal.allocation.clone(),
            active: AtomicBool::new(true),
            before: Mutex::new(None),
        }
    }
}
impl PublicationAuthority for Permit {
    fn with_current(
        &self,
        allocation: &Allocation,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        if let Some(before) = self.before.lock().unwrap().take() {
            before();
        }
        if !self.active.load(Ordering::SeqCst) || allocation != &self.allocation {
            return Err(Error::bare(Code::CreationUnavailable));
        }
        effect()
    }
}

fn issued(profile: ProfileId, welcome: bool) -> (Request, Seal, Permit) {
    let key = DeviceSigningKey::from_secret_bytes([31; 32]);
    let issuer = DeviceIdentity {
        device: *uuid::Uuid::new_v4().as_bytes(),
        public_key: *key.public_key().as_bytes(),
        endpoint: [32; 32],
    };
    let request = Request {
        retry: Retry {
            operation: uuid::Uuid::new_v4(),
            issuer,
        },
        intent: Intent {
            profile,
            welcome: welcome.then(|| ProfileFields {
                name: "Personal".into(),
                collaboration_display_name: Some("Person".into()),
                locale: "und".into(),
                purpose: Some("Notes".into()),
                avatar: Some("color:blue".into()),
                icon: None,
                color: None,
            }),
            workspace: WorkspaceFields {
                name: "First".into(),
                icon: Some("house".into()),
                color: Some("blue".into()),
            },
        },
    };
    let allocation = Allocation {
        operation: request.retry.operation,
        issuer,
        request_digest: request.intent.digest().unwrap(),
        workspace: WorkspaceId::new(),
        manifest: DocumentId::new(),
        placement: uuid::Uuid::new_v4(),
        created_at_ms: at().millis(),
    };
    let signature = key
        .sign_message(&allocation.canonical().unwrap())
        .as_bytes()
        .to_vec();
    let seal = Seal {
        allocation,
        signature,
    };
    let permit = Permit::new(&seal);
    (request, seal, permit)
}

fn finish(
    f: &mut Root,
    request: &Request,
    seal: &Seal,
    permit: &Permit,
) -> Result<koru_store_core::creation::Published> {
    let basis = f.store.begin_workspace_creation(&request.intent)?;
    f.store
        .complete_workspace_creation(basis, request, seal, permit)
}

fn retained(f: &Root, seal: &Seal) -> SqliteWorkspace {
    f.backend
        .open_existing_workspace(seal.allocation.workspace)
        .unwrap()
}

#[test]
fn actual_welcome_publication_restart_and_renamed_exact_retry_preserve_identity_and_content() {
    let mut f = Root::new();
    let (request, seal, permit) = issued(ProfileId::new(), true);
    let created = finish(&mut f, &request, &seal, &permit).unwrap();
    assert_eq!(created.disposition, Disposition::Created);
    assert_eq!(created.profile.as_ref().unwrap().id, request.intent.profile);
    assert_eq!(created.workspace.id, seal.allocation.workspace);
    // The Agent anchors a Profile it created by this equality (collaboration
    // W1): a completed Welcome creation's Profile is listed with exactly the
    // seal's creation time.
    assert_eq!(
        created.profile.as_ref().unwrap().created_at.millis(),
        seal.allocation.created_at_ms
    );
    assert!(
        f.store
            .profiles()
            .unwrap()
            .iter()
            .any(|profile| profile.id == request.intent.profile
                && profile.created_at.millis() == seal.allocation.created_at_ms)
    );
    assert_eq!(f.store.take_committed().len(), 1);
    let (document, _) = f
        .store
        .create_document(created.workspace.id, "Retained", "page", None, None, at())
        .unwrap();
    f.store
        .rename_workspace(created.workspace.id, "Renamed workspace", at())
        .unwrap();
    f.store
        .rename_profile(request.intent.profile, "Renamed Profile")
        .unwrap();
    f.store.take_committed();
    f.restart();
    let replay = finish(&mut f, &request, &seal, &permit).unwrap();
    assert_eq!(replay.disposition, Disposition::Replayed);
    assert_eq!(replay.workspace.name, "Renamed workspace");
    assert_eq!(replay.profile.unwrap().name, "Renamed Profile");
    assert!(f.store.take_committed().is_empty());
    assert!(
        f.store
            .documents(replay.workspace.id)
            .unwrap()
            .iter()
            .any(|entry| entry.id == document)
    );
    let unit = koru_store_core::root_catalog::WorkspaceCatalogUnit::from_snapshot(
        &f.unit(replay.workspace.id).unwrap().snapshot,
        replay.workspace.id,
        7,
    )
    .unwrap();
    assert_eq!(unit.creation_seal().unwrap(), Some(seal.clone()));
    let mut changed = request.clone();
    changed.intent.welcome.as_mut().unwrap().avatar = Some("color:red".into());
    assert_eq!(
        finish(&mut f, &changed, &seal, &permit).unwrap_err().code,
        Code::IdempotencyConflict
    );
    assert!(f.backend.0.deleted.borrow().is_empty());
}

/// A Welcome issuance for a Profile that already exists here (one that
/// arrived by sync, say) never completes, and the existing Profile keeps its
/// own creation time, so the Agent cannot mistake it for one it created.
#[test]
fn a_welcome_issuance_for_an_existing_profile_never_takes_its_creation_time() {
    let mut f = Root::new();
    let earlier = Timestamp::from_millis(at().millis() - 5);
    let existing = f
        .store
        .create_profile(
            "Synced",
            None,
            None,
            koru_store_core::Locale::default(),
            earlier,
        )
        .unwrap()
        .id;
    let (request, seal, permit) = issued(existing, true);
    assert_eq!(
        finish(&mut f, &request, &seal, &permit).unwrap_err().code,
        Code::ProfileExists
    );
    let listed = f
        .store
        .profiles()
        .unwrap()
        .into_iter()
        .find(|profile| profile.id == existing)
        .unwrap();
    assert_eq!(listed.created_at, earlier);
    assert_ne!(listed.created_at.millis(), seal.allocation.created_at_ms);
}

#[test]
fn concurrent_captured_welcome_has_one_created_result_and_replays_actual_winner() {
    let mut f = Root::new();
    let (request, seal, permit) = issued(ProfileId::new(), true);
    let stale = f.store.begin_workspace_creation(&request.intent).unwrap();
    let mut other = Store::open(f.catalog(), f.backend.clone()).unwrap();
    let basis = other.begin_workspace_creation(&request.intent).unwrap();
    assert_eq!(
        other
            .complete_workspace_creation(basis, &request, &seal, &permit)
            .unwrap()
            .disposition,
        Disposition::Created
    );
    let replay = f
        .store
        .complete_workspace_creation(stale, &request, &seal, &permit)
        .unwrap();
    assert_eq!(replay.disposition, Disposition::Replayed);
    assert_eq!(f.count("SELECT COUNT(*) FROM workspaces"), 1);
    assert_eq!(f.count("SELECT COUNT(*) FROM profiles"), 1);
    assert!(f.store.take_committed().is_empty());
}

#[test]
fn all_catalog_insert_faults_and_actual_commit_failure_retain_preparation_for_exact_retry() {
    for table in [
        "profiles",
        "profile_identity_crdts",
        "profile_private_crdts",
        "workspaces",
        "document_locations",
        "local_transport_modes",
        "root_catalog_units",
    ] {
        let mut f = Root::new();
        let (request, seal, permit) = issued(ProfileId::new(), true);
        f.fail_on(&format!("BEFORE INSERT ON {table}"));
        assert!(finish(&mut f, &request, &seal, &permit).is_err(), "{table}");
        assert_eq!(f.count("SELECT COUNT(*) FROM profiles"), 0);
        assert_eq!(f.count("SELECT COUNT(*) FROM workspaces"), 0);
        let repo = retained(&f, &seal);
        let original = repo.updates_after(seal.allocation.manifest, None).unwrap();
        assert_eq!(original.len(), 1);
        assert!(f.backend.0.deleted.borrow().is_empty());
        f.recover();
        assert_eq!(
            finish(&mut f, &request, &seal, &permit)
                .unwrap()
                .disposition,
            Disposition::Created
        );
        assert_eq!(
            repo.updates_after(seal.allocation.manifest, None).unwrap(),
            original
        );
    }
    let mut f = Root::new();
    let (request, seal, permit) = issued(ProfileId::new(), true);
    f.control.execute_batch("CREATE TABLE commit_parent(id INTEGER PRIMARY KEY);
        CREATE TABLE commit_child(id INTEGER REFERENCES commit_parent(id) DEFERRABLE INITIALLY DEFERRED);
        CREATE TRIGGER fail AFTER INSERT ON workspaces BEGIN INSERT INTO commit_child VALUES(1); END;").unwrap();
    let error = finish(&mut f, &request, &seal, &permit).unwrap_err();
    assert!(error.message().contains("FOREIGN KEY"), "{error:?}");
    assert_eq!(f.count("SELECT COUNT(*) FROM commit_child"), 0);
    assert_eq!(f.count("SELECT COUNT(*) FROM workspaces"), 0);
    assert_eq!(
        retained(&f, &seal)
            .update_count(seal.allocation.manifest)
            .unwrap(),
        1
    );
    f.recover();
    assert_eq!(
        finish(&mut f, &request, &seal, &permit)
            .unwrap()
            .disposition,
        Disposition::Created
    );
}

#[test]
fn stale_attempt_after_preparation_never_publishes_and_normal_retry_reuses_exact_bytes() {
    let mut f = Root::new();
    let owner = f.profile("Owner");
    let (request, seal, permit) = issued(owner, false);
    permit.active.store(false, Ordering::SeqCst);
    assert_eq!(
        finish(&mut f, &request, &seal, &permit).unwrap_err().code,
        Code::CreationUnavailable
    );
    let repo = retained(&f, &seal);
    let original = repo.updates_after(seal.allocation.manifest, None).unwrap();
    assert_eq!(f.count("SELECT COUNT(*) FROM workspaces"), 0);
    assert!(f.store.take_committed().is_empty());
    // A current attempt after an ordinary restart may reuse the stable seal.
    f.restart();
    assert_eq!(
        finish(&mut f, &request, &seal, &Permit::new(&seal))
            .unwrap()
            .disposition,
        Disposition::Created
    );
    assert_eq!(
        repo.updates_after(seal.allocation.manifest, None).unwrap(),
        original
    );
}

#[test]
fn profile_delete_and_local_removal_at_publication_boundary_refuse_without_cleanup() {
    for local in [false, true] {
        let mut f = Root::new();
        let owner = f.profile("Owner");
        let (request, seal, permit) = issued(owner, false);
        let name = f.catalog.clone();
        *permit.before.lock().unwrap() = Some(Box::new(move || {
            let mut other = Store::open(
                SqliteCatalog::in_named_memory(&name).unwrap(),
                SqliteBackend::in_memory(),
            )
            .unwrap();
            if local {
                let mark = other
                    .begin_profile_removal(
                        owner,
                        koru_store_core::profile_removal::RemovalKind::Local,
                        at(),
                    )
                    .unwrap();
                other
                    .remove_profile_local(owner, Some(mark.attempt), at())
                    .unwrap();
            } else {
                let preview = other.profile_deletion_preview(owner).unwrap();
                other.delete_profile(owner, &preview, at()).unwrap();
            }
        }));
        assert!(finish(&mut f, &request, &seal, &permit).is_err());
        assert_eq!(f.count("SELECT COUNT(*) FROM workspaces"), 0);
        assert_eq!(
            retained(&f, &seal)
                .update_count(seal.allocation.manifest)
                .unwrap(),
            1
        );
        assert!(f.backend.0.deleted.borrow().is_empty());
    }
}

#[test]
fn original_profile_rename_and_later_workspace_move_preserve_current_replay_projection() {
    let mut f = Root::new();
    let owner = f.profile("Owner");
    let destination = f.profile("Destination");
    let (request, seal, permit) = issued(owner, false);
    let basis = f.store.begin_workspace_creation(&request.intent).unwrap();
    let mut other = Store::open(f.catalog(), f.backend.clone()).unwrap();
    other
        .rename_profile(owner, "Changed while awaiting Agent")
        .unwrap();
    assert_eq!(
        f.store
            .complete_workspace_creation(basis, &request, &seal, &permit)
            .unwrap()
            .disposition,
        Disposition::Created
    );
    f.store
        .move_workspace(seal.allocation.workspace, destination)
        .unwrap();
    let replay = finish(&mut f, &request, &seal, &permit).unwrap();
    assert_eq!(replay.workspace.owner, destination);
    assert_eq!(replay.disposition, Disposition::Replayed);
    f.store
        .delete_workspace(seal.allocation.workspace, at())
        .unwrap();
    assert!(finish(&mut f, &request, &seal, &permit).is_err());
    assert_eq!(f.count("SELECT COUNT(*) FROM workspaces"), 1);
    assert!(
        f.store
            .workspace_including_deleted(seal.allocation.workspace)
            .unwrap()
            .deleted_at
            .is_some()
    );
    let expiry = Timestamp::from_millis(at().millis() + koru_store_core::TRASH_RETENTION_MS);
    assert_eq!(
        f.store.purge_deleted(expiry).unwrap().purged,
        vec![seal.allocation.workspace]
    );
    let root_after_purge = f.unit(seal.allocation.workspace).unwrap();
    assert!(finish(&mut f, &request, &seal, &permit).is_err());
    assert_eq!(f.count("SELECT COUNT(*) FROM workspaces"), 0);
    assert_eq!(
        f.unit(seal.allocation.workspace).unwrap().snapshot,
        root_after_purge.snapshot
    );
    assert!(
        f.backend
            .open_existing_workspace(seal.allocation.workspace)
            .is_err()
    );
}

#[test]
fn published_retry_does_not_construct_missing_storage() {
    let mut f = Root::new();
    let owner = f.profile("Owner");
    let (request, seal, permit) = issued(owner, false);
    finish(&mut f, &request, &seal, &permit).unwrap();
    f.restart();
    f.backend
        .0
        .backend
        .delete_workspace(seal.allocation.workspace)
        .unwrap();
    assert!(finish(&mut f, &request, &seal, &permit).is_err());
    assert!(
        f.backend
            .open_existing_workspace(seal.allocation.workspace)
            .is_err()
    );
    assert_eq!(f.count("SELECT COUNT(*) FROM workspaces"), 1);
}

#[test]
fn actual_unpublished_manifest_corruption_is_not_blessed_by_valid_new_candidate() {
    for corruption in ["root", "field", "type", "pending", "index"] {
        let mut f = Root::new();
        let owner = f.profile("Owner");
        let (request, seal, permit) = issued(owner, false);
        permit.active.store(false, Ordering::SeqCst);
        assert!(finish(&mut f, &request, &seal, &permit).is_err());
        let repo = retained(&f, &seal);
        let original = repo
            .updates_after(seal.allocation.manifest, None)
            .unwrap()
            .remove(0);
        let doc = loro::LoroDoc::new();
        doc.import(&original.bytes).unwrap();
        let before = doc.oplog_vv();
        match corruption {
            "root" => {
                doc.get_map("unknown").insert("secret", "retained").unwrap();
            }
            "field" => {
                doc.get_map("meta").insert("future", "retained").unwrap();
            }
            "type" => {
                doc.get_map("meta").insert("icon", 17).unwrap();
            }
            "pending" => {
                doc.get_map("meta")
                    .insert("name", "Hidden pending change")
                    .unwrap();
            }
            "index" => {}
            _ => unreachable!(),
        }
        doc.commit();
        let bytes = doc
            .export(if corruption == "pending" {
                loro::ExportMode::updates(&before)
            } else {
                loro::ExportMode::all_updates()
            })
            .unwrap();
        repo.connection
            .execute(
                "UPDATE loro_updates SET update_bytes = ?1 WHERE document_id = ?2",
                params![bytes, seal.allocation.manifest.to_storage()],
            )
            .unwrap();
        let version = if corruption == "index" {
            loro::VersionVector::default().encode()
        } else {
            doc.oplog_vv().encode()
        };
        repo.connection
            .execute(
                "UPDATE loro_documents SET version_vector = ?1, frontiers = ?2 WHERE id = ?3",
                params![
                    version,
                    doc.oplog_frontiers().encode(),
                    seal.allocation.manifest.to_storage()
                ],
            )
            .unwrap();
        assert_eq!(
            finish(&mut f, &request, &seal, &Permit::new(&seal))
                .unwrap_err()
                .code,
            Code::CorruptState,
            "{corruption}"
        );
        assert_eq!(f.count("SELECT COUNT(*) FROM workspaces"), 0);
        assert_eq!(
            repo.updates_after(seal.allocation.manifest, None).unwrap()[0].bytes,
            bytes
        );
    }
}

#[test]
fn published_checkpoint_pending_tail_refuses_until_retained_ancestor_really_completes_it() {
    use koru_store_core::ports::{Checkpoint, UpdateBatch, UpdateOrigin};
    let mut f = Root::new();
    let owner = f.profile("Owner");
    let (request, seal, permit) = issued(owner, false);
    finish(&mut f, &request, &seal, &permit).unwrap();
    f.restart();
    let mut repo = retained(&f, &seal);
    let initial = repo
        .updates_after(seal.allocation.manifest, None)
        .unwrap()
        .remove(0);
    let source = loro::LoroDoc::new();
    source.import(&initial.bytes).unwrap();
    let base = source.oplog_vv();
    let mut peer = 1;
    while base.get(&peer).is_some() {
        peer += 1;
    }
    source.set_peer_id(peer).unwrap();
    source
        .get_map("meta")
        .insert("name", "Temporary ancestor")
        .unwrap();
    source.commit();
    let ancestor = source.export(loro::ExportMode::updates(&base)).unwrap();
    source.get_map("meta").insert("name", "First").unwrap();
    source.commit();
    // This legal update envelope includes the whole original manifest and a
    // later B operation, but omits B's ancestor. Checkpoints accept opaque
    // Loro bytes, so a snapshot re-export would hide the bug under test.
    let omit_ancestor = loro::VersionVector::from_iter([(peer, 1)]);
    let pending = source
        .export(loro::ExportMode::updates(&omit_ancestor))
        .unwrap();
    let visible = loro::LoroDoc::new();
    assert!(visible.import(&pending).unwrap().pending.is_some());
    assert_eq!(visible.oplog_vv(), base);
    assert_eq!(
        koru_store_core::Manifest::from_snapshot(&pending)
            .unwrap()
            .name()
            .as_deref(),
        Some("First")
    );
    let metadata = loro::LoroDoc::decode_import_blob_meta(&pending, false).unwrap();
    assert!(!base.includes_vv(&metadata.partial_end_vv));
    repo.commit_checkpoint(
        seal.allocation.manifest,
        &Checkpoint {
            seq: initial.seq,
            checksum: koru_store_core::lifecycle::checksum(&pending),
            snapshot: pending.clone(),
            version_vector: visible.oplog_vv().encode(),
            frontiers: visible.oplog_frontiers().encode(),
            created_at: at(),
        },
    )
    .unwrap();
    assert_eq!(
        finish(&mut f, &request, &seal, &permit).unwrap_err().code,
        Code::CorruptState
    );
    assert_eq!(
        repo.checkpoint(seal.allocation.manifest, initial.seq)
            .unwrap()
            .unwrap()
            .snapshot,
        pending
    );
    repo.commit_updates(&UpdateBatch {
        document: seal.allocation.manifest,
        updates: vec![ancestor],
        version_vector: source.oplog_vv().encode(),
        frontiers: source.oplog_frontiers().encode(),
        received_at: at(),
        origins: vec![UpdateOrigin::Store],
    })
    .unwrap();
    assert_eq!(
        finish(&mut f, &request, &seal, &permit)
            .unwrap()
            .disposition,
        Disposition::Replayed
    );
}
