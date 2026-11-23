// SPDX-License-Identifier: MPL-2.0

//! The one gate every received Loro snapshot passes through — a shared
//! workspace's governance unit, its manifest and content, current or a saved
//! version, and a collaborator's live edits — before any comparison and before
//! it can become or seed a live document. Generic over what the document
//! holds: it bounds and rebuilds Loro bytes; what a governance unit must hold
//! is `koru-governance-codec`'s audit, which runs on what this returns.
//!
//! Store's bootstrap, live sessions and private backup use this same
//! implementation (`koru_store_core::bootstrap::snapshot` maps a
//! [`GateError`] to the code each of its callers reports).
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
//! The entry points distinguish the source and use of the bytes:
//! - [`admit_received`]: bytes another device sent. Imported, bounded,
//!   checked, then REBUILT: the changes are imported into a fresh document so
//!   Loro computes the clocks and state itself, and only that fresh export is
//!   returned to be installed.
//! - [`admit_private_backup`]: rebuilt the same way, allowing the empty named
//!   root registrations an honest local snapshot can contain outside the oplog.
//! - [`read_own`]: bytes the holder wrote itself (a stage it installed, its
//!   own rows, including rows an earlier bundle import wrote). Imported,
//!   bounded, checked and fully decoded inside the guard, so a malformed state
//!   section is refused here instead of panicking on a later read. Read-only:
//!   it returns a document, never bytes to install.
//! - [`admit_received_updates`]: edits another device sent for a document the
//!   holder trusts.
//!
//! All run on a thread with a known, generous stack, under `catch_unwind`,
//! holding documents that are leaked rather than dropped while unwinding.
use loro::{ContainerID, ExportMode, Frontiers, ID, LoroDoc, LoroValue, VersionVector};
use std::collections::{HashMap, HashSet};
use std::fmt;

pub const NON_NORMAL: &str = "a snapshot's header holds a frontier or clock no Loro document holds";
pub const STATE_DISAGREES: &str =
    "a snapshot's state section disagrees with the state its changes produce";
pub const LORO_PANIC: &str = "Loro panicked while reading a snapshot";
pub const TOO_MANY_PEERS: &str = "a document has more editing replicas than a Join accepts";
pub const TOO_MANY_CHANGES: &str = "a document has more changes than a Join accepts";
pub const TOO_MANY_OPS: &str = "a document has more operations than a Join accepts";
pub const TOO_LARGE: &str = "a document decodes to more content than a Join accepts";
pub const TOO_DEEP: &str = "a document nests containers or values deeper than a Join accepts";

/// Why the gate refused. Store maps each to the code its caller reports:
/// `Refused` to `CorruptState` with the detail, `Undecodable` to a bare
/// `CorruptState`, `Incomplete` to a bare `VersionUnavailable` and `NoThread`
/// to a bare `StorageFailed`, before each entry point's own policy (a
/// received snapshot's refusal is the sender's, `CrdtRejected`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateError {
    /// The bytes break a rule this gate checks; the detail is one of the
    /// constants above and names which.
    Refused(&'static str),
    /// Loro could not decode, import or export the bytes.
    Undecodable,
    /// The bytes need causal ancestors they do not carry, or are a shallow
    /// snapshot: there is no complete history to rebuild.
    Incomplete,
    /// The gate's own thread could not be started.
    NoThread,
}

impl GateError {
    /// The detail a refusal names; empty for the others.
    pub fn detail(self) -> &'static str {
        match self {
            Self::Refused(detail) => detail,
            _ => "",
        }
    }
}

impl fmt::Display for GateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(detail) => f.write_str(detail),
            Self::Undecodable => f.write_str("the bytes are not a readable Loro document"),
            Self::Incomplete => f.write_str("the document's history is incomplete"),
            Self::NoThread => f.write_str("the snapshot gate's thread could not start"),
        }
    }
}

impl std::error::Error for GateError {}

