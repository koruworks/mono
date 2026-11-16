// SPDX-License-Identifier: MPL-2.0

//! Membership facts across a live session: what to send, the frames that
//! carry it, and the judgement of what arrives. Pure: nothing here holds the
//! Store mutex, a fence or the transport; the session owns all of that.
//!
//! **Who sends what.** Each side's `GovernanceHave` names its cut (the hash
//! of its full held material) and every fact id it holds. On a peer's Have
//! whose cut differs, a side sends the facts the peer lacks that the peer can
//! accept from it under the conservative rule: authored by this side's own
//! Actor at its current generation, with every dependency either held by the
//! peer or sent along. Facts only a third party could vouch for are never
//! sent. A side sends at most once per pair of cuts (its own, the peer's); a
//! refusal is not retried until either cut moves, so two sides that cannot
//! accept each other's facts stop after one transfer each. Equal fact ids
//! with different cuts are answered once with `Unavailable`, never a loop.
use super::protocol::{
    AcceptedKind, CHUNK_BYTES, Frame, Terminal, TerminalMode, UnavailableReason,
};
use super::transfer::Transfer;
use koru_store_core::collaboration::{
    self as history, Action, Actor, Authority, FactId, ForeignCandidate, ForeignRefusal,
    Generation, Governance, SignedFact,
};
use koru_store_core::collaborator_live::TransferId;
use koru_store_core::collaborator_live::governance::Material;
use koru_store_core::service::CollaboratorRead;
use koru_store_core::{Code, Error, Result};
use std::collections::{BTreeMap, BTreeSet};

/// A terminal payload's fields after its purpose byte: mode, target Profile,
/// target generation, loss fact (1 + 16 + 33 + 32).
pub(super) const TERMINAL_FIELDS: usize = 82;

fn invalid() -> Error {
    Error::bare(Code::InvalidRequest)
}

/// The terminal fields exactly as the header carries them.
pub(super) fn terminal_fields(terminal: &Terminal) -> Vec<u8> {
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

/// What this side sends a peer whose fact ids are `peer`: see the module
/// documentation. `None`: nothing the peer could accept from this side.
pub(super) fn outgoing(
    governance: &Governance,
    own: &Actor,
    generation: Generation,
    peer: &BTreeSet<FactId>,
) -> Result<Option<Material>> {
    let facts = governance.facts()?;
    let mut send: BTreeMap<FactId, SignedFact> = facts
        .iter()
        .filter(|(id, fact)| {
            !peer.contains(id)
                && fact.body.actor == *own
                && fact.body.issuer_generation == generation
        })
        .map(|(id, fact)| (*id, fact.clone()))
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
        return Ok(None);
    }
    // The pins of the Grants sent, and the genesis pin's reference, which
    // every transfer carries (the header counts at least one).
    let references = governance.references()?;
    let genesis = governance.genesis()?;
    let pinned = send
        .values()
        .filter_map(|fact| match &fact.body.action {
            Action::Grant { pin: Some(pin), .. } => Some(*pin),
            _ => None,
        })
        .chain(std::iter::once(genesis.body.basis.actor.binding))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|pin| references.get(&pin).cloned().ok_or_else(invalid))
        .collect::<Result<Vec<_>>>()?;
    Ok(Some(Material {
        genesis,
        references: pinned,
        facts: send.into_values().collect(),
    }))
}

/// A normal transfer's payload: purpose 1, then the material.
pub(super) fn normal_payload(material: &Material) -> Result<Vec<u8>> {
    let mut payload = vec![1];
    payload.extend_from_slice(&material.encode()?);
    Ok(payload)
}

/// A terminal transfer's payload: purpose 2, its exact header fields, then
/// the material of the loss closure.
pub(super) fn terminal_payload(terminal: &Terminal, material: &Material) -> Result<Vec<u8>> {
    let mut payload = vec![2];
    payload.extend_from_slice(&terminal_fields(terminal));
    payload.extend_from_slice(&material.encode()?);
    Ok(payload)
}

