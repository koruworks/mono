// SPDX-License-Identifier: MPL-2.0

//! Worker-owned authenticated observations, with immutable UI snapshots.
//! Only the private socket worker calls admission; there is no public raw
//! observation/model injection API and no EphemeralStore stream application.
//! Terminal Admit replay is fenced by Store-owned source allocation and
//! origin-guarded FIFO publication, not an unbounded frontend tombstone map.
//! Backend no-reuse/purge/final-slot tests remain an enablement prerequisite.
use super::{DocumentPresence, PresenceScope, Refused, SourceHandle};
use koru_store_core::presence::envelope::{ServerObservation, SourceMeta};
use koru_store_core::presence::{PresenceId, PresenceV1};
use std::{collections::HashMap, sync::Arc, time::Instant};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PeerKey([u8; 32]);
impl PeerKey {
    pub fn bytes(self) -> [u8; 32] {
        self.0
    }
    fn new(owner: PresenceId, subscription: PresenceId) -> Self {
        let mut bytes = [0; 32];
        bytes[..16].copy_from_slice(owner.as_bytes());
        bytes[16..].copy_from_slice(subscription.as_bytes());
        Self(bytes)
    }
}

#[derive(Clone)]
pub struct PeerView {
    key: PeerKey,
    metadata: Arc<SourceMeta>,
    state: Arc<PresenceV1>,
}
impl PeerView {
    pub fn key(&self) -> PeerKey {
        self.key
    }
    pub fn metadata(&self) -> &SourceMeta {
        &self.metadata
    }
    pub fn state(&self) -> &PresenceV1 {
        &self.state
    }
}

pub struct DocumentSnapshot {
    scope: PresenceScope,
    peers: Vec<PeerView>,
}
impl DocumentSnapshot {
    pub fn scope(&self) -> PresenceScope {
        self.scope
    }
    pub fn peers(&self) -> &[PeerView] {
        &self.peers
    }
    pub(super) fn empty(scope: PresenceScope) -> Arc<Self> {
        Arc::new(Self {
            scope,
            peers: vec![],
        })
    }
    /// Host-test fixture only; see `crate::testing::presence_snapshot`.
    #[allow(clippy::type_complexity)]
    #[cfg(feature = "test-support")]
    pub(crate) fn fixture(
        scope: PresenceScope,
        peers: Vec<(PresenceId, PresenceId, Arc<SourceMeta>, Arc<PresenceV1>)>,
    ) -> Arc<Self> {
        let mut peers: Vec<_> = peers
            .into_iter()
            .map(|(owner, subscription, metadata, state)| PeerView {
                key: PeerKey::new(owner, subscription),
                metadata,
                state,
            })
            .collect();
        peers.sort_unstable_by_key(|peer| peer.key.0);
        Arc::new(Self { scope, peers })
    }
}

struct Peer {
    handle: SourceHandle,
    metadata: Arc<SourceMeta>,
    state: Option<Arc<PresenceV1>>,
}

pub(super) struct ReceivedDocument {
    scope: PresenceScope,
    model: DocumentPresence,
    peers: HashMap<PeerKey, Peer>,
    deadline: Option<Instant>,
}
impl ReceivedDocument {
    pub(super) fn new(scope: PresenceScope) -> Self {
        Self {
            scope,
            model: DocumentPresence::new(scope),
            peers: HashMap::new(),
            deadline: None,
        }
    }
    pub(super) fn apply(
        &mut self,
        observation: ServerObservation,
        now: Instant,
    ) -> Result<bool, Refused> {
        let changed = match observation {
            ServerObservation::Admitted {
                owner,
                subscription,
                metadata,
            } => {
                if metadata.workspace.as_uuid() != self.scope.workspace
                    || metadata.document.as_uuid() != self.scope.document
                {
                    return Err(Refused::Scope);
                }
                let key = PeerKey::new(owner, subscription);
                if self.peers.contains_key(&key) {
                    return Err(Refused::Stale);
                }
                let handle = self.model.admit(self.scope, owner, subscription, now)?;
                self.peers.insert(
                    key,
                    Peer {
                        handle,
                        metadata: Arc::new(metadata),
                        state: Some(Arc::new(PresenceV1::OnlineOnly)),
                    },
                );
                true
            }
            ServerObservation::Update {
                owner,
                subscription,
                sequence,
                privacy,
                state,
            } => {
                let Some(peer) = self.peers.get_mut(&PeerKey::new(owner, subscription)) else {
                    return Ok(false);
                };
                match self
                    .model
                    .update(peer.handle, sequence, privacy, &state, now)
                {
                    Ok(()) => {}
                    Err(Refused::Stale | Refused::UnknownSource) => return Ok(false),
                    Err(error) => return Err(error),
                }
                let changed = peer.state.as_deref() != Some(&state);
                if changed {
                    peer.state = Some(Arc::new(state));
                }
                changed
            }
            ServerObservation::Clear {
                owner,
                subscription,
                sequence,
                privacy,
            } => {
                let Some(peer) = self.peers.get_mut(&PeerKey::new(owner, subscription)) else {
                    return Ok(false);
                };
                match self.model.clear(peer.handle, sequence, privacy, now) {
                    Ok(()) => {}
                    Err(Refused::Stale | Refused::UnknownSource) => return Ok(false),
                    Err(error) => return Err(error),
                }
                let changed = peer.state.as_deref() != Some(&PresenceV1::OnlineOnly);
                if changed {
                    peer.state = Some(Arc::new(PresenceV1::OnlineOnly));
                }
                changed
            }
            ServerObservation::Retired {
                owner,
                subscription,
            } => {
                let key = PeerKey::new(owner, subscription);
                let Some(peer) = self.peers.get(&key) else {
                    return Ok(false);
                };
                self.model.retire(peer.handle)?;
                self.peers.remove(&key);
                true
            }
        };
        self.deadline = self.model.next_deadline();
        Ok(changed)
    }
    pub(super) fn maintain(&mut self, now: Instant) -> bool {
        if self.deadline.is_none_or(|deadline| now < deadline) {
            return false;
        }
        let changed = self.model.maintain(now);
        if changed {
            for peer in self.peers.values_mut() {
                if !self.model.is_visible(peer.handle, now) {
                    peer.state = None;
                }
            }
        }
        self.deadline = self.model.next_deadline();
        changed
    }
    pub(super) fn deadline(&self) -> Option<Instant> {
        self.deadline
    }
    pub(super) fn snapshot(&self) -> Arc<DocumentSnapshot> {
        let mut peers: Vec<_> = self
            .peers
            .iter()
            .filter_map(|(key, peer)| {
                Some(PeerView {
                    key: *key,
                    metadata: peer.metadata.clone(),
                    state: peer.state.clone()?,
                })
            })
            .collect();
        peers.sort_unstable_by_key(|peer| peer.key.0);
        Arc::new(DocumentSnapshot {
            scope: self.scope,
            peers,
        })
    }
}
