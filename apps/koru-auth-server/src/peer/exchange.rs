// SPDX-License-Identifier: MPL-2.0

//! Membership facts across a session: what to send, the frames that carry
//! it, and the judgement of what arrives. Nothing here holds a lock or the
//! transport; the session owns those.
//!
//! **Who sends what.** Each side's Have names its cut (the digest of its full
//! held material) and every fact id it holds. On a peer's Have whose cut
//! differs, a side sends the facts the peer lacks that the peer can accept
//! from it under the conservative rule: authored by this side's own Actor at
//! its current generation, with every dependency either held by the peer or
//! sent along. Facts only a third party could vouch for are never sent.
//!
//! **A terminal** ends a membership: a removal this side's member made of
//! the peer's, or this side's member's own Leave. It carries the loss fact
//! and its whole dependency closure, which the receiver takes as history
//! with it (`koru_auth_core::governance::foreign`).
//!
//! The Store's Live session carried membership the same way over its own
//! governance unit; these are the same rules over auth's values.

use std::collections::{BTreeMap, BTreeSet};

use koru_auth_core::ProfileId;
use koru_auth_core::governance::foreign::ForeignRefusal;
use koru_auth_core::governance::material::{GovernanceCut, Material, TransferId};
use koru_auth_core::governance::{Action, Actor, FactId, Generation, SignedFact};
use koru_auth_core::repository::FactRepository;
use koru_auth_worker::{Auth, Refusal, View};

use super::handshake::Member;
use super::protocol::{
    CHUNK_BYTES, Frame, MAX_REFERENCES, Malformed, Reason, Terminal, TerminalMode,
};
use super::transfer::Assembly;

/// A terminal payload's fields after its purpose byte: mode, target Profile,
/// target generation, loss fact (1 + 16 + 33 + 32).
const TERMINAL_FIELDS: usize = 82;

/// The view as material: everything it holds.
fn material_of(view: &View) -> Material {
    Material {
        genesis: view.genesis.clone(),
        references: view.references.values().cloned().collect(),
        facts: view.facts.values().cloned().collect(),
    }
}

/// What this side's Have says: its cut and every fact id it holds, in order.
pub(super) fn have(view: &View) -> Option<(GovernanceCut, Vec<FactId>)> {
    let cut = GovernanceCut::of_material(&material_of(view)).ok()?;
    Some((cut, view.facts.keys().copied().collect()))
}

/// What this side sends a peer whose fact ids are `peer`: see the module
/// documentation. `None`: nothing the peer could accept from this side.
pub(super) fn outgoing(view: &View, own: &Member, peer: &BTreeSet<FactId>) -> Option<Material> {
    let mut send: BTreeMap<FactId, &SignedFact> = view
        .facts
        .iter()
        .filter(|(id, fact)| {
            !peer.contains(id)
                && fact.body.actor == own.actor
                && fact.body.issuer_generation == own.generation
        })
        .map(|(id, fact)| (*id, fact))
        .collect();
    // Drop what depends on something the peer can only get from someone
    // else, until nothing more drops.
    loop {
        let unreachable: Vec<FactId> =
            send.iter()
                .filter(|(_, fact)| {
                    fact.body.dependencies.iter().any(|dependency| {
                        !peer.contains(dependency) && !send.contains_key(dependency)
                    })
                })
                .map(|(id, _)| *id)
                .collect();
        if unreachable.is_empty() {
            break;
        }
        for id in unreachable {
            send.remove(&id);
        }
    }
    if send.is_empty() {
        return None;
    }
    let references = pinned(view, send.values().copied())?;
    Some(Material {
        genesis: view.genesis.clone(),
        references,
        facts: send.into_values().cloned().collect(),
    })
}

/// The references the Grants in `facts` pin, with the genesis pin's, which
/// every transfer carries (a header counts at least one).
fn pinned<'a>(
    view: &View,
    facts: impl Iterator<Item = &'a SignedFact>,
) -> Option<Vec<koru_auth_core::binding::BindingReference>> {
    facts
        .filter_map(|fact| match &fact.body.action {
            Action::Grant { pin: Some(pin), .. } => Some(*pin),
            _ => None,
        })
        .chain(std::iter::once(view.genesis.body.basis.actor.binding))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|pin| view.references.get(&pin).cloned())
        .collect()
}