/// The encoded frames of one transfer: its header, then full chunks and the
/// remainder. Answers the transfer's id with them.
pub(super) fn frames(
    payload: &[u8],
    material: &Material,
    terminal: Option<Terminal>,
) -> Result<(TransferId, Vec<Vec<u8>>)> {
    let transfer = TransferId::of_payload(payload);
    let mut out = vec![
        Frame::GovernanceHeader {
            transfer,
            total: u32::try_from(payload.len()).map_err(|_| invalid())?,
            facts: u16::try_from(material.facts.len()).map_err(|_| invalid())?,
            references: u16::try_from(material.references.len()).map_err(|_| invalid())?,
            terminal,
        }
        .encode()?,
    ];
    for (index, chunk) in payload.chunks(CHUNK_BYTES).enumerate() {
        out.push(
            Frame::Chunk {
                transfer,
                offset: u32::try_from(index * CHUNK_BYTES).map_err(|_| invalid())?,
                bytes: chunk.to_vec(),
            }
            .encode()?,
        );
    }
    Ok((transfer, out))
}

/// One incoming transfer being assembled, with what its header promised.
pub(super) struct Inbound {
    pub(super) id: TransferId,
    pub(super) facts: usize,
    pub(super) references: usize,
    pub(super) terminal: Option<Terminal>,
    pub(super) assembly: Transfer,
}

/// A governance header, checked against governance's own bounds (the
/// whole-unit byte budget, the fact and reference counts) before anything is
/// reserved: a claim past them refuses at once, at no cost in proportion.
pub(super) fn inbound(header: &Frame) -> Result<Inbound> {
    let Frame::GovernanceHeader {
        transfer,
        total,
        facts,
        references,
        terminal,
    } = header
    else {
        return Err(invalid());
    };
    // The codec's own bound: a whole transfer, purpose and terminal fields
    // included, within the unit's byte budget, and at least one reference.
    if *total as usize > history::MAX_UNIT_BYTES
        || *references == 0
        || usize::from(*facts) > history::MAX_FACTS + history::MAX_MEMBER_PROFILES
        || usize::from(*references) > history::MAX_FACTS + 1
    {
        return Err(Error::bare(Code::PayloadTooLarge));
    }
    Ok(Inbound {
        id: *transfer,
        facts: usize::from(*facts),
        references: usize::from(*references),
        terminal: terminal.clone(),
        assembly: Transfer::from_header(header)?,
    })
}

/// What a complete transfer comes to.
pub(super) enum Verdict {
    /// Everything in it is already held, byte for byte.
    Held,
    /// New facts to persist.
    Candidate(ForeignCandidate),
    /// Not accepted, and why: no acknowledgement.
    Refused(UnavailableReason),
    /// Something an honest device never sends, whatever the timing: a
    /// purpose, terminal fields or counts other than the header's (the
    /// sender builds both from one payload), material that does not decode
    /// (it encoded it), a terminal whose loss is missing from its material or
    /// whose material is not exactly the loss closure (the closure is a
    /// function of the material alone), or a structural, pin or signature
    /// failure (`ForeignRefusal::Invalid`). The session ends.
    Malformed,
}

fn refusal(reason: ForeignRefusal) -> Verdict {
    Verdict::Refused(match reason {
        ForeignRefusal::NoCurrentWitness => UnavailableReason::NoCurrentWitness,
        ForeignRefusal::MissingAncestors => UnavailableReason::MissingAncestors,
        ForeignRefusal::NotPermitted | ForeignRefusal::HistoryFull => {
            UnavailableReason::PayloadRefused
        }
        ForeignRefusal::Invalid => return Verdict::Malformed,
    })
}

