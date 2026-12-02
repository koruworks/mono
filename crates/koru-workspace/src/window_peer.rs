// SPDX-License-Identifier: MPL-2.0

//! The saved Loro peer a desktop window writes on.
//!
//! A window used to open every document on a fresh peer, so every open that
//! was typed into added a permanent entry to that document's version vector —
//! and the manifest's, on every rename or new document. A window now holds one
//! peer from the install's pool ([`koru_store_core::peer_lease`]) for its
//! lifetime, and hands it back clean when it closes with nothing owed.
//!
//! **Once per document per window.** The first open of a document here goes out
//! on the saved peer. A document closed and opened again in the same window
//! gets a fresh one: closing hands its work to the outbox or waits for the
//! Store, but an update still in flight could land after the reopened copy was
//! read without it, and a fresh peer cannot collide with anything.
//!
//! **Writing until proven otherwise.** The slot is marked `writing` the moment
//! the window first uses it, and `clean` only when the window is dropped with
//! every open document confirmed by the Store. A crash leaves it `writing`, and
//! the next holder mints a new peer — one entry, as every open used to cost.
//! Work a closed tab left in an outbox keeps its peer out of the pool too:
//! [`crate::store::outbox::holds_replica`] is asked before a slot is reused.

use std::collections::HashSet;
use std::path::Path;

use koru_store_core::peer_lease::{self, PeerLease};

#[derive(Default)]
pub(crate) struct WindowPeer {
    lease: Lease,
    opened: HashSet<String>,
}

#[derive(Default)]
enum Lease {
    #[default]
    Untried,
    Held(PeerLease),
    /// No slot free, no Store root, or the pool unusable: fresh peers, as
    /// before.
    Unavailable,
}

impl WindowPeer {
    /// The peer to open the document named `key` on: the saved one the first
    /// time this window holds it, `None` — keep the fresh peer — after that.
    pub(crate) fn first_open(&mut self, store_root: Option<&Path>, key: String) -> Option<u64> {
        if !self.opened.insert(key) {
            return None;
        }
        if matches!(self.lease, Lease::Untried) {
            self.lease = acquire(store_root);
        }
        let Lease::Held(lease) = &mut self.lease else {
            return None;
        };
        if let Err(error) = lease.sending() {
            tracing::warn!(%error, "the window's peer slot could not be marked; using fresh peers");
            self.lease = Lease::Unavailable;
            return None;
        }
        Some(lease.peer())
    }

    /// The window is going away. `confirmed` is whether the Store holds
    /// everything it wrote; only then may the slot go to the next holder as it
    /// is.
    pub(crate) fn settle(&mut self, confirmed: bool) {
        if !confirmed {
            return;
        }
        if let Lease::Held(lease) = &mut self.lease
            && let Err(error) = lease.confirmed()
        {
            tracing::warn!(%error, "the window's peer slot could not be marked clean");
        }
    }
}

fn acquire(store_root: Option<&Path>) -> Lease {
    let Some(root) = store_root
        .map(Path::to_path_buf)
        .or_else(koru_channel::store_root)
    else {
        return Lease::Unavailable;
    };
    let owed = |peer| crate::store::outbox::holds_replica(Some(&root), peer);
    match PeerLease::acquire(&peer_lease::pool_dir(&root), &owed) {
        Ok(Some(lease)) => Lease::Held(lease),
        Ok(None) => {
            tracing::info!("every saved peer is held; this window writes on fresh peers");
            Lease::Unavailable
        }
        Err(error) => {
            tracing::warn!(%error, "the peer pool is unusable; this window writes on fresh peers");
            Lease::Unavailable
        }
    }
}

/// Put `doc` on `peer` before it writes anything; `None` leaves it on the fresh
/// peer it opened on.
pub(crate) fn pin(doc: &loro::LoroDoc, peer: Option<u64>) {
    if let Some(peer) = peer
        && let Err(error) = doc.set_peer_id(peer)
    {
        tracing::warn!(%error, "the saved peer could not be set; writing on a fresh one");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "koru-window-peer-{name}-{}",
            loro::LoroDoc::new().peer_id()
        ))
    }

    #[test]
    fn a_document_reopened_in_the_same_window_gets_a_fresh_peer() {
        let root = root("reopen");
        let mut window = WindowPeer::default();
        let first = window.first_open(Some(&root), "document:a".into());
        assert!(first.is_some());
        assert_eq!(window.first_open(Some(&root), "document:b".into()), first);
        assert_eq!(window.first_open(Some(&root), "document:a".into()), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_window_closed_with_everything_confirmed_hands_its_peer_on() {
        let root = root("handoff");
        let mut window = WindowPeer::default();
        let peer = window.first_open(Some(&root), "document:a".into());
        window.settle(true);
        drop(window);
        let mut next = WindowPeer::default();
        assert_eq!(next.first_open(Some(&root), "document:a".into()), peer);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_window_closed_owing_work_leaves_a_fresh_peer_behind() {
        let root = root("owing");
        let mut window = WindowPeer::default();
        let peer = window.first_open(Some(&root), "document:a".into());
        window.settle(false);
        drop(window);
        let mut next = WindowPeer::default();
        let again = next.first_open(Some(&root), "document:a".into());
        assert!(again.is_some());
        assert_ne!(again, peer);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn work_left_in_an_outbox_keeps_the_peer_out_of_the_pool() {
        let root = root("outbox");
        let mut window = WindowPeer::default();
        let peer = window.first_open(Some(&root), "document:a".into()).unwrap();
        window.settle(true);
        drop(window);
        let buffered = root.join("outbox").join("ws").join("doc");
        std::fs::create_dir_all(&buffered).unwrap();
        std::fs::write(buffered.join(format!("{peer:016x}.loro")), b"owed").unwrap();
        assert!(crate::store::outbox::holds_replica(Some(&root), peer));
        let mut next = WindowPeer::default();
        let again = next.first_open(Some(&root), "document:a".into()).unwrap();
        assert_ne!(
            again, peer,
            "a peer whose work is still in an outbox is not reused"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
