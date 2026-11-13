// SPDX-License-Identifier: MPL-2.0

//! The independent review's attacks on a shared workspace on its own device,
//! kept as regression tests. Local-client calls state themselves through
//! `Store::local_client`, as the rooms and routes do.

use super::*;
use std::time::Instant;

/// A raw client edit of a manifest's `meta` map, as any local room client
/// (or a Cloud / own-device sync frame) can send.
fn stamp_frame(manifest_snapshot: &[u8], schema: i64, governance: bool, genesis: bool) -> Vec<u8> {
    let doc = loro::LoroDoc::new();
    doc.import(manifest_snapshot).unwrap();
    doc.set_peer_id(4242).unwrap();
    let before = doc.oplog_vv();
    let meta = doc.get_map("meta");
    meta.insert("schema_version", schema).unwrap();
    if governance {
        meta.insert("shared_governance", "forged").unwrap();
    }
    if genesis {
        meta.insert("shared_genesis", "forged").unwrap();
    }
    doc.commit();
    doc.export(loro::ExportMode::updates(&before)).unwrap()
}

/// 1. Unshared regression. A private workspace (no activation receipt)
/// whose manifest picks up the sharing stamp — forged by a local client, or
/// arriving by Cloud/own-device sync from a device where it was shared — was
/// "too new" before W4: the Store refused every further manifest mutation
/// with schema_too_new, and every reader treated it as read-only. W4's
/// `Manifest::compatibility` makes it Writable with no receipt at all.
#[test]
fn private_manifest_with_a_forged_sharing_stamp_stays_too_new() {
    let mut f = Fixture::new();
    let private = f
        .store
        .create_workspace(f.owner.profile, "Private", at())
        .unwrap()
        .id;
    let manifest = f.store.local_client().manifest_id(private).unwrap();
    for (schema, governance, genesis) in [(3, true, true), (3, false, false)] {
        let snapshot = f.store.local_client().snapshot(private, manifest).unwrap();
        let frame = stamp_frame(&snapshot, schema, governance, genesis);
        f.store
            .local_client()
            .apply_update(private, manifest, frame, at(), UpdateOrigin::Store)
            .unwrap();
        f.store
            .local_client()
            .flush(private, manifest, at())
            .unwrap();
        let created = f.store.local_client().create_document(
            private,
            "After stamp",
            "page",
            None,
            None,
            at(),
        );
        eprintln!(
            "schema={schema} stamp={governance}/{genesis}: create_document -> {:?}",
            created.as_ref().map(|_| "ok").map_err(|e| e.code())
        );
        assert_eq!(
            code(created),
            Code::SchemaTooNew,
            "schema {schema} stamp {governance}/{genesis}"
        );
    }
}

/// 2. The stated rule for a Store with no local member installed (production
/// today): closed features answer their typed refusal, exactly as with one;
/// the reads and writes a local client may make answer `read_only`, as
/// before. (The review accepted this rule in place of `read_only`
/// everywhere.)
#[test]
fn without_the_seam_closed_features_answer_their_typed_refusal() {
    let f = Fixture::new();
    let mut store = Store::open(
        crate::SqliteCatalog::in_named_memory(&f.catalog).unwrap(),
        f.backend.clone(),
    )
    .unwrap();
    let blobs = store.blobs(f.workspace).map(|_| ()).unwrap_err();
    let history = store
        .history_entries(f.workspace, f.page, None, 10)
        .map(|_| ())
        .unwrap_err();
    eprintln!(
        "no seam: blobs -> {}, history -> {}",
        blobs.code().as_str(),
        history.code().as_str()
    );
    assert_eq!(Refused::of(&blobs), Some(Refused::Blobs));
    assert_eq!(Refused::of(&history), Some(Refused::History));
    assert_eq!(
        code(store.local_client().snapshot(f.workspace, f.page)),
        Code::ReadOnly
    );
    let frame = f.type_into_page("no seam");
    assert_eq!(
        code(store.local_client().apply_update(
            f.workspace,
            f.page,
            frame,
            at(),
            UpdateOrigin::Store
        )),
        Code::ReadOnly
    );
}

