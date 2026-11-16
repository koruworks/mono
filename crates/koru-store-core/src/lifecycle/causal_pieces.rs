// SPDX-License-Identifier: MPL-2.0

//! [`causal_pieces`]: every piece imports in order, nothing is ever parked as
//! pending, and the document ends exactly where one import of the same
//! operations leaves it.
use super::*;
use loro::{LoroDoc, LoroText, TreeParentId, VersionVector};

/// Import `pieces` one after another into a copy of `base`, asserting none is
/// parked as pending; answers the copy.
fn imported(base: &LoroDoc, pieces: &[Vec<u8>]) -> LoroDoc {
    let doc = base.fork();
    let _ = doc.get_deep_value();
    for (index, piece) in pieces.iter().enumerate() {
        let status = doc.import(piece).unwrap();
        assert!(
            status.pending.is_none(),
            "piece {index} of {} was parked as pending",
            pieces.len()
        );
    }
    doc
}

/// The same document as `whole`: clock entry for entry, heads, value.
fn assert_same(doc: &LoroDoc, whole: &LoroDoc) {
    assert_eq!(doc.oplog_vv(), whole.oplog_vv());
    assert_eq!(doc.oplog_vv().len(), whole.oplog_vv().len());
    assert_eq!(
        doc.oplog_frontiers().encode(),
        whole.oplog_frontiers().encode()
    );
    assert_eq!(doc.get_deep_value(), whole.get_deep_value());
}

fn paragraph(doc: &LoroDoc, words: &str) -> LoroText {
    let tree = doc.get_tree("nodes");
    let node = tree.create(TreeParentId::Root).unwrap();
    let meta = tree.get_meta(node).unwrap();
    meta.insert("kind", "paragraph").unwrap();
    let text = meta.ensure_mergeable_text("text").unwrap();
    text.update(words, Default::default()).unwrap();
    text
}

#[test]
fn one_long_insert_is_cut_into_ranges_that_import_in_order() {
    let base = LoroDoc::new();
    base.set_peer_id(1).unwrap();
    paragraph(&base, "first words");
    base.commit();
    let writer = base.fork();
    writer.set_peer_id(2).unwrap();
    let chars = 5 * IMPORT_PIECE_OPS as usize + 123;
    paragraph(&writer, &"x".repeat(chars));
    writer.commit();
    let pieces = causal_pieces(&writer, &base.oplog_vv()).unwrap();
    assert!(
        pieces.len() > 5,
        "a {chars}-character insert in {} pieces",
        pieces.len()
    );
    for piece in &pieces {
        let meta = LoroDoc::decode_import_blob_meta(piece, false).unwrap();
        let ops: i32 = meta
            .partial_end_vv
            .iter()
            .map(|(peer, end)| end - meta.partial_start_vv.get(peer).copied().unwrap_or(0))
            .sum();
        assert!(ops <= IMPORT_PIECE_OPS, "a piece of {ops} operations");
    }
    assert_same(&imported(&base, &pieces), &writer);
}

#[test]
fn nothing_beyond_known_is_no_piece_and_many_small_changes_are_one() {
    let doc = LoroDoc::new();
    doc.set_peer_id(1).unwrap();
    for index in 0..300 {
        paragraph(&doc, &format!("line {index}"));
        doc.commit();
    }
    assert!(causal_pieces(&doc, &doc.oplog_vv()).unwrap().is_empty());
    let pieces = causal_pieces(&doc, &VersionVector::default()).unwrap();
    assert_eq!(pieces.len(), 1, "300 small changes share one piece");
    assert_same(&imported(&LoroDoc::new(), &pieces), &doc);
}

