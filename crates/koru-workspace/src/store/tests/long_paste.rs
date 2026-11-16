// SPDX-License-Identifier: MPL-2.0

//! A collaborator's long paste reaching an open window as causal pieces, the
//! way the Store's Room hands a long received commit on: one update message
//! per piece, each cut against the Store's copy.
//!
//! Loro imports such pieces fast one by one into a replica that holds only
//! what they were cut against, and slowly, once per piece, into one that also
//! holds typing in the same text they did not see; there the window imports
//! them together, which costs what one import of the whole paste costs.

use super::*;
use std::time::{Duration, Instant};

/// A page of one paragraph, as the Store holds it.
fn page() -> WorkspaceDoc {
    let mut doc = WorkspaceDoc::create(koru_core::WorkspaceId::new(), "T").expect("create");
    doc.insert(Parent::Root, Node::paragraph("first words").unwrap())
        .unwrap();
    doc
}

/// The text of the paragraph `doc` holds last.
fn last_text(doc: &loro::LoroDoc) -> loro::LoroText {
    let tree = doc.get_tree("nodes");
    let node = *tree.nodes().last().expect("a paragraph");
    tree.get_meta(node)
        .unwrap()
        .ensure_mergeable_text("text")
        .unwrap()
}

/// A writer's paste of `chars` characters at the end of that paragraph, as
/// one update and as causal pieces of `piece` operations.
fn pasted(base: &[u8], chars: usize, piece: i32) -> (Vec<u8>, Vec<Vec<u8>>) {
    let writer = loro::LoroDoc::new();
    writer.import(base).unwrap();
    let before = writer.oplog_vv();
    writer.set_peer_id(4_242).unwrap();
    let text = last_text(&writer);
    text.insert(text.len_unicode(), &"x".repeat(chars)).unwrap();
    writer.commit();
    let whole = writer.export(loro::ExportMode::updates(&before)).unwrap();
    let mut pieces = Vec::new();
    let mut at = before.get(&4_242).copied().unwrap_or(0);
    let end = writer.oplog_vv().get(&4_242).copied().unwrap_or(0);
    while at < end {
        let next = (at + piece).min(end);
        pieces.push(
            writer
                .export(loro::ExportMode::updates_in_range(vec![loro::IdSpan::new(
                    4_242, at, next,
                )]))
                .unwrap(),
        );
        at = next;
    }
    (whole, pieces)
}

/// A window on `base` over a fake link, which has taken `base` from the
/// Store's room (so the Store is known to hold it), optionally with typing
/// of its own in the paragraph that the Store has not confirmed.
fn window(base: &[u8], typed: bool) -> (StoreSession, Arc<FakeLink>, WorkspaceDoc) {
    let (mut session, link, _) = session();
    let mut doc = WorkspaceDoc::from_snapshot(base).unwrap();
    let all = doc.doc().export(loro::ExportMode::all_updates()).unwrap();
    link.push(Event::Updates {
        room: session.room().to_owned(),
        updates: vec![all],
    });
    session.drain(&mut doc).unwrap();
    assert!(
        session.store_holds(&doc),
        "the window holds only the Store's copy"
    );
    if typed {
        last_text(doc.doc()).insert(3, "typed").unwrap();
        doc.doc().commit();
        assert!(!session.store_holds(&doc));
    }
    (session, link, doc)
}

/// Every piece as its own Room message, drained poll by poll (64 a poll, as
/// the real link hands them over); the time all the drains took.
fn deliver(
    session: &mut StoreSession,
    link: &FakeLink,
    doc: &mut WorkspaceDoc,
    pieces: &[Vec<u8>],
) -> Duration {
    for piece in pieces {
        link.push(Event::Updates {
            room: session.room().to_owned(),
            updates: vec![piece.clone()],
        });
    }
    let started = Instant::now();
    for _ in 0..pieces.len().div_ceil(64) + 1 {
        session.drain(doc).unwrap();
    }
    started.elapsed()
}

/// One import of the whole paste into a copy like the window's: the cost the
/// window paid before pieces.
fn single_export(base: &[u8], typed: bool, whole: &[u8]) -> (Duration, loro::LoroValue) {
    let mut doc = WorkspaceDoc::from_snapshot(base).unwrap();
    if typed {
        last_text(doc.doc()).insert(3, "typed").unwrap();
        doc.doc().commit();
    }
    let started = Instant::now();
    doc.import_frames(&[whole.to_vec()]).unwrap();
    (started.elapsed(), doc.doc().get_deep_value())
}

