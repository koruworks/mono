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

// ---------------------------------------------------------------------------
// Review of the big-document fix: attacks on the cutter.
// ---------------------------------------------------------------------------

use loro::ContainerTrait as _;

/// `assert_same` compares `get_deep_value`, which spells a text as a plain
/// string: marks are not in it. Rich text, every text container compared.
fn assert_same_rich(doc: &LoroDoc, whole: &LoroDoc, texts: &[loro::ContainerID]) {
    assert_same(doc, whole);
    for id in texts {
        let (Some(loro::Container::Text(a)), Some(loro::Container::Text(b))) = (
            doc.get_container(id.clone()),
            whole.get_container(id.clone()),
        ) else {
            panic!("text {id:?} missing");
        };
        assert_eq!(
            a.get_richtext_value(),
            b.get_richtext_value(),
            "rich text {id:?} differs"
        );
    }
}

/// One change holding a long insert and then a mark over all of it, sized so
/// the piece boundary falls between, or right around, the mark's two style
/// anchors (each a separate operation after the inserted characters). Every
/// boundary position must import without pending and give the same rich text
/// as one import.
#[test]
fn reviewbd_a_mark_whose_anchors_straddle_a_piece_boundary() {
    let mut checked = 0;
    for short in 0..6 {
        let base = LoroDoc::new();
        base.set_peer_id(1).unwrap();
        let first = paragraph(&base, "first words");
        base.commit();
        let writer = base.fork();
        writer.set_peer_id(2).unwrap();
        let text = writer
            .get_container(first.id())
            .and_then(|c| match c {
                loro::Container::Text(t) => Some(t),
                _ => None,
            })
            .unwrap();
        let before = writer.oplog_vv();
        let changes_before = writer.len_changes();
        // A long insert ending just short of the boundary, a mark whose two
        // anchors land around operation 20,000, then more text and a second
        // mark: all one commit, so the boundary falls inside the change.
        let chars = IMPORT_PIECE_OPS as usize - 1 - short;
        text.insert(text.len_unicode(), &"y".repeat(chars)).unwrap();
        let len = text.len_unicode();
        text.mark(2..len - 1, "bold", true).unwrap();
        text.insert(text.len_unicode(), &"w".repeat(5_000)).unwrap();
        let len = text.len_unicode();
        text.mark(5..len - 3, "link", "https://example.invalid")
            .unwrap();
        writer.commit();
        let ops =
            writer.oplog_vv().get(&2).copied().unwrap_or(0) - before.get(&2).copied().unwrap_or(0);
        let pieces = causal_pieces(&writer, &base.oplog_vv()).unwrap();
        eprintln!(
            "REVIEWBD mark split: insert {chars}, mark, 5,000 more, mark = {ops} ops in {} change(s), {} pieces",
            writer.len_changes() - changes_before,
            pieces.len()
        );
        assert_same_rich(&imported(&base, &pieces), &writer, &[first.id()]);
        checked += 1;
    }
    assert_eq!(checked, 6);
}

/// One change of a long list, a map and tree work cut mid-way: the boundary
/// lands inside list pushes, then map writes and a tree move follow in the
/// same change.
#[test]
fn reviewbd_a_change_of_list_map_and_tree_work_cut_mid_way() {
    let base = LoroDoc::new();
    base.set_peer_id(1).unwrap();
    paragraph(&base, "first words");
    base.commit();
    let writer = base.fork();
    writer.set_peer_id(2).unwrap();
    let list = writer.get_list("items");
    for index in 0..(IMPORT_PIECE_OPS as i64 + 7_000) {
        list.push(index).unwrap();
    }
    let map = writer.get_map("meta");
    for index in 0..500 {
        map.insert(&format!("k{index}"), index).unwrap();
    }
    let movable = writer.get_movable_list("order");
    for index in 0..(IMPORT_PIECE_OPS as i64 / 2) {
        movable.push(index).unwrap();
    }
    let _ = movable.mov(0, 3);
    let tree = writer.get_tree("nodes");
    let node = tree.create(TreeParentId::Root).unwrap();
    let child = tree.create(TreeParentId::Node(node)).unwrap();
    tree.mov(child, TreeParentId::Root).unwrap();
    // Deletes inside the long list, same change.
    list.delete(10, 9_000).unwrap();
    writer.commit();
    let pieces = causal_pieces(&writer, &base.oplog_vv()).unwrap();
    eprintln!("REVIEWBD list/map/tree change: {} pieces", pieces.len());
    assert!(pieces.len() > 1, "the change was not cut");
    assert_same(&imported(&base, &pieces), &writer);
}

