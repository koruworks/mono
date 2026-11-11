// SPDX-License-Identifier: MPL-2.0

//! The account's statement that a device speaks for a Profile, on the wire:
//! issue one for the calling device, list a Profile's, withdraw one, and
//! remove a device from the account (which withdraws its statements).
//!
//! The records travel as the exact signed bytes, base64url without padding,
//! never as JSON fields a host could re-serialize differently. These types
//! check that the bytes are one well-formed record of the right kind; they do
//! **not** check the signature, which needs the build's keys
//! (`koru_device::vouch::verify_vouch`). A record read here is a claim.

use std::fmt;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use koru_device::vouch::{
    DEVICE_VOUCH_BYTES, DEVICE_VOUCH_WITHDRAWAL_BYTES, DeviceVouchId, DeviceVouchV1,
    DeviceVouchWithdrawalV1,
};
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

use crate::Version1;

/// Most statements, and most withdrawals, one answer carries.
pub const MAX_DEVICE_VOUCH_LIST_ENTRIES: usize = 128;

/// base64url-no-pad length of a 237-byte statement.
const STATEMENT_TEXT_LEN: usize = 316;
/// base64url-no-pad length of a 265-byte withdrawal.
const WITHDRAWAL_TEXT_LEN: usize = 354;

fn decode_exact<const N: usize>(text: &str, expected_len: usize) -> Option<[u8; N]> {
    if text.len() != expected_len {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(text.as_bytes()).ok()?;
    // One spelling per record: a non-canonical trailing character is refused.
    if URL_SAFE_NO_PAD.encode(&bytes) != text {
        return None;
    }
    bytes.try_into().ok()
}

fn bytes_schema(description: &'static str, length: usize) -> Schema {
    schemars::json_schema!({
        "type": "string",
        "minLength": length,
        "maxLength": length,
        "pattern": format!("^[A-Za-z0-9_-]{{{length}}}$"),
        "description": description,
    })
}

/// One `DeviceVouchV1`, exactly as the service signed it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SignedDeviceVouchV1(DeviceVouchV1);

impl SignedDeviceVouchV1 {
    /// Refuses a record that would not encode, so a host cannot send one a
    /// client must refuse.
    pub fn new(record: DeviceVouchV1) -> Option<Self> {
        record.validate().ok().map(|_| Self(record))
    }

    pub fn record(&self) -> &DeviceVouchV1 {
        &self.0
    }

    pub fn to_bytes(&self) -> [u8; DEVICE_VOUCH_BYTES] {
        self.0.encode().expect("validated on construction")
    }
}

impl fmt::Debug for SignedDeviceVouchV1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SignedDeviceVouchV1(<signed-evidence>)")
    }
}

impl Serialize for SignedDeviceVouchV1 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&URL_SAFE_NO_PAD.encode(self.to_bytes()))
    }
}

impl<'de> Deserialize<'de> for SignedDeviceVouchV1 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let bytes = decode_exact::<DEVICE_VOUCH_BYTES>(&text, STATEMENT_TEXT_LEN)
            .ok_or_else(|| de::Error::custom("invalid device vouch encoding"))?;
        DeviceVouchV1::decode(&bytes)
            .map(Self)
            .map_err(|_| de::Error::custom("invalid device vouch record"))
    }
}

impl JsonSchema for SignedDeviceVouchV1 {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("SignedDeviceVouchV1")
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        bytes_schema(
            "The 237 signed bytes of one DeviceVouchV1, base64url without padding. Verify it against the build's device vouch keys before relying on it.",
            STATEMENT_TEXT_LEN,
        )
    }
}

/// One `DeviceVouchWithdrawalV1`, exactly as the service signed it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct SignedDeviceVouchWithdrawalV1(DeviceVouchWithdrawalV1);

impl SignedDeviceVouchWithdrawalV1 {
    pub fn new(record: DeviceVouchWithdrawalV1) -> Option<Self> {
        record.validate().ok().map(|_| Self(record))
    }

    pub fn record(&self) -> &DeviceVouchWithdrawalV1 {
        &self.0
    }

    pub fn to_bytes(&self) -> [u8; DEVICE_VOUCH_WITHDRAWAL_BYTES] {
        self.0.encode().expect("validated on construction")
    }
}

impl fmt::Debug for SignedDeviceVouchWithdrawalV1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SignedDeviceVouchWithdrawalV1(<signed-evidence>)")
    }
}

impl Serialize for SignedDeviceVouchWithdrawalV1 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&URL_SAFE_NO_PAD.encode(self.to_bytes()))
    }
}

impl<'de> Deserialize<'de> for SignedDeviceVouchWithdrawalV1 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let bytes = decode_exact::<DEVICE_VOUCH_WITHDRAWAL_BYTES>(&text, WITHDRAWAL_TEXT_LEN)
            .ok_or_else(|| de::Error::custom("invalid device vouch withdrawal encoding"))?;
        DeviceVouchWithdrawalV1::decode(&bytes)
            .map(Self)
            .map_err(|_| de::Error::custom("invalid device vouch withdrawal record"))
    }
}

