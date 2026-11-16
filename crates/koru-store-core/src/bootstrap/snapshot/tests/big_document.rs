// SPDX-License-Identifier: MPL-2.0

//! Where the time goes when a very large document, or a very large edit,
//! arrives from a collaborator: every step of the update gate on its own (the
//! real functions, in the order `received_updates` and `received` call them),
//! then the import the commit makes into the open document under the Store's
//! lock, and the costs that follow a large document once it is held.
//!
//! Measurement only, ignored. Run one at a time, by name:
//!
//! ```text
//! cargo test -p koru-store-core --lib big_document_gate_steps -- --ignored --nocapture --test-threads=1
//! ```
//!
//! The page is in Koru's shape: a tree of nodes whose metadata holds a
//! mergeable text written with `update`, as `koru-core`'s `write_node` writes
//! a paragraph. The Store-level totals (prepare, stage and commit through a
//! real Store over SQLite) are in `koru-store-sqlite`'s `big_document` test.
use super::*;
use loro::TreeParentId;
use std::time::{Duration, Instant};

/// A page as both members hold it before the paste: one paragraph.
fn page() -> LoroDoc {
    let doc = LoroDoc::new();
    doc.set_peer_id(1).unwrap();
    doc.get_map("meta").insert("schema", 3).unwrap();
    paragraph(&doc, "first words");
    doc.commit();
    doc
}

/// One paragraph appended in Koru's shape.
fn paragraph(doc: &LoroDoc, words: &str) {
    let tree = doc.get_tree("nodes");
    let node = tree.create(TreeParentId::Root).unwrap();
    let meta = tree.get_meta(node).unwrap();
    meta.insert("id", format!("{node:?}")).unwrap();
    meta.insert("kind", "paragraph").unwrap();
    meta.insert("done", false).unwrap();
    meta.ensure_mergeable_text("text")
        .unwrap()
        .update(words, Default::default())
        .unwrap();
}

/// The writer's copy after pasting `chars` characters as `paragraphs`
/// paragraphs, in one edit.
fn pasted(base: &LoroDoc, peer: u64, paragraphs: usize, chars: usize) -> LoroDoc {
    let writer = LoroDoc::new();
    writer
        .import(&base.export(ExportMode::Snapshot).unwrap())
        .unwrap();
    writer.set_peer_id(peer).unwrap();
    let each = chars / paragraphs;
    for index in 0..paragraphs {
        let mut words = format!("pasted {index} ");
        words.push_str(&"x".repeat(each.saturating_sub(words.len())));
        paragraph(&writer, &words);
    }
    writer.commit();
    writer
}

fn ops_between(from: &VersionVector, to: &VersionVector) -> u64 {
    to.iter()
        .map(|(peer, end)| (*end - from.get(peer).copied().unwrap_or(0)).max(0) as u64)
        .sum()
}

struct Steps(Vec<(String, Duration)>);
impl Steps {
    fn time<T>(&mut self, label: impl Into<String>, step: impl FnOnce() -> T) -> T {
        let started = Instant::now();
        let out = step();
        self.0.push((label.into(), started.elapsed()));
        out
    }
    fn print(&self, title: &str) {
        let total: Duration = self.0.iter().map(|(_, took)| *took).sum();
        eprintln!("\n=== {title}: {total:.2?} in all");
        for (label, took) in &self.0 {
            eprintln!("  {:<62} {:>10.1?}", label, took);
        }
    }
}

fn ok<T>(result: std::result::Result<T, Refusal>) -> T {
    match result {
        Ok(value) => value,
        Err(refusal) => panic!("refused: {:?}", refusal.into_error()),
    }
}

/// A receiver's open document: used, so its state is materialized, as the
/// Store's cached copy is after the person has had the page open.
fn materialized(doc: &LoroDoc) -> LoroDoc {
    let live = doc.fork();
    let _ = live.get_deep_value();
    live
}

