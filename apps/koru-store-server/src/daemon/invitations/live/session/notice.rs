// SPDX-License-Identifier: MPL-2.0

//! **A member removed while apart is told when it comes back.**
//!
//! While both are connected, a removal reaches the removed member on the
//! session as a terminal transfer ([`super::hold`]). A member whose copy was
//! apart at that moment dials the remover later with a Begin the remover's
//! roster no longer names. Before this module that Begin was refused and the
//! removed person went on seeing a workspace where nobody is ever connected.
//! Now the remover answers it with the same signed removal, and the removed
//! side judges it exactly as it judges a removal on a session.
//!
//! **The handshake for a removed member** (approved wire change, 2026-11-16).
//! The first three frames are the ordinary ones; the answerer's fourth is the
//! final notice in Ready's place, sent only with the removal right behind it:
//!
//! | # | Direction | Frame |
//! | --- | --- | --- |
//! | 1 | opener to answerer | Begin, unchanged |
//! | 2 | answerer to opener | Challenge, unchanged |
//! | 3 | opener to answerer | Proof, unchanged |
//! | 4 | answerer to opener | `Unavailable(5, authority changed; no transfer)` instead of Ready |
//! | 5 | answerer to opener | the removal as a terminal transfer (header, chunks), at once |
//! | 6 | opener to answerer | `Accepted(terminal)`, or `Unavailable(reason, transfer)` |
//!
//! A removal that cannot be sent (past a terminal's bounds) sends neither 4
//! nor 5: the Begin is refused. An opener of an earlier build reads frame 4
//! where it expects Ready and refuses, as it was refused before. An answerer
//! of an earlier build never sends frame 4: it refuses the Begin, as before.
//!
//! **Who is answered so, in memory only.** A Begin the roster refused is
//! looked up in the removals the roster's own capture found ([`removals`]):
//! a member whose membership a Remove by this side's own Actor, at its
//! current generation, ended, at the generation and with the pinned
//! reference the Begin names exactly. Under Q49 only a fact's author sends
//! it, so a member someone else removed is refused as before. Anyone else
//! is refused before any Store turn, exactly as before, and so is a member
//! the remover chose not to tell.
//!
//! **What it costs the remover.** One answer per removed member per
//! [`NOTICE_EVERY`], none at all once one was accepted (for the life of this
//! process), and one answer at a time on the whole device, so answers take
//! at most one of the four incoming handshake places; every other Begin is
//! refused by the same in-memory check as before. An answer is one cheap
//! Store turn to check the roster is current, one live signature (the
//! signer's own bound applies), and at most `3 + C` frame turns, `C` the
//! closure's chunks (one for any ordinary workspace). It waits at most
//! [`ANSWER_WAIT`] for each of the removed side's two answers, and the
//! handshake's 25 s deadline bounds it all. Nothing is sent again.
//!
//! **What the removed member learns: its removal, as a connected member
//! would.** The material is the removal's whole dependency closure
//! ([`exchange::terminal_frames`]), exactly what a removal on a session
//! carries, within the same bounds: every membership fact the removal was
//! made over, which the member held the right to read until it, and nothing
//! made after it. No document crosses; the receiver refuses anything beyond
//! the closure as malformed.
//!
//! **The removed side** judges it with [`super::judging`], the judgement a
//! terminal gets on a session: a real, signed removal of exactly this member
//! by exactly the authenticated peer, permitted by what this side holds, and
//! effective. A refusal costs the remover this pair's judgement back-off; a
//! malformed one bars it ([`MISBEHAVED_WAIT`]). Once committed, everything
//! that follows an accepted removal follows here too: the catalog's
//! watchers, the next scan (the roster goes), and the open documents of the
//! workspace re-authorized, which is how the app shows "No longer shared
//! with you".
//!
//! **The remover's choice not to tell** is kept on the remover's device only
//! (the Store's `untold_removals`, read at each capture). With it, neither a
//! Begin of theirs is answered nor, while connected, is the removal sent:
//! the session ends without a word, and their Begins are refused as before.
use super::*;

