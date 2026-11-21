// SPDX-License-Identifier: MPL-2.0

//! Store compatibility exports and the Profile unit's complete-history audit.
//! Canonical binding claims and codecs live in `koru-auth-core`; decoding a
//! claim does not establish authority.

pub use koru_auth_core::binding::*;

use crate::{Code, Error, ProfileId, Result};

/// Every codec refusal is, to a Store caller, evidence that is unavailable.
impl From<BindingCodecError> for Error {
    fn from(error: BindingCodecError) -> Self {
        Error::new(Code::VersionUnavailable, error.to_string())
    }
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
