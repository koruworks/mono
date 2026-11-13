// SPDX-License-Identifier: MPL-2.0

//! Combined storage reservation only. Actual endpoint proofs and both role
//! audiences belong to the Store service/session tests, not these fixtures.
use super::*;
use koru_store_core::local_read_publication::{RepositoryReadBasis, SharedReadBasis};
use koru_store_core::ports::Catalog;

fn basis(f: &Fixture) -> (Commit, RepositoryReadBasis) {
    let repo = SqliteWorkspace::from_connection(connect(&f.uri)).unwrap();
    let descriptor = repo
        .resource_descriptor(f.target.resource)
        .unwrap()
        .unwrap();
    let governance = f.genesis.body.governance;
    let governance_bytes = repo.document(governance).unwrap().unwrap().version_vector;
    let document = repo.document(f.target.resource).unwrap().unwrap();
    let local = RepositoryReadBasis {
        workspace: f.target.workspace,
        document: f.target.resource,
        shared: Some(SharedReadBasis {
            genesis: f.target.genesis,
            governance,
            governance_version: governance_bytes.clone(),
            descriptor: descriptor.clone(),
        }),
    };
    let commit = Commit {
        descriptor,
        governance,
        governance_version: loro::VersionVector::decode(&governance_bytes).unwrap(),
        content_version: loro::VersionVector::decode(&document.version_vector).unwrap(),
        batch: UpdateBatch {
            document: f.target.resource,
            updates: vec![],
            version_vector: document.version_vector,
            frontiers: document.frontiers,
            received_at: at(),
            origins: vec![],
        },
    };
    (commit, local)
}

fn incoming(f: &Fixture) -> (Commit, RepositoryReadBasis) {
    let (mut commit, local) = basis(f);
    f.source.get_text("text").insert(4, " remote").unwrap();
    f.source.commit();
    commit.batch.updates = vec![f.source.export(loro::ExportMode::all_updates()).unwrap()];
    commit.batch.version_vector = f.source.oplog_vv().encode();
    commit.batch.frontiers = f.source.state_frontiers().encode();
    commit.batch.origins = vec![UpdateOrigin::SharedContentV1 {
        delivery: Delivery {
            content_origin: ContentOrigin::Opaque,
            actor: f.genesis.body.basis.actor.clone(),
            generation: Generation::Initial,
            carrier: Carrier::Collaborator {
                endpoint_id: [7; 32],
            },
            reported_author: None,
        },
    }];
    (commit, local)
}

#[test]
fn output_holds_one_workspace_and_catalog_reservation_without_revoking_accepted_older_bytes() {
    let mut f = Fixture::format_three();
    let (check, local) = basis(&f);
    // Later legitimate typing does not revoke the already accepted source.
    f.source.get_text("text").insert(4, " later").unwrap();
    f.source.commit();
    let context = f.context();
    f.store
        .commit_shared_content(
            f.target,
            &context,
            ContentBatch {
                frames: vec![f.source.export(loro::ExportMode::all_updates()).unwrap()],
                reported_author: None,
            },
            &f.authority,
            at(),
        )
        .unwrap();
    let mut repo = SqliteWorkspace::from_connection(connect(&f.uri)).unwrap();
    let mut catalog = crate::SqliteCatalog::in_named_memory(&f.catalog).unwrap();
    let observation = catalog.local_read_observation().unwrap();
    let other_workspace = connect(&f.uri);
    let other_catalog = db::open_named_memory(&f.catalog).unwrap();
    let mut published = 0;
    repo.publish_live_content(&check, &local, &mut || {
        catalog.publish_local_read(observation, &mut || {
            for error in [
                other_workspace
                    .execute("UPDATE loro_documents SET updated_at=updated_at", [])
                    .unwrap_err(),
                other_catalog
                    .execute("UPDATE store_state SET value=value", [])
                    .unwrap_err(),
            ] {
                assert!(matches!(
                    error.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                ));
            }
            published += 1;
            Ok(())
        })
    })
    .unwrap();
    assert_eq!(published, 1);
}

#[test]
fn wrong_local_resource_and_changed_catalog_never_commit_incoming_bytes() {
    let f = Fixture::format_three();
    let (commit, mut local) = incoming(&f);
    let mut repo = SqliteWorkspace::from_connection(connect(&f.uri)).unwrap();
    let before = repo.updates_after(f.target.resource, None).unwrap().len();
    let mut called = false;
    local.document = DocumentId::new();
    let error = repo
        .commit_live_content(&commit, &local, &mut |_| {
            called = true;
            Ok(())
        })
        .unwrap_err();
    assert_eq!(error.code(), Code::Forbidden);
    assert!(!called);
    local.document = f.target.resource;
    let mut catalog = crate::SqliteCatalog::in_named_memory(&f.catalog).unwrap();
    let observation = catalog.local_read_observation().unwrap();
    catalog.set_state("live-test-stamp", "changed").unwrap();
    let error = repo
        .commit_live_content(&commit, &local, &mut |effect| {
            catalog.publish_local_read(observation, effect)
        })
        .unwrap_err();
    assert_eq!(error.code(), Code::IdempotencyConflict);
    assert_eq!(
        repo.updates_after(f.target.resource, None).unwrap().len(),
        before
    );
}

#[test]
fn an_outer_failure_after_durable_commit_retains_exact_bytes_and_collaborator_origin() {
    let f = Fixture::format_three();
    let (commit, local) = incoming(&f);
    let mut repo = SqliteWorkspace::from_connection(connect(&f.uri)).unwrap();
    let before = repo.updates_after(f.target.resource, None).unwrap().len();
    let mut catalog = crate::SqliteCatalog::in_named_memory(&f.catalog).unwrap();
    let observation = catalog.local_read_observation().unwrap();
    let error = repo
        .commit_live_content(&commit, &local, &mut |effect| {
            catalog.publish_local_read(observation, &mut || {
                effect()?;
                // A transport/caller error does not undo a committed workspace.
                Err(Error::bare(Code::StorageFailed))
            })
        })
        .unwrap_err();
    assert_eq!(error.code(), Code::StorageFailed);
    let reopened = SqliteWorkspace::from_connection(connect(&f.uri)).unwrap();
    let rows = reopened.updates_after(f.target.resource, None).unwrap();
    assert_eq!(rows.len(), before + 1);
    let accepted = rows.last().unwrap();
    assert_eq!(accepted.bytes, commit.batch.updates[0]);
    assert_eq!(accepted.origin, commit.batch.origins[0]);
}
