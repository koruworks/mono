// SPDX-License-Identifier: MPL-2.0

//! A very large document, or a very large edit, from a collaborator, through
//! the real Store over in-memory SQLite: how long each Store turn holds the
//! Store (prepare, commit), how long the judgement takes off it (stage), what
//! the commit's time is made of, and what follows once the document is held
//! (the person's next keystroke, a Room join, forwarding it on, and the
//! window's own copy importing what the Room hands it).
//!
//! Measurement only, ignored. Run by name, one at a time:
//!
//! ```text
//! cargo test -p koru-store-sqlite --lib big_document_through_the_store -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Every `&mut Store` call here is a turn the daemon makes under its one
//! Store mutex, so its duration is the lock hold. In-memory SQLite: no disk
//! and no fsync. The content is written with `koru-core`, as the app writes a
//! pasted paragraph. The gate's own steps are split in `koru-store-core`'s
//! `big_document_gate_steps`.
use super::*;
use koru_core::schema::{Parent, WorkspaceDoc};
use koru_store_core::scoped_content::{
    AccessFence, Carrier, Ceiling, ContentBatch, Context, Target,
};
use koru_store_core::service::CollaboratorStaging;
use std::time::{Duration, Instant};

fn context(f: &Fixture, profile: ProfileId, grant: FactId) -> Context {
    Context {
        target: Target {
            workspace: f.workspace,
            resource: f.page,
            genesis: f.genesis.id().unwrap(),
        },
        actor: bound(profile, [2; 16]),
        generation: Generation::Granted(grant),
        ceiling: Ceiling::Write,
        carrier: Carrier::Collaborator {
            endpoint_id: [2; 32],
        },
        fence: AccessFence::default(),
    }
}

struct Rows(Vec<(String, Duration)>);
impl Rows {
    fn time<T>(&mut self, label: impl Into<String>, step: impl FnOnce() -> T) -> T {
        let started = Instant::now();
        let out = step();
        self.0.push((label.into(), started.elapsed()));
        out
    }
    fn print(&self, title: &str) {
        eprintln!("\n=== {title}");
        for (label, took) in &self.0 {
            eprintln!("  {:<70} {:>10.1?}", label, took);
        }
    }
}

enum Send {
    /// The whole document, as the sender's whole-document retry sends it.
    Whole,
    /// Only what the receiver lacks, as an ordinary edit is sent.
    Edit,
}

