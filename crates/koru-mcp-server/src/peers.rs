// SPDX-License-Identifier: MPL-2.0

//! Which Loro peer an MCP write goes out on.
//!
//! A bridge used to open every document it wrote on a fresh peer, so every
//! `edit_document` added a permanent entry to that document's version vector —
//! four hundred edits by an agent were four kilobytes on every replica, enough
//! on their own to cross Cloud's old object bound. A write now goes out on a
//! peer saved in the install's pool ([`koru_store_core::peer_lease`]), which
//! this process holds for its lifetime and hands back clean.
//!
//! **One write at a time on the saved peer.** Two calls in this process writing
//! the same document on one peer from the same snapshot would mint the same
//! operation ids. So the saved peer is taken by one call at a time; a call that
//! finds it taken writes on a fresh peer, exactly as before, rather than wait.
//!
//! **Durable before reused.** [`Peers::persisting`] marks the slot `writing`
//! before an update is sent and `clean` once the Store has confirmed it; a
//! persist that fails or times out retires the peer, because its update may
//! still land after the next call has read the document without it.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use koru_store_core::peer_lease::PeerLease;

pub(crate) struct Peers {
    /// The Store root: the pool lives under it, and so do the outboxes whose
    /// files say a peer's work is not all in the Store yet.
    root: Option<PathBuf>,
    busy: AtomicBool,
    lease: Mutex<Lease>,
}

enum Lease {
    Untried,
    Held(PeerLease),
    /// No slot free, or the pool's directory could not be used: every write
    /// in this process goes out on a fresh peer.
    Unavailable,
}

/// The right to write on the saved peer for one call, if this call has it.
pub(crate) struct WritePeer(Option<Arc<Peers>>);

impl Peers {
    /// `root` is the Store root; `None` for a host with no Store root of its
    /// own (an embedded Store, a hermetic test), which keeps fresh peers.
    pub(crate) fn new(root: Option<PathBuf>) -> Arc<Self> {
        Arc::new(Self {
            root,
            busy: AtomicBool::new(false),
            lease: Mutex::new(Lease::Untried),
        })
    }

    /// The saved peer for this call, or nothing when another call has it.
    pub(crate) fn take(self: &Arc<Self>) -> WritePeer {
        if self.root.is_none() || self.busy.swap(true, Ordering::AcqRel) {
            return WritePeer(None);
        }
        WritePeer(Some(self.clone()))
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Lease> {
        self.lease.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn peer(&self) -> Option<u64> {
        let mut lease = self.held();
        if matches!(*lease, Lease::Untried) {
            let root = self.root.as_deref().expect("taken only with a pool");
            let owed = |peer| koru_workspace::store::outbox::holds_replica(Some(root), peer);
            *lease = match PeerLease::acquire(&koru_store_core::peer_lease::pool_dir(root), &owed) {
                Ok(Some(held)) => Lease::Held(held),
                Ok(None) => {
                    tracing::info!("every saved peer is held; writing on fresh peers");
                    Lease::Unavailable
                }
                Err(error) => {
                    tracing::warn!(%error, "the peer pool is unusable; writing on fresh peers");
                    Lease::Unavailable
                }
            };
        }
        match &*lease {
            Lease::Held(held) => Some(held.peer()),
            _ => None,
        }
    }

    /// Run `persist` for a document on `peer`, keeping the slot honest about
    /// whether everything written on it is durable.
    pub(crate) fn persisting<T>(
        &self,
        peer: u64,
        persist: impl FnOnce() -> Result<T, crate::ToolError>,
    ) -> Result<T, crate::ToolError> {
        let saved = {
            let mut lease = self.held();
            match &mut *lease {
                Lease::Held(held) if held.peer() == peer => {
                    if let Err(error) = held.sending() {
                        // Unable to say "writing" means unable to promise the
                        // next holder anything: stop using the pool.
                        tracing::warn!(%error, "the peer slot could not be marked; leaving the pool");
                        *lease = Lease::Unavailable;
                    }
                    matches!(*lease, Lease::Held(_))
                }
                _ => false,
            }
        };
        let result = persist();
        if saved {
            let mut lease = self.held();
            if let Lease::Held(held) = &mut *lease {
                let settled = match &result {
                    Ok(_) => held.confirmed(),
                    Err(_) => held.retire(),
                };
                if let Err(error) = settled {
                    tracing::warn!(%error, "the peer slot could not be settled; leaving the pool");
                    *lease = Lease::Unavailable;
                }
            }
        }
        result
    }
}

impl WritePeer {
    /// Put `doc` on the saved peer before it writes anything. A document this
    /// call does not hold the saved peer for keeps the fresh peer it opened on.
    pub(crate) fn pin(&self, doc: &loro::LoroDoc) {
        let Some(peers) = &self.0 else { return };
        let Some(peer) = peers.peer() else { return };
        if let Err(error) = doc.set_peer_id(peer) {
            tracing::warn!(%error, "the saved peer could not be set; writing on a fresh one");
        }
    }
}

impl Drop for WritePeer {
    fn drop(&mut self) {
        if let Some(peers) = &self.0 {
            peers.busy.store(false, Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests;
