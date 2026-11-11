// SPDX-License-Identifier: MPL-2.0

//! Checks the Koru account's statement that a device speaks for a Profile,
//! and the service's withdrawal of one, against a trust root the host hands
//! in. The bytes are [`koru_store_core::profile_units::vouch`]'s.
//!
//! **A verified statement authorizes nothing by itself.** The hosted service
//! attaches any ProfileId nobody has attached yet to whichever account asks
//! first, and ProfileIds are visible to coworkers, so an account can obtain a
//! perfectly valid statement for a Profile it never held. Accept one only for
//! a ProfileId whose membership already pins the account-anchored kind; a
//! Profile known as device-anchored must refuse it.
//!
//! - **No account and no network.** The keys come from the build, the way the
//!   update-signing key does. The copy a service may publish is never trusted
//!   here; this module reads no environment and no file.
//! - **No keys configured answers [`VouchError::NoServiceKey`]** for every
//!   input and never accepts.
//! - **Every byte before the signature is signed**, including the signer's
//!   public key, and the signature is checked with `verify_strict`.
//! - **A distrusted key's statements are refused, its withdrawals accepted.**
//!   A compromised key must still be able to take back what it signed.
//! - **No expiry.** A statement holds until a withdrawal that names it, its
//!   Profile and its device verifies.

use std::collections::BTreeSet;
use std::fmt;

use ed25519_dalek::{Signature, VerifyingKey};

pub use koru_store_core::profile_units::vouch::{
    DEVICE_VOUCH_BYTES, DEVICE_VOUCH_DOMAIN, DEVICE_VOUCH_SIGNING_BYTES,
    DEVICE_VOUCH_WITHDRAWAL_BYTES, DEVICE_VOUCH_WITHDRAWAL_DOMAIN,
    DEVICE_VOUCH_WITHDRAWAL_SIGNING_BYTES, DeviceVouchId, DeviceVouchV1, DeviceVouchWithdrawalId,
    DeviceVouchWithdrawalV1, VouchCodecError, VouchedDevice, WithdrawalReason,
};

/// Most keys one build may name, trusted and distrusted together.
pub const MAX_VOUCH_KEYS: usize = 16;
/// Longest configuration text [`VouchKeys::parse`] reads.
pub const MAX_VOUCH_KEYS_TEXT_BYTES: usize = 4096;

/// The service keys this build checks statements against: none, or a set of
/// trusted keys (current and retired — a retired key stays, because
/// statements do not expire) and distrusted keys (compromised: statements
/// refused, withdrawals accepted).
///
/// Its contents are private: [`VouchKeys::parse`] is the only way to obtain a
/// value that trusts anything, so every key in one has passed its checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VouchKeys(Keys);

#[derive(Clone, Debug, PartialEq, Eq)]
enum Keys {
    Unconfigured,
    Set {
        trusted: BTreeSet<[u8; 32]>,
        distrusted: BTreeSet<[u8; 32]>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VouchKeysError {
    /// Too long, not the JSON object, or an unknown field.
    Malformed,
    /// Not 64 lowercase hex characters, or not a usable Ed25519 public key.
    InvalidKey,
    /// The same key twice in one list.
    Duplicate,
    /// One key in both lists.
    TrustedAndDistrusted,
    /// More than [`MAX_VOUCH_KEYS`] keys in all.
    TooMany,
    /// A configuration that names no key at all.
    Empty,
}

impl fmt::Display for VouchKeysError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Malformed => "device vouch keys are not the expected JSON object",
            Self::InvalidKey => "a device vouch key is not a valid Ed25519 public key",
            Self::Duplicate => "a device vouch key is listed twice",
            Self::TrustedAndDistrusted => "a device vouch key is both trusted and distrusted",
            Self::TooMany => "too many device vouch keys",
            Self::Empty => "the device vouch key configuration names no key",
        })
    }
}

impl std::error::Error for VouchKeysError {}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct KeysText {
    trusted: Vec<String>,
    #[serde(default)]
    distrusted: Vec<String>,
}

impl VouchKeys {
    /// No key configured: every check answers [`VouchError::NoServiceKey`].
    pub const fn unconfigured() -> Self {
        Self(Keys::Unconfigured)
    }

    pub fn is_configured(&self) -> bool {
        self.0 != Keys::Unconfigured
    }

