// SPDX-License-Identifier: MPL-2.0

//! Strict current-state audit for initial shared attachment eligibility.
//! Private projection deliberately retains its tolerant behavior.
use super::*;

fn audit_roots(doc: &LoroDoc) -> Result<()> {
    // get_value chooses one preferred container per name and hides conflicting
    // typed roots. Full current container IDs preserve those distinctions.
    // This materializes shallow current values (not history); never reenter doc
    // while the state lock is held. It must precede tolerant typed getters.
    let values = doc.with_state(|state| state.get_all_container_value_flat());
    let LoroValue::Map(values) = values else {
        return Err(StoreError::Malformed("invalid document containers"));
    };
    let mut names = HashSet::new();
    for (key, _) in values.iter() {
        let id: loro::ContainerID = key
            .as_str()
            .try_into()
            .map_err(|_| StoreError::Malformed("invalid document container identity"))?;
        // Mergeable children use structurally encoded Root IDs internally; they
        // are node attribute containers, not independent document roots.
        if id.is_mergeable() {
            continue;
        }
        if let loro::ContainerID::Root {
            name,
            container_type,
        } = id
        {
            let expected = match name.as_str() {
                C_META => loro::ContainerType::Map,
                C_NODES => loro::ContainerType::Tree,
                _ => return Err(StoreError::Malformed("unsupported attachment-source root")),
            };
            if container_type != expected || !names.insert(name.to_string()) {
                return Err(StoreError::Malformed("conflicting attachment-source root"));
            }
        }
    }
    Ok(())
}

impl WorkspaceDoc {
    /// Positive evidence from this parent’s own typed historical state. A
    /// string in dormant metadata or in a different document is no witness.
    /// Exhausted or malformed history cannot authorize dropping a reading.
    /// Takes ownership because checkout detaches and changes the document view.
    pub fn proves_historical_attachment_references(
        doc: LoroDoc,
        mut missing: std::collections::BTreeSet<String>,
    ) -> bool {
        use loro::{ContainerID, ContainerType, Frontiers, ID};
        use std::ops::ControlFlow;

        const MAX_PARENT_OPS: usize = 300_000;
        const MAX_CHANGES: usize = 4_096;
        const MAX_CUTS: usize = 256;
        const MAX_CHECKOUT_WORK: usize = 8_000_000;
        const MAX_AUDIT_NODES: usize = 200_000;

        if missing.is_empty() {
            return true;
        }
        let operations = doc.len_ops();
        if operations > MAX_PARENT_OPS || doc.is_shallow() {
            return false;
        }
        let heads: Vec<_> = doc.oplog_frontiers().iter().collect();
        if heads.len() > MAX_CHANGES {
            return false;
        }
        let mut changes = Vec::new();
        let mut dependency_edges = 0usize;
        if doc
            .travel_change_ancestors(&heads, &mut |change| {
                dependency_edges = dependency_edges.saturating_add(change.deps.iter().count());
                if changes.len() >= MAX_CHANGES || dependency_edges > MAX_CHANGES * 4 {
                    return ControlFlow::Break(());
                }
                changes.push(change);
                ControlFlow::Continue(())
            })
            .is_err()
        {
            return false;
        }
        // No map/tree mutation, no change to typed attachment eligibility.
        let may_change_references = |id, length| {
            doc.get_changed_containers_in(id, length)
                .into_iter()
                .any(|container| {
                    matches!(
                        container,
                        ContainerID::Root {
                            container_type: ContainerType::Map | ContainerType::Tree,
                            ..
                        } | ContainerID::Normal {
                            container_type: ContainerType::Map | ContainerType::Tree,
                            ..
                        }
                    )
                })
        };
        changes.retain(|change| may_change_references(change.id, change.len as usize));

        let mut cuts = 0;
        let mut nodes = 0usize;
        let mut audited = Vec::new();
        let mut audit = |cut: Frontiers| -> Option<bool> {
            if cut.is_empty() || audited.contains(&cut) {
                return Some(false);
            }
            cuts += 1;
            if cuts > MAX_CUTS
                || cuts * operations > MAX_CHECKOUT_WORK
                || doc.checkout(&cut).is_err()
            {
                return None;
            }
            nodes = nodes.saturating_add(doc.get_tree(C_NODES).nodes().len());
            if nodes > MAX_AUDIT_NODES {
                return None;
            }
            if let Ok(references) = Self::audit_attachment_document(doc.clone()) {
                for hash in references {
                    missing.remove(&hash);
                }
            }
            audited.push(cut);
            Some(missing.is_empty())
        };
        for change in &changes {
            let Some(last) = change.id.counter.checked_add(change.len as i32 - 1) else {
                return false;
            };
            for cut in [
                Frontiers::from_id(ID::new(change.id.peer, last)),
                change.deps.clone(),
            ] {
                match audit(cut) {
                    Some(false) => {}
                    found => return found.unwrap_or(false),
                }
            }
        }

        // Loro may merge many commits by one peer into a single change. A
        // typed reference can exist only inside that change. Every candidate
        // below is still a causal prefix, never a guess from raw history text.
        // The whole parent has at most MAX_PARENT_OPS operations; the same
        // audit budgets above govern these prefixes as well as endpoints.
        for change in changes {
            let end = change.id.counter + (change.len as i32 - 1);
            for counter in (change.id.counter..end).rev() {
                let op = ID::new(change.id.peer, counter);
                if may_change_references(op, 1) {
                    match audit(Frontiers::from_id(op)) {
                        Some(false) => {}
                        found => return found.unwrap_or(false),
                    }
                }
            }
        }
        false
    }

