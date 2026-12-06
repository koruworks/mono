// SPDX-License-Identifier: MPL-2.0

//! A membership session's life after Ready ([`hold`]): keep the two
//! governances in step until the membership it proved is over.
//!
//! - Each side sends its Have at once, again whenever its governance moves,
//!   and as a heartbeat when it has sent nothing for [`Timing::idle`]. A
//!   session from which no valid frame arrived for [`Timing::silence`] ends.
//! - On a peer's Have whose cut differs from its own, a side sends what the
//!   peer lacks and can accept from it ([`super::exchange::outgoing`]), once
//!   per pair of cuts: a refusal is not retried until either cut moves.
//! - What arrives is judged and taken into auth through its one verified
//!   write ([`koru_auth_worker::Auth::union_foreign`]), off the async threads,
//!   and answered Accepted or Unavailable. Taking it closes and reopens the
//!   workspace in auth's gate, which is how every consumer hears membership
//!   changed. Something an honest device never sends ends the session.
//! - When this side's governance shows the peer's membership over, it sends
//!   the removal its own member made as a terminal (the peer learns it was
//!   removed) and ends; with no removal of its own to send, it says the
//!   membership is over and ends. When this side's own member left, it sends
//!   its Leave the same way. A terminal it receives and takes ends the
//!   session too.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use koru_auth_core::governance::FactId;
use koru_auth_core::governance::material::{GovernanceCut, TransferId};
use koru_auth_core::repository::{FactRepository, ScopeState};
use koru_auth_worker::{Auth, View};
use tokio::sync::watch;
use tokio::time::Instant;

use super::FrameSender;
use super::exchange::{self, Inbound, Verdict};
use super::handshake::{Established, member_of};
use super::protocol::{Frame, Reason, Terminal, TerminalMode};

/// The pace of a held session.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// A side that has sent nothing for this long sends its Have. Inside the
    /// channel's 120-second idle limit.
    pub idle: Duration,
    /// A session from which no valid frame arrived for this long ends: three
    /// heartbeats.
    pub silence: Duration,
    /// How often a side looks at its own governance for a change.
    pub recheck: Duration,
    /// How long a side that sent a terminal waits for the answer.
    pub answer: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(20),
            silence: Duration::from_secs(60),
            recheck: Duration::from_secs(1),
            answer: Duration::from_secs(10),
        }
    }
}

/// Why a held session ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// The transport ended, or this side was stopped.
    Closed,
    /// Nothing valid arrived for [`Timing::silence`].
    Silent,
    /// The peer sent what an honest device never sends.
    Malformed,
    /// The membership the session proved is over, on either side.
    MembershipOver,
}

async fn send(sender: &dyn FrameSender, frame: Frame) -> bool {
    match frame.encode() {
        Ok(bytes) => sender.send(bytes).await,
        Err(_) => false,
    }
}

/// Who a held session is between, without its transport.
struct Parties {
    workspace: koru_auth_core::WorkspaceId,
    genesis: FactId,
    own: super::handshake::Member,
    peer: super::handshake::Member,
}

/// The open, finalized view of the session's workspace, if there is one.
fn current<R: FactRepository>(auth: &Auth<R>, session: &Parties) -> Option<Arc<View>> {
    auth.view(session.workspace).filter(|view| {
        view.state == ScopeState::Active && view.genesis.id().ok() == Some(session.genesis)
    })
}

struct State {
    sender: Arc<dyn FrameSender>,
    /// The revision this side's last Have was built at.
    revision: Option<u64>,
    /// The revision this side last checked both memberships at. Apart from
    /// `revision`: a Have sent after taking a transfer does not check them.
    checked: Option<u64>,
    own_cut: Option<GovernanceCut>,
    peer_have: Option<(GovernanceCut, BTreeSet<FactId>)>,
    /// Pairs of cuts (this side's, the peer's) this side already sent for.
    sent: BTreeSet<([u8; 32], [u8; 32])>,
    last_sent: Instant,
    last_received: Instant,
    inbound: Option<Inbound>,
    /// A terminal this side sent, and until when it waits for the answer.
    terminal: Option<(TransferId, Instant)>,
}

impl State {
    async fn send(&mut self, frame: Frame) -> bool {
        self.last_sent = Instant::now();
        send(self.sender.as_ref(), frame).await
    }

    async fn send_all(&mut self, frames: Vec<Vec<u8>>) -> bool {
        self.last_sent = Instant::now();
        for frame in frames {
            if !self.sender.send(frame).await {
                return false;
            }
        }
        true
    }

    /// This side's Have from `view`.
    async fn have(&mut self, view: &View) -> bool {
        let Some((cut, facts)) = exchange::have(view) else {
            return false;
        };
        self.own_cut = Some(cut);
        self.revision = Some(view.revision);
        self.send(Frame::Have { cut, facts }).await
    }

