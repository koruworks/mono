// SPDX-License-Identifier: MPL-2.0

//! Strict schema-1 sharing audit. Private readers remain tolerant. No typed
//! getter, import, tag folding or document mutation is performed by this reader.
use super::*;
use loro::{ContainerID, ContainerType, LoroMapValue};

fn malformed() -> StoreError {
    StoreError::Malformed("unsupported or malformed system attachment source")
}
fn require(valid: bool) -> Result<()> {
    if valid { Ok(()) } else { Err(malformed()) }
}
fn text(value: &LoroValue) -> Result<&str> {
    match value {
        LoroValue::String(value) => Ok(value.as_str()),
        _ => Err(malformed()),
    }
}
fn integer(value: &LoroValue) -> Result<()> {
    require(matches!(value, LoroValue::I64(_)))
}
fn boolean(value: &LoroValue) -> Result<()> {
    require(matches!(value, LoroValue::Bool(_)))
}
fn present(value: &LoroValue) -> Result<()> {
    require(matches!(value, LoroValue::Bool(true)))
}
fn generation(key: &str) -> Result<()> {
    require(key.parse::<u64>().is_ok())
}
fn known_bucket(value: &str) -> bool {
    Bucket::ALL
        .into_iter()
        .any(|bucket| bucket.as_str() == value)
}
fn coverage(value: &LoroValue) -> Result<()> {
    let LoroValue::Binary(bytes) = value else {
        return Err(malformed());
    };
    let version = loro::VersionVector::decode(bytes).map_err(|_| malformed())?;
    require(version.iter().all(|(_, counter)| *counter >= 0))
}

/// The flat state API exposes raw binary mergeable markers. Decode their exact
/// parent/key-bound meaning with Loro's codec, only in this owned value view.
/// An active deterministic map can be empty without materialized child state.
/// Neither deriving that empty value nor translating a marker touches the doc.
fn visible_maps(mut containers: LoroMapValue) -> Result<LoroMapValue> {
    let mut empty_maps = Vec::new();
    for (name, value) in containers.make_mut().iter_mut() {
        let parent = ContainerID::try_from(name.as_str()).map_err(|_| malformed())?;
        if parent.container_type() != ContainerType::Map {
            continue;
        }
        let LoroValue::Map(row) = value else {
            continue;
        };
        for (key, value) in row.make_mut().iter_mut() {
            if let Some(kind) = loro_common::parse_mergeable_marker(&parent, key, value) {
                let child = ContainerID::new_mergeable(&parent, key, kind);
                if kind == ContainerType::Map {
                    empty_maps.push(child.to_string());
                }
                *value = LoroValue::Container(child);
            }
        }
    }
    for child in empty_maps {
        containers
            .make_mut()
            .entry(child)
            .or_insert_with(|| LoroValue::Map(HashMap::<String, LoroValue>::new().into()));
    }
    Ok(containers)
}

