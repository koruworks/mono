// SPDX-License-Identifier: MPL-2.0

//! The re-review's attacks on the shared-workspace fixes, kept as
//! regression tests.

use super::*;

fn text_of(snapshot: &[u8]) -> String {
    let doc = loro::LoroDoc::new();
    doc.import(snapshot).unwrap();
    doc.get_text("text").to_string()
}

/// The `local_caller` flag: nested borrows, a panic inside a borrow, and a
/// plain caller after one, with the seam installed.
#[test]
fn local_client_flag_never_outlives_its_borrow() {
    let mut f = Fixture::new();
    // Positive control: a local client reads with the seam.
    f.store
        .local_client()
        .snapshot(f.workspace, f.page)
        .unwrap();
    // A plain caller does not, even right after one.
    assert_eq!(code(f.store.snapshot(f.workspace, f.page)), Code::ReadOnly);
    {
        let mut outer = f.store.local_client();
        {
            let mut inner = outer.local_client();
            inner.snapshot(f.workspace, f.page).unwrap();
        }
        // The inner drop restores the outer's state, not "false".
        outer.snapshot(f.workspace, f.page).unwrap();
    }
    assert_eq!(code(f.store.snapshot(f.workspace, f.page)), Code::ReadOnly);
    // A panic while the borrow is alive unwinds through its Drop.
    let store = &mut f.store;
    let workspace = f.workspace;
    let page = f.page;
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut local = store.local_client();
        local.snapshot(workspace, page).unwrap();
        panic!("inside a local-client borrow");
    }));
    assert!(panicked.is_err());
    assert_eq!(code(f.store.snapshot(f.workspace, f.page)), Code::ReadOnly);
    assert_eq!(code(f.store.manifest_id(f.workspace)), Code::ReadOnly);
    assert_eq!(code(f.store.documents(f.workspace)), Code::ReadOnly);
}

/// Once a local client has opened a shared workspace (any read does), every
/// non-local operation that flushes that workspace's manifest calls
/// `flush`, which for a non-local caller answers read_only *before* looking
/// at whether anything is queued. `ensure_live_workspace` (the app's
/// Profile open, POST route), `set_workspace_pinned` and
/// `reconcile_workspace_listing` flush every placed workspace's manifest.
#[test]
fn an_open_shared_workspace_does_not_break_its_profile() {
    let mut f = Fixture::new();
    let private = f
        .store
        .create_workspace(f.owner.profile, "Private", at())
        .unwrap()
        .id;
    // Control: before anything opens the shared workspace in this Store.
    let mut fresh = f.reopen();
    let before = fresh
        .ensure_live_workspace(f.owner.profile, "", at())
        .map(|_| ())
        .map_err(|e| e.code());
    // The app reads the shared workspace (the document list), then opens
    // the Profile again.
    fresh.local_client().documents(f.workspace).unwrap();
    let after = fresh
        .ensure_live_workspace(f.owner.profile, "", at())
        .map(|_| ())
        .map_err(|e| e.code());
    let pin = fresh
        .set_workspace_pinned(private, true, at())
        .map(|_| ())
        .map_err(|e| e.code());
    let empty_flush = fresh
        .flush(f.workspace, f.genesis.body.manifest, at())
        .map_err(|e| e.code());
    eprintln!(
        "ensure_live_workspace before open={before:?} after open={after:?}; pin a private workspace={pin:?}; non-local flush of an empty shared window={empty_flush:?}"
    );
    assert!(before.is_ok(), "control: {before:?}");
    assert!(
        after.is_ok(),
        "the Profile cannot be opened once its shared workspace is open: {after:?}"
    );
}

