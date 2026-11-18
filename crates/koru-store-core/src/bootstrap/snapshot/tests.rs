// SPDX-License-Identifier: MPL-2.0

use super::crafted::CRAFTED;
use super::*;
use loro::{ExportMode, LoroDoc, LoroValue, TreeParentId};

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
    let received = admit_received(&CRAFTED).err().unwrap();
    assert_eq!(received.code(), Code::CrdtRejected);
    assert_eq!(received.message(), NON_NORMAL);
    let own = read_own(&CRAFTED).err().unwrap();
    assert_eq!(own.code(), Code::CorruptState);
    assert_eq!(own.message(), NON_NORMAL);
}

#[test]
fn honest_snapshots_rebuild_to_the_same_clocks_and_values_deterministically() {
    for (edits, peers) in [(0usize, 1u64), (400, 2), (4_000, 4)] {
        let doc = working_document(edits, peers);
        let original = doc.export(ExportMode::Snapshot).unwrap();
        let rebuilt = admit_received(&original).unwrap();
        assert!(same_entries(&rebuilt.doc.oplog_vv(), &doc.oplog_vv()));
        assert_eq!(
            rebuilt.doc.oplog_frontiers().encode(),
            doc.oplog_frontiers().encode()
        );
        assert_eq!(rebuilt.doc.get_deep_value(), doc.get_deep_value());
        // Identical input rebuilds to identical bytes, so an exact replay of
        // the same resource into the same stage compares equal.
        let again = admit_received(&original).unwrap();
        assert_eq!(again.snapshot, rebuilt.snapshot);
        // The rebuilt export passes the own-bytes gate.
        let own = read_own(&rebuilt.snapshot).unwrap();
        assert_eq!(own.get_deep_value(), doc.get_deep_value());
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
    assert_eq!(
        admit_received(&CRAFTED).err().unwrap().message(),
        NON_NORMAL
    );
    assert_eq!(read_own(&CRAFTED).err().unwrap().message(), NON_NORMAL);
    let doc = working_document(4_000, 4);
    let original = doc.export(ExportMode::Snapshot).unwrap();
    let admitted = admit_received(&original).unwrap();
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
        read_own(&snapshot).unwrap();
        let structural = started.elapsed();
        let started = Instant::now();
        admit_received(&snapshot).unwrap();
        let rebuild = started.elapsed();
        eprintln!(
            "{edits} edits, {peers} peers, {} snapshot bytes: fast import {fast:?}, own-bytes gate {structural:?}, received gate {rebuild:?}",
            snapshot.len()
        );
    }
}

/// Small limits, so each bound is exercised on a small document.
const SMALL: Limits = Limits {
    peers: 3,
    changes: 4,
    ops: 40,
    decoded: 400,
    nesting: 4,
    tree_depth: 4,
};

fn refusal(bytes: &[u8], limits: &Limits) -> String {
    match received(bytes, limits) {
        Ok(_) => "admitted".to_owned(),
        Err(refusal) => refusal.into_error().message().to_owned(),
    }
}