/// The whole-document path (`received_updates` with a snapshot frame, which
/// runs the Join's `received` rebuild), step by step, and the commit's import
/// into the open document. Returns the gate's merged copy.
fn whole_document_steps(live: &LoroDoc, frame: &[u8], steps: &mut Steps) -> LoroDoc {
    let trusted = steps.time("gate: fork_at the open copy (the trusted fork)", || {
        live.fork_at(&live.state_frontiers()).unwrap()
    });
    let known = trusted.oplog_vv();
    steps.time("gate: decode the frame's header", || {
        LoroDoc::decode_import_blob_meta(frame, true).unwrap()
    });
    let scratch = steps.time("gate: scratch fork of the trusted copy", || trusted.fork());
    // `received`, the Join's whole rebuild.
    let raw = steps.time("rebuild: import the sent snapshot", || {
        let raw = LoroDoc::new();
        raw.import(frame).unwrap();
        raw
    });
    steps.time("rebuild: bounds and structural checks", || {
        ok(bounds(&raw, &LIMITS));
        ok(structural(&raw));
    });
    let sent_state = steps.time("rebuild: read every container (state_of, sent)", || {
        ok(state_of(&raw, &LIMITS))
    });
    let updates = steps.time("rebuild: export all its changes", || {
        raw.export(ExportMode::all_updates()).unwrap()
    });
    let fresh = steps.time("rebuild: import them into a fresh document", || {
        let fresh = LoroDoc::new();
        fresh.import(&updates).unwrap();
        fresh
    });
    drop(updates);
    steps.time("rebuild: tree depth of every changed tree", || {
        ok(trees_bounded(&fresh, &LIMITS))
    });
    let snapshot = steps.time("rebuild: export the fresh snapshot", || {
        fresh.export(ExportMode::Snapshot).unwrap()
    });
    let rebuilt_state = steps.time("rebuild: read every container (state_of, fresh)", || {
        ok(state_of(&fresh, &LIMITS))
    });
    steps.time("rebuild: compare the two states", || {
        assert!(rebuilt_state == sent_state)
    });
    steps.time("rebuild: drop both states and both documents", || {
        drop(sent_state);
        drop(rebuilt_state);
        drop(raw);
        drop(fresh);
    });
    let installed = steps.time("rebuild: import the fresh snapshot (installed)", || {
        let installed = LoroDoc::new();
        installed.import(&snapshot).unwrap();
        installed
    });
    // Back in `received_updates`: only the changes beyond what is held.
    let ours = installed.oplog_vv().intersection(&known);
    let changes = steps.time("gate: export the rebuilt changes beyond held", || {
        installed.export(ExportMode::updates(&ours)).unwrap()
    });
    steps.time("gate: drop the rebuilt document", || drop(installed));
    steps.time("gate: import those into the scratch copy", || {
        scratch.import(&changes).unwrap()
    });
    steps.time("gate: change bounds, len_changes, structural", || {
        let _ = scratch.len_changes();
        ok(structural(&scratch));
    });
    steps.time("gate: bound every changed container", || {
        ok(changed_bounded(&scratch, &known, &LIMITS))
    });
    let added = steps.time("gate: export what the scratch copy added", || {
        scratch.export(ExportMode::updates(&known)).unwrap()
    });
    steps.time("gate: import that into the trusted fork", || {
        trusted.import(&added).unwrap()
    });
    steps.time("gate: drop the scratch copy", || drop(scratch));
    // `stage_within`, after the gate: the bytes for the open document.
    let cache = steps.time("stage: export the open document's update", || {
        trusted
            .export(ExportMode::updates(
                &trusted.oplog_vv().intersection(&known),
            ))
            .unwrap()
    });
    let open = materialized(live);
    steps.time(
        "COMMIT (under the lock): import into the open document",
        || open.import(&cache).unwrap(),
    );
    eprintln!(
        "  bytes: sent snapshot {}, rebuilt snapshot {}, journal row {}, open-document update {}",
        frame.len(),
        snapshot.len(),
        added.len(),
        cache.len()
    );
    trusted
}