/// Whether `material` is exactly what a terminal for `loss` carries: the loss
/// fact and its whole dependency closure, each once and nothing else, and
/// exactly the references the closure's Grants pin with the genesis pin's,
/// each once ([`Governance::loss_closure`]).
pub(super) fn exactly_the_loss_closure(material: &Material, loss: FactId) -> bool {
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

/// Who the session is between, as the proofs established it.
pub(super) struct Parties {
    pub(super) own: Actor,
    pub(super) own_generation: Generation,
    pub(super) peer: Actor,
    pub(super) peer_generation: Generation,
}

/// Judge a complete payload against `read`'s cut: its purpose and terminal
/// fields as the header said, the material's shape and counts as the header
/// said, a terminal's loss exactly the one the mode allows, then the
/// conservative rule (`CollaboratorRead::foreign_candidate`), and for a
/// terminal that the loss is effective in the candidate.
pub(super) fn judge(
    read: &CollaboratorRead,
    payload: &[u8],
    promised: &Inbound,
    parties: &Parties,
    authority: &dyn Authority,
) -> Verdict {
    let malformed = Verdict::Malformed;
    let rest = match (&promised.terminal, payload.first()) {
        (None, Some(1)) => &payload[1..],
        (Some(terminal), Some(2)) => {
            let fields = terminal_fields(terminal);
            if payload.get(1..1 + TERMINAL_FIELDS) != Some(&fields[..]) {
                return malformed;
            }
            &payload[1 + TERMINAL_FIELDS..]
        }
        _ => return malformed,
    };
    let Ok(material) = Material::decode(rest) else {
        return malformed;
    };
    if material.facts.len() != promised.facts || material.references.len() != promised.references {
        return malformed;
    }
    let target = match &promised.terminal {
        None => None,
        Some(terminal) => {
            if !exactly_the_loss_closure(&material, terminal.loss) {
                return malformed;
            }
            let Some(loss) = material
                .facts
                .iter()
                .find(|fact| fact.id().is_ok_and(|id| id == terminal.loss))
            else {
                return malformed;
            };
            let by_peer = loss.body.actor == parties.peer
                && loss.body.issuer_generation == parties.peer_generation;
            let exact = match (terminal.mode, &loss.body.action) {
                (TerminalMode::RecipientRemoved, Action::Remove { target, expected }) => {
                    terminal.profile == parties.own.profile
                        && terminal.generation == parties.own_generation
                        && *target == parties.own.profile
                        && expected.generation == parties.own_generation
                }
                (TerminalMode::SenderLeaves, Action::Leave { expected }) => {
                    terminal.profile == parties.peer.profile
                        && terminal.generation == parties.peer_generation
                        && expected.generation == parties.peer_generation
                }
                _ => false,
            };
            // Who the loss is by and whom it ends depend on each side's view
            // of the parties' generations, which can differ for a moment:
            // a refusal, never malformed.
            if !by_peer || !exact {
                return Verdict::Refused(UnavailableReason::PayloadRefused);
            }
            Some(terminal.profile)
        }
    };
    // A terminal carries its loss's history: the facts the loss depends on,
    // whoever signed them, judged as history only (see
    // `Governance::foreign_terminal_candidate`).
    let judged = match &promised.terminal {
        Some(terminal) => read.foreign_terminal_candidate(&material, terminal.loss, authority),
        None => read.foreign_candidate(&material, authority),
    };
    match judged {
        Ok(None) => Verdict::Held,
        Ok(Some(candidate)) => {
            if let Some(target) = target {
                // The loss must be effective: the member it ends is no
                // longer active in the candidate.
                let effective = candidate.unit.project(authority).is_ok_and(|projection| {
                    projection
                        .members
                        .get(&target)
                        .is_none_or(|(_, _, role)| role.is_none())
                });
                if !effective {
                    return Verdict::Refused(UnavailableReason::PayloadRefused);
                }
            }
            Verdict::Candidate(candidate)
        }
        Err(reason) => refusal(reason),
    }
}

/// The acknowledgement kind for a transfer.
pub(super) fn accepted_kind(terminal: &Option<Terminal>) -> AcceptedKind {
    if terminal.is_some() {
        AcceptedKind::Terminal
    } else {
        AcceptedKind::Governance
    }
}

/// The loss fact a terminal for `mode` carries, in `governance`: the removal
/// of `target` at `generation` by `author` (RecipientRemoved), or `author`'s
/// own Leave at `generation` (SenderLeaves).
pub(super) fn loss(
    governance: &Governance,
    mode: TerminalMode,
    author: &Actor,
    target: koru_store_core::ProfileId,
    generation: Generation,
) -> Result<Option<FactId>> {
    Ok(governance
        .facts()?
        .into_iter()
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
        .map(|(id, _)| id))
}

/// The frames of a terminal transfer for `loss` in `governance`.
pub(super) fn terminal_frames(
    governance: &Governance,
    mode: TerminalMode,
    target: koru_store_core::ProfileId,
    generation: Generation,
    loss: FactId,
) -> Result<(TransferId, Vec<Vec<u8>>)> {
    let (facts, references) = governance.loss_closure(loss)?;
    let material = Material {
        genesis: governance.genesis()?,
        references,
        facts,
    };
    let terminal = Terminal {
        mode,
        profile: target,
        generation,
        loss,
    };
    let payload = terminal_payload(&terminal, &material)?;
    frames(&payload, &material, Some(terminal))
}
