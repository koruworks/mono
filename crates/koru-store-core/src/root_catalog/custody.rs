// SPDX-License-Identifier: MPL-2.0

//! Format-2 Workspace birth evidence. Placement remains mutable/redactable;
//! this seal is local creation custody, never public membership authority.

use super::{
    CatalogUnitRef, CatalogUnitRefusal as Refusal, K_SCHEMA_VERSION, K_UNIT_KIND, K_WORKSPACE_ID,
    R_DELETIONS, R_META, R_PLACEMENT, R_PURGED, R_RESTORES,
};
use crate::{creation::Seal, unit_doc::string};
use loro::{
    ContainerID, ContainerType, JsonMapOp, JsonOpContent, LoroDoc, LoroValue, VersionVector,
};
use std::collections::BTreeSet;

pub(super) const FORMAT: i64 = crate::version::SEALED_WORKSPACE_CATALOG_UNIT_FORMAT_VERSION;
pub(super) const ROOT: &str = "creation";
const KEY: &str = "seal";

pub(super) fn write(doc: &LoroDoc, seal: &Seal) -> Result<(), Refusal> {
    seal.verify().map_err(|_| invalid())?;
    let text = serde_json::to_string(seal).map_err(|_| invalid())?;
    doc.get_map(ROOT)
        .insert(KEY, text)
        .map_err(|_| Refusal::Crdt)?;
    Ok(())
}

pub(super) fn read(doc: &LoroDoc) -> Result<Seal, Refusal> {
    let text = string(&doc.get_map(ROOT), KEY).ok_or_else(invalid)?;
    let seal: Seal = serde_json::from_str(&text).map_err(|_| invalid())?;
    if serde_json::to_string(&seal).map_err(|_| invalid())? != text {
        return Err(invalid());
    }
    seal.verify().map_err(|_| invalid())?;
    Ok(seal)
}

/// Complete retained-history audit; winning LWW values alone cannot establish
/// an immutable seal. The four immutable insertions share the initial change,
/// with no causal predecessors. This cannot graft a seal onto a legacy unit.
pub(super) fn validate(doc: &LoroDoc, unit: CatalogUnitRef) -> Result<(), Refusal> {
    if doc.is_shallow() {
        return Err(invalid());
    }
    let CatalogUnitRef::Workspace { workspace } = unit else {
        return Err(invalid());
    };
    let seal = read(doc)?;
    if seal.allocation.workspace != workspace {
        return Err(invalid());
    }
    let encoded = serde_json::to_string(&seal).map_err(|_| invalid())?;
    let roots = [R_META, ROOT, R_PLACEMENT, R_DELETIONS, R_RESTORES, R_PURGED];
    // Read the actual container store, as the strict activation reader does.
    // Loro's has_container(root) always returns true; get_deep_value hides
    // empty/deleted roots and collapses different types with the same name.
    let LoroValue::Map(containers) = doc.with_state(|state| state.get_all_container_value_flat())
    else {
        return Err(invalid());
    };
    let mut registered = BTreeSet::new();
    for (key, _) in containers.iter() {
        let id: ContainerID = key.as_str().try_into().map_err(|_| invalid())?;
        let ContainerID::Root {
            name,
            container_type: ContainerType::Map,
        } = id
        else {
            return Err(invalid());
        };
        if !roots.contains(&name.as_str()) || !registered.insert(name.to_string()) {
            return Err(invalid());
        }
    }
    let history = doc
        .export_json_updates_without_peer_compression(&VersionVector::default(), &doc.oplog_vv());
    let mut birth = None;
    let mut immutable = BTreeSet::new();
    for change in history.changes {
        for op in change.ops {
            let ContainerID::Root {
                name,
                container_type: ContainerType::Map,
            } = op.container
            else {
                return Err(invalid());
            };
            if !roots.contains(&name.as_str()) {
                return Err(invalid());
            }
            if name.as_str() != R_META && name.as_str() != ROOT {
                continue;
            }
            if change.id.counter != 0 || !change.deps.is_empty() {
                return Err(invalid());
            }
            let id = (change.id.peer, change.id.counter);
            if birth.replace(id).is_some_and(|old| old != id) {
                return Err(invalid());
            }
            let JsonOpContent::Map(JsonMapOp::Insert { key, value }) = op.content else {
                return Err(invalid());
            };
            if !immutable.insert((name.to_string(), key.to_string())) {
                return Err(invalid());
            }
            let expected = match (name.as_str(), key.as_str()) {
                (R_META, K_SCHEMA_VERSION) => LoroValue::I64(FORMAT),
                (R_META, K_UNIT_KIND) => LoroValue::String(unit.kind().as_str().into()),
                (R_META, K_WORKSPACE_ID) => LoroValue::String(workspace.to_storage().into()),
                (ROOT, KEY) => LoroValue::String(encoded.clone().into()),
                _ => return Err(invalid()),
            };
            if value != expected {
                return Err(invalid());
            }
        }
    }
    if immutable.len() != 4 {
        return Err(invalid());
    }
    // Do not require the original placement operation/value here. A scoped
    // export legitimately redacts it when its Profile is hidden after a move.
    Ok(())
}

fn invalid() -> Refusal {
    Refusal::RecordShape {
        path: "creation.seal".into(),
    }
}

/// A winning schema-1 header cannot conceal a sealed lineage or a removed
/// seal. This does not infer custody for legacy roots or retrofit their shape.
pub(super) fn refuse_sealed_history(doc: &LoroDoc) -> Result<(), Refusal> {
    // A shallow schema-1 winner cannot prove that an earlier sealed header was
    // never discarded. Root exchange retains complete history; preserve the
    // bytes on refusal instead of making that ambiguous lineage writable.
    if doc.is_shallow() {
        return Err(invalid());
    }
    let history = doc
        .export_json_updates_without_peer_compression(&VersionVector::default(), &doc.oplog_vv());
    for change in history.changes {
        for op in change.ops {
            let ContainerID::Root { name, .. } = op.container else {
                continue;
            };
            if name.as_str() == ROOT {
                return Err(invalid());
            }
            if name.as_str() == R_META {
                if let JsonOpContent::Map(JsonMapOp::Insert {
                    key,
                    value: LoroValue::I64(version),
                }) = op.content
                {
                    if key.as_str() == K_SCHEMA_VERSION && version >= FORMAT {
                        return Err(invalid());
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
