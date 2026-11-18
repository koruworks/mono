// SPDX-License-Identifier: MPL-2.0

//! Strict OCR shape checking and fresh shared values. The tolerant reader is
//! useful for viewing older or partial state, but cannot authorize a Share.
use super::*;
use std::collections::BTreeSet;

impl ReadingDoc {
    /// Every current fingerprint, including entries whose read is unfinished.
    /// Validate known current and retained-generation containers before
    /// extracting anything that could leave this computer.
    pub fn share_values(&self) -> Result<BTreeMap<String, Reading>> {
        if self.doc.is_shallow() {
            return Err(Error::Inconsistent);
        }
        let flat = self
            .doc
            .with_state(|state| state.get_all_container_value_flat());
        let LoroValue::Map(flat) = flat else {
            return Err(Error::Inconsistent);
        };
        for key in flat.keys() {
            let id: loro::ContainerID = key.as_str().try_into().map_err(|_| Error::Inconsistent)?;
            if let loro::ContainerID::Root {
                name,
                container_type,
            } = &id
                && !id.is_mergeable()
                && (name.as_str() != ROOT || *container_type != loro::ContainerType::Map)
            {
                return Err(Error::Inconsistent);
            }
        }
        let root = self.root();
        let mut values = BTreeMap::new();
        for hash in root.keys() {
            if !is_blob_hash(&hash) {
                return Err(Error::InvalidHash);
            }
            let entry = mergeable(&root, &hash)?;
            let generation = get_u32(&entry, key::GENERATION).ok_or(Error::Inconsistent)?;
            let reader = get_string(&entry, key::READER)
                .and_then(ReaderId::parse)
                .ok_or(Error::Inconsistent)?;
            let _ = reader;
            for field in entry.keys() {
                match field.as_str() {
                    key::GENERATION | key::READER => {}
                    key::STATUS
                        if get_string(&entry, &field)
                            .is_some_and(|s| ReadingStatus::parse(&s).is_some()) => {}
                    key::REASON
                        if get_string(&entry, &field)
                            .is_some_and(|s| Reason::parse(&s).is_some()) => {}
                    key::SOURCE
                        if get_string(&entry, &field)
                            .is_some_and(|s| Source::parse(&s).is_some()) => {}
                    key::CONFIDENCE if get_u32(&entry, &field).is_some_and(|n| n <= 100) => {}
                    key::PAGES_DONE if get_u32(&entry, &field).is_some() => {}
                    corrections::CORRECTIONS => {
                        checked_corrections(&entry)?;
                    }
                    name if name.starts_with(key::PAGES_PREFIX) => {
                        let declared = name
                            .strip_prefix(key::PAGES_PREFIX)
                            .and_then(|n| n.parse::<u32>().ok())
                            .ok_or(Error::Inconsistent)?;
                        if name != pages_key(declared) {
                            return Err(Error::Inconsistent);
                        }
                        let pages = mergeable(&entry, name)?;
                        for page in pages.keys() {
                            if page
                                .parse::<u32>()
                                .ok()
                                .is_none_or(|n| n == 0 || n.to_string() != page.as_str())
                                || get_string(&pages, &page).is_none()
                            {
                                return Err(Error::Inconsistent);
                            }
                        }
                    }
                    _ => return Err(Error::Inconsistent),
                }
            }
            mergeable(&entry, &pages_key(generation))?;
            let reading = self.reading(&hash).ok_or(Error::Inconsistent)?;
            if reading.status.map_or(reading.reason.is_some(), |status| {
                !status.admits(reading.reason)
            }) {
                return Err(Error::Inconsistent);
            }
            values.insert(hash.to_string(), reading);
        }
        Ok(values)
    }