    /// What the peer lacks and can take from this side, once per pair of
    /// cuts.
    async fn offer(&mut self, view: &View, session: &Parties) -> bool {
        let (Some(own), Some((peer, facts))) = (self.own_cut, self.peer_have.as_ref()) else {
            return true;
        };
        if own == *peer || !self.sent.insert((own.bytes(), peer.bytes())) {
            return true;
        }
        let Some(material) = exchange::outgoing(view, &session.own, facts) else {
            return true;
        };
        let Some((_, frames)) = exchange::frames(&material, None) else {
            return true;
        };
        self.send_all(frames).await
    }
}

/// Hold `session` until its membership is over, the transport ends, or
/// `stop` turns true. See the module documentation.
pub async fn hold<R: FactRepository + Send + 'static>(
    auth: Arc<Auth<R>>,
    session: Established,
    timing: Timing,
    mut stop: watch::Receiver<bool>,
) -> Ended {
    let Established {
        workspace,
        genesis,
        own,
        peer,
        mut transport,
        ..
    } = session;
    let session = Parties {
        workspace,
        genesis,
        own,
        peer,
    };
    let now = Instant::now();
    let mut state = State {
        sender: transport.sender(),
        revision: None,
        checked: None,
        own_cut: None,
        peer_have: None,
        sent: BTreeSet::new(),
        last_sent: now,
        last_received: now,
        inbound: None,
        terminal: None,
    };
    let ended = 'held: {
        let Some(view) = current(&auth, &session) else {
            break 'held Ended::MembershipOver;
        };
        if !state.have(&view).await {
            break 'held Ended::Closed;
        }
        state.checked = Some(view.revision);
        let mut tick = tokio::time::interval(timing.recheck);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                frame = transport.recv() => {
                    let Some(bytes) = frame else { break 'held Ended::Closed };
                    let Ok(frame) = Frame::decode(&bytes) else { break 'held Ended::Malformed };
                    state.last_received = Instant::now();
                    if let Some(ended) = received(&auth, &session, &mut state, frame).await {
                        break 'held ended;
                    }
                }
                _ = tick.tick() => {
                    if let Some(ended) = recheck(&auth, &session, &mut state, timing).await {
                        break 'held ended;
                    }
                }
                changed = stop.changed() => {
                    if changed.is_err() || *stop.borrow() {
                        break 'held Ended::Closed;
                    }
                }
            }
        }
    };
    // A membership that ended in order leaves the last answer to be read;
    // anything else resets the session.
    match ended {
        Ended::MembershipOver => transport.finish(),
        _ => transport.cancel(),
    }
    ended
}

/// One frame from the peer. `Some` ends the session.
async fn received<R: FactRepository + Send + 'static>(
    auth: &Arc<Auth<R>>,
    session: &Parties,
    state: &mut State,
    frame: Frame,
) -> Option<Ended> {
    match frame {
        Frame::Have { cut, facts } => {
            state.peer_have = Some((cut, facts.into_iter().collect()));
            let view = current(auth, session)?;
            if !state.offer(&view, session).await {
                return Some(Ended::Closed);
            }
            None
        }
        Frame::Header {
            transfer,
            total,
            facts,
            references,
            terminal,
        } => {
            // One transfer at a time: a second header before the first
            // completed is not what an honest sender does.
            if state.inbound.is_some() {
                return Some(Ended::Malformed);
            }
            match Inbound::of(transfer, total, facts, references, terminal) {
                Ok(inbound) => {
                    state.inbound = Some(inbound);
                    None
                }
                Err(_) => Some(Ended::Malformed),
            }
        }
        Frame::Chunk {
            transfer,
            offset,
            bytes,
        } => {
            let Some(inbound) = state.inbound.as_mut() else {
                return Some(Ended::Malformed);
            };
            let payload = match inbound.assembly.push(transfer, offset, &bytes) {
                Ok(None) => return None,
                Ok(Some(payload)) => payload,
                Err(_) => return Some(Ended::Malformed),
            };
            let inbound = state.inbound.take()?;
            let id = inbound.assembly.id();
            let terminal = inbound.terminal.is_some();
            let (judged_auth, own, peer) =
                (auth.clone(), session.own.clone(), session.peer.clone());
            let verdict = tokio::task::spawn_blocking(move || {
                exchange::judge(&judged_auth, &payload, &inbound, &own, &peer)
            })
            .await
            .unwrap_or(Verdict::Refused(Reason::GovernancePending));
            match verdict {
                Verdict::Malformed => Some(Ended::Malformed),
                Verdict::Refused(reason) => {
                    let sent = state
                        .send(Frame::Unavailable {
                            reason,
                            transfer: Some(id),
                        })
                        .await;
                    (!sent).then_some(Ended::Closed)
                }
                Verdict::Held | Verdict::Added => {
                    if !state.send(Frame::Accepted { transfer: id }).await {
                        return Some(Ended::Closed);
                    }
                    if terminal {
                        return Some(Ended::MembershipOver);
                    }
                    if verdict == Verdict::Added {
                        let view = current(auth, session)?;
                        if !state.have(&view).await {
                            return Some(Ended::Closed);
                        }
                    }
                    None
                }
            }
        }
        Frame::Accepted { transfer }
        | Frame::Unavailable {
            transfer: Some(transfer),
            ..
        } => {
            // The answer to a terminal this side sent ends the session; any
            // other answer only says what the peer did with a transfer.
            if state.terminal.is_some_and(|(sent, _)| sent == transfer) {
                return Some(Ended::MembershipOver);
            }
            None
        }
        Frame::Unavailable { transfer: None, .. } => Some(Ended::MembershipOver),
        Frame::Begin { .. } | Frame::Challenge { .. } | Frame::Proof(_) | Frame::Ready => {
            Some(Ended::Malformed)
        }
    }
}

