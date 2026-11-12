// SPDX-License-Identifier: MPL-2.0

//! The Agent's membership-record signer (collaboration W2): the bridge's
//! signer family answered with this device's identity key, for exactly the
//! Profiles this device publishes a binding for.
//!
//! The bridge decides the shape of what may be signed
//! (`koru_network_bridge::wire::signer::check_input`); this module supplies
//! the two facts it asks of the Agent ([`Anchors`]):
//!
//! - **This device's identity**: the creation issuer the identity journal
//!   names, the same one creation seals are issued as.
//! - **What it publishes for a Profile, now**: the binding list the control
//!   loop last had the Store acknowledge ([`Published`]), and, at the moment
//!   of signing, that the binding still verifies against a freshly read trust
//!   view — so a Profile deleted through its hosted lifecycle stops being
//!   signed for before the next two-second pass republishes.
//!
//! [`Published`] follows the control loop: emptied when a control session
//! ends and before every snapshot the loop sends (the Store drops its list on
//! those too), narrowed to the next list **before** that list is sent, and
//! widened to it only once the Store acknowledged it. A Profile withdrawn
//! from the list is therefore refused from the moment the Agent decides to
//! withdraw it.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};

use koru_account_runtime::identity::SqliteTrustRepository;
use koru_device::collaboration::own_profile::{
    BindingRoot, OwnProfileAnchor, check_actor_current, signed_identity,
};
use koru_device::{DeviceSigningKey, TrustRepository as _};
use koru_network_bridge::wire::signer::{Anchors, Refusal, SignerHandle};
use koru_store_core::ProfileId;
use koru_store_core::collaboration::{Actor, BindingEvidenceId};
use koru_store_core::profile_units::binding::{BindingReference, DeviceIdentity};
use koru_sync_control::LocalBinding;

/// The binding this device publishes for each Profile it anchors, as the
/// Store last acknowledged it (see the module header for when it changes).
#[derive(Clone, Default)]
pub struct Published(Arc<RwLock<BTreeMap<ProfileId, PublishedBinding>>>);

#[derive(Clone, PartialEq, Eq)]
struct PublishedBinding {
    reference: Vec<u8>,
    evidence: BindingEvidenceId,
}

impl Published {
    /// Nothing is signed for: the session ended, or a snapshot is about to
    /// replace the evidence the list was judged under.
    pub(crate) fn clear(&self) {
        self.write().clear();
    }

    /// Before `next` is sent: keep only what `next` keeps unchanged, so a
    /// withdrawal takes effect before the Store hears of it.
    pub(crate) fn narrow_to(&self, next: &[LocalBinding]) {
        self.write().retain(|profile, published| {
            next.iter().any(|binding| {
                binding.profile == *profile && binding.reference == published.reference
            })
        });
    }

    /// After the Store acknowledged `next`. An entry whose reference does not
    /// decode, or names another Profile, is left out: fail closed.
    pub(crate) fn install(&self, next: &[LocalBinding]) {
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
        *self.write() = installed;
    }

    fn get(&self, profile: ProfileId) -> Option<PublishedBinding> {
        self.0
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(&profile)
            .cloned()
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, BTreeMap<ProfileId, PublishedBinding>> {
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

/// The Agent's answers to the bridge's two questions, over its own
/// connection to the identity journal.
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