/// The author's own bound, applied to many changes: no piece should hold
/// more than [`IMPORT_PIECE_OPS`] operations, whatever the changes' sizes.
/// Three changes of 15,000 operations, appended to one paragraph, are put in
/// one piece of 45,000 (the measurement below shows what that costs at
/// scale: 50 such changes import in 5 s under the lock).
#[test]
fn reviewbd_no_piece_holds_more_than_the_piece_size_however_the_changes_are_cut() {
    let base = LoroDoc::new();
    base.set_peer_id(1).unwrap();
    let first = paragraph(&base, "first words");
    base.commit();
    let writer = base.fork();
    writer.set_peer_id(2).unwrap();
    let text = match writer.get_container(first.id()) {
        Some(loro::Container::Text(t)) => t,
        _ => unreachable!(),
    };
    for index in 0..3 {
        writer.set_next_commit_message(&format!("c{index}"));
        text.insert(text.len_unicode(), &"z".repeat(15_000))
            .unwrap();
        writer.commit();
    }
    let pieces = causal_pieces(&writer, &base.oplog_vv()).unwrap();
    let largest = pieces
        .iter()
        .map(|piece| {
            let meta = LoroDoc::decode_import_blob_meta(piece, false).unwrap();
            meta.partial_end_vv
                .iter()
                .map(|(peer, end)| end - meta.partial_start_vv.get(peer).copied().unwrap_or(0))
                .sum::<i32>()
        })
        .max()
        .unwrap_or(0);
    assert_same(&imported(&base, &pieces), &writer);
    assert!(
        largest <= IMPORT_PIECE_OPS,
        "{} piece(s), the largest {largest} operations: changes each under the piece size are grouped without a bound, so one piece imports a long run of inserts into one text whole (the slow path)",
        pieces.len()
    );
}

/// A hostile writer's shape: the same paste made as many changes, each just
/// under the piece size, appended to one paragraph. Each change is short
/// enough to be grouped, so the cutter puts them all in ONE piece, and the
/// commit imports that piece under the Store's lock. Is that the library's
/// slow path again? Measured against the same characters in real pieces of
/// 20,000.
#[test]
#[ignore = "review measurement: big document"]
fn reviewbd_many_changes_just_under_the_piece_size_are_one_piece() {
    use std::time::Instant;
    for (count, each) in [
        (25usize, IMPORT_PIECE_OPS as usize),
        (50, IMPORT_PIECE_OPS as usize - 1),
    ] {
        let base = LoroDoc::new();
        base.set_peer_id(1).unwrap();
        let first = paragraph(&base, "first words");
        base.commit();
        let writer = base.fork();
        writer.set_peer_id(2).unwrap();
        let text = match writer.get_container(first.id()) {
            Some(loro::Container::Text(t)) => t,
            _ => unreachable!(),
        };
        for index in 0..count {
            writer.set_next_commit_message(&format!("c{index}"));
            text.insert(text.len_unicode(), &"z".repeat(each)).unwrap();
            writer.commit();
        }
        let changes = writer.len_changes() - base.len_changes();
        let started = Instant::now();
        let pieces = causal_pieces(&writer, &base.oplog_vv()).unwrap();
        let cut_in = started.elapsed();
        let live = base.fork();
        let _ = live.get_deep_value();
        let started = Instant::now();
        for piece in &pieces {
            assert!(live.import(piece).unwrap().pending.is_none());
        }
        let as_cut = started.elapsed();
        // The same operations in real 20,000-op ranges, for comparison.
        let mut ranges = Vec::new();
        let end = writer.oplog_vv().get(&2).copied().unwrap_or(0);
        let mut at = 0;
        while at < end {
            let next = (at + IMPORT_PIECE_OPS).min(end);
            ranges.push(
                writer
                    .export(ExportMode::updates_in_range(vec![loro::IdSpan::new(
                        2, at, next,
                    )]))
                    .unwrap(),
            );
            at = next;
        }
        let ranged = base.fork();
        let _ = ranged.get_deep_value();
        let started = Instant::now();
        for piece in &ranges {
            ranged.import(piece).unwrap();
        }
        let in_ranges = started.elapsed();
        eprintln!(
            "REVIEWBD grouped: {count} changes of {each} ops ({changes} changes stored, {} ops) -> {} pieces, cut in {cut_in:?}; imported as cut {as_cut:?} (this is the commit's lock hold); the same ops in {} ranges of 20,000: {in_ranges:?}",
            count * each,
            pieces.len(),
            ranges.len()
        );
        assert_same(&live, &writer);
    }
}