/// Look at this side's governance and the session's clocks. `Some` ends the
/// session.
async fn recheck<R: FactRepository + Send + 'static>(
    auth: &Arc<Auth<R>>,
    session: &Parties,
    state: &mut State,
    timing: Timing,
) -> Option<Ended> {
    let now = Instant::now();
    if let Some((_, until)) = state.terminal {
        return (now >= until).then_some(Ended::MembershipOver);
    }
    if now.duration_since(state.last_received) >= timing.silence {
        return Some(Ended::Silent);
    }
    let Some(view) = current(auth, session) else {
        state
            .send(Frame::Unavailable {
                reason: Reason::AuthorityChanged,
                transfer: None,
            })
            .await;
        return Some(Ended::MembershipOver);
    };
    if state.checked != Some(view.revision) {
        state.checked = Some(view.revision);
        if member_of(&view, session.own.actor.profile).as_ref() != Some(&session.own) {
            // This side's member is no longer the one the session proved:
            // its own Leave goes to the peer, or the session simply ends.
            return terminal(
                state,
                &view,
                session,
                TerminalMode::SenderLeaves,
                session.own.actor.profile,
                session.own.generation,
                timing,
            )
            .await;
        }
        if member_of(&view, session.peer.actor.profile).as_ref() != Some(&session.peer) {
            // A removal this side chose not to tell (Q-P) ends the session
            // with nothing said, exactly as the notice on a later Begin says
            // nothing; an unreadable choice tells nothing either.
            if !matches!(
                auth.untold_removal(view.key.workspace, session.peer.actor.profile),
                Ok(untold) if untold != Some(session.peer.generation)
            ) {
                return Some(Ended::MembershipOver);
            }
            return terminal(
                state,
                &view,
                session,
                TerminalMode::RecipientRemoved,
                session.peer.actor.profile,
                session.peer.generation,
                timing,
            )
            .await;
        }
        if state.revision != Some(view.revision)
            && (!state.have(&view).await || !state.offer(&view, session).await)
        {
            return Some(Ended::Closed);
        }
        return None;
    }
    if now.duration_since(state.last_sent) >= timing.idle {
        let cut = state.own_cut?;
        let facts = view.facts.keys().copied().collect();
        if !state.send(Frame::Have { cut, facts }).await {
            return Some(Ended::Closed);
        }
    }
    None
}

/// The membership the session proved is over on this side: send the loss
/// this side's own member made, as a terminal, and wait for its answer
/// (`None`: the answer or its deadline ends the session); with none of its
/// own to send, say the membership is over.
async fn terminal(
    state: &mut State,
    view: &View,
    session: &Parties,
    mode: TerminalMode,
    target: koru_auth_core::ProfileId,
    generation: koru_auth_core::governance::Generation,
    timing: Timing,
) -> Option<Ended> {
    let sent =
        exchange::loss(view, mode, &session.own.actor, target, generation).and_then(|loss| {
            let material = exchange::loss_closure(view, loss)?;
            exchange::frames(
                &material,
                Some(Terminal {
                    mode,
                    profile: target,
                    generation,
                    loss,
                }),
            )
        });
    match sent {
        Some((transfer, frames)) => {
            if !state.send_all(frames).await {
                return Some(Ended::Closed);
            }
            state.terminal = Some((transfer, Instant::now() + timing.answer));
            None
        }
        None => {
            state
                .send(Frame::Unavailable {
                    reason: Reason::AuthorityChanged,
                    transfer: None,
                })
                .await;
            Some(Ended::MembershipOver)
        }
    }
}

#[cfg(test)]
mod tests;