/// The edit path (`received_updates` with an updates frame), step by step,
/// and the commit's import into the open document.
fn edit_steps(live: &LoroDoc, frame: &[u8], steps: &mut Steps) -> LoroDoc {
    let trusted = steps.time("gate: fork_at the open copy (the trusted fork)", || {
        live.fork_at(&live.state_frontiers()).unwrap()
    });
    let known = trusted.oplog_vv();
    steps.time("gate: decode the frame's header", || {
        LoroDoc::decode_import_blob_meta(frame, true).unwrap()
    });
    let scratch = steps.time("gate: scratch fork of the trusted copy", || trusted.fork());
    steps.time("gate: import the frame into the scratch copy", || {
        scratch.import(frame).unwrap()
    });
    steps.time("gate: change bounds, len_changes, structural", || {
        let _ = scratch.len_changes();
        ok(structural(&scratch));
    });
    steps.time("gate: bound every changed container", || {
        ok(changed_bounded(&scratch, &known, &LIMITS))
    });
    let added = steps.time("gate: export what the scratch copy added", || {
        scratch.export(ExportMode::updates(&known)).unwrap()
    });
    steps.time("gate: import that into the trusted fork", || {
        trusted.import(&added).unwrap()
    });
    steps.time("gate: drop the scratch copy", || drop(scratch));
    let cache = steps.time("stage: export the open document's update", || {
        trusted
            .export(ExportMode::updates(
                &trusted.oplog_vv().intersection(&known),
            ))
            .unwrap()
    });
    let open = materialized(live);
    steps.time(
        "COMMIT (under the lock): import into the open document",
        || open.import(&cache).unwrap(),
    );
    eprintln!(
        "  bytes: sent edit {}, journal row {}, open-document update {}",
        frame.len(),
        added.len(),
        cache.len()
    );
    trusted
}

/// What a large document costs once it is held, on every later turn.
fn held_costs(held: &LoroDoc, steps: &mut Steps) {
    let open = materialized(held);
    steps.time(
        "held: fork_at (every later judgement and send prepares one)",
        || open.fork_at(&open.state_frontiers()).unwrap(),
    );
    steps.time(
        "held: export a snapshot (checkpoint, Room join, whole send)",
        || open.export(ExportMode::Snapshot).unwrap(),
    );
    let snapshot = open.export(ExportMode::Snapshot).unwrap();
    steps.time("held: import a snapshot (reopen, Join)", || {
        let doc = LoroDoc::new();
        doc.import(&snapshot).unwrap();
        doc
    });
    let one = {
        let writer = LoroDoc::new();
        writer.import(&snapshot).unwrap();
        writer.set_peer_id(77).unwrap();
        let before = writer.oplog_vv();
        paragraph(&writer, "one more line");
        writer.commit();
        writer.export(ExportMode::updates(&before)).unwrap()
    };
    steps.time(
        "held: a one-paragraph edit through the gate (admit)",
        || match admit_received_updates(open.fork(), vec![one.clone()], u64::MAX, &mut 0).unwrap() {
            Admission::Admitted(admitted) => admitted,
            Admission::OverBudget { .. } => unreachable!(),
        },
    );
    steps.time("held: drop the open document", || drop(open));
}

/// What one paragraph of `chars` characters, as a single Loro insert, costs to
/// import as an update, against everything an alternative would do instead:
/// into a used open copy (what the commit and the window do today), into a
/// fresh empty document, into a detached document and then checked out, in
/// causal pieces of `piece` operations each (the paced flush), and a fresh
/// document from a snapshot of the result (a swap).
fn import_shapes(chars: usize, piece: i32) {
    let base = page();
    let writer = pasted(&base, 2, 1, chars);
    let update = writer
        .export(ExportMode::updates(&base.oplog_vv()))
        .unwrap();
    let mut steps = Steps(Vec::new());
    let open = materialized(&base);
    steps.time("import the update into a used open copy (today)", || {
        open.import(&update).unwrap()
    });
    steps.time("import it again (already held: a duplicate)", || {
        open.import(&update).unwrap()
    });
    let fresh = LoroDoc::new();
    fresh
        .import(&base.export(ExportMode::Snapshot).unwrap())
        .unwrap();
    steps.time("import it into a copy whose state was never read", || {
        fresh.import(&update).unwrap()
    });
    let detached = materialized(&base);
    detached.detach();
    steps.time("import it into a detached copy (history only)", || {
        detached.import(&update).unwrap()
    });
    steps.time("  then check that copy out to the latest", || {
        detached.checkout_to_latest()
    });
    // The paced flush: the same change in causal pieces, each a valid update.
    let pieces = materialized(&base);
    let from = base.oplog_vv().get(&2).copied().unwrap_or(0);
    let end = writer.oplog_vv().get(&2).copied().unwrap_or(0);
    let mut cut = Vec::new();
    let mut at = from;
    while at < end {
        let next = (at + piece).min(end);
        cut.push(
            writer
                .export(ExportMode::updates_in_range(vec![loro::IdSpan::new(
                    2, at, next,
                )]))
                .unwrap(),
        );
        at = next;
    }
    let mut each = Vec::new();
    let started = Instant::now();
    for bytes in &cut {
        let one = Instant::now();
        let status = pieces.import(bytes).unwrap();
        assert!(status.pending.is_none());
        each.push(one.elapsed());
    }
    let all = started.elapsed();
    assert_eq!(pieces.oplog_vv(), writer.oplog_vv());
    assert_eq!(pieces.get_deep_value(), writer.get_deep_value());
    let longest = each.iter().max().copied().unwrap_or_default();
    steps.0.push((
        format!(
            "paced: {} pieces of {piece} operations, all of them",
            cut.len()
        ),
        all,
    ));
    steps
        .0
        .push(("paced: the longest single piece".to_owned(), longest));
    // The swap: a fresh copy from the merged document's snapshot.
    let snapshot = steps.time("swap: export the merged copy's snapshot", || {
        writer.export(ExportMode::Snapshot).unwrap()
    });
    steps.time("swap: a fresh copy from that snapshot", || {
        let doc = LoroDoc::new();
        doc.import(&snapshot).unwrap();
        doc
    });
    let swapped = LoroDoc::new();
    swapped.import(&snapshot).unwrap();
    steps.time("swap: read the fresh copy's whole value", || {
        swapped.get_deep_value()
    });
    steps.time("drop the copy that imported the update", || drop(open));
    steps.print(&format!(
        "one paragraph of {chars} characters as a single insert ({} update bytes)",
        update.len()
    ));
}

