// SPDX-License-Identifier: MPL-2.0

//! The workspace claim proof: the claimant device's signature that it, with
//! this binding, claims this admission request, in this exchange with this
//! inviting device (road-to-M3 §4). Decided by the integrator for W2:
//!
//! ```text
//! b"koru:workspace-claim-proof:v1\0"   30 bytes
//! request.digest()                     32   BLAKE3 of Request::canonical()
//! actor.device                         16
//! actor.binding                        32   binding evidence id
//! inviter endpoint id                  32
//! session binding                      32   fresh, from the inviting side
//! ```
//!
//! 174 bytes, fixed. The digest binds the whole request (target, invitation,
//! claimant, policy, effect); the device and binding say who claims; the
//! inviter endpoint and the session binding tie the proof to one exchange, so
//! a proof seen once cannot be replayed to another inviter or session. The
//! session binding is opaque here; a later slice defines how the inviting
//! side makes it. It must not be all zeros.
//!
//! **A digest is never signed as handed over.** [`message`] takes the full
//! request and computes the digest itself; the Agent receives the request's
//! canonical bytes and decodes them with [`decode`], which accepts only bytes
//! the admission code's own encoder reproduces exactly. Nothing signs
//! `Request::canonical()` itself.

use crate::{DevicePublicKey, SignatureBytes};
use koru_auth_core::admission::{Digest, Mode};
use koru_auth_core::governance::Actor;
use koru_auth_core::{AdmissionInvitationId, ProfileId, WorkspaceId};
// The claim's journal records (invitation, request, target) are Store's.
use koru_store_core::admission::{Invitation, Request, Target};
use koru_store_core::ids::ConversationId;
use koru_store_core::{Code, Error, Result};

/// The claim proof's domain. Ends at its only NUL, like every other domain
/// this key signs under, so no message of another domain can equal one.
pub const DOMAIN: &[u8] = b"koru:workspace-claim-proof:v1\0";

/// The length of every claim-proof message.
pub const MESSAGE_LEN: usize = DOMAIN.len() + 32 + 16 + 32 + 32 + 32;

/// The bytes a claim proof signs, for `actor` claiming `request` from the
/// inviting device `inviter` (its endpoint id) in the exchange `session`.
/// Refuses a request that is not for a Workspace, whose claimant is not the
/// actor's Profile, or an all-zero session binding.
pub fn message(
    request: &Request,
    actor: &Actor,
    inviter: &[u8; 32],
    session: &[u8; 32],
) -> Result<Vec<u8>> {
    if !matches!(request.invitation.target, Target::Workspace(_))
        || request.claimant != actor.profile
        || *session == [0; 32]
    {
        return Err(Error::bare(Code::InvalidRequest));
    }
    let mut bytes = Vec::with_capacity(MESSAGE_LEN);
    bytes.extend_from_slice(DOMAIN);
    bytes.extend_from_slice(&request.digest().0);
    bytes.extend_from_slice(&actor.device);
    bytes.extend_from_slice(&actor.binding.0);
    bytes.extend_from_slice(inviter);
    bytes.extend_from_slice(session);
    Ok(bytes)
}

/// Whether `signature` is `key`'s claim proof for exactly this request,
/// actor, inviting device and session. A malformed signature, a wrong key and
/// an input [`message`] refuses all refuse, as `Forbidden`.
pub fn verify(
    key: &DevicePublicKey,
    request: &Request,
    actor: &Actor,
    inviter: &[u8; 32],
    session: &[u8; 32],
    signature: &[u8],
) -> Result<()> {
    let forbidden = || Error::bare(Code::Forbidden);
    let bytes: [u8; 64] = signature.try_into().map_err(|_| forbidden())?;
    let message = message(request, actor, inviter, session).map_err(|_| forbidden())?;
    if key.verify_message(&message, SignatureBytes::from_bytes(bytes)) {
        Ok(())
    } else {
        Err(forbidden())
    }
}

/// The fixed part of a canonical request after its domain: target kind and
/// id, invitation instance, mode, claimant, policy digest, invitation digest,
/// expiry, effect.
const BODY: usize = 1 + 16 + 16 + 1 + 16 + 32 + 32 + 8 + 32;

/// The length of every canonical admission request.
pub fn request_len() -> usize {
    request_domain().len() + BODY
}

/// The request's domain, taken from its own encoder rather than repeated
/// here: every canonical request is that domain followed by [`BODY`] bytes.
fn request_domain() -> Vec<u8> {
    let probe = Request {
        invitation: Invitation {
            target: Target::Workspace(WorkspaceId::from_uuid(uuid::Uuid::nil())),
            instance: AdmissionInvitationId::from_uuid(uuid::Uuid::nil()),
            mode: Mode::OneOff,
            policy: Digest([0; 32]),
            digest: Digest([0; 32]),
            expires_at_ms: 0,
        },
        claimant: ProfileId::from_uuid(uuid::Uuid::nil()),
        effect: Digest([0; 32]),
    };
    let mut bytes = probe.canonical();
    bytes.truncate(bytes.len().saturating_sub(BODY));
    bytes
}

/// The admission request whose canonical encoding is exactly `bytes`, or
/// `InvalidRequest`. Fields are read at their fixed places and the result is
/// encoded again by the admission code; anything that does not come back
/// byte for byte (another domain, another length, an unknown target kind or
/// mode) refuses.
pub fn decode(bytes: &[u8]) -> Result<Request> {
    let invalid = || Error::bare(Code::InvalidRequest);
    let rest = bytes
        .strip_prefix(request_domain().as_slice())
        .ok_or_else(invalid)?;
    if rest.len() != BODY {
        return Err(invalid());
    }
    let mut cursor = rest;
    let mut take = |n: usize| {
        let (head, tail) = cursor.split_at(n);
        cursor = tail;
        head
    };
    let uuid = |bytes: &[u8]| uuid::Uuid::from_slice(bytes).map_err(|_| invalid());
    let array = |bytes: &[u8]| -> Result<[u8; 32]> { bytes.try_into().map_err(|_| invalid()) };
    let kind = take(1)[0];
    let target_id = uuid(take(16))?;
    let target = match kind {
        0 => Target::Workspace(WorkspaceId::from_uuid(target_id)),
        1 => Target::Conversation(ConversationId::from_uuid(target_id)),
        _ => return Err(invalid()),
    };
    let instance = AdmissionInvitationId::from_uuid(uuid(take(16))?);
    let mode = match take(1)[0] {
        0 => Mode::OneOff,
        1 => Mode::Open,
        _ => return Err(invalid()),
    };
    let claimant = ProfileId::from_uuid(uuid(take(16))?);
    let policy = Digest(array(take(32))?);
    let digest = Digest(array(take(32))?);
    let expires_at_ms = i64::from_be_bytes(take(8).try_into().map_err(|_| invalid())?);
    let effect = Digest(array(take(32))?);
    let request = Request {
        invitation: Invitation {
            target,
            instance,
            mode,
            policy,
            digest,
            expires_at_ms,
        },
        claimant,
        effect,
    };
    if request.canonical() != bytes {
        return Err(invalid());
    }
    Ok(request)
}

#[cfg(test)]
mod tests;
