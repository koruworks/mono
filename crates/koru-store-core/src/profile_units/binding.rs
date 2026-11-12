// SPDX-License-Identifier: MPL-2.0

//! The evidence that a device speaks for a Profile, as an immutable claim kept
//! in the Profile's identity unit. A claim is never proof by itself: only
//! `koru-device`'s own-Profile verifier, with trust roots the host hands in,
//! turns one into an answer. No foreign, reset or recovery authorization is
//! implied.
//!
//! Two kinds (amendment 2, part 3):
//!
//! - **Kind 1, device chain.** The Profile's origin device (the anchor), the
//!   acting device, and 0 to [`MAX_PATH_EDGES`] edges of the existing
//!   own-device signed trust journal leading from one to the other. Zero edges
//!   means the actor *is* the origin device.
//! - **Kind 2, account-vouched.** The acting device and the Koru account's
//!   signed statement for it ([`DeviceVouchV1`]), carried exactly as issued and
//!   never re-signed. Only its structure is checked here; the signature is
//!   `koru-device`'s, because this crate holds no cryptography.
//!
//! The codec is fixed-width and canonical: one value has one byte string, and
//! every other byte string is refused with a [`BindingCodecError`]. The
//! evidence id is the blake3 hash of that byte string.
//!
//! **No claim that can never verify is representable.** A reference is built
//! only through its checked constructors or [`BindingReference::decode`], and
//! both refuse a zero-edge chain whose anchor is not exactly its actor, and a
//! statement that names another Profile or device than the reference. This is
//! decided before the format freezes because it cannot be tightened later: the
//! identity unit refuses a whole unit when any retained text fails to decode.
//! `koru-device`'s verifier repeats both checks as defence in depth.
//!
//! | Offset | Size | Field |
//! | --- | --- | --- |
//! | 0 | 28 | `b"koru:own-profile-binding:v2\0"` |
//! | 28 | 1 | kind: 1 device chain, 2 account-vouched |
//! | 29 | 16 | Profile id |
//! | 45 | 80 | actor: device id, signing public key, endpoint id |
//! | 125 | 80 | kind 1: anchor (origin device), same three fields |
//! | 205 | 1 | kind 1: edge count, 0 to 64 |
//! | 206 | 50 each | kind 1: edges (two grant kind bytes, relationship, forward grant, reverse grant) |
//! | 125 | 237 | kind 2: the statement's bytes, exactly as issued |
//!
//! A kind-1 reference is 206 + 50·n bytes and a kind-2 one 362, so no total
//! length is shared and a body offered under the other kind byte is refused by
//! length before any field is read.
//!
//! **Stored format.** This is Profile identity format 2, which has not shipped;
//! the layout replaced the unreleased v1 (an anchor, an actor and 1 to 64 edges,
//! no kind byte) in place. The domain moved to `v2` so no v1 byte string, nor
//! any evidence id computed from one, can be read as a v2 value. There is no v1
//! decoder: no v1 reference was ever released.

use std::fmt;

use crate::profile_units::vouch::{DEVICE_VOUCH_BYTES, DeviceVouchV1, VouchCodecError};
use crate::{Code, Error, ProfileId, Result, collaboration::BindingEvidenceId};

const DOMAIN: &[u8] = b"koru:own-profile-binding:v2\0";
pub const MAX_PATH_EDGES: usize = 64;
const KIND_DEVICE_CHAIN: u8 = 1;
const KIND_ACCOUNT_VOUCHED: u8 = 2;
const IDENTITY_BYTES: usize = 16 + 32 + 32;
/// Domain, kind, Profile and actor: what both kinds begin with.
const HEADER_BYTES: usize = DOMAIN.len() + 1 + 16 + IDENTITY_BYTES;
/// A kind-1 reference with zero edges: the header, the anchor and the count.
const CHAIN_BASE_BYTES: usize = HEADER_BYTES + IDENTITY_BYTES + 1;
const EDGE_BYTES: usize = 2 + 16 * 3;
/// Exact length of every kind-2 reference.
pub const ACCOUNT_VOUCHED_BYTES: usize = HEADER_BYTES + DEVICE_VOUCH_BYTES;
pub const MAX_ENCODED_BYTES: usize = CHAIN_BASE_BYTES + MAX_PATH_EDGES * EDGE_BYTES;