    /// Build a separate, deterministic Loro history from the selected current
    /// entries. An unfinished entry preserves its current fields and pages.
    /// Only current correction heads survive, without their old identifiers,
    /// parents or superseded text. Their ordering preserves the chosen head.
    pub fn fresh_shared(peer: u64, values: BTreeMap<String, Reading>) -> Result<ReadingDoc> {
        let fresh = ReadingDoc::new();
        fresh.doc.set_peer_id(peer)?;
        fresh.doc.set_record_timestamp(false);
        for (hash, mut reading) in values {
            let heads = reading.corrections.heads();
            let mut current = BTreeMap::new();
            for (order, id) in heads.into_iter().enumerate() {
                let old = reading
                    .corrections
                    .0
                    .remove(&id)
                    .ok_or(Error::Inconsistent)?;
                current.insert(
                    format!("shared-seed-{order:08}"),
                    CorrectionRevision {
                        parents: BTreeSet::new(),
                        text: old.text,
                    },
                );
            }
            reading.corrections = Corrections(current);
            if reading.status.is_some() {
                fresh.write(&hash, &reading)?;
            } else {
                let entry = fresh.ensure_entry(&hash)?;
                let reader = reading.reader.as_ref().ok_or(Error::Inconsistent)?;
                entry.insert(key::READER, reader.as_str())?;
                entry.insert(key::GENERATION, i64::from(reading.generation))?;
                if let Some(source) = reading.source {
                    entry.insert(key::SOURCE, source.as_str())?;
                }
                if let Some(confidence) = reading.confidence {
                    entry.insert(key::CONFIDENCE, i64::from(confidence))?;
                }
                if let Some(pages_done) = reading.pages_done {
                    entry.insert(key::PAGES_DONE, i64::from(pages_done))?;
                }
                let pages = entry.ensure_mergeable_map(&pages_key(reading.generation))?;
                for (number, text) in reading.pages {
                    pages.insert(&number.to_string(), text.as_str())?;
                }
                corrections::merge(&entry, &reading.corrections)?;
                fresh.doc.commit();
            }
        }
        Ok(fresh)
    }
}

fn mergeable(map: &LoroMap, key: &str) -> Result<LoroMap> {
    use loro::ContainerTrait as _;
    match map.get(key) {
        Some(ValueOrContainer::Container(child)) if child.id().is_mergeable() => {
            child.into_map().map_err(|_| Error::Inconsistent)
        }
        _ => Err(Error::Inconsistent),
    }
}

fn checked_corrections(entry: &LoroMap) -> Result<()> {
    let versions = mergeable(entry, corrections::CORRECTIONS)?;
    let mut graph = BTreeMap::<String, BTreeSet<String>>::new();
    for id in versions.keys() {
        if id.is_empty() || id.len() > 128 {
            return Err(Error::Inconsistent);
        }
        let version = mergeable(&versions, &id)?;
        let parents = mergeable(&version, "parents")?;
        let reset = match version.get("reset") {
            Some(ValueOrContainer::Value(LoroValue::Bool(value))) => value,
            _ => return Err(Error::Inconsistent),
        };
        if version
            .keys()
            .any(|k| !matches!(k.as_str(), "parents" | "reset" | "text"))
            || if reset {
                version.get("text").is_some()
            } else {
                get_string(&version, "text").is_none()
            }
        {
            return Err(Error::Inconsistent);
        }
        let mut edges = BTreeSet::new();
        for parent in parents.keys() {
            if !matches!(
                parents.get(&parent),
                Some(ValueOrContainer::Value(LoroValue::Bool(true)))
            ) {
                return Err(Error::Inconsistent);
            }
            edges.insert(parent.to_string());
        }
        graph.insert(id.to_string(), edges);
    }
    // Topological traversal rejects cycles and dangling parents without
    // walking an attacker-controlled depth on the call stack.
    let mut children = BTreeMap::<String, Vec<String>>::new();
    let mut pending = BTreeMap::<String, usize>::new();
    let mut ready = Vec::new();
    for (id, parents) in &graph {
        if parents.is_empty() {
            ready.push(id.clone());
        }
        pending.insert(id.clone(), parents.len());
        for parent in parents {
            if !graph.contains_key(parent) {
                return Err(Error::Inconsistent);
            }
            children.entry(parent.clone()).or_default().push(id.clone());
        }
    }
    let mut seen = 0;
    while let Some(id) = ready.pop() {
        seen += 1;
        for child in children.remove(&id).unwrap_or_default() {
            let remaining = pending.get_mut(&child).ok_or(Error::Inconsistent)?;
            *remaining -= 1;
            if *remaining == 0 {
                ready.push(child);
            }
        }
    }
    if seen != graph.len() {
        return Err(Error::Inconsistent);
    }
    Ok(())
}
