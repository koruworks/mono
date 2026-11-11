// SPDX-License-Identifier: MPL-2.0

//! The Koru account's signed statement that a device speaks for a Profile, and
//! the signed record that withdraws it. Both are fixed-width binary with
//! big-endian integers; the signature covers every byte before it.
//!
//! **This is a frozen format.** Once a record has been issued its bytes cannot
//! change, because statements do not expire and a binding proof embeds them.
//! The two layouts are the tables on [`DeviceVouchV1`] and
//! [`DeviceVouchWithdrawalV1`]; the expected bytes of a known input are frozen
//! in `koru-device`'s vouch tests.
//!
//! The issuer rounds both signed times — a statement's issue time and a
//! withdrawal's withdrawal time — down to the start of their UTC day, so a
//! record does not tell coworkers when its owner signed in (issuing, and the
//! owner's withdraw and revoke, follow a sign-in). A reader must not assume
//! more precision. This is the issuer's contract, not a decoding rule: the
//! codec accepts any positive time.
//!
//! This module is only the codec. It holds no cryptography: `koru-device`'s
//! `vouch` module checks the signature with `verify_strict` against keys the
//! host hands in, and the hosted service signs. A record decoded here is a
//! claim, never evidence.
//!
//! Deliberately absent from both records: an account, a session, a sign-in
//! identity, a display name, any other Profile, a region and an expiry. The two
//! records differ in domain and length, so one cannot be read as the other.

use std::fmt;

use crate::ProfileId;

/// `b"koru:device-vouch:v1\0"`, the first 21 bytes of a statement.
pub const DEVICE_VOUCH_DOMAIN: &[u8; 21] = b"koru:device-vouch:v1\0";
/// `b"koru:device-vouch-withdrawal:v1\0"`, the first 32 bytes of a withdrawal.
pub const DEVICE_VOUCH_WITHDRAWAL_DOMAIN: &[u8; 32] = b"koru:device-vouch-withdrawal:v1\0";
/// Exact length of an encoded [`DeviceVouchV1`].
pub const DEVICE_VOUCH_BYTES: usize = 237;
/// Exact length of an encoded [`DeviceVouchWithdrawalV1`].
pub const DEVICE_VOUCH_WITHDRAWAL_BYTES: usize = 265;
/// The signed prefix of a statement: every byte before the signature.
pub const DEVICE_VOUCH_SIGNING_BYTES: usize = DEVICE_VOUCH_BYTES - 64;
/// The signed prefix of a withdrawal: every byte before the signature.
pub const DEVICE_VOUCH_WITHDRAWAL_SIGNING_BYTES: usize = DEVICE_VOUCH_WITHDRAWAL_BYTES - 64;

/// Why a record was refused before any signature was looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VouchCodecError {
    /// Not exactly the record's length.
    Length,
    /// The domain prefix is not this record's.
    Domain,
    /// The statement, withdrawal, Profile or device id is all zero.
    NilId,
    /// The issued or withdrawn time is zero or negative.
    Time,
    /// The withdrawal reason byte is not one of the six defined values.
    Reason,
}

impl fmt::Display for VouchCodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Length => "device vouch record has the wrong length",
            Self::Domain => "device vouch record has the wrong domain",
            Self::NilId => "device vouch record names a nil id",
            Self::Time => "device vouch record time is not positive",
            Self::Reason => "device vouch withdrawal reason is unknown",
        })
    }
}

impl std::error::Error for VouchCodecError {}

/// The random id the service gives one statement. Never nil.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DeviceVouchId(pub [u8; 16]);

/// The random id the service gives one withdrawal. Never nil.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DeviceVouchWithdrawalId(pub [u8; 16]);

/// The device a statement is about: the fields covered by the device's own
/// signed endpoint binding, in this order. It has the same three fields as
/// the binding proof's device identity, declared here so this codec stands
/// on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VouchedDevice {
    pub device: [u8; 16],
    pub public_key: [u8; 32],
    pub endpoint: [u8; 32],
}

/// Why the service withdrew a statement. The byte values are frozen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum WithdrawalReason {
    OwnerWithdrew = 1,
    DeviceRevoked = 2,
    ProfileDeleted = 3,
    /// Reserved: no write records it yet. The byte stays assigned so a later
    /// write can use it without a format change, and it decodes today.
    ProfileLeftCloud = 4,
    AccountErased = 5,
    /// Informational: the signing key was distrusted and the service withdrew
    /// what it had signed. A verifier treats it like any other reason.
    KeyDistrusted = 6,
}

impl WithdrawalReason {
    pub const fn as_byte(self) -> u8 {
        self as u8
    }