/// Whether the cost of importing one long insert is in its length (so that
/// pieces or a swap avoid it) or in the document: four sizes, and pieces of
/// 50,000 operations.
#[test]
#[ignore = "measurement: the import of one long insert, and what avoids it"]
fn big_document_import_shapes() {
    for chars in [125_000, 250_000, 500_000, 1_000_000, 1_500_000] {
        import_shapes(chars, 50_000);
    }
}

/// `writer`'s operations of `peer` from `from` to `end`, as causal pieces of
/// at most `piece` operations each.
fn slices(writer: &LoroDoc, peer: u64, from: i32, end: i32, piece: i32) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut at = from;
    while at < end {
        let next = (at + piece).min(end);
        out.push(
            writer
                .export(ExportMode::updates_in_range(vec![loro::IdSpan::new(
                    peer, at, next,
                )]))
                .unwrap(),
        );
        at = next;
    }
    out
}

/// Import `pieces` one by one into a used copy of `base`; the per-piece
/// times, summarized, and the copy.
fn import_pieces(base: &LoroDoc, pieces: &[Vec<u8>]) -> (String, Duration, LoroDoc) {
    let doc = materialized(base);
    let mut each = Vec::new();
    for bytes in pieces {
        let started = Instant::now();
        let status = doc.import(bytes).unwrap();
        assert!(status.pending.is_none());
        each.push(started.elapsed());
    }
    let total: Duration = each.iter().sum();
    let first = each.first().copied().unwrap_or_default();
    let mut sorted = each.clone();
    sorted.sort();
    let summary = format!(
        "{} pieces: first {first:.1?}, median {:.1?}, longest {:.1?}",
        each.len(),
        sorted[sorted.len() / 2],
        sorted[sorted.len() - 1],
    );
    (summary, total, doc)
}