/// Bounds on what one received document may make the gate hold and do,
/// checked on the imported header before the rebuild (peers, operations,
/// changes) and on the decoded state before any comparison (size, nesting).
///
/// Measured on Loro 1.13.9 through the gate's own steps, each in a fresh
/// process (time; peak working set; the times at the peer and change bounds
/// are this gate's own, from received_gate_at_each_real_bound):
///
/// | Document | Peers | Ops | Changes | Decoded | Nesting | Gate |
/// | --- | --- | --- | --- | --- | --- | --- |
/// | page, 200,000 keystrokes by 4 people, interleaved, new peer per session | 104 | 200 k | 10 k | 0.15 MB | 2 | 0.11 s, 52 MiB |
/// | table, 5,000 rows x 8 text cells | 1 | 801 k | 399 | 12 MB | 2 | 1.1 s, 342 MiB |
/// | canvas, 2,000 shapes moved 50 times | 1 | 204 k | 156 | 0.5 MB | 1 | 0.11 s, 55 MiB |
/// | 2,000 editing sessions | 2,000 | 40 k | 2,000 | 40 kB | 0 | 0.06 s, 17 MiB |
///
/// And at each bound, built to be as costly as the bound allows:
///
/// | At the bound | Gate |
/// | --- | --- |
/// | 16,384 peers, one change each (cost grows with peers squared) | 3.1 s, 92 MiB |
/// | 100,000 one-character changes from 1,000 alternating peers | 2.7 s, 270 MiB |
/// | 1.95 M operations as a 12,000-row table (container-heavy) | 2.8 s, 792 MiB |
/// | 2 M operations as one insert | 0.02 s, 25 MiB |
/// | one map write decoding to 32 MiB | 0.17 s, 264 MiB |
///
/// The honest margins are not all wide: a table of about 12,500 rows of 8
/// cells reaches the operation bound, and one of about 13,000 the size bound.
/// Peers accrue one per editing session of the app (its editor replica has no
/// durable peer), which is why that bound is the widest.
pub struct Limits {
    pub peers: usize,
    pub changes: usize,
    pub ops: u64,
    /// Decoded state, counted as string and binary bytes plus 16 bytes per
    /// value and per collection entry.
    pub decoded: u64,
    /// Container nesting (a container inside a container) and value nesting
    /// (a list or map value inside another), each bounded before anything
    /// walks the document recursively.
    pub nesting: usize,
    /// Tree depth (a node under a node). Loro builds a tree's value and
    /// exports a tree by recursing once per level, in the gate and whenever
    /// the Store later checkpoints the document on an ordinary thread.
    pub tree_depth: usize,
}
pub const LIMITS: Limits = Limits {
    peers: 16_384,
    changes: 100_000,
    ops: 2_000_000,
    decoded: 32 << 20,
    // Koru's own documents nest two levels (tree, node metadata, text) and
    // their values five; see the server's nesting measurement test.
    nesting: 64,
    // A page outlined 40 levels deep measures 40; see the server's test.
    tree_depth: 1_024,
};
/// The gate's own thread stack. Loro recurses per nesting level in places
/// this gate does not control (deep values, value drops); far below the
/// bound above that needs well under 1 MiB, and this leaves ample margin.
const GATE_STACK: usize = 64 << 20;

/// A received document made safe: the fresh rebuild, and its export, which
/// is the only thing installed.
pub struct Admitted {
    pub doc: LoroDoc,
    pub snapshot: Vec<u8>,
}