/// How often one removed member's Begin may be answered with its removal.
/// The removed side dials on its own back-off, 60 s at its longest, so an
/// honest one is answered on its first dial and, if that answer did not
/// land, at most a minute later.
const NOTICE_EVERY: Duration = Duration::from_secs(60);

/// How long the remover waits for each of the removed side's answers (its
/// Proof, then its answer to the removal), and for the removal's frames to
/// be taken. An honest device answers both in
/// milliseconds; one whose signer or judging place is busy past this is
/// answered again on a later dial. Short, so a removed member that stalls
/// holds the one place answers may take for a few seconds only.
const ANSWER_WAIT: Duration = Duration::from_secs(5);

/// A removal by this side's own Actor, at its current generation, that
/// ended a membership: what a Begin must name exactly to be answered with
/// it (the removed member's generation and pinned reference), and the loss
/// fact the terminal carries.
#[derive(Clone)]
pub(in crate::daemon) struct Removed {
    generation: Generation,
    reference: BindingReference,
    loss: FactId,
    /// The remover chose not to tell them (kept on this device only, in the
    /// Store's `untold_removals`): neither a Begin of theirs nor the session
    /// they hold is answered with it.
    untold: bool,
}

/// Every removal at `identity`'s cut that this side may tell, by removed
/// Profile: a membership the projection shows ended, whose closing fact is a
/// Remove of exactly that Profile at that generation, signed by this side's
/// own Actor at its current generation (what the removed side's judgement
/// asks of its peer), with the reference that generation was pinned to, and
/// whether `untold` (the remover's stored choice) says not to tell it.
/// Computed once per capture, so a Begin costs a lookup.
pub(in crate::daemon) fn removals(
    identity: &CollaboratorIdentity,
    projection: Option<&GovernanceProjection>,
    untold: impl Fn(ProfileId, Generation) -> bool,
) -> BTreeMap<ProfileId, Removed> {
    let mut found = BTreeMap::new();
    let Some(projection) = projection else {
        return found;
    };
    let governance = identity.governance();
    let (Ok(facts), Ok(references)) = (governance.facts(), governance.references()) else {
        return found;
    };
    for (profile, (generation, ended_by, role)) in &projection.members {
        let (None, Some(ended_by)) = (role, ended_by) else {
            continue;
        };
        let Some(fact) = facts.get(ended_by) else {
            continue;
        };
        let Action::Remove { target, expected } = &fact.body.action else {
            continue;
        };
        if target != profile
            || expected.generation != *generation
            || fact.body.actor != identity.actor
            || fact.body.issuer_generation != identity.generation
        {
            continue;
        }
        let Some(reference) = projection
            .pin(*profile)
            .and_then(|pin| references.get(&pin))
        else {
            continue;
        };
        found.insert(
            *profile,
            Removed {
                generation: *generation,
                reference: reference.clone(),
                loss: *ended_by,
                untold: untold(*profile, *generation),
            },
        );
    }
    found
}

/// Whether this side removed `profile` in `workspace` and chose not to tell
/// them: the session it holds with them ends without a word.
pub(in crate::daemon) fn untold(
    shared: &Shared,
    workspace: WorkspaceId,
    profile: ProfileId,
) -> bool {
    shared.roster(workspace).is_some_and(|roster| {
        roster
            .removed
            .get(&profile)
            .is_some_and(|removed| removed.untold)
    })
}

/// The removal `roster` holds for a Begin naming `generation` and
/// `reference` in `genesis`, if the Begin names it exactly.
fn removal_in(
    roster: &Roster,
    genesis: FactId,
    generation: Generation,
    reference: &BindingReference,
) -> Option<Removed> {
    if roster.own.identity.genesis != genesis || roster.members.contains_key(&reference.profile()) {
        return None;
    }
    roster
        .removed
        .get(&reference.profile())
        .filter(|removed| {
            !removed.untold && removed.generation == generation && removed.reference == *reference
        })
        .cloned()
}

/// The answerer's check for a Begin its roster refused, in memory only,
/// before any place is taken: whether it is a member this side removed.
pub(in crate::daemon) fn removal(
    shared: &Shared,
    workspace: WorkspaceId,
    genesis: FactId,
    generation: Generation,
    reference: &BindingReference,
) -> Option<Removed> {
    removal_in(
        shared.roster(workspace)?.as_ref(),
        genesis,
        generation,
        reference,
    )
}