/// Why a binding reference was refused before any signature was looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingCodecError {
    /// Shorter than the header, longer than the largest reference, or not
    /// exactly the length its kind and edge count call for (trailing bytes).
    Length,
    /// The first 28 bytes are not the v2 domain.
    Domain,
    /// The kind byte is neither 1 nor 2.
    Kind,
    /// A kind-1 chain of more than [`MAX_PATH_EDGES`] edges.
    PathTooLong,
    /// An edge's grant kind byte is neither 1 nor 2.
    GrantKind,
    /// The kind-2 body is not a well-formed statement.
    Statement(VouchCodecError),
    /// The storage text is not lowercase hex of a possible reference.
    Storage,
    /// A kind-1 chain with zero edges whose anchor is not exactly its actor
    /// (device id, signing key and endpoint): it claims a device is the origin
    /// device while naming another one.
    OriginIsNotActor,
    /// A kind-2 statement whose Profile or device (device id, signing key,
    /// endpoint) is not the reference's own Profile and actor.
    StatementNamesAnother,
}

impl fmt::Display for BindingCodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Length => f.write_str("binding reference has the wrong length"),
            Self::Domain => f.write_str("binding reference has the wrong domain"),
            Self::Kind => f.write_str("binding reference kind is unknown"),
            Self::PathTooLong => f.write_str("binding reference chain is too long"),
            Self::GrantKind => f.write_str("binding reference grant kind is unknown"),
            Self::Statement(error) => write!(f, "binding reference statement: {error}"),
            Self::Storage => f.write_str("binding reference storage text is malformed"),
            Self::OriginIsNotActor => {
                f.write_str("binding reference names another device as the origin")
            }
            Self::StatementNamesAnother => {
                f.write_str("binding reference statement names another Profile or device")
            }
        }
    }
}

impl std::error::Error for BindingCodecError {}

/// Every codec refusal is, to a Store caller, evidence that is unavailable.
impl From<BindingCodecError> for Error {
    fn from(error: BindingCodecError) -> Self {
        Error::new(Code::VersionUnavailable, error.to_string())
    }
}

/// Only fields covered by the existing signed endpoint binding. Names and
/// creation timestamps are deliberately excluded from the incarnation.
#[derive(
    Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct DeviceIdentity {
    pub device: [u8; 16],
    pub public_key: [u8; 32],
    pub endpoint: [u8; 32],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GrantKind {
    Profile,
    /// Existing own-device all-data trust only, never a new coworker pairing.
    AllData,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EdgeReference {
    pub forward_kind: GrantKind,
    pub reverse_kind: GrantKind,
    pub relationship: [u8; 16],
    pub forward_grant: [u8; 16],
    pub reverse_grant: [u8; 16],
}

/// One claim that `actor` speaks for `profile`, and what it rests on. The
/// fields are private so that only the checked constructors and
/// [`BindingReference::decode`] make one: see the module documentation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BindingReference {
    profile: ProfileId,
    actor: DeviceIdentity,
    basis: BindingBasis,
}

/// The two kinds, without their contents.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BindingKind {
    /// Kind 1: rests on the Profile's origin device.
    DeviceChain,
    /// Kind 2: rests on the account's signed statement.
    AccountVouched,
}