/// Owns a document until every check has passed. A Loro panic can leave its
/// internal mutexes poisoned, and dropping such a document while unwinding
/// panics again, which aborts the process; leaking it is the safe failure.
/// A panic after the bounds leaks documents inside them: about 150 MiB at
/// worst (a container-heavy table at the operation and size bounds, imported
/// and decoded). The one exception is a panic inside the first import itself,
/// before the bounds can be read: it leaks a document holding about the
/// snapshot's own bytes, which Loro decodes lazily.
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
    /// Refusals for nesting keep the document rather than drop it: dropping a
    /// deeply nested value recurses, and the refusal is what found it deep.
    fn leak(mut self) {
        std::mem::forget(self.0.take());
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
pub fn normal_frontier(frontier: &Frontiers) -> bool {
    match frontier.len() {
        0 => frontier.as_single().is_none() && frontier.as_map().is_none(),
        1 => frontier.as_single().is_some(),
        _ => frontier.as_map().is_some(),
    }
}

/// The same peers with the same counters, no more and no fewer. Loro's own
/// `VersionVector` equality treats a missing peer as counter zero, so a vector
/// padded with zero-counter peers would compare equal.
pub fn same_entries(a: &VersionVector, b: &VersionVector) -> bool {
    a.len() == b.len() && a.iter().all(|(peer, counter)| b.get(peer) == Some(counter))
}

/// Bytes another device sent. Returns the rebuilt document and its export.
pub fn admit_received(bytes: &[u8]) -> Result<Admitted, GateError> {
    on_gate_thread(|| received(bytes, &LIMITS))
}

/// A private backup can contain an empty root registered by a local read.
/// That root has no operations to replay. Compare all persisted content and
/// clocks exactly, but treat an unused top-level empty root as absent.
pub fn admit_private_backup(bytes: &[u8]) -> Result<Admitted, GateError> {
    on_gate_thread(|| received_with_empty_roots(bytes, &LIMITS, true))
}

/// Bytes the holder wrote itself, for reading and comparing only. Never bytes
/// another device sent: those take [`admit_received`], whose rebuild is what
/// makes a document safe to keep live.
pub fn read_own(bytes: &[u8]) -> Result<LoroDoc, GateError> {
    on_gate_thread(|| {
        let raw = checked_import(bytes, &LIMITS)?;
        if let Err(refusal) = state_of(raw.doc(), &LIMITS) {
            return Err(leaking(refusal, raw));
        }
        // Reading every root type registers the absent ones in that
        // document; hand back an unprobed import of the same checked bytes.
        drop(raw);
        let clean = Guarded::new();
        clean.doc().import(bytes).map_err(corrupt)?;
        Ok(clean.take())
    })
}

/// A nesting refusal leaks its document rather than drop it (see
/// [`Guarded::leak`]); every other refusal drops it as usual.
fn leaking(refusal: GateError, doc: Guarded) -> GateError {
    if refusal == GateError::Refused(TOO_DEEP) {
        doc.leak();
    }
    refusal
}
fn refuse(detail: &'static str) -> GateError {
    GateError::Refused(detail)
}

fn on_gate_thread<T: Send>(
    gate: impl FnOnce() -> Result<T, GateError> + Send,
) -> Result<T, GateError> {
    std::thread::scope(|scope| {
        let worker = std::thread::Builder::new()
            .name("koru-snapshot-gate".into())
            .stack_size(GATE_STACK)
            .spawn_scoped(scope, || {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(gate))
                    .unwrap_or_else(|_| Err(refuse(LORO_PANIC)))
            })
            .map_err(|_| GateError::NoThread)?;
        worker.join().unwrap_or_else(|_| Err(refuse(LORO_PANIC)))
    })
}

fn corrupt<E>(_: E) -> GateError {
    GateError::Undecodable
}

/// Import, then the bounds, then what a fast import trusts from the header.
/// Nothing here allocates in proportion to the document's history or state.
fn checked_import(bytes: &[u8], limits: &Limits) -> Result<Guarded, GateError> {
    let raw = Guarded::new();
    let status = raw.doc().import(bytes).map_err(corrupt)?;
    if status.pending.is_some() || raw.doc().is_shallow() {
        return Err(GateError::Incomplete);
    }
    bounds(raw.doc(), limits)?;
    structural(raw.doc())?;
    Ok(raw)
}

fn bounds(doc: &LoroDoc, limits: &Limits) -> Result<(), GateError> {
    let vv = doc.oplog_vv();
    if vv.len() > limits.peers {
        return Err(refuse(TOO_MANY_PEERS));
    }
    let mut ops = 0u64;
    for (_, end) in vv.iter() {
        ops = ops.saturating_add(u64::try_from(*end).unwrap_or(u64::MAX));
    }
    if ops > limits.ops {
        return Err(refuse(TOO_MANY_OPS));
    }
    // Counted from the change blocks themselves, including any the header
    // clock does not claim.
    if doc.len_changes() > limits.changes {
        return Err(refuse(TOO_MANY_CHANGES));
    }
    Ok(())
}

/// What a fast import trusts from the header, checked against the document.
fn structural(doc: &LoroDoc) -> Result<(), GateError> {
    let oplog = doc.oplog_frontiers();
    let state = doc.state_frontiers();
    if !normal_frontier(&oplog) || !normal_frontier(&state) {
        return Err(refuse(NON_NORMAL));
    }
    let vv = doc.oplog_vv();
    // An exported snapshot is never detached: its state is at its oplog head.
    if oplog.encode() != state.encode() || !same_entries(&vv, &doc.state_vv()) {
        return Err(refuse(NON_NORMAL));
    }
    // Every header clock entry is backed by its last change and claims
    // nothing past it. Loro writes no zero-counter entry (none appears in
    // merged, forked, checked-out or imported documents).
    for (peer, end) in vv.iter() {
        if *end <= 0
            || doc.get_change(ID::new(*peer, *end - 1)).is_none()
            || doc.get_change(ID::new(*peer, *end)).is_some()
        {
            return Err(refuse(NON_NORMAL));
        }
    }
    // Every header frontier id is a change. (That it is exactly the heads is
    // what the rebuild establishes for received bytes: the fresh document's
    // own frontier must equal it. Loro's `vv_to_frontiers` would say so here
    // too, but costs the square of the peers: 10 s at the peer bound.)
    for id in oplog.iter() {
        if doc.get_change(id).is_none() {
            return Err(refuse(NON_NORMAL));
        }
    }
    Ok(())
}

