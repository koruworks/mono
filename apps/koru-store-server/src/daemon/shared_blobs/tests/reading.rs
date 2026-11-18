// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_read::{GENERATION, PageText, ReaderId, ReadingDoc};

fn save_reading(f: &Fixture, hash: &BlobHash) -> (DocumentId, ReadingDoc) {
    let workspace = f.basis.workspace;
    let mut store = f.state.store.lock().unwrap();
    let private = store
        .ensure_reading(workspace, f.document, at())
        .unwrap()
        .id;
    let reading = ReadingDoc::new();
    let before = reading.doc().oplog_vv();
    reading
        .begin(hash.as_str(), &ReaderId::text(), GENERATION)
        .unwrap();
    reading
        .put_pages(
            hash.as_str(),
            GENERATION,
            &[(1, &PageText::new("private words"))],
            Some(1),
        )
        .unwrap();
    store
        .apply_update(
            workspace,
            private,
            reading.export_updates_since(&before).unwrap(),
            at(),
            UpdateOrigin::Store,
        )
        .unwrap();
    store.flush(workspace, private, at()).unwrap();
    (private, reading)
}

fn held_reading(f: &Fixture, private: DocumentId, hash: &BlobHash) -> String {
    let (_, doc) = f
        .state
        .store
        .lock()
        .unwrap()
        .capture_private_content(f.basis.workspace, private)
        .unwrap()
        .decode()
        .unwrap();
    ReadingDoc::from_doc(doc)
        .reading(hash.as_str())
        .unwrap()
        .pages[&1]
        .as_str()
        .to_owned()
}

#[tokio::test]
async fn reading_activation_refuses_a_never_parent_fingerprint_and_preserves_words() {
    let f = fixture();
    let (private, _) = save_reading(&f, &f.private_hash);
    let error = f
        .client
        .prepare_sealed_activation(f.basis.clone(), [17; 16], DocumentId::new(), at())
        .await
        .unwrap()
        .err()
        .expect("the other page's fingerprint cannot be dropped as stale");
    assert_eq!(error.code(), Code::ReadingSourceUnverified);
    assert_eq!(held_reading(&f, private, &f.private_hash), "private words");
}

#[tokio::test]
async fn reading_activation_checks_original_storage_cut_and_refuses_an_old_job_after_share() {
    let f = fixture();
    let workspace = f.basis.workspace;
    let (private, old_job) = save_reading(&f, &f.hash);
    let governance = DocumentId::new();
    let request = [18; 16];
    let mut a = f
        .client
        .prepare_sealed_activation(f.basis.clone(), request, governance, at())
        .await
        .unwrap()
        .unwrap();
    let mut b = f
        .client
        .prepare_sealed_activation(f.basis.clone(), request, governance, at())
        .await
        .unwrap()
        .unwrap();
    a.enable_invitations(f.owner_reference.clone()).unwrap();
    b.enable_invitations(f.owner_reference.clone()).unwrap();
    assert_eq!(a.signing_body().unwrap(), b.signing_body().unwrap());
    drop(b);
    assert_eq!(held_reading(&f, private, &f.hash), "private words");

    let genesis = koru_device::collaboration::sign_genesis(
        a.signing_body().unwrap(),
        &f.key,
        f.authority.as_ref(),
    )
    .unwrap();
    let staged = f
        .client
        .stage_sealed_activation(a, genesis, at())
        .await
        .unwrap()
        .unwrap();
    let before = old_job.doc().oplog_vv();
    old_job
        .put_pages(
            f.hash.as_str(),
            GENERATION,
            &[(1, &PageText::new("new private words"))],
            Some(1),
        )
        .unwrap();
    {
        let mut store = f.state.store.lock().unwrap();
        store
            .apply_update(
                workspace,
                private,
                old_job.export_updates_since(&before).unwrap(),
                at(),
                UpdateOrigin::Store,
            )
            .unwrap();
        store.flush(workspace, private, at()).unwrap();
    }
    assert_eq!(
        f.client
            .activate_sealed(staged)
            .await
            .unwrap()
            .err()
            .unwrap()
            .code(),
        Code::IdempotencyConflict,
    );
    assert_eq!(held_reading(&f, private, &f.hash), "new private words");

    let (receipt, _) = activate(&f).await;
    let target = koru_store_core::ids::shared_reading_document_id(
        &receipt.genesis.body.basis,
        receipt.genesis.body.request_id,
        f.document,
    );
    let mut store = f.state.store.lock().unwrap();
    assert!(store.ensure_reading(workspace, f.document, at()).is_err());
    assert!(
        store
            .apply_update(
                workspace,
                private,
                old_job.export_updates_since(&before).unwrap(),
                at(),
                UpdateOrigin::Store,
            )
            .is_err()
    );
    assert!(store.local_client().snapshot(workspace, private).is_err());
    assert!(store.local_client().snapshot(workspace, target).is_err());
}