/// The loss fact a terminal for `mode` carries in `view`: the removal of
/// `target` at `generation` by `author` (RecipientRemoved), or `author`'s own
/// Leave at `generation` (SenderLeaves).
pub(super) fn loss(
    view: &View,
    mode: TerminalMode,
    author: &Actor,
    target: ProfileId,
    generation: Generation,
) -> Option<FactId> {
    view.facts
        .iter()
        .find(|(_, fact)| {
            fact.body.actor == *author
                && match (mode, &fact.body.action) {
                    (
                        TerminalMode::RecipientRemoved,
                        Action::Remove {
                            target: removed,
                            expected,
                        },
                    ) => *removed == target && expected.generation == generation,
                    (TerminalMode::SenderLeaves, Action::Leave { expected }) => {
                        expected.generation == generation
                    }
                    _ => false,
                }
        })
        .map(|(id, _)| *id)
}

/// What a terminal for `loss` carries: the loss fact, its whole dependency
/// closure, and exactly the references the closure's Grants pin with the
/// genesis pin's.
pub(super) fn loss_closure(view: &View, loss: FactId) -> Option<Material> {
    let mut closure = BTreeMap::new();
    let mut pending = vec![loss];
    while let Some(id) = pending.pop() {
        if closure.contains_key(&id) {
            continue;
        }
        let fact = view.facts.get(&id)?;
        pending.extend(fact.body.dependencies.iter().copied());
        closure.insert(id, fact);
    }
    let references = pinned(view, closure.values().copied())?;
    Some(Material {
        genesis: view.genesis.clone(),
        references,
        facts: closure.into_values().cloned().collect(),
    })
}

/// The terminal fields exactly as the header carries them.
fn terminal_fields(terminal: &Terminal) -> Vec<u8> {
    let mut out = Vec::with_capacity(TERMINAL_FIELDS);
    out.push(match terminal.mode {
        TerminalMode::RecipientRemoved => 1,
        TerminalMode::SenderLeaves => 2,
    });
    out.extend_from_slice(terminal.profile.as_uuid().as_bytes());
    match terminal.generation {
        Generation::Initial => {
            out.push(0);
            out.extend_from_slice(&[0; 32]);
        }
        Generation::Granted(id) => {
            out.push(1);
            out.extend_from_slice(&id.0);
        }
    }
    out.extend_from_slice(&terminal.loss.0);
    out
}

/// The encoded frames of one transfer, its header then its chunks, and its
/// id. A normal transfer's payload is purpose 1 then the material; a
/// terminal's is purpose 2, its exact header fields, then the material.
pub(super) fn frames(
    material: &Material,
    terminal: Option<Terminal>,
) -> Option<(TransferId, Vec<Vec<u8>>)> {
    let mut payload = match &terminal {
        None => vec![1],
        Some(terminal) => {
            let mut payload = vec![2];
            payload.extend_from_slice(&terminal_fields(terminal));
            payload
        }
    };
    payload.extend_from_slice(&material.encode().ok()?);
    let transfer = TransferId::of_payload(&payload);
    let mut out = vec![
        Frame::Header {
            transfer,
            total: u32::try_from(payload.len()).ok()?,
            facts: u16::try_from(material.facts.len()).ok()?,
            references: u16::try_from(material.references.len()).ok()?,
            terminal,
        }
        .encode()
        .ok()?,
    ];
    for (index, chunk) in payload.chunks(CHUNK_BYTES).enumerate() {
        out.push(
            Frame::Chunk {
                transfer,
                offset: u32::try_from(index * CHUNK_BYTES).ok()?,
                bytes: chunk.to_vec(),
            }
            .encode()
            .ok()?,
        );
    }
    Some((transfer, out))
}

/// One incoming transfer being assembled, with what its header promised.
pub(super) struct Inbound {
    pub(super) facts: usize,
    pub(super) references: usize,
    pub(super) terminal: Option<Terminal>,
    pub(super) assembly: Assembly,
}

impl Inbound {
    /// From a Header, checked against governance's own bounds before
    /// anything is reserved.
    pub(super) fn of(
        transfer: TransferId,
        total: u32,
        facts: u16,
        references: u16,
        terminal: Option<Terminal>,
    ) -> Result<Self, Malformed> {
        if references == 0 || usize::from(references) > MAX_REFERENCES {
            return Err(Malformed);
        }
        Ok(Self {
            facts: usize::from(facts),
            references: usize::from(references),
            terminal,
            assembly: Assembly::new(transfer, total)?,
        })
    }
}