/// The document's state as per-container values (each container's shallow
/// value, child containers as references; a tree as its flat node list),
/// for every container reachable from a root of any type, after bounding
/// container nesting, value nesting, tree depth and decoded size. Nothing
/// here asks Loro for a recursive value: Loro builds a tree's value, and
/// exports a tree, by recursing once per tree level, and a deep value once
/// per container level. Reading every container here, inside the guard, is
/// also what refuses a truncated or mistyped state section instead of
/// panicking on a later read.
fn state_of(doc: &LoroDoc, limits: &Limits) -> Result<HashMap<String, LoroValue>, GateError> {
    state_with_empty_roots(doc, limits, false)
}

fn state_with_empty_roots(
    doc: &LoroDoc,
    limits: &Limits,
    ignore_empty_roots: bool,
) -> Result<HashMap<String, LoroValue>, GateError> {
    use loro::ContainerType;
    let LoroValue::Map(roots) = doc.get_value() else {
        return Err(refuse(STATE_DISAGREES));
    };
    // Every type under every root name: Loro shows one preferred container
    // per name and hides the others, which still exist.
    let mut queue: Vec<(ContainerID, usize)> = Vec::new();
    for name in roots.keys() {
        for kind in [
            ContainerType::Map,
            ContainerType::List,
            ContainerType::MovableList,
            ContainerType::Text,
            ContainerType::Tree,
        ] {
            queue.push((ContainerID::new_root(name, kind), 0));
        }
    }
    let mut state = HashMap::new();
    let mut decoded = 0u64;
    while let Some((id, nesting)) = queue.pop() {
        if nesting > limits.nesting {
            return Err(refuse(TOO_DEEP));
        }
        let key = id.to_string();
        if state.contains_key(&key) {
            continue;
        }
        let value = match id.container_type() {
            ContainerType::Map => doc.get_map(id.clone()).get_value(),
            ContainerType::List => doc.get_list(id.clone()).get_value(),
            ContainerType::MovableList => doc.get_movable_list(id.clone()).get_value(),
            ContainerType::Text => doc.get_text(id.clone()).get_richtext_value(),
            ContainerType::Tree => {
                let tree = doc.get_tree(id.clone());
                tree_depth(&tree, limits)?;
                let mut nodes = Vec::new();
                for node in tree.get_nodes(false) {
                    let meta = tree.get_meta(node.id).map_err(corrupt)?;
                    queue.push((loro::ContainerTrait::id(&meta), nesting + 1));
                    let mut entry = loro::LoroMapValue::default();
                    let fields = entry.make_mut();
                    fields.insert("id".into(), node.id.to_string().into());
                    fields.insert("parent".into(), format!("{:?}", node.parent).into());
                    fields.insert("index".into(), (node.index as i64).into());
                    fields.insert("position".into(), node.fractional_index.to_string().into());
                    nodes.push(LoroValue::Map(entry));
                }
                LoroValue::List(nodes.into())
            }
            _ => return Err(refuse(STATE_DISAGREES)),
        };
        let mut stack = vec![(&value, 1usize)];
        while let Some((value, depth)) = stack.pop() {
            if depth > limits.nesting {
                return Err(refuse(TOO_DEEP));
            }
            decoded = decoded.saturating_add(16);
            match value {
                LoroValue::String(text) => decoded = decoded.saturating_add(text.len() as u64),
                LoroValue::Binary(bytes) => decoded = decoded.saturating_add(bytes.len() as u64),
                LoroValue::List(items) => stack.extend(items.iter().map(|item| (item, depth + 1))),
                LoroValue::Map(entries) => {
                    for (key, item) in entries.iter() {
                        decoded = decoded.saturating_add(key.len() as u64);
                        stack.push((item, depth + 1));
                    }
                }
                LoroValue::Container(child) => queue.push((child.clone(), nesting + 1)),
                _ => {}
            }
            if decoded > limits.decoded {
                return Err(refuse(TOO_LARGE));
            }
        }
        let unused_root = ignore_empty_roots
            && matches!(id, ContainerID::Root { .. })
            && match &value {
                LoroValue::Map(entries) => entries.is_empty(),
                LoroValue::List(items) => items.is_empty(),
                _ => false,
            };
        if !unused_root {
            state.insert(key, value);
        }
    }
    Ok(state)
}

