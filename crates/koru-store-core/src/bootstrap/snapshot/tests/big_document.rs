// SPDX-License-Identifier: MPL-2.0

//! What a very large edit costs to import when the Store cuts it into causal
//! pieces (`lifecycle::causal_pieces`), against one import: concurrent peers
//! interleaved in one paragraph, a paste concurrent with the receiver's
//! typing, and where the concurrency sits. The gate's own step-by-step
//! measurements are beside the gate, in `koru-loro-unit`'s
//! `gate/tests/big_document.rs`.
//!
//! Measurement only, ignored. Run one at a time, by name:
//!
//! ```text
//! cargo test -p koru-store-core --lib big_document_interleaved_peers -- --ignored --nocapture --test-threads=1
//! ```
use loro::{ExportMode, LoroDoc, TreeParentId, VersionVector};
use std::time::Instant;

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

fn ops_between(from: &VersionVector, to: &VersionVector) -> u64 {
    to.iter()
        .map(|(peer, end)| (*end - from.get(peer).copied().unwrap_or(0)).max(0) as u64)
        .sum()
}

/// A receiver's open document: used, so its state is materialized, as the
/// Store's cached copy is after the person has had the page open.
fn materialized(doc: &LoroDoc) -> LoroDoc {
    let live = doc.fork();
    let _ = live.get_deep_value();
    live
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
