// SPDX-License-Identifier: MPL-2.0

use super::crafted::CRAFTED;
use super::*;
use loro::{ExportMode, LoroDoc, TreeParentId};

/// A working document of several peers: a tree of nodes whose metadata holds
/// rich text, typed with deletes and marks, merged from concurrent branches.
fn working_document(edits: usize, peers: u64) -> LoroDoc {
    let doc = LoroDoc::new();
    doc.set_peer_id(1).unwrap();
    let tree = doc.get_tree("nodes");
    doc.get_map("meta").insert("schema", 3).unwrap();
    let root = tree.create(TreeParentId::Root).unwrap();
    let title = tree
        .get_meta(root)
        .unwrap()
        .insert_container("text", loro::LoroText::new())
        .unwrap();
    doc.commit();
    let base = doc.export(ExportMode::Snapshot).unwrap();
    for p in 0..peers {
        let branch = LoroDoc::new();
        branch.import(&base).unwrap();
        branch.set_peer_id(100 + p).unwrap();
        let tree = branch.get_tree("nodes");
        let node = tree.create(TreeParentId::Root).unwrap();
        let meta = tree.get_meta(node).unwrap();
        meta.insert("kind", "paragraph").unwrap();
        let text = meta
            .insert_container("text", loro::LoroText::new())
            .unwrap();
        for i in 0..edits / peers as usize {
            let len = text.len_unicode();
            text.insert(len, if i % 40 == 0 { "\n" } else { "word " })
                .unwrap();
            if i % 9 == 0 && len > 12 {
                text.delete(len / 3, 2).unwrap();
            }
            if i % 23 == 0 && len > 8 {
                text.mark(1..5, "bold", true).unwrap();
            }
            if i % 200 == 0 {
                branch.commit();
            }
        }
        branch.commit();
        doc.import(&branch.export(ExportMode::all_updates()).unwrap())
            .unwrap();
    }
    title.insert(0, "title").unwrap();
    doc.commit();
    doc
}

/// An update from a peer that has seen `snapshot`: what a member's edit is.
fn remote_update(snapshot: &[u8], peer: u64) -> Vec<u8> {
    let remote = LoroDoc::new();
    remote.import(snapshot).unwrap();
    let before = remote.oplog_vv();
    remote.set_peer_id(peer).unwrap();
    remote.get_text("text").insert(0, "z").unwrap();
    remote.commit();
    remote.export(ExportMode::updates(&before)).unwrap()
}

#[test]
fn a_non_normal_header_frontier_is_refused_at_both_depths_without_panicking() {
    // What a plain fast import makes of it: no error, nothing pending, and an
    // internal one-entry frontier map no honest import produces.
    let raw = LoroDoc::new();
    let status = raw.import(&CRAFTED).unwrap();
    assert!(status.pending.is_none() && !raw.is_shallow());
    assert_eq!(raw.oplog_frontiers().len(), 1);
    assert!(!normal_frontier(&raw.oplog_frontiers()));
    std::mem::forget(raw);
    for depth in [Depth::Rebuild, Depth::Structural] {
        let refused = admit_snapshot(&CRAFTED, depth).err().unwrap();
        assert_eq!(refused.message(), NON_NORMAL, "{depth:?}");
    }
}

#[test]
fn honest_snapshots_rebuild_to_the_same_clocks_and_values_deterministically() {
    for (edits, peers) in [(0usize, 1u64), (400, 2), (4_000, 4)] {
        let doc = working_document(edits, peers);
        let original = doc.export(ExportMode::Snapshot).unwrap();
        let rebuilt = admit_snapshot(&original, Depth::Rebuild).unwrap();
        assert!(same_entries(&rebuilt.doc.oplog_vv(), &doc.oplog_vv()));
        assert_eq!(
            rebuilt.doc.oplog_frontiers().encode(),
            doc.oplog_frontiers().encode()
        );
        assert_eq!(rebuilt.doc.get_deep_value(), doc.get_deep_value());
        // Identical input rebuilds to identical bytes, so an exact replay of
        // the same resource into the same stage compares equal.
        let again = admit_snapshot(&original, Depth::Rebuild).unwrap();
        assert_eq!(again.snapshot, rebuilt.snapshot);
        // The rebuilt export passes the gate again, structurally.
        let structural = admit_snapshot(&rebuilt.snapshot, Depth::Structural).unwrap();
        assert_eq!(structural.snapshot, rebuilt.snapshot);
    }
}