/// Whether causal pieces keep the import linear for every piece size, for a
/// paste at the end of a page and in the middle of a long paragraph, and
/// whether the result is the same document as the single import.
#[test]
#[ignore = "measurement: a long insert imported in causal pieces"]
fn big_document_slicing() {
    let chars = 1_500_000;
    // At the end of a page.
    let base = page();
    let writer = pasted(&base, 2, 1, chars);
    let from = base.oplog_vv().get(&2).copied().unwrap_or(0);
    let end = writer.oplog_vv().get(&2).copied().unwrap_or(0);
    let whole = writer
        .export(ExportMode::updates(&base.oplog_vv()))
        .unwrap();
    let single = materialized(&base);
    let started = Instant::now();
    single.import(&whole).unwrap();
    eprintln!(
        "\nend of page, one import of {chars}: {:.2?}",
        started.elapsed()
    );
    for piece in [5_000, 20_000, 50_000, 200_000] {
        let cut = Instant::now();
        let pieces = slices(&writer, 2, from, end, piece);
        let cut = cut.elapsed();
        let (summary, total, doc) = import_pieces(&base, &pieces);
        assert_eq!(doc.oplog_vv(), single.oplog_vv());
        assert_eq!(
            doc.oplog_frontiers().encode(),
            single.oplog_frontiers().encode()
        );
        assert_eq!(doc.get_deep_value(), single.get_deep_value());
        let same_snapshot = doc.export(ExportMode::Snapshot).unwrap()
            == single.export(ExportMode::Snapshot).unwrap();
        let same_updates = doc.export(ExportMode::all_updates()).unwrap()
            == single.export(ExportMode::all_updates()).unwrap();
        eprintln!(
            "  pieces of {piece:>7}: cut {cut:>9.1?}, imported {total:>9.1?} ({summary}); same snapshot bytes {same_snapshot}, same update bytes {same_updates}, changes {} vs {}",
            doc.len_changes(),
            single.len_changes()
        );
    }
    drop(single);

    // In the middle of a paragraph of 200,000 characters both already hold.
    let base = LoroDoc::new();
    base.set_peer_id(1).unwrap();
    paragraph(&base, &"y".repeat(200_000));
    base.commit();
    let writer = LoroDoc::new();
    writer
        .import(&base.export(ExportMode::Snapshot).unwrap())
        .unwrap();
    writer.set_peer_id(2).unwrap();
    let tree = writer.get_tree("nodes");
    let node = tree.nodes()[0];
    let text = tree
        .get_meta(node)
        .unwrap()
        .ensure_mergeable_text("text")
        .unwrap();
    text.insert(100_000, &"x".repeat(chars)).unwrap();
    writer.commit();
    let from = base.oplog_vv().get(&2).copied().unwrap_or(0);
    let end = writer.oplog_vv().get(&2).copied().unwrap_or(0);
    let whole = writer
        .export(ExportMode::updates(&base.oplog_vv()))
        .unwrap();
    let single = materialized(&base);
    let started = Instant::now();
    single.import(&whole).unwrap();
    eprintln!(
        "middle of a 200,000-character paragraph, one import of {chars}: {:.2?}",
        started.elapsed()
    );
    let pieces = slices(&writer, 2, from, end, 20_000);
    let (summary, total, doc) = import_pieces(&base, &pieces);
    assert_eq!(doc.get_deep_value(), single.get_deep_value());
    eprintln!("  pieces of  20,000: imported {total:.1?} ({summary})");
}

/// Review 4's two shapes (a whole document of about 1,500,000 operations,
/// one paragraph of 1,500,000 characters, sent whole; and a single edit of
/// 1,000,000 operations, one paragraph, sent as an update) and, for contrast,
/// the same million characters as 1,000 paragraphs. Each step timed alone,
/// then the real gate end to end for the total.
#[test]
#[ignore = "measurement: where a large received document spends its time"]
fn big_document_gate_steps() {
    let base = page();
    let live = materialized(&base);

    // A. The whole document, 1.5 M operations, sent as a snapshot.
    let writer = pasted(&base, 2, 1, 1_500_000);
    let ops = ops_between(&base.oplog_vv(), &writer.oplog_vv());
    let frame = writer.export(ExportMode::Snapshot).unwrap();
    let mut steps = Steps(Vec::new());
    let merged = whole_document_steps(&live, &frame, &mut steps);
    steps.print(&format!(
        "A. whole document, one paragraph, {ops} operations (snapshot frame)"
    ));
    let started = Instant::now();
    match admit_received_updates(live.fork(), vec![frame], u64::MAX, &mut 0).unwrap() {
        Admission::Admitted(_) => {}
        Admission::OverBudget { .. } => unreachable!(),
    }
    eprintln!("  the real gate, end to end: {:.2?}", started.elapsed());
    let mut held = Steps(Vec::new());
    held_costs(&merged, &mut held);
    held.print("A'. once the 1.5 M document is held");
    drop(merged);

    // B. One edit of 1.0 M operations, one paragraph, sent as an update.
    let writer = pasted(&base, 3, 1, 1_000_000);
    let ops = ops_between(&base.oplog_vv(), &writer.oplog_vv());
    let frame = writer
        .export(ExportMode::updates(&base.oplog_vv()))
        .unwrap();
    let mut steps = Steps(Vec::new());
    drop(edit_steps(&live, &frame, &mut steps));
    steps.print(&format!(
        "B. single edit, one paragraph, {ops} operations (updates frame)"
    ));
    let started = Instant::now();
    match admit_received_updates(live.fork(), vec![frame], u64::MAX, &mut 0).unwrap() {
        Admission::Admitted(_) => {}
        Admission::OverBudget { .. } => unreachable!(),
    }
    eprintln!("  the real gate, end to end: {:.2?}", started.elapsed());

    // C. The same million characters as 1,000 paragraphs.
    let writer = pasted(&base, 4, 1_000, 1_000_000);
    let ops = ops_between(&base.oplog_vv(), &writer.oplog_vv());
    let frame = writer
        .export(ExportMode::updates(&base.oplog_vv()))
        .unwrap();
    let mut steps = Steps(Vec::new());
    drop(edit_steps(&live, &frame, &mut steps));
    steps.print(&format!(
        "C. single edit, 1,000 paragraphs, {ops} operations (updates frame)"
    ));
}

