// SPDX-License-Identifier: MPL-2.0

//! Who may reach a shared workspace at all, what stays too new, where the
//! acting member comes from, and the derived starting point for reopening.

use super::*;
use koru_device::cloud::{CloudId, CloudReplicaPrincipalV1 as Dataset};
use koru_replication::cloud::client_store::{self, ExportRequest};
use koru_replication::cloud::transfer::{self, MemoryBudget, Scope, Unit};
use koru_store_core::model::Profile;
use koru_store_core::ports::Catalog;

fn catalog(f: &Fixture) -> crate::SqliteCatalog {
    crate::SqliteCatalog::in_named_memory(&f.catalog).unwrap()
}

#[test]
fn an_internal_reader_refuses_a_shared_workspace_even_with_the_seam() {
    let mut f = Fixture::new();
    // The same five reads, and the writes, without stating a local client:
    // what replication, Cloud, projections and backups call.
    let manifest = f.manifest_id();
    assert_eq!(code(f.store.manifest_id(f.workspace)), Code::ReadOnly);
    assert_eq!(code(f.store.snapshot(f.workspace, f.page)), Code::ReadOnly);
    assert_eq!(
        code(f.store.snapshot(f.workspace, manifest)),
        Code::ReadOnly
    );
    assert_eq!(code(f.store.version(f.workspace, f.page)), Code::ReadOnly);
    assert_eq!(
        code(
            f.store
                .updates_since(f.workspace, f.page, &loro::VersionVector::new())
        ),
        Code::ReadOnly
    );
    assert_eq!(code(f.store.documents(f.workspace)), Code::ReadOnly);
    let frame = f.type_into_page("internal");
    assert_eq!(
        code(
            f.store
                .apply_update(f.workspace, f.page, frame, at(), UpdateOrigin::Store)
        ),
        Code::ReadOnly
    );
    // Nothing was queued, so there is nothing to refuse (the next test shows
    // a non-local flush with real work refused).
    assert_eq!(f.store.flush(f.workspace, f.page, at()).unwrap(), None);
    assert_eq!(
        code(
            f.store
                .create_document(f.workspace, "Internal", "page", None, None, at())
        ),
        Code::ReadOnly
    );
    // The local-client borrow ends with its statement.
    f.store
        .local_client()
        .snapshot(f.workspace, f.page)
        .unwrap();
    assert_eq!(code(f.store.snapshot(f.workspace, f.page)), Code::ReadOnly);
}

fn cloud(f: &Fixture, manifest: DocumentId, document: DocumentId) -> (Scope, Unit) {
    let scope = Scope {
        principal: Dataset::Workspace {
            workspace_id: CloudId::from_bytes(f.workspace.as_uuid().into_bytes()),
            incarnation_id: CloudId::from_bytes([6; 16]),
            logical_replica_id: CloudId::from_bytes([7; 16]),
        },
        eligibility_workspace: f.workspace,
        profile: CloudId::from_bytes(f.owner.profile.as_uuid().into_bytes()),
        manifest,
    };
    let unit = Unit::Document {
        workspace_id: CloudId::from_bytes(f.workspace.as_uuid().into_bytes()),
        document_id: CloudId::from_bytes(document.as_uuid().into_bytes()),
    };
    (scope, unit)
}

#[test]
fn the_cloud_export_refuses_a_shared_workspace_with_and_without_the_seam() {
    let mut f = Fixture::new();
    let manifest = f.manifest_id();
    let units = [cloud(&f, manifest, f.page), cloud(&f, manifest, manifest)];
    let mut bare = Store::open(catalog(&f), f.backend.clone()).unwrap();
    for seam in [true, false] {
        let store = if seam { &mut f.store } else { &mut bare };
        for (scope, unit) in units {
            let budget = MemoryBudget::new(2 * transfer::MAX_PAYLOAD);
            // The device driver's authorize closure only asks whether its
            // Cloud permit is still live; pass it as an allow.
            assert!(
                client_store::version(store, scope, unit, at(), |_, _, _| Ok(())).is_err(),
                "seam={seam}"
            );
            let request =
                ExportRequest::new(scope, unit, loro::VersionVector::new(), budget.clone())
                    .unwrap();
            assert!(
                request.run(store, at(), |_, _, _| Ok(())).is_err(),
                "seam={seam}: a shared workspace was exported"
            );
            assert_eq!(budget.used(), 0);
        }
    }
}