    /// Consume an owned immutable document and audit original root identities
    /// before tolerant adoption can obtain same-name typed container handles.
    pub fn audit_attachment_document(doc: LoroDoc) -> Result<Vec<String>> {
        audit_roots(&doc)?;
        Self::adopt(doc)?.attachment_references_after_root_audit()
    }
    /// Audit every raw current node, including the bin, before returning active
    /// blob locators. Does not follow embeds or inspect deleted historical nodes.
    /// The caller owns the immutable, causally complete input and canonical hash
    /// parser. Empty/malformed locators are errors, not an empty eligibility set.
    pub fn strict_attachment_references(&self) -> Result<Vec<String>> {
        audit_roots(&self.doc)?;
        self.attachment_references_after_root_audit()
    }
    fn attachment_references_after_root_audit(&self) -> Result<Vec<String>> {
        if !self.compatibility().writable()
            || self.doc.is_shallow()
            || self
                .doc
                .get_map(C_META)
                .get("system_schema_version")
                .is_some()
            || self
                .doc
                .get_map(C_META)
                .get(K_SCHEMA)
                .is_some_and(|value| as_i64(value).is_none())
        {
            return Err(StoreError::Malformed("unsupported attachment source"));
        }
        let tree = self.nodes();
        let mut identities = HashSet::new();
        let mut references = Vec::new();
        for tid in tree.nodes() {
            if tree
                .is_node_deleted(&tid)
                .map_err(|_| StoreError::Malformed("invalid tree node"))?
            {
                continue;
            }
            let meta = tree.get_meta(tid)?;
            let id = read_node_id(&meta)
                .ok_or(StoreError::Malformed("missing attachment-source node id"))?;
            if !identities.insert(id) {
                return Err(StoreError::Malformed("duplicate attachment-source node id"));
            }
            // Tolerant read_node falls back to Text on invalid locator types.
            for key in [K_EMBED, K_BLOB] {
                if meta
                    .get(key)
                    .is_some_and(|value| as_string(value).is_none())
                {
                    return Err(StoreError::Malformed("invalid attachment locator type"));
                }
            }
            let node = read_node(&meta)?;
            Node::check(node.kind, &node.content)?;
            // Embed takes semantic precedence; a dormant blob field underneath
            // it grants nothing. The referenced other resource is not followed.
            if let Content::Blob { hash, .. } = node.content {
                if hash.0.trim().is_empty() {
                    return Err(StoreError::Malformed("empty attachment locator"));
                }
                references.push(hash.0);
            }
        }
        let (walk, repeats) = self.walk_with_trash_checked()?;
        if !repeats.is_empty()
            || walk.len() != identities.len()
            || walk.iter().any(|(id, _)| !identities.contains(id))
        {
            return Err(StoreError::Malformed("incomplete attachment-source walk"));
        }
        Ok(references)
    }
}

#[cfg(test)]
mod tests;