/// One received transfer of `paragraphs` paragraphs totalling `chars`
/// characters, pasted by an Editor into the page both hold, through a fresh
/// Store; each phase timed.
fn through_the_store(title: &str, paragraphs: usize, chars: usize, send: Send) {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let peer = context(&f, editor, grant);
    // The receiver has had the page open and typed in it: its cached copy is
    // loaded and used.
    let frame = f.type_into_page("typed ");
    f.send_page(frame).unwrap();
    let before = f
        .store
        .local_client()
        .snapshot(f.workspace, f.page)
        .unwrap();

    // The writer's copy: the same page, a paste in Koru's shape.
    let mut writer = WorkspaceDoc::from_snapshot(&before).unwrap();
    writer.doc().set_peer_id(202).unwrap();
    let held = writer.doc().oplog_vv();
    // `paragraphs == 0` is review's shape: one paragraph, appended to in 50
    // commits of `chars / 50` characters (a long paste made as many edits,
    // each under the piece size).
    let (count, each) = match paragraphs {
        0 => (1, chars / 50),
        n => (n, chars / n),
    };
    for index in 0..count {
        let mut words = format!("pasted {index} ");
        words.push_str(&"x".repeat(each.saturating_sub(words.len())));
        writer
            .insert(
                Parent::Root,
                koru_core::node::Node::paragraph(&words).unwrap(),
            )
            .unwrap();
    }
    if paragraphs == 0 {
        let tree = writer.doc().get_tree("nodes");
        let node = *tree.nodes().last().unwrap();
        let text = tree
            .get_meta(node)
            .unwrap()
            .ensure_mergeable_text("text")
            .unwrap();
        for _ in 1..50 {
            text.insert(text.len_unicode(), &"z".repeat(each)).unwrap();
            writer.doc().commit();
        }
    }
    let source = writer.doc().oplog_vv();
    let ops: i64 = source
        .iter()
        .map(|(p, end)| (*end - held.get(p).copied().unwrap_or(0)).max(0) as i64)
        .sum();
    let total_ops: i64 = source.iter().map(|(_, end)| *end as i64).sum();
    let bytes = match send {
        Send::Whole => writer.doc().export(loro::ExportMode::Snapshot).unwrap(),
        Send::Edit => writer
            .doc()
            .export(loro::ExportMode::updates(&held))
            .unwrap(),
    };
    let sent = bytes.len();

    let mut rows = Rows(Vec::new());
    let prepared = rows.time("LOCK  prepare_collaborator_import", || {
        f.store
            .prepare_collaborator_import(
                peer.target,
                &peer,
                source.clone(),
                ContentBatch {
                    frames: vec![bytes],
                    reported_author: None,
                },
                f.keys.as_ref(),
                at(),
            )
            .unwrap()
    });
    let mut staged_ops = 0;
    let staged = rows.time(
        "off   stage_within (fork_at + the gate + export)",
        || match prepared.stage_within(u64::MAX, &mut staged_ops).unwrap() {
            CollaboratorStaging::Staged(staged) => staged,
            CollaboratorStaging::OverBudget { .. } => unreachable!(),
        },
    );
    let journal_before = f.repo().updates_after(f.page, None).unwrap().len();
    let committed = rows.time("LOCK  commit_collaborator_import (all of it)", || {
        f.store
            .commit_collaborator_import(staged, f.keys.as_ref(), &mut || Ok(()))
            .unwrap()
    });
    let room = committed.updates().to_vec();
    let journal = f.repo().updates_after(f.page, None).unwrap();
    assert_eq!(journal.len(), journal_before + 1, "one journal row");
    let row = journal.last().unwrap();

    // The commit's parts, each reproduced alone on the same bytes.
    // (a) The journal append and its transaction, on another Store's page.
    let g = Fixture::format_three();
    let state = f.repo().document(f.page).unwrap().unwrap();
    let batch = koru_store_core::ports::UpdateBatch {
        document: g.page,
        updates: vec![row.bytes.clone()],
        origins: vec![row.origin.clone()],
        version_vector: state.version_vector.clone(),
        frontiers: state.frontiers.clone(),
        received_at: at(),
    };
    let repo = g.repo();
    rows.time("  part  journal append + COMMIT (in-memory SQLite)", || {
        let tx = rusqlite::Transaction::new_unchecked(
            &repo.connection,
            rusqlite::TransactionBehavior::Immediate,
        )
        .unwrap();
        crate::workspace::collaboration::append(&tx, &batch).unwrap();
        tx.commit().unwrap();
    });
    // (b) The import into the cached open document as one export: what the
    // commit did before it took pieces (the commit's own row above is what it
    // does now).
    let open = loro::LoroDoc::new();
    open.import(&before).unwrap();
    let _ = open.get_deep_value();
    rows.time(
        "  part  import into the open document, one export (before)",
        || open.import(&row.bytes).unwrap(),
    );
    drop(open);

    // What follows. First a restart before anything else is written: the
    // Store opens the page from its last checkpoint and replays the journal.
    let mut reopened = f.reopen();
    rows.time(
        "LOCK  after a restart: first open of the page (replay)",
        || {
            reopened
                .local_client()
                .snapshot(f.workspace, f.page)
                .unwrap()
        },
    );
    drop(reopened);
    rows.time("LOCK  snapshot() (a Room join; the review's poll)", || {
        f.store
            .local_client()
            .snapshot(f.workspace, f.page)
            .unwrap()
    });
    let frame = f.type_into_page("a");
    rows.time("LOCK  the person's next keystroke (apply + flush)", || {
        f.send_page(frame).unwrap()
    });
    let frame = f.type_into_page("b");
    rows.time("LOCK  the keystroke after that", || {
        f.send_page(frame).unwrap()
    });
    let outgoing = rows.time("LOCK  prepare_collaborator_snapshot (forward on)", || {
        f.store
            .prepare_collaborator_snapshot(peer.target, &peer, f.keys.as_ref())
            .unwrap()
    });
    rows.time(
        "off   export_since the peer's old clock (forward on)",
        || outgoing.export_since(Some(&held)).unwrap(),
    );
    drop(outgoing);

    // The window's own copy: what the app's `drain` does with the bytes the
    // Room hands it (`WorkspaceDoc::import_frames`, which reindexes), on the
    // window's event-loop thread. The Room is handed the journal row, as
    // before pieces, so this is unchanged.
    assert_eq!(room, vec![row.bytes.clone()], "the Room's one update");
    let mut window = WorkspaceDoc::from_snapshot(&before).unwrap();
    let _ = window.doc().get_deep_value();
    rows.time(
        "APP   window copy: import_frames of the Room's update (unchanged)",
        || window.import_frames(&room).unwrap(),
    );
    let after = f
        .store
        .local_client()
        .snapshot(f.workspace, f.page)
        .unwrap();
    rows.time(
        "APP   window copy: open the document anew (from_snapshot)",
        || WorkspaceDoc::from_snapshot(&after).unwrap(),
    );

    rows.print(&format!(
        "{title}: {ops} operations added ({total_ops} in the document), sent {sent} bytes, journal row {} bytes, checkpoint snapshot {} bytes",
        row.bytes.len(),
        after.len()
    ));
}

