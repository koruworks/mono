// SPDX-License-Identifier: MPL-2.0

//! Receiver-local transient state. Only the authenticated carrier adapter may
//! install a source; updates cannot manufacture an admission or identity.
use koru_store_core::presence::PresenceId as Uuid;
pub use koru_store_core::presence::envelope::SourceMeta;
pub use koru_store_core::presence::{
    FollowTarget, MAX_BLOCKS, MAX_SESSIONS_PER_DOCUMENT, Navigator, Pointer, Presence, PresenceV1,
    SurfaceViewport, TaskBucket, TaskCaret, View,
};
use loro::awareness::EphemeralStore;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

mod capture;
#[cfg(test)]
mod tests;
pub use capture::{LocalSelection, MAX_OBJECTS, ViewDisposition};
mod received;
pub use received::{DocumentSnapshot, PeerKey, PeerView};
mod window;
pub use window::{CanvasCamera, OwnerWitness, PointerAt, ViewAnchor, ViewPlace, WindowPresence};
pub mod follow;

const LIFETIME: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PresenceScope {
    pub workspace: Uuid,
    pub document: Uuid,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceHandle {
    model: Uuid,
    slot: usize,
    generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    Scope,
    Capacity,
    UnknownSource,
    Stale,
    InvalidPayload,
    Exhausted,
}

struct Admission {
    owner: Uuid,
    subscription: Uuid,
    sequence: u64,
    privacy: u64,
    deadline: Instant,
    visible: bool,
}
struct Slot {
    generation: u64,
    admission: Option<Admission>,
    key: String,
}

pub struct DocumentPresence {
    identity: Uuid,
    scope: PresenceScope,
    slots: Vec<Slot>,
    state: EphemeralStore,
}

impl DocumentPresence {
    pub(crate) fn new(scope: PresenceScope) -> Self {
        Self {
            identity: Uuid::new_v4(),
            scope,
            slots: (0..MAX_SESSIONS_PER_DOCUMENT)
                .map(|index| Slot {
                    generation: 0,
                    admission: None,
                    key: format!("presence/{index}"),
                })
                .collect(),
            // Wall timestamps are not liveness authority. Explicit monotonic
            // expiry below bounds live state; fixed keys bound tombstones.
            state: EphemeralStore::new(i64::MAX),
        }
    }

    pub(crate) fn admit(
        &mut self,
        scope: PresenceScope,
        owner: Uuid,
        subscription: Uuid,
        now: Instant,
    ) -> Result<SourceHandle, Refused> {
        if scope != self.scope
            || scope.workspace.is_nil()
            || scope.document.is_nil()
            || owner.is_nil()
            || subscription.is_nil()
        {
            return Err(Refused::Scope);
        }
        if self.slots.iter().any(|slot| {
            slot.admission
                .as_ref()
                .is_some_and(|a| a.owner == owner && a.subscription == subscription)
        }) {
            return Err(Refused::Stale);
        }
        let (index, slot) = self
            .slots
            .iter_mut()
            .enumerate()
            .find(|(_, slot)| slot.admission.is_none() && slot.generation != u64::MAX)
            .ok_or(Refused::Capacity)?;
        slot.generation += 1;
        slot.admission = Some(Admission {
            owner,
            subscription,
            sequence: 0,
            privacy: 0,
            deadline: now + LIFETIME,
            visible: true,
        });
        self.state.set(&slot.key, vec![1u8, 0]);
        Ok(SourceHandle {
            model: self.identity,
            slot: index,
            generation: slot.generation,
        })
    }

    pub(crate) fn update(
        &mut self,
        source: SourceHandle,
        sequence: u64,
        privacy: u64,
        value: &Presence,
        now: Instant,
    ) -> Result<(), Refused> {
        let bytes = value.encode().map_err(|_| Refused::InvalidPayload)?;
        let slot = self.slot_mut(source)?;
        let admission = slot.admission.as_mut().ok_or(Refused::UnknownSource)?;
        if sequence <= admission.sequence || privacy != admission.privacy {
            return Err(Refused::Stale);
        }
        admission.sequence = sequence;
        admission.deadline = now + LIFETIME;
        admission.visible = true;
        let key = slot.key.clone();
        self.state.set(&key, bytes);
        Ok(())
    }

    pub(crate) fn clear(
        &mut self,
        source: SourceHandle,
        sequence: u64,
        privacy: u64,
        now: Instant,
    ) -> Result<(), Refused> {
        let slot = self.slot_mut(source)?;
        let admission = slot.admission.as_mut().ok_or(Refused::UnknownSource)?;
        if sequence <= admission.sequence || privacy <= admission.privacy {
            return Err(Refused::Stale);
        }
        admission.sequence = sequence;
        admission.privacy = privacy;
        admission.deadline = now + LIFETIME;
        admission.visible = true;
        let key = slot.key.clone();
        self.state.set(&key, vec![1u8, 0]);
        Ok(())
    }

    /// Trusted terminal owner event, not a sender operation/counter exception.
    pub(crate) fn retire(&mut self, source: SourceHandle) -> Result<(), Refused> {
        let slot = self.slot_mut(source)?;
        slot.admission.take().ok_or(Refused::UnknownSource)?;
        let key = slot.key.clone();
        self.state.delete(&key);
        Ok(())
    }

    pub(crate) fn retire_owner(&mut self, owner: Uuid) {
        for slot in &mut self.slots {
            if slot.admission.as_ref().is_some_and(|a| a.owner == owner) {
                slot.admission = None;
                self.state.delete(&slot.key);
            }
        }
    }

    pub(crate) fn maintain(&mut self, now: Instant) -> bool {
        let mut changed = false;
        for slot in &mut self.slots {
            if let Some(admission) = &mut slot.admission {
                if admission.visible && now >= admission.deadline {
                    admission.visible = false;
                    self.state.delete(&slot.key);
                    changed = true;
                }
            }
        }
        self.state.remove_outdated();
        changed
    }

    pub fn get(&self, source: SourceHandle, now: Instant) -> Option<Presence> {
        if !self.is_visible(source, now) {
            return None;
        }
        let slot = self.slots.get(source.slot)?;
        let bytes: Arc<Vec<u8>> = self.state.get(&slot.key)?.try_into().ok()?;
        Presence::decode(&bytes).ok()
    }

    fn is_visible(&self, source: SourceHandle, now: Instant) -> bool {
        source.model == self.identity
            && self.slots.get(source.slot).is_some_and(|slot| {
                slot.generation == source.generation
                    && slot
                        .admission
                        .as_ref()
                        .is_some_and(|a| a.visible && now < a.deadline)
            })
    }
    fn next_deadline(&self) -> Option<Instant> {
        self.slots
            .iter()
            .filter_map(|slot| slot.admission.as_ref())
            .filter(|admission| admission.visible)
            .map(|admission| admission.deadline)
            .min()
    }

    fn slot_mut(&mut self, source: SourceHandle) -> Result<&mut Slot, Refused> {
        if source.model != self.identity {
            return Err(Refused::UnknownSource);
        }
        let slot = self
            .slots
            .get_mut(source.slot)
            .ok_or(Refused::UnknownSource)?;
        if slot.generation != source.generation || slot.admission.is_none() {
            return Err(Refused::UnknownSource);
        }
        Ok(slot)
    }
}