/// 3. A gapped update: one blob holding P:0..1 (known) and P:5..6 whose
/// dependency P:4 the Store lacks. The header check sees partial_start P=0
/// (chained) and no external dependency, so it passes; Loro parks P:5 and
/// applies nothing. The commit claims such an update is refused.
#[test]
fn a_gapped_content_update_is_refused_not_parked() {
    // Peer R types six characters; peer Q sees all of them and types one.
    // The blob carries R:0..2 and Q:0, whose dependency is R:5: outside the
    // blob, but "covered" by R's start counter in the header, so it is not
    // listed among the blob's external dependencies.
    let mut f = Fixture::new();
    let r = f.source.fork();
    r.set_peer_id(201).unwrap();
    r.get_text("text").insert(0, "RRRRRR").unwrap();
    r.commit();
    let q = r.fork();
    q.set_peer_id(301).unwrap();
    q.get_text("text").insert(0, "Q").unwrap();
    q.commit();
    let gapped = q
        .export(loro::ExportMode::updates_in_range(vec![
            loro::IdSpan::new(201, 0, 2),
            loro::IdSpan::new(301, 0, 1),
        ]))
        .unwrap();
    let meta = loro::LoroDoc::decode_import_blob_meta(&gapped, true).unwrap();
    eprintln!(
        "gapped meta start={:?} end={:?} frontiers={:?}",
        meta.partial_start_vv, meta.partial_end_vv, meta.start_frontiers
    );
    let rows = f.rows();
    let applied = f.send_page(gapped.clone());
    let text = {
        let doc = loro::LoroDoc::new();
        doc.import(
            &f.store
                .local_client()
                .snapshot(f.workspace, f.page)
                .unwrap(),
        )
        .unwrap();
        doc.get_text("text").to_string()
    };
    eprintln!(
        "gapped apply+flush -> {:?}, rows {} -> {}, store text now {text:?}",
        applied.as_ref().map_err(|e| e.code()),
        rows,
        f.rows()
    );
    // The same blob on a private workspace's ordinary path, for comparison.
    let probe = f.source.fork();
    let status = probe.import(&gapped).unwrap();
    eprintln!("plain loro import pending={:?}", status.pending);
    assert_eq!(code(applied), Code::CrdtRejected);
}

/// 4. Cross-workspace ownership is checked at import, not in the commit: a
/// shared manifest change naming X is imported, a private workspace then
/// claims X and commits, and the shared flush still commits X.
#[test]
fn a_resource_claimed_elsewhere_between_import_and_flush_is_refused() {
    let mut f = Fixture::new();
    let private = f
        .store
        .create_workspace(f.owner.profile, "Private", at())
        .unwrap()
        .id;
    let x = DocumentId::new();
    let mut client = f.manifest_client(990);
    let before = client.version();
    client.add_document(x, "Shared X", "page", None).unwrap();
    let shared_manifest = f.manifest_id();
    let publication = f.publication(shared_manifest).unwrap();
    f.store
        .local_client_with_publication(publication)
        .apply_update(
            f.workspace,
            shared_manifest,
            client.export_updates_since(&before).unwrap(),
            at(),
            UpdateOrigin::Store,
        )
        .unwrap();
    // Meanwhile the private workspace creates a real document with that id
    // (a seeded creation with a candidate identity) and commits it.
    let initial = {
        let doc = loro::LoroDoc::new();
        doc.get_text("text").insert(0, "private body").unwrap();
        doc.commit();
        doc.export(loro::ExportMode::all_updates()).unwrap()
    };
    f.store
        .local_client()
        .create_seeded_document(
            private,
            "Private X",
            "page",
            None,
            None,
            "review",
            "review-x",
            "review-hash",
            Some(x),
            initial,
            at(),
        )
        .unwrap();
    let located_before = f.store.locate(x).unwrap();
    let flushed = f
        .store
        .local_client()
        .flush(f.workspace, shared_manifest, at());
    let located_after = f.store.locate(x).unwrap();
    eprintln!(
        "private={private} shared={} located before={located_before:?} shared flush={:?} after={located_after:?}",
        f.workspace,
        flushed.as_ref().map_err(|e| e.code())
    );
    if flushed.is_ok() {
        let shared_names = f
            .store
            .local_client()
            .documents(f.workspace)
            .unwrap()
            .iter()
            .any(|entry| entry.id == x);
        let private_names = f
            .store
            .local_client()
            .documents(private)
            .unwrap()
            .iter()
            .any(|entry| entry.id == x);
        let reopened = f.reopen().local_client().documents(f.workspace).map(|_| ());
        eprintln!(
            "shared names x={shared_names} private names x={private_names} shared descriptor={:?} reopen={:?} read x via shared={:?}",
            f.descriptor(x).map(|d| d.kind),
            reopened.map_err(|e| e.code()),
            f.store
                .local_client()
                .snapshot(f.workspace, x)
                .map(|_| ())
                .map_err(|e| e.code())
        );
    }
    assert!(
        flushed.is_err(),
        "the shared manifest committed an id another workspace owns"
    );
}