/// A long paste from a collaborator is committed as before (one journal row
/// holding the gate's bytes, the same accepted clock) while the open
/// document takes it in causal pieces: the open document ends exactly where a
/// restart's replay of the journal does, and the Room's one update rebuilds
/// it in the copy the receiver held.
#[test]
fn a_long_paste_commits_one_row_and_the_open_document_matches_a_replay() {
    let mut f = Fixture::format_three();
    let (editor, grant) = f.member(Role::Editor);
    let peer = context(&f, editor, grant);
    let frame = f.type_into_page("typed ");
    f.send_page(frame).unwrap();
    let before = f
        .store
        .local_client()
        .snapshot(f.workspace, f.page)
        .unwrap();
    let mut writer = WorkspaceDoc::from_snapshot(&before).unwrap();
    writer.doc().set_peer_id(202).unwrap();
    let held = writer.doc().oplog_vv();
    writer
        .insert(
            Parent::Root,
            koru_core::node::Node::paragraph("x".repeat(100_000)).unwrap(),
        )
        .unwrap();
    let rows_before = f.repo().updates_after(f.page, None).unwrap().len();
    let staged = f
        .store
        .prepare_collaborator_import(
            peer.target,
            &peer,
            writer.doc().oplog_vv(),
            ContentBatch {
                frames: vec![
                    writer
                        .doc()
                        .export(loro::ExportMode::updates(&held))
                        .unwrap(),
                ],
                reported_author: None,
            },
            f.keys.as_ref(),
            at(),
        )
        .unwrap()
        .stage()
        .unwrap();
    let committed = f
        .store
        .commit_collaborator_import(staged, f.keys.as_ref(), &mut || Ok(()))
        .unwrap();
    // Stored as before: one row, the accepted clock the writer's.
    let journal = f.repo().updates_after(f.page, None).unwrap();
    assert_eq!(journal.len(), rows_before + 1);
    let state = f.repo().document(f.page).unwrap().unwrap();
    assert_eq!(
        loro::VersionVector::decode(&state.version_vector).unwrap(),
        writer.doc().oplog_vv()
    );
    // Handed on as one update, as before pieces.
    let updates = committed.updates();
    assert_eq!(updates.len(), 1);
    let window = loro::LoroDoc::new();
    window.import(&before).unwrap();
    assert!(window.import(&updates[0]).unwrap().pending.is_none());
    let accepted = |bytes: &[u8]| {
        let doc = loro::LoroDoc::new();
        doc.import(bytes).unwrap();
        (doc.oplog_vv(), doc.get_deep_value())
    };
    let open = accepted(
        &f.store
            .local_client()
            .snapshot(f.workspace, f.page)
            .unwrap(),
    );
    let replayed = accepted(
        &f.reopen()
            .local_client()
            .snapshot(f.workspace, f.page)
            .unwrap(),
    );
    assert_eq!(open, replayed, "the open document and a restart's replay");
    assert_eq!(
        (window.oplog_vv(), window.get_deep_value()),
        open,
        "the Room's update rebuilds the accepted document"
    );
    assert_eq!(
        open.1,
        writer.doc().get_deep_value(),
        "the writer's document"
    );
}