#[test]
fn a_shared_workspace_cannot_move_to_another_profile() {
    let mut f = Fixture::new();
    let (editor, _) = f.member(Role::Editor);
    assert_eq!(
        Refused::of(&f.store.move_workspace(f.workspace, editor).unwrap_err()),
        Some(Refused::Move)
    );
    // Moving to where it already is changes nothing and is not refused.
    f.store
        .move_workspace(f.workspace, f.owner.profile)
        .unwrap();
    // A private workspace still moves.
    let private = f
        .store
        .create_workspace(f.owner.profile, "Private", at())
        .unwrap()
        .id;
    f.store.move_workspace(private, editor).unwrap();
}

#[test]
fn a_placement_under_a_holder_profile_has_no_acting_member() {
    let mut f = Fixture::new();
    let mut catalog = catalog(&f);
    let holder = Profile::holder(Locale::default(), at()).unwrap();
    catalog.put_profile(&holder).unwrap();
    // Even a seam that would answer for it is not asked.
    f.members
        .0
        .lock()
        .unwrap()
        .insert(holder.id, f.owner.clone());
    let mut row = f.store.workspace(f.workspace).unwrap();
    row.owner = holder.id;
    catalog.put_workspace(&row).unwrap();
    assert_eq!(
        code(f.store.local_client().snapshot(f.workspace, f.page)),
        Code::Forbidden
    );
    let frame = f.type_into_page("orphaned");
    assert_eq!(code(f.send_page(frame)), Code::Forbidden);
}

#[test]
fn a_placement_profile_that_is_gone_has_no_acting_member() {
    let mut f = Fixture::new();
    // The catalog will not even record a placement under a Profile that does
    // not exist or was removed here: the first door that fails closed.
    let mut row = f.store.workspace(f.workspace).unwrap();
    row.owner = ProfileId::new();
    assert_eq!(code(catalog(&f).put_workspace(&row)), Code::ProfileNotFound);
    // Deleting the placement Profile on this device: it is no longer a live
    // persona, so nothing acts for it, whatever the seam would answer.
    let preview = f.store.profile_deletion_preview(f.owner.profile).unwrap();
    f.store
        .delete_profile(f.owner.profile, &preview, at())
        .unwrap();
    assert_eq!(
        code(f.store.local_client().snapshot(f.workspace, f.page)),
        Code::Forbidden
    );
    let frame = f.type_into_page("after deletion");
    assert_eq!(code(f.send_page(frame)), Code::Forbidden);
}

#[test]
fn a_forged_sharing_stamp_on_a_private_manifest_stays_too_new_through_every_door() {
    let mut f = Fixture::new();
    let private = f
        .store
        .create_workspace(f.owner.profile, "Private", at())
        .unwrap()
        .id;
    let page = f
        .store
        .local_client()
        .create_document(private, "Before", "page", None, None, at())
        .unwrap()
        .0;
    let manifest = f.store.manifest_id(private).unwrap();
    let doc = loro::LoroDoc::new();
    doc.import(&f.store.snapshot(private, manifest).unwrap())
        .unwrap();
    doc.set_peer_id(4243).unwrap();
    let before = doc.oplog_vv();
    let meta = doc.get_map("meta");
    meta.insert("schema_version", 3).unwrap();
    meta.insert("shared_governance", f.genesis.body.governance.to_storage())
        .unwrap();
    meta.insert("shared_genesis", f.genesis.id().unwrap().key())
        .unwrap();
    doc.commit();
    let stamp = doc.export(loro::ExportMode::updates(&before)).unwrap();
    f.store
        .local_client()
        .apply_update(private, manifest, stamp, at(), UpdateOrigin::Store)
        .unwrap();
    f.store
        .local_client()
        .flush(private, manifest, at())
        .unwrap();
    let mut local = f.store.local_client();
    assert_eq!(
        code(local.create_document(private, "After", "page", None, None, at())),
        Code::SchemaTooNew
    );
    assert_eq!(
        code(local.rename_document_entry(private, page, "Renamed", at())),
        Code::SchemaTooNew
    );
    assert_eq!(
        code(local.trash_document_entry(private, page, at(), None)),
        Code::SchemaTooNew
    );
    drop(local);
    // A client replica reads the same manifest as too new, whatever it says.
    let client = Manifest::from_snapshot(&f.store.snapshot(private, manifest).unwrap()).unwrap();
    assert!(!client.compatibility().writable());
}

#[test]
fn a_shared_manifest_is_writable_only_with_the_matching_identity() {
    let mut f = Fixture::new();
    let id = f.manifest_id();
    let bytes = f.store.local_client().snapshot(f.workspace, id).unwrap();
    let mut plain = Manifest::from_snapshot(&bytes).unwrap();
    assert!(!plain.compatibility().writable());
    assert_eq!(
        code(plain.rename_document(f.page, "No identity")),
        Code::SchemaTooNew
    );
    let mut wrong = Manifest::from_snapshot(&bytes).unwrap();
    assert_eq!(
        code(wrong.accept_sharing(DocumentId::new(), f.genesis.id().unwrap())),
        Code::SchemaTooNew
    );
    assert_eq!(
        code(wrong.accept_sharing(f.genesis.body.governance, FactId([9; 32]))),
        Code::SchemaTooNew
    );
    assert_eq!(
        code(wrong.rename_document(f.page, "Wrong")),
        Code::SchemaTooNew
    );
    plain
        .accept_sharing(f.genesis.body.governance, f.genesis.id().unwrap())
        .unwrap();
    plain.rename_document(f.page, "Right").unwrap();
}