/// What a [`BindingReference`] rests on: its kind.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BindingBasis {
    /// Kind 1. `path` leads from `anchor`, the Profile's origin device, to the
    /// actor; an empty path claims the actor is the origin device, and is
    /// refused unless `anchor` is exactly the actor.
    DeviceChain {
        anchor: DeviceIdentity,
        path: Vec<EdgeReference>,
    },
    /// Kind 2. The account's statement for the actor, which must name the
    /// reference's Profile and exactly its actor. A decoded statement encodes
    /// back to exactly the bytes it was decoded from (the layout is
    /// fixed-width and every byte is a field), so the issued bytes are what
    /// this reference carries and hashes.
    AccountVouched { statement: DeviceVouchV1 },
}

impl BindingReference {
    /// Kind 1. Refuses more than [`MAX_PATH_EDGES`] edges, and an empty path
    /// whose `anchor` is not exactly `actor`.
    pub fn device_chain(
        profile: ProfileId,
        actor: DeviceIdentity,
        anchor: DeviceIdentity,
        path: Vec<EdgeReference>,
    ) -> std::result::Result<Self, BindingCodecError> {
        Self::checked(profile, actor, BindingBasis::DeviceChain { anchor, path })
    }

    /// Kind 2. Refuses a statement that is not well formed, or that names
    /// another Profile or device than `profile` and `actor`.
    pub fn account_vouched(
        profile: ProfileId,
        actor: DeviceIdentity,
        statement: DeviceVouchV1,
    ) -> std::result::Result<Self, BindingCodecError> {
        Self::checked(profile, actor, BindingBasis::AccountVouched { statement })
    }

    fn checked(
        profile: ProfileId,
        actor: DeviceIdentity,
        basis: BindingBasis,
    ) -> std::result::Result<Self, BindingCodecError> {
        let reference = Self {
            profile,
            actor,
            basis,
        };
        reference.validate()?;
        Ok(reference)
    }

    /// Every rule that is not the byte layout itself. Constructors and decode
    /// run it; encode runs it again, so a rule added here holds everywhere.
    fn validate(&self) -> std::result::Result<(), BindingCodecError> {
        match &self.basis {
            BindingBasis::DeviceChain { anchor, path } => {
                if path.len() > MAX_PATH_EDGES {
                    return Err(BindingCodecError::PathTooLong);
                }
                if path.is_empty() && *anchor != self.actor {
                    return Err(BindingCodecError::OriginIsNotActor);
                }
            }
            BindingBasis::AccountVouched { statement } => {
                statement.validate().map_err(BindingCodecError::Statement)?;
                let device = &statement.device;
                if statement.profile != self.profile
                    || device.device != self.actor.device
                    || device.public_key != self.actor.public_key
                    || device.endpoint != self.actor.endpoint
                {
                    return Err(BindingCodecError::StatementNamesAnother);
                }
            }
        }
        Ok(())
    }

    pub fn profile(&self) -> ProfileId {
        self.profile
    }

    pub fn actor(&self) -> DeviceIdentity {
        self.actor
    }

    pub fn basis(&self) -> &BindingBasis {
        &self.basis
    }

    pub fn kind(&self) -> BindingKind {
        match self.basis {
            BindingBasis::DeviceChain { .. } => BindingKind::DeviceChain,
            BindingBasis::AccountVouched { .. } => BindingKind::AccountVouched,
        }
    }

