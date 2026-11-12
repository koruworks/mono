// SPDX-License-Identifier: MPL-2.0

//! Governance format 3's history as a causal graph: its size bounds and the
//! one canonical order every device computes from the fact set alone.
//!
//! **The bounds are a guard against runaway cost, not a membership rule.**
//! Projecting membership costs far more than linearly in the number of facts
//! (the governance crate's README, "Known limitations"), and a unit is
//! verified and projected on the Store's single worker. A unit beyond any
//! bound below is invalid on every device, and refused before any signature
//! is checked or any projection runs. The Store's own write paths stop adding
//! facts at half the bound ([`FACT_WATERMARK`], [`MEMBER_PROFILE_WATERMARK`])
//! with [`HistoryFull`], so two devices that each add the last fact a unit
//! may hold never refuse each other's history: a merge of two halves still
//! fits. **A member who fills a unit to its watermark stalls membership
//! changes for everyone** (the unit stays readable and content keeps working)
//! until the workspace is copied into a new one. These bounds are to be
//! replaced by an incremental projection, which bounds the cost itself.

use super::*;

/// Membership facts (every fact but a member profile) a format 3 unit may
/// hold: what the membership model is fed. Measured in a release build on the
/// authoring machine, one Admin acting alone in the costliest shapes found
/// (a chain of junk refused at its basis; a chain of applied Grants of
/// sockpuppets followed by each puppet's lawful Leave) costs about 0.4 to
/// 0.5 s to project at 320 to 384 facts, 1.2 to 3.5 s at 512, and grows
/// roughly with the cube of the count, so a bound of a few thousand would let
/// one member hold the Store's worker for minutes.
pub const MAX_FACTS: usize = 384;
/// Dependencies one fact may name. A signer whose causal heads are more than
/// this names the most relevant of them (see the admission path).
pub const MAX_DEPENDENCIES: usize = 64;
/// Member-profile facts a unit may hold, besides [`MAX_FACTS`]. The model
/// never sees them; each costs one signature check.
pub const MAX_MEMBER_PROFILES: usize = 1024;
/// Bytes of a unit's stored snapshot.
pub const MAX_UNIT_BYTES: usize = 4 * 1024 * 1024;
/// Where the Store's own write paths stop adding facts.
pub const FACT_WATERMARK: usize = MAX_FACTS / 2;
/// Where they stop adding member-profile facts.
pub const MEMBER_PROFILE_WATERMARK: usize = MAX_MEMBER_PROFILES / 2;
/// The member-profile facts of one signing pin that count, in the canonical
/// order; later ones are ignored ([`Outcome::BeyondProfileAllowance`]).
pub const MEMBER_PROFILE_ALLOWANCE: usize = 16;

/// The Store's write paths refuse a fact beyond the watermark. The unit is
/// full; the workspace's membership can change again only in a copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryFull;

impl std::fmt::Display for HistoryFull {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("membership history is full")
    }
}

impl std::error::Error for HistoryFull {}

impl From<HistoryFull> for Error {
    fn from(error: HistoryFull) -> Self {
        Error::new(Code::PayloadTooLarge, error.to_string())
    }
}

pub(super) fn too_large() -> Error {
    Error::new(
        Code::PayloadTooLarge,
        "the governance unit exceeds its size bounds",
    )
}

/// The facts in one canonical causal order: a topological order of their
/// dependencies in which, among the facts whose dependencies have all been
/// taken, the smallest fact id goes first. `None` if a dependency is absent
/// or the dependencies form a cycle (content-derived ids cannot).
pub(super) fn causal_order(facts: &BTreeMap<FactId, SignedFact>) -> Option<Vec<FactId>> {
    let mut waiting: BTreeMap<FactId, usize> = BTreeMap::new();
    let mut children: BTreeMap<FactId, Vec<FactId>> = BTreeMap::new();
    for (id, fact) in facts {
        for dependency in &fact.body.dependencies {
            if !facts.contains_key(dependency) {
                return None;
            }
            children.entry(*dependency).or_default().push(*id);
        }
        waiting.insert(*id, fact.body.dependencies.len());
    }
    let mut ready: BTreeSet<FactId> = waiting
        .iter()
        .filter(|(_, count)| **count == 0)
        .map(|(id, _)| *id)
        .collect();
    let mut order = Vec::with_capacity(facts.len());
    while let Some(id) = ready.pop_first() {
        order.push(id);
        for child in children.get(&id).into_iter().flatten() {
            let count = waiting.get_mut(child).expect("every fact waits");
            *count -= 1;
            if *count == 0 {
                ready.insert(*child);
            }
        }
    }
    (order.len() == facts.len()).then_some(order)
}

/// Every fact's causal past, as one bit per fact in `order`'s positions:
/// `n²/8` bytes, 512 KiB at [`MAX_FACTS`].
pub(super) struct Past {
    position: BTreeMap<FactId, usize>,
    words: usize,
    bits: Vec<u64>,
}

impl Past {
    pub(super) fn of(order: &[FactId], facts: &BTreeMap<FactId, SignedFact>) -> Self {
        let position: BTreeMap<FactId, usize> =
            order.iter().enumerate().map(|(i, id)| (*id, i)).collect();
        let words = order.len().div_ceil(64);
        let mut bits = vec![0u64; words * order.len()];
        for (i, id) in order.iter().enumerate() {
            for dependency in &facts[id].body.dependencies {
                let j = position[dependency];
                // `j < i`: a dependency is always taken first.
                let (before, after) = bits.split_at_mut(i * words);
                let row = &mut after[..words];
                row[j / 64] |= 1 << (j % 64);
                for (word, inherited) in row.iter_mut().zip(&before[j * words..(j + 1) * words]) {
                    *word |= inherited;
                }
            }
        }
        Self {
            position,
            words,
            bits,
        }
    }

    /// Whether `ancestor` is in `fact`'s causal past.
    pub(super) fn contains(&self, fact: FactId, ancestor: FactId) -> bool {
        let (Some(&i), Some(&j)) = (self.position.get(&fact), self.position.get(&ancestor)) else {
            return false;
        };
        self.bits[i * self.words + j / 64] & (1 << (j % 64)) != 0
    }
}
