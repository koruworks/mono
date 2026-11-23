// SPDX-License-Identifier: MPL-2.0

//! The one claim that needs no trust view: a zero-edge device chain, "this
//! device is the Profile's origin".
//!
//! It crosses no signed record, so it holds exactly when the trusted origin
//! for the Profile is the reference's anchor — the whole identity: device id,
//! signing key and endpoint — and the anchor is the actor. The codec already
//! refuses a zero-edge reference whose anchor is not its actor; this repeats
//! it as defence in depth.
//!
//! **One implementation for both of its callers.** `koru-device`'s
//! own-Profile resolver checks a reference against the origin the host
//! trusts; governance format 3 checks a membership pin against the origin the
//! pinned reference names itself, which is what pinning that reference means.
//! Whether an origin is still current is the host's decision (it supplies or
//! stops supplying the anchor); this checks only the claim.

use crate::ProfileId;
use crate::binding::{BindingBasis, BindingReference, DeviceIdentity};

/// Trusted input, not a serializable credential. Only an authenticated host
/// context may choose this exact own-Profile anchor (the Profile's origin
/// device). A mutable Profile row is insufficient. This module does not
/// discover or enroll anchors.
#[derive(Clone, Copy, Debug)]
pub struct OwnProfileAnchor {
    pub profile: ProfileId,
    pub identity: DeviceIdentity,
}

impl OwnProfileAnchor {
    /// The anchor a reference names for itself: its own Profile and actor.
    /// Checking a reference under it asks only whether the reference is a
    /// zero-edge origin claim, which is what a governance pin trusts.
    pub fn named_by(reference: &BindingReference) -> Self {
        Self {
            profile: reference.profile(),
            identity: reference.actor(),
        }
    }
}

/// Why a reference is not the trusted origin's own claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OriginError {
    /// An account-vouched reference: not a device chain at all.
    AccountVouched,
    /// A device chain with edges: the device is linked from the origin, not
    /// the origin, and the records the chain names are not here.
    LinkedDevice,
    /// The chain's anchor is not the trusted origin of this Profile.
    Anchor,
    /// The anchor is not the actor. The codec refuses such a reference; this
    /// is the repeated check.
    NotActor,
}

/// Check `reference` as the trusted origin's own zero-edge claim, in this
/// order: a device chain, with no edges, anchored at exactly `trusted`, whose
/// anchor is its actor. Returns that origin.
pub fn verify_origin(
    trusted: &OwnProfileAnchor,
    reference: &BindingReference,
) -> Result<DeviceIdentity, OriginError> {
    let BindingBasis::DeviceChain { anchor, path } = reference.basis() else {
        return Err(OriginError::AccountVouched);
    };
    if !path.is_empty() {
        return Err(OriginError::LinkedDevice);
    }
    if trusted.profile != reference.profile() || trusted.identity != *anchor {
        return Err(OriginError::Anchor);
    }
    if *anchor != reference.actor() {
        return Err(OriginError::NotActor);
    }
    Ok(*anchor)
}

#[cfg(test)]
mod tests;
