// SPDX-License-Identifier: MPL-2.0

//! Internal own-Profile proof resolver over binding references of both kinds
//! (`koru_store_core::profile_units::binding`): a device chain from the
//! Profile's origin device, checked against retained signed trust records, or
//! the Koru account's signed statement for the device, checked against the
//! build's service keys.
//!
//! Both trust roots are supplied by a trusted host, never learned from the
//! Profile CRDT, a foreign caller, or a self-signed disconnected trust island.
//! No production anchor, reset or restore rule is installed here, and no
//! production caller exists yet.
//!
//! **Verifying either kind authorizes nothing about which kind a Profile
//! uses.** A host that holds both roots accepts both kinds; refusing a proof of
//! the kind a membership did not pin is the caller's rule, which is why every
//! answer says which kind verified ([`BindingAnchor`]).

use std::collections::BTreeSet;
use std::fmt;

use crate::vouch::{VouchError, VouchKeys, VouchedDevice, verify_vouch};
use crate::{DeviceDescriptorV1, DevicePublicKey, TrustView};
use koru_store_core::collaboration::{Actor, BindingEvidenceId};
use koru_store_core::profile_units::binding::{
    BindingBasis, BindingCodecError, BindingReference, DeviceIdentity, EdgeReference, GrantKind,
};
use koru_store_core::profile_units::vouch::{DeviceVouchId, DeviceVouchV1};
use koru_store_core::{Code, Error, ProfileId};

/// Trusted input, not a serializable credential. Only an authenticated host
/// context may choose this exact own-Profile anchor (the Profile's origin
/// device). A mutable Profile row is insufficient. This module does not
/// discover or enroll anchors.
#[derive(Clone, Copy, Debug)]
pub struct OwnProfileAnchor {
    pub profile: ProfileId,
    pub identity: DeviceIdentity,
}

/// The trust roots a host hands in, one per kind. A missing root refuses every
/// reference of its kind; neither root is ever consulted for the other kind.
#[derive(Clone, Copy, Debug)]
pub struct BindingRoots<'a> {
    /// The origin device the host trusts for this Profile. `None` refuses
    /// every device-chain reference with [`BindingError::NoAnchor`].
    pub anchor: Option<OwnProfileAnchor>,
    /// The build's service keys. Unconfigured refuses every account-vouched
    /// reference with `BindingError::Vouch(VouchError::NoServiceKey)`.
    pub vouch_keys: &'a VouchKeys,
}

/// Which kind verified, and on what it rests. A membership pins this.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingAnchor {
    /// Device-anchored: linked from, or equal to, this origin device.
    Device { origin: DeviceIdentity },
    /// Account-anchored: the account's statement, signed by this service key.
    Account {
        statement: DeviceVouchId,
        signer: [u8; 32],
    },
}

/// A binding reference that verified. Only this module makes one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VerifiedBinding {
    profile: ProfileId,
    actor: DeviceIdentity,
    evidence: BindingEvidenceId,
    anchor: BindingAnchor,
}

impl VerifiedBinding {
    pub fn profile(&self) -> ProfileId {
        self.profile
    }
    pub fn actor(&self) -> DeviceIdentity {
        self.actor
    }
    /// The actor's signing key, for checking the actor's signatures.
    pub fn public_key(&self) -> DevicePublicKey {
        DevicePublicKey::from_bytes(self.actor.public_key)
    }
    /// The verified reference's evidence id.
    pub fn evidence(&self) -> BindingEvidenceId {
        self.evidence
    }
    pub fn anchor(&self) -> BindingAnchor {
        self.anchor
    }
}

/// Why a binding reference did not verify.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingError {
    /// The reference is not one the codec can encode.
    Codec(BindingCodecError),
    /// The governance actor names another Profile, device or evidence id.
    Actor,
    /// A device-chain reference, and the host trusts no origin device here.
    NoAnchor,
    /// A device-chain reference whose anchor is not the trusted origin device
    /// of this Profile.
    Anchor,
    /// The chain does not authenticate from the anchor to the actor, including
    /// a zero-edge chain whose actor is not the origin device.
    Path,
    /// Verified, but no longer current: the Profile is deleted on this device,
    /// or an edge of the chain is revoked.
    NotCurrent,
    /// The account's statement was refused (`NoServiceKey`, `UnknownKey`,
    /// `DistrustedKey`, `Signature`, `Malformed`).
    Vouch(VouchError),
    /// The statement verified but names another Profile or device than the
    /// binding.
    StatementMismatch,
}

