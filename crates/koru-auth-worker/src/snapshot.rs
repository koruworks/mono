// SPDX-License-Identifier: MPL-2.0

//! Governance as the snapshot a joining device is sent, in both directions.
//!
//! Auth keeps signed values, not a Loro document. The invitation and
//! bootstrap wire still carries a governance *snapshot* with a matching
//! semantic position, so auth builds one on demand ([`export`]) and reads one
//! it is sent ([`import`]), both through the permanent codec
//! (`koru-governance-codec`) and never a second encoding.
//!
//! **An export is a function of the set it holds, and nothing else.** The
//! snapshot is written by one Loro peer in one canonical order: the genesis
//! header and the Owner's reference, then every other reference in id order,
//! then every fact in id order. No timestamp is recorded. Equal sets give
//! equal bytes and an equal position, on any device, in any process, however
//! the facts arrived. A retry of an issued snapshot can therefore be rebuilt
//! rather than kept, as long as the set has not changed.
//!
//! **The writing peer is derived from the set** ([`export_peer`]). A fixed
//! peer would give two different sets the same operation ids, and, when they
//! hold as many entries, the same version vector and so the same position
//! for different content. A peer that is a digest of the genesis and every
//! id in the set gives different sets different operation ids and different
//! positions, and gives the same set the same ones because they are the
//! same operations.
//!
//! **Exports are independent snapshots, never deltas of one history.** Two
//! exports share no causal history, so a receiver must not merge one into a
//! document built from another. [`import`] never does: it takes the bytes
//! through the hostile-input gate, opens the rebuilt unit, verifies it, and
//! hands back the signed values. What is kept is the values.

use std::fmt;

use koru_auth_core::admission::Digest;
use koru_auth_core::governance::history::MAX_UNIT_BYTES;
use koru_auth_core::governance::{GovernanceError, SignedGenesis};
use koru_auth_core::repository::{Batch, ScopeState};
use koru_governance_codec::{CodecError, GovernanceUnit, ReadError, open_received};
use koru_loro_unit::position::position_of;

use crate::view::View;

/// The domain [`export_peer`] hashes under.
const EXPORT_PEER_DOMAIN: &[u8] = b"koru:auth-governance-export-peer:v1\0";

/// A governance snapshot and the cut it is.
#[derive(Clone, PartialEq, Eq)]
pub struct Exported {
    /// The Loro snapshot, as the codec writes it.
    pub snapshot: Vec<u8>,
    /// The semantic position of that snapshot: what a bootstrap entry names.
    pub position: Digest,
    /// The Loro peer the snapshot was written on.
    pub peer: u64,
}

// The snapshot holds members' names.
impl fmt::Debug for Exported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Exported")
            .field("bytes", &self.snapshot.len())
            .field("peer", &self.peer)
            .finish_non_exhaustive()
    }
}

/// Why a view was not exported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportError {
    /// Only an active governance is sent to anyone: a pending one is not
    /// finalized.
    NotActive,
    /// The snapshot would pass the unit's byte bound, so no device could
    /// read it. A writer checks this before it adds to a governance.
    TooLarge,
    Codec(CodecError),
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotActive => f.write_str("the governance is not active"),
            Self::TooLarge => f.write_str("the governance snapshot exceeds its size bound"),
            Self::Codec(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl std::error::Error for ExportError {}

impl From<CodecError> for ExportError {
    fn from(error: CodecError) -> Self {
        Self::Codec(error)
    }
}

/// The Loro peer a view's export is written on: the first eight bytes of a
/// digest of its genesis id and every reference and fact id, in id order.
/// See the module header for why it is not a constant.
pub fn export_peer(view: &View) -> u64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(EXPORT_PEER_DOMAIN);
    hasher.update(&view.key.genesis.0);
    hasher.update(&(view.references.len() as u64).to_be_bytes());
    for id in view.references.keys() {
        hasher.update(&id.0);
    }
    hasher.update(&(view.facts.len() as u64).to_be_bytes());
    for id in view.facts.keys() {
        hasher.update(&id.0);
    }
    let digest = hasher.finalize();
    let mut peer = [0; 8];
    peer.copy_from_slice(&digest.as_bytes()[..8]);
    // Loro keeps the largest id for itself.
    u64::from_be_bytes(peer) & (u64::MAX >> 1)
}

/// Build `view`'s governance as a snapshot and its position.
///
/// The unit is audited and its pins verified again as built, so a snapshot
/// that leaves here is one every reader accepts.
pub fn export(view: &View) -> Result<Exported, ExportError> {
    if view.state != ScopeState::Active {
        return Err(ExportError::NotActive);
    }
    let owner = view
        .references
        .get(&view.genesis.body.basis.actor.binding)
        .ok_or(CodecError::Governance(GovernanceError::Refused))?;
    let peer = export_peer(view);
    let unit = GovernanceUnit::fresh(&view.genesis, Some(owner), peer)?;
    for reference in view.references.values() {
        unit.insert_reference(reference)?;
    }
    for fact in view.facts.values() {
        unit.insert_fact(fact)?;
    }
    unit.commit();
    unit.audit()?;
    unit.verify_pins()?;
    let snapshot = unit.snapshot()?;
    if snapshot.len() > MAX_UNIT_BYTES {
        return Err(ExportError::TooLarge);
    }
    Ok(Exported {
        position: Digest(position_of(&unit.version())),
        snapshot,
        peer,
    })
}

/// A governance snapshot another device sent, read and verified.
#[derive(Clone, PartialEq, Eq)]
pub struct Imported {
    /// Every reference and fact the snapshot held: what to install or
    /// accept. Verified as a whole history; not yet decided against what
    /// this device holds.
    pub batch: Batch,
    /// The semantic position the snapshot was at. A bootstrap entry names
    /// one; the caller compares.
    pub position: Digest,
}

// The batch holds members' names.
impl fmt::Debug for Imported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Imported")
            .field("facts", &self.batch.facts.len())
            .field("references", &self.batch.references.len())
            .finish_non_exhaustive()
    }
}

/// Read a snapshot another device sent for `genesis`: the hostile-input
/// gate's rebuild, the codec's complete-history audit, and the whole
/// verification (pins, causal history, signatures). The input bytes are
/// never decoded directly and never kept.
///
/// `genesis` is the one the caller's admission context names; a snapshot of
/// any other governance refuses.
pub fn import(bytes: &[u8], genesis: &SignedGenesis) -> Result<Imported, ReadError> {
    let (unit, _rebuilt) = open_received(bytes, genesis)?;
    let position = Digest(position_of(&unit.version()));
    let references = unit.references().map_err(ReadError::Codec)?;
    let facts = unit.facts().map_err(ReadError::Codec)?;
    Ok(Imported {
        batch: Batch {
            references: references.into_values().collect(),
            facts: facts.into_values().collect(),
        },
        position,
    })
}

#[cfg(test)]
mod tests;
