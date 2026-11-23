// SPDX-License-Identifier: MPL-2.0

//! The one validated staging boundary every independently addressed Loro unit
//! shares: Store's Profile identity/private/personal units and root-catalog
//! units (through `koru_store_core::unit_doc`), and the governance unit
//! (`koru-governance-codec`).
//!
//! A unit is its own `LoroDoc` with its own version vector, addressed by a
//! value outside the document (a Profile id, a Workspace id, a user scope plus
//! a Workspace id, a governance scope). The mechanism here is
//! address-agnostic: it knows how to author a fresh lineage, load durable
//! bytes, gate writes on the address's compatibility, and **stage** an import
//! — fork the held document, apply frames to the fork, validate the complete
//! candidate, and only then hand the fork back so a caller can adopt it. What
//! a valid document looks like for a given address is the [`UnitAddress`]
//! implementation's business.
//!
//! **`Ok` with pending ancestors is not applied state.** A Loro import whose
//! causal ancestors are missing returns `Ok` and applies nothing; the
//! operations wait inside the document for ancestors that may never come. The
//! fork is disposable, so a pending import is reported as [`Staged::Pending`]
//! and the held document is untouched — never `Ok`, never a partial merge.
//!
//! **Loading is not the hostile-input gate.** [`UnitDoc::load`] imports bytes
//! with a plain Loro import. Bytes another device sent pass
//! [`crate::gate`] first; only the gate's rebuild, or bytes this holder wrote,
//! reach it.

use std::fmt;

use loro::{ExportMode, LoroDoc, LoroValue, ValueOrContainer, VersionVector};

/// What the mechanism itself can refuse, before any address-specific rule.
/// Each address family maps these into its own refusal type so a caller sees
/// one vocabulary per unit kind; Store's mapping keeps the codes and details
/// its callers saw while this lived in Store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnitFailure {
    /// Durable bytes did not decode as a Loro snapshot.
    UndecodableSnapshot,
    /// Durable bytes decoded but their history has gaps; a stored snapshot is
    /// always complete, so this is corruption rather than a transport state.
    SnapshotMissingAncestors,
    /// An incoming frame did not decode.
    UndecodableFrame,
    /// An incoming frame needs ancestors the held unit does not have. Only
    /// produced where the caller's contract has no [`Staged::Pending`] value.
    FrameMissingAncestors,
    /// The held unit was written by a newer build and is open read-only.
    ReadOnly { found: i64, understood: i64 },
    /// An incoming frame would move the unit to a format this build cannot
    /// write; it is held back rather than merged into a writable unit.
    IncomingTooNew { found: i64, understood: i64 },
    /// A Loro operation failed. Not a validation outcome.
    Crdt,
}

/// Whether this build may write a unit it has just validated. Each address
/// family brings its own answer type (Store's is `version::Compatibility`);
/// the mechanism needs only to know whether it is writable and, if not, which
/// format it found.
pub trait Writability: Copy + fmt::Debug {
    /// A fresh lineage this build authors.
    const WRITABLE: Self;
    /// `Some((found, understood))` when the unit was written by a newer build.
    fn too_new(self) -> Option<(i64, i64)>;
}

/// The answer of an address family with one format this build always writes
/// (the governance unit: its format is fixed by its immutable genesis).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Writable;

impl Writability for Writable {
    const WRITABLE: Self = Writable;
    fn too_new(self) -> Option<(i64, i64)> {
        None
    }
}

/// The address a unit is validated against, and the rules that go with it.
pub trait UnitAddress: Copy + fmt::Debug {
    /// The refusal vocabulary this address family reports. The mechanism's
    /// own failures are converted into it.
    type Refusal: From<UnitFailure>;
    /// The compatibility answer [`Self::validate`] gives.
    type Compatibility: Writability;

    /// Validate a complete document against this address: header, scope,
    /// allowed roots and content. Returns the compatibility of the format it
    /// found; a too-new document is still a valid *read-only* unit.
    fn validate(&self, doc: &LoroDoc) -> Result<Self::Compatibility, Self::Refusal>;

    /// A report hook after one frame merged into the staged fork. Never
    /// refuses; identity units use it to log a rival lineage.
    fn merged(&self, _before: &LoroDoc, _after: &LoroDoc) {}
}

/// The outcome of staging frames against a held unit.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Staged<T> {
    /// Every frame applied; this is the complete validated candidate.
    Applied(T),
    /// At least one frame needs ancestors the unit does not have. Nothing was
    /// applied and the held unit is unchanged. The sender needs the unit's
    /// current [`VersionVector`] to send the gap.
    Pending,
}

impl<T> Staged<T> {
    pub fn is_pending(&self) -> bool {
        matches!(self, Self::Pending)
    }

    pub fn applied(self) -> Option<T> {
        match self {
            Self::Applied(value) => Some(value),
            Self::Pending => None,
        }
    }

    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Staged<U> {
        match self {
            Self::Applied(value) => Staged::Applied(f(value)),
            Self::Pending => Staged::Pending,
        }
    }
}