/// Review W9c, item 3: each bound refuses on the header facts, before the
/// rebuild; and a document inside every bound is admitted.
#[test]
fn each_bound_refuses_a_document_beyond_it_and_admits_one_inside() {
    let inside = LoroDoc::new();
    inside.set_peer_id(1).unwrap();
    inside.get_text("t").insert(0, "inside").unwrap();
    inside.commit();
    assert_eq!(
        refusal(&inside.export(ExportMode::Snapshot).unwrap(), &SMALL),
        "admitted"
    );
    let peers = LoroDoc::new();
    for peer in 1..=4 {
        peers.set_peer_id(peer).unwrap();
        peers.get_text("t").insert(0, "x").unwrap();
        peers.commit();
    }
    assert_eq!(
        refusal(&peers.export(ExportMode::Snapshot).unwrap(), &SMALL),
        TOO_MANY_PEERS
    );
    let ops = LoroDoc::new();
    ops.set_peer_id(1).unwrap();
    ops.get_text("t").insert(0, &"o".repeat(41)).unwrap();
    ops.commit();
    assert_eq!(
        refusal(&ops.export(ExportMode::Snapshot).unwrap(), &SMALL),
        TOO_MANY_OPS
    );
    // Five changes by two alternating peers, each a single character.
    let changes = LoroDoc::new();
    for i in 0..5u64 {
        changes.set_peer_id(1 + i % 2).unwrap();
        changes.get_text("t").insert(0, "c").unwrap();
        changes.commit();
    }
    assert_eq!(
        refusal(&changes.export(ExportMode::Snapshot).unwrap(), &SMALL),
        TOO_MANY_CHANGES
    );
    // One map write (one operation) whose value decodes past the size bound.
    let large = LoroDoc::new();
    large.set_peer_id(1).unwrap();
    large.get_map("m").insert("v", "l".repeat(500)).unwrap();
    large.commit();
    assert_eq!(
        refusal(&large.export(ExportMode::Snapshot).unwrap(), &SMALL),
        TOO_LARGE
    );
}

/// Review W9c, item 1: container nesting and value nesting past the bound
/// refuse, counted without recursion; nesting at the bound is admitted.
#[test]
fn nesting_beyond_the_bound_refuses_and_at_the_bound_is_admitted() {
    let nested = |levels: usize| {
        let doc = LoroDoc::new();
        doc.set_peer_id(1).unwrap();
        let mut map = doc.get_map("m");
        for _ in 0..levels {
            map = map.insert_container("c", loro::LoroMap::new()).unwrap();
        }
        doc.commit();
        doc.export(ExportMode::Snapshot).unwrap()
    };
    // A root map holding four levels of child maps: nesting 4.
    assert_eq!(refusal(&nested(4), &SMALL), "admitted");
    assert_eq!(refusal(&nested(5), &SMALL), TOO_DEEP);
    let literal = |levels: usize| {
        let mut value = LoroValue::from(1i64);
        for _ in 1..levels {
            value = LoroValue::List(vec![value].into());
        }
        let doc = LoroDoc::new();
        doc.set_peer_id(1).unwrap();
        doc.get_map("m").insert("v", value).unwrap();
        doc.commit();
        doc.export(ExportMode::Snapshot).unwrap()
    };
    // The map's own value is one level; the literal adds the rest.
    assert_eq!(refusal(&literal(3), &SMALL), "admitted");
    assert_eq!(refusal(&literal(4), &SMALL), TOO_DEEP);
    // Tree depth is node parentage, counted from the flat node list.
    // (Node entries carry ids and positions, so size is not what is tested.)
    let roomy = Limits {
        decoded: 1 << 20,
        ..SMALL
    };
    assert_eq!(refusal(&deep_tree(4), &roomy), "admitted");
    assert_eq!(refusal(&deep_tree(5), &roomy), TOO_DEEP);
}

/// A tree of `levels` nodes, each the only child of the one before.
fn deep_tree(levels: usize) -> Vec<u8> {
    let doc = LoroDoc::new();
    doc.set_peer_id(1).unwrap();
    let tree = doc.get_tree("nodes");
    let mut parent = TreeParentId::Root;
    for _ in 0..levels {
        parent = TreeParentId::Node(tree.create(parent).unwrap());
    }
    doc.commit();
    let bytes = doc.export(ExportMode::Snapshot).unwrap();
    std::mem::forget(doc);
    bytes
}