#[test]
fn zero_counter_padding_compares_equal_to_loro_but_not_entry_for_entry() {
    let doc = working_document(40, 2);
    let mut padded_bytes = doc.oplog_vv().encode();
    // Raise the count by one and append peer 9 at counter zero.
    padded_bytes[0] += 1;
    padded_bytes.extend_from_slice(&[9, 0]);
    let padded = loro::VersionVector::decode(&padded_bytes).unwrap();
    assert_eq!(padded.len(), doc.oplog_vv().len() + 1);
    assert!(!same_entries(&padded, &doc.oplog_vv()));
    assert!(same_entries(&doc.oplog_vv(), &doc.oplog_vv()));
}

/// Runs one ignored child test of this binary in its own process: an abort
/// there (Loro's poisoned-mutex double panic ends in 0xc0000409) cannot take
/// the suite down, and its outcome is still asserted.
fn run_child(name: &str) -> (bool, String) {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            name,
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .output()
        .unwrap();
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    (output.status.success(), text)
}

/// Review W9b, item 2: a document the gate admitted keeps taking members'
/// edits, and the crafted one never gets that far. The negative control
/// shows the hazard is real: the crafted snapshot imported raw, then one
/// remote update, kills its process.
#[test]
fn admitted_documents_take_remote_updates_and_the_raw_crafted_one_kills_its_process() {
    let (ok, output) =
        run_child("bootstrap::snapshot::tests::child_admitted_documents_take_remote_updates");
    assert!(ok, "{output}");
    assert!(
        output.contains("child: admitted documents survived remote updates"),
        "{output}"
    );
    let (ok, output) =
        run_child("bootstrap::snapshot::tests::child_raw_crafted_document_then_one_remote_update");
    assert!(
        !ok,
        "the raw crafted document survived a remote update: {output}"
    );
    assert!(
        output.contains("child: importing a remote update into the raw crafted document"),
        "{output}"
    );
}

#[test]
#[ignore = "child process of admitted_documents_take_remote_updates_and_the_raw_crafted_one_kills_its_process"]
fn child_admitted_documents_take_remote_updates() {
    for depth in [Depth::Rebuild, Depth::Structural] {
        assert_eq!(
            admit_snapshot(&CRAFTED, depth).err().unwrap().message(),
            NON_NORMAL
        );
    }
    let doc = working_document(4_000, 4);
    let original = doc.export(ExportMode::Snapshot).unwrap();
    let admitted = admit_snapshot(&original, Depth::Rebuild).unwrap();
    // The admitted document itself, and the installed bytes reopened the way
    // the Store opens a document, each take a member's edit and a local one.
    let reopened = LoroDoc::new();
    reopened.import(&admitted.snapshot).unwrap();
    for (live, peer) in [(&admitted.doc, 7u64), (&reopened, 8)] {
        live.import(&remote_update(&admitted.snapshot, peer))
            .unwrap();
        live.set_peer_id(peer + 100).unwrap();
        live.get_text("text").insert(0, "y").unwrap();
        live.commit();
        live.import(&remote_update(&admitted.snapshot, peer + 200))
            .unwrap();
        assert!(normal_frontier(&live.oplog_frontiers()));
    }
    drop(reopened);
    drop(admitted);
    println!("child: admitted documents survived remote updates");
}

#[test]
#[ignore = "child process: demonstrates the abort the gate exists to prevent"]
fn child_raw_crafted_document_then_one_remote_update() {
    let raw = LoroDoc::new();
    raw.import(&CRAFTED).unwrap();
    let honest = LoroDoc::new();
    honest.set_peer_id(128).unwrap();
    honest
        .get_text("text")
        .insert(0, "original history")
        .unwrap();
    honest.commit();
    let update = remote_update(&honest.export(ExportMode::Snapshot).unwrap(), 5);
    println!("child: importing a remote update into the raw crafted document");
    let _ = raw.import(&update);
    println!("child: the raw crafted document survived");
}

/// Review W9b, the cost of the gate on a document of realistic size, against
/// a plain fast import. Measurement only.
#[test]
#[ignore = "measurement: snapshot gate cost per document"]
fn snapshot_gate_cost_on_a_working_document() {
    use std::time::Instant;
    for (edits, peers) in [(20_000usize, 4u64), (80_000, 8)] {
        let doc = working_document(edits, peers);
        let snapshot = doc.export(ExportMode::Snapshot).unwrap();
        let started = Instant::now();
        let plain = LoroDoc::new();
        plain.import(&snapshot).unwrap();
        let fast = started.elapsed();
        let started = Instant::now();
        admit_snapshot(&snapshot, Depth::Structural).unwrap();
        let structural = started.elapsed();
        let started = Instant::now();
        admit_snapshot(&snapshot, Depth::Rebuild).unwrap();
        let rebuild = started.elapsed();
        eprintln!(
            "{edits} edits, {peers} peers, {} snapshot bytes: fast import {fast:?}, structural gate {structural:?}, rebuild gate {rebuild:?}",
            snapshot.len()
        );
    }
}
