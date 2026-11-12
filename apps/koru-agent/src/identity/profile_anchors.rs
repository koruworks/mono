// SPDX-License-Identifier: MPL-2.0

//! Which Profiles this device speaks for as their origin, and the binding
//! the Agent publishes to the Store for each (collaboration W1; amendment 2
//! part 3: for a peer-to-peer Profile, the device that created it is the
//! starting point).
//!
//! **What proves "this device created Profile P".** Two durable records, one
//! on each side, and both must agree:
//!
//! 1. The Agent's own signature: a Welcome issuance in the identity database
//!    (`workspace_creation_issuance`, migration 018), whose canonical request
//!    asks for the new Profile P and whose seal this device's **current**
//!    identity signed. Both ways a person creates a Profile on the desktop
//!    leave one: the Welcome screen and Manage Profiles' *New profile* both
//!    go through `create_profile_with_workspace` with a Welcome intent when
//!    the gateway runs in RequiredIssuer mode (every supervised launch).
//! 2. The Store's completion of exactly that issuance: P is live in the
//!    Store's Profile list, and its `created_at` is the seal's
//!    `created_at_ms`, which `complete_workspace_creation` writes as the new
//!    Profile's creation time and nothing else does.
//!
//! What leaves no such pair, and so is never anchored here: a Profile created
//! through the plain `POST /v1/profiles` route or in LegacyUnsealed mode
//! (standalone or iroh hosting); one provisioned from an account, or received
//! from another device by sync (no issuance on this device, and its
//! `created_at` is another device's clock); any Profile older than creation
//! custody; a Welcome issuance whose creation never completed (P absent) or
//! completed for a Profile that already existed (the Store refuses it, and an
//! existing row's `created_at` is not this seal's time); a Profile deleted or
//! removed on this device (it leaves the live list; restoring it brings the
//! binding back, because it is still this device's Profile); a Profile the
//! trust view records deleted through its hosted lifecycle
//! (`check_actor_current` refuses it); and every issuance after an identity
//! reset, which signs with a new device incarnation.
//!
//! **Not detectable, and not made worse.** A restored backup of this same
//! machine, or a full clone of it (keys, identity database and Store),
//! anchors exactly what the original did: the evidence is identical and Q7
//! accepts that a clone cannot be told from a restart. The official Store
//! backup excludes the Agent's identity database, so a Store restored on
//! another machine anchors nothing there. No state is added by this module;
//! it only reads.

use std::collections::BTreeMap;

use koru_account_runtime::identity::ProfileCreation;
use koru_device::TrustView;
use koru_device::collaboration::own_profile::{
    BindingRoot, OwnProfileAnchor, check_actor_current, signed_identity,
};
use koru_store_core::ProfileId;
use koru_store_core::collaboration::Actor;
use koru_store_core::profile_units::binding::BindingReference;
use koru_sync_control::{LocalBinding, MAX_LOCAL_BINDINGS};

/// The bindings this device publishes: one zero-edge device-chain reference
/// ("this device is the origin") per Profile it created and the Store
/// completed, each checked by the own-Profile verifier under this device as
/// the Profile's root and against the trust view. Sorted by Profile, so two
/// passes over the same evidence publish the same list and nothing drains.
///
/// At most [`MAX_LOCAL_BINDINGS`]: over it, the earliest-created Profiles are
/// kept (by seal time, then id), so a later Profile can never take authority
/// from an earlier one; how many were left out is returned for the caller to
/// say once, when it changes.
pub(crate) struct Anchored {
    pub bindings: Vec<LocalBinding>,
    /// Profiles created and completed here that the bound left out.
    pub withheld: usize,
}

pub(crate) fn local_bindings(
    view: &TrustView,
    creations: &[ProfileCreation],
    live_profiles: &[(ProfileId, i64)],
) -> Anchored {
    let identity = signed_identity(&view.local_device);
    let live: BTreeMap<ProfileId, i64> = live_profiles.iter().copied().collect();
    let mut anchored: BTreeMap<ProfileId, i64> = BTreeMap::new();
    for creation in creations {
        if creation.seal.allocation.issuer == identity
            && live.get(&creation.profile) == Some(&creation.created_at_ms)
        {
            anchored.insert(creation.profile, creation.created_at_ms);
        }
    }
    let mut verified: Vec<(i64, ProfileId, Vec<u8>)> = Vec::new();
    for (profile, created_at_ms) in anchored {
        let Ok(reference) = BindingReference::device_chain(profile, identity, identity, vec![])
        else {
            continue;
        };
        let (Ok(bytes), Ok(evidence)) = (reference.encode(), reference.id()) else {
            continue;
        };
        let actor = Actor {
            profile,
            device: identity.device,
            binding: evidence,
        };
        let root = BindingRoot::Device(OwnProfileAnchor { profile, identity });
        if check_actor_current(&root, &actor, &reference, view).is_ok() {
            verified.push((created_at_ms, profile, bytes));
        }
    }
    verified.sort();
    let withheld = verified.len().saturating_sub(MAX_LOCAL_BINDINGS);
    verified.truncate(MAX_LOCAL_BINDINGS);
    let mut bindings: Vec<LocalBinding> = verified
        .into_iter()
        .map(|(_, profile, reference)| LocalBinding { profile, reference })
        .collect();
    bindings.sort_by_key(|binding| binding.profile);
    Anchored { bindings, withheld }
}

/// Whether this pass sends the binding list: after **every** snapshot it
/// sent, because the Store drops the list on each revoking snapshot and a
/// list is only ever judged under the evidence it follows (an identical list
/// re-arms there without a second drain); otherwise only when it changed.
pub(crate) fn must_publish(
    snapshot_sent: bool,
    previous: Option<&[LocalBinding]>,
    next: &[LocalBinding],
) -> bool {
    snapshot_sent || previous != Some(next)
}

/// What the control loop says about the binding list, once per change rather
/// than on every two-second pass.
#[derive(Default)]
pub(crate) struct Reported {
    withheld: usize,
    unreadable: Option<&'static str>,
}

impl Reported {
    /// A pass that read the journal and left out `withheld` Profiles; true
    /// when it said something.
    pub(crate) fn read(&mut self, withheld: usize) -> bool {
        let recovered = self.unreadable.take().is_some();
        if recovered {
            tracing::info!("own-Profile bindings: the creation journal is readable again");
        }
        let changed = withheld != self.withheld;
        if changed {
            self.withheld = withheld;
            if withheld > 0 {
                tracing::warn!(
                    withheld,
                    published = MAX_LOCAL_BINDINGS,
                    "own-Profile bindings: more Profiles were created here than are published; \
                     the latest ones cannot act in shared workspaces"
                );
            } else {
                tracing::info!("own-Profile bindings: every Profile created here is published");
            }
        }
        recovered || changed
    }

    /// A pass that could not read the journal; true when this is news.
    pub(crate) fn unreadable(&mut self, code: &'static str) -> bool {
        self.unreadable.replace(code) != Some(code)
    }
}

#[cfg(test)]
mod tests;