/// Review W9c, items 1, 2 and 4, in a process of their own: a 10,000-level
/// container nesting (which overflowed a 2 MiB stack inside the old gate's
/// deep value), a 50,000-level tree, state sections truncated or of the wrong container type
/// (which an unrebuilt read panics on, then aborts), and a governance unit
/// with its meta state cut short (the admission path) are all refused cleanly
/// by both entry points, and an honest snapshot is still admitted in the same
/// process afterwards.
#[test]
fn malformed_and_over_deep_snapshots_are_refused_cleanly_in_a_child_process() {
    let (ok, output) =
        run_child("bootstrap::snapshot::tests::child_malformed_and_over_deep_snapshots");
    assert!(ok, "{output}");
    assert!(
        output.contains("child: every malformed snapshot refused"),
        "{output}"
    );
}

#[test]
#[ignore = "child process of malformed_and_over_deep_snapshots_are_refused_cleanly_in_a_child_process"]
fn child_malformed_and_over_deep_snapshots() {
    use super::crafted::{STATE_TRUNCATED, STATE_TYPE_MISMATCH, UNIT_HONEST, UNIT_META_TRUNCATED};
    // Built on a large stack: building and exporting is not what is tested.
    let deep = std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(|| {
            let doc = LoroDoc::new();
            doc.set_peer_id(7).unwrap();
            let mut map = doc.get_map("m");
            for _ in 0..10_000 {
                map = map.insert_container("c", loro::LoroMap::new()).unwrap();
            }
            doc.commit();
            let bytes = doc.export(ExportMode::Snapshot).unwrap();
            std::mem::forget(doc);
            bytes
        })
        .unwrap()
        .join()
        .unwrap();
    // Called from a 2 MiB thread, like tokio's blocking pool.
    let deep_outcome = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || {
            (
                admit_received(&deep).err().map(|e| e.message().to_owned()),
                read_own(&deep).err().map(|e| e.message().to_owned()),
            )
        })
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(deep_outcome.0.as_deref(), Some(TOO_DEEP));
    assert_eq!(deep_outcome.1.as_deref(), Some(TOO_DEEP));
    // A 50,000-level tree: Loro's own tree value and snapshot export recurse
    // once per level; the gate measures the depth from the flat node list
    // and refuses before either runs.
    let tree = std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(|| deep_tree(50_000))
        .unwrap()
        .join()
        .unwrap();
    let tree_outcome = std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || {
            (
                admit_received(&tree).err().map(|e| e.message().to_owned()),
                read_own(&tree).err().map(|e| e.message().to_owned()),
            )
        })
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(tree_outcome.0.as_deref(), Some(TOO_DEEP));
    assert_eq!(tree_outcome.1.as_deref(), Some(TOO_DEEP));
    for (name, bytes) in [
        ("state truncated", &STATE_TRUNCATED[..]),
        ("state of the wrong type", &STATE_TYPE_MISMATCH[..]),
        ("unit meta truncated", &UNIT_META_TRUNCATED[..]),
    ] {
        let received = admit_received(bytes).err();
        let own = read_own(bytes).err();
        println!("child: {name}: received {received:?}; own {own:?}");
        assert!(received.is_some() && own.is_some(), "{name}");
    }
    let rebuilt = super::super::rebuild_received_snapshot(&UNIT_HONEST).unwrap();
    let unit = LoroDoc::new();
    unit.import(&rebuilt).unwrap();
    assert_eq!(
        unit.get_map("meta")
            .get("schema_version")
            .unwrap()
            .into_value()
            .unwrap(),
        LoroValue::from(3i64)
    );
    let honest = working_document(400, 2)
        .export(ExportMode::Snapshot)
        .unwrap();
    admit_received(&honest).unwrap();
    read_own(&honest).unwrap();
    println!("child: every malformed snapshot refused");
}