    pub const fn from_byte(byte: u8) -> Result<Self, VouchCodecError> {
        Ok(match byte {
            1 => Self::OwnerWithdrew,
            2 => Self::DeviceRevoked,
            3 => Self::ProfileDeleted,
            4 => Self::ProfileLeftCloud,
            5 => Self::AccountErased,
            6 => Self::KeyDistrusted,
            _ => return Err(VouchCodecError::Reason),
        })
    }
}

/// "Device D speaks for Profile P", signed by the service. 237 bytes:
///
/// | Offset | Size | Field |
/// | --- | --- | --- |
/// | 0 | 21 | [`DEVICE_VOUCH_DOMAIN`] |
/// | 21 | 16 | statement id |
/// | 37 | 16 | Profile id |
/// | 53 | 16 | device id |
/// | 69 | 32 | device signing public key |
/// | 101 | 32 | endpoint id |
/// | 133 | 8 | issued at, milliseconds, i64 big-endian, greater than 0 |
/// | 141 | 32 | signer public key |
/// | 173 | 64 | signature over bytes 0..173 |
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DeviceVouchV1 {
    pub statement_id: DeviceVouchId,
    pub profile: ProfileId,
    pub device: VouchedDevice,
    pub issued_at_millis: i64,
    pub signer: [u8; 32],
    pub signature: [u8; 64],
}

impl DeviceVouchV1 {
    /// The fields a signer may write. A record that fails this is never
    /// encoded, signed or decoded.
    pub fn validate(&self) -> Result<(), VouchCodecError> {
        if self.statement_id.0 == [0; 16]
            || self.profile.as_uuid().is_nil()
            || self.device.device == [0; 16]
        {
            return Err(VouchCodecError::NilId);
        }
        if self.issued_at_millis <= 0 {
            return Err(VouchCodecError::Time);
        }
        Ok(())
    }

    /// Every byte the signature covers. Independent of `signature`, so a
    /// signer fills the other fields, signs these bytes and then sets it.
    pub fn signing_bytes(&self) -> Result<[u8; DEVICE_VOUCH_SIGNING_BYTES], VouchCodecError> {
        self.validate()?;
        let mut bytes = [0u8; DEVICE_VOUCH_SIGNING_BYTES];
        let mut writer = Writer::new(&mut bytes);
        writer.put(DEVICE_VOUCH_DOMAIN);
        writer.put(&self.statement_id.0);
        writer.put(self.profile.as_uuid().as_bytes());
        writer.device(&self.device);
        writer.put(&self.issued_at_millis.to_be_bytes());
        writer.put(&self.signer);
        writer.finish();
        Ok(bytes)
    }

    pub fn encode(&self) -> Result<[u8; DEVICE_VOUCH_BYTES], VouchCodecError> {
        let mut bytes = [0u8; DEVICE_VOUCH_BYTES];
        bytes[..DEVICE_VOUCH_SIGNING_BYTES].copy_from_slice(&self.signing_bytes()?);
        bytes[DEVICE_VOUCH_SIGNING_BYTES..].copy_from_slice(&self.signature);
        Ok(bytes)
    }

    /// Exact length first, then the domain, then every field rule. The
    /// signature is not checked here.
    pub fn decode(bytes: &[u8]) -> Result<Self, VouchCodecError> {
        if bytes.len() != DEVICE_VOUCH_BYTES {
            return Err(VouchCodecError::Length);
        }
        let mut reader = Reader(bytes);
        if reader.take::<21>() != *DEVICE_VOUCH_DOMAIN {
            return Err(VouchCodecError::Domain);
        }
        let record = Self {
            statement_id: DeviceVouchId(reader.take()),
            profile: reader.profile(),
            device: reader.device(),
            issued_at_millis: i64::from_be_bytes(reader.take()),
            signer: reader.take(),
            signature: reader.take(),
        };
        reader.finish();
        record.validate()?;
        Ok(record)
    }
}

/// The service's signed withdrawal of one statement. 265 bytes:
///
/// | Offset | Size | Field |
/// | --- | --- | --- |
/// | 0 | 32 | [`DEVICE_VOUCH_WITHDRAWAL_DOMAIN`] |
/// | 32 | 16 | withdrawal id |
/// | 48 | 16 | statement id |
/// | 64 | 16 | Profile id |
/// | 80 | 80 | device id, device signing public key, endpoint id |
/// | 160 | 8 | withdrawn at, milliseconds, i64 big-endian, greater than 0 |
/// | 168 | 1 | reason, [`WithdrawalReason`] |
/// | 169 | 32 | signer public key |
/// | 201 | 64 | signature over bytes 0..201 |
///
/// It names the statement and repeats its Profile and device, so it can only
/// withdraw a statement whose three match.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DeviceVouchWithdrawalV1 {
    pub withdrawal_id: DeviceVouchWithdrawalId,
    pub statement_id: DeviceVouchId,
    pub profile: ProfileId,
    pub device: VouchedDevice,
    pub withdrawn_at_millis: i64,
    pub reason: WithdrawalReason,
    pub signer: [u8; 32],
    pub signature: [u8; 64],
}