#[test]
fn a_cloud_or_peer_frame_into_a_shared_workspace_answers_read_only_whatever_the_role() {
    let mut f = Fixture::new();
    let (viewer, _) = f.member(Role::Viewer);
    f.act_as(viewer);
    for origin in [
        UpdateOrigin::Cloud {
            logical_replica_id: [9; 16],
        },
        UpdateOrigin::RemoteDevice {
            relationship_id: [1; 16],
            device_id: [2; 16],
            endpoint_id: [3; 32],
        },
    ] {
        let frame = f.type_into_page("foreign");
        assert_eq!(
            code(
                f.store
                    .local_client()
                    .apply_update(f.workspace, f.page, frame, at(), origin)
            ),
            Code::ReadOnly
        );
    }
}

/// The read the Store's authority answer (and so the window's switcher and
/// open) is built on. Activation stamps the manifest with the shared format,
/// which a private reader calls too new; a repository whose own receipt
/// vouches for that stamp is verified, and the same stamp with no receipt is
/// still refused.
#[test]
fn the_authority_read_verifies_a_shared_manifest_only_under_its_receipt() {
    use koru_store_core::service::WorkspaceManifestInspection;
    for f in [Fixture::new(), Fixture::format_three()] {
        let inspect = || {
            crate::SqliteWorkspace::prepare_manifest_inspection(connect(
                &f.backend.uri(f.workspace),
            ))
            .and_then(|repo| repo.inspect_prepared_manifest(f.workspace))
        };
        match inspect().unwrap() {
            WorkspaceManifestInspection::Verified(verified) => {
                assert_eq!(verified.name, "Shared");
                assert!(verified.documents.contains(&f.page));
            }
            WorkspaceManifestInspection::Pending { .. } => panic!("pending"),
            WorkspaceManifestInspection::Recovered(_) => panic!("recovered"),
            WorkspaceManifestInspection::Unavailable(error) => panic!("{error:?}"),
        }
        // Planted: no Store path removes a receipt.
        connect(&f.backend.uri(f.workspace))
            .execute_batch(
                "DROP TRIGGER shared_activation_no_delete; DELETE FROM shared_activation;",
            )
            .unwrap();
        let refused = inspect().err().expect("a stamp no receipt vouches for");
        assert_eq!(refused.code(), Code::CorruptState);
    }
}

#[test]
fn opening_a_shared_workspace_repairs_a_missing_document_location() {
    let mut f = Fixture::new();
    let (created, _) = f
        .store
        .local_client()
        .create_document(f.workspace, "Located", "page", None, None, at())
        .unwrap();
    // As if the process died between the commit and `record_location`.
    catalog(&f).forget_location(created).unwrap();
    let mut reopened = f.reopen();
    assert_eq!(reopened.locate(created).unwrap(), None);
    reopened.local_client().manifest_id(f.workspace).unwrap();
    assert_eq!(reopened.locate(created).unwrap(), Some(f.workspace));
}

#[test]
fn a_shared_document_reopens_from_a_derived_checkpoint_and_keeps_its_whole_journal() {
    let mut f = Fixture::new();
    let edits = 450;
    for n in 0..edits {
        let frame = f.type_into_page(if n % 2 == 0 { "a" } else { "b" });
        f.send_page(frame).unwrap();
    }
    let expected = f.source.get_text("text").to_string();
    let read = |store: &mut TestStore| {
        let doc = loro::LoroDoc::new();
        doc.import(&store.local_client().snapshot(f.workspace, f.page).unwrap())
            .unwrap();
        doc.get_text("text").to_string()
    };
    let connection = connect(&f.backend.uri(f.workspace));
    let count = |sql: &str| -> i64 {
        connection
            .query_row(sql, [f.page.to_storage()], |row| row.get(0))
            .unwrap()
    };
    // Nothing pruned: the seed, and every edit, still journaled with its
    // delivery; at most two derived checkpoints.
    assert_eq!(
        count("SELECT count(*) FROM loro_updates WHERE document_id = ?1"),
        edits as i64 + 1
    );
    let checkpoints = count("SELECT count(*) FROM loro_checkpoints WHERE document_id = ?1");
    assert!((1..=2).contains(&checkpoints), "{checkpoints}");
    assert!(
        f.repo()
            .document(f.page)
            .unwrap()
            .unwrap()
            .latest_checkpoint_seq
            .is_some()
    );
    assert_eq!(read(&mut f.reopen()), expected);
    // A damaged starting point falls back to the full journal.
    connection
        .execute(
            "UPDATE loro_checkpoints SET snapshot = x'00' WHERE document_id = ?1",
            [f.page.to_storage()],
        )
        .unwrap();
    assert_eq!(read(&mut f.reopen()), expected);
    // Thrown away entirely, it is just a full replay.
    connection
        .execute(
            "DELETE FROM loro_checkpoints WHERE document_id = ?1",
            [f.page.to_storage()],
        )
        .unwrap();
    connection
        .execute(
            "UPDATE loro_documents SET latest_checkpoint_seq = NULL WHERE id = ?1",
            [f.page.to_storage()],
        )
        .unwrap();
    assert_eq!(read(&mut f.reopen()), expected);
}

