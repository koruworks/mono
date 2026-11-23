// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::{
    DocumentId, ProfileId, WorkspaceId,
    creation::{Allocation, Intent, Request, Retry, WorkspaceFields},
    profile_units::binding::DeviceIdentity,
    root_catalog::*,
};
use ed25519_dalek::{Signer, SigningKey};
use loro::{ExportMode, LoroMap};
use uuid::Uuid;

fn fixture() -> (WorkspaceCatalogUnit, Seal, ProfileId) {
    let profile = ProfileId::new();
    let key = SigningKey::from_bytes(&[7; 32]);
    let issuer = DeviceIdentity {
        device: *Uuid::new_v4().as_bytes(),
        public_key: key.verifying_key().to_bytes(),
        endpoint: [8; 32],
    };
    let request = Request {
        retry: Retry {
            operation: Uuid::new_v4(),
            issuer,
        },
        intent: Intent {
            profile,
            welcome: None,
            workspace: WorkspaceFields {
                name: "Private fixture".into(),
                icon: None,
                color: None,
            },
        },
    };
    let allocation = Allocation {
        operation: request.retry.operation,
        issuer,
        request_digest: request.intent.digest().unwrap(),
        workspace: WorkspaceId::new(),
        manifest: DocumentId::new(),
        placement: Uuid::new_v4(),
        created_at_ms: 100,
    };
    let signature = key
        .sign(&allocation.canonical().unwrap())
        .to_bytes()
        .to_vec();
    let seal = Seal {
        allocation,
        signature,
    };
    seal.check_request(&request).unwrap();
    let unit = WorkspaceCatalogUnit::create_sealed(&seal, profile, 11).unwrap();
    (unit, seal, profile)
}

fn raw(unit: &WorkspaceCatalogUnit) -> LoroDoc {
    let doc = LoroDoc::new();
    doc.import(&unit.snapshot().unwrap()).unwrap();
    doc.set_peer_id(99).unwrap();
    doc
}

fn assert_refused(doc: &LoroDoc, workspace: WorkspaceId) {
    doc.commit();
    assert!(validate(doc, CatalogUnitRef::Workspace { workspace }).is_err());
    assert!(
        WorkspaceCatalogUnit::from_snapshot(
            &doc.export(ExportMode::snapshot()).unwrap(),
            workspace,
            22
        )
        .is_err()
    );
}

#[test]
fn sealed_birth_round_trips_and_replica_moves_keep_exact_seal() {
    let (mut first, seal, profile) = fixture();
    let workspace = first.workspace();
    assert_eq!(first.creation_seal().unwrap(), Some(seal.clone()));
    assert_eq!(first.placement().unwrap().profile, Some(profile));
    assert_eq!(
        first.placement().unwrap().move_id,
        seal.allocation.placement
    );
    let mut second =
        WorkspaceCatalogUnit::from_snapshot(&first.snapshot().unwrap(), workspace, 22).unwrap();
    let other = ProfileId::new();
    first.set_placement(Some(other), Uuid::new_v4()).unwrap();
    second.set_placement(None, Uuid::new_v4()).unwrap();
    let left = first.snapshot().unwrap();
    let right = second.snapshot().unwrap();
    assert!(!first.import_frames(&[right]).unwrap().is_pending());
    assert!(!second.import_frames(&[left]).unwrap().is_pending());
    assert_eq!(first.placement(), second.placement());
    assert_eq!(first.creation_seal().unwrap(), Some(seal.clone()));
    assert_eq!(second.creation_seal().unwrap(), Some(seal));
    assert!(
        WorkspaceCatalogUnit::from_snapshot(&first.snapshot().unwrap(), WorkspaceId::new(), 33)
            .is_err()
    );
}

#[test]
fn deletion_rewrite_downgrade_and_late_graft_cannot_hide_behind_winning_values() {
    let (unit, seal, profile) = fixture();
    for attack in 0..4 {
        let doc = raw(&unit);
        match attack {
            0 => {
                doc.get_map(ROOT).delete(KEY).unwrap();
                doc.commit();
                write(&doc, &seal).unwrap();
            }
            1 => {
                doc.get_map(R_META).insert(K_SCHEMA_VERSION, 1).unwrap();
                doc.commit();
                doc.get_map(R_META)
                    .insert(K_SCHEMA_VERSION, FORMAT)
                    .unwrap();
            }
            2 => {
                doc.get_map(ROOT).delete(KEY).unwrap();
                doc.get_map(R_META).insert(K_SCHEMA_VERSION, 1).unwrap();
            }
            _ => {
                doc.get_map(ROOT).insert("hidden", true).unwrap();
                doc.commit();
                doc.get_map(ROOT).delete("hidden").unwrap();
            }
        }
        assert_refused(&doc, unit.workspace());
    }
    let legacy = WorkspaceCatalogUnit::create(unit.workspace(), 44).unwrap();
    legacy.set_placement(Some(profile), Uuid::new_v4()).unwrap();
    let doc = raw(&legacy);
    doc.get_map(R_META)
        .insert(K_SCHEMA_VERSION, FORMAT)
        .unwrap();
    write(&doc, &seal).unwrap();
    assert_refused(&doc, unit.workspace());
}