/// A tree's depth, from its flat node list (Loro lists nodes breadth-first,
/// without recursion), deleted nodes included since an export carries them.
fn tree_depth(tree: &loro::LoroTree, limits: &Limits) -> Result<(), GateError> {
    let nodes = tree.get_nodes(true);
    let parent: HashMap<loro::TreeID, loro::TreeID> = nodes
        .iter()
        .filter_map(|node| match node.parent {
            loro::TreeParentId::Node(parent) => Some((node.id, parent)),
            _ => None,
        })
        .collect();
    let mut known: HashMap<loro::TreeID, usize> = HashMap::new();
    for node in &nodes {
        let mut chain = Vec::new();
        let mut at = node.id;
        let base = loop {
            if let Some(depth) = known.get(&at) {
                break *depth;
            }
            chain.push(at);
            if chain.len() > limits.tree_depth {
                return Err(refuse(TOO_DEEP));
            }
            match parent.get(&at) {
                Some(up) => at = *up,
                None => break 0,
            }
        };
        for (offset, id) in chain.iter().rev().enumerate() {
            let depth = base + offset + 1;
            if depth > limits.tree_depth {
                return Err(refuse(TOO_DEEP));
            }
            known.insert(*id, depth);
        }
    }
    Ok(())
}

/// Every tree any change touched, depth-bounded before Loro exports the
/// document (its snapshot encoder recurses once per tree level). Read from
/// the changes, so it covers trees no root reaches.
fn trees_bounded(doc: &LoroDoc, limits: &Limits) -> Result<(), GateError> {
    let mut containers = HashSet::new();
    for (peer, end) in doc.oplog_vv().iter() {
        let len = usize::try_from(*end).map_err(corrupt)?;
        containers.extend(doc.get_changed_containers_in(ID::new(*peer, 0), len));
    }
    for id in containers {
        if id.container_type() == loro::ContainerType::Tree {
            tree_depth(&doc.get_tree(id), limits)?;
        }
    }
    Ok(())
}

fn received(bytes: &[u8], limits: &Limits) -> Result<Admitted, GateError> {
    received_with_empty_roots(bytes, limits, false)
}

fn received_with_empty_roots(
    bytes: &[u8],
    limits: &Limits,
    ignore_empty_roots: bool,
) -> Result<Admitted, GateError> {
    let raw = checked_import(bytes, limits)?;
    let sent_state = match state_with_empty_roots(raw.doc(), limits, ignore_empty_roots) {
        Ok(state) => state,
        Err(refusal) => return Err(leaking(refusal, raw)),
    };
    let updates = raw
        .doc()
        .export(ExportMode::all_updates())
        .map_err(corrupt)?;
    let fresh = Guarded::new();
    let status = fresh.doc().import(&updates).map_err(corrupt)?;
    drop(updates);
    if status.pending.is_some()
        || !normal_frontier(&fresh.doc().oplog_frontiers())
        || !same_entries(&fresh.doc().oplog_vv(), &raw.doc().oplog_vv())
        || fresh.doc().oplog_frontiers().encode() != raw.doc().oplog_frontiers().encode()
    {
        return Err(refuse(NON_NORMAL));
    }
    // The state section is trusted by a fast import; the rebuilt state comes
    // from the changes. Per-container flat values, compared without
    // recursion beyond the value-nesting bound. A difference visible in the
    // values is a forgery and refuses. (A difference only in rich-text marks
    // is not visible here; the rebuild discards it either way, since only
    // the fresh export is kept.)
    trees_bounded(fresh.doc(), limits)?;
    // Exported before the state is read: reading every root type registers
    // the absent ones, which must not reach the installed bytes.
    let snapshot = fresh.doc().export(ExportMode::Snapshot).map_err(corrupt)?;
    let rebuilt_state = match state_with_empty_roots(fresh.doc(), limits, ignore_empty_roots) {
        Ok(state) => state,
        Err(refusal) => return Err(leaking(refusal, fresh)),
    };
    if rebuilt_state != sent_state {
        return Err(refuse(STATE_DISAGREES));
    }
    drop(sent_state);
    drop(rebuilt_state);
    drop(raw);
    drop(fresh);
    // The document handed back is the installed bytes, imported unprobed.
    let installed = Guarded::new();
    installed.doc().import(&snapshot).map_err(corrupt)?;
    Ok(Admitted {
        doc: installed.take(),
        snapshot,
    })
}

