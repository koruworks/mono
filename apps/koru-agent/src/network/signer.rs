// SPDX-License-Identifier: MPL-2.0

//! The Agent's membership-record signer (collaboration W2): the bridge's
//! signer family answered with this device's identity key, for exactly the
//! Profiles this device publishes a binding for.
//!
//! The bridge decides the shape of what may be signed
//! (`koru_network_bridge::wire::signer::check_input`); this module supplies
//! the facts it asks of the Agent ([`Anchors`]):
//!
//! - **This device's identity**: the creation issuer the identity journal
//!   names, the same one creation seals are issued as.
//! - **What it publishes for a Profile, now**: the binding list the control
//!   loop last had the Store acknowledge ([`Published`]), and that the binding
//!   still verifies against a freshly read trust view — so a Profile deleted
//!   through its hosted lifecycle stops being signed for before the next
//!   two-second pass republishes.
//! - **Which workspaces this device sealed**: a genesis is signed only for a
//!   workspace whose creation seal this identity issued and the journal
//!   retains (`SqliteTrustRepository::issued_workspace_seal`). A workspace
//!   created before creation custody existed, in an unsealed mode, on another
//!   device, or under an identity since reset has none, and is refused — the
//!   same workspaces the Store's own activation check refuses.
//!
//! **Withdrawal is immediate.** [`Published`] follows the control loop:
//! emptied when a control session begins and ends and before every snapshot
//! the loop sends (the Store drops its list on those too), narrowed to the
//! next list **before** that list is sent, and widened to it only once the
//! Store acknowledged it. The signature itself is made under the set's read
//! guard after checking the entry again ([`Anchors::while_published`]), and
//! every change takes the write side, so once `clear` or `narrow_to` has
//! returned, no signature for what it removed can follow. The slow trust-view
//! read happens before the guard, never under it.
//!
//! **Who acknowledges.** "The Store" in this module is the gateway process
//! the control link reaches. Since identity-access P3.3 what installs the
//! list there, before the acknowledgement is written, is auth's identity
//! state (`koru_auth_server::identity::Identity`); the Store reads it through
//! an adapter. The rules on this side are unchanged.
//!
//! **A list belongs to the Link it was applied for.** A gateway registering a
//! new bridge Link is a new Store: [`Published::link_registered`] empties the
//! set and starts a new generation, and a control session can install a list
//! only in the generation it began in, so a list the previous session had
//! acknowledged is never served to the new Link, and a late acknowledgement
//! from the old session installs nothing.
//!
//! **A session that began before its Link can never install, so it says so.**
//! [`Published::install`] answers whether it installed. A control session
//! begins its generation only once it has joined the Store it talks to (after
//! the gateway is serving, which is after that Store's Link registered), but a
//! gateway restarting between the two can still register a Link after the
//! session began. Every list that session has acknowledged is then refused
//! here for the rest of its life — the signer would answer `NotAnchored` for
//! ever while the Store says the Profile is bound — so the control loop ends
//! such a session and the next one begins in the current generation. The
//! guard itself is unchanged: nothing acknowledged before the newest Link is
//! ever served to it.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};

use koru_account_runtime::identity::SqliteTrustRepository;
use koru_device::collaboration::own_profile::{
    BindingRoot, OwnProfileAnchor, check_actor_current, signed_identity,
};
use koru_device::{DeviceSigningKey, TrustRepository as _};
use koru_network_bridge::wire::signer::{Anchors, Refusal, SignerHandle};
use koru_store_core::collaboration::{Actor, BindingEvidenceId};
use koru_store_core::profile_units::binding::{BindingReference, DeviceIdentity};
use koru_store_core::{ProfileId, WorkspaceId};
use koru_sync_control::LocalBinding;

/// The binding this device publishes for each Profile it anchors, as the
/// Store last acknowledged it (see the module header for when it changes).
#[derive(Clone, Default)]
pub struct Published(Arc<RwLock<State>>);

#[derive(Default)]
struct State {
    /// Bumped by every new bridge Link; a session installs only in its own.
    generation: u64,
    bindings: BTreeMap<ProfileId, PublishedBinding>,
}

#[derive(Clone, PartialEq, Eq)]
struct PublishedBinding {
    reference: Vec<u8>,
    evidence: BindingEvidenceId,
}

/// The generation a control session began in: its acknowledged lists install
/// only while no new Link has registered since.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Session(u64);

impl Published {
    /// A control session begins: nothing is signed for until its first list
    /// is acknowledged.
    pub(crate) fn begin_session(&self) -> Session {
        let mut state = self.write();
        state.bindings.clear();
        Session(state.generation)
    }

    /// A gateway registered a new bridge Link: a new Store, which has
    /// acknowledged nothing yet.
    pub(crate) fn link_registered(&self) {
        let mut state = self.write();
        state.generation = state.generation.wrapping_add(1);
        state.bindings.clear();
    }