#[test]
fn raw_registry_rejects_empty_unknown_wrong_type_and_nested_containers() {
    let (unit, _, _) = fixture();
    for attack in 0..4 {
        let doc = raw(&unit);
        match attack {
            0 => {
                doc.get_map("unknown");
                doc.set_hide_empty_root_containers(true);
            }
            1 => {
                doc.get_text(ROOT);
            }
            2 => {
                doc.get_map(ROOT)
                    .insert_container("nested", LoroMap::new())
                    .unwrap();
            }
            _ => {
                doc.get_text("unknown");
            }
        }
        assert_refused(&doc, unit.workspace());
    }
}

#[test]
fn shallow_and_pending_inputs_do_not_manufacture_birth_history() {
    let (unit, _, _) = fixture();
    let shallow = unit
        .inner
        .doc
        .export(ExportMode::shallow_snapshot(
            &unit.inner.doc.oplog_frontiers(),
        ))
        .unwrap();
    assert!(WorkspaceCatalogUnit::from_snapshot(&shallow, unit.workspace(), 22).is_err());
    let before = unit.version();
    unit.set_placement(None, Uuid::new_v4()).unwrap();
    let update = unit.updates_since(&before).unwrap();
    assert!(
        WorkspaceCatalogUnit::from_frames(&[update], unit.workspace(), 22)
            .unwrap()
            .is_pending()
    );
    let legacy = WorkspaceCatalogUnit::create(WorkspaceId::new(), 33).unwrap();
    legacy.set_placement(None, Uuid::new_v4()).unwrap();
    let shallow = legacy
        .inner
        .doc
        .export(ExportMode::shallow_snapshot(
            &legacy.inner.doc.oplog_frontiers(),
        ))
        .unwrap();
    assert!(WorkspaceCatalogUnit::from_snapshot(&shallow, legacy.workspace(), 44).is_err());
    // The dangerous case is a shallow winner that has discarded sealed birth
    // and presents the old header. Retaining bytes must not grant legacy writes.
    let downgraded = raw(&unit);
    downgraded.get_map(ROOT).delete(KEY).unwrap();
    downgraded
        .get_map(R_META)
        .insert(K_SCHEMA_VERSION, 1)
        .unwrap();
    downgraded.commit();
    let retained = downgraded
        .export(ExportMode::shallow_snapshot(&downgraded.oplog_frontiers()))
        .unwrap();
    let unchanged = retained.clone();
    assert!(WorkspaceCatalogUnit::from_snapshot(&retained, unit.workspace(), 44).is_err());
    assert_eq!(retained, unchanged);
    assert!(
        WorkspaceCatalogUnit::from_snapshot(&legacy.snapshot().unwrap(), legacy.workspace(), 44)
            .is_ok()
    );
}

#[test]
fn hidden_origin_profile_is_redacted_while_signed_seal_survives_forwarding() {
    let (unit, seal, hidden) = fixture();
    let visible = ProfileId::new();
    unit.set_placement(Some(visible), Uuid::new_v4()).unwrap();
    let allowed = |profile| profile != hidden;
    let scope = ExportScope::new(
        &allowed,
        PolicyCapture {
            policy_generation: 1,
            authorization: "fixture".into(),
        },
    );
    let subject = ExportSubject::WorkspaceCatalog(unit.workspace());
    let first = derive(subject, &unit.snapshot().unwrap(), &scope, None)
        .unwrap()
        .publication()
        .unwrap();
    assert_eq!(first.redacted_ops, 1);
    let recipient =
        WorkspaceCatalogUnit::from_snapshot(&first.bytes, unit.workspace(), 22).unwrap();
    assert_eq!(recipient.creation_seal().unwrap(), Some(seal.clone()));
    let history = recipient
        .inner
        .doc
        .export_json_updates_without_peer_compression(
            &VersionVector::default(),
            &recipient.version(),
        );
    assert!(
        !serde_json::to_string(&history)
            .unwrap()
            .contains(&hidden.to_storage())
    );
    let forwarded = derive(subject, &recipient.snapshot().unwrap(), &scope, None)
        .unwrap()
        .publication()
        .unwrap();
    let next = WorkspaceCatalogUnit::from_snapshot(&forwarded.bytes, unit.workspace(), 33).unwrap();
    assert_eq!(next.creation_seal().unwrap(), Some(seal));
    assert_eq!(next.placement().unwrap().profile, Some(visible));
}

#[test]
fn old_header_reader_preserves_sealed_bytes_and_refuses_actual_write_operations() {
    use crate::{
        unit_doc::{UnitAddress, UnitDoc},
        version::Compatibility,
    };
    #[derive(Clone, Copy, Debug)]
    struct OldWorkspace(WorkspaceId);
    impl UnitAddress for OldWorkspace {
        type Refusal = Refusal;
        type Compatibility = Compatibility;
        fn validate(&self, doc: &LoroDoc) -> Result<Compatibility, Refusal> {
            let meta = doc.get_map(R_META);
            assert_eq!(string(&meta, K_WORKSPACE_ID), Some(self.0.to_storage()));
            Ok(Compatibility::against(
                crate::unit_doc::integer(&meta, K_SCHEMA_VERSION),
                1,
            ))
        }
    }
    let (unit, _, _) = fixture();
    let old = UnitDoc::load(&unit.snapshot().unwrap(), OldWorkspace(unit.workspace())).unwrap();
    assert!(old.require_writable().is_err());
    assert!(old.updates_since(&VersionVector::default()).is_err());
    assert!(old.staged_import(&[]).is_err());
    let retained =
        WorkspaceCatalogUnit::from_snapshot(&old.snapshot().unwrap(), unit.workspace(), 33)
            .unwrap();
    assert_eq!(
        retained.creation_seal().unwrap(),
        unit.creation_seal().unwrap()
    );
}