/// F5 as fixed: a gapped update is refused AND journals nothing AND leaves
/// the replica at durable state; the next honest edit still commits.
#[test]
fn a_gapped_update_journals_nothing_and_leaves_durable_state() {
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
    let rows = f.rows();
    assert_eq!(code(f.send_page(gapped)), Code::CrdtRejected);
    assert_eq!(f.rows(), rows, "a refused update added a journal row");
    let text = text_of(
        &f.store
            .local_client()
            .snapshot(f.workspace, f.page)
            .unwrap(),
    );
    assert_eq!(text, "seed", "the replica kept part of a refused update");
    f.send_page(f.type_into_page("ok ")).unwrap();
    // The R ops then arrive whole: Q must not have been parked anywhere.
    let rest = r
        .export(loro::ExportMode::updates(&f.source.oplog_vv()))
        .unwrap();
    f.send_page(rest).unwrap();
    let text = text_of(
        &f.store
            .local_client()
            .snapshot(f.workspace, f.page)
            .unwrap(),
    );
    assert!(!text.contains('Q'), "a parked op applied later: {text:?}");
}

/// F7: after enough typing for checkpoints, the reopened document (which
/// starts from a checkpoint) equals a full replay of the journal from seq 1,
/// and the journal kept every row.
#[test]
fn a_shared_checkpoint_equals_the_journal_replay() {
    let mut f = Fixture::new();
    for i in 0..450 {
        f.send_page(f.type_into_page(if i % 2 == 0 { "a" } else { "b" }))
            .unwrap();
    }
    let repo = f.repo();
    let state = repo.document(f.page).unwrap().unwrap();
    let checkpoints = repo.checkpoints(f.page).unwrap();
    let journal = repo.updates_after(f.page, None).unwrap();
    eprintln!(
        "latest_checkpoint_seq={:?} checkpoints={:?} journal rows={} first seq={:?}",
        state.latest_checkpoint_seq,
        checkpoints.iter().map(|c| c.seq).collect::<Vec<_>>(),
        journal.len(),
        journal.first().map(|u| u.seq)
    );
    assert!(state.latest_checkpoint_seq.is_some(), "no checkpoint taken");
    assert_eq!(journal.first().map(|u| u.seq), Some(1), "journal pruned");
    let replay = loro::LoroDoc::new();
    for update in &journal {
        replay.import(&update.bytes).unwrap();
    }
    let mut reopened = f.reopen();
    let opened = text_of(
        &reopened
            .local_client()
            .snapshot(f.workspace, f.page)
            .unwrap(),
    );
    assert_eq!(opened, replay.get_text("text").to_string());
    assert_eq!(opened, f.source.get_text("text").to_string());
}

/// F7, trust: a checkpoint row whose bytes are a *different* document but
/// whose checksum matches those bytes. Does the open believe it over the
/// journal it never compares with? Today it does: recorded as a trust
/// boundary on `WorkspaceRepo::commit_shared_checkpoint` (row and journal in
/// one local database; the write path admits only the durable position).
/// This test states the behaviour owed before the journal carries other
/// people's content.
#[test]
#[ignore = "G2: the open does not yet compare a checkpoint with the journal; recorded, not enforced"]
fn a_crafted_checkpoint_is_not_believed_over_the_journal() {
    let mut f = Fixture::new();
    for _ in 0..250 {
        f.send_page(f.type_into_page("a")).unwrap();
    }
    let seq = f
        .repo()
        .document(f.page)
        .unwrap()
        .unwrap()
        .latest_checkpoint_seq
        .expect("a checkpoint");
    let forged = loro::LoroDoc::new();
    forged.get_text("text").insert(0, "FORGED").unwrap();
    forged.commit();
    let bytes = forged.export(loro::ExportMode::Snapshot).unwrap();
    {
        let connection = connect(&f.backend.uri(f.workspace));
        connection
            .execute(
                "UPDATE loro_checkpoints SET snapshot = ?1, checksum = ?2 WHERE document_id = ?3 AND seq = ?4",
                rusqlite::params![
                    bytes,
                    checksum(&bytes),
                    f.page.to_storage(),
                    seq as i64
                ],
            )
            .unwrap();
    }
    let mut reopened = f.reopen();
    let opened = reopened
        .local_client()
        .snapshot(f.workspace, f.page)
        .map(|s| text_of(&s));
    eprintln!("open after a forged checkpoint -> {opened:?}");
    assert!(
        !matches!(&opened, Ok(text) if text.contains("FORGED")),
        "the open believed a checkpoint the journal does not support"
    );
}