/// What cutting itself costs (off the lock, at staging) for the most changes
/// an edit may hold (10,000) and a whole document may hold (100,000), each a
/// one-character change.
#[test]
#[ignore = "review measurement: big document"]
fn reviewbd_the_cutter_on_many_tiny_changes() {
    use std::time::Instant;
    for count in [10_000usize, 100_000] {
        let base = LoroDoc::new();
        base.set_peer_id(1).unwrap();
        let first = paragraph(&base, "first words");
        base.commit();
        let writer = base.fork();
        writer.set_peer_id(2).unwrap();
        let text = match writer.get_container(first.id()) {
            Some(loro::Container::Text(t)) => t,
            _ => unreachable!(),
        };
        for index in 0..count {
            writer.set_next_commit_message(&format!("c{index}"));
            text.insert(0, "q").unwrap();
            writer.commit();
        }
        let started = Instant::now();
        let pieces = causal_pieces(&writer, &base.oplog_vv()).unwrap();
        let cut_in = started.elapsed();
        let live = base.fork();
        let _ = live.get_deep_value();
        let started = Instant::now();
        for piece in &pieces {
            live.import(piece).unwrap();
        }
        let imported_in = started.elapsed();
        let whole = base.fork();
        let _ = whole.get_deep_value();
        let started = Instant::now();
        whole
            .import(
                &writer
                    .export(ExportMode::updates(&base.oplog_vv()))
                    .unwrap(),
            )
            .unwrap();
        let whole_in = started.elapsed();
        eprintln!(
            "REVIEWBD tiny changes: {count} changes ({} stored) -> {} pieces; cut in {cut_in:?}; pieces imported in {imported_in:?}; one export imported in {whole_in:?}",
            writer.len_changes() - base.len_changes(),
            pieces.len()
        );
        assert_same(&live, &writer);
    }
}

// ---------------------------------------------------------------------------
// Only a fast-forward chain is cut: pieces into a document holding a
// concurrent edit in the same text take Loro's slow path once per piece.
// ---------------------------------------------------------------------------

fn text_of(doc: &LoroDoc) -> LoroText {
    let tree = doc.get_tree("nodes");
    let node = tree.nodes()[0];
    tree.get_meta(node)
        .unwrap()
        .ensure_mergeable_text("text")
        .unwrap()
}

/// The receiver typed in the paragraph before the writer's long paste
/// reached it, and the writer had not seen that typing: what the receiver
/// holds (`known`) is not in the paste's past, so it stays one piece.
#[test]
fn a_paste_that_did_not_see_what_the_receiver_holds_is_not_cut() {
    let base = LoroDoc::new();
    base.set_peer_id(1).unwrap();
    paragraph(&base, "first words");
    base.commit();
    let writer = base.fork();
    writer.set_peer_id(2).unwrap();
    text_of(&writer)
        .insert(0, &"x".repeat(3 * IMPORT_PIECE_OPS as usize))
        .unwrap();
    writer.commit();
    let receiver = base.fork();
    receiver.set_peer_id(3).unwrap();
    text_of(&receiver).insert(3, "typed").unwrap();
    receiver.commit();
    let merged = receiver.fork();
    merged
        .import(&writer.export(loro::ExportMode::all_updates()).unwrap())
        .unwrap();
    let pieces = causal_pieces(&merged, &receiver.oplog_vv()).unwrap();
    assert_eq!(pieces.len(), 1, "a paste concurrent with what is held");
    assert_same(&imported(&receiver, &pieces), &merged);
    // Against the clock the writer did see, the same paste is cut.
    assert!(causal_pieces(&writer, &base.oplog_vv()).unwrap().len() > 1);
}