/// One removed membership: the workspace, the Profile and the generation
/// that was removed. A person admitted again and removed again (a rejoin,
/// Q66) is another membership, told of its own removal.
type Membership = (WorkspaceId, ProfileId, [u8; 32]);

fn membership(key: &Key, generation: Generation) -> Membership {
    let generation = match generation {
        Generation::Initial => [0; 32],
        Generation::Granted(grant) => grant.0,
    };
    (key.0, key.1, generation)
}

/// Per removed membership: when its Begin was last answered with its
/// removal, and whether it accepted one. In memory: a restart answers each
/// once more.
#[derive(Default)]
pub(in crate::daemon) struct Notices {
    answered: Mutex<HashMap<Membership, (Instant, bool)>>,
    /// An answer runs ([`Answering`]).
    busy: std::sync::atomic::AtomicBool,
    /// Test only: a shorter [`NOTICE_EVERY`], counts, and a remover that
    /// sends a wrong notice.
    #[cfg(test)]
    pub(in crate::daemon) every: Mutex<Option<Duration>>,
    #[cfg(test)]
    pub(in crate::daemon) forge: std::sync::atomic::AtomicU8,
    /// Begins answered (a Challenge sent), removals not sent because they
    /// were past a terminal's bounds, removals sent and accepted; on
    /// the removed side, removals committed and refused.
    #[cfg(test)]
    pub(in crate::daemon) answered_begins: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    pub(in crate::daemon) withheld: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    pub(in crate::daemon) sent: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    pub(in crate::daemon) accepted: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    pub(in crate::daemon) taken: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    pub(in crate::daemon) refused: std::sync::atomic::AtomicUsize,
}

/// The test remover's wrong notices ([`Notices::forge`]).
#[cfg(test)]
pub(in crate::daemon) const FORGE_OTHER_FACT: u8 = 1;
#[cfg(test)]
pub(in crate::daemon) const FORGE_BAD_SIGNATURE: u8 = 2;

impl Notices {
    fn every(&self) -> Duration {
        #[cfg(test)]
        if let Some(every) = *self.every.lock().unwrap() {
            return every;
        }
        NOTICE_EVERY
    }

    /// Whether `key`'s Begin may be answered now, recording it if so: never
    /// after an accepted one, and at most once per [`NOTICE_EVERY`].
    /// The answer's place, held until it is dropped: none while another
    /// answer runs, whoever it is for, so answers take at most one of the
    /// four incoming handshake places at a time.
    pub(in crate::daemon) fn reserve(
        &self,
        key: &Key,
        generation: Generation,
    ) -> Option<Answering<'_>> {
        let key = &membership(key, generation);
        let every = self.every();
        let Ok(mut answered) = self.answered.lock() else {
            return None;
        };
        let now = Instant::now();
        if self.busy.load(Ordering::SeqCst)
            || answered
                .get(key)
                .is_some_and(|(at, told)| *told || now.duration_since(*at) < every)
        {
            return None;
        }
        // What is past its wait and not told holds nothing: let it go.
        answered.retain(|_, (at, told)| *told || now.duration_since(*at) < every);
        answered.insert(*key, (now, false));
        self.busy.store(true, Ordering::SeqCst);
        Some(Answering(self))
    }

    fn told(&self, key: &Key, generation: Generation) {
        if let Ok(mut answered) = self.answered.lock() {
            answered.insert(membership(key, generation), (Instant::now(), true));
        }
    }
}

/// The one answer running at a time ([`Notices::reserve`]); dropping it,
/// however the answer ended, lets the next one run.
pub(in crate::daemon) struct Answering<'a>(&'a Notices);

impl Drop for Answering<'_> {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::SeqCst);
    }
}

