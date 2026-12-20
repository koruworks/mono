// SPDX-License-Identifier: MPL-2.0

use super::*;

fn id(n: u128) -> DocumentId {
    DocumentId::from_uuid(uuid::Uuid::from_u128(n))
}

fn workspace(n: u128) -> WorkspaceId {
    WorkspaceId::from_uuid(uuid::Uuid::from_u128(n))
}

/// **A second sweep reads only the files that are new.** The first sweep of
/// a customer's workspace read 10,262 file documents, and so did every sweep
/// after it.
#[test]
fn a_hash_once_read_is_not_read_again() {
    let mut known = Known::default();
    let local: HashSet<String> = ["a".to_owned()].into();
    let hash = |file: DocumentId| Some(if file == id(1) { "a" } else { "b" }.to_owned());

    let first = known.sweep(workspace(1), &[id(1), id(2)], &local, hash);
    assert_eq!((first.read, first.remembered), (2, 0));
    assert_eq!(first.remote, vec![id(2)]);

    let second = known.sweep(workspace(1), &[id(1), id(2), id(3)], &local, hash);
    assert_eq!((second.read, second.remembered), (1, 2));
    assert_eq!(second.remote, vec![id(2), id(3)]);
}

/// The answer follows the local blobs, not the memory: a file that arrives
/// stops being remote without its document being read again.
#[test]
fn a_file_that_arrived_is_held_without_another_read() {
    let mut known = Known::default();
    let hash = |_| Some("a".to_owned());
    assert_eq!(
        known
            .sweep(workspace(1), &[id(1)], &HashSet::new(), hash)
            .remote,
        vec![id(1)]
    );
    let arrived = known.sweep(workspace(1), &[id(1)], &["a".to_owned()].into(), |_| {
        panic!("the hash was already known")
    });
    assert!(arrived.remote.is_empty());
}

/// An unreadable file is held, and asked about again next time.
#[test]
fn an_unreadable_file_is_held_and_not_remembered() {
    let mut known = Known::default();
    let first = known.sweep(workspace(1), &[id(1)], &HashSet::new(), |_| None);
    assert!(first.remote.is_empty());
    let second = known.sweep(workspace(1), &[id(1)], &HashSet::new(), |_| None);
    assert_eq!(second.read, 1);
}

/// Another workspace, or a file no longer listed, is forgotten.
#[test]
fn another_workspace_and_an_unlisted_file_are_forgotten() {
    let mut known = Known::default();
    let hash = |_| Some("a".to_owned());
    known.sweep(workspace(1), &[id(1), id(2)], &HashSet::new(), hash);
    assert_eq!(
        known
            .sweep(workspace(1), &[id(1)], &HashSet::new(), hash)
            .read,
        0
    );
    assert_eq!(
        known
            .sweep(workspace(1), &[id(1), id(2)], &HashSet::new(), hash)
            .read,
        1,
        "a file listed again is read again"
    );
    assert_eq!(
        known
            .sweep(workspace(2), &[id(1), id(2)], &HashSet::new(), hash)
            .read,
        2
    );
}

/// Changes during a sweep are owed one more sweep, however many there were.
#[test]
fn changes_during_a_sweep_owe_one_more() {
    let mut turn = Turn::default();
    assert!(turn.begin());
    assert!(!turn.begin());
    assert!(!turn.begin());
    assert!(turn.end(), "one more is owed");
    assert!(turn.begin());
    assert!(!turn.end(), "and nothing after it");
}