impl fmt::Display for BindingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Codec(error) => write!(f, "own-Profile binding: {error}"),
            Self::Actor => f.write_str("the actor does not match the own-Profile binding"),
            Self::NoAnchor => f.write_str("no trusted origin device for this Profile"),
            Self::Anchor => f.write_str("the binding's origin device is not the trusted one"),
            Self::Path => f.write_str("authenticated own-Profile binding path is unavailable"),
            Self::NotCurrent => f.write_str("the own-Profile binding is no longer current"),
            Self::Vouch(error) => write!(f, "own-Profile binding: {error}"),
            Self::StatementMismatch => {
                f.write_str("the device vouch names another Profile or device")
            }
        }
    }
}

impl std::error::Error for BindingError {}

impl From<BindingCodecError> for BindingError {
    fn from(error: BindingCodecError) -> Self {
        Self::Codec(error)
    }
}

impl From<VouchError> for BindingError {
    fn from(error: VouchError) -> Self {
        Self::Vouch(error)
    }
}

/// Every refusal is, to a Store caller, evidence that is unavailable; the
/// detail keeps which one.
impl From<BindingError> for Error {
    fn from(error: BindingError) -> Self {
        Error::new(Code::VersionUnavailable, error.to_string())
    }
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
    roots: &BindingRoots<'_>,
    actor: &Actor,
    reference: &BindingReference,
    view: &TrustView,
) -> Result<VerifiedBinding, BindingError> {
    check_actor_reference(actor, reference)?;
    verify_historical(roots, reference, view)
}

pub fn check_actor_current(
    roots: &BindingRoots<'_>,
    actor: &Actor,
    reference: &BindingReference,
    view: &TrustView,
) -> Result<VerifiedBinding, BindingError> {
    check_actor_reference(actor, reference)?;
    verify_current(roots, reference, view)
}

fn check_actor_reference(actor: &Actor, reference: &BindingReference) -> Result<(), BindingError> {
    if actor.profile != reference.profile
        || actor.device != reference.actor.device
        || actor.binding != reference.id()?
    {
        return Err(BindingError::Actor);
    }
    Ok(())
}

/// Verify a reference of either kind as history. Current revocation
/// deliberately does not invalidate signatures in already accepted history.
/// This alone MUST NOT admit fresh foreign facts (the separate ingress
/// contract remains gated).
///
/// - **Device chain:** the reference's anchor must be the host's trusted
///   origin device for this Profile, and every edge must authenticate from it
///   to the actor. With zero edges that means the actor's device identity
///   (device id, signing key, endpoint) is the origin device's.
/// - **Account-vouched:** [`verify_vouch`] must accept the embedded statement
///   under the host's keys, and the statement must name this binding's Profile
///   and exactly the actor's device identity. **Withdrawals are not consulted
///   here**: a later piece draws a withdrawn statement's removal line from the
///   governance fact that records the withdrawal, never from this check.
pub fn verify_historical(
    roots: &BindingRoots<'_>,
    reference: &BindingReference,
    view: &TrustView,
) -> Result<VerifiedBinding, BindingError> {
    let evidence = reference.id()?;
    let anchor = match &reference.basis {
        BindingBasis::DeviceChain { anchor, path } => {
            let trusted = roots.anchor.ok_or(BindingError::NoAnchor)?;
            resolve_chain(&trusted, reference, *anchor, path, view)?;
            BindingAnchor::Device { origin: *anchor }
        }
        BindingBasis::AccountVouched { statement } => {
            verify_statement(roots.vouch_keys, reference, statement)?
        }
    };
    Ok(VerifiedBinding {
        profile: reference.profile,
        actor: reference.actor,
        evidence,
        anchor,
    })
}