/// Four peers editing concurrently and on top of each other: long inserts
/// in shared and separate paragraphs, deletes, marks, map writes and tree
/// moves, merged in different orders, some changes depending on the middle
/// of another peer's long change. Cut from several starting points,
/// including one inside a change; every piece imports in order.
#[test]
fn concurrent_and_dependent_changes_from_many_peers_import_in_order() {
    let base = LoroDoc::new();
    base.set_peer_id(1).unwrap();
    let shared = paragraph(&base, "shared paragraph");
    base.commit();
    let _ = shared;
    let peers: Vec<LoroDoc> = (0..4)
        .map(|index| {
            let doc = base.fork();
            doc.set_peer_id(10 + index).unwrap();
            doc
        })
        .collect();
    let mut known_points = vec![base.oplog_vv()];
    let mut seed = 7u64;
    let mut next = || {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (seed >> 33) as usize
    };
    for round in 0..12 {
        for (index, doc) in peers.iter().enumerate() {
            let tree = doc.get_tree("nodes");
            let nodes = tree.nodes();
            let node = nodes[next() % nodes.len()];
            let meta = tree.get_meta(node).unwrap();
            let text = meta.ensure_mergeable_text("text").unwrap();
            let len = text.len_unicode();
            match next() % 5 {
                // A long insert: past one piece now and then.
                0 => {
                    let size = if next() % 3 == 0 {
                        IMPORT_PIECE_OPS as usize + next() % 30_000
                    } else {
                        1 + next() % 2_000
                    };
                    text.insert(next() % (len + 1), &"ab".repeat(size / 2 + 1))
                        .unwrap();
                }
                1 if len > 10 => {
                    let at = next() % (len - 5);
                    text.delete(at, 1 + next() % 5.min(len - at)).unwrap();
                }
                2 if len > 6 => {
                    let at = next() % (len - 4);
                    text.mark(at..at + 3, "bold", true).unwrap();
                }
                3 => {
                    meta.insert("done", round % 2 == 0).unwrap();
                    paragraph(doc, &format!("peer {index} round {round}"));
                }
                _ => {
                    if nodes.len() > 2 {
                        let _ = tree.mov(nodes[next() % nodes.len()], TreeParentId::Root);
                    }
                    text.insert(0, "z").unwrap();
                }
            }
            doc.commit();
        }
        // Some peers learn of others, so later changes depend on theirs,
        // sometimes on only the start of a long change.
        let from = next() % peers.len();
        let to = (from + 1 + next() % (peers.len() - 1)) % peers.len();
        let source = &peers[from];
        let peer = source.peer_id();
        let end = source.oplog_vv().get(&peer).copied().unwrap_or(0);
        let held = peers[to].oplog_vv().get(&peer).copied().unwrap_or(0);
        if end > held {
            let cut = held + 1 + (next() as i32 % (end - held));
            let partial = source
                .export(loro::ExportMode::updates_in_range(vec![loro::IdSpan::new(
                    peer, 0, cut,
                )]))
                .unwrap();
            peers[to].import(&partial).unwrap();
        }
        if round == 5 {
            known_points.push(peers[0].oplog_vv());
        }
    }
    let whole = base.fork();
    for doc in peers.iter().rev() {
        whole
            .import(&doc.export(loro::ExportMode::all_updates()).unwrap())
            .unwrap();
    }
    // A starting point inside a long change: half of peer 10's operations.
    let mut inside = base.oplog_vv();
    let end = whole.oplog_vv().get(&10).copied().unwrap_or(0);
    inside.insert(10, end / 2);
    known_points.push(inside);
    for known in known_points {
        let start = base.fork();
        start
            .import(
                &whole
                    .export(loro::ExportMode::updates_in_range(
                        known
                            .iter()
                            .filter(|(_, end)| **end > 0)
                            .map(|(peer, end)| loro::IdSpan::new(*peer, 0, *end))
                            .collect::<Vec<_>>(),
                    ))
                    .unwrap(),
            )
            .unwrap();
        // Only what was actually imported counts as held.
        let held = start.oplog_vv();
        let pieces = causal_pieces(&whole, &held).unwrap();
        assert_same(&imported(&start, &pieces), &whole);
    }
}
