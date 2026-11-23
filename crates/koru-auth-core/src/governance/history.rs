// SPDX-License-Identifier: MPL-2.0

//! Governance format 3's history as a causal graph: its size bounds, the
//! one canonical order every device computes from the fact set alone, and
//! the verification of a whole history from its own bytes.
//!
//! **The bounds are a guard against runaway cost, not a membership rule.**
//! Projecting membership costs far more than linearly in the number of facts
//! (the governance crate's README, "Known limitations"), and a unit is
//! verified and projected on the Store's single worker. A unit beyond any
//! bound below is invalid on every device, and refused before any signature
//! is checked or any projection runs. The Store's own write paths stop adding
//! facts at half the bound ([`FACT_WATERMARK`], [`MEMBER_PROFILE_WATERMARK`])
//! with [`HistoryFull`]. That keeps exactly two writers, each adding up to its
//! watermark from a common history and never receiving relayed history, able
//! to merge. Nothing more is guaranteed, and these are the known limits:
//!
//! - **Any member alone fills the unit.** A Viewer, or a member already
//!   removed (its signatures under its closed generation still verify), can
//!   sign junk the model refuses up to the watermark in well under a second.
//!   Every membership change is then refused, the Owner's removal of that
//!   member included. Content keeps working and the unit stays readable; the
//!   only way out is to copy the workspace into a new one.
//! - **A member splits two devices for good.** Sent different junk, each
//!   device stays within the bounds, but their union exceeds them: each then
//!   refuses the other's history forever, while the side below its watermark
//!   keeps admitting and removing people the other never sees.
//! - **Honest writers racing.** n writers starting from H facts and each
//!   adding up to the watermark offline cannot merge once
//!   H + n·(192 − H) > 384.
//! - **Names.** One member signing 512 member-profile facts stops everyone
//!   from stating a name.
//!
//! What a Store accepts narrows the first and the last: every write path
//! (its own, and another member's device over a live session) appends only
//! facts the model applies, keeps the last [`OWNER_RESERVE`] facts under the
//! watermark for the Owner's removals and members' own Leaves
//! ([`reserve_allows`]), and takes at most [`NAMES_PER_MEMBER`] name
//! statements per member key. These are rules at acceptance only: a unit
//! holding more still verifies, so history relayed by other means is bounded
//! only by the bounds above. The reserve itself is finite: sixteen Leaves, or
//! the Owner's own sixteen removals, still take the record to the watermark.
//!
//! These are why governance from another person's device is accepted only in
//! internal builds until an incremental projection, or a per-signer bound
//! enforced at ingress, replaces these bounds.

use super::pins::{self, PinError};
use super::{Action, FactId, Generation, GovernanceError, References, SignedFact, SignedGenesis};
use crate::ProfileId;
use std::collections::{BTreeMap, BTreeSet};

/// Membership facts (every fact but a member profile) a format 3 unit may
/// hold: what the membership model is fed. Measured in a release build on the
/// authoring machine, one Admin acting alone in the costliest shapes found
/// (a chain of junk refused at its basis; a chain of applied Grants of
/// sockpuppets followed by each puppet's lawful Leave) costs about 0.4 to
/// 0.5 s to project at 320 to 384 facts, 1.2 to 3.5 s at 512, and grows
/// roughly with the cube of the count, so a bound of a few thousand would let
/// one member hold the Store's worker for minutes.
pub const MAX_FACTS: usize = 384;
/// Dependencies one fact may name. Every Store path that builds a fact's
/// dependencies goes through [`bounded_dependencies`].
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

/// How many times one member may state its own name in one membership, on
/// every write path (its own device's, and another device's acceptance of
/// it over a live session). Counted per membership: Profile, pinned binding
/// and generation. Facts signed under another key spend nothing of a
/// member's own, and a member the Owner re-admits (a new generation) starts
/// again, so old renames never keep a person from rejoining (a Join always
/// states the newcomer's name). The Owner's generation never changes: eight
/// in the workspace's life. A rule at acceptance only: a unit holding more
/// still verifies. Eight is plenty for a person and leaves the shared
/// member-profile room (512) to everyone: 64 members at their cap.
///
/// What it does not bound: a member that leaves and redeems a still-valid
/// open invitation gets a new generation, and eight more names, without the
/// Owner acting. Each cycle costs two membership facts (the Leave and the
/// Grant), so the reserve and the watermark bound how often.
pub const NAMES_PER_MEMBER: usize = 8;