/// Whether `material` is exactly what a terminal for `loss` carries: the loss
/// fact and its whole dependency closure, each once and nothing else, and
/// exactly the references the closure's Grants pin with the genesis pin's.
fn exactly_the_loss_closure(material: &Material, loss: FactId) -> bool {
    let mut by_id = BTreeMap::new();
    for fact in &material.facts {
        let Ok(id) = fact.id() else {
            return false;
        };
        if by_id.insert(id, fact).is_some() {
            return false;
        }
    }
    let mut reached = BTreeSet::new();
    let mut pending = vec![loss];
    while let Some(id) = pending.pop() {
        if !reached.insert(id) {
            continue;
        }
        let Some(fact) = by_id.get(&id) else {
            return false;
        };
        pending.extend(fact.body.dependencies.iter().copied());
    }
    if reached.len() != by_id.len() {
        return false;
    }
    let mut pins: BTreeSet<_> = by_id
        .values()
        .filter_map(|fact| match &fact.body.action {
            Action::Grant { pin: Some(pin), .. } => Some(*pin),
            _ => None,
        })
        .collect();
    pins.insert(material.genesis.body.basis.actor.binding);
    let mut sent = BTreeSet::new();
    for reference in &material.references {
        match reference.id() {
            Ok(id) if sent.insert(id) => {}
            _ => return false,
        }
    }
    sent == pins
}

/// What a complete transfer came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    /// Everything in it was already held, byte for byte.
    Held,
    /// Taken: auth holds it now.
    Added,
    /// Not taken, and why: no acknowledgement.
    Refused(Reason),
    /// Something an honest device never sends: counts or terminal fields
    /// other than the header's, material that does not decode, a terminal
    /// that is not exactly its loss closure, or a structural, pin or
    /// signature failure. The session ends.
    Malformed,
}

/// Judge a complete payload and, if it passes, take it into `auth`. A
/// terminal's loss must be exactly the one its mode allows: a removal of this
/// side's member by the peer, or the peer's own Leave. Blocks on auth's write:
/// call it off the async threads.
pub(super) fn judge<R: FactRepository>(
    auth: &Auth<R>,
    payload: &[u8],
    promised: &Inbound,
    own: &Member,
    peer: &Member,
) -> Verdict {
    let rest = match (&promised.terminal, payload.first()) {
        (None, Some(1)) => &payload[1..],
        (Some(terminal), Some(2)) => {
            if payload.get(1..1 + TERMINAL_FIELDS) != Some(&terminal_fields(terminal)[..]) {
                return Verdict::Malformed;
            }
            &payload[1 + TERMINAL_FIELDS..]
        }
        _ => return Verdict::Malformed,
    };
    let Ok(material) = Material::decode(rest) else {
        return Verdict::Malformed;
    };
    if material.facts.len() != promised.facts || material.references.len() != promised.references {
        return Verdict::Malformed;
    }
    let (loss, ends) = match &promised.terminal {
        None => (None, None),
        Some(terminal) => {
            if !exactly_the_loss_closure(&material, terminal.loss) {
                return Verdict::Malformed;
            }
            let Some(loss) = material
                .facts
                .iter()
                .find(|fact| fact.id().is_ok_and(|id| id == terminal.loss))
            else {
                return Verdict::Malformed;
            };
            let by_peer =
                loss.body.actor == peer.actor && loss.body.issuer_generation == peer.generation;
            let exact = match (terminal.mode, &loss.body.action) {
                (TerminalMode::RecipientRemoved, Action::Remove { target, expected }) => {
                    terminal.profile == own.actor.profile
                        && terminal.generation == own.generation
                        && *target == own.actor.profile
                        && expected.generation == own.generation
                }
                (TerminalMode::SenderLeaves, Action::Leave { expected }) => {
                    terminal.profile == peer.actor.profile
                        && terminal.generation == peer.generation
                        && expected.generation == peer.generation
                }
                _ => false,
            };
            // Who the loss is by and whom it ends depend on each side's view
            // of the parties' generations, which can differ for a moment: a
            // refusal, never malformed.
            if !by_peer || !exact {
                return Verdict::Refused(Reason::PayloadRefused);
            }
            (Some(terminal.loss), Some(terminal.profile))
        }
    };
    match auth.union_foreign(
        &material.genesis,
        &material.references,
        &material.facts,
        &peer.actor,
        peer.generation,
        loss,
        ends,
    ) {
        Ok(true) => Verdict::Added,
        Ok(false) => Verdict::Held,
        Err(Refusal::Foreign(ForeignRefusal::Invalid)) => Verdict::Malformed,
        Err(Refusal::Foreign(ForeignRefusal::NoCurrentWitness)) => {
            Verdict::Refused(Reason::NoCurrentWitness)
        }
        Err(Refusal::Foreign(ForeignRefusal::MissingAncestors)) => {
            Verdict::Refused(Reason::MissingAncestors)
        }
        Err(Refusal::Foreign(_)) => Verdict::Refused(Reason::PayloadRefused),
        Err(Refusal::Unknown | Refusal::Retired) => Verdict::Refused(Reason::AuthorityChanged),
        Err(_) => Verdict::Refused(Reason::GovernancePending),
    }
}