impl DeviceVouchWithdrawalV1 {
    pub fn validate(&self) -> Result<(), VouchCodecError> {
        if self.withdrawal_id.0 == [0; 16]
            || self.statement_id.0 == [0; 16]
            || self.profile.as_uuid().is_nil()
            || self.device.device == [0; 16]
        {
            return Err(VouchCodecError::NilId);
        }
        if self.withdrawn_at_millis <= 0 {
            return Err(VouchCodecError::Time);
        }
        Ok(())
    }

    pub fn signing_bytes(
        &self,
    ) -> Result<[u8; DEVICE_VOUCH_WITHDRAWAL_SIGNING_BYTES], VouchCodecError> {
        self.validate()?;
        let mut bytes = [0u8; DEVICE_VOUCH_WITHDRAWAL_SIGNING_BYTES];
        let mut writer = Writer::new(&mut bytes);
        writer.put(DEVICE_VOUCH_WITHDRAWAL_DOMAIN);
        writer.put(&self.withdrawal_id.0);
        writer.put(&self.statement_id.0);
        writer.put(self.profile.as_uuid().as_bytes());
        writer.device(&self.device);
        writer.put(&self.withdrawn_at_millis.to_be_bytes());
        writer.put(&[self.reason.as_byte()]);
        writer.put(&self.signer);
        writer.finish();
        Ok(bytes)
    }

    pub fn encode(&self) -> Result<[u8; DEVICE_VOUCH_WITHDRAWAL_BYTES], VouchCodecError> {
        let mut bytes = [0u8; DEVICE_VOUCH_WITHDRAWAL_BYTES];
        bytes[..DEVICE_VOUCH_WITHDRAWAL_SIGNING_BYTES].copy_from_slice(&self.signing_bytes()?);
        bytes[DEVICE_VOUCH_WITHDRAWAL_SIGNING_BYTES..].copy_from_slice(&self.signature);
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, VouchCodecError> {
        if bytes.len() != DEVICE_VOUCH_WITHDRAWAL_BYTES {
            return Err(VouchCodecError::Length);
        }
        let mut reader = Reader(bytes);
        if reader.take::<32>() != *DEVICE_VOUCH_WITHDRAWAL_DOMAIN {
            return Err(VouchCodecError::Domain);
        }
        let withdrawal_id = DeviceVouchWithdrawalId(reader.take());
        let statement_id = DeviceVouchId(reader.take());
        let profile = reader.profile();
        let device = reader.device();
        let withdrawn_at_millis = i64::from_be_bytes(reader.take());
        let reason = WithdrawalReason::from_byte(reader.take::<1>()[0])?;
        let record = Self {
            withdrawal_id,
            statement_id,
            profile,
            device,
            withdrawn_at_millis,
            reason,
            signer: reader.take(),
            signature: reader.take(),
        };
        reader.finish();
        record.validate()?;
        Ok(record)
    }

    /// Whether this withdrawal names `statement` and repeats its Profile and
    /// device exactly. Signatures are the verifier's concern, not this one.
    pub fn names(&self, statement: &DeviceVouchV1) -> bool {
        self.statement_id == statement.statement_id
            && self.profile == statement.profile
            && self.device == statement.device
    }
}

/// Fills a fixed buffer front to back; `finish` asserts it was filled exactly,
/// so a layout edit that drifts from the length constants fails loudly.
struct Writer<'a> {
    buffer: &'a mut [u8],
    at: usize,
}

impl<'a> Writer<'a> {
    fn new(buffer: &'a mut [u8]) -> Self {
        Self { buffer, at: 0 }
    }

    fn put(&mut self, bytes: &[u8]) {
        self.buffer[self.at..self.at + bytes.len()].copy_from_slice(bytes);
        self.at += bytes.len();
    }

    fn device(&mut self, device: &VouchedDevice) {
        self.put(&device.device);
        self.put(&device.public_key);
        self.put(&device.endpoint);
    }

    fn finish(self) {
        assert_eq!(self.at, self.buffer.len(), "vouch layout drifted");
    }
}

/// Reads a buffer whose exact length was checked before the first `take`.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> [u8; N] {
        let (head, rest) = self.0.split_at(N);
        self.0 = rest;
        head.try_into().expect("split_at yields N bytes")
    }

    fn profile(&mut self) -> ProfileId {
        ProfileId::from_uuid(uuid::Uuid::from_bytes(self.take()))
    }

    fn device(&mut self) -> VouchedDevice {
        VouchedDevice {
            device: self.take(),
            public_key: self.take(),
            endpoint: self.take(),
        }
    }

    fn finish(self) {
        assert!(self.0.is_empty(), "vouch layout drifted");
    }
}

#[cfg(test)]
mod tests;