/// Updates another device sent for a document the holder keeps, made safe:
/// the trusted document with them merged, and the bytes Loro itself computed
/// for what they added (the only bytes to commit or hand to Rooms).
pub struct AdmittedUpdates {
    pub doc: LoroDoc,
    pub updates: Vec<u8>,
}

/// What the gate made of a received edit it found well formed and within
/// its bounds.
pub enum Admission {
    Admitted(AdmittedUpdates),
    /// Its frames declare more operations to import than the peer's content
    /// budget allows now (see the live session): not refused, it waits. The
    /// count is reported so the session knows how much budget it waits for.
    /// Nothing was imported: this is decided from the frames' headers.
    OverBudget {
        ops: u64,
    },
}

/// Bytes another device sent as edits to a document the holder trusts
/// (`trusted`, a fork the caller owns and gets back merged). The third entry
/// point, for a collaborator's live edits:
///
/// - each frame's header is read on this gate's thread, before any import:
///   an updates blob is imported into a scratch fork of the trusted
///   document; a full snapshot first passes [`admit_received`]'s whole
///   rebuild and only its changes are taken; any other kind refuses;
/// - the scratch document is bounded (peers, changes, operations: the Join's
///   [`LIMITS`], on the whole document) and checked for what an import
///   trusts (normal frontiers, every clock entry backed by its change);
/// - REBUILT: Loro exports what the scratch document holds beyond the
///   trusted clock, and only that export is imported into the trusted fork,
///   whose clock and heads must then equal the scratch document's;
/// - every container the new changes touched is bounded where the Join
///   bounds a whole document (its path from a root, value nesting, decoded
///   size, tree depth), so the cost follows the change, not the document.
///
/// The peer's raw bytes never reach the trusted document, the Store or a
/// Room. Like the other entry points this runs under `catch_unwind` on a
/// thread with a known stack, leaking documents rather than dropping them
/// while unwinding. It narrows Q51; it does not close it: an abort or a stack
/// overflow inside Loro still ends the process.
///
/// `budget` is how many operations the change may import; `staged` is set to
/// how many operations the gate imported (or, if it stopped before knowing,
/// how many it set out to import), whatever the outcome, so the caller can
/// charge the work that was done.
pub fn admit_received_updates(
    trusted: LoroDoc,
    frames: Vec<Vec<u8>>,
    budget: u64,
    staged: &mut u64,
) -> Result<Admission, GateError> {
    on_gate_thread(move || {
        received_updates(trusted, &frames, &LIMITS, &CHANGE_LIMITS, budget, staged)
    })
}

/// What one received edit may add, whatever the document already holds:
/// the bounds of a change, not of a document (a document past the Join's
/// whole-document bounds keeps taking edits). A whole-snapshot frame is a
/// whole document and keeps the Join's bounds. Two million operations is a
/// 2 MB paste in one edit, measured by the gate at 0.02 s as one insert;
/// 10,000 changes and 1,024 new editing replicas are far past one person's
/// edit between two sends (a keystroke is one change, one replica) and a
/// tenth of the Join's bounds, where the gate measured under 0.3 s and 3.1 s.
pub struct ChangeLimits {
    pub ops: u64,
    pub changes: usize,
    pub peers: usize,
}

/// With bounds per change, a document can grow past the Join's
/// whole-document bounds. After that nobody new can join through it, and a
/// whole-document retry to a peer refuses too (that retry is made at most
/// once a minute per pair, across reconnects: see the live session).
pub const CHANGE_LIMITS: ChangeLimits = ChangeLimits {
    ops: 2_000_000,
    changes: 10_000,
    peers: 1_024,
};