/// The shape review asked for: text from several concurrent peers
/// interleaved in one paragraph. Four peers each insert runs into the same
/// paragraph at positions spread over what they hold, in many commits,
/// without seeing each other; the merged result arrives as one update (as a
/// whole-document send or a reconnect delivers it). One import against
/// `causal_pieces`, imported in order.
#[test]
#[ignore = "measurement: concurrent peers interleaved in one paragraph"]
fn big_document_interleaved_peers() {
    for (runs, each) in [(25usize, 15_000usize), (250, 1_500), (2_500, 150)] {
        let base = LoroDoc::new();
        base.set_peer_id(1).unwrap();
        paragraph(&base, &"b".repeat(1_000));
        base.commit();
        let merged = LoroDoc::new();
        merged
            .import(&base.export(ExportMode::Snapshot).unwrap())
            .unwrap();
        for peer in 0..4u64 {
            let writer = LoroDoc::new();
            writer
                .import(&base.export(ExportMode::Snapshot).unwrap())
                .unwrap();
            writer.set_peer_id(10 + peer).unwrap();
            let tree = writer.get_tree("nodes");
            let node = tree.nodes()[0];
            let text = tree
                .get_meta(node)
                .unwrap()
                .ensure_mergeable_text("text")
                .unwrap();
            for run in 0..runs {
                let len = text.len_unicode();
                let at = (run * 7_919 + peer as usize * 104_729) % (len + 1);
                text.insert(at, &"pqrs"[peer as usize..peer as usize + 1].repeat(each))
                    .unwrap();
                writer.commit();
            }
            merged
                .import(
                    &writer
                        .export(ExportMode::updates(&base.oplog_vv()))
                        .unwrap(),
                )
                .unwrap();
        }
        let ops = ops_between(&base.oplog_vv(), &merged.oplog_vv());
        let update = merged
            .export(ExportMode::updates(&base.oplog_vv()))
            .unwrap();
        let whole = materialized(&base);
        let started = Instant::now();
        whole.import(&update).unwrap();
        let one = started.elapsed();
        let started = Instant::now();
        let pieces = crate::lifecycle::causal_pieces(&merged, &base.oplog_vv()).unwrap();
        let cut = started.elapsed();
        let sliced = materialized(&base);
        let started = Instant::now();
        for piece in &pieces {
            assert!(sliced.import(piece).unwrap().pending.is_none());
        }
        let in_pieces = started.elapsed();
        assert_eq!(sliced.get_deep_value(), whole.get_deep_value());
        eprintln!(
            "interleaved: 4 peers x {runs} runs of {each} chars = {ops} ops in one paragraph: one import {one:.1?}; cut into {} pieces in {cut:.1?}, imported in order {in_pieces:.1?}",
            pieces.len()
        );
    }
}

