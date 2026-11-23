// SPDX-License-Identifier: MPL-2.0

//! The gate's own tests — every bound, the crafted headers, nesting, panics
//! contained in child processes, the rebuild's determinism, the update
//! budget — are beside the gate, in `koru-loro-unit`'s `gate/tests.rs`. These pin Store's policy on top of it: the code and
//! detail each entry point reports for each kind of refusal, which the Join,
//! the live session and private backup branch on.

use super::*;
use koru_loro_unit::gate::crafted::{CRAFTED, UNIT_HONEST};
use koru_loro_unit::gate::{
    STATE_DISAGREES, TOO_DEEP, TOO_LARGE, TOO_MANY_CHANGES, TOO_MANY_OPS, TOO_MANY_PEERS,
};
use loro::{ExportMode, LoroValue};

fn refusal<T>(outcome: Result<T>) -> (Code, String) {
    match outcome {
        Ok(_) => panic!("admitted"),
        Err(error) => (error.code(), error.message().to_owned()),
    }
}

fn text(peer: u64, words: &str) -> LoroDoc {
    let doc = LoroDoc::new();
    doc.set_peer_id(peer).unwrap();
    doc.get_text("text").insert(0, words).unwrap();
    doc.commit();
    doc
}

/// `base` plus one edit by `peer`, and that edit's update bytes.
fn edited(base: &LoroDoc, peer: u64, words: &str) -> Vec<u8> {
    let writer = base.fork();
    let before = writer.oplog_vv();
    writer.set_peer_id(peer).unwrap();
    writer.get_text("text").insert(0, words).unwrap();
    writer.commit();
    writer.export(ExportMode::updates(&before)).unwrap()
}

#[test]
fn a_received_snapshots_refusal_is_the_senders_and_an_own_ones_is_corruption() {
    // A crafted header: named, under each entry point's code.
    assert_eq!(
        refusal(admit_received(&CRAFTED)),
        (Code::CrdtRejected, NON_NORMAL.into())
    );
    assert_eq!(
        refusal(read_own(&CRAFTED)),
        (Code::CorruptState, NON_NORMAL.into())
    );
    // Bytes Loro cannot read.
    let garbage = b"not a loro snapshot".to_vec();
    assert_eq!(
        refusal(admit_received(&garbage)),
        (Code::CrdtRejected, String::new())
    );
    assert_eq!(
        refusal(read_own(&garbage)),
        (Code::CorruptState, String::new())
    );
    assert_eq!(
        refusal(admit_private_backup(&garbage)),
        (Code::CrdtRejected, String::new())
    );
    // Changes whose ancestors the bytes do not carry.
    let base = text(1, "base");
    let pending = edited(&base, 2, "later");
    assert_eq!(
        refusal(admit_received(&pending)),
        (Code::CrdtRejected, String::new())
    );
    assert_eq!(
        refusal(read_own(&pending)),
        (Code::VersionUnavailable, String::new())
    );
    // A locally registered empty root: a received snapshot's state disagrees
    // with its changes, a private backup's is admitted.
    let source = LoroDoc::new();
    source.get_map("name").insert("x", "content").unwrap();
    assert!(source.get_tree("empty tree").get_nodes(false).is_empty());
    source.commit();
    let bytes = source.export(ExportMode::Snapshot).unwrap();
    assert_eq!(
        refusal(admit_received(&bytes)),
        (Code::CrdtRejected, STATE_DISAGREES.into())
    );
    assert_eq!(
        admit_private_backup(&bytes).ok().unwrap().doc.oplog_vv(),
        source.oplog_vv()
    );
    // An honest governance-shaped unit: rebuilt, and the rebuild decodes.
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
    assert!(same_entries(
        &read_own(&rebuilt).unwrap().oplog_vv(),
        &unit.oplog_vv()
    ));
}

#[test]
fn a_received_edits_refusal_is_the_changes_when_honest_and_the_sessions_otherwise() {
    let live = text(1, "live");
    let admit = |frame: Vec<u8>| admit_received_updates(live.fork(), vec![frame], u64::MAX, &mut 0);
    // An honest edit lands, as Loro's own bytes.
    match admit(edited(&live, 2, "honest")).unwrap() {
        Admission::Admitted(AdmittedUpdates { doc, updates }) => {
            assert!(!updates.is_empty());
            assert!(doc.oplog_vv().get(&2).is_some());
        }
        Admission::OverBudget { .. } => panic!("over a budget of u64::MAX"),
    }
    // Past a change bound an honest device can reach: the change's refusal.
    // Decided from the frame's header, before anything is imported.
    let paste = edited(&live, 3, &"p".repeat(2_000_001));
    assert_eq!(
        refusal(admit(paste)),
        (Code::CrdtRejected, TOO_MANY_OPS.into())
    );
    // A crafted snapshot offered as an edit: the session's.
    assert_eq!(
        refusal(admit(CRAFTED.to_vec())),
        (Code::CorruptState, NON_NORMAL.into())
    );
    // Bytes that are not Loro's: the session's, bare.
    assert_eq!(
        refusal(admit(b"not loro".to_vec())),
        (Code::CorruptState, String::new())
    );
    // An edit whose ancestors the live copy lacks: not yet applicable.
    let ahead = live.fork();
    ahead.set_peer_id(4).unwrap();
    ahead.get_text("text").insert(0, "first").unwrap();
    ahead.commit();
    let gap = edited(&ahead, 5, "second");
    assert_eq!(
        refusal(admit(gap)),
        (Code::VersionUnavailable, String::new())
    );
}

#[test]
fn only_the_bounds_an_honest_device_can_reach_are_the_changes_refusal() {
    // The live session's classification of every named gate refusal.
    for (detail, code) in [
        (TOO_MANY_PEERS, Code::CrdtRejected),
        (TOO_MANY_CHANGES, Code::CrdtRejected),
        (TOO_MANY_OPS, Code::CrdtRejected),
        (TOO_LARGE, Code::CrdtRejected),
        (TOO_DEEP, Code::CorruptState),
        (NON_NORMAL, Code::CorruptState),
        (STATE_DISAGREES, Code::CorruptState),
        (koru_loro_unit::gate::LORO_PANIC, Code::CorruptState),
    ] {
        let error = update_refusal(GateError::Refused(detail));
        assert_eq!((error.code(), error.message()), (code, detail), "{detail}");
    }
    for (refusal, code) in [
        (GateError::Undecodable, Code::CorruptState),
        (GateError::Incomplete, Code::VersionUnavailable),
        (GateError::NoThread, Code::CorruptState),
    ] {
        let error = update_refusal(refusal);
        assert_eq!((error.code(), error.message()), (code, ""), "{refusal:?}");
    }
    // And of the others: the sender's, and corruption of own bytes.
    for refusal in [
        GateError::Refused(TOO_DEEP),
        GateError::Undecodable,
        GateError::Incomplete,
        GateError::NoThread,
    ] {
        assert_eq!(sender_refusal(refusal).code(), Code::CrdtRejected);
        assert_eq!(sender_refusal(refusal).message(), refusal.detail());
    }
    assert_eq!(
        gate_error(GateError::NoThread),
        Error::bare(Code::StorageFailed)
    );
    assert_eq!(
        gate_error(GateError::Incomplete),
        Error::bare(Code::VersionUnavailable)
    );
}

mod big_document;
