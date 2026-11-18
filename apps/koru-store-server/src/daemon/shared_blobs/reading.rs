// SPDX-License-Identifier: MPL-2.0

use super::*;
use koru_read::{Reading, ReadingDoc};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct KoruReadingSanitizer;

pub(in crate::daemon) fn values(doc: loro::LoroDoc) -> Result<BTreeMap<String, Reading>> {
    if doc.len_ops() > 300_000 {
        return Err(Error::bare(Code::ReadingSourceUnverified));
    }
    let values = ReadingDoc::from_doc(doc)
        .share_values()
        .map_err(|_| Error::bare(Code::ReadingSourceUnverified))?;
    for hash in values.keys() {
        canonical_hash(hash).map_err(|_| Error::bare(Code::ReadingSourceUnverified))?;
    }
    Ok(values)
}

impl ReadingSanitizer for KoruReadingSanitizer {
    fn fresh_reading(
        &self,
        parent: loro::LoroDoc,
        current_hashes: &[String],
        private: loro::LoroDoc,
        seed_peer: u64,
    ) -> Result<loro::LoroDoc> {
        let mut admitted = values(private)?;
        let mut prior = BTreeSet::new();
        admitted.retain(|hash, _| {
            let keep = current_hashes.binary_search(hash).is_ok();
            if !keep {
                prior.insert(hash.clone());
            }
            keep
        });
        if !koru_core::schema::WorkspaceDoc::proves_historical_attachment_references(parent, prior)
        {
            return Err(Error::bare(Code::ReadingSourceUnverified));
        }
        let fresh = ReadingDoc::fresh_shared(seed_peer, admitted)
            .map_err(|_| Error::bare(Code::ReadingSourceUnverified))?;
        Ok(fresh.into_doc())
    }
}