    /// Reads `{"trusted": ["<hex>", …], "distrusted": ["<hex>", …]}`, each key
    /// 64 lowercase hex characters. `distrusted` may be omitted. The empty
    /// string means no key is configured; anything else must be valid.
    /// Every key must be a canonically encoded Ed25519 point of the prime-order
    /// subgroup: small-order, torsioned and non-canonical encodings are refused.
    pub fn parse(text: &str) -> Result<Self, VouchKeysError> {
        if text.is_empty() {
            return Ok(Self::unconfigured());
        }
        if text.len() > MAX_VOUCH_KEYS_TEXT_BYTES {
            return Err(VouchKeysError::Malformed);
        }
        let parsed: KeysText = serde_json::from_str(text).map_err(|_| VouchKeysError::Malformed)?;
        if parsed.trusted.len() + parsed.distrusted.len() > MAX_VOUCH_KEYS {
            return Err(VouchKeysError::TooMany);
        }
        let trusted = key_set(&parsed.trusted)?;
        let distrusted = key_set(&parsed.distrusted)?;
        if trusted.is_empty() && distrusted.is_empty() {
            return Err(VouchKeysError::Empty);
        }
        if !trusted.is_disjoint(&distrusted) {
            return Err(VouchKeysError::TrustedAndDistrusted);
        }
        Ok(Self(Keys::Set {
            trusted,
            distrusted,
        }))
    }

    /// `Ok(true)` for a distrusted key, `Ok(false)` for a trusted one. A key
    /// in both sets (which `parse` refuses) counts as distrusted.
    fn standing(&self, key: &[u8; 32]) -> Result<bool, VouchError> {
        match &self.0 {
            Keys::Unconfigured => Err(VouchError::NoServiceKey),
            Keys::Set { distrusted, .. } if distrusted.contains(key) => Ok(true),
            Keys::Set { trusted, .. } if trusted.contains(key) => Ok(false),
            Keys::Set { .. } => Err(VouchError::UnknownKey),
        }
    }

    /// For this crate's tests only: a set with keys `parse` would refuse.
    #[cfg(test)]
    fn unchecked(trusted: &[[u8; 32]], distrusted: &[[u8; 32]]) -> Self {
        Self(Keys::Set {
            trusted: trusted.iter().copied().collect(),
            distrusted: distrusted.iter().copied().collect(),
        })
    }
}

fn key_set(keys: &[String]) -> Result<BTreeSet<[u8; 32]>, VouchKeysError> {
    let mut set = BTreeSet::new();
    for key in keys {
        if !set.insert(parse_key(key)?) {
            return Err(VouchKeysError::Duplicate);
        }
    }
    Ok(set)
}

fn parse_key(text: &str) -> Result<[u8; 32], VouchKeysError> {
    let digits = text.as_bytes();
    if digits.len() != 64 {
        return Err(VouchKeysError::InvalidKey);
    }
    let mut key = [0u8; 32];
    for (index, pair) in digits.chunks_exact(2).enumerate() {
        key[index] = (nibble(pair[0])? << 4) | nibble(pair[1])?;
    }
    let verifying = VerifyingKey::from_bytes(&key).map_err(|_| VouchKeysError::InvalidKey)?;
    let point = verifying.to_edwards();
    // Small order (weak), a torsion component, or an encoding that is not the
    // point's one canonical form: none of these is a key a service generated.
    if verifying.is_weak() || !point.is_torsion_free() || point.compress().to_bytes() != key {
        return Err(VouchKeysError::InvalidKey);
    }
    Ok(key)
}

fn nibble(digit: u8) -> Result<u8, VouchKeysError> {
    match digit {
        b'0'..=b'9' => Ok(digit - b'0'),
        b'a'..=b'f' => Ok(digit - b'a' + 10),
        _ => Err(VouchKeysError::InvalidKey),
    }
}

/// Why a statement or withdrawal was not accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VouchError {
    /// This build has no service key, so it cannot check any statement.
    NoServiceKey,
    /// The signer is not one of this build's keys.
    UnknownKey,
    /// Correctly signed by a key this build distrusts.
    DistrustedKey,
    /// The signature does not verify, strictly, over the signed bytes.
    Signature,
    /// Not a well-formed record of the expected kind.
    Malformed,
    /// A valid withdrawal of a different statement, Profile or device.
    Mismatch,
}

impl fmt::Display for VouchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoServiceKey => "this build has no device vouch key",
            Self::UnknownKey => "the device vouch is signed by an unknown key",
            Self::DistrustedKey => "the device vouch is signed by a distrusted key",
            Self::Signature => "the device vouch signature is invalid",
            Self::Malformed => "the device vouch record is malformed",
            Self::Mismatch => "the withdrawal names another statement, Profile or device",
        })
    }
}

impl std::error::Error for VouchError {}

/// A statement whose signature verified under a trusted key. Only
/// [`verify_vouch`] makes one.
///
/// It proves the Koru account service said "this device speaks for this
/// ProfileId" — **not** that the account ever held that Profile. The service
/// attaches an unattached ProfileId first come, first served, so someone who
/// has seen a peer-to-peer person's ProfileId can attach it and be vouched for
/// it. Accept a statement only for a ProfileId whose membership already pins
/// the account-anchored kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VerifiedVouch {
    record: DeviceVouchV1,
    bytes: [u8; DEVICE_VOUCH_BYTES],
}