/// Two writers' long runs in one paragraph, made without seeing each other:
/// not one chain, so one piece.
#[test]
fn concurrent_long_runs_from_two_writers_are_not_cut() {
    let base = LoroDoc::new();
    base.set_peer_id(1).unwrap();
    paragraph(&base, "first words");
    base.commit();
    let merged = base.fork();
    for peer in [2, 3] {
        let writer = base.fork();
        writer.set_peer_id(peer).unwrap();
        for _ in 0..3 {
            let text = text_of(&writer);
            text.insert(text.len_unicode() / 2, &"y".repeat(15_000))
                .unwrap();
            writer.commit();
        }
        merged
            .import(&writer.export(loro::ExportMode::all_updates()).unwrap())
            .unwrap();
    }
    let pieces = causal_pieces(&merged, &base.oplog_vv()).unwrap();
    assert_eq!(pieces.len(), 1);
    assert_same(&imported(&base, &pieces), &merged);
}

/// A chain across writers (the second pasted after receiving the first's
/// paste) is one causal line from `known`, so it is cut, in order.
#[test]
fn a_chain_across_two_writers_is_cut_in_order() {
    let base = LoroDoc::new();
    base.set_peer_id(1).unwrap();
    paragraph(&base, "first words");
    base.commit();
    let first = base.fork();
    first.set_peer_id(2).unwrap();
    text_of(&first)
        .insert(0, &"a".repeat(2 * IMPORT_PIECE_OPS as usize))
        .unwrap();
    first.commit();
    let second = first.fork();
    second.set_peer_id(3).unwrap();
    let text = text_of(&second);
    text.insert(
        text.len_unicode(),
        &"b".repeat(2 * IMPORT_PIECE_OPS as usize),
    )
    .unwrap();
    second.commit();
    let pieces = causal_pieces(&second, &base.oplog_vv()).unwrap();
    assert!(pieces.len() >= 4, "{} pieces", pieces.len());
    assert_same(&imported(&base, &pieces), &second);
}

/// A large commit of ordinary shape, many short paragraphs and far more than
/// a piece's operations in all, is exactly the single export, byte for byte:
/// only a text or list receiving more than a piece is cut.
#[test]
fn many_short_paragraphs_are_exactly_the_single_export() {
    let base = LoroDoc::new();
    base.set_peer_id(1).unwrap();
    paragraph(&base, "first words");
    base.commit();
    let writer = base.fork();
    writer.set_peer_id(2).unwrap();
    for index in 0..2_000 {
        paragraph(&writer, &format!("paragraph {index} {}", "w".repeat(40)));
        writer.commit();
    }
    let total = writer.oplog_vv().get(&2).copied().unwrap_or(0);
    assert!(total > 3 * IMPORT_PIECE_OPS, "{total} operations in all");
    let pieces = causal_pieces(&writer, &base.oplog_vv()).unwrap();
    assert_eq!(
        pieces,
        vec![
            writer
                .export(loro::ExportMode::updates(&base.oplog_vv()))
                .unwrap()
        ],
        "{} pieces",
        pieces.len()
    );
}

// ---------------------------------------------------------------------------
// Second review of the big-document fix: attacks on the guard and the cutter.
// ---------------------------------------------------------------------------

/// A page whose paragraph already holds `chars` characters, committed by
/// peer 1: what the receiver holds.
fn reviewbd2_base(chars: usize) -> LoroDoc {
    let base = LoroDoc::new();
    base.set_peer_id(1).unwrap();
    paragraph(&base, &"b".repeat(chars.max(1)));
    base.commit();
    base
}

/// Time one import of `whole` and the import of `pieces` one by one into
/// copies of `base` that have been read (as the open document is).
fn reviewbd2_times(
    base: &LoroDoc,
    whole: &[u8],
    pieces: &[Vec<u8>],
) -> (std::time::Duration, std::time::Duration) {
    use std::time::Instant;
    let one = base.fork();
    let _ = one.get_deep_value();
    let started = Instant::now();
    one.import(whole).unwrap();
    let whole_in = started.elapsed();
    let cut = base.fork();
    let _ = cut.get_deep_value();
    let started = Instant::now();
    for piece in pieces {
        assert!(cut.import(piece).unwrap().pending.is_none());
    }
    let pieces_in = started.elapsed();
    assert_same(&cut, &one);
    (whole_in, pieces_in)
}

