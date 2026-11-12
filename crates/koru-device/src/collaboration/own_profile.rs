// SPDX-License-Identifier: MPL-2.0

//! Internal own-Profile proof resolver over binding references of both kinds
//! (`koru_store_core::profile_units::binding`): a device chain from the
//! Profile's origin device, checked against retained signed trust records, or
//! the Koru account's signed statement for the device, checked against the
//! build's service keys.
//!
//! The trust root is supplied by a trusted host, never learned from the
//! Profile CRDT, a foreign caller, or a self-signed disconnected trust island.
//! No production anchor, reset or restore rule is installed here, and no
//! production caller exists yet.
//!
//! **A caller hands in exactly one root, so exactly one kind can verify.**
//! [`BindingRoot::Device`] verifies only device chains and
//! [`BindingRoot::Account`] only account-vouched references; a reference of
//! the other kind refuses with [`BindingError::MissingRoot`]. A membership that
//! pins its Profile's kind passes the root of that kind, and the refusal of the
//! other kind follows from the type. Every answer also says which kind verified
//! ([`BindingAnchor`]).
//!
//! **The origin device's lifetime.** Revocations are matched by relationship
//! id only. No revocation of an edge ends the origin device: it crosses no
//! edge. Revoking the relationship between the origin and a device linked from
//! it ends every chain through that relationship, the linked device's
//! included, and leaves the origin current, whichever device signed the
//! revocation. The only way to end an origin device is for the host to stop
//! supplying it as the anchor. How an origin device is revoked is a design
//! decision still open; this module does not decide it.

use std::collections::BTreeSet;
use std::fmt;

use crate::vouch::{VouchError, VouchKeys, VouchedDevice, verify_vouch};
use crate::{DeviceDescriptorV1, DevicePublicKey, TrustView};
use koru_store_core::collaboration::{Actor, BindingEvidenceId};
use koru_store_core::profile_units::binding::{
    BindingBasis, BindingCodecError, BindingKind, BindingReference, DeviceIdentity, EdgeReference,
    GrantKind,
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

/// The one trust root a host hands in. It decides which kind can verify.
#[derive(Clone, Copy, Debug)]
pub enum BindingRoot<'a> {
    /// Device-anchored: the origin device the host trusts for this Profile.
    /// Only device chains verify under it.
    Device(OwnProfileAnchor),
    /// Account-anchored: the build's service keys. Only account-vouched
    /// references verify under it; unconfigured keys refuse every one with
    /// `BindingError::Vouch(VouchError::NoServiceKey)`.
    Account(&'a VouchKeys),
}

impl BindingRoot<'_> {
    /// The kind this root verifies.
    pub fn kind(&self) -> BindingKind {
        match self {
            Self::Device(_) => BindingKind::DeviceChain,
            Self::Account(_) => BindingKind::AccountVouched,
        }
    }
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
    /// The reference is of this kind, and the root handed in is for the other
    /// kind: the root this reference needs is missing.
    MissingRoot(BindingKind),
    /// A device-chain reference whose anchor is not the trusted origin device
    /// of this Profile.
    Anchor,
    /// The chain does not authenticate from the anchor to the actor.
    Path,
    /// Verified, but no longer current: the Profile is deleted on this device,
    /// or an edge of the chain is revoked.
    NotCurrent,
    /// The account's statement was refused (`NoServiceKey`, `UnknownKey`,
    /// `DistrustedKey`, `Signature`, `Malformed`).
    Vouch(VouchError),
    /// The statement verified but names another Profile or device than the
    /// binding. The codec already refuses such a reference; this is the
    /// verifier's own check, kept as defence in depth.
    StatementMismatch,
}

impl fmt::Display for BindingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Codec(error) => write!(f, "own-Profile binding: {error}"),
            Self::Actor => f.write_str("the actor does not match the own-Profile binding"),
            Self::MissingRoot(BindingKind::DeviceChain) => {
                f.write_str("a device-chain binding, and no trusted origin device was given")
            }
            Self::MissingRoot(BindingKind::AccountVouched) => {
                f.write_str("an account-vouched binding, and no service keys were given")
            }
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
    root: &BindingRoot<'_>,
    actor: &Actor,
    reference: &BindingReference,
    view: &TrustView,
) -> Result<VerifiedBinding, BindingError> {
    check_actor_reference(actor, reference)?;
    verify_historical(root, reference, view)
}

pub fn check_actor_current(
    root: &BindingRoot<'_>,
    actor: &Actor,
    reference: &BindingReference,
    view: &TrustView,
) -> Result<VerifiedBinding, BindingError> {
    check_actor_reference(actor, reference)?;
    verify_current(root, reference, view)
}

fn check_actor_reference(actor: &Actor, reference: &BindingReference) -> Result<(), BindingError> {
    if actor.profile != reference.profile()
        || actor.device != reference.actor().device
        || actor.binding != reference.id()?
    {
        return Err(BindingError::Actor);
    }
    Ok(())
}

