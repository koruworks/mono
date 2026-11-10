// SPDX-License-Identifier: MPL-2.0

//! Internal own-Profile proof resolver over retained signed trust records.
//! The anchor is supplied by a trusted host, never learned from the Profile
//! CRDT, a foreign caller, or a self-signed disconnected trust island. No
//! production bootstrap/zero-hop/reset/restore anchor is installed here.

use crate::{DeviceDescriptorV1, DevicePublicKey, TrustView};
use koru_store_core::profile_units::binding::{BindingReference, DeviceIdentity, GrantKind};
use koru_store_core::{Code, Error, ProfileId, Result};
use std::collections::BTreeSet;

/// Trusted input, not a serializable credential. Only an authenticated host
/// context may choose this exact own-Profile anchor. A mutable Profile row is
/// insufficient. This module does not discover or enroll anchors.
#[derive(Clone, Copy, Debug)]
pub struct OwnProfileAnchor {
    pub profile: ProfileId,
    pub identity: DeviceIdentity,
}

pub fn signed_identity(descriptor: &DeviceDescriptorV1) -> DeviceIdentity {
    DeviceIdentity {
        device: *descriptor.device_id.as_uuid().as_bytes(),
        public_key: *descriptor.signing_public_key.as_bytes(),
        endpoint: *descriptor.endpoint_id.as_bytes(),
    }
}

/// Exact existing governance Actor seam. Matching ProfileId alone, another
/// device, or an invented evidence digest cannot select a historical key.
pub fn resolve_actor_history(
    anchor: &OwnProfileAnchor,
    actor: &koru_store_core::collaboration::Actor,
    reference: &BindingReference,
    view: &TrustView,
) -> Result<DevicePublicKey> {
    check_actor_reference(actor, reference)?;
    resolve_historical(anchor, reference, view)
}

pub fn check_actor_current(
    anchor: &OwnProfileAnchor,
    actor: &koru_store_core::collaboration::Actor,
    reference: &BindingReference,
    view: &TrustView,
) -> Result<()> {
    check_actor_reference(actor, reference)?;
    check_current(anchor, reference, view)
}

fn check_actor_reference(
    actor: &koru_store_core::collaboration::Actor,
    reference: &BindingReference,
) -> Result<()> {
    if actor.profile != reference.profile
        || actor.device != reference.actor.device
        || actor.binding != reference.id()?
    {
        return Err(unavailable());
    }
    Ok(())
}

/// Authenticate an exact retained path. Current revocation deliberately does
/// not invalidate signatures in already accepted history. This alone MUST NOT
/// admit fresh foreign facts (the separate ingress contract remains gated).
pub fn resolve_historical(
    anchor: &OwnProfileAnchor,
    reference: &BindingReference,
    view: &TrustView,
) -> Result<DevicePublicKey> {
    reference.encode()?;
    if anchor.profile != reference.profile || anchor.identity != reference.anchor {
        return Err(unavailable());
    }
    let mut current = reference.anchor;
    let mut visited = BTreeSet::from([current.device]);
    for edge in &reference.path {
        let mut matching = view
            .relationships
            .iter()
            .filter(|r| r.relationship_id.as_uuid().as_bytes() == &edge.relationship);
        let relationship = matching.next().ok_or_else(unavailable)?;
        if matching.next().is_some() {
            return Err(unavailable());
        }
        relationship.clone().verify().map_err(|_| unavailable())?;
        let (from, to) = if signed_identity(&relationship.inviter) == current {
            (&relationship.inviter, &relationship.joiner)
        } else if signed_identity(&relationship.joiner) == current {
            (&relationship.joiner, &relationship.inviter)
        } else {
            // Matching DeviceId with another key/endpoint incarnation is not
            // continuity; never substitute descriptor_of's current projection.
            return Err(unavailable());
        };
        verify_grant(
            view,
            reference.profile,
            edge.relationship,
            edge.forward_kind,
            edge.forward_grant,
            from,
            to,
        )?;
        verify_grant(
            view,
            reference.profile,
            edge.relationship,
            edge.reverse_kind,
            edge.reverse_grant,
            to,
            from,
        )?;
        current = signed_identity(to);
        if !visited.insert(current.device) {
            return Err(unavailable());
        }
    }
    if current != reference.actor {
        return Err(unavailable());
    }
    Ok(DevicePublicKey::from_bytes(current.public_key))
}

