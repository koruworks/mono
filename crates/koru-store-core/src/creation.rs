// SPDX-License-Identifier: MPL-2.0

//! Local creation custody, not a Profile binding or sharing permission.
//! The supervised Agent allocates fresh resource IDs. These immutable bytes
//! preserve exact retry identity; only current host custody permits publication.

use crate::profile_units::binding::DeviceIdentity;
use crate::{Code, DocumentId, Error, ProfileId, Result, WorkspaceId};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_REQUEST_BYTES: usize = 64 * 1024;

mod publication;
pub use publication::{Basis, Disposition, NewProfile, Publication, Published, RootBasis};

/// Trusted Store preparation, never an HTTP body. The repository commits the
/// initial manifest journal and immutable local seal in one transaction. A
/// replay retains existing bytes rather than applying this candidate again.
#[derive(Clone, Debug)]
pub struct Preparation {
    pub request: Request,
    pub seal: Seal,
    pub manifest: crate::ports::UpdateBatch,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PreparationStatus {
    Prepared,
    Replayed,
}

impl Preparation {
    /// Decode and verify outside the repository writer/current-host fence.
    pub fn validate(&self) -> Result<()> {
        self.validated_manifest().map(|_| ())
    }

    pub(crate) fn validated_manifest(&self) -> Result<crate::manifest::Manifest> {
        self.seal.check_request(&self.request)?;
        let batch = &self.manifest;
        let allocation = &self.seal.allocation;
        if batch.document != allocation.manifest
            || batch.updates.len() != 1
            || batch.origins != [crate::ports::UpdateOrigin::Store]
            || batch.received_at.millis() != allocation.created_at_ms
        {
            return Err(invalid());
        }
        let doc = loro::LoroDoc::new();
        let status = doc
            .import(&batch.updates[0])
            .map_err(|_| Error::bare(Code::CrdtRejected))?;
        let version = loro::VersionVector::decode(&batch.version_vector).map_err(|_| invalid())?;
        let frontiers = loro::Frontiers::decode(&batch.frontiers).map_err(|_| invalid())?;
        if status.pending.is_some()
            || doc.is_shallow()
            || doc.oplog_vv() != version
            || doc.oplog_frontiers() != frontiers
        {
            return Err(Error::bare(Code::CrdtRejected));
        }
        let meta = doc.get_map("meta");
        let allowed = [
            "workspace_id",
            "name",
            "created_at",
            "schema_version",
            "pinned",
            "archived",
            "workspace_deletions",
            "icon",
            "color",
        ];
        if meta.keys().any(|key| !allowed.contains(&key.as_str()))
            || crate::unit_doc::integer(&meta, "created_at") != Some(allocation.created_at_ms)
            || crate::unit_doc::string(&meta, "workspace_id")
                != Some(allocation.workspace.to_storage())
            || !doc.get_tree("documents").nodes().is_empty()
        {
            return Err(invalid());
        }
        for (key, expected) in [
            ("icon", &self.request.intent.workspace.icon),
            ("color", &self.request.intent.workspace.color),
        ] {
            match (meta.get(key), expected) {
                (None, None) => {}
                // Manifest::set_appearance writes explicit Null for None so
                // later replicas can distinguish a cleared value from absence.
                (Some(loro::ValueOrContainer::Value(loro::LoroValue::Null)), None) => {}
                (
                    Some(loro::ValueOrContainer::Value(loro::LoroValue::String(actual))),
                    Some(expected),
                ) if actual.as_str() == expected => {}
                _ => return Err(invalid()),
            }
        }
        let manifest = crate::manifest::Manifest::from_activation_doc(doc)?;
        let fields = &self.request.intent.workspace;
        if manifest.schema_version() != Some(crate::version::CRDT_SCHEMA_VERSION)
            || manifest.workspace_id() != Some(allocation.workspace)
            || manifest.name().as_deref() != Some(fields.name.as_str())
            || manifest.icon() != fields.icon
            || manifest.color() != fields.color
            || !manifest.entries().is_empty()
            || manifest.archived() != Some(false)
            || manifest.pinned() != Some(false)
            || manifest.workspace_deleted_at().is_some()
        {
            return Err(invalid());
        }
        Ok(manifest)
    }
}

/// A host-owned permit for one issued allocation on one live Agent connection.
/// It is not serializable and never derives authority from a caller's seal.
/// Prepare workspace bytes before entering this fence. The only effect under
/// it is the short final catalog transaction (including lifecycle CAS/replay).
/// No Agent, network, vault, proof walk or workspace I/O await belongs here.
pub trait PublicationAuthority: Send + Sync {
    /// Invoke effect exactly once, holding the current-attempt read guard until
    /// it returns. Disconnect/reset takes the corresponding exclusive guard.
    /// Compare the entire allocation to the one this permit was issued for.
    fn with_current(
        &self,
        allocation: &Allocation,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()>;
}

/// Check that a host port actually executed one effect. A provider returning
/// Ok without calling it cannot turn absent publication into a successful ACK.
pub fn publish_once<T>(
    authority: &dyn PublicationAuthority,
    allocation: &Allocation,
    effect: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let mut effect = Some(effect);
    let mut committed = None;
    let mut duplicate = false;
    authority.with_current(allocation, &mut || {
        let Some(run) = effect.take() else {
            duplicate = true;
            return Err(Error::bare(Code::CreationUnavailable));
        };
        committed = Some(run()?);
        Ok(())
    })?;
    if duplicate {
        return Err(Error::bare(Code::CreationUnavailable));
    }
    committed.ok_or_else(|| Error::bare(Code::CreationUnavailable))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Mode {
    LegacyUnsealed,
    RequiredIssuer,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Context {
    pub mode: Mode,
    pub issuer: Option<DeviceIdentity>,
}

/// Caller-retained retry metadata, never evidence of authority by itself.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Retry {
    #[cfg_attr(feature = "schema", schemars(schema_with = "operation_schema"))]
    pub operation: Uuid,
    pub issuer: DeviceIdentity,
}
impl Retry {
    /// Allocate caller retry identity, never a resource or authority identity.
    pub fn fresh(issuer: DeviceIdentity) -> Self {
        Self {
            operation: Uuid::new_v4(),
            issuer,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceFields {
    pub name: String,
    pub icon: Option<String>,
    pub color: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileFields {
    pub name: String,
    pub collaboration_display_name: Option<String>,
    pub locale: String,
    pub purpose: Option<String>,
    pub avatar: Option<String>,
    pub icon: Option<String>,
    pub color: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Intent {
    pub profile: ProfileId,
    /// Some selects Welcome; None creates within an existing local Profile.
    pub welcome: Option<ProfileFields>,
    pub workspace: WorkspaceFields,
}

impl Intent {
    /// Apply existing creation field normalization before pinning the semantic
    /// request. Optional Workspace appearance remains verbatim, as before.
    pub fn normalized(mut self) -> Result<Self> {
        self.workspace.name = crate::model::validate_name(self.workspace.name, "workspace name")?;
        if let Some(profile) = &mut self.welcome {
            profile.name =
                crate::model::validate_name(std::mem::take(&mut profile.name), "profile name")?;
            profile.collaboration_display_name = profile
                .collaboration_display_name
                .take()
                .map(|name| crate::model::validate_name(name, "collaboration display name"))
                .transpose()?;
            for value in [
                &mut profile.purpose,
                &mut profile.avatar,
                &mut profile.icon,
                &mut profile.color,
            ] {
                *value = value
                    .take()
                    .map(|value| value.trim().to_owned())
                    .filter(|value| !value.is_empty());
            }
        }
        self.canonical()?;
        Ok(self)
    }

    /// Stable fixed-order, length-prefixed v1. None and empty are distinct.
    /// HTTP adapters normalize semantic defaults before constructing this value.
    pub fn canonical(&self) -> Result<Vec<u8>> {
        let mut out = REQUEST_DOMAIN.to_vec();
        out.extend_from_slice(self.profile.as_uuid().as_bytes());
        out.push(u8::from(self.welcome.is_some()));
        if let Some(p) = &self.welcome {
            name(&p.name)?;
            if let Some(value) = &p.collaboration_display_name {
                name(value)?;
            }
            string(&mut out, &p.name)?;
            optional(&mut out, &p.collaboration_display_name)?;
            string(&mut out, &p.locale)?;
            for value in [&p.purpose, &p.avatar, &p.icon, &p.color] {
                optional(&mut out, value)?;
            }
        }
        name(&self.workspace.name)?;
        string(&mut out, &self.workspace.name)?;
        optional(&mut out, &self.workspace.icon)?;
        optional(&mut out, &self.workspace.color)?;
        if out.len() > MAX_REQUEST_BYTES {
            return Err(Error::bare(Code::PayloadTooLarge));
        }
        Ok(out)
    }

    pub fn digest(&self) -> Result<[u8; 32]> {
        Ok(*blake3::hash(&self.canonical()?).as_bytes())
    }

    /// The exact inverse of [`Self::canonical`]: the request bytes an issuer
    /// retained, read back. Only bytes that `canonical` would produce again,
    /// byte for byte, are accepted, so every name rule and the size budget
    /// hold for a decoded value exactly as for an encoded one; anything else
    /// is `InvalidRequest` (or `PayloadTooLarge` over the budget). It reads a
    /// request, never proves one: the issuer's seal over its digest does.
    pub fn from_canonical(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_REQUEST_BYTES {
            return Err(Error::bare(Code::PayloadTooLarge));
        }
        let mut cursor = bytes.strip_prefix(REQUEST_DOMAIN).ok_or_else(invalid)?;
        let profile = ProfileId::from_uuid(Uuid::from_bytes(
            take(&mut cursor, 16)?.try_into().map_err(|_| invalid())?,
        ));
        let welcome = if flag(&mut cursor)? {
            Some(ProfileFields {
                name: read_string(&mut cursor)?,
                collaboration_display_name: read_optional(&mut cursor)?,
                locale: read_string(&mut cursor)?,
                purpose: read_optional(&mut cursor)?,
                avatar: read_optional(&mut cursor)?,
                icon: read_optional(&mut cursor)?,
                color: read_optional(&mut cursor)?,
            })
        } else {
            None
        };
        let workspace = WorkspaceFields {
            name: read_string(&mut cursor)?,
            icon: read_optional(&mut cursor)?,
            color: read_optional(&mut cursor)?,
        };
        if !cursor.is_empty() {
            return Err(invalid());
        }
        let intent = Self {
            profile,
            welcome,
            workspace,
        };
        if intent.canonical()? != bytes {
            return Err(invalid());
        }
        Ok(intent)
    }
}

const REQUEST_DOMAIN: &[u8] = b"koru:workspace-creation-request:v1\0";

/// Zero-based offset of the Welcome flag in [`Intent::canonical`] bytes: right
/// after the domain and the Profile id. For a storage prefilter only; a reader
/// still decodes with [`Intent::from_canonical`].
pub const WELCOME_FLAG_OFFSET: usize = REQUEST_DOMAIN.len() + 16;

fn take<'a>(cursor: &mut &'a [u8], count: usize) -> Result<&'a [u8]> {
    let (head, rest) = cursor.split_at_checked(count).ok_or_else(invalid)?;
    *cursor = rest;
    Ok(head)
}

fn flag(cursor: &mut &[u8]) -> Result<bool> {
    match take(cursor, 1)?[0] {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(invalid()),
    }
}

fn read_string(cursor: &mut &[u8]) -> Result<String> {
    let length = u32::from_be_bytes(take(cursor, 4)?.try_into().map_err(|_| invalid())?);
    let bytes = take(cursor, usize::try_from(length).map_err(|_| invalid())?)?;
    String::from_utf8(bytes.to_vec()).map_err(|_| invalid())
}

fn read_optional(cursor: &mut &[u8]) -> Result<Option<String>> {
    flag(cursor)?.then(|| read_string(cursor)).transpose()
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub retry: Retry,
    pub intent: Intent,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Allocation {
    pub operation: Uuid,
    pub issuer: DeviceIdentity,
    pub request_digest: [u8; 32],
    pub workspace: WorkspaceId,
    pub manifest: DocumentId,
    pub placement: Uuid,
    pub created_at_ms: i64,
}

impl Allocation {
    pub fn canonical(&self) -> Result<Vec<u8>> {
        for id in [
            self.workspace.as_uuid(),
            self.manifest.as_uuid(),
            self.placement,
        ] {
            require_v4(id)?;
        }
        if self.workspace.as_uuid() == self.manifest.as_uuid() {
            return Err(invalid());
        }
        let mut out = b"koru:workspace-creation-seal:v1\0".to_vec();
        out.extend_from_slice(self.operation.as_bytes());
        out.extend_from_slice(&self.issuer.device);
        out.extend_from_slice(&self.issuer.public_key);
        out.extend_from_slice(&self.issuer.endpoint);
        out.extend_from_slice(&self.request_digest);
        out.extend_from_slice(self.workspace.as_uuid().as_bytes());
        out.extend_from_slice(self.manifest.as_uuid().as_bytes());
        out.extend_from_slice(self.placement.as_bytes());
        out.extend_from_slice(&self.created_at_ms.to_be_bytes());
        Ok(out)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Seal {
    pub allocation: Allocation,
    pub signature: Vec<u8>,
}

impl Seal {
    /// Authenticity of these bytes only. A self-signed imported seal cannot
    /// establish canonical custody, current issuer authority or Profile trust.
    pub fn verify(&self) -> Result<()> {
        let key =
            VerifyingKey::from_bytes(&self.allocation.issuer.public_key).map_err(|_| invalid())?;
        let signature = Signature::from_slice(&self.signature).map_err(|_| invalid())?;
        key.verify_strict(&self.allocation.canonical()?, &signature)
            .map_err(|_| invalid())
    }

    pub fn check_request(&self, request: &Request) -> Result<()> {
        self.verify()?;
        if self.allocation.operation != request.retry.operation
            || self.allocation.issuer != request.retry.issuer
            || self.allocation.request_digest != request.intent.digest()?
        {
            return Err(Error::bare(Code::IdempotencyConflict));
        }
        Ok(())
    }
}

fn require_v4(id: Uuid) -> Result<()> {
    if id.get_version() != Some(uuid::Version::Random) || id.get_variant() != uuid::Variant::RFC4122
    {
        return Err(invalid());
    }
    Ok(())
}

fn name(value: &str) -> Result<()> {
    if value.len() > MAX_REQUEST_BYTES {
        return Err(Error::bare(Code::PayloadTooLarge));
    }
    if crate::model::validate_name(value.to_owned(), "creation name")? != value {
        return Err(invalid());
    }
    Ok(())
}

fn string(out: &mut Vec<u8>, value: &str) -> Result<()> {
    if value.len().saturating_add(out.len()).saturating_add(4) > MAX_REQUEST_BYTES {
        return Err(Error::bare(Code::PayloadTooLarge));
    }
    let length = u32::try_from(value.len()).map_err(|_| Error::bare(Code::PayloadTooLarge))?;
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(value.as_bytes());
    Ok(())
}

fn optional(out: &mut Vec<u8>, value: &Option<String>) -> Result<()> {
    out.push(u8::from(value.is_some()));
    if let Some(value) = value {
        string(out, value)?;
    }
    Ok(())
}

fn invalid() -> Error {
    Error::bare(Code::InvalidRequest)
}

#[cfg(feature = "schema")]
fn operation_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
    schemars::json_schema!({"type": "string", "format": "uuid"})
}

#[cfg(test)]
mod tests;