    /// The canonical v2 bytes. The resource bound is checked before
    /// allocating; there is no cap on the number of retained evidence IDs.
    /// A value from a constructor or `decode` always encodes; the rules are
    /// checked again here only as a guard.
    pub fn encode(&self) -> std::result::Result<Vec<u8>, BindingCodecError> {
        self.validate()?;
        let mut bytes = match &self.basis {
            BindingBasis::DeviceChain { path, .. } => {
                Vec::with_capacity(CHAIN_BASE_BYTES + path.len() * EDGE_BYTES)
            }
            BindingBasis::AccountVouched { .. } => Vec::with_capacity(ACCOUNT_VOUCHED_BYTES),
        };
        bytes.extend_from_slice(DOMAIN);
        bytes.push(match self.basis {
            BindingBasis::DeviceChain { .. } => KIND_DEVICE_CHAIN,
            BindingBasis::AccountVouched { .. } => KIND_ACCOUNT_VOUCHED,
        });
        bytes.extend_from_slice(self.profile.as_uuid().as_bytes());
        put_identity(&mut bytes, &self.actor);
        match &self.basis {
            BindingBasis::DeviceChain { anchor, path } => {
                put_identity(&mut bytes, anchor);
                bytes.push(path.len() as u8);
                for edge in path {
                    for kind in [edge.forward_kind, edge.reverse_kind] {
                        bytes.push(match kind {
                            GrantKind::Profile => 1,
                            GrantKind::AllData => 2,
                        });
                    }
                    bytes.extend_from_slice(&edge.relationship);
                    bytes.extend_from_slice(&edge.forward_grant);
                    bytes.extend_from_slice(&edge.reverse_grant);
                }
            }
            BindingBasis::AccountVouched { statement } => {
                bytes.extend_from_slice(&statement.encode().map_err(BindingCodecError::Statement)?);
            }
        }
        Ok(bytes)
    }

    /// Length bounds, then the domain, then the kind, then the exact length
    /// that kind calls for, all before any allocation; then every field.
    pub fn decode(bytes: &[u8]) -> std::result::Result<Self, BindingCodecError> {
        if bytes.len() < HEADER_BYTES || bytes.len() > MAX_ENCODED_BYTES {
            return Err(BindingCodecError::Length);
        }
        if !bytes.starts_with(DOMAIN) {
            return Err(BindingCodecError::Domain);
        }
        let mut cursor = &bytes[DOMAIN.len()..];
        let kind = take::<1>(&mut cursor)?[0];
        match kind {
            KIND_DEVICE_CHAIN => {
                if bytes.len() < CHAIN_BASE_BYTES {
                    return Err(BindingCodecError::Length);
                }
                let count = bytes[CHAIN_BASE_BYTES - 1] as usize;
                if count > MAX_PATH_EDGES {
                    return Err(BindingCodecError::PathTooLong);
                }
                if bytes.len() != CHAIN_BASE_BYTES + count * EDGE_BYTES {
                    return Err(BindingCodecError::Length);
                }
            }
            KIND_ACCOUNT_VOUCHED => {
                if bytes.len() != ACCOUNT_VOUCHED_BYTES {
                    return Err(BindingCodecError::Length);
                }
            }
            _ => return Err(BindingCodecError::Kind),
        }
        let profile = ProfileId::from_uuid(uuid::Uuid::from_bytes(take(&mut cursor)?));
        let actor = identity(&mut cursor)?;
        let basis = if kind == KIND_DEVICE_CHAIN {
            let anchor = identity(&mut cursor)?;
            let count = take::<1>(&mut cursor)?[0] as usize;
            let mut path = Vec::with_capacity(count);
            for _ in 0..count {
                let mut kind = || match take::<1>(&mut cursor)?[0] {
                    1 => Ok(GrantKind::Profile),
                    2 => Ok(GrantKind::AllData),
                    _ => Err(BindingCodecError::GrantKind),
                };
                let forward_kind = kind()?;
                let reverse_kind = kind()?;
                path.push(EdgeReference {
                    forward_kind,
                    reverse_kind,
                    relationship: take(&mut cursor)?,
                    forward_grant: take(&mut cursor)?,
                    reverse_grant: take(&mut cursor)?,
                });
            }
            BindingBasis::DeviceChain { anchor, path }
        } else {
            let statement = DeviceVouchV1::decode(cursor).map_err(BindingCodecError::Statement)?;
            cursor = &[];
            BindingBasis::AccountVouched { statement }
        };
        // Every length was checked exactly above; this guards the layout.
        if !cursor.is_empty() {
            return Err(BindingCodecError::Length);
        }
        Self::checked(profile, actor, basis)
    }

    /// The blake3 hash of the canonical bytes, so the two kinds, and any two
    /// different claims, have different ids.
    pub fn id(&self) -> std::result::Result<BindingEvidenceId, BindingCodecError> {
        Ok(BindingEvidenceId(*blake3::hash(&self.encode()?).as_bytes()))
    }