/// The bar for what windows receive: for a commit the open document takes
/// whole (a short edit) and one it takes in pieces (a long paste), what a
/// Room is handed is exactly the gate's own bytes, the journal row, one
/// update, as before pieces.
#[test]
fn a_room_is_handed_the_journal_row_for_an_uncut_and_a_cut_commit() {
    for (what, chars) in [("uncut", 300usize), ("cut", 100_000)] {
        let mut f = Fixture::format_three();
        let (editor, grant) = f.member(Role::Editor);
        let peer = context(&f, editor, grant);
        let before = f
            .store
            .local_client()
            .snapshot(f.workspace, f.page)
            .unwrap();
        let mut writer = WorkspaceDoc::from_snapshot(&before).unwrap();
        writer.doc().set_peer_id(202).unwrap();
        let held = writer.doc().oplog_vv();
        writer
            .insert(
                Parent::Root,
                koru_core::node::Node::paragraph("x".repeat(chars)).unwrap(),
            )
            .unwrap();
        let committed = f
            .store
            .prepare_collaborator_import(
                peer.target,
                &peer,
                writer.doc().oplog_vv(),
                ContentBatch {
                    frames: vec![
                        writer
                            .doc()
                            .export(loro::ExportMode::updates(&held))
                            .unwrap(),
                    ],
                    reported_author: None,
                },
                f.keys.as_ref(),
                at(),
            )
            .unwrap()
            .stage()
            .and_then(|staged| {
                f.store
                    .commit_collaborator_import(staged, f.keys.as_ref(), &mut || Ok(()))
            })
            .unwrap();
        let journal = f.repo().updates_after(f.page, None).unwrap();
        let row = &journal.last().unwrap().bytes;
        assert_eq!(
            committed.updates(),
            std::slice::from_ref(row),
            "{what}: the Room is handed exactly the journal row"
        );
    }
}

/// Review 4's two shapes through a real Store, and the 1,000-paragraph
/// contrast.
#[test]
#[ignore = "measurement: a large received document through the Store"]
fn big_document_through_the_store() {
    through_the_store(
        "A. whole document, one paragraph of 1.5 M characters",
        1,
        1_500_000,
        Send::Whole,
    );
    through_the_store(
        "B. single edit, one paragraph of 1.0 M characters",
        1,
        1_000_000,
        Send::Edit,
    );
    through_the_store(
        "C. single edit, 1,000 paragraphs, 1.0 M characters",
        1_000,
        1_000_000,
        Send::Edit,
    );
    through_the_store(
        "E. single edit, one paragraph appended in 50 commits of 19,999",
        0,
        50 * 19_999,
        Send::Edit,
    );
}

/// The sender's side, and anyone's own paste: the app hands its Store the
/// person's own paste of one long paragraph through the local edit path
/// (`apply_update` and `flush`), in a private workspace and in a shared one.
/// That path is released code and unchanged here; this measures what it
/// holds the Store for.
#[test]
#[ignore = "measurement: a long paste through the local edit path"]
fn big_paste_through_the_local_edit_path() {
    let mut f = Fixture::format_three();
    let private = f
        .store
        .create_workspace(f.owner.profile, "Private", at())
        .unwrap()
        .id;
    let private_page = f
        .store
        .local_client()
        .create_document(private, "Big", "page", None, None, at())
        .unwrap()
        .0;
    // Content first, as the shared page has: a paste into an empty document
    // takes Loro's fast path and would not compare.
    f.store
        .local_client()
        .apply_update(
            private,
            private_page,
            f.source.export(loro::ExportMode::all_updates()).unwrap(),
            at(),
            UpdateOrigin::Store,
        )
        .unwrap();
    f.store
        .local_client()
        .flush(private, private_page, at())
        .unwrap();
    let mut rows = Rows(Vec::new());
    for (label, workspace, page) in [
        ("private page", private, private_page),
        ("shared page", f.workspace, f.page),
    ] {
        let before = f.store.local_client().snapshot(workspace, page).unwrap();
        let mut window = WorkspaceDoc::from_snapshot(&before).unwrap();
        window.doc().set_peer_id(303).unwrap();
        let held = window.doc().oplog_vv();
        let pasted = rows.time(
            format!("APP   {label}: the window's own paste of 1.5 M characters"),
            || {
                window
                    .insert(
                        Parent::Root,
                        koru_core::node::Node::paragraph("x".repeat(1_500_000)).unwrap(),
                    )
                    .unwrap()
            },
        );
        let _ = pasted;
        let update = window
            .doc()
            .export(loro::ExportMode::updates(&held))
            .unwrap();
        let publication = (workspace == f.workspace).then(|| f.publication(page).unwrap());
        rows.time(format!("LOCK  {label}: apply_update + flush"), || {
            let mut client = match &publication {
                Some(publication) => f.store.local_client_with_publication(publication.clone()),
                None => f.store.local_client(),
            };
            client
                .apply_update(workspace, page, update, at(), UpdateOrigin::Store)
                .unwrap();
            client.flush(workspace, page, at()).unwrap();
        });
    }
    rows.print("A person's own paste of one 1.5 M-character paragraph");
}

/// A large document of ordinary shape, sent whole: many short paragraphs.
#[test]
#[ignore = "measurement: a large received document through the Store"]
fn big_document_through_the_store_many_paragraphs() {
    through_the_store(
        "D. whole document, 20,000 paragraphs, 1.2 M characters",
        20_000,
        1_200_000,
        Send::Whole,
    );
}