/// A fast-forward chain that is not one long run: one change of 120,000
/// single-character inserts at scattered places in a 60,000-character
/// paragraph. The guard cuts it (one writer, one chain from `known`, one text
/// receiving more than a piece). Pieces must not be slower than one import.
#[test]
#[ignore = "review measurement: big document"]
fn reviewbd2_scattered_inserts_in_one_change_are_not_slower_in_pieces() {
    let base = reviewbd2_base(60_000);
    let writer = base.fork();
    writer.set_peer_id(2).unwrap();
    let text = text_of(&writer);
    let mut seed = 11u64;
    for _ in 0..120_000 {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let len = text.len_unicode();
        text.insert((seed >> 33) as usize % (len + 1), "s").unwrap();
    }
    writer.commit();
    let pieces = causal_pieces(&writer, &base.oplog_vv()).unwrap();
    let whole = writer
        .export(ExportMode::updates(&base.oplog_vv()))
        .unwrap();
    let (whole_in, pieces_in) = reviewbd2_times(&base, &whole, &pieces);
    eprintln!(
        "REVIEWBD2 scattered: 120,000 scattered inserts in {} pieces: one import {whole_in:?}, pieces {pieces_in:?}",
        pieces.len()
    );
    assert!(
        pieces_in <= whole_in + whole_in / 5 + std::time::Duration::from_millis(50),
        "pieces {pieces_in:?} slower than one import {whole_in:?}"
    );
}

/// One change: a 300,000-character paste, then 100,000 of those characters
/// deleted from its middle. Cut (a chain); the same document; not slower.
#[test]
#[ignore = "review measurement: big document"]
fn reviewbd2_a_delete_inside_the_pasted_range_in_the_same_change() {
    let base = reviewbd2_base(20);
    let writer = base.fork();
    writer.set_peer_id(2).unwrap();
    let text = text_of(&writer);
    text.insert(text.len_unicode(), &"p".repeat(300_000))
        .unwrap();
    text.delete(100_000, 100_000).unwrap();
    writer.commit();
    let pieces = causal_pieces(&writer, &base.oplog_vv()).unwrap();
    let whole = writer
        .export(ExportMode::updates(&base.oplog_vv()))
        .unwrap();
    let (whole_in, pieces_in) = reviewbd2_times(&base, &whole, &pieces);
    eprintln!(
        "REVIEWBD2 delete inside: {} pieces: one import {whole_in:?}, pieces {pieces_in:?}",
        pieces.len()
    );
    assert!(
        pieces_in <= whole_in + whole_in / 5 + std::time::Duration::from_millis(50),
        "pieces {pieces_in:?} slower than one import {whole_in:?}"
    );
}

/// When nothing passes the limit, what the Rooms are handed is exactly what
/// they were handed before pieces: the gate's own bytes (the journal row),
/// byte for byte. Three shapes through the real gate.
#[test]
fn reviewbd2_an_uncut_commit_hands_on_exactly_the_gates_bytes() {
    let shapes: [(&str, Box<dyn Fn(&LoroDoc)>); 4] = [
        (
            "one keystroke",
            Box::new(|doc: &LoroDoc| {
                text_of(doc).insert(2, "k").unwrap();
            }),
        ),
        (
            "a 15,000-character paste",
            Box::new(|doc: &LoroDoc| {
                text_of(doc).insert(0, &"q".repeat(15_000)).unwrap();
            }),
        ),
        (
            "300 short paragraphs",
            Box::new(|doc: &LoroDoc| {
                for index in 0..300 {
                    paragraph(doc, &format!("row {index}"));
                }
            }),
        ),
        (
            "a mark and a map write",
            Box::new(|doc: &LoroDoc| {
                text_of(doc).mark(0..3, "bold", true).unwrap();
                doc.get_map("meta").insert("k", 1).unwrap();
            }),
        ),
    ];
    for (what, edit) in shapes {
        let base = reviewbd2_base(40);
        let writer = base.fork();
        writer.set_peer_id(2).unwrap();
        edit(&writer);
        writer.commit();
        let bytes = writer
            .export(ExportMode::updates(&base.oplog_vv()))
            .unwrap();
        let admitted = match crate::bootstrap::admit_received_updates(
            base.fork(),
            vec![bytes],
            u64::MAX,
            &mut 0,
        )
        .unwrap()
        {
            crate::bootstrap::Admission::Admitted(admitted) => admitted,
            crate::bootstrap::Admission::OverBudget { .. } => unreachable!(),
        };
        let pieces = causal_pieces(&admitted.doc, &base.oplog_vv()).unwrap();
        assert_eq!(
            pieces,
            vec![admitted.updates.clone()],
            "{what}: the Room's bytes differ from the gate's (the journal row)"
        );
    }
}