pub struct UnitDoc<A: UnitAddress> {
    pub doc: LoroDoc,
    pub unit: A,
    pub compatibility: A::Compatibility,
}

impl<A: UnitAddress> UnitDoc<A> {
    /// Author a fresh lineage. `init` writes the header (and may set the
    /// writer peer first, so the very first operation carries it); the one
    /// commit that follows is the unit's first change. Not validated here:
    /// a constructor that needs a shape check runs it on the finished header.
    pub fn fresh(
        unit: A,
        init: impl FnOnce(&LoroDoc) -> Result<(), A::Refusal>,
    ) -> Result<Self, A::Refusal> {
        let doc = LoroDoc::new();
        init(&doc)?;
        doc.commit();
        Ok(Self {
            doc,
            unit,
            compatibility: A::Compatibility::WRITABLE,
        })
    }

    /// Load durable bytes for a known address.
    pub fn load(bytes: &[u8], unit: A) -> Result<Self, A::Refusal> {
        Self::load_with(bytes, |_| Ok(unit))
    }

    /// Load durable bytes, letting the caller derive the address from the
    /// decoded header before it is validated against that same header.
    pub fn load_with(
        bytes: &[u8],
        resolve: impl FnOnce(&LoroDoc) -> Result<A, A::Refusal>,
    ) -> Result<Self, A::Refusal> {
        let doc = LoroDoc::new();
        let status = doc
            .import(bytes)
            .map_err(|_| UnitFailure::UndecodableSnapshot)?;
        if status.pending.is_some() {
            return Err(UnitFailure::SnapshotMissingAncestors.into());
        }
        let unit = resolve(&doc)?;
        let compatibility = unit.validate(&doc)?;
        Ok(Self {
            doc,
            unit,
            compatibility,
        })
    }

    pub fn require_writable(&self) -> Result<(), A::Refusal> {
        match self.compatibility.too_new() {
            None => Ok(()),
            Some((found, understood)) => Err(UnitFailure::ReadOnly { found, understood }.into()),
        }
    }

    pub fn snapshot(&self) -> Result<Vec<u8>, A::Refusal> {
        self.doc
            .export(ExportMode::snapshot())
            .map_err(|_| UnitFailure::Crdt.into())
    }

    pub fn updates_since(&self, from: &VersionVector) -> Result<Vec<u8>, A::Refusal> {
        self.require_writable()?;
        self.doc
            .export(ExportMode::updates(from))
            .map_err(|_| UnitFailure::Crdt.into())
    }

    pub fn version(&self) -> VersionVector {
        self.doc.state_vv()
    }

    /// Fork the held unit, apply every frame to the fork, validate the
    /// complete candidate and return the fork. The held unit is never
    /// touched: a rejected frame cannot poison it, and a pending one leaves
    /// it exactly as it was.
    pub fn staged_import(&self, frames: &[Vec<u8>]) -> Result<Staged<Self>, A::Refusal> {
        self.require_writable()?;
        let doc = LoroDoc::new();
        doc.import(&self.snapshot()?)
            .map_err(|_| UnitFailure::Crdt)?;
        doc.set_peer_id(self.doc.peer_id())
            .map_err(|_| UnitFailure::Crdt)?;
        for frame in frames {
            // A complete foreign snapshot can lose the metadata LWW conflict
            // while still adding its content. Validate its own scope before
            // merging; a causal delta is checked against the staged state.
            let incoming = LoroDoc::new();
            let isolated = incoming
                .import(frame)
                .map_err(|_| UnitFailure::UndecodableFrame)?;
            if isolated.pending.is_none()
                && integer(&incoming.get_map("meta"), "schema_version").is_some()
            {
                self.unit.validate(&incoming)?;
            }
            let status = doc
                .import(frame)
                .map_err(|_| UnitFailure::UndecodableFrame)?;
            if status.pending.is_some() {
                return Ok(Staged::Pending);
            }
            if let Some((found, understood)) = self.unit.validate(&doc)?.too_new() {
                return Err(UnitFailure::IncomingTooNew { found, understood }.into());
            }
            self.unit.merged(&self.doc, &doc);
        }
        Ok(Staged::Applied(Self {
            doc,
            unit: self.unit,
            compatibility: self.compatibility,
        }))
    }
}

// ------------------------------------------------------- map value helpers

pub fn string(map: &loro::LoroMap, key: &str) -> Option<String> {
    match map.get(key)? {
        ValueOrContainer::Value(LoroValue::String(v)) => Some(v.to_string()),
        _ => None,
    }
}

pub fn integer(map: &loro::LoroMap, key: &str) -> Option<i64> {
    match map.get(key)? {
        ValueOrContainer::Value(LoroValue::I64(v)) => Some(v),
        _ => None,
    }
}

/// Every `(key, value)` of a map, in Loro's iteration order.
pub fn entries(map: &loro::LoroMap) -> Vec<(String, ValueOrContainer)> {
    let mut out = Vec::new();
    map.for_each(|key, value| out.push((key.to_string(), value)));
    out
}

#[cfg(test)]
mod tests;
