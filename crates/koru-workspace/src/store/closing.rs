// SPDX-License-Identifier: MPL-2.0

//! Ownership after a tab or workspace stops displaying a replica. Keep only
//! its cheap Loro handle/frontier and session until its exact pending work is
//! retained; no inactive document indexes or UI tree are needed.

use super::{StoreSession, Synced};

struct Frozen {
    source: (loro::LoroDoc, loro::Frontiers),
    version: loro::VersionVector,
    peer: u64,
}

impl Synced for Frozen {
    fn version(&self) -> loro::VersionVector {
        self.version.clone()
    }
    fn peer_id(&self) -> u64 {
        self.peer
    }
    fn pending_source(&self) -> (loro::LoroDoc, loro::Frontiers) {
        self.source.clone()
    }
    fn export_all_updates(&self) -> Result<Vec<u8>, String> {
        Err("closed replicas export only on their preservation worker".into())
    }
    fn export_updates_since(&self, _from: &loro::VersionVector) -> Result<Vec<u8>, String> {
        self.export_all_updates()
    }
    fn import_frames(&mut self, _frames: &[Vec<u8>]) -> Result<(), String> {
        Err("closed replicas do not import".into())
    }
}

pub(crate) struct Closing {
    session: StoreSession,
    frozen: Frozen,
    pub manifest: bool,
}

impl Closing {
    pub fn document(&self) -> koru_store_core::DocumentId {
        self.session.document()
    }
    pub fn retain<T: Synced + ?Sized>(mut session: StoreSession, doc: &T) -> Option<Self> {
        session.leave();
        if session.pending.is_none() || !session.owes(doc) || session.buffered_covers(doc) {
            return None;
        }
        let source = doc.pending_source();
        let frozen = Frozen {
            source,
            version: doc.version(),
            peer: doc.peer_id(),
        };
        session.buffer_now(&frozen);
        let manifest = session.room == super::manifest_room(session.workspace);
        Some(Self {
            session,
            frozen,
            manifest,
        })
    }

    /// A completed owner can retire; immutable files remain owned by their
    /// records. Failures leave this source and its accounting alive.
    pub fn poll(&mut self) -> bool {
        self.session.buffer_now(&self.frozen);
        self.session.buffered_covers(&self.frozen)
    }

    pub fn preserving(&self) -> bool {
        self.session.is_preserving()
    }
    pub fn failure(&self) -> Option<&str> {
        self.session.buffer_failure()
    }
    pub fn next_due(&self) -> Option<std::time::Instant> {
        self.session.next_pending_due()
    }
    pub fn set_waker(&self, waker: super::link::Waker) {
        self.session.set_waker(waker);
    }
}
