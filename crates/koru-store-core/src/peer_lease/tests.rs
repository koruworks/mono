// SPDX-License-Identifier: MPL-2.0

use super::*;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "koru-peer-lease-{name}-{}",
        crate::service::mint_peer_id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

#[test]
fn a_clean_slot_hands_its_peer_to_the_next_holder() {
    let dir = scratch("reuse");
    let first = PeerLease::acquire(&dir, &|_| false).unwrap().unwrap();
    let peer = first.peer();
    assert_eq!(first.slot(), 0);
    drop(first);
    let second = PeerLease::acquire(&dir, &|_| false).unwrap().unwrap();
    assert_eq!(second.slot(), 0);
    assert_eq!(second.peer(), peer, "a clean slot is reused, not re-minted");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn two_holders_never_share_a_slot() {
    let dir = scratch("exclusive");
    let a = PeerLease::acquire(&dir, &|_| false).unwrap().unwrap();
    let b = PeerLease::acquire(&dir, &|_| false).unwrap().unwrap();
    assert_ne!(a.slot(), b.slot());
    assert_ne!(a.peer(), b.peer());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_holder_that_never_confirmed_leaves_a_fresh_peer_behind() {
    let dir = scratch("crash");
    let mut first = PeerLease::acquire(&dir, &|_| false).unwrap().unwrap();
    let peer = first.peer();
    first.sending().unwrap();
    // Dropped while `writing`: what a crash between send and confirm leaves.
    drop(first);
    let second = PeerLease::acquire(&dir, &|_| false).unwrap().unwrap();
    assert_eq!(second.slot(), 0);
    assert_ne!(second.peer(), peer, "an unconfirmed peer is never reused");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_confirmed_write_keeps_the_peer() {
    let dir = scratch("confirmed");
    let mut first = PeerLease::acquire(&dir, &|_| false).unwrap().unwrap();
    let peer = first.peer();
    first.sending().unwrap();
    first.confirmed().unwrap();
    drop(first);
    assert_eq!(
        PeerLease::acquire(&dir, &|_| false)
            .unwrap()
            .unwrap()
            .peer(),
        peer
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn retiring_mints_in_place_and_is_never_handed_back() {
    let dir = scratch("retire");
    let mut lease = PeerLease::acquire(&dir, &|_| false).unwrap().unwrap();
    let old = lease.peer();
    lease.sending().unwrap();
    lease.retire().unwrap();
    assert_ne!(lease.peer(), old);
    let new = lease.peer();
    drop(lease);
    assert_eq!(
        PeerLease::acquire(&dir, &|_| false)
            .unwrap()
            .unwrap()
            .peer(),
        new
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_torn_or_foreign_file_is_re_minted() {
    let dir = scratch("torn");
    std::fs::create_dir_all(&dir).unwrap();
    for text in [
        "",
        "koru-peer-slot v1\n12",
        "koru-peer-slot v1\n0\nclean\n",
        "nonsense",
    ] {
        std::fs::write(dir.join("slot-00.peer"), text).unwrap();
        let lease = PeerLease::acquire(&dir, &|_| false).unwrap().unwrap();
        assert_ne!(lease.peer(), 0);
        assert_ne!(lease.peer(), 12);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_full_pool_answers_none() {
    let dir = scratch("full");
    let held: Vec<_> = (0..SLOTS)
        .map(|_| PeerLease::acquire(&dir, &|_| false).unwrap().unwrap())
        .collect();
    assert!(PeerLease::acquire(&dir, &|_| false).unwrap().is_none());
    drop(held);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_clean_peer_still_owed_elsewhere_is_re_minted() {
    let dir = scratch("owed");
    let first = PeerLease::acquire(&dir, &|_| false).unwrap().unwrap();
    let peer = first.peer();
    drop(first);
    let second = PeerLease::acquire(&dir, &|owed| owed == peer)
        .unwrap()
        .unwrap();
    assert_ne!(
        second.peer(),
        peer,
        "an outbox still holding its work keeps it out"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
