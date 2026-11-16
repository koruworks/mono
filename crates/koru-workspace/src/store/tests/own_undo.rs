// SPDX-License-Identifier: MPL-2.0

//! **Undo reverts only this person's own edits** in a document another member
//! edits at the same time, on the path the app really takes: the other
//! member's change arrives as a room frame, [`StoreSession::drain`] imports
//! it, and Ctrl+Z is [`WorkspaceDoc::undo`] on the same replica.
//!
//! Typing is driven the way the editor drives it: `begin_group` before every
//! keystroke, `checkpoint` when the caret moves. The core's own tests
//! (`koru-core/tests/convergence.rs`) prove the library half with two bare
//! replicas; these prove it through the session, a held replica and a
//! reconnect.

use super::*;

/// The paragraph every case edits, already in both replicas before undo is
/// recorded: neither person can undo it.
fn shared_paragraph() -> (
    StoreSession,
    Arc<FakeLink>,
    WorkspaceDoc,
    WorkspaceDoc,
    NodeIdOf,
) {
    let (session, link, mut mine) = session();
    let paragraph = mine
        .insert(Parent::Root, Node::paragraph("payout").unwrap())
        .unwrap();
    let theirs = WorkspaceDoc::from_snapshot(&mine.export_snapshot().unwrap()).unwrap();
    mine.enable_undo();
    (session, link, mine, theirs, paragraph)
}

type NodeIdOf = koru_core::NodeId;

/// Type `text` at `at` one keystroke at a time, as the editor does.
fn type_at(doc: &mut WorkspaceDoc, paragraph: NodeIdOf, at: usize, text: &str) {
    for (i, ch) in text.chars().enumerate() {
        assert!(doc.begin_group(), "undo is on");
        doc.insert_text(paragraph, at + i, &ch.to_string())
            .expect("type");
    }
}

fn text(doc: &WorkspaceDoc, paragraph: NodeIdOf) -> String {
    doc.read(paragraph)
        .unwrap()
        .content
        .as_text()
        .unwrap_or_default()
        .to_owned()
}

/// The other member types, and the room carries it here.
fn they_type(
    theirs: &mut WorkspaceDoc,
    link: &FakeLink,
    session: &mut StoreSession,
    mine: &mut WorkspaceDoc,
    edit: impl FnOnce(&mut WorkspaceDoc),
) {
    let mark = theirs.version();
    edit(theirs);
    link.delivers(vec![theirs.export_updates_since(&mark).unwrap()]);
    session
        .drain(mine)
        .expect("the other member's edit applies");
}

/// Both people type in the same paragraph, turn about. Each Ctrl+Z takes
/// back one run of this person's, newest first, and every character the
/// other member typed stays; Redo puts the runs back; and the undo is an
/// ordinary edit that reaches the other member.
#[test]
fn undo_takes_back_my_runs_and_keeps_theirs_in_the_same_paragraph() {
    let (mut session, link, mut mine, mut theirs, paragraph) = shared_paragraph();

    type_at(&mut mine, paragraph, 0, "reward ");
    mine.checkpoint();
    they_type(&mut theirs, &link, &mut session, &mut mine, |doc| {
        let end = doc.text_len(paragraph).unwrap();
        doc.insert_text(paragraph, end, " now").unwrap();
    });
    assert_eq!(text(&mine, paragraph), "reward payout now");
    let end = mine.text_len(paragraph).unwrap();
    type_at(&mut mine, paragraph, end, "!!");
    mine.checkpoint();
    assert_eq!(text(&mine, paragraph), "reward payout now!!");

    assert!(mine.undo().unwrap());
    assert_eq!(text(&mine, paragraph), "reward payout now");
    assert!(mine.undo().unwrap());
    assert_eq!(text(&mine, paragraph), "payout now", "their run stayed");
    assert!(
        !mine.undo().unwrap(),
        "nothing of mine is left to undo, and theirs is never undone"
    );
    assert_eq!(text(&mine, paragraph), "payout now");

    assert!(mine.redo().unwrap());
    assert!(mine.redo().unwrap());
    assert_eq!(text(&mine, paragraph), "reward payout now!!");
    assert!(mine.undo().unwrap());

    // The undo is sent like any edit, and the other member converges on it.
    assert!(session.publish(&mine).expect("publish").is_some());
    theirs.import(&mine.export_all_updates().unwrap()).unwrap();
    assert_eq!(text(&theirs, paragraph), "reward payout now");
}