/// Whether a refusal of a received edit is one an honest device can cause
/// (a very large paste past a change bound, or content past the size bound):
/// a refusal of that change, not of the session. Anything else the gate
/// refuses (bytes that do not parse, a crafted header, nesting no Koru
/// document has, a Loro panic) no honest device sends.
pub fn honest_oversize(refusal: GateError) -> bool {
    matches!(
        refusal,
        GateError::Refused(TOO_MANY_PEERS | TOO_MANY_CHANGES | TOO_MANY_OPS | TOO_LARGE)
    )
}

fn received_updates(
    trusted: LoroDoc,
    frames: &[Vec<u8>],
    limits: &Limits,
    change: &ChangeLimits,
    budget: u64,
    staged: &mut u64,
) -> Result<Admission, GateError> {
    *staged = 0;
    let trusted = Guarded(Some(trusted));
    let known = trusted.doc().oplog_vv();
    let known_changes = trusted.doc().len_changes();
    // What the frames declare they hold, from their headers alone, before any
    // import: an updates blob its operations beyond what is held, a whole
    // snapshot every operation (it is rebuilt whole). A change past its bound
    // is refused, and one past the budget waits, at no cost in proportion.
    let mut metas = Vec::with_capacity(frames.len());
    let mut declared = 0u64;
    for frame in frames {
        let meta = LoroDoc::decode_import_blob_meta(frame, true).map_err(corrupt)?;
        if meta.change_num as usize > change.changes {
            return Err(refuse(TOO_MANY_CHANGES));
        }
        let whole = matches!(meta.mode, loro::EncodedBlobMode::Snapshot);
        for (peer, end) in meta.partial_end_vv.iter() {
            let from = if whole {
                0
            } else {
                let held = known.get(peer).copied().unwrap_or(0);
                meta.partial_start_vv
                    .get(peer)
                    .copied()
                    .unwrap_or(0)
                    .max(held)
            };
            declared =
                declared.saturating_add(u64::try_from((*end - from).max(0)).unwrap_or(u64::MAX));
        }
        metas.push(meta);
    }
    if declared > change.ops
        && !metas
            .iter()
            .any(|meta| matches!(meta.mode, loro::EncodedBlobMode::Snapshot))
    {
        return Err(refuse(TOO_MANY_OPS));
    }
    if declared > budget {
        return Ok(Admission::OverBudget { ops: declared });
    }
    // The work starts: it is charged from here, whatever follows.
    *staged = declared;
    let scratch = Guarded(Some(trusted.doc().fork()));
    for (frame, meta) in frames.iter().zip(&metas) {
        match meta.mode {
            loro::EncodedBlobMode::Updates => {
                let status = scratch.doc().import(frame).map_err(corrupt)?;
                if status.pending.is_some() || scratch.doc().is_shallow() {
                    return Err(GateError::Incomplete);
                }
            }
            loro::EncodedBlobMode::Snapshot => {
                // The Join's whole gate, then only the changes it rebuilt.
                let admitted = received(frame, limits)?;
                let ours = admitted.doc.oplog_vv().intersection(&known);
                let changes = admitted
                    .doc
                    .export(ExportMode::updates(&ours))
                    .map_err(corrupt)?;
                drop(admitted);
                let status = scratch.doc().import(&changes).map_err(corrupt)?;
                if status.pending.is_some() || scratch.doc().is_shallow() {
                    return Err(GateError::Incomplete);
                }
            }
            _ => return Err(refuse(NON_NORMAL)),
        }
    }
    // The change's own bounds, then what an import trusts, then what the new
    // changes touched: all on the scratch copy, before the trusted fork is
    // touched. A refusal drops the scratch copy here, on the gate's thread
    // (a Loro panic leaks what it poisoned while unwinding, and the session
    // ends).
    let vv = scratch.doc().oplog_vv();
    let mut ops = 0u64;
    let mut peers = 0usize;
    for (peer, end) in vv.iter() {
        let start = known.get(peer).copied().unwrap_or(0);
        if start == 0 && *end > 0 {
            peers += 1;
        }
        ops = ops.saturating_add(u64::try_from((*end - start).max(0)).unwrap_or(u64::MAX));
    }
    if peers > change.peers {
        return Err(refuse(TOO_MANY_PEERS));
    }
    // What was imported, whatever the headers said: charged.
    *staged = (*staged).max(ops);
    if ops > change.ops {
        return Err(refuse(TOO_MANY_OPS));
    }
    if scratch.doc().len_changes().saturating_sub(known_changes) > change.changes {
        return Err(refuse(TOO_MANY_CHANGES));
    }
    structural(scratch.doc())?;
    if let Err(refusal) = changed_bounded(scratch.doc(), &known, limits) {
        // Dropped unless nested so deep that dropping it could exhaust even
        // this thread's stack.
        if refusal == GateError::Refused(TOO_DEEP)
            && changed_depth(scratch.doc(), &known) > DROP_DEPTH
        {
            scratch.leak();
        }
        return Err(refusal);
    }
    let updates = scratch
        .doc()
        .export(ExportMode::updates(&known))
        .map_err(corrupt)?;
    let status = trusted.doc().import(&updates).map_err(corrupt)?;
    if status.pending.is_some()
        || trusted.doc().is_shallow()
        || !normal_frontier(&trusted.doc().oplog_frontiers())
        || !same_entries(&trusted.doc().oplog_vv(), &scratch.doc().oplog_vv())
        || trusted.doc().oplog_frontiers().encode() != scratch.doc().oplog_frontiers().encode()
    {
        return Err(refuse(NON_NORMAL));
    }
    drop(scratch);
    Ok(Admission::Admitted(AdmittedUpdates {
        doc: trusted.take(),
        updates,
    }))
}

