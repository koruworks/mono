// SPDX-License-Identifier: MPL-2.0

//! The fourth signing purpose: the account's statement that a device speaks
//! for a Profile, and its withdrawal (the bytes are `koru-store-core`'s
//! `profile_units::vouch`; the checks are `koru-device`'s `vouch`).
//!
//! It is a ring of its own, separate from access tokens, device attestations
//! and the regional capabilities, so no key that signs one of those can sign
//! a vouch. The ring keeps key ids for configuration and rotation like the
//! others, but a vouch names its signer by public key, never by key id, so
//! two ids for one public key are refused here.
//!
//! Signing is evidence, not authorization: the caller has already checked, in
//! the transaction that stores the result, that the Profile is active and the
//! account's, that the sign-in is linked to it, that the native session is live
//! and that the device and its Profile row are not revoked.

use std::collections::{BTreeMap, BTreeSet};

use ed25519_dalek::{SigningKey, VerifyingKey};
use koru_account_core::{CryptoError, ProfileId};
use koru_device::vouch::{
    DeviceVouchId, DeviceVouchV1, DeviceVouchWithdrawalId, DeviceVouchWithdrawalV1, VouchKeys,
    VouchedDevice, WithdrawalReason,
};

use crate::Ed25519KeyRing;

#[derive(Clone)]
pub struct DeviceVouchKeyRing(Ed25519KeyRing);

impl DeviceVouchKeyRing {
    /// `active` must name one of `keys`. Key ids follow the other rings'
    /// rules; additionally every key must have a distinct public key.
    pub fn new(
        active: String,
        keys: impl IntoIterator<Item = (String, SigningKey)>,
    ) -> Result<Self, CryptoError> {
        let ring = Ed25519KeyRing::new(active, keys)?;
        distinct_public_keys(&ring)?;
        Ok(Self(ring))
    }

    /// Retired public keys. They never sign, but a build keeps trusting them
    /// because statements do not expire, so the service keeps listing them.
    pub fn with_verification_keys(
        self,
        keys: impl IntoIterator<Item = (String, VerifyingKey)>,
    ) -> Result<Self, CryptoError> {
        let ring = self.0.with_verification_keys(keys)?;
        distinct_public_keys(&ring)?;
        Ok(Self(ring))
    }

    /// The public key new statements and withdrawals name as their signer.
    pub fn active_public_key(&self) -> Result<[u8; 32], CryptoError> {
        self.0.active_public_key()
    }

    /// Every key by id, active, other signing and retired, in the same shape
    /// as the sibling rings so the service's separation check covers all four.
    pub fn verification_keys(&self) -> BTreeMap<String, VerifyingKey> {
        self.0.verification_keys()
    }

    /// The raw public keys a build's trust root lists as trusted.
    pub fn public_keys(&self) -> BTreeSet<[u8; 32]> {
        self.0
            .verification_keys()
            .values()
            .map(VerifyingKey::to_bytes)
            .collect()
    }

    /// The trust root that accepts exactly this ring's keys, for tests and for
    /// a service checking its own output.
    pub fn vouch_keys(&self) -> VouchKeys {
        VouchKeys::Set {
            trusted: self.public_keys(),
            distrusted: BTreeSet::new(),
        }
    }

    /// Signs "this device speaks for this Profile" with the active key. The
    /// statement id is the caller's fresh random id; a nil id, a nil Profile
    /// or device, or a time that is not positive is refused.
    pub fn sign_vouch(
        &self,
        statement_id: DeviceVouchId,
        profile: ProfileId,
        device: VouchedDevice,
        issued_at_millis: i64,
    ) -> Result<DeviceVouchV1, CryptoError> {
        let mut record = DeviceVouchV1 {
            statement_id,
            profile,
            device,
            issued_at_millis,
            signer: self.active_public_key()?,
            signature: [0; 64],
        };
        let signed = record
            .signing_bytes()
            .map_err(|_| CryptoError::InvalidInput)?;
        record.signature = self.0.sign_raw(&signed)?;
        Ok(record)
    }

    /// Signs the withdrawal of `statement`, repeating its id, Profile and
    /// device, with the active key — which need not be the key that signed
    /// the statement.
    pub fn sign_withdrawal(
        &self,
        withdrawal_id: DeviceVouchWithdrawalId,
        statement: &DeviceVouchV1,
        withdrawn_at_millis: i64,
        reason: WithdrawalReason,
    ) -> Result<DeviceVouchWithdrawalV1, CryptoError> {
        let mut record = DeviceVouchWithdrawalV1 {
            withdrawal_id,
            statement_id: statement.statement_id,
            profile: statement.profile,
            device: statement.device,
            withdrawn_at_millis,
            reason,
            signer: self.active_public_key()?,
            signature: [0; 64],
        };
        let signed = record
            .signing_bytes()
            .map_err(|_| CryptoError::InvalidInput)?;
        record.signature = self.0.sign_raw(&signed)?;
        Ok(record)
    }
}

fn distinct_public_keys(ring: &Ed25519KeyRing) -> Result<(), CryptoError> {
    let keys = ring.verification_keys();
    let distinct: BTreeSet<[u8; 32]> = keys.values().map(VerifyingKey::to_bytes).collect();
    if distinct.len() != keys.len() {
        return Err(CryptoError::InvalidInput);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