/// Verify a reference as history, under the one root handed in. Current
/// revocation deliberately does not invalidate signatures in already accepted
/// history. This alone MUST NOT admit fresh foreign facts (the separate
/// ingress contract remains gated).
///
/// - **Device chain**, under [`BindingRoot::Device`]: the reference's anchor
///   must be exactly the host's trusted origin device for this Profile (device
///   id, signing key and endpoint), and every edge must authenticate from it
///   to the actor. With zero edges the actor is the origin device itself; the
///   codec already refuses a zero-edge reference whose anchor is not its
///   actor, and the chain walk checks it again.
/// - **Account-vouched**, under [`BindingRoot::Account`]: [`verify_vouch`]
///   must accept the embedded statement under the host's keys, and the
///   statement must name this binding's Profile and exactly the actor's device
///   identity (the codec refuses a mismatch; this repeats it). **Withdrawals
///   are not consulted here**: a later piece draws a withdrawn statement's
///   removal line from the governance fact that records the withdrawal, never
///   from this check.
///
/// A reference of the other kind than the root refuses with
/// [`BindingError::MissingRoot`] naming the reference's kind.
pub fn verify_historical(
    root: &BindingRoot<'_>,
    reference: &BindingReference,
    view: &TrustView,
) -> Result<VerifiedBinding, BindingError> {
    let evidence = reference.id()?;
    let anchor = match (reference.basis(), root) {
        (BindingBasis::DeviceChain { anchor, path }, BindingRoot::Device(trusted)) => {
            resolve_chain(trusted, reference, *anchor, path, view)?;
            BindingAnchor::Device { origin: *anchor }
        }
        (BindingBasis::AccountVouched { statement }, BindingRoot::Account(keys)) => {
            verify_statement(keys, reference, statement)?
        }
        _ => return Err(BindingError::MissingRoot(reference.kind())),
    };
    Ok(VerifiedBinding {
        profile: reference.profile(),
        actor: reference.actor(),
        evidence,
        anchor,
    })
}

/// Verify the one claim that needs no trust view: a zero-edge device chain,
/// "this device is the Profile's origin", under [`BindingRoot::Device`]. It
/// crosses no signed record, so it holds exactly when the trusted origin for
/// this Profile is the reference's anchor, the whole identity (device id,
/// signing key, endpoint), and the anchor is the actor (the codec already
/// refuses otherwise; this repeats it). For a holder that has no
/// [`TrustView`], such as the Store verifying what its Agent published.
///
/// A chain with edges refuses with [`BindingError::Path`]: the records it
/// names are not here. An account-vouched reference, or any root but a device,
/// refuses with [`BindingError::MissingRoot`]. Whether the origin is still
/// current is the host's decision (it supplies the root); this checks only
/// the claim.
pub fn verify_origin(
    root: &BindingRoot<'_>,
    reference: &BindingReference,
) -> Result<VerifiedBinding, BindingError> {
    let (BindingBasis::DeviceChain { anchor, path }, BindingRoot::Device(trusted)) =
        (reference.basis(), root)
    else {
        return Err(BindingError::MissingRoot(reference.kind()));
    };
    if !path.is_empty() {
        return Err(BindingError::Path);
    }
    if trusted.profile != reference.profile() || trusted.identity != *anchor {
        return Err(BindingError::Anchor);
    }
    if *anchor != reference.actor() {
        return Err(BindingError::Path);
    }
    Ok(VerifiedBinding {
        profile: reference.profile(),
        actor: reference.actor(),
        evidence: reference.id()?,
        anchor: BindingAnchor::Device { origin: *anchor },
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
///
/// **What this does not end.** Revocations are matched by relationship id
/// only, not by who signed them or in which direction. No edge revocation ends
/// the origin device, because the origin crosses no edge: revoking the
/// relationship between the origin and a linked device ends the linked
/// device's chain and leaves the origin current, even when the linked device
/// signed the revocation to remove the origin. The only way to end an origin
/// device is for the host to stop supplying it in [`BindingRoot::Device`].
/// How an origin device is revoked is still an open design decision.
pub fn verify_current(
    root: &BindingRoot<'_>,
    reference: &BindingReference,
    view: &TrustView,
) -> Result<VerifiedBinding, BindingError> {
    let verified = verify_historical(root, reference, view)?;
    let revoked = match reference.basis() {
        BindingBasis::DeviceChain { path, .. } => path.iter().any(|edge| {
            view.revocations
                .iter()
                .any(|r| r.relationship_id.as_uuid().as_bytes() == &edge.relationship)
        }),
        BindingBasis::AccountVouched { .. } => false,
    };
    if view.profile_is_deleted(reference.profile()) || revoked {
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
    let actor = reference.actor();
    let actor = VouchedDevice {
        device: actor.device,
        public_key: actor.public_key,
        endpoint: actor.endpoint,
    };
    // Defence in depth: the codec refuses a reference whose statement names
    // another Profile or device, so this cannot fail for a decoded value.
    if verified.profile() != reference.profile() || verified.device() != actor {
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
    // The whole identity: a device id reused with another key or endpoint is
    // another device, and naming itself origin does not make it one.
    if trusted.profile != reference.profile() || trusted.identity != origin {
        return Err(BindingError::Anchor);
    }
    let profile = reference.profile();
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
            profile,
            edge.relationship,
            edge.forward_kind,
            edge.forward_grant,
            from,
            to,
        )?;
        verify_grant(
            view,
            profile,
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
    // With zero edges this is the origin-device rule, the whole identity. The
    // codec already refuses a zero-edge reference whose anchor is not its
    // actor; this repeats it as defence in depth.
    if current != reference.actor() {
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