/// 5. A manifest flush refused after the member lost access drops the
/// whole open workspace. Holds if: the entry and descriptor are gone, the
/// workspace reopens, and nothing loops.
#[test]
fn a_refused_manifest_flush_leaves_a_clean_workspace() {
    let mut f = Fixture::new();
    let (editor, grant) = f.member(Role::Editor);
    f.act_as(editor);
    let x = DocumentId::new();
    let mut client = f.manifest_client(992);
    let before = client.version();
    client.add_document(x, "Queued X", "page", None).unwrap();
    let id = f.manifest_id();
    let publication = f.publication(id).unwrap();
    f.store
        .local_client_with_publication(publication)
        .apply_update(
            f.workspace,
            id,
            client.export_updates_since(&before).unwrap(),
            at(),
            UpdateOrigin::Store,
        )
        .unwrap();
    let remove = f.sign(
        &[grant],
        Action::Remove {
            target: editor,
            expected: Expected {
                generation: Generation::Granted(grant),
                predecessor: Some(grant),
            },
        },
    );
    f.store
        .apply_governance_fact(&remove, f.keys.as_ref(), at())
        .unwrap();
    assert_eq!(
        code(f.store.local_client().flush(f.workspace, id, at())),
        Code::Forbidden
    );
    assert!(f.descriptor(x).is_none());
    f.act_as(f.owner.profile);
    assert!(
        f.store
            .local_client()
            .documents(f.workspace)
            .unwrap()
            .iter()
            .all(|entry| entry.id != x)
    );
    assert_eq!(
        f.store.local_client().flush(f.workspace, id, at()).unwrap(),
        None
    );
    f.reopen().local_client().documents(f.workspace).unwrap();
}

fn rows_doc(peer: u64, rows: usize) -> loro::LoroDoc {
    let doc = loro::LoroDoc::new();
    doc.set_peer_id(peer).unwrap();
    let list = doc.get_movable_list("rows");
    for row in 0..rows {
        let text = list.insert_container(row, loro::LoroText::new()).unwrap();
        text.insert(0, &format!("Row {row}: the quick brown fox jumps over"))
            .unwrap();
    }
    doc.commit();
    doc
}

/// 6. Reopen cost after typing, shared (never checkpoints) against private.
/// A measurement: run with --ignored --nocapture.
#[test]
#[ignore]
fn measure_reopen_after_typing() {
    const ROWS: usize = 5_000;
    for edits in [1_000usize, 3_000] {
        for shared in [false, true] {
            let mut f = Fixture::new();
            let workspace = if shared {
                f.workspace
            } else {
                f.store
                    .create_workspace(f.owner.profile, "Private", at())
                    .unwrap()
                    .id
            };
            let source = rows_doc(555, ROWS);
            let candidate = DocumentId::new();
            let publication = shared.then(|| f.publication(candidate).unwrap());
            let page = {
                let mut local = match &publication {
                    Some(publication) => f.store.local_client_with_publication(publication.clone()),
                    None => f.store.local_client(),
                };
                local
                    .create_seeded_document(
                        workspace,
                        "Big",
                        "page",
                        None,
                        None,
                        "review",
                        &format!("key-{shared}-{edits}"),
                        "hash",
                        Some(candidate),
                        source.export(loro::ExportMode::all_updates()).unwrap(),
                        at(),
                    )
                    .unwrap()
                    .document
            };
            let list = source.get_movable_list("rows");
            let typed = Instant::now();
            for i in 0..edits {
                let before = source.oplog_vv();
                let row = list.get(i % ROWS).unwrap();
                let text = row.into_container().unwrap().into_text().unwrap();
                text.insert(0, "x").unwrap();
                source.commit();
                let frame = source.export(loro::ExportMode::updates(&before)).unwrap();
                {
                    let mut local = match &publication {
                        Some(publication) => {
                            f.store.local_client_with_publication(publication.clone())
                        }
                        None => f.store.local_client(),
                    };
                    local
                        .apply_update(workspace, page, frame, at(), UpdateOrigin::Store)
                        .unwrap();
                }
                f.store.local_client().flush(workspace, page, at()).unwrap();
            }
            let typed = typed.elapsed();
            let journal = {
                let connection = connect(&f.backend.uri(workspace));
                connection
                    .query_row(
                        "SELECT count(*) FROM loro_updates WHERE document_id = ?1",
                        [page.to_storage()],
                        |row| row.get::<_, i64>(0),
                    )
                    .unwrap()
            };
            let mut reopened = f.reopen();
            let opened = Instant::now();
            reopened.local_client().snapshot(workspace, page).unwrap();
            let open = opened.elapsed();
            eprintln!(
                "rows={ROWS} edits={edits} shared={shared}: typing {:?}/edit, journal rows after={journal}, reopen+first read {:?}",
                typed / edits as u32,
                open
            );
        }
    }
}