/// Validate current use against a host-fenced view. Callers MUST hold their
/// existing current-authorization fence through the bounded effect; a returned
/// key is not a transferable permit. A new route requires a new evidence ID.
pub fn check_current(
    anchor: &OwnProfileAnchor,
    reference: &BindingReference,
    view: &TrustView,
) -> Result<()> {
    resolve_historical(anchor, reference, view)?;
    if view.profile_is_deleted(reference.profile)
        || reference.path.iter().any(|edge| {
            view.revocations
                .iter()
                .any(|r| r.relationship_id.as_uuid().as_bytes() == &edge.relationship)
        })
    {
        return Err(unavailable());
    }
    Ok(())
}

fn verify_grant(
    view: &TrustView,
    profile: ProfileId,
    relationship: [u8; 16],
    kind: GrantKind,
    record: [u8; 16],
    from: &DeviceDescriptorV1,
    to: &DeviceDescriptorV1,
) -> Result<()> {
    match kind {
        GrantKind::Profile => {
            let mut matching = view
                .profile_grants
                .iter()
                .filter(|g| g.record_id.as_uuid().as_bytes() == &record);
            let grant = matching.next().ok_or_else(unavailable)?;
            if matching.next().is_some()
                || grant.profile_id != profile
                || grant.relationship_id.as_uuid().as_bytes() != &relationship
                || grant.issued_by != from.device_id
                || grant.grantee_device_id != to.device_id
            {
                return Err(unavailable());
            }
            grant
                .clone()
                .verify(from.signing_public_key)
                .map_err(|_| unavailable())?;
        }
        GrantKind::AllData => {
            let mut matching = view
                .grants
                .iter()
                .filter(|g| g.record_id.as_uuid().as_bytes() == &record);
            let grant = matching.next().ok_or_else(unavailable)?;
            if matching.next().is_some()
                || grant.relationship_id.as_uuid().as_bytes() != &relationship
                || grant.issued_by != from.device_id
                || grant.device_id != to.device_id
            {
                return Err(unavailable());
            }
            grant
                .clone()
                .verify(from.signing_public_key)
                .map_err(|_| unavailable())?;
        }
    }
    Ok(())
}

fn unavailable() -> Error {
    Error::new(
        Code::VersionUnavailable,
        "authenticated own-Profile binding path is unavailable",
    )
}

/// Authority freshness for local Agent/Store control, not an identity or a
/// portable proof. Stable ordering prevents a read-order change from revoking
/// a permit. Cosmetic names/builds do not cause an extra authority drain.
pub fn authority_fingerprint(view: &TrustView) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut rows = Vec::new();
    for relation in &view.relationships {
        rows.push((
            1u8,
            *relation.relationship_id.as_uuid().as_bytes(),
            relation.signing_bytes(),
        ));
    }
    for grant in &view.profile_grants {
        rows.push((
            2,
            *grant.record_id.as_uuid().as_bytes(),
            grant.signing_bytes(),
        ));
    }
    for grant in &view.grants {
        rows.push((
            3,
            *grant.record_id.as_uuid().as_bytes(),
            grant.signing_bytes(),
        ));
    }
    for revocation in &view.revocations {
        rows.push((
            4,
            *revocation.record_id.as_uuid().as_bytes(),
            revocation.signing_bytes(),
        ));
    }
    for lifecycle in view.lifecycles.values() {
        rows.push((
            5,
            *lifecycle.record_id.as_uuid().as_bytes(),
            lifecycle.signing_bytes(),
        ));
    }
    rows.sort();
    let mut hash = Sha256::new();
    hash.update(b"koru:own-profile-authority-freshness:v1\0");
    let local = signed_identity(&view.local_device);
    hash.update(local.device);
    hash.update(local.public_key);
    hash.update(local.endpoint);
    for (kind, id, bytes) in rows {
        hash.update([kind]);
        hash.update(id);
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
    }
    hash.finalize().into()
}

#[cfg(test)]
mod tests;