/// What the Begin said, for the answer.
pub(in crate::daemon) struct Begun {
    pub(in crate::daemon) workspace: WorkspaceId,
    pub(in crate::daemon) genesis: FactId,
    pub(in crate::daemon) generation: Generation,
    pub(in crate::daemon) reference: BindingReference,
    pub(in crate::daemon) nonce: [u8; 32],
    pub(in crate::daemon) peer: Actor,
    pub(in crate::daemon) remote: [u8; 32],
}

/// The remover's side: answer a removed member's Begin with its removal
/// (the frames in the module documentation). Always ends in a refusal, the
/// session never reaching Ready; the caller resets what is left.
#[allow(clippy::too_many_arguments)]
pub(in crate::daemon) async fn answer(
    state: &Arc<AppState>,
    local: &Arc<LocalAuthority>,
    shared: &Arc<Shared>,
    mut transport: CollaboratorSession,
    begun: Begun,
    answering: Answering<'_>,
    deadline: Instant,
    lifetime: &Arc<authority::Lifetime>,
) -> Error {
    let Begun {
        workspace,
        genesis,
        generation,
        reference,
        nonce: opener_nonce,
        peer,
        remote,
    } = begun;
    let key = (workspace, peer.profile);
    let answered = tokio::time::timeout_at(deadline, async {
        #[cfg(test)]
        shared
            .notices
            .answered_begins
            .fetch_add(1, Ordering::SeqCst);
        // The roster the Begin matched must be the current one, and still
        // hold the removal (a member admitted again since is not answered
        // so; its next Begin is admitted).
        let roster = current_roster(state, local, shared, workspace).await?;
        let removed = removal_in(&roster, genesis, generation, &reference).ok_or_else(refused)?;
        let own = roster.own.clone();
        let local_endpoint = own.reference.actor().endpoint;
        if local_endpoint == remote {
            return Err(refused());
        }
        let opener = Context {
            workspace,
            genesis,
            actor: peer.clone(),
            generation,
            claimant_endpoint: remote,
            provider_endpoint: local_endpoint,
            scope: Scope::Live,
            nonce: nonce()?,
        };
        let answerer = Context {
            workspace,
            genesis,
            actor: own.identity.actor.clone(),
            generation: own.identity.generation,
            claimant_endpoint: local_endpoint,
            provider_endpoint: remote,
            scope: Scope::Live,
            nonce: opener_nonce,
        };
        let proof = sign(state, shared, &answerer).await?;
        let sender = transport.frame_sender();
        let control = transport.control();
        let publish = |frame: Vec<u8>| {
            let (sender, control) = (&sender, &control);
            let identity = &own.identity;
            async move { publish_identity(state, identity, sender, control, lifetime, &frame).await }
        };
        publish(
            Frame::Challenge {
                initiator: opener.clone(),
                provider: answerer,
                reference: own.reference.clone(),
                signature: proof,
            }
            .encode()?,
        )
        .await?;
        let Frame::Proof(proof) = tokio::time::timeout(ANSWER_WAIT, receive(&mut transport))
            .await
            .map_err(|_| refused())??
        else {
            return Err(refused());
        };
        // Nothing about the removal goes out before the opener proved it is
        // the removed member's pinned device.
        check_proof(&opener, &reference, &proof)?;
        let identity = own.identity.clone();
        let target = peer.profile;
        #[cfg(test)]
        let forge = shared.notices.forge.load(Ordering::SeqCst);
        // The removal and its whole dependency closure, as a removal on a
        // session carries it and within the same bounds; one past them is
        // not sent.
        let built = tokio::task::spawn_blocking(move || {
            let governance = identity.governance();
            #[cfg(test)]
            if forge != 0 {
                return forged(governance, forge, target, &removed);
            }
            exchange::terminal_frames(
                governance,
                TerminalMode::RecipientRemoved,
                target,
                removed.generation,
                removed.loss,
            )
        })
        .await
        .map_err(|_| refused())?;
        let Ok((transfer, frames)) = built else {
            #[cfg(test)]
            shared.notices.withheld.fetch_add(1, Ordering::SeqCst);
            return Ok(false);
        };
        // The final notice goes out only with the removal right behind it:
        // nothing tells the opener its membership is over unless the signed
        // removal that says so follows. An opener of an earlier build stops
        // at it (it wanted Ready). Sent within the same short wait as each
        // answer: an opener that never reads them holds nothing longer.
        let notice = Frame::Unavailable {
            reason: UnavailableReason::AuthorityChanged,
            transfer: None,
        }
        .encode()?;
        tokio::time::timeout(ANSWER_WAIT, async {
            publish(notice).await?;
            for frame in frames {
                publish(frame).await?;
            }
            Ok::<_, Error>(())
        })
        .await
        .map_err(|_| refused())??;
        #[cfg(test)]
        shared.notices.sent.fetch_add(1, Ordering::SeqCst);
        // Its one answer, within a short wait: nothing is sent again, and
        // anything else ends it at once.
        let answer = tokio::time::timeout(ANSWER_WAIT, transport.recv_frame())
            .await
            .map_err(|_| refused())?;
        match answer.map(|bytes| bytes.map(|bytes| Frame::decode(&bytes))) {
            Ok(Some(Ok(Frame::Accepted {
                kind: AcceptedKind::Terminal,
                transfer: id,
            }))) if id == transfer => Ok(true),
            Ok(Some(Ok(Frame::Unavailable {
                transfer: Some(id), ..
            }))) if id == transfer => Ok(false),
            _ => Err(refused()),
        }
    })
    .await;
    drop(answering);
    match answered {
        Ok(Ok(accepted)) => {
            if accepted {
                shared.notices.told(&key, generation);
                #[cfg(test)]
                shared.notices.accepted.fetch_add(1, Ordering::SeqCst);
            }
            // The last frame is not overtaken by a reset.
            if tokio::time::Instant::now() < deadline {
                linger(&mut transport, lifetime).await;
            }
        }
        Ok(Err(_)) | Err(_) => {}
    }
    refused()
}

