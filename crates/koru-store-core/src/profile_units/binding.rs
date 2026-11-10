// SPDX-License-Identifier: MPL-2.0

//! Immutable locators into the existing own-device signed trust journal.
//! These are claims, never proof by themselves. Only a host's independently
//! trusted own-Profile anchor and exact retained signed records can resolve one.
//! No foreign, zero-hop, reset or recovery authorization is implied.

use crate::{Code, Error, ProfileId, Result, collaboration::BindingEvidenceId};

const DOMAIN: &[u8] = b"koru:own-profile-binding:v1\0";
pub const MAX_PATH_EDGES: usize = 64;
const IDENTITY_BYTES: usize = 16 + 32 + 32;
const HEADER_BYTES: usize = DOMAIN.len() + 16 + IDENTITY_BYTES * 2 + 1;
const EDGE_BYTES: usize = 2 + 16 * 3;
pub const MAX_ENCODED_BYTES: usize = HEADER_BYTES + MAX_PATH_EDGES * EDGE_BYTES;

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

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BindingReference {
    pub profile: ProfileId,
    pub anchor: DeviceIdentity,
    pub actor: DeviceIdentity,
    pub path: Vec<EdgeReference>,
}

impl BindingReference {
    /// Fixed-width canonical v1 codec. Check the resource bound before
    /// allocating; there is no cap on the number of retained evidence IDs.
    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.path.is_empty() || self.path.len() > MAX_PATH_EDGES {
            return Err(unavailable());
        }
        let mut bytes = Vec::with_capacity(HEADER_BYTES + self.path.len() * EDGE_BYTES);
        bytes.extend_from_slice(DOMAIN);
        bytes.extend_from_slice(self.profile.as_uuid().as_bytes());
        for identity in [self.anchor, self.actor] {
            bytes.extend_from_slice(&identity.device);
            bytes.extend_from_slice(&identity.public_key);
            bytes.extend_from_slice(&identity.endpoint);
        }
        bytes.push(self.path.len() as u8);
        for edge in &self.path {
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
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < HEADER_BYTES
            || bytes.len() > MAX_ENCODED_BYTES
            || !bytes.starts_with(DOMAIN)
        {
            return Err(unavailable());
        }
        let count = bytes[HEADER_BYTES - 1] as usize;
        if count == 0 || count > MAX_PATH_EDGES || bytes.len() != HEADER_BYTES + count * EDGE_BYTES
        {
            return Err(unavailable());
        }
        // Count and exact total length were checked before any allocation.
        let mut cursor = &bytes[DOMAIN.len()..];
        let profile = ProfileId::from_uuid(uuid::Uuid::from_bytes(take(&mut cursor)?));
        let anchor = identity(&mut cursor)?;
        let actor = identity(&mut cursor)?;
        cursor = &cursor[1..];
        let mut path = Vec::with_capacity(count);
        for _ in 0..count {
            let mut kind = || match take::<1>(&mut cursor)?[0] {
                1 => Ok(GrantKind::Profile),
                2 => Ok(GrantKind::AllData),
                _ => Err(unavailable()),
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
        Ok(Self {
            profile,
            anchor,
            actor,
            path,
        })
    }

    pub fn id(&self) -> Result<BindingEvidenceId> {
        Ok(BindingEvidenceId(*blake3::hash(&self.encode()?).as_bytes()))
    }

    pub fn storage(&self) -> Result<String> {
        Ok(hex(&self.encode()?))
    }

    pub fn from_storage(text: &str) -> Result<Self> {
        if text.len() > MAX_ENCODED_BYTES * 2 || text.len() % 2 != 0 {
            return Err(unavailable());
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
fn nibble(byte: u8) -> Result<u8> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        _ => Err(unavailable()),
    }
}
fn take<const N: usize>(cursor: &mut &[u8]) -> Result<[u8; N]> {
    let (head, rest) = cursor.split_at_checked(N).ok_or_else(unavailable)?;
    *cursor = rest;
    head.try_into().map_err(|_| unavailable())
}
fn identity(cursor: &mut &[u8]) -> Result<DeviceIdentity> {
    Ok(DeviceIdentity {
        device: take(cursor)?,
        public_key: take(cursor)?,
        endpoint: take(cursor)?,
    })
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
            if reference.profile != profile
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
