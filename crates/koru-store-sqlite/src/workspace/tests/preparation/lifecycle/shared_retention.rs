// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::collaboration::*;
use koru_store_core::profile_units::ProfileUnitRef;
use koru_store_core::profile_units::binding::{
    BindingReference, DeviceIdentity, EdgeReference, GrantKind,
};

// Trusted fixture verifier, not a production key resolver. Signature behavior
// is exercised independently by koru-device's real-key tests.
struct Evidence;
impl Authority for Evidence {
    fn verify_history(
        &self,
        _: WorkspaceId,
        _: &Actor,
        message: &[u8],
        signature: &[u8],
    ) -> Result<()> {
        if signature == blake3::hash(message).as_bytes().repeat(2) {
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

fn activate(f: &mut Root, profile: ProfileId, workspace: WorkspaceId) -> ActivationReceipt {
    // Retain an immutable locator as well as the name. This fixture verifier
    // is trusted independently; the locator itself never grants authority.
    f.store
        .retain_profile_binding_reference(&reference(profile))
        .unwrap();
    let genesis = prepare(&mut f.store, profile, workspace);
    f.store
        .activate_shared_workspace(&genesis, &Evidence, at())
        .unwrap()
}

fn prepare(
    store: &mut Store<SqliteCatalog, FaultBackend>,
    profile: ProfileId,
    workspace: WorkspaceId,
) -> SignedGenesis {
    let binding = reference(profile).id().unwrap();
    let body = store
        .prepare_shared_activation(
            ActivationBasis {
                workspace,
                authority_id: [9; 32],
                actor: Actor {
                    profile,
                    device: [1; 16],
                    binding,
                },
            },
            [3; 16],
            DocumentId::new(),
            &Evidence,
            at(),
        )
        .unwrap();
    let signature = blake3::hash(&SignedGenesis::signing_bytes(&body).unwrap())
        .as_bytes()
        .repeat(2);
    SignedGenesis { body, signature }
}

fn second_store(f: &Root) -> Store<SqliteCatalog, FaultBackend> {
    Store::open(f.catalog(), f.backend.clone()).unwrap()
}

fn reference(profile: ProfileId) -> BindingReference {
    BindingReference::device_chain(
        profile,
        DeviceIdentity {
            device: [1; 16],
            public_key: [5; 32],
            endpoint: [6; 32],
        },
        DeviceIdentity {
            device: [0; 16],
            public_key: [3; 32],
            endpoint: [4; 32],
        },
        vec![EdgeReference {
            forward_kind: GrantKind::Profile,
            reverse_kind: GrantKind::Profile,
            relationship: [7; 16],
            forward_grant: [8; 16],
            reverse_grant: [9; 16],
        }],
    )
    .unwrap()
}

#[test]
fn pending_manifest_is_retained_until_its_missing_ancestor_arrives() {
    let mut f = Root::new();
    let profile = f.profile("Owner");
    let workspace = f
        .store
        .create_workspace(profile, "Private", at())
        .unwrap()
        .id;
    let genesis = prepare(&mut f.store, profile, workspace);
    let manifest = genesis.body.manifest;
    let source = loro::LoroDoc::new();
    source
        .import(&f.store.snapshot(workspace, manifest).unwrap())
        .unwrap();
    source.set_peer_id(600).unwrap();
    let base = source.oplog_vv();
    source.get_map("meta").insert("icon", "ancestor").unwrap();
    source.commit();
    let ancestor = source.export(loro::ExportMode::updates(&base)).unwrap();
    let middle = source.oplog_vv();
    source.get_map("meta").insert("color", "pending").unwrap();
    source.commit();
    let pending = source.export(loro::ExportMode::updates(&middle)).unwrap();
    f.store
        .apply_update(
            workspace,
            manifest,
            pending,
            at(),
            koru_store_core::ports::UpdateOrigin::Store,
        )
        .unwrap();
    f.store.flush(workspace, manifest, at()).unwrap();
    let before = f.workspace_unit(workspace).version();
    assert!(
        f.store
            .profile_deletion_preview(profile)
            .unwrap()
            .targets
            .is_empty()
    );
    assert_eq!(
        f.store
            .delete_workspace(workspace, at())
            .unwrap_err()
            .code(),
        Code::ReadOnly
    );
    assert_eq!(f.workspace_unit(workspace).version(), before);
    f.store
        .apply_update(
            workspace,
            manifest,
            ancestor,
            at(),
            koru_store_core::ports::UpdateOrigin::Store,
        )
        .unwrap();
    f.store.flush(workspace, manifest, at()).unwrap();
    assert_eq!(
        f.store.profile_deletion_preview(profile).unwrap().targets,
        vec![workspace]
    );
    f.store.delete_workspace(workspace, at()).unwrap();
}

#[test]
fn new_private_target_while_waiting_invalidates_confirmed_profile_batch() {
    let mut f = Root::new();
    let profile = f.profile("Owner");
    let workspace = f
        .store
        .create_workspace(profile, "Existing", at())
        .unwrap()
        .id;
    let preview = f.store.profile_deletion_preview(profile).unwrap();
    let mut other = second_store(&f);
    *f.backend.0.before_reservation.borrow_mut() = Some(Box::new(move || {
        other
            .create_workspace(profile, "Arrived while waiting", at())
            .unwrap();
    }));
    assert_eq!(
        f.store
            .delete_profile(profile, &preview, at())
            .unwrap_err()
            .code(),
        Code::IdempotencyConflict
    );
    assert!(f.workspace_unit(workspace).is_live());
    assert!(f.profile_unit(profile).unwrap().is_live());
    assert_eq!(
        f.store
            .profile_deletion_preview(profile)
            .unwrap()
            .targets
            .len(),
        2
    );
}

#[test]
fn purge_intent_and_private_receipt_roll_back_together_before_bytes_are_deleted() {
    let mut f = Root::new();
    let profile = f.profile("Owner");
    let workspace = f
        .store
        .create_workspace(profile, "Private", at())
        .unwrap()
        .id;
    f.store.delete_workspace(workspace, at()).unwrap();
    let before = f.workspace_unit(workspace).version();
    f.fail_on(
        "BEFORE INSERT ON store_state WHEN NEW.key LIKE 'root_catalog.verified_private_purge.%'",
    );
    let result = f.store.purge_deleted(after_retention(at())).unwrap();
    assert!(result.purged.is_empty());
    assert_eq!(result.pending, vec![(workspace, Code::StorageFailed)]);
    assert_eq!(f.workspace_unit(workspace).version(), before);
    assert!(f.backend.0.deleted.borrow().is_empty());
    assert!(
        f.catalog()
            .state(&format!("root_catalog.verified_private_purge.{workspace}"))
            .unwrap()
            .is_none()
    );
    f.recover();
    f.restart();
    assert_eq!(
        f.store.purge_deleted(after_retention(at())).unwrap().purged,
        vec![workspace]
    );
}

#[test]
fn missing_bytes_retry_requires_exact_scope_workspace_and_root_receipt() {
    for field in ["scope", "workspace", "root_version", "purges"] {
        let mut f = Root::new();
        let profile = f.profile("Owner");
        let workspace = f
            .store
            .create_workspace(profile, "Private", at())
            .unwrap()
            .id;
        f.store.delete_workspace(workspace, at()).unwrap();
        f.fail_on("BEFORE DELETE ON workspaces");
        assert_eq!(
            f.store
                .purge_deleted(after_retention(at()))
                .unwrap()
                .pending,
            vec![(workspace, Code::StorageFailed)]
        );
        assert!(matches!(
            f.backend.inspect_workspace_retention(workspace),
            koru_store_core::service::WorkspaceRetentionInspection::Missing
        ));
        let key = format!("root_catalog.verified_private_purge.{workspace}");
        let original = f.catalog().state(&key).unwrap().unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&original).unwrap();
        value[field] = match field {
            "scope" => serde_json::to_value(UserScopeId::new()).unwrap(),
            "workspace" => serde_json::to_value(WorkspaceId::new()).unwrap(),
            "root_version" => {
                serde_json::to_value(loro::VersionVector::default().encode()).unwrap()
            }
            _ => serde_json::json!([]),
        };
        f.control
            .execute(
                "UPDATE store_state SET value = ?1 WHERE key = ?2",
                rusqlite::params![value.to_string(), key],
            )
            .unwrap();
        f.recover();
        f.restart();
        assert_eq!(
            f.store.purge_deleted(after_retention(at())).unwrap().held,
            vec![(workspace, PurgeHold::UnknownAuthority)],
            "{field}"
        );
        f.control
            .execute(
                "UPDATE store_state SET value = ?1 WHERE key = ?2",
                rusqlite::params![original, key],
            )
            .unwrap();
        assert_eq!(
            f.store.purge_deleted(after_retention(at())).unwrap().purged,
            vec![workspace]
        );
    }
}

#[test]
fn unsupported_or_inconsistent_storage_is_excluded_and_held_without_repair() {
    for corruption in ["future", "orphan"] {
        let mut f = Root::new();
        let profile = f.profile("Owner");
        let workspace = f
            .store
            .create_workspace(profile, "Unknown", at())
            .unwrap()
            .id;
        let repo = f.backend.open_workspace(workspace).unwrap();
        match corruption {
            "future" => repo
                .connection
                .execute_batch(&format!(
                    "PRAGMA user_version = {};",
                    koru_store_core::version::WORKSPACE_SCHEMA_VERSION + 1
                ))
                .unwrap(),
            _ => {
                repo.connection
                    .execute("UPDATE loro_documents SET kind = 'governance'", [])
                    .unwrap();
            }
        }
        assert!(
            f.store
                .profile_deletion_preview(profile)
                .unwrap()
                .targets
                .is_empty()
        );
        assert_eq!(
            f.store
                .delete_workspace(workspace, at())
                .unwrap_err()
                .code(),
            Code::ReadOnly
        );
        let preview = f.store.profile_deletion_preview(profile).unwrap();
        f.store.delete_profile(profile, &preview, at()).unwrap();
        assert!(f.workspace_unit(workspace).is_live());
        assert!(f.backend.0.deleted.borrow().is_empty());
        assert!(matches!(
            f.backend.inspect_workspace_retention(workspace),
            koru_store_core::service::WorkspaceRetentionInspection::Unavailable(_)
        ));
    }
}

#[test]
fn activation_winning_before_deletion_reservation_preserves_workspace_and_profile() {
    let mut f = Root::new();
    let profile = f.profile("Owner");
    let workspace = f
        .store
        .create_workspace(profile, "Workspace", at())
        .unwrap()
        .id;
    let preview = f.store.profile_deletion_preview(profile).unwrap();
    let mut other = second_store(&f);
    let genesis = prepare(&mut other, profile, workspace);
    *f.backend.0.before_reservation.borrow_mut() = Some(Box::new(move || {
        other
            .activate_shared_workspace(&genesis, &Evidence, at())
            .unwrap();
    }));
    assert!(f.store.delete_profile(profile, &preview, at()).is_err());
    assert!(f.workspace_unit(workspace).is_live());
    assert!(f.profile_unit(profile).unwrap().is_live());
    assert!(
        f.backend
            .open_workspace(workspace)
            .unwrap()
            .shared_activation()
            .unwrap()
            .is_some()
    );
}

#[test]
fn restore_winning_before_purge_reservation_invalidates_captured_expiry() {
    let mut f = Root::new();
    let profile = f.profile("Owner");
    let workspace = f
        .store
        .create_workspace(profile, "Workspace", at())
        .unwrap()
        .id;
    f.store.delete_workspace(workspace, at()).unwrap();
    let mut other = second_store(&f);
    *f.backend.0.before_reservation.borrow_mut() = Some(Box::new(move || {
        other.restore_workspace(workspace).unwrap();
    }));
    let result = f.store.purge_deleted(after_retention(at())).unwrap();
    assert!(result.purged.is_empty());
    assert!(!result.pending.is_empty());
    assert!(f.workspace_unit(workspace).is_live());
    assert!(f.workspace_unit(workspace).purged().is_empty());
    assert!(f.backend.0.deleted.borrow().is_empty());
}

#[test]
fn deletion_or_purge_winning_after_activation_precheck_refuses_even_with_unchanged_manifest() {
    for purge in [false, true] {
        let mut f = Root::new();
        let profile = f.profile("Owner");
        let workspace = f
            .store
            .create_workspace(profile, "Workspace", at())
            .unwrap()
            .id;
        let genesis = prepare(&mut f.store, profile, workspace);
        let repo = f.backend.open_workspace(workspace).unwrap();
        // Root deletion is authoritative. Force its best-effort private
        // manifest hint to fail, so a manifest-VV CAS cannot mask this race.
        repo.connection.execute_batch("CREATE TRIGGER fail_hint BEFORE INSERT ON loro_updates BEGIN SELECT RAISE(ABORT, 'no hint'); END;").unwrap();
        let mut other = second_store(&f);
        crate::workspace::collaboration::BEFORE_ACTIVATION_LOCK.with(|slot| {
            *slot.borrow_mut() = Some(Box::new(move || {
                other.delete_workspace(workspace, at()).unwrap();
                if purge {
                    assert_eq!(
                        other.purge_deleted(after_retention(at())).unwrap().purged,
                        vec![workspace]
                    );
                }
            }));
        });
        assert!(
            f.store
                .activate_shared_workspace(&genesis, &Evidence, at())
                .is_err()
        );
        assert!(repo.shared_activation().unwrap().is_none());
        assert!(repo.resource_descriptors().unwrap().is_empty());
        let stored: Vec<u8> = repo
            .connection
            .query_row(
                "SELECT version_vector FROM loro_documents WHERE id = ?1",
                [genesis.body.manifest.to_storage()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            loro::VersionVector::decode(&stored).unwrap(),
            loro::VersionVector::decode(&genesis.body.manifest_version).unwrap()
        );
        assert!(!f.workspace_unit(workspace).is_live());
    }
}

#[test]
fn private_reservation_excludes_other_connection_activation_writer() {
    let mut f = Root::new();
    let profile = f.profile("Owner");
    let workspace = f
        .store
        .create_workspace(profile, "Workspace", at())
        .unwrap()
        .id;
    let mut other = second_store(&f);
    let genesis = prepare(&mut other, profile, workspace);
    let reservation = f.backend.reserve_private_workspace(workspace).unwrap();
    assert!(
        other
            .activate_shared_workspace(&genesis, &Evidence, at())
            .is_err()
    );
    drop(reservation);
    // The failed writer left no partial activation and can retry normally.
    other
        .activate_shared_workspace(&genesis, &Evidence, at())
        .unwrap();
}

/// **The former-copy reservation holds only the copy it was asked for.** It
/// is granted for a shared workspace whose activation receipt names exactly
/// the genesis the caller checked, and refused under any other genesis (the
/// id shared again since) and for a private workspace, which takes the
/// private reservation. While granted it holds the repository's one writer,
/// as the private one does: no other connection can write until it drops.
#[test]
fn former_copy_reservation_requires_the_checked_genesis_and_holds_the_writer() {
    let mut f = Root::new();
    let profile = f.profile("Owner");
    let workspace = f
        .store
        .create_workspace(profile, "Shared", at())
        .unwrap()
        .id;
    let private = f
        .store
        .create_workspace(profile, "Private", at())
        .unwrap()
        .id;
    let receipt = activate(&mut f, profile, workspace);
    assert_eq!(
        f.backend
            .reserve_former_copy(workspace, FactId([9; 32]))
            .err()
            .map(|error| error.code()),
        Some(Code::IdempotencyConflict),
        "reserved under a genesis the workspace does not have"
    );
    assert_eq!(
        f.backend
            .reserve_former_copy(private, receipt.genesis_id)
            .err()
            .map(|error| error.code()),
        Some(Code::ReadOnly),
        "a private workspace took the former-copy reservation"
    );
    let reservation = f
        .backend
        .reserve_former_copy(workspace, receipt.genesis_id)
        .unwrap();
    assert!(
        f.backend
            .reserve_former_copy(workspace, receipt.genesis_id)
            .is_err(),
        "a second writer reserved the copy while it was held"
    );
    drop(reservation);
    f.backend
        .reserve_former_copy(workspace, receipt.genesis_id)
        .expect("released on drop");
}

#[test]
fn profile_deletion_and_restart_purge_preserve_shared_authority_identity_and_personal_rows() {
    let mut f = Root::new();
    let profile = f.cloud_profile("Work");
    f.store
        .set_profile_collaboration_display_name(profile, "Ana")
        .unwrap();
    let private = f
        .store
        .create_workspace(profile, "Private", at())
        .unwrap()
        .id;
    let shared = f
        .store
        .create_workspace(profile, "Shared", at())
        .unwrap()
        .id;
    let (_, rule) = super::super::root_catalog::reminder_in(shared);
    f.store.create_reminder(profile, &rule).unwrap();
    let receipt = activate(&mut f, profile, shared);
    let identity = f
        .catalog()
        .profile_unit(ProfileUnitRef::Identity { profile })
        .unwrap()
        .unwrap()
        .snapshot;
    let descriptors = f
        .backend
        .open_workspace(shared)
        .unwrap()
        .resource_descriptors()
        .unwrap();
    let preview = f.store.profile_deletion_preview(profile).unwrap();
    assert_eq!(preview.targets, vec![private]);
    let batch = f.store.delete_profile(profile, &preview, at()).unwrap();
    assert_eq!(batch.targets.len(), 1);
    assert!(f.workspace_unit(shared).is_live());
    assert!(f.store.unassigned_workspaces().unwrap().iter().any(|row| row.workspace.id == shared && row.reason == UnassignedReason::ProfileDeleted));
    f.restart();
    let outcome = f.store.purge_deleted(after_retention(at())).unwrap();
    assert_eq!(outcome.purged, vec![private]);
    assert!(!f.backend.0.deleted.borrow().contains(&shared));
    let repo = f.backend.open_workspace(shared).unwrap();
    assert_eq!(repo.shared_activation().unwrap(), Some(receipt.clone()));
    assert_eq!(repo.resource_descriptors().unwrap(), descriptors);
    assert_eq!(
        f.catalog()
            .profile_unit(ProfileUnitRef::Identity { profile })
            .unwrap()
            .unwrap()
            .snapshot,
        identity
    );
    assert!(
        f.catalog()
            .workspace_personal_unit(f.scope(), shared)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        f.store
            .shared_governance_projection(shared, &Evidence)
            .unwrap()
            .members[&profile]
            .2,
        Some(Role::Owner)
    );
    assert!(
        f.store
            .profile_unit_snapshot(ProfileUnitRef::Identity { profile })
            .is_err(),
        "retention is not broad removed-Profile access"
    );
}

#[test]
fn changed_classification_invalidates_preview_and_legacy_delete_routes_refuse_before_mutation() {
    let mut f = Root::new();
    let profile = f.profile("Owner");
    let workspace = f
        .store
        .create_workspace(profile, "Workspace", at())
        .unwrap()
        .id;
    let preview = f.store.profile_deletion_preview(profile).unwrap();
    activate(&mut f, profile, workspace);
    assert_eq!(
        f.store
            .delete_profile(profile, &preview, at())
            .unwrap_err()
            .code(),
        Code::IdempotencyConflict
    );
    let before = f.workspace_unit(workspace).version();
    assert_eq!(
        f.store
            .delete_workspace(workspace, at())
            .unwrap_err()
            .code(),
        Code::ReadOnly
    );
    assert_eq!(
        f.store
            .delete_workspace_replacing(workspace, "unused", at())
            .unwrap_err()
            .code(),
        Code::ReadOnly
    );
    let mark = f
        .store
        .begin_profile_removal(
            profile,
            koru_store_core::profile_removal::RemovalKind::Local,
            at(),
        )
        .unwrap();
    assert_eq!(
        f.store
            .validate_workspace_removal(workspace, Some(mark.attempt))
            .unwrap_err()
            .code(),
        Code::ReadOnly
    );
    assert_eq!(
        f.store
            .delete_workspace_for_removal(workspace, mark.attempt, at())
            .unwrap_err()
            .code(),
        Code::ReadOnly
    );
    assert!(
        f.store
            .remove_profile_local(profile, Some(mark.attempt), at())
            .is_err()
    );
    assert!(
        f.store.profile_removal(profile).unwrap().is_some(),
        "cleanup must remain incomplete"
    );
    assert_eq!(f.workspace_unit(workspace).version(), before);
}

#[test]
fn old_shared_purge_evidence_is_held_before_personal_retirement_or_new_intent() {
    for already_purged in [false, true] {
        let mut f = Root::new();
        let profile = f.cloud_profile("Owner");
        let workspace = f
            .store
            .create_workspace(profile, "Shared", at())
            .unwrap()
            .id;
        let (_, rule) = super::super::root_catalog::reminder_in(workspace);
        f.store.create_reminder(profile, &rule).unwrap();
        let receipt = activate(&mut f, profile, workspace);
        let deletion = DeletionId::new();
        f.remote_unit_edit(workspace, |unit| {
            unit.record_deletion(deletion, &DeletionRecord::new(at().millis(), None))
                .unwrap();
            if already_purged {
                unit.record_purge(
                    deletion,
                    &koru_store_core::root_catalog::PurgeRecord {
                        at_ms: after_retention(at()).millis(),
                    },
                )
                .unwrap();
            }
        });
        let before = f.workspace_unit(workspace).version();
        f.restart();
        let outcome = f.store.purge_deleted(after_retention(at())).unwrap();
        assert_eq!(outcome.held, vec![(workspace, PurgeHold::SharedAuthority)]);
        assert_eq!(f.workspace_unit(workspace).version(), before);
        assert!(f.backend.0.deleted.borrow().is_empty());
        assert!(
            f.catalog()
                .workspace_personal_unit(f.scope(), workspace)
                .unwrap()
                .is_some()
        );
        assert_eq!(
            f.backend
                .open_workspace(workspace)
                .unwrap()
                .shared_activation()
                .unwrap(),
            Some(receipt)
        );
        assert!(
            f.catalog()
                .state(&format!("root_catalog.verified_private_purge.{workspace}"))
                .unwrap()
                .is_none()
        );
    }
}

#[test]
fn missing_storage_without_private_retry_receipt_is_retained_and_never_recreated() {
    let mut f = Root::new();
    let profile = f.profile("Owner");
    let workspace = f
        .store
        .create_workspace(profile, "Missing", at())
        .unwrap()
        .id;
    f.store.delete_workspace(workspace, at()).unwrap();
    f.backend.0.backend.delete_workspace(workspace).unwrap();
    let before = f.workspace_unit(workspace).version();
    let outcome = f.store.purge_deleted(after_retention(at())).unwrap();
    assert_eq!(outcome.held, vec![(workspace, PurgeHold::UnknownAuthority)]);
    assert_eq!(f.workspace_unit(workspace).version(), before);
    assert!(matches!(
        f.backend.inspect_workspace_retention(workspace),
        koru_store_core::service::WorkspaceRetentionInspection::Missing
    ));
}

#[test]
fn restore_to_keeps_shared_copy_identity_and_refuses_reparenting_before_mutation() {
    let mut f = Root::new();
    let profile = f.cloud_profile("Owner");
    let workspace = f
        .store
        .create_workspace(profile, "Shared", at())
        .unwrap()
        .id;
    let elsewhere = f.profile("Elsewhere");
    let receipt = activate(&mut f, profile, workspace);
    let deletion = DeletionId::new();
    f.remote_unit_edit(workspace, |unit| {
        unit.record_deletion(deletion, &DeletionRecord::new(at().millis(), None))
            .unwrap();
    });
    f.catalog()
        .set_workspace_deleted(workspace, Some(at()), &[])
        .unwrap();
    let before = f.workspace_unit(workspace).version();
    assert!(f.store.restore_workspace_to(workspace, elsewhere).is_err());
    assert_eq!(f.row(workspace).owner, profile);
    assert!(f.row(workspace).deleted_at.is_some());
    assert_eq!(f.workspace_unit(workspace).version(), before);

    let restored = f.store.restore_workspace_to(workspace, profile).unwrap();
    assert_eq!(restored.owner, profile);
    assert!(restored.deleted_at.is_none());
    assert!(f.workspace_unit(workspace).active_deletions().is_empty());
    assert_eq!(
        f.backend
            .open_workspace(workspace)
            .unwrap()
            .shared_activation()
            .unwrap(),
        Some(receipt)
    );
}

#[test]
fn pending_placement_never_reparents_shared_or_unclassifiable_storage() {
    for shared in [true, false] {
        let mut f = Root::new();
        let profile = f.cloud_profile("Owner");
        let workspace = f
            .store
            .create_workspace(profile, "Retained", at())
            .unwrap()
            .id;
        let later = Profile::new("Later", Locale::default(), at()).unwrap();
        if shared {
            activate(&mut f, profile, workspace);
        } else {
            f.backend
                .open_workspace(workspace)
                .unwrap()
                .connection
                .execute_batch("PRAGMA user_version = 999;")
                .unwrap();
        }
        f.remote_unit_edit(workspace, |unit| {
            unit.set_placement(Some(later.id), uuid::Uuid::new_v4())
                .unwrap();
        });
        let before = f.workspace_unit(workspace).version();
        let result = f.store.provision_replica_profile(&later);
        if shared {
            result.unwrap();
        } else {
            assert!(result.is_err(), "unknown authority must not become private");
        }
        assert_eq!(f.row(workspace).owner, profile);
        assert_eq!(f.workspace_unit(workspace).version(), before);
    }
}