/// The last membership facts under the write watermark, kept for the
/// Owner's removals and each member's own Leave ([`reserve_allows`]), on
/// every write path: room for the Owner to remove sixteen members after
/// anyone filled the rest.
pub const OWNER_RESERVE: usize = 16;

/// Where the reserve starts: past this many membership facts (176), a write
/// path takes only what [`reserve_allows`].
pub const RESERVE_LIMIT: usize = FACT_WATERMARK - OWNER_RESERVE;

/// The bound this gives, and what it does not: an Admin that fills the
/// record to the limit, and sixteen members' own Leaves after it, still take
/// it to the watermark. The Owner can remove that Admin past the limit, but
/// it is a race against those Leaves. A part of the reserve only the Owner's
/// removals could use would close it; not built.
///
/// Whether `fact` may go into the reserve, the record being past
/// [`RESERVE_LIMIT`]: a removal the Owner (`owner`) authored, or a member's
/// own Leave (a Leave always ends its author's own membership). A name
/// statement is not a membership fact and counts elsewhere. Everything else
/// (an admission, an invitation, a role change, another member's removal,
/// the appearance) is refused as the record being full, on the Owner's own
/// device as over a live session.
pub fn reserve_allows(owner: ProfileId, fact: &SignedFact) -> bool {
    match fact.body.action {
        Action::Remove { .. } => fact.body.actor.profile == owner,
        Action::Leave { .. } => true,
        _ => fact.body.action.is_member_profile(),
    }
}

/// Whether every member that states its name in `adding` stays within
/// [`NAMES_PER_MEMBER`], counting what `held` already holds. The one rule
/// both the local write path and live acceptance use.
pub fn names_fit<'a>(held: impl Iterator<Item = &'a SignedFact>, adding: &[&SignedFact]) -> bool {
    let key = |fact: &SignedFact| {
        let generation = match fact.body.issuer_generation {
            Generation::Initial => None,
            Generation::Granted(grant) => Some(grant),
        };
        (fact.body.actor.profile, fact.body.actor.binding, generation)
    };
    let mut counts = BTreeMap::new();
    for fact in adding {
        if fact.body.action.is_member_profile() {
            *counts.entry(key(fact)).or_insert(0usize) += 1;
        }
    }
    if counts.is_empty() {
        return true;
    }
    for fact in held {
        if fact.body.action.is_member_profile()
            && let Some(count) = counts.get_mut(&key(fact))
        {
            *count += 1;
        }
    }
    counts.values().all(|count| *count <= NAMES_PER_MEMBER)
}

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

/// A fact's dependencies, at most [`MAX_DEPENDENCIES`]: every one of
/// `required` (what the fact's own basis check reads, such as its signer's
/// generation Grant and the target's expected generation and predecessor),
/// then `heads` in the order given until the bound. A required fact that is
/// not a head is still named: naming an ancestor of another dependency is
/// harmless, and leaving it out could leave it outside the fact's basis.
///
/// The Store builds dependencies in one place today, the admission Grant
/// (`Store::workspace_admission_prepare`); every other fact reaches the
/// Store already signed, and validation refuses one that names more than the
/// bound.
pub fn bounded_dependencies(
    required: impl IntoIterator<Item = FactId>,
    heads: impl IntoIterator<Item = FactId>,
) -> BTreeSet<FactId> {
    let mut chosen: BTreeSet<FactId> = required.into_iter().collect();
    for head in heads {
        if chosen.len() >= MAX_DEPENDENCIES {
            break;
        }
        chosen.insert(head);
    }
    chosen
}