impl VerifiedVouch {
    pub fn record(&self) -> &DeviceVouchV1 {
        &self.record
    }

    /// The exact bytes that verified, for storing as evidence unchanged.
    pub fn bytes(&self) -> &[u8; DEVICE_VOUCH_BYTES] {
        &self.bytes
    }

    pub fn statement_id(&self) -> DeviceVouchId {
        self.record.statement_id
    }

    pub fn profile(&self) -> koru_store_core::ProfileId {
        self.record.profile
    }

    pub fn device(&self) -> VouchedDevice {
        self.record.device
    }

    /// True only for a withdrawal of this statement that repeats its Profile
    /// and its device exactly.
    pub fn is_withdrawn_by(&self, withdrawal: &VerifiedWithdrawal) -> bool {
        withdrawal.record.names(&self.record)
    }

    /// Verifies `bytes` as a withdrawal and requires it to withdraw this
    /// statement; a valid withdrawal of anything else is [`VouchError::Mismatch`].
    pub fn verify_withdrawal(
        &self,
        keys: &VouchKeys,
        bytes: &[u8],
    ) -> Result<VerifiedWithdrawal, VouchError> {
        let withdrawal = verify_withdrawal(keys, bytes)?;
        if !self.is_withdrawn_by(&withdrawal) {
            return Err(VouchError::Mismatch);
        }
        Ok(withdrawal)
    }
}

/// A withdrawal whose signature verified under a trusted or distrusted key.
/// Only [`verify_withdrawal`] makes one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VerifiedWithdrawal {
    record: DeviceVouchWithdrawalV1,
    bytes: [u8; DEVICE_VOUCH_WITHDRAWAL_BYTES],
}

impl VerifiedWithdrawal {
    pub fn record(&self) -> &DeviceVouchWithdrawalV1 {
        &self.record
    }

    pub fn bytes(&self) -> &[u8; DEVICE_VOUCH_WITHDRAWAL_BYTES] {
        &self.bytes
    }

    pub fn statement_id(&self) -> DeviceVouchId {
        self.record.statement_id
    }

    pub fn reason(&self) -> WithdrawalReason {
        self.record.reason
    }
}

/// Accepts a statement only when keys are configured, the bytes decode as
/// exactly one `DeviceVouchV1`, the signer is a trusted key that is not
/// distrusted, and the signature verifies strictly over bytes `0..173`.
///
/// Verification alone authorizes nothing: see [`VerifiedVouch`] for why the
/// caller must also hold a membership that pins the account-anchored kind.
pub fn verify_vouch(keys: &VouchKeys, bytes: &[u8]) -> Result<VerifiedVouch, VouchError> {
    if !keys.is_configured() {
        return Err(VouchError::NoServiceKey);
    }
    let record = DeviceVouchV1::decode(bytes).map_err(|_| VouchError::Malformed)?;
    let bytes: [u8; DEVICE_VOUCH_BYTES] = bytes.try_into().map_err(|_| VouchError::Malformed)?;
    let distrusted = keys.standing(&record.signer)?;
    // The received bytes themselves, not a re-encoding of what was decoded.
    check_signature(
        &record.signer,
        &bytes[..DEVICE_VOUCH_SIGNING_BYTES],
        &record.signature,
    )?;
    if distrusted {
        return Err(VouchError::DistrustedKey);
    }
    Ok(VerifiedVouch { record, bytes })
}

/// Accepts a withdrawal when keys are configured, the bytes decode as exactly
/// one `DeviceVouchWithdrawalV1`, the signer is trusted **or distrusted**, and
/// the signature verifies strictly over bytes `0..201`.
pub fn verify_withdrawal(keys: &VouchKeys, bytes: &[u8]) -> Result<VerifiedWithdrawal, VouchError> {
    if !keys.is_configured() {
        return Err(VouchError::NoServiceKey);
    }
    let record = DeviceVouchWithdrawalV1::decode(bytes).map_err(|_| VouchError::Malformed)?;
    let bytes: [u8; DEVICE_VOUCH_WITHDRAWAL_BYTES] =
        bytes.try_into().map_err(|_| VouchError::Malformed)?;
    keys.standing(&record.signer)?;
    check_signature(
        &record.signer,
        &bytes[..DEVICE_VOUCH_WITHDRAWAL_SIGNING_BYTES],
        &record.signature,
    )?;
    Ok(VerifiedWithdrawal { record, bytes })
}

fn check_signature(
    signer: &[u8; 32],
    signed: &[u8],
    signature: &[u8; 64],
) -> Result<(), VouchError> {
    let key = VerifyingKey::from_bytes(signer).map_err(|_| VouchError::Signature)?;
    key.verify_strict(signed, &Signature::from_bytes(signature))
        .map_err(|_| VouchError::Signature)
}

#[cfg(test)]
mod tests;
