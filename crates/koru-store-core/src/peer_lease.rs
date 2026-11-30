// SPDX-License-Identifier: MPL-2.0

//! A small, saved pool of Loro peer ids for writers that are not the Store.
//!
//! **Why it exists.** Every peer that ever writes a document keeps an entry in
//! that document's version vector forever — about ten bytes each, carried by
//! every replica and every Cloud object header. A writer that mints a fresh
//! peer per call (an MCP edit) or per open (a window) grows every document it
//! touches without bound; a workspace's system document reached 4,611 bytes
//! that way and Cloud refused it. The Store owner already keeps one persisted
//! peer for the install ([`crate::service::Store::peer_id`]); this is the same
//! idea for the processes beside it, several of which run at once.
//!
//! **Why a pool and not one id.** Two writers on one peer at the same time mint
//! the same operation ids for different content, and Loro then corrupts the
//! document silently. Each slot is held by one writer at a time under an OS file
//! lock, which the operating system releases when the holder exits, however it
//! exits.
//!
//! **The one safety rule.** A slot's peer is handed to the next holder only when
//! every operation written on it is known durable in the Store — so the next
//! holder, which reads the document from the Store, starts from a state that
//! already holds all of that peer's operations and continues its counter rather
//! than reusing it. The slot file records that as `clean`; a writer marks it
//! `writing` before it sends anything and `clean` once the Store has confirmed.
//! A holder that crashed in between, a persist that failed or timed out, a
//! file torn or unreadable: in every such case the next holder mints a new peer
//! for the slot instead. A fresh peer costs one version-vector entry; a reused
//! one that was not clean can cost a document.
//!
//! **Bounded, not zero.** An install adds at most one entry per slot to any one
//! document, plus one per failure — instead of one per call.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// How many writers may hold a saved peer at once. A writer that finds every
/// slot held is not refused: it falls back to a fresh peer, as before.
pub const SLOTS: usize = 64;

const HEADER: &str = "koru-peer-slot v1";
const CLEAN: &str = "clean";
const WRITING: &str = "writing";

/// The pool's directory under a Store root.
pub fn pool_dir(store_root: &Path) -> PathBuf {
    store_root.join("peers")
}

/// One held slot: a peer id this process alone may write with until it drops.
#[derive(Debug)]
pub struct PeerLease {
    file: File,
    slot: usize,
    peer: u64,
    writing: bool,
}

impl PeerLease {
    /// Hold the lowest free slot under `dir`, creating the directory if it is
    /// missing. `Ok(None)` when every slot is held by someone else.
    ///
    /// Lowest first, so an install that rarely runs more than a couple of
    /// writers at once keeps reusing the same couple of peers.
    ///
    /// `owed` answers whether work written on a peer may still be waiting
    /// somewhere outside the Store — a writer's outbox on this machine — in
    /// which case a slot recorded clean is re-minted all the same: the next
    /// holder would read the document without that work and reuse its counters.
    pub fn acquire(dir: &Path, owed: &dyn Fn(u64) -> bool) -> io::Result<Option<Self>> {
        std::fs::create_dir_all(dir)?;
        for slot in 0..SLOTS {
            let path = dir.join(format!("slot-{slot:02}.peer"));
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)?;
            match file.try_lock() {
                Ok(()) => {}
                Err(std::fs::TryLockError::WouldBlock) => continue,
                Err(std::fs::TryLockError::Error(error)) => return Err(error),
            }
            let mut text = String::new();
            // An unreadable file is a slot whose history is unknown: mint.
            let read = file.read_to_string(&mut text).ok();
            let peer = read
                .and_then(|_| clean_peer(&text))
                .filter(|&peer| !owed(peer));
            let mut lease = Self {
                file,
                slot,
                peer: peer.unwrap_or(0),
                writing: false,
            };
            if peer.is_none() {
                lease.peer = crate::service::mint_peer_id();
                lease.record(CLEAN)?;
            }
            return Ok(Some(lease));
        }
        Ok(None)
    }

    pub fn peer(&self) -> u64 {
        self.peer
    }

    pub fn slot(&self) -> usize {
        self.slot
    }

    /// Mark the slot as having operations on their way to the Store. Call it
    /// before the first byte is sent; until [`Self::confirmed`] the slot will
    /// not be reused by anyone else.
    pub fn sending(&mut self) -> io::Result<()> {
        if !self.writing {
            self.record(WRITING)?;
            self.writing = true;
        }
        Ok(())
    }

    /// Everything written on this peer is durable in the Store.
    pub fn confirmed(&mut self) -> io::Result<()> {
        if self.writing {
            self.record(CLEAN)?;
            self.writing = false;
        }
        Ok(())
    }

    /// Something written on this peer may or may not have reached the Store
    /// (a failed or timed-out persist). Leave that peer behind for good and
    /// carry on with a fresh one in the same slot.
    pub fn retire(&mut self) -> io::Result<()> {
        self.peer = crate::service::mint_peer_id();
        self.writing = false;
        self.record(CLEAN)
    }

    fn record(&mut self, state: &str) -> io::Result<()> {
        let text = format!("{HEADER}\n{}\n{state}\n", self.peer);
        self.file.set_len(0)?;
        self.file.seek(SeekFrom::Start(0))?;
        self.file.write_all(text.as_bytes())?;
        self.file.sync_data()
    }
}

/// The slot's peer, only if the file says every operation on it is durable.
fn clean_peer(text: &str) -> Option<u64> {
    let mut lines = text.lines();
    if lines.next()? != HEADER {
        return None;
    }
    let peer: u64 = lines.next()?.parse().ok()?;
    (lines.next()? == CLEAN && peer != 0 && peer < u64::MAX >> 1).then_some(peer)
}

#[cfg(test)]
mod tests;