/// Review W9c, item 3: a document at each real bound, through the received
/// gate. Measurement only: time here; the memory figures come from the
/// scratch probe recorded in the commit, which reads the process working set.
#[test]
#[ignore = "measurement: the received gate at each real bound"]
fn received_gate_at_each_real_bound() {
    use std::time::Instant;
    let time = |name: &str, doc: LoroDoc| {
        let snapshot = doc.export(ExportMode::Snapshot).unwrap();
        drop(doc);
        let started = Instant::now();
        let outcome = admit_received(&snapshot).map(|_| ());
        eprintln!(
            "{name}: {} bytes, {:?}: {outcome:?}",
            snapshot.len(),
            started.elapsed()
        );
    };
    let doc = LoroDoc::new();
    for i in 0..LIMITS.changes {
        doc.set_peer_id(1 + (i % 1000) as u64).unwrap();
        doc.get_text("t").insert(0, "x").unwrap();
        doc.commit();
    }
    time("changes at the bound (1,000 alternating peers)", doc);
    let doc = LoroDoc::new();
    for peer in 0..LIMITS.peers as u64 {
        doc.set_peer_id(1 + peer).unwrap();
        doc.get_text("t").insert(0, "x").unwrap();
        doc.commit();
    }
    time("peers at the bound", doc);
    let doc = LoroDoc::new();
    doc.set_peer_id(1).unwrap();
    doc.get_text("t")
        .insert(0, &"a".repeat(LIMITS.ops as usize))
        .unwrap();
    doc.commit();
    time("operations at the bound (one insert)", doc);
}

/// A collaborator's live edits pass the update gate: the Join's crafted
/// snapshots offered as edits, edits a peer can make honestly with Loro but
/// past the bounds, and broken bytes are each refused without a panic or an
/// abort, in a child process where an abort is possible; an honest edit to
/// the same live document is still taken afterwards, in the same process,
/// and the document keeps taking edits.
#[test]
fn crafted_and_unbounded_edits_are_refused_and_honest_ones_still_land_in_a_child_process() {
    let (ok, output) = run_child(
        "bootstrap::snapshot::tests::child_crafted_and_unbounded_edits_against_a_live_document",
    );
    assert!(ok, "{output}");
    assert!(
        output.contains("child: every crafted edit refused; honest edits still land"),
        "{output}"
    );
}