/// A test remover's wrong notice: a terminal for a fact that is not the
/// removal (the removed member's own Grant, by the same author), or the
/// removal with its signature altered.
#[cfg(test)]
fn forged(
    governance: &Governance,
    forge: u8,
    target: ProfileId,
    removed: &Removed,
) -> Result<(TransferId, Vec<Vec<u8>>)> {
    use super::super::protocol::Terminal;
    use koru_store_core::collaborator_live::governance::Material;
    let loss = if forge == FORGE_OTHER_FACT {
        governance
            .facts()?
            .into_iter()
            .find(|(_, fact)| matches!(fact.body.action, Action::Grant { target: granted, .. } if granted == target))
            .map(|(id, _)| id)
            .ok_or_else(refused)?
    } else {
        removed.loss
    };
    let (mut facts, references) = governance.loss_closure(loss)?;
    if forge == FORGE_BAD_SIGNATURE {
        for fact in &mut facts {
            if fact.id().is_ok_and(|id| id == loss) {
                fact.signature[0] ^= 1;
            }
        }
    }
    let material = Material {
        genesis: governance.genesis()?,
        references,
        facts,
    };
    let terminal = Terminal {
        mode: TerminalMode::RecipientRemoved,
        profile: target,
        generation: removed.generation,
        loss,
    };
    let payload = exchange::terminal_payload(&terminal, &material)?;
    exchange::frames(&payload, &material, Some(terminal))
}

/// Whether the answerer's fourth frame says this opener's membership there
/// is over: a remover about to send it its removal.
pub(in crate::daemon) fn is_removal_answer(frame: &Frame) -> bool {
    matches!(
        frame,
        Frame::Unavailable {
            reason: UnavailableReason::AuthorityChanged,
            transfer: None,
        }
    )
}

/// The next frame and its bytes; `None` once the other side ended or reset.
async fn next(transport: &mut CollaboratorSession) -> Option<Result<(Frame, Vec<u8>)>> {
    match transport.recv_frame().await {
        Ok(Some(bytes)) => Some(Frame::decode(&bytes).map(|frame| (frame, bytes))),
        _ => None,
    }
}

/// What the opener holds once the answerer is authenticated, for taking a
/// removal in place of Ready.
pub(in crate::daemon) struct Opener<'a> {
    pub(in crate::daemon) workspace: WorkspaceId,
    pub(in crate::daemon) read: &'a Arc<CollaboratorRead>,
    pub(in crate::daemon) authority: &'a Arc<PeerAuthority>,
    pub(in crate::daemon) own: &'a Own,
    pub(in crate::daemon) peer: &'a Actor,
    pub(in crate::daemon) peer_generation: Generation,
}

