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
//!
//! **A statement that verifies is still not proof that the account held the
//! Profile.** The service attaches an unattached ProfileId to the first
//! account that asks, so a statement may be accepted only for a ProfileId
//! whose membership already pins the account-anchored kind.
//!
//! Both signed times, a statement's issue time and a withdrawal's withdrawal
//! time, are rounded down by the issuer to the start of their UTC day, so a
//! record does not tell coworkers when its owner signed in; do not assume
//! more precision.

use std::fmt;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use koru_device::vouch::{
    DEVICE_VOUCH_BYTES, DEVICE_VOUCH_WITHDRAWAL_BYTES, DeviceVouchId, DeviceVouchV1,
    DeviceVouchWithdrawalId, DeviceVouchWithdrawalV1,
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

/// One `DeviceVouchV1`, exactly as the service signed it. Even once verified
/// it does not prove the account held the Profile: accept it only for a
/// ProfileId whose membership pins the account-anchored kind.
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

/// A 16-byte id on the wire: 32 lowercase hex characters, never all zero.
macro_rules! hex_id {
    ($(#[$doc:meta])* $name:ident, $inner:ident, $what:literal) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name($inner);

        impl $name {
            pub fn new(id: $inner) -> Option<Self> {
                (id.0 != [0; 16]).then_some(Self(id))
            }

            pub fn get(self) -> $inner {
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
                Self::new($inner(id))
            }

            pub fn to_text(self) -> String {
                self.0.0.iter().map(|byte| format!("{byte:02x}")).collect()
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(concat!(stringify!($name), "(<redacted>)"))
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.to_text())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let text = String::deserialize(deserializer)?;
                Self::parse(&text).ok_or_else(|| de::Error::custom(concat!("invalid ", $what)))
            }
        }

        impl JsonSchema for $name {
            fn schema_name() -> std::borrow::Cow<'static, str> {
                std::borrow::Cow::Borrowed(stringify!($name))
            }

            fn json_schema(_: &mut SchemaGenerator) -> Schema {
                schemars::json_schema!({
                    "type": "string",
                    "minLength": 32,
                    "maxLength": 32,
                    "pattern": "^[0-9a-f]{32}$",
                    "description": concat!("A ", $what, ": 16 bytes as lowercase hex, never all zero.")
                })
            }
        }
    };
}

hex_id!(
    /// A statement id as 32 lowercase hex characters. Never nil.
    DeviceVouchStatementIdV1,
    DeviceVouchId,
    "device vouch statement id"
);
hex_id!(
    /// A withdrawal id as 32 lowercase hex characters. Never nil.
    DeviceVouchWithdrawalIdV1,
    DeviceVouchWithdrawalId,
    "device vouch withdrawal id"
);

/// Where a walk through a Profile's list stopped: the last record a page
/// carried, named by its id. It is echoed back as the `after_kind`
/// (`statement` or `withdrawal`) and `after_id` query values, both or
/// neither. The service resolves the id to the record's position, so the
/// cursor reveals no time.
///
/// It is a position for one walk, not a sync token: a record added during a
/// walk may sort before it, so a device that needs everything walks again
/// from the start rather than resuming an old cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DeviceVouchListCursorV1 {
    Statement {
        statement_id: DeviceVouchStatementIdV1,
    },
    Withdrawal {
        withdrawal_id: DeviceVouchWithdrawalIdV1,
    },
}

impl DeviceVouchListCursorV1 {
    /// The cursor that continues after `statement`.
    pub fn after_statement(statement: &DeviceVouchV1) -> Option<Self> {
        Some(Self::Statement {
            statement_id: DeviceVouchStatementIdV1::new(statement.statement_id)?,
        })
    }

    /// The cursor that continues after `withdrawal`.
    pub fn after_withdrawal(withdrawal: &DeviceVouchWithdrawalV1) -> Option<Self> {
        Some(Self::Withdrawal {
            withdrawal_id: DeviceVouchWithdrawalIdV1::new(withdrawal.withdrawal_id)?,
        })
    }