/// The other member's edit lands in the middle of a run of typing, in the
/// same paragraph. The run is still taken back in steps of typing, not one
/// character per Ctrl+Z: what was typed after the interruption is one step,
/// what was typed before it another.
#[test]
fn a_remote_edit_in_the_middle_of_my_typing_leaves_my_run_whole_steps() {
    let (mut session, link, mut mine, mut theirs, paragraph) = shared_paragraph();

    type_at(&mut mine, paragraph, 6, "abc");
    they_type(&mut theirs, &link, &mut session, &mut mine, |doc| {
        doc.insert_text(paragraph, 0, "X").unwrap();
    });
    assert_eq!(text(&mine, paragraph), "Xpayoutabc");
    // The caret did not move: the editor opens no new step here.
    type_at(&mut mine, paragraph, 10, "def");
    mine.checkpoint();
    assert_eq!(text(&mine, paragraph), "Xpayoutabcdef");

    assert!(mine.undo().unwrap());
    assert_eq!(
        text(&mine, paragraph),
        "Xpayoutabc",
        "one Ctrl+Z took back the whole run typed after their edit"
    );
    assert!(mine.undo().unwrap());
    assert_eq!(text(&mine, paragraph), "Xpayout");
    assert!(!mine.undo().unwrap());
    assert_eq!(text(&mine, paragraph), "Xpayout", "their X stayed");
}

/// A held replica (a member the Store says may not write now) still follows
/// the other member's edits, and Undo changes nothing in it: no operation is
/// made. Released again, as when the Store confirms the member still writes,
/// Ctrl+Z takes back this person's own run and leaves what arrived while it
/// was held.
#[test]
fn a_held_document_undoes_nothing_and_keeps_my_history_for_after() {
    let (mut session, link, mut mine, mut theirs, paragraph) = shared_paragraph();
    type_at(&mut mine, paragraph, 0, "mine ");
    mine.checkpoint();
    let batch = session.publish(&mine).expect("publish").expect("sent");
    link.acks(batch, UpdateStatusCode::Ok);
    session.drain(&mut mine).unwrap();

    session.hold(&mine);
    mine.set_read_only(true);
    they_type(&mut theirs, &link, &mut session, &mut mine, |doc| {
        let end = doc.text_len(paragraph).unwrap();
        doc.insert_text(paragraph, end, " theirs").unwrap();
    });
    assert_eq!(text(&mine, paragraph), "mine payout theirs");
    let before = mine.version();
    assert!(
        !mine.undo().unwrap_or(false),
        "a held document undoes nothing"
    );
    assert!(!mine.redo().unwrap_or(false));
    assert_eq!(mine.version(), before, "no operation was made");
    assert_eq!(text(&mine, paragraph), "mine payout theirs");
    let sent = link.sent().len();
    let _ = session.publish(&mine);
    assert_eq!(link.sent().len(), sent, "a held room sends nothing");

    mine.set_read_only(false);
    session.release();
    assert!(mine.undo().unwrap());
    assert_eq!(text(&mine, paragraph), "payout theirs");
}

/// The connection to the Store drops and comes back, and the session rejoins.
/// The replica is the same one, so the history is too: Ctrl+Z still takes
/// back this person's runs from before and after the reconnect, and leaves
/// the other member's edit that arrived after it.
#[test]
fn undo_reaches_across_a_rejoin_and_keeps_their_edit() {
    let (mut session, link, mut mine, mut theirs, paragraph) = shared_paragraph();
    type_at(&mut mine, paragraph, 0, "before ");
    mine.checkpoint();
    let batch = session.publish(&mine).expect("publish").expect("sent");
    link.acks(batch, UpdateStatusCode::Ok);
    session.drain(&mut mine).unwrap();
    // The other member has what was sent before the connection dropped.
    theirs.import(&mine.export_all_updates().unwrap()).unwrap();

    link.drops_and_returns();
    session.drain(&mut mine).unwrap();
    let end = mine.text_len(paragraph).unwrap();
    type_at(&mut mine, paragraph, end, " after");
    mine.checkpoint();
    session.publish(&mine).expect("publish after the reconnect");
    assert_eq!(link.joins().len(), 1, "it rejoined");

    // Their edit arrives after the reconnect.
    they_type(&mut theirs, &link, &mut session, &mut mine, |doc| {
        doc.insert_text(paragraph, 0, "> ").unwrap();
    });
    assert_eq!(text(&mine, paragraph), "> before payout after");

    assert!(mine.undo().unwrap());
    assert_eq!(text(&mine, paragraph), "> before payout");
    assert!(mine.undo().unwrap());
    assert_eq!(text(&mine, paragraph), "> payout", "their edit stayed");
    assert!(!mine.undo().unwrap());
    assert!(session.publish(&mine).expect("publish").is_some());
}