/// Whether pieces help or hurt when the arriving operations are concurrent
/// with what the receiver holds: the receiver typed a few characters into
/// the paragraph the writer, not having seen them, pastes into. The paste as
/// one long insert and as 50 commits just under the piece size; one import
/// against pieces cut as the writer saw the document (`causal_pieces`
/// against the base). The Store no longer does this to its open copy (it
/// cuts against what that copy holds, which is then not a chain, and falls
/// back to one export if the copy moved after staging); it is what a window
/// still meets when it holds typing in that paragraph the Store had not
/// accepted when the paste was judged.
#[test]
#[ignore = "measurement: a long paste concurrent with the receiver's typing"]
fn big_document_paste_concurrent_with_the_receivers_typing() {
    for (label, commits, each) in [
        ("one insert of 1,500,000", 1usize, 1_500_000usize),
        ("50 commits of 19,999", 50, 19_999),
    ] {
        for concurrent in [false, true] {
            let base = LoroDoc::new();
            base.set_peer_id(1).unwrap();
            paragraph(&base, "first words");
            base.commit();
            let text_of = |doc: &LoroDoc| {
                let tree = doc.get_tree("nodes");
                let node = tree.nodes()[0];
                tree.get_meta(node)
                    .unwrap()
                    .ensure_mergeable_text("text")
                    .unwrap()
            };
            let writer = base.fork();
            writer.set_peer_id(2).unwrap();
            let text = text_of(&writer);
            for _ in 0..commits {
                text.insert(text.len_unicode(), &"x".repeat(each)).unwrap();
                writer.commit();
            }
            let receiver = materialized(&base);
            receiver.set_peer_id(3).unwrap();
            if concurrent {
                text_of(&receiver).insert(5, "typed").unwrap();
                receiver.commit();
            }
            let update = writer
                .export(ExportMode::updates(&base.oplog_vv()))
                .unwrap();
            let pieces = crate::lifecycle::causal_pieces(&writer, &base.oplog_vv()).unwrap();
            let whole = receiver.fork();
            let _ = whole.get_deep_value();
            let started = Instant::now();
            whole.import(&update).unwrap();
            let one = started.elapsed();
            let sliced = receiver.fork();
            let _ = sliced.get_deep_value();
            let started = Instant::now();
            for piece in &pieces {
                assert!(sliced.import(piece).unwrap().pending.is_none());
            }
            let in_pieces = started.elapsed();
            assert_eq!(sliced.get_deep_value(), whole.get_deep_value());
            eprintln!(
                "paste {label}, receiver typed concurrently {concurrent}: one import {one:.1?}; {} pieces {in_pieces:.1?}",
                pieces.len()
            );
        }
    }
}

/// Which concurrency makes pieces slow: the receiver holds one small edit the
/// writer had not seen, in the pasted paragraph, in another paragraph, or in
/// another root container. A 300,000-character paste, one import against
/// `causal_pieces`.
#[test]
#[ignore = "measurement: what concurrency makes pieces slow"]
fn big_document_pieces_against_concurrent_edits_by_place() {
    let chars = 300_000;
    for place in [
        "none",
        "same paragraph",
        "other paragraph",
        "other root map",
    ] {
        let base = LoroDoc::new();
        base.set_peer_id(1).unwrap();
        paragraph(&base, "first words");
        paragraph(&base, "second paragraph");
        base.commit();
        let text_of = |doc: &LoroDoc, index: usize| {
            let tree = doc.get_tree("nodes");
            let node = tree.nodes()[index];
            tree.get_meta(node)
                .unwrap()
                .ensure_mergeable_text("text")
                .unwrap()
        };
        let writer = base.fork();
        writer.set_peer_id(2).unwrap();
        let text = text_of(&writer, 0);
        text.insert(text.len_unicode(), &"x".repeat(chars)).unwrap();
        writer.commit();
        let receiver = materialized(&base);
        receiver.set_peer_id(3).unwrap();
        match place {
            "same paragraph" => text_of(&receiver, 0).insert(3, "t").unwrap(),
            "other paragraph" => text_of(&receiver, 1).insert(3, "t").unwrap(),
            "other root map" => receiver.get_map("elsewhere").insert("k", 1).unwrap(),
            _ => {}
        }
        receiver.commit();
        let update = writer
            .export(ExportMode::updates(&base.oplog_vv()))
            .unwrap();
        let pieces = crate::lifecycle::causal_pieces(&writer, &base.oplog_vv()).unwrap();
        let whole = receiver.fork();
        let _ = whole.get_deep_value();
        let started = Instant::now();
        whole.import(&update).unwrap();
        let one = started.elapsed();
        let sliced = receiver.fork();
        let _ = sliced.get_deep_value();
        let started = Instant::now();
        for piece in &pieces {
            assert!(sliced.import(piece).unwrap().pending.is_none());
        }
        let in_pieces = started.elapsed();
        assert_eq!(sliced.get_deep_value(), whole.get_deep_value());
        eprintln!(
            "concurrent edit in {place}: one import {one:.1?}; {} pieces {in_pieces:.1?}",
            pieces.len()
        );
    }
}