    /// The `after_kind` and `after_id` query values.
    pub fn query_values(&self) -> (&'static str, String) {
        match self {
            Self::Statement { statement_id } => ("statement", statement_id.to_text()),
            Self::Withdrawal { withdrawal_id } => ("withdrawal", withdrawal_id.to_text()),
        }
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
/// same bytes until it is withdrawn. Its issue time is the start of the UTC
/// day it was issued on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeviceVouchResponseV1 {
    pub version: Version1,
    pub statement: SignedDeviceVouchV1,
}

/// One page of a walk through a Profile's live statements, then its
/// withdrawals.
///
/// The walk is one sequence: every live statement (by issue time, then
/// statement id), then every withdrawal (by the service's internal decision
/// time, then withdrawal id). A page carries at most
/// [`MAX_DEVICE_VOUCH_LIST_ENTRIES`] records in all, continuing after the
/// request's cursor; when the statements run out mid-page the same page goes
/// on with the withdrawals. `next` names the last record carried and is
/// explicitly null on the last page. A device records each withdrawal into
/// the governance of every shared Workspace the Profile is in, so one that
/// needs them all walks to the end.
///
/// **Nothing is omitted.** Every withdrawal on a page is signed: the service
/// signs any it has only decided before answering, and if it cannot, the
/// whole request fails with `server_unavailable` (HTTP 503, retry later), or
/// `capability_unavailable` when it has no signing key at all.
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
    pub next: Option<DeviceVouchListCursorV1>,
}

/// Withdraw the live statement of the Profile and device in the path. The id
/// must be that statement's, so a stale screen cannot withdraw a newer one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WithdrawDeviceVouchRequestV1 {
    pub version: Version1,
    pub statement_id: DeviceVouchStatementIdV1,
}

/// The signed withdrawal. Withdrawing the live statement also revokes the
/// device for this Profile: it cannot obtain another statement until the
/// owner deliberately authorizes it again. Withdrawing an already withdrawn
/// statement answers the withdrawal it already has and changes nothing, so a
/// retry is safe.
///
/// `live_statement_id` is the Profile-and-device pair's live statement after
/// this call, or null when the device no longer speaks for the Profile. It is
/// set only when a stale request named an older statement while a newer one
/// (issued after a re-authorization) is live; it is how a client avoids
/// telling a person "withdrawn" while the device still speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeviceVouchWithdrawalResponseV1 {
    pub version: Version1,
    pub withdrawal: SignedDeviceVouchWithdrawalV1,
    pub live_statement_id: Option<DeviceVouchStatementIdV1>,
}

/// Remove the device in the path from the account.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevokeDeviceRequestV1 {
    pub version: Version1,
}

/// The device is revoked, permanently. `withdrawals` are signed withdrawals
/// of the statements it held, for the Profiles this sign-in can see, so the
/// caller can pass them on at once. (Statements for the account's other
/// Profiles were withdrawn too; they reach members through a device signed
/// in with a sign-in that sees those Profiles.)
///
/// - `truncated`: more withdrawals exist than fit here. Fetch the rest with
///   the list route of each Profile.
/// - `pending_signature`: some withdrawals are recorded but not yet signed
///   (the service could not sign now, or has no signing key). They are not
///   in `withdrawals`; fetch them later with the list route, which signs
///   before answering.
///
/// An empty list with both flags false means the device held no visible
/// statement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevokeDeviceResponseV1 {
    pub version: Version1,
    pub revoked_at_millis: i64,
    #[serde(deserialize_with = "bounded")]
    #[schemars(length(max = 128))]
    pub withdrawals: Vec<SignedDeviceVouchWithdrawalV1>,
    pub truncated: bool,
    pub pending_signature: bool,
}

#[cfg(test)]
mod tests;