/// The removed member's side, after [`is_removal_answer`]: take the removal
/// that follows as a terminal is taken on a session, judge it as one, answer
/// it. Every way out ends the dial without a session.
pub(in crate::daemon) async fn take(
    state: &Arc<AppState>,
    local: &Arc<LocalAuthority>,
    shared: &Arc<Shared>,
    transport: &mut CollaboratorSession,
    opener: Opener<'_>,
    lifetime: &Arc<authority::Lifetime>,
) {
    let Opener {
        workspace,
        read,
        authority,
        own,
        peer,
        peer_generation,
    } = opener;
    let key = (workspace, peer.profile);
    let sender = transport.frame_sender();
    let control = transport.control();
    // Exactly one terminal transfer of this member's removal; anything else
    // is not an honest device's.
    let malformed = || {
        #[cfg(test)]
        shared.notices.refused.fetch_add(1, Ordering::SeqCst);
        shared.misbehaved(&key);
    };
    let (header, header_bytes) = match next(transport).await {
        None => return,
        Some(Ok((
            frame @ Frame::GovernanceHeader {
                terminal:
                    Some(super::super::protocol::Terminal {
                        mode: TerminalMode::RecipientRemoved,
                        ..
                    }),
                ..
            },
            bytes,
        ))) => (frame, bytes),
        Some(_) => return malformed(),
    };
    let Ok(mut inbound) = exchange::inbound(&header) else {
        return malformed();
    };
    let payload = loop {
        match next(transport).await {
            None => return,
            Some(Ok((frame @ Frame::Chunk { .. }, _))) => match inbound.assembly.push(frame) {
                Ok(None) => {}
                Ok(Some(payload)) => break payload,
                Err(_) => return malformed(),
            },
            Some(_) => return malformed(),
        }
    };
    let parties = || exchange::Parties {
        own: own.identity.actor.clone(),
        own_generation: own.identity.generation,
        peer: peer.clone(),
        peer_generation,
    };
    let weak = Arc::downgrade(state);
    // Judged again, a moment apart, while its judgement cannot finish (the
    // device's membership place busy, the stored position moved under its
    // commit), as a session's first terminal is.
    let mut tries = 0;
    loop {
        // The header decoded once already: decoded again for each judgement,
        // which takes what it promised by value.
        let Ok(promised) = Frame::decode(&header_bytes).and_then(|frame| exchange::inbound(&frame))
        else {
            return malformed();
        };
        let judged = judging(
            &weak,
            local,
            shared,
            read,
            authority,
            promised,
            payload.clone(),
            parties(),
            workspace,
        )
        .await;
        match judged {
            Judged::Ended(transfer) | Judged::Held(transfer, AcceptedKind::Terminal) => {
                #[cfg(test)]
                shared.notices.taken.fetch_add(1, Ordering::SeqCst);
                // This side's membership is over: only the session and its
                // own binding stand behind the answer.
                let _ = publish_control(
                    local,
                    workspace,
                    &own.identity.actor,
                    &sender,
                    &control,
                    lifetime,
                    &accepted(AcceptedKind::Terminal, transfer),
                )
                .await;
                linger(transport, lifetime).await;
                return;
            }
            Judged::Refused(_, UnavailableReason::GovernancePending) if tries < TERMINAL_TRIES => {
                tries += 1;
                tokio::time::sleep(REPLY_RETRY).await;
            }
            Judged::Refused(transfer, reason) => {
                #[cfg(test)]
                shared.notices.refused.fetch_add(1, Ordering::SeqCst);
                let _ = publish_read(
                    state,
                    read,
                    authority,
                    &sender,
                    &control,
                    Some(&unavailable(reason, transfer)),
                )
                .await;
                return;
            }
            Judged::Malformed => return malformed(),
            Judged::Held(..) | Judged::Committed(..) | Judged::Content(..) => return,
        }
    }
}