/// Nesting under which a refused scratch copy is dropped on the gate's
/// thread rather than leaked: Loro drops nested values by recursion, and
/// this many levels fit the gate's 64 MiB stack with a wide margin.
const DROP_DEPTH: usize = 4_096;

/// The deepest path from a root among the containers the changes after
/// `known` touched.
fn changed_depth(doc: &LoroDoc, known: &VersionVector) -> usize {
    let mut deepest = 0;
    for (peer, end) in doc.oplog_vv().iter() {
        let start = known.get(peer).copied().unwrap_or(0);
        if *end > start
            && let Ok(len) = usize::try_from(*end - start)
        {
            for id in doc.get_changed_containers_in(ID::new(*peer, start), len) {
                deepest = deepest.max(doc.get_path_to_container(&id).map_or(0, |path| path.len()));
            }
        }
    }
    deepest
}

/// Every container the changes after `known` touched, bounded as the Join
/// bounds a whole document: its depth from a root, value nesting and decoded
/// size, and a tree's depth. Nothing here reads a container the new changes
/// did not touch.
fn changed_bounded(doc: &LoroDoc, known: &VersionVector, limits: &Limits) -> Result<(), GateError> {
    use loro::ContainerType;
    let mut containers = HashSet::new();
    for (peer, end) in doc.oplog_vv().iter() {
        let start = known.get(peer).copied().unwrap_or(0);
        if *end > start {
            let len = usize::try_from(*end - start).map_err(corrupt)?;
            containers.extend(doc.get_changed_containers_in(ID::new(*peer, start), len));
        }
    }
    for id in containers {
        if let Some(path) = doc.get_path_to_container(&id)
            && path.len() > limits.nesting
        {
            return Err(refuse(TOO_DEEP));
        }
        let value = match id.container_type() {
            ContainerType::Map => doc.get_map(id.clone()).get_value(),
            ContainerType::List => doc.get_list(id.clone()).get_value(),
            ContainerType::MovableList => doc.get_movable_list(id.clone()).get_value(),
            ContainerType::Text => doc.get_text(id.clone()).get_richtext_value(),
            ContainerType::Tree => {
                tree_depth(&doc.get_tree(id.clone()), limits)?;
                continue;
            }
            _ => return Err(refuse(STATE_DISAGREES)),
        };
        let mut decoded = 0u64;
        let mut stack = vec![(&value, 1usize)];
        while let Some((value, depth)) = stack.pop() {
            if depth > limits.nesting {
                return Err(refuse(TOO_DEEP));
            }
            decoded = decoded.saturating_add(16);
            match value {
                LoroValue::String(text) => decoded = decoded.saturating_add(text.len() as u64),
                LoroValue::Binary(bytes) => decoded = decoded.saturating_add(bytes.len() as u64),
                LoroValue::List(items) => stack.extend(items.iter().map(|item| (item, depth + 1))),
                LoroValue::Map(entries) => {
                    for (key, item) in entries.iter() {
                        decoded = decoded.saturating_add(key.len() as u64);
                        stack.push((item, depth + 1));
                    }
                }
                _ => {}
            }
            if decoded > limits.decoded {
                return Err(refuse(TOO_LARGE));
            }
        }
    }
    Ok(())
}

#[cfg(any(test, feature = "test-vectors"))]
pub mod crafted;
#[cfg(test)]
mod tests;