impl JsonSchema for SignedDeviceVouchWithdrawalV1 {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("SignedDeviceVouchWithdrawalV1")
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        bytes_schema(
            "The 265 signed bytes of one DeviceVouchWithdrawalV1, base64url without padding. Verify it against the build's device vouch keys before relying on it.",
            WITHDRAWAL_TEXT_LEN,
        )
    }
}

/// A statement id as 32 lowercase hex characters. Never nil.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceVouchStatementIdV1(DeviceVouchId);

impl DeviceVouchStatementIdV1 {
    pub fn new(id: DeviceVouchId) -> Option<Self> {
        (id.0 != [0; 16]).then_some(Self(id))
    }

    pub fn get(self) -> DeviceVouchId {
        self.0
    }

    pub fn parse(text: &str) -> Option<Self> {
        let digits = text.as_bytes();
        if digits.len() != 32 {
            return None;
        }
        let mut id = [0u8; 16];
        for (index, pair) in digits.chunks_exact(2).enumerate() {
            let nibble = |digit: u8| match digit {
                b'0'..=b'9' => Some(digit - b'0'),
                b'a'..=b'f' => Some(digit - b'a' + 10),
                _ => None,
            };
            id[index] = (nibble(pair[0])? << 4) | nibble(pair[1])?;
        }
        Self::new(DeviceVouchId(id))
    }

    pub fn to_text(self) -> String {
        self.0.0.iter().map(|byte| format!("{byte:02x}")).collect()
    }
}

impl fmt::Debug for DeviceVouchStatementIdV1 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeviceVouchStatementIdV1(<redacted>)")
    }
}

impl Serialize for DeviceVouchStatementIdV1 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_text())
    }
}

impl<'de> Deserialize<'de> for DeviceVouchStatementIdV1 {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| de::Error::custom("invalid device vouch statement id"))
    }
}

impl JsonSchema for DeviceVouchStatementIdV1 {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed("DeviceVouchStatementIdV1")
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        schemars::json_schema!({
            "type": "string",
            "minLength": 32,
            "maxLength": 32,
            "pattern": "^[0-9a-f]{32}$",
            "description": "A device vouch statement id: 16 bytes as lowercase hex, never all zero."
        })
    }
}

fn bounded<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    let values = Vec::<T>::deserialize(deserializer)?;
    if values.len() > MAX_DEVICE_VOUCH_LIST_ENTRIES {
        return Err(de::Error::custom("too many device vouch records"));
    }
    Ok(values)
}

/// Ask for this device's statement for the Profile in the path. The device
/// comes from the native device session, never from this body.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IssueDeviceVouchRequestV1 {
    pub version: Version1,
}

/// The live statement for this Profile and device. Asking again answers the
/// same bytes until it is withdrawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeviceVouchResponseV1 {
    pub version: Version1,
    pub statement: SignedDeviceVouchV1,
}

/// One Profile's live statements and its withdrawals, newest first, each list
/// bounded by [`MAX_DEVICE_VOUCH_LIST_ENTRIES`]. A device records each
/// withdrawal into the governance of every shared Workspace the Profile is in.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeviceVouchListResponseV1 {
    pub version: Version1,
    #[serde(deserialize_with = "bounded")]
    #[schemars(length(max = 128))]
    pub statements: Vec<SignedDeviceVouchV1>,
    #[serde(deserialize_with = "bounded")]
    #[schemars(length(max = 128))]
    pub withdrawals: Vec<SignedDeviceVouchWithdrawalV1>,
    /// More exist than either list carries.
    pub truncated: bool,
}

/// Withdraw the live statement of the Profile and device in the path. The id
/// must be that statement's, so a stale screen cannot withdraw a newer one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WithdrawDeviceVouchRequestV1 {
    pub version: Version1,
    pub statement_id: DeviceVouchStatementIdV1,
}

/// The signed withdrawal. Withdrawing an already withdrawn statement answers
/// the withdrawal it already has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeviceVouchWithdrawalResponseV1 {
    pub version: Version1,
    pub withdrawal: SignedDeviceVouchWithdrawalV1,
}

/// Remove the device in the path from the account.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevokeDeviceRequestV1 {
    pub version: Version1,
}

/// The device is revoked. `withdrawals` are the signed withdrawals of every
/// statement it held, so the caller can pass them on at once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevokeDeviceResponseV1 {
    pub version: Version1,
    pub revoked_at_millis: i64,
    #[serde(deserialize_with = "bounded")]
    #[schemars(length(max = 128))]
    pub withdrawals: Vec<SignedDeviceVouchWithdrawalV1>,
}

#[cfg(test)]
mod tests;