#[test]
fn a_move_whose_sharing_cannot_be_inspected_is_refused() {
    let mut f = Fixture::new();
    // A Store that has not opened the shared workspace must ask the storage;
    // this memory backend cannot answer `inspect_workspace_authority`. An
    // answer it cannot give is never read as "not shared": the repository is
    // opened and read, and the move is refused.
    let mut fresh = f.reopen();
    let other = fresh
        .create_profile("Elsewhere", None, None, Locale::default(), at())
        .unwrap()
        .id;
    let refused = fresh.move_workspace(f.workspace, other).unwrap_err();
    assert_eq!(Refused::of(&refused), Some(Refused::Move));
    assert_eq!(fresh.workspace(f.workspace).unwrap().owner, f.owner.profile);
    // A workspace whose repository cannot be opened either is refused with
    // that failure, not moved.
    let ghost = f
        .store
        .create_workspace(f.owner.profile, "Ghost", at())
        .unwrap()
        .id;
    {
        let connection = connect(&f.backend.uri(ghost));
        connection
            .execute("DELETE FROM loro_documents", [])
            .unwrap();
    }
    let mut fresh = f.reopen();
    assert!(fresh.move_workspace(ghost, other).is_err());
    assert_eq!(fresh.workspace(ghost).unwrap().owner, f.owner.profile);
}

#[test]
fn a_non_local_flush_refuses_only_when_work_is_queued() {
    let mut f = Fixture::new();
    let manifest = f.manifest_id();
    // Nothing queued: any caller gets "nothing to commit".
    assert_eq!(f.store.flush(f.workspace, manifest, at()).unwrap(), None);
    assert_eq!(f.store.flush(f.workspace, f.page, at()).unwrap(), None);
    // Real queued work: a non-local caller is refused and the work stays.
    let frame = f.type_into_page("queued ");
    let publication = f.publication(f.page).unwrap();
    f.store
        .local_client_with_publication(publication)
        .apply_update(f.workspace, f.page, frame, at(), UpdateOrigin::Store)
        .unwrap();
    let rows = f.rows();
    assert_eq!(
        code(f.store.flush(f.workspace, f.page, at())),
        Code::ReadOnly
    );
    assert_eq!(f.rows(), rows);
    assert!(
        f.store
            .local_client()
            .flush(f.workspace, f.page, at())
            .unwrap()
            .is_some()
    );
    assert_eq!(f.rows(), rows + 1);
}

/// Archiving writes the manifest's archived flag, which a shared manifest
/// would carry to every member. The refusal is typed, so the window can say
/// why, and the same check answers before anything is closed.
#[test]
fn archiving_a_shared_workspace_is_refused_by_name_and_checkable_first() {
    let mut f = Fixture::new();
    let checked = f.store.validate_workspace_archive(f.workspace).unwrap_err();
    assert_eq!(Refused::of(&checked), Some(Refused::Archive), "{checked:?}");
    let refused = f
        .store
        .archive_workspace_replacing(f.workspace, "Replacement", at())
        .unwrap_err();
    assert_eq!(Refused::of(&refused), Some(Refused::Archive));
    assert!(!f.store.workspace(f.workspace).unwrap().archived);
    let private = f
        .store
        .create_workspace(f.owner.profile, "Private", at())
        .unwrap()
        .id;
    // This memory backend cannot inspect retention for any workspace, so a
    // private one's full answer is covered by the replacement tests on
    // real storage; here it is only never refused as shared.
    let private = f.store.validate_workspace_archive(private);
    assert!(
        private
            .as_ref()
            .err()
            .is_none_or(|error| Refused::of(error) != Some(Refused::Archive)),
        "{private:?}"
    );
}