/// Flat current values retain every full container identity, including
/// conflicting typed roots. Following existing map IDs never registers a root.
struct Audit<'a> {
    containers: &'a LoroMapValue,
}
impl<'a> Audit<'a> {
    fn map(&self, value: &'a LoroValue) -> Result<&'a LoroMapValue> {
        let LoroValue::Container(id) = value else {
            return Err(malformed());
        };
        if id.container_type() != ContainerType::Map {
            return Err(malformed());
        }
        match self.containers.get(&id.to_string()) {
            Some(LoroValue::Map(value)) => Ok(value),
            _ => Err(malformed()),
        }
    }
    fn definition(&self, row: &LoroMapValue) -> Result<()> {
        require(row.contains_key(K_DEF_KEY) && row.contains_key(K_DEF_TYPE))?;
        for (key, value) in row.iter() {
            match key.as_str() {
                K_DEF_KEY | K_DEF_LABEL => {
                    text(value)?;
                }
                K_DEF_TYPE => require(ValueType::parse(text(value)?).is_some())?,
                K_DEF_CARDINALITY => require(Cardinality::parse(text(value)?).is_some())?,
                K_DEF_SCOPE => require(AttributeScope::parse(text(value)?).is_some())?,
                K_DEF_FILTERABLE | K_DEF_SORTABLE | K_DEF_GROUPABLE => boolean(value)?,
                K_DEF_OPTIONS => {
                    let LoroValue::List(options) = value else {
                        return Err(malformed());
                    };
                    for option in options.iter() {
                        text(option)?;
                    }
                }
                _ => return Err(malformed()),
            }
        }
        Ok(())
    }
    fn tag(&self, row: &LoroMapValue) -> Result<()> {
        for (key, value) in row.iter() {
            match key.as_str() {
                K_TAG_NAME | K_TAG_COLOR => {
                    text(value)?;
                }
                K_TAG_CREATED => integer(value)?,
                K_TAG_ALIAS => require(TagId::parse(text(value)?).is_some())?,
                _ => return Err(malformed()),
            }
        }
        // Missing targets and reciprocal aliases are valid concurrent state.
        Ok(())
    }
    fn page(&self, row: &'a LoroMapValue, list: bool) -> Result<()> {
        for (key, value) in row.iter() {
            match key.as_str() {
                K_LIST_NAME | K_LIST_COLOR if list => {
                    text(value)?;
                }
                K_LIST_CREATED | K_LIST_ORDER | K_LIST_DELETED if list => integer(value)?,
                K_PAGE_NOTE => boolean(value)?,
                K_PAGE_FILES => {
                    for (id, at) in self.map(value)?.iter() {
                        require(DocumentId::parse(id).is_some())?;
                        integer(at)?;
                    }
                    // Document links are not blob references. Never resolve them.
                }
                K_PAGE_GENS | K_PAGE_OVERRIDE | K_PAGE_FROZEN => {
                    self.page_values(key, value)?;
                }
                K_PAGE_DELETIONS | K_PAGE_RECOVERS | K_PAGE_KEEPS | K_PAGE_UNCOVERED => {
                    self.events(key, value)?;
                }
                _ => return Err(malformed()),
            }
        }
        Ok(())
    }
    fn page_values(&self, field: &str, value: &'a LoroValue) -> Result<()> {
        for (key, value) in self.map(value)?.iter() {
            generation(key)?;
            match field {
                K_PAGE_GENS => present(value)?,
                K_PAGE_OVERRIDE => {
                    text(value)?;
                }
                K_PAGE_FROZEN => {
                    let LoroValue::Map(frozen) = value else {
                        return Err(malformed());
                    };
                    require(frozen.len() == 2)?;
                    let kind = text(frozen.get(F_FROZEN_KIND).ok_or_else(malformed)?)?;
                    let title = text(frozen.get(F_FROZEN_VALUE).ok_or_else(malformed)?)?;
                    require(kind == FROZEN_TEXT || (kind == FROZEN_BUCKET && known_bucket(title)))?;
                }
                _ => return Err(malformed()),
            }
        }
        Ok(())
    }
    fn events(&self, field: &str, value: &'a LoroValue) -> Result<()> {
        for (key, value) in self.map(value)?.iter() {
            generation(key)?;
            for (key, value) in self.map(value)?.iter() {
                match field {
                    K_PAGE_RECOVERS => {
                        require(parse_replica_event(key).is_some())?;
                        present(value)?;
                    }
                    K_PAGE_UNCOVERED => {
                        require(parse_replica_event(key).is_some())?;
                        coverage(value)?;
                    }
                    K_PAGE_DELETIONS => {
                        require(parse_event(key).is_some())?;
                        let fields = self.map(value)?;
                        require(fields.len() == 2)?;
                        coverage(fields.get(F_COVERS).ok_or_else(malformed)?)?;
                        integer(fields.get(F_DELETED_MS).ok_or_else(malformed)?)?;
                    }
                    K_PAGE_KEEPS => {
                        require(parse_event(key).is_some())?;
                        for (key, value) in self.map(value)?.iter() {
                            require(parse_decision(key).is_some())?;
                            let fields = self.map(value)?;
                            require(fields.len() == 2)?;
                            require(
                                u64::from_str_radix(
                                    text(fields.get(F_KEEP_REPLICA).ok_or_else(malformed)?)?,
                                    16,
                                )
                                .is_ok(),
                            )?;
                            coverage(fields.get(F_COVERS).ok_or_else(malformed)?)?;
                        }
                    }
                    _ => return Err(malformed()),
                }
            }
        }
        Ok(())
    }
}

impl SystemDoc {
    /// A complete supported SystemDoc has no direct blob fields. Page-file
    /// links name other documents and confer no eligibility on their bytes.
    /// This audit is pure even for a meta-only document and concurrent aliases.
    pub fn audit_attachment_document(doc: LoroDoc) -> Result<Vec<String>> {
        require(!doc.is_shallow())?;
        let flat = doc.with_state(|state| state.get_all_container_value_flat());
        let LoroValue::Map(containers) = flat else {
            return Err(malformed());
        };
        let containers = visible_maps(containers)?;
        let audit = Audit {
            containers: &containers,
        };
        let mut roots = BTreeMap::new();
        for (key, value) in containers.iter() {
            let id = ContainerID::try_from(key.as_str()).map_err(|_| malformed())?;
            if id.is_mergeable() {
                continue;
            }
            if let ContainerID::Root {
                name,
                container_type,
            } = id
            {
                require(container_type == ContainerType::Map)?;
                require(matches!(
                    name.as_str(),
                    C_META | C_DEFINITIONS | C_TAGS | C_LISTS | C_PAGES | C_DICTIONARY
                ))?;
                let LoroValue::Map(value) = value else {
                    return Err(malformed());
                };
                require(roots.insert(name.to_string(), value).is_none())?;
            }
        }
        let meta = roots.get(C_META).ok_or_else(malformed)?;
        require(meta.get(K_SYSTEM_SCHEMA) == Some(&LoroValue::I64(SYSTEM_SCHEMA_VERSION)))?;
        for (key, value) in meta.iter() {
            match key.as_str() {
                K_SYSTEM_SCHEMA => {}
                K_DEFAULT_TIMEZONE => require(TimeZoneName::parse(text(value)?).is_some())?,
                _ => return Err(malformed()),
            }
        }
        for (name, root) in roots {
            for (key, value) in root.iter() {
                match name.as_str() {
                    C_META => {}
                    C_DEFINITIONS => audit.definition(audit.map(value)?)?,
                    C_TAGS => {
                        require(TagId::parse(key).is_some())?;
                        audit.tag(audit.map(value)?)?;
                    }
                    C_LISTS => {
                        require(ListId::parse(key).is_some())?;
                        audit.page(audit.map(value)?, true)?;
                    }
                    C_PAGES => {
                        require(known_bucket(key))?;
                        audit.page(audit.map(value)?, false)?;
                    }
                    C_DICTIONARY => {
                        for (_, word) in audit.map(value)?.iter() {
                            present(word)?;
                        }
                    }
                    _ => return Err(malformed()),
                }
            }
        }
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests;