    pub fn storage(&self) -> std::result::Result<String, BindingCodecError> {
        Ok(hex(&self.encode()?))
    }

    /// Lowercase hex of the canonical bytes; uppercase is refused, so the text
    /// is canonical too.
    pub fn from_storage(text: &str) -> std::result::Result<Self, BindingCodecError> {
        if text.len() > MAX_ENCODED_BYTES * 2 || text.len() % 2 != 0 {
            return Err(BindingCodecError::Storage);
        }
        let mut bytes = Vec::with_capacity(text.len() / 2);
        for pair in text.as_bytes().chunks_exact(2) {
            bytes.push(nibble(pair[0])? * 16 + nibble(pair[1])?);
        }
        Self::decode(&bytes)
    }
}

pub fn evidence_key(id: BindingEvidenceId) -> String {
    hex(&id.0)
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn nibble(byte: u8) -> std::result::Result<u8, BindingCodecError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err(BindingCodecError::Storage),
    }
}
fn take<const N: usize>(cursor: &mut &[u8]) -> std::result::Result<[u8; N], BindingCodecError> {
    let (head, rest) = cursor
        .split_at_checked(N)
        .ok_or(BindingCodecError::Length)?;
    *cursor = rest;
    head.try_into().map_err(|_| BindingCodecError::Length)
}
fn identity(cursor: &mut &[u8]) -> std::result::Result<DeviceIdentity, BindingCodecError> {
    Ok(DeviceIdentity {
        device: take(cursor)?,
        public_key: take(cursor)?,
        endpoint: take(cursor)?,
    })
}
fn put_identity(bytes: &mut Vec<u8>, identity: &DeviceIdentity) {
    bytes.extend_from_slice(&identity.device);
    bytes.extend_from_slice(&identity.public_key);
    bytes.extend_from_slice(&identity.endpoint);
}
fn unavailable() -> Error {
    Error::new(
        Code::VersionUnavailable,
        "own-Profile binding evidence is unavailable",
    )
}

/// This map holds immutable claims, not signed-record copies. All historical
/// insertions for one digest must be identical; a losing overwrite or deletion
/// cannot be hidden by LWW. Signature and anchor validation belongs to the host.
pub(super) fn validate_history(doc: &loro::LoroDoc, profile: ProfileId, schema: i64) -> Result<()> {
    use loro::{ContainerID, ContainerType, JsonMapOp, JsonOpContent, LoroValue, VersionVector};
    // Root containers cannot be deleted. Avoid exporting unrelated legacy/name
    // history when this unit has never had a binding root. An emptied binding
    // map remains a root and still receives the complete deletion audit.
    let LoroValue::Map(roots) = doc.get_deep_value() else {
        return Err(unavailable());
    };
    if !roots.contains_key("binding_references") {
        return Ok(());
    }
    if doc.is_shallow() {
        return Err(unavailable());
    }
    let history = doc
        .export_json_updates_without_peer_compression(&VersionVector::default(), &doc.oplog_vv());
    let mut seen = std::collections::BTreeMap::new();
    for change in history.changes {
        for op in change.ops {
            let ContainerID::Root {
                name,
                container_type,
            } = op.container
            else {
                continue;
            };
            if name.as_str() != "binding_references" {
                continue;
            }
            if schema < 2 || container_type != ContainerType::Map {
                return Err(unavailable());
            }
            let JsonOpContent::Map(JsonMapOp::Insert {
                key,
                value: LoroValue::String(text),
            }) = op.content
            else {
                return Err(unavailable());
            };
            let reference = BindingReference::from_storage(text.as_str())?;
            if reference.profile() != profile
                || evidence_key(reference.id()?) != key.as_str()
                || seen
                    .insert(key, text.clone())
                    .is_some_and(|old| old != text)
            {
                return Err(unavailable());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
pub(super) mod tests;