/// Whether a long change to a list (not a text) also takes the slow import:
/// one change of `items` pushes to a list and to a movable list the
/// receiver already holds, imported as one update into a used copy, against
/// the same operations in ranges of 20,000.
#[test]
#[ignore = "measurement: a long list change"]
fn big_document_long_list_change() {
    for items in [100_000i64, 300_000] {
        for movable in [false, true] {
            let base = LoroDoc::new();
            base.set_peer_id(1).unwrap();
            if movable {
                base.get_movable_list("items").push(0).unwrap();
            } else {
                base.get_list("items").push(0).unwrap();
            }
            base.commit();
            let writer = base.fork();
            writer.set_peer_id(2).unwrap();
            for index in 0..items {
                if movable {
                    writer.get_movable_list("items").push(index).unwrap();
                } else {
                    writer.get_list("items").push(index).unwrap();
                }
            }
            writer.commit();
            let update = writer
                .export(ExportMode::updates(&base.oplog_vv()))
                .unwrap();
            let one = materialized(&base);
            let started = Instant::now();
            one.import(&update).unwrap();
            let whole = started.elapsed();
            let from = base.oplog_vv().get(&2).copied().unwrap_or(0);
            let end = writer.oplog_vv().get(&2).copied().unwrap_or(0);
            let ranged = materialized(&base);
            let started = Instant::now();
            for piece in slices(&writer, 2, from, end, 20_000) {
                ranged.import(&piece).unwrap();
            }
            let in_ranges = started.elapsed();
            eprintln!(
                "long list change: {items} pushes, movable {movable}: one import {whole:.1?}, in ranges of 20,000 {in_ranges:.1?}"
            );
        }
    }
}

/// What a window holding typing the pieces did not see pays if it imports
/// them together (`import_batch`): all 76 pieces of a 1.5 M paste in one
/// batch, and in two batches of 64 and 12 (two polls), against one import of
/// the whole paste. (In pieces, one by one, the same took 286 s.)
#[test]
#[ignore = "measurement: pieces imported together into a concurrent copy"]
fn big_document_pieces_together_into_a_concurrent_copy() {
    let base = LoroDoc::new();
    base.set_peer_id(1).unwrap();
    paragraph(&base, "first words");
    base.commit();
    let text_of = |doc: &LoroDoc| {
        let tree = doc.get_tree("nodes");
        let node = tree.nodes()[0];
        tree.get_meta(node)
            .unwrap()
            .ensure_mergeable_text("text")
            .unwrap()
    };
    let writer = base.fork();
    writer.set_peer_id(2).unwrap();
    let text = text_of(&writer);
    text.insert(text.len_unicode(), &"x".repeat(1_500_000))
        .unwrap();
    writer.commit();
    let pieces = crate::lifecycle::causal_pieces(&writer, &base.oplog_vv()).unwrap();
    let update = writer
        .export(ExportMode::updates(&base.oplog_vv()))
        .unwrap();
    let receiver = materialized(&base);
    receiver.set_peer_id(3).unwrap();
    text_of(&receiver).insert(3, "typed").unwrap();
    receiver.commit();
    let copy = || {
        let doc = receiver.fork();
        let _ = doc.get_deep_value();
        doc
    };
    let one = copy();
    let started = Instant::now();
    one.import(&update).unwrap();
    let whole = started.elapsed();
    let batched = copy();
    let started = Instant::now();
    batched.import_batch(&pieces).unwrap();
    let together = started.elapsed();
    let polls = copy();
    let started = Instant::now();
    polls.import_batch(&pieces[..64]).unwrap();
    polls.import_batch(&pieces[64..]).unwrap();
    let two = started.elapsed();
    assert_eq!(batched.get_deep_value(), one.get_deep_value());
    assert_eq!(polls.get_deep_value(), one.get_deep_value());
    eprintln!(
        "concurrent copy, 1.5 M paste in {} pieces: one import {whole:.1?}; all pieces in one batch {together:.1?}; in two batches (64 + {}) {two:.1?}",
        pieces.len(),
        pieces.len() - 64
    );
}