/// Typing in the pasted-into paragraph that the Store had not confirmed: the
/// pieces are imported together, as fast as one import of the whole paste
/// (in pieces, one by one, they cost several times that), and the window
/// ends where one import would. Without that typing the pieces go in one by
/// one, far faster than one import.
#[test]
fn a_long_paste_in_pieces_is_never_slower_in_a_window_than_one_import() {
    let base = page().doc().export(loro::ExportMode::Snapshot).unwrap();
    let (whole, pieces) = pasted(&base, 500_000, 20_000);
    assert_eq!(pieces.len(), 25);

    let (single, expected) = single_export(&base, true, &whole);
    let (mut session, link, mut doc) = window(&base, true);
    let took = deliver(&mut session, &link, &mut doc, &pieces);
    assert_eq!(doc.doc().get_deep_value(), expected);
    eprintln!("window with its own unconfirmed typing: pieces {took:?}, one import {single:?}");
    assert!(
        took <= single * 3 + Duration::from_millis(500),
        "pieces into a window holding typing they did not see took {took:?}; one import {single:?}"
    );

    let (single, expected) = single_export(&base, false, &whole);
    let (mut session, link, mut doc) = window(&base, false);
    let took = deliver(&mut session, &link, &mut doc, &pieces);
    assert_eq!(doc.doc().get_deep_value(), expected);
    eprintln!("window holding only the Store's copy: pieces {took:?}, one import {single:?}");
    assert!(
        took * 4 <= single,
        "pieces one by one took {took:?}; one import {single:?}"
    );
}

/// A paste of more pieces than one poll takes: after the first poll the
/// window holds those pieces as the Store's confirmed source, so the second
/// poll's pieces are still imported one by one (the fast path), not treated
/// as meeting typing they did not see.
#[test]
fn the_second_poll_of_a_long_paste_stays_on_the_fast_path() {
    let base = page().doc().export(loro::ExportMode::Snapshot).unwrap();
    let (whole, pieces) = pasted(&base, 140_000, 2_000);
    assert_eq!(pieces.len(), 70);
    let (mut session, link, mut doc) = window(&base, false);
    for piece in &pieces {
        link.push(Event::Updates {
            room: session.room().to_owned(),
            updates: vec![piece.clone()],
        });
    }
    session.drain(&mut doc).unwrap();
    assert!(
        session.store_holds(&doc),
        "after the first poll the window holds only confirmed source"
    );
    session.drain(&mut doc).unwrap();
    assert!(session.store_holds(&doc));
    let (_, expected) = single_export(&base, false, &whole);
    assert_eq!(doc.doc().get_deep_value(), expected);
}

/// A window with typing of its own takes a whole paste of more pieces than
/// one ordinary poll (70) in one poll and one batch: split over two polls,
/// the second batch would pay for the first again.
#[test]
fn a_window_with_its_own_typing_takes_a_long_paste_in_one_poll() {
    let base = page().doc().export(loro::ExportMode::Snapshot).unwrap();
    let (whole, pieces) = pasted(&base, 140_000, 2_000);
    assert_eq!(pieces.len(), 70);
    let (mut session, link, mut doc) = window(&base, true);
    for piece in &pieces {
        link.push(Event::Updates {
            room: session.room().to_owned(),
            updates: vec![piece.clone()],
        });
    }
    assert!(session.drain(&mut doc).unwrap());
    let (_, expected) = single_export(&base, true, &whole);
    assert_eq!(
        doc.doc().get_deep_value(),
        expected,
        "the whole paste in the first poll"
    );
    assert!(
        !session.drain(&mut doc).unwrap(),
        "nothing left for a second"
    );
}

/// Measurement: where a window with its own unconfirmed typing spends its
/// time on a long paste in pieces, against one import of the whole paste,
/// each three times: the drain, `import_frames_together` alone, and one
/// import.
#[test]
#[ignore = "measurement: a long paste into a window with unconfirmed typing"]
fn measure_a_long_paste_into_a_window_with_its_own_typing() {
    for chars in [500_000usize, 1_500_000] {
        let base = page().doc().export(loro::ExportMode::Snapshot).unwrap();
        let (whole, pieces) = pasted(&base, chars, 20_000);
        for round in 0..if chars > 1_000_000 { 1 } else { 3 } {
            let (single, _) = single_export(&base, true, &whole);
            let (mut session, link, mut doc) = window(&base, true);
            let drained = deliver(&mut session, &link, &mut doc, &pieces);
            let mut copy = WorkspaceDoc::from_snapshot(&base).unwrap();
            last_text(copy.doc()).insert(3, "typed").unwrap();
            copy.doc().commit();
            let started = Instant::now();
            copy.import_frames_together(&pieces).unwrap();
            let together = started.elapsed();
            eprintln!(
                "{chars} chars, round {round}: one import {single:?}; drain of {} pieces {drained:?}; import_frames_together alone {together:?}",
                pieces.len()
            );
        }
    }
}