    /// Nothing is signed for: the session ended, or a snapshot is about to
    /// replace the evidence the list was judged under.
    pub(crate) fn clear(&self) {
        self.write().bindings.clear();
    }

    /// Before `next` is sent: keep only what `next` keeps unchanged, so a
    /// withdrawal takes effect before the Store hears of it.
    pub(crate) fn narrow_to(&self, next: &[LocalBinding]) {
        self.write().bindings.retain(|profile, published| {
            next.iter().any(|binding| {
                binding.profile == *profile && binding.reference == published.reference
            })
        });
    }

    /// After the Store acknowledged `next` in `session`. Nothing changes if a
    /// new Link registered since the session began, and then the answer is
    /// `false`: that session can never install again (see the module header).
    /// An entry whose reference does not decode, or names another Profile, is
    /// left out: fail closed.
    #[must_use = "a session whose Link was replaced can never install; end it"]
    pub(crate) fn install(&self, session: Session, next: &[LocalBinding]) -> bool {
        let installed = next
            .iter()
            .filter_map(|binding| {
                let reference = BindingReference::decode(&binding.reference).ok()?;
                (reference.profile() == binding.profile).then_some(())?;
                Some((
                    binding.profile,
                    PublishedBinding {
                        reference: binding.reference.clone(),
                        evidence: reference.id().ok()?,
                    },
                ))
            })
            .collect();
        let mut state = self.write();
        if state.generation != session.0 {
            return false;
        }
        state.bindings = installed;
        true
    }

    fn get(&self, profile: ProfileId) -> Option<PublishedBinding> {
        self.read().bindings.get(&profile).cloned()
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, State> {
        self.0.read().unwrap_or_else(|error| error.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, State> {
        self.0.write().unwrap_or_else(|error| error.into_inner())
    }
}

/// Empties [`Published`] when a control session's loop returns, however it
/// returns.
pub(crate) struct ClearOnExit(pub(crate) Published);

impl Drop for ClearOnExit {
    fn drop(&mut self) {
        self.0.clear();
    }
}

/// The Agent's answers to the bridge's questions, over its own connection to
/// the identity journal.
pub(crate) struct AgentAnchors {
    repository: Mutex<SqliteTrustRepository>,
    published: Published,
}

impl AgentAnchors {
    pub(crate) fn new(repository: SqliteTrustRepository, published: Published) -> Self {
        Self {
            repository: Mutex::new(repository),
            published,
        }
    }
}

impl Anchors for AgentAnchors {
    fn identity(&self) -> Result<DeviceIdentity, Refusal> {
        self.repository
            .lock()
            .map_err(|_| Refusal::Unavailable)?
            .creation_issuer()
            .map_err(|_| Refusal::Unavailable)
    }

    fn published(&self, profile: ProfileId) -> Result<Option<BindingEvidenceId>, Refusal> {
        let Some(published) = self.published.get(profile) else {
            return Ok(None);
        };
        let Ok(reference) = BindingReference::decode(&published.reference) else {
            return Ok(None);
        };
        let view = self
            .repository
            .lock()
            .map_err(|_| Refusal::Unavailable)?
            .trust_view()
            .map_err(|_| Refusal::Unavailable)?;
        let identity = signed_identity(&view.local_device);
        let actor = Actor {
            profile,
            device: identity.device,
            binding: published.evidence,
        };
        let root = BindingRoot::Device(OwnProfileAnchor { profile, identity });
        Ok(check_actor_current(&root, &actor, &reference, &view)
            .is_ok()
            .then_some(published.evidence))
    }

    fn sealed(&self, workspace: WorkspaceId) -> Result<bool, Refusal> {
        Ok(self
            .repository
            .lock()
            .map_err(|_| Refusal::Unavailable)?
            .issued_workspace_seal(workspace)
            .map_err(|_| Refusal::Unavailable)?
            .is_some())
    }

    fn while_published(
        &self,
        profile: ProfileId,
        evidence: BindingEvidenceId,
        sign: &mut dyn FnMut() -> [u8; 64],
    ) -> Result<[u8; 64], Refusal> {
        let state = self.published.read();
        match state.bindings.get(&profile) {
            Some(published) if published.evidence == evidence => Ok(sign()),
            _ => Err(Refusal::NotAnchored),
        }
    }
}

/// The signer a real Agent opens at startup: its own connection to the
/// identity journal under `paths`, the loaded device key, and the binding
/// list the control loop maintains.
pub(crate) fn open(
    paths: &crate::Paths,
    key: DeviceSigningKey,
    published: Published,
) -> Result<Arc<SignerHandle>, String> {
    let repository =
        SqliteTrustRepository::open(&paths.identity_db()).map_err(|error| error.to_string())?;
    Ok(Arc::new(SignerHandle::new(
        Arc::new(AgentAnchors::new(repository, published)),
        Arc::new(key),
    )))
}

#[cfg(test)]
mod tests;
