// SPDX-License-Identifier: MPL-2.0

//! The admission claim proof: the claimant device's signature over an
//! admission request (road-to-M3 §4, "B's device signature over
//! `Request::digest`").
//!
//! **What is signed.** Exactly `Request::canonical()`: the fixed v1 bytes the
//! request's digest is the BLAKE3 hash of, which begin with the request's own
//! domain, `koru:admission-request:v1\0`, and have a fixed length. Not the
//! 32-byte digest itself: a bare digest carries no domain, and a key that
//! signed one could be asked to sign any other 32 bytes as a "digest". Signing
//! the canonical bytes binds the same request (the digest is a function of
//! them) and keeps the proof inside the request's domain, which no other
//! signing input this key produces shares (the list is in the signer
//! package's report).
//!
//! The canonical bytes deliberately name no device and no binding: another
//! current device of the same Profile may recover the claim. Which device
//! made the proof is the key it verifies under; which binding is the
//! verifier's to resolve.
//!
//! Nothing here encodes: [`message`] is the admission code's own encoder, and
//! [`decode`] accepts only bytes that encoder reproduces exactly.

use crate::{DevicePublicKey, SignatureBytes};
use koru_store_core::admission::{Digest, Invitation, Mode, Request, Target};
use koru_store_core::ids::{AdmissionInvitationId, ConversationId};
use koru_store_core::{Code, Error, ProfileId, Result, WorkspaceId};

/// The bytes a claim proof signs: the request's canonical encoding.
pub fn message(request: &Request) -> Vec<u8> {
    request.canonical()
}

/// The fixed part after the domain: target kind and id, invitation instance,
/// mode, claimant, policy digest, invitation digest, expiry, effect.
const BODY: usize = 1 + 16 + 16 + 1 + 16 + 32 + 32 + 8 + 32;

/// The request's domain, taken from its own encoder rather than repeated
/// here: every canonical request is that domain followed by [`BODY`] bytes.
fn domain() -> Vec<u8> {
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

/// The request whose canonical encoding is exactly `bytes`, or
/// `InvalidRequest`. Fields are read at their fixed places and the result is
/// encoded again by the admission code; anything that does not come back
/// byte for byte (another domain, another length, an unknown target kind or
/// mode) refuses.
pub fn decode(bytes: &[u8]) -> Result<Request> {
    let invalid = || Error::bare(Code::InvalidRequest);
    let rest = bytes
        .strip_prefix(domain().as_slice())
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

/// Whether `signature` is `key`'s claim proof for exactly `request`.
/// A malformed signature and a wrong key refuse alike, as `Forbidden`.
pub fn verify(key: &DevicePublicKey, request: &Request, signature: &[u8]) -> Result<()> {
    let bytes: [u8; 64] = signature
        .try_into()
        .map_err(|_| Error::bare(Code::Forbidden))?;
    if key.verify_message(&message(request), SignatureBytes::from_bytes(bytes)) {
        Ok(())
    } else {
        Err(Error::bare(Code::Forbidden))
    }
}

#[cfg(test)]
mod tests;