/// The facts in one canonical causal order: a topological order of their
/// dependencies in which, among the facts whose dependencies have all been
/// taken, the smallest fact id goes first. `None` if a dependency is absent
/// or the dependencies form a cycle (content-derived ids cannot).
pub(crate) fn causal_order(facts: &BTreeMap<FactId, SignedFact>) -> Option<Vec<FactId>> {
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
pub(crate) struct Past {
    position: BTreeMap<FactId, usize>,
    words: usize,
    bits: Vec<u64>,
}

impl Past {
    pub(crate) fn of(order: &[FactId], facts: &BTreeMap<FactId, SignedFact>) -> Self {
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
    pub(crate) fn contains(&self, fact: FactId, ancestor: FactId) -> bool {
        let (Some(&i), Some(&j)) = (self.position.get(&fact), self.position.get(&ancestor)) else {
            return false;
        };
        self.bits[i * self.words + j / 64] & (1 << (j % 64)) != 0
    }
}

/// Format 3's history check, which needs nothing but the unit's genesis,
/// facts and reference map. Every rule is a function of the fact set alone;
/// none asks the membership model. The structural rules run before any
/// signature is checked. `unsigned` names the one trial candidate whose
/// signature, which only its signer can make, is not checked; every
/// structural rule still applies to it.
///
/// 1. **Causally complete.** Every dependency of every fact is a fact of
///    this unit (and so they form no cycle). A signer names only facts its
///    own unit held, and Loro delivers a fact's insertion only after
///    theirs, so a dependency the unit lacks was never a fact; refusing it
///    keeps a fabricated dependency from leaving honest facts that observe
///    it pending forever.
/// 2. **No Grant names the Owner.** A Grant whose target is the genesis
///    Owner's Profile is refused outright: the model never applies one,
///    and as a pin source it would let anyone sign as the Owner.
/// 3. **A generation is held only after it was granted.** A fact naming
///    `Granted(g)` must have `g` in its causal past (reachable through its
///    dependencies), and `g` must be a Grant of this unit admitting exactly
///    the fact's Profile. `Initial` is the genesis Owner's generation
///    alone; the genesis is the root of every causal past.
/// 4. **Signed under that generation's pin.** The pin of `Initial` is the
///    genesis actor's binding; the pin of `Granted(g)` is `g`'s pin. The
///    actor's binding must be that pin, the map must hold its reference (a
///    zero-edge origin naming the actor's Profile and device), and that
///    reference's key must have signed the fact (strict Ed25519). The
///    genesis is checked the same way under its own pin.
/// 5. **A pin source is valid only by these same rules.** Every Grant is
///    itself a fact checked by rules 1 to 4, at its own causal position:
///    its signer held, by structure, the generation it names, and signed
///    under that generation's pin. So the pins form a tree rooted at the
///    genesis, each link verified. Every Grant's pin must be in the map
///    for the Profile it admits, and every map entry must be pinned by the
///    genesis or a Grant.
///
/// **What is left to the model.** "Valid" here means only that the signer
/// held the generation by structure, not that its role permitted the
/// Grant: a Viewer's Grant passes these rules, the model refuses it at its
/// basis, and so does it refuse every fact its target signs under it.
/// Those facts verify and cost projection time; they never change who is
/// a member, a role, a pin or a name.
pub fn verify_pinned_history(
    genesis: &SignedGenesis,
    facts: &BTreeMap<FactId, SignedFact>,
    references: &References,
    unsigned: Option<FactId>,
) -> Result<(), GovernanceError> {
    let owner = &genesis.body.basis.actor;
    let order = causal_order(facts).ok_or(GovernanceError::MissingDependency)?;
    let past = Past::of(&order, facts);
    let mut checked = Vec::with_capacity(facts.len());
    let mut pinned = BTreeSet::from([owner.binding]);
    for fact in facts.values() {
        let id = fact.id()?;
        if let Action::Grant {
            target,
            pin: Some(pin),
            ..
        } = &fact.body.action
        {
            if *target == owner.profile {
                return Err(PinError::OwnerTarget.into());
            }
            let reference = references.get(pin).ok_or(PinError::MissingReference)?;
            if reference.profile() != *target {
                return Err(PinError::ProfileMismatch.into());
            }
            pinned.insert(*pin);
        }
        if let Generation::Granted(grant) = fact.body.issuer_generation {
            if !past.contains(id, grant) {
                return Err(PinError::GenerationNotInPast.into());
            }
        }
        let pin = pins::pin_of(
            genesis,
            facts,
            fact.body.actor.profile,
            fact.body.issuer_generation,
        )?;
        if fact.body.actor.binding != pin {
            return Err(PinError::NotThePin.into());
        }
        checked.push((fact, pin));
    }
    if references.keys().any(|id| !pinned.contains(id)) {
        return Err(PinError::Unpinned.into());
    }
    pins::verify_pinned(
        references,
        owner,
        owner.binding,
        &SignedGenesis::signing_bytes(&genesis.body)?,
        &genesis.signature,
    )?;
    for (fact, pin) in checked {
        if Some(fact.id()?) == unsigned {
            continue;
        }
        pins::verify_pinned(
            references,
            &fact.body.actor,
            pin,
            &SignedFact::signing_bytes(&fact.body)?,
            &fact.signature,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
