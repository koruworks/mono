// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_store_core::service::LocalReadPublication;

/// The identity of one Join, not merely its textual room/connection pair.
pub(crate) struct Subscription {
    pub(crate) room: Room,
    pub(crate) permit: Option<LocalReadPublication>,
    /// The protocol the room speaks, for the rejoin hint a stale read sends:
    /// a document room's (Loro) or a presence room's (ephemeral store).
    pub(crate) crdt: loro_protocol::protocol::CrdtType,
    /// A presence room's read taken again in place, after the governance
    /// moved and the same member still reads (see `write_frame`).
    renewed: Mutex<Option<LocalReadPublication>>,
    current: Mutex<bool>,
}

impl Subscription {
    /// Joined with a former member's own-copy permit.
    pub(crate) fn is_own_copy(&self) -> bool {
        self.permit
            .as_ref()
            .is_some_and(LocalReadPublication::is_own_copy)
    }

    /// The read every frame is published under: the original one, or the
    /// one it was renewed to.
    pub(crate) fn current_permit(&self) -> Option<LocalReadPublication> {
        self.renewed
            .lock()
            .ok()
            .and_then(|renewed| renewed.clone())
            .or_else(|| self.permit.clone())
    }

    pub(crate) fn renew(&self, permit: LocalReadPublication) {
        if let Ok(mut renewed) = self.renewed.lock() {
            *renewed = Some(permit);
        }
    }

    pub(crate) fn is_current(&self) -> bool {
        self.current.lock().map(|current| *current).unwrap_or(false)
    }
    pub(super) fn new(room: Room, permit: Option<LocalReadPublication>) -> Arc<Self> {
        Self::speaking(room, permit, loro_protocol::protocol::CrdtType::Loro)
    }

    /// A subscription to a room of another protocol (presence's).
    pub(crate) fn speaking(
        room: Room,
        permit: Option<LocalReadPublication>,
        crdt: loro_protocol::protocol::CrdtType,
    ) -> Arc<Self> {
        Arc::new(Self {
            room,
            permit,
            crdt,
            renewed: Mutex::new(None),
            current: Mutex::new(true),
        })
    }

    /// Returns true only once, also coalescing the content-free rejoin hint.
    pub(crate) fn retire(&self) -> bool {
        self.current
            .lock()
            .map(|mut current| std::mem::replace(&mut *current, false))
            .unwrap_or(false)
    }

    pub(crate) fn with_current<T>(
        &self,
        effect: impl FnOnce() -> koru_store_core::Result<T>,
    ) -> koru_store_core::Result<T> {
        let current = self
            .current
            .lock()
            .map_err(|_| koru_store_core::Error::bare(koru_store_core::Code::Forbidden))?;
        if !*current {
            return Err(koru_store_core::Error::bare(
                koru_store_core::Code::IdempotencyConflict,
            ));
        }
        effect()
    }
}

pub struct QueuedFrame {
    pub(crate) bytes: Frame,
    pub(crate) subscription: Option<Arc<Subscription>>,
}

impl QueuedFrame {
    pub(crate) fn control(bytes: Frame) -> Self {
        Self {
            bytes,
            subscription: None,
        }
    }

    pub(crate) fn subscribed(bytes: Frame, subscription: &Arc<Subscription>) -> Self {
        Self {
            bytes,
            subscription: Some(subscription.clone()),
        }
    }
}

impl std::ops::Deref for QueuedFrame {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

impl PartialEq<Vec<u8>> for QueuedFrame {
    fn eq(&self, other: &Vec<u8>) -> bool {
        &self.bytes == other
    }
}

impl std::fmt::Debug for QueuedFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueuedFrame")
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}

pub(super) struct Subscriber {
    pub(super) sender: mpsc::UnboundedSender<QueuedFrame>,
    pub(super) subscription: Arc<Subscription>,
}

impl Subscriber {
    /// Whether this subscription keeps its room live for the Store: every one
    /// but a former member's own-copy read.
    pub(super) fn is_live_interest(&self) -> bool {
        !self.subscription.is_own_copy()
    }
}

impl Drop for Subscriber {
    fn drop(&mut self) {
        self.subscription.retire();
    }
}
