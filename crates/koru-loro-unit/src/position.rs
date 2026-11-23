// SPDX-License-Identifier: MPL-2.0

//! A document's semantic position: the digest a bootstrap index entry names
//! for one exact cut of a snapshot.
//!
//! The position is the semantic version vector — `[peer, counter]` pairs,
//! zero counters omitted, peers ascending — spelled as compact JSON and
//! hashed with blake3 under its own domain. It is a function of the version
//! vector alone: equal histories have equal positions whatever bytes carry
//! them, and a rebuilt snapshot with a different version vector is not the
//! same cut.
//!
//! Whether given entries are canonical is not decided here: that rule is the
//! signed format's (`koru_auth_core::governance::check_semantic_version`,
//! because a sealed genesis signs those entries), and Store's
//! `bootstrap::semantic_position` applies it. [`semantic_entries`] always
//! produces canonical entries from a Loro version vector.

use loro::VersionVector;

/// The domain a semantic position is hashed under.
pub const POSITION_DOMAIN: &[u8] = b"koru:workspace-bootstrap-position:v1\0";

/// The semantic entries of a Loro version vector: zero counters omitted,
/// ascending by peer.
pub fn semantic_entries(version: &VersionVector) -> Vec<(u64, i32)> {
    let mut entries: Vec<_> = version
        .iter()
        .filter(|(_, counter)| **counter != 0)
        .map(|(peer, counter)| (*peer, *counter))
        .collect();
    entries.sort_unstable();
    entries
}

/// The position of `entries`: blake3 of the domain and the entries as
/// compact JSON (`[[peer,counter],...]`, the bytes `serde_json` writes for
/// them).
pub fn position_of_entries(entries: &[(u64, i32)]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(POSITION_DOMAIN);
    hasher.update(b"[");
    for (index, (peer, counter)) in entries.iter().enumerate() {
        if index > 0 {
            hasher.update(b",");
        }
        hasher.update(format!("[{peer},{counter}]").as_bytes());
    }
    hasher.update(b"]");
    *hasher.finalize().as_bytes()
}

/// The position of a Loro version vector.
pub fn position_of(version: &VersionVector) -> [u8; 32] {
    position_of_entries(&semantic_entries(version))
}

#[cfg(test)]
mod tests;