/// Validate current use against a host-fenced view. Callers MUST hold their
/// existing current-authorization fence through the bounded effect; a returned
/// value is not a transferable permit. A new route requires a new evidence ID.
///
/// Either kind stops being current when the view records the Profile deleted;
/// a device chain also stops when any of its edges is revoked. An
/// account-vouched reference has no further current check here (see
/// [`verify_historical`] on withdrawals).
pub fn verify_current(
    roots: &BindingRoots<'_>,
    reference: &BindingReference,
    view: &TrustView,
) -> Result<VerifiedBinding, BindingError> {
    let verified = verify_historical(roots, reference, view)?;
    let revoked = match &reference.basis {
        BindingBasis::DeviceChain { path, .. } => path.iter().any(|edge| {
            view.revocations
                .iter()
                .any(|r| r.relationship_id.as_uuid().as_bytes() == &edge.relationship)
        }),
        BindingBasis::AccountVouched { .. } => false,
    };
    if view.profile_is_deleted(reference.profile) || revoked {
        return Err(BindingError::NotCurrent);
    }
    Ok(verified)
}

fn verify_statement(
    keys: &VouchKeys,
    reference: &BindingReference,
    statement: &DeviceVouchV1,
) -> Result<BindingAnchor, BindingError> {
    // The statement's own bytes, exactly as issued: the codec encodes a
    // decoded statement back to the bytes it came from.
    let bytes = statement
        .encode()
        .map_err(|error| BindingError::Codec(BindingCodecError::Statement(error)))?;
    let verified = verify_vouch(keys, &bytes)?;
    let actor = VouchedDevice {
        device: reference.actor.device,
        public_key: reference.actor.public_key,
        endpoint: reference.actor.endpoint,
    };
    if verified.profile() != reference.profile || verified.device() != actor {
        return Err(BindingError::StatementMismatch);
    }
    Ok(BindingAnchor::Account {
        statement: verified.statement_id(),
        signer: verified.record().signer,
    })
}

/// Authenticate an exact retained path from `origin` to the actor. The
/// meaning for 1 to 64 edges is the one this resolver always had; an empty
/// path reaches only the origin device itself.
fn resolve_chain(
    trusted: &OwnProfileAnchor,
    reference: &BindingReference,
    origin: DeviceIdentity,
    path: &[EdgeReference],
    view: &TrustView,
) -> Result<(), BindingError> {
    if trusted.profile != reference.profile || trusted.identity != origin {
        return Err(BindingError::Anchor);
    }
    let mut current = origin;
    let mut visited = BTreeSet::from([current.device]);
    for edge in path {
        let mut matching = view
            .relationships
            .iter()
            .filter(|r| r.relationship_id.as_uuid().as_bytes() == &edge.relationship);
        let relationship = matching.next().ok_or(BindingError::Path)?;
        if matching.next().is_some() {
            return Err(BindingError::Path);
        }
        relationship
            .clone()
            .verify()
            .map_err(|_| BindingError::Path)?;
        let (from, to) = if signed_identity(&relationship.inviter) == current {
            (&relationship.inviter, &relationship.joiner)
        } else if signed_identity(&relationship.joiner) == current {
            (&relationship.joiner, &relationship.inviter)
        } else {
            // Matching DeviceId with another key/endpoint incarnation is not
            // continuity; never substitute descriptor_of's current projection.
            return Err(BindingError::Path);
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
            return Err(BindingError::Path);
        }
    }
    // With zero edges this is the origin-device rule: the whole identity,
    // not only the device id.
    if current != reference.actor {
        return Err(BindingError::Path);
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
) -> Result<(), BindingError> {
    match kind {
        GrantKind::Profile => {
            let mut matching = view
                .profile_grants
                .iter()
                .filter(|g| g.record_id.as_uuid().as_bytes() == &record);
            let grant = matching.next().ok_or(BindingError::Path)?;
            if matching.next().is_some()
                || grant.profile_id != profile
                || grant.relationship_id.as_uuid().as_bytes() != &relationship
                || grant.issued_by != from.device_id
                || grant.grantee_device_id != to.device_id
            {
                return Err(BindingError::Path);
            }
            grant
                .clone()
                .verify(from.signing_public_key)
                .map_err(|_| BindingError::Path)?;
        }
        GrantKind::AllData => {
            let mut matching = view
                .grants
                .iter()
                .filter(|g| g.record_id.as_uuid().as_bytes() == &record);
            let grant = matching.next().ok_or(BindingError::Path)?;
            if matching.next().is_some()
                || grant.relationship_id.as_uuid().as_bytes() != &relationship
                || grant.issued_by != from.device_id
                || grant.device_id != to.device_id
            {
                return Err(BindingError::Path);
            }
            grant
                .clone()
                .verify(from.signing_public_key)
                .map_err(|_| BindingError::Path)?;
        }
    }
    Ok(())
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
