// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::collaboration::{Actor, BindingEvidenceId, Generation};
use koru_store_core::ports::UpdateOrigin;
use koru_store_core::scoped_content::{Carrier, ContentOrigin, Delivery};

fn shared_origin(carrier: Carrier) -> UpdateOrigin {
    UpdateOrigin::SharedContentV1 {
        delivery: Delivery {
            content_origin: ContentOrigin::Opaque,
            actor: Actor {
                profile: koru_store_core::ProfileId::new(),
                device: [2; 16],
                binding: BindingEvidenceId([3; 32]),
            },
            generation: Generation::Initial,
            carrier,
            reported_author: None,
        },
    }
}

fn shape(connection: &Connection) -> Vec<(String, Option<String>)> {
    connection
        .prepare("SELECT name, sql FROM sqlite_master ORDER BY name")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(|row| row.unwrap())
        .collect()
}

fn journal(connection: &Connection) -> Vec<(Vec<u8>, Option<Vec<u8>>)> {
    connection
        .prepare("SELECT update_bytes, origin_json FROM loro_updates ORDER BY document_id, seq")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(|row| row.unwrap())
        .collect()
}

#[test]
fn schema_nineteen_preserves_private_and_shared_journals_and_refuses_older_open() {
    let nineteen = MIGRATIONS.iter().position(|step| step.to == 19).unwrap();
    let old = &MIGRATIONS[..nineteen];
    for shared_journal in [false, true] {
        let mut connection = db::open_in_memory().unwrap();
        db::migrate(&mut connection, "workspace.db", old, 18).unwrap();
        let mut workspace = SqliteWorkspace { connection };
        let document = DocumentId::new();
        workspace
            .create_document(document, DocumentKind::Document, at())
            .unwrap();
        let mut update = batch(document, vec![b"original content".to_vec()]);
        if shared_journal {
            update.origins = vec![shared_origin(Carrier::Store {})];
        }
        workspace.commit_updates(&update).unwrap();
        workspace
            .commit_checkpoint(document, &checkpoint(1, b"original checkpoint".to_vec()))
            .unwrap();
        let original_shape = shape(&workspace.connection);
        let original_journal = journal(&workspace.connection);
        let original_state = workspace.document(document).unwrap().unwrap();
        let original_checkpoint = workspace
            .latest_sound_checkpoint(document)
            .unwrap()
            .unwrap();
        let mut upgraded = workspace;
        db::migrate(
            &mut upgraded.connection,
            "workspace.db",
            &MIGRATIONS[..=nineteen],
            19,
        )
        .unwrap();
        assert_eq!(upgraded.schema_version().unwrap(), 19);
        assert_eq!(shape(&upgraded.connection), original_shape);
        assert_eq!(journal(&upgraded.connection), original_journal);
        assert_eq!(
            upgraded.document(document).unwrap().unwrap().version_vector,
            original_state.version_vector
        );
        assert_eq!(
            upgraded
                .latest_sound_checkpoint(document)
                .unwrap()
                .unwrap()
                .snapshot,
            original_checkpoint.snapshot
        );
        // This is the exact migration gate called by the old18 open, before
        // content replay or any repository write. It is not a hot-connection fence.
        let error = db::migrate(&mut upgraded.connection, "workspace.db", old, 18).unwrap_err();
        assert_eq!(error.code(), Code::SchemaTooNew);
        assert_eq!(upgraded.schema_version().unwrap(), 19);
        assert_eq!(shape(&upgraded.connection), original_shape);
        assert_eq!(journal(&upgraded.connection), original_journal);
        assert_eq!(
            upgraded
                .latest_sound_checkpoint(document)
                .unwrap()
                .unwrap()
                .snapshot,
            original_checkpoint.snapshot
        );
    }
}

#[test]
fn collaborator_origin_survives_repository_reopen_with_exact_delivery_fields() {
    // Storage codec proof only. Live authentication and final current-writer
    // admission must be proven by the separately installed consumer.
    let (mut workspace, document) = with_document();
    let origin = shared_origin(Carrier::Collaborator {
        endpoint_id: [7; 32],
    });
    let mut update = batch(document, vec![b"collaborator bytes".to_vec()]);
    update.origins = vec![origin.clone()];
    workspace.commit_updates(&update).unwrap();
    let original_journal = journal(&workspace.connection);
    let SqliteWorkspace { connection } = workspace;
    let reopened = SqliteWorkspace::from_connection(connection).unwrap();
    assert_eq!(
        reopened.updates_after(document, None).unwrap()[0].origin,
        origin
    );
    assert_eq!(journal(&reopened.connection), original_journal);
}