#[test]
#[ignore = "child process of crafted_and_unbounded_edits_are_refused_and_honest_ones_still_land_in_a_child_process"]
fn child_crafted_and_unbounded_edits_against_a_live_document() {
    use super::crafted::{STATE_TRUNCATED, STATE_TYPE_MISMATCH, UNIT_HONEST, UNIT_META_TRUNCATED};
    let live = working_document(2_000, 3);
    let snapshot = live.export(ExportMode::Snapshot).unwrap();
    // Edits Loro itself makes, past the bounds: built on a large stack.
    let (deep_map, deep_tree_edit) = {
        let base = snapshot.clone();
        std::thread::Builder::new()
            .stack_size(256 << 20)
            .spawn(move || {
                let doc = LoroDoc::new();
                doc.import(&base).unwrap();
                let before = doc.oplog_vv();
                doc.set_peer_id(70).unwrap();
                let mut map = doc.get_map("deep");
                for _ in 0..1_000 {
                    map = map.insert_container("c", loro::LoroMap::new()).unwrap();
                }
                doc.commit();
                let deep_map = doc.export(ExportMode::updates(&before)).unwrap();
                let before = doc.oplog_vv();
                doc.set_peer_id(71).unwrap();
                let tree = doc.get_tree("deep_tree");
                let mut parent = TreeParentId::Root;
                for _ in 0..(LIMITS.tree_depth + 10) {
                    parent = TreeParentId::Node(tree.create(parent).unwrap());
                }
                doc.commit();
                let deep_tree = doc.export(ExportMode::updates(&before)).unwrap();
                std::mem::forget(doc);
                (deep_map, deep_tree)
            })
            .unwrap()
            .join()
            .unwrap()
    };
    let honest = remote_update(&snapshot, 9);
    let mut flipped = honest.clone();
    let last = flipped.len() - 1;
    flipped[last] ^= 0x55;
    let truncated = honest[..honest.len() / 2].to_vec();
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("the W9b crafted snapshot", CRAFTED.to_vec()),
        ("a truncated state section", STATE_TRUNCATED.to_vec()),
        ("a mistyped state section", STATE_TYPE_MISMATCH.to_vec()),
        ("a truncated unit", UNIT_META_TRUNCATED.to_vec()),
        ("a map nested 1,000 deep", deep_map),
        ("a tree past the depth bound", deep_tree_edit),
        ("an edit with a broken checksum", flipped),
        ("a truncated edit", truncated),
        (
            "bytes that are not Loro's",
            vec![0x6c, 0x6f, 0x72, 0x6f, 1, 2, 3],
        ),
        ("nothing", Vec::new()),
    ];
    // Called from a 2 MiB thread, like tokio's blocking pool.
    let refused = {
        let live = live.fork();
        std::thread::Builder::new()
            .stack_size(2 << 20)
            .spawn(move || {
                cases
                    .into_iter()
                    .map(|(what, bytes)| {
                        let outcome =
                            admit_received_updates(live.fork(), vec![bytes], u64::MAX, &mut 0);
                        (what, outcome.err().map(|error| error.message().to_owned()))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap()
            .join()
            .unwrap()
    };
    for (what, refusal) in &refused {
        println!("child: {what}: {refusal:?}");
        assert!(refusal.is_some(), "{what} was admitted");
    }
    // An honest snapshot of an unrelated document merges like any concurrent
    // edit (its roots sit beside this document's): honest bytes, admitted
    // as Loro's own export, as a writer's ordinary edits could add the same.
    assert!(admit(&live, UNIT_HONEST.to_vec()).is_ok());
    // An honest edit lands, as computed bytes, and the live document keeps
    // taking edits from both sides.
    let admitted = admit(&live, honest.clone()).unwrap();
    let doc = admitted.doc;
    live.import(&admitted.updates).unwrap();
    assert_eq!(live.oplog_vv(), doc.oplog_vv());
    assert_eq!(live.get_deep_value(), doc.get_deep_value());
    live.import(&remote_update(&snapshot, 11)).unwrap();
    live.set_peer_id(12).unwrap();
    live.get_text("text").insert(0, "local").unwrap();
    live.commit();
    assert!(normal_frontier(&live.oplog_frontiers()));
    // A whole honest snapshot as the edit also lands, as only its changes.
    let other = LoroDoc::new();
    other.import(&snapshot).unwrap();
    other.set_peer_id(13).unwrap();
    other.get_text("text").insert(0, "from a snapshot").unwrap();
    other.commit();
    let whole = other.export(ExportMode::Snapshot).unwrap();
    let admitted = admit(&live, whole).unwrap();
    live.import(&admitted.updates).unwrap();
    assert!(live.oplog_vv().includes_vv(&other.oplog_vv()));
    println!("child: every crafted edit refused; honest edits still land");
}

/// One received edit through the gate with no content budget: admitted, or
/// the gate's refusal.
fn admit(live: &LoroDoc, bytes: Vec<u8>) -> Result<AdmittedUpdates> {
    match admit_received_updates(live.fork(), vec![bytes], u64::MAX, &mut 0)? {
        Admission::Admitted(admitted) => Ok(admitted),
        Admission::OverBudget { .. } => panic!("over a budget of u64::MAX"),
    }
}

/// The gate charges what an edit makes it import: every operation, summed
/// over every container, deletes included, never a net length or the most
/// added to one container. A paragraph new in the edit (a container the live
/// copy lacks), typed and then deleted down to one character, and a second
/// paragraph: all of it is counted. An edit declaring more than the budget
/// waits with that count, decided from its header before anything is
/// imported; within the budget it is admitted, and what was staged is
/// reported either way.
#[test]
fn the_gate_counts_every_operation_an_edit_imports_against_the_budget() {
    let live = LoroDoc::new();
    live.set_peer_id(1).unwrap();
    live.get_map("meta").insert("schema", 3).unwrap();
    live.commit();
    let base = live.export(ExportMode::Snapshot).unwrap();
    let writer = LoroDoc::new();
    writer.import(&base).unwrap();
    writer.set_peer_id(2).unwrap();
    let before = writer.oplog_vv();
    let first = writer
        .get_map("meta")
        .insert_container("first", loro::LoroText::new())
        .unwrap();
    first.insert(0, &"x".repeat(5_000)).unwrap();
    writer.commit();
    first.delete(1, 4_999).unwrap();
    let second = writer
        .get_map("meta")
        .insert_container("second", loro::LoroText::new())
        .unwrap();
    second.insert(0, &"y".repeat(3_000)).unwrap();
    writer.commit();
    let edit = writer.export(ExportMode::updates(&before)).unwrap();
    let ops = u64::try_from(
        writer.oplog_vv().get(&2).copied().unwrap_or(0) - before.get(&2).copied().unwrap_or(0),
    )
    .unwrap();
    assert!(
        ops >= 5_000 + 4_999 + 3_000,
        "Loro counted {ops} operations"
    );
    let mut staged = 0;
    match admit_received_updates(live.fork(), vec![edit.clone()], ops - 1, &mut staged).unwrap() {
        Admission::OverBudget { ops: declared } => assert_eq!(declared, ops),
        Admission::Admitted(_) => panic!("an edit over its budget was admitted"),
    }
    assert_eq!(staged, 0, "an edit over its budget was imported");
    match admit_received_updates(live.fork(), vec![edit], ops, &mut staged).unwrap() {
        Admission::Admitted(admitted) => {
            assert_eq!(staged, ops);
            live.import(&admitted.updates).unwrap();
        }
        Admission::OverBudget { ops } => panic!("an edit within its budget waits: {ops}"),
    }
    // What an edit adds, not what the document already holds.
    let before = writer.oplog_vv();
    second.insert(0, "abc").unwrap();
    writer.commit();
    let small = writer.export(ExportMode::updates(&before)).unwrap();
    match admit_received_updates(live.fork(), vec![small], 3, &mut staged).unwrap() {
        Admission::Admitted(_) => assert_eq!(staged, 3),
        Admission::OverBudget { ops } => panic!("three characters counted as {ops}"),
    }
}

mod big_document;

#[test]
fn duplicate_backup_accepts_a_locally_registered_empty_root() {
    let source = LoroDoc::new();
    source.get_map("name").insert("x", "content").unwrap();
    assert!(source.get_tree("empty tree").get_nodes(false).is_empty());
    source.commit();
    let bytes = source.export(ExportMode::Snapshot).unwrap();
    assert_eq!(
        admit_received(&bytes).err().unwrap().message(),
        STATE_DISAGREES
    );
    let admitted = admit_private_backup(&bytes).unwrap();
    assert_eq!(admitted.doc.oplog_vv(), source.oplog_vv());
    assert_eq!(
        admitted.doc.get_map("name").get_value(),
        source.get_map("name").get_value()
    );
}

#[test]
fn duplicate_backup_comparison_retains_nonempty_root_state() {
    let left = LoroDoc::new();
    let right = LoroDoc::new();
    left.get_map("content").insert("title", "left").unwrap();
    right.get_map("content").insert("title", "right").unwrap();
    assert_ne!(
        state_with_empty_roots(&left, &LIMITS, true).ok().unwrap(),
        state_with_empty_roots(&right, &LIMITS, true).ok().unwrap()
    );
}

#[test]
fn duplicate_backup_refuses_a_truncated_snapshot() {
    let source = working_document(10, 1);
    let mut bytes = source.export(ExportMode::Snapshot).unwrap();
    bytes.truncate(bytes.len() / 2);
    assert_eq!(
        admit_private_backup(&bytes).err().unwrap().code(),
        Code::CrdtRejected
    );
}
