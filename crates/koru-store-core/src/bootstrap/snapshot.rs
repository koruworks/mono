// SPDX-License-Identifier: MPL-2.0

//! The one gate every bootstrap snapshot passes through, current content or
//! saved version, before any comparison and before it can become or seed a
//! live document.
//!
//! A fast Loro snapshot import TRUSTS its key-value header: the oplog's `vv`
//! and `fr` entries and the state's own frontier are decoded, not derived
//! from the changes. A sender controls those bytes. Review W9b built a
//! well-formed, checksum-valid snapshot whose `fr` lists its one id twice: it
//! imports cleanly with an equal version vector, Loro then holds a one-entry
//! frontier *map* (an internal shape no honest import produces), `==` against
//! a normal frontier reaches `unreachable!()`, and once that document is live
//! the next remote update panics inside `update_frontiers_on_new_change`,
//! poisons Loro's mutex, and `LoroDoc::drop` panics again: the process aborts.
//!
//! So a sender's snapshot is imported, its header is checked against what
//! Loro itself would hold, and then the document is REBUILT: its changes are
//! exported and imported into a fresh document, so Loro computes the version
//! vector, frontier and state from the changes, and the bytes that are
//! installed are that fresh document's own export. Nothing of the sender's
//! header or state section survives into a live document. Snapshots this
//! Store produced itself (an installed stage read back at the seal, a
//! sender's own rows) take the same checks without the rebuild.
use super::*;
use loro::{ExportMode, Frontiers, ID, LoroDoc, VersionVector};

pub(crate) const NON_NORMAL: &str =
    "a snapshot's header holds a frontier or clock no Loro document holds";
pub(crate) const STATE_DISAGREES: &str =
    "a snapshot's state section disagrees with the state its changes produce";
pub(crate) const LORO_PANIC: &str = "Loro panicked while reading a snapshot";

/// How much of the gate a snapshot takes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Depth {
    /// Bytes another device supplied: check, then rebuild from the changes.
    Rebuild,
    /// Bytes this Store wrote (its own export, or a stage it installed):
    /// the structural checks only, O(state) rather than O(history).
    Structural,
}

/// A document safe to compare and to keep live, with the bytes to install:
/// the fresh export after a rebuild, the input bytes otherwise.
pub(crate) struct Admitted {
    pub doc: LoroDoc,
    pub snapshot: Vec<u8>,
}

/// Owns a document until every check has passed. A Loro panic can leave its
/// internal mutexes poisoned, and dropping such a document while unwinding
/// panics again, which aborts the process; leaking it is the safe failure.
struct Guarded(Option<LoroDoc>);
impl Guarded {
    fn new() -> Self {
        Self(Some(LoroDoc::new()))
    }
    fn doc(&self) -> &LoroDoc {
        self.0.as_ref().expect("held until taken")
    }
    fn take(mut self) -> LoroDoc {
        self.0.take().expect("held until taken")
    }
}
impl Drop for Guarded {
    fn drop(&mut self) {
        if std::thread::panicking() {
            std::mem::forget(self.0.take());
        }
    }
}

/// Normal Loro frontier shapes: none for no ids, a single id for one, a map
/// only for two or more. `Frontiers::eq` reaches `unreachable!()` on any
/// other pairing, so this is checked before anything compares a frontier.
pub(crate) fn normal_frontier(frontier: &Frontiers) -> bool {
    match frontier.len() {
        0 => frontier.as_single().is_none() && frontier.as_map().is_none(),
        1 => frontier.as_single().is_some(),
        _ => frontier.as_map().is_some(),
    }
}

/// The same peers with the same counters, no more and no fewer. Loro's own
/// `VersionVector` equality treats a missing peer as counter zero, so a vector
/// padded with zero-counter peers would compare equal.
pub(crate) fn same_entries(a: &VersionVector, b: &VersionVector) -> bool {
    a.len() == b.len() && a.iter().all(|(peer, counter)| b.get(peer) == Some(counter))
}

pub(crate) fn admit_snapshot(bytes: &[u8], depth: Depth) -> Result<Admitted> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| admit(bytes, depth)))
        .unwrap_or_else(|_| Err(Error::new(Code::CorruptState, LORO_PANIC)))
}

fn non_normal() -> Error {
    Error::new(Code::CorruptState, NON_NORMAL)
}

/// What a fast import trusts from the header, checked against the document.
fn structural(doc: &LoroDoc) -> Result<()> {
    let oplog = doc.oplog_frontiers();
    let state = doc.state_frontiers();
    if !normal_frontier(&oplog) || !normal_frontier(&state) {
        return Err(non_normal());
    }
    let vv = doc.oplog_vv();
    // An exported snapshot is never detached: its state is at its oplog head.
    if oplog.encode() != state.encode() || !same_entries(&vv, &doc.state_vv()) {
        return Err(non_normal());
    }
    // Every header clock entry is backed by its last change and claims
    // nothing past it. Loro writes no zero-counter entry (none appears in
    // merged, forked, checked-out or imported documents).
    for (peer, end) in vv.iter() {
        if *end <= 0
            || doc.get_change(ID::new(*peer, *end - 1)).is_none()
            || doc.get_change(ID::new(*peer, *end)).is_some()
        {
            return Err(non_normal());
        }
    }
    // The header frontier is exactly the heads of those changes.
    if doc.vv_to_frontiers(&vv).encode() != oplog.encode() {
        return Err(non_normal());
    }
    Ok(())
}

fn corrupt<E>(_: E) -> Error {
    Error::bare(Code::CorruptState)
}

fn admit(bytes: &[u8], depth: Depth) -> Result<Admitted> {
    let raw = Guarded::new();
    let status = raw.doc().import(bytes).map_err(corrupt)?;
    if status.pending.is_some() || raw.doc().is_shallow() {
        return Err(Error::bare(Code::VersionUnavailable));
    }
    structural(raw.doc())?;
    if depth == Depth::Structural {
        return Ok(Admitted {
            doc: raw.take(),
            snapshot: bytes.to_vec(),
        });
    }
    let updates = raw
        .doc()
        .export(ExportMode::all_updates())
        .map_err(corrupt)?;
    let fresh = Guarded::new();
    let status = fresh.doc().import(&updates).map_err(corrupt)?;
    if status.pending.is_some()
        || !normal_frontier(&fresh.doc().oplog_frontiers())
        || !same_entries(&fresh.doc().oplog_vv(), &raw.doc().oplog_vv())
        || fresh.doc().oplog_frontiers().encode() != raw.doc().oplog_frontiers().encode()
    {
        return Err(non_normal());
    }
    // The state section is trusted by a fast import; the rebuilt state comes
    // from the changes. A difference visible in the values is a forgery and
    // refuses. (A difference only in rich-text marks is not visible here; the
    // rebuild discards it either way, since only the fresh export is kept.)
    if fresh.doc().get_deep_value() != raw.doc().get_deep_value() {
        return Err(Error::new(Code::CorruptState, STATE_DISAGREES));
    }
    let snapshot = fresh.doc().export(ExportMode::Snapshot).map_err(corrupt)?;
    drop(raw);
    Ok(Admitted {
        doc: fresh.take(),
        snapshot,
    })
}

#[cfg(test)]
pub(super) mod crafted;
#[cfg(test)]
mod tests;
