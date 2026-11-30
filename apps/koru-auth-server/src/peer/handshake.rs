// SPDX-License-Identifier: MPL-2.0

//! The member-proof handshake: Begin, Challenge, Proof, Ready.
//!
//! Both sides prove, with a signature their device key makes through the
//! host's signer, that they are the pinned device of a current member of one
//! workspace's governance. Each signature covers the member read proof
//! context: the workspace, its genesis, the signer's Actor and membership
//! generation, the signer's own endpoint (`claimant_endpoint`), the other
//! side's endpoint (`provider_endpoint`), the session's scope, and the nonce
//! the *other* side drew fresh for this session. A proof therefore cannot be
//! used in another session (another nonce), in the other direction (the
//! endpoints swap and the signer signs only its own endpoint as claimant), by
//! another device (its key, its endpoint, its pin), or for another kind of
//! session (the scope).
//!
//! **Who is a member** is auth's view: the workspace's open, finalized
//! governance, the member's role, generation and pinned reference. A Begin
//! the view does not name exactly is refused before any signature.
//!
//! The pure checks of a Challenge and a Proof ([`check_challenge`],
//! [`check_proof`]) are the same for every session that uses this proof; the
//! Store's Live session calls them with its own scope.

use std::sync::Arc;
use std::time::Duration;

use koru_auth_core::binding::BindingReference;
use koru_auth_core::governance::pins::check_actor_reference;
use koru_auth_core::governance::{Actor, FactId, Generation, SignedGenesis};
use koru_auth_core::repository::{FactRepository, ScopeState};
use koru_auth_core::{ProfileId, WorkspaceId};
use koru_auth_worker::{Auth, LocalStanding, View};
use rand_core::RngCore;
use tokio::sync::Semaphore;
use tokio::time::Instant;

use super::exchange::{self, Inbound, Verdict};
use super::notice::{self, Notices};
use super::protocol::{Frame, Reason, Terminal, TerminalMode};
use super::{Config, Context, Failure, FrameSender, ProofSigner, Scope, Transport};

/// The whole handshake, first byte to Ready, on either side: inside the
/// channel's 30-second admission deadline.
pub const DEADLINE: Duration = Duration::from_secs(25);

/// How long the answerer waits for the opener's Proof once its Challenge is
/// sent: the opener's own wait for a signing place and its signer's deadline,
/// with room to spare, inside [`DEADLINE`].
pub const PROOF_WAIT: Duration = Duration::from_secs(15);

/// How long a handshake waits for a signing place before it gives up.
pub const SIGNER_WAIT: Duration = Duration::from_secs(3);

/// A pure check that did not pass. Nothing more is said: the other side is
/// not who it must be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Refused;

/// What one side expects of the Challenge it receives as the opener.
pub struct Expected<'a> {
    pub workspace: WorkspaceId,
    pub genesis: FactId,
    pub own: &'a Actor,
    pub own_generation: Generation,
    pub own_endpoint: [u8; 32],
    /// The pinned reference of the member that was dialed.
    pub peer_reference: &'a BindingReference,
    pub peer_generation: Generation,
    pub peer_endpoint: [u8; 32],
    /// This side's fresh nonce, from its Begin.
    pub nonce: [u8; 32],
    pub scope: Scope,
}

/// The Actor a pinned reference names. Its device and binding come from the
/// reference itself, never from a frame field.
pub fn actor_of(reference: &BindingReference) -> Result<Actor, Refused> {
    let actor = Actor {
        profile: reference.profile(),
        device: reference.actor().device,
        binding: reference.id().map_err(|_| Refused)?,
    };
    check_actor_reference(reference, &actor).map_err(|_| Refused)?;
    Ok(actor)
}

/// The opener's whole check of a Challenge, pure: the answerer is exactly the
/// pinned member that was dialed, at the endpoint the channel authenticated,
/// and it signed this session's context with this side's fresh nonce. Returns
/// the context this side is to sign, rebuilt here; only the answerer's nonce
/// is taken from the frame.
pub fn check_challenge(
    expected: &Expected<'_>,
    initiator: &Context,
    provider: &Context,
    reference: &BindingReference,
    signature: &[u8; 64],
) -> Result<Context, Refused> {
    let peer = actor_of(reference)?;
    if reference != expected.peer_reference || reference.actor().endpoint != expected.peer_endpoint
    {
        return Err(Refused);
    }
    let theirs = Context {
        workspace: expected.workspace,
        genesis: expected.genesis,
        actor: peer,
        generation: expected.peer_generation,
        claimant_endpoint: expected.peer_endpoint,
        provider_endpoint: expected.own_endpoint,
        scope: expected.scope,
        nonce: expected.nonce,
    };
    if *provider != theirs {
        return Err(Refused);
    }
    theirs
        .verify(&reference.actor().public_key, signature)
        .map_err(|_| Refused)?;
    let ours = Context {
        workspace: expected.workspace,
        genesis: expected.genesis,
        actor: expected.own.clone(),
        generation: expected.own_generation,
        claimant_endpoint: expected.own_endpoint,
        provider_endpoint: expected.peer_endpoint,
        scope: expected.scope,
        nonce: initiator.nonce,
    };
    if *initiator != ours || ours.nonce == [0; 32] || ours.nonce == expected.nonce {
        return Err(Refused);
    }
    Ok(ours)
}

/// The answerer's check of a Proof, pure: the opener's pinned key signed
/// exactly the context this side sent.
pub fn check_proof(
    sent: &Context,
    reference: &BindingReference,
    signature: &[u8; 64],
) -> Result<(), Refused> {
    if sent.actor != actor_of(reference)? || sent.claimant_endpoint != reference.actor().endpoint {
        return Err(Refused);
    }
    sent.verify(&reference.actor().public_key, signature)
        .map_err(|_| Refused)
}

/// A current member of a workspace, as auth's view holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member {
    pub actor: Actor,
    pub generation: Generation,
    pub reference: BindingReference,
}

/// `profile` as a current member of `view`: active with a role, pinned to a
/// reference the view holds.
pub fn member_of(view: &View, profile: ProfileId) -> Option<Member> {
    let (generation, _, Some(_)) = view.projection.members.get(&profile)? else {
        return None;
    };
    let pin = view.projection.pin(profile)?;
    let reference = view.references.get(&pin)?.clone();
    Some(Member {
        actor: Actor {
            profile,
            device: reference.actor().device,
            binding: pin,
        },
        generation: *generation,
        reference,
    })
}

/// This device's side of one workspace: its open, finalized governance, the
/// member this device speaks for in it, and this device's endpoint.
pub struct Own {
    pub genesis: SignedGenesis,
    pub member: Member,
    pub endpoint: [u8; 32],
}

/// This device's member of `workspace`, if it has one now: a Profile the
/// Agent published for this device that is a current member pinned to this
/// device's binding. The first such Profile, in Profile order.
pub fn own<R: FactRepository>(
    auth: &Auth<R>,
    workspace: WorkspaceId,
) -> Option<(Own, std::sync::Arc<View>)> {
    let view = auth.view(workspace)?;
    if view.state != ScopeState::Active {
        return None;
    }
    let inputs = auth.identity().live()?;
    let endpoint = inputs.identity?.endpoint;
    for profile in inputs.bindings.keys() {
        if let LocalStanding::Member { actor_binding, .. } =
            auth.local_standing(workspace, *profile)
            && let Some(member) = member_of(&view, *profile)
            && member.actor.binding == actor_binding
        {
            let own = Own {
                genesis: view.genesis.clone(),
                member,
                endpoint,
            };
            return Some((own, view));
        }
    }
    None
}

/// A session both sides proved, up to Ready.
pub struct Established {
    pub workspace: WorkspaceId,
    pub genesis: FactId,
    pub own: Member,
    pub own_endpoint: [u8; 32],
    pub peer: Member,
    /// Whether this side opened the session.
    pub opener: bool,
    pub transport: Box<dyn Transport>,
}

fn nonce() -> Result<[u8; 32], Failure> {
    let mut bytes = [0; 32];
    rand_core::OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| Failure::Closed)?;
    if bytes == [0; 32] {
        return Err(Failure::Closed);
    }
    Ok(bytes)
}

/// One signature: wait (bounded) for a signing place, hold it only around
/// the signer call.
async fn sign(
    signer: &dyn ProofSigner,
    places: &Semaphore,
    context: &Context,
) -> Result<[u8; 64], Failure> {
    let _place = tokio::time::timeout(SIGNER_WAIT, places.acquire())
        .await
        .map_err(|_| Failure::Closed)?
        .map_err(|_| Failure::Closed)?;
    signer.sign(context).await.ok_or(Failure::Refused)
}

/// One frame on the session. Takes the sending handle, not the transport:
/// the handle is the half that may be shared, and so held across the wait.
async fn send(sender: Arc<dyn FrameSender>, frame: Frame) -> Result<(), Failure> {
    let bytes = frame.encode().map_err(|_| Failure::Refused)?;
    if sender.send(bytes).await {
        Ok(())
    } else {
        Err(Failure::Closed)
    }
}

async fn receive(transport: &mut dyn Transport, until: Instant) -> Result<Frame, Failure> {
    let bytes = tokio::time::timeout_at(until, transport.recv())
        .await
        .map_err(|_| Failure::Closed)?
        .ok_or(Failure::Closed)?;
    Frame::decode(&bytes).map_err(|_| Failure::Refused)
}

/// The opening side: dial is done, `transport` reaches `peer`'s pinned
/// device in `workspace`. Proves this device's member to it and checks its
/// proof, up to Ready.
///
/// A peer that removed this device's member while the two were apart
/// answers with the removal in Ready's place ([`super::notice`]): it is
/// judged as a removal on a session is, taken into auth, and the dial ends
/// with [`Failure::Removed`].
pub async fn open<R: FactRepository + Send + 'static>(
    auth: &Arc<Auth<R>>,
    signer: &dyn ProofSigner,
    places: &Semaphore,
    config: Config,
    mut transport: Box<dyn Transport>,
    workspace: WorkspaceId,
    peer: ProfileId,
) -> Result<Established, Failure> {
    if !config.internal {
        return Err(Failure::Refused);
    }
    let until = Instant::now() + DEADLINE;
    let (own, view) = own(auth, workspace).ok_or(Failure::NoStanding)?;
    let peer = member_of(&view, peer).ok_or(Failure::NoStanding)?;
    let peer_endpoint = transport.remote_endpoint();
    if peer.reference.actor().endpoint != peer_endpoint || peer_endpoint == own.endpoint {
        return Err(Failure::Refused);
    }
    let genesis = own.genesis.id().map_err(|_| Failure::Refused)?;
    let opener_nonce = nonce()?;
    send(
        transport.sender(),
        Frame::Begin {
            workspace,
            genesis,
            generation: own.member.generation,
            reference: own.member.reference.clone(),
            nonce: opener_nonce,
        },
    )
    .await?;
    let Frame::Challenge {
        initiator,
        provider,
        reference,
        signature,
    } = receive(transport.as_mut(), until).await?
    else {
        return Err(Failure::Refused);
    };
    let ours = check_challenge(
        &Expected {
            workspace,
            genesis,
            own: &own.member.actor,
            own_generation: own.member.generation,
            own_endpoint: own.endpoint,
            peer_reference: &peer.reference,
            peer_generation: peer.generation,
            peer_endpoint,
            nonce: opener_nonce,
            scope: Scope::Membership,
        },
        &initiator,
        &provider,
        &reference,
        &signature,
    )
    .map_err(|_| Failure::Refused)?;
    let proof = tokio::time::timeout_at(until, sign(signer, places, &ours))
        .await
        .map_err(|_| Failure::Closed)??;
    send(transport.sender(), Frame::Proof(proof)).await?;
    match receive(transport.as_mut(), until).await? {
        Frame::Ready => Ok(Established {
            workspace,
            genesis,
            own: own.member,
            own_endpoint: own.endpoint,
            peer,
            opener: true,
            transport,
        }),
        Frame::Unavailable {
            reason: Reason::AuthorityChanged,
            transfer: None,
        } => hear_removal(auth, transport, until, own.member, peer).await,
        _ => Err(Failure::Refused),
    }
}

/// The removed side of a notice: the removal that followed the notice,
/// judged and taken, then answered.
async fn hear_removal<R: FactRepository + Send + 'static>(
    auth: &Arc<Auth<R>>,
    mut transport: Box<dyn Transport>,
    until: Instant,
    own: Member,
    peer: Member,
) -> Result<Established, Failure> {
    let Frame::Header {
        transfer,
        total,
        facts,
        references,
        terminal: Some(terminal),
    } = receive(transport.as_mut(), until).await?
    else {
        return Err(Failure::Refused);
    };
    if terminal.mode != TerminalMode::RecipientRemoved || terminal.profile != own.actor.profile {
        return Err(Failure::Refused);
    }
    let mut inbound = Inbound::of(transfer, total, facts, references, Some(terminal))
        .map_err(|_| Failure::Refused)?;
    let payload = loop {
        let Frame::Chunk {
            transfer,
            offset,
            bytes,
        } = receive(transport.as_mut(), until).await?
        else {
            return Err(Failure::Refused);
        };
        match inbound.assembly.push(transfer, offset, &bytes) {
            Ok(Some(payload)) => break payload,
            Ok(None) => {}
            Err(_) => return Err(Failure::Refused),
        }
    };
    let id = inbound.assembly.id();
    let judged = auth.clone();
    let verdict = tokio::task::spawn_blocking(move || {
        exchange::judge(&judged, &payload, &inbound, &own, &peer)
    })
    .await
    .unwrap_or(Verdict::Refused(Reason::GovernancePending));
    match verdict {
        Verdict::Held | Verdict::Added => {
            send(transport.sender(), Frame::Accepted { transfer: id }).await?;
            transport.finish();
            Err(Failure::Removed)
        }
        Verdict::Refused(reason) => {
            let _ = send(
                transport.sender(),
                Frame::Unavailable {
                    reason,
                    transfer: Some(id),
                },
            )
            .await;
            Err(Failure::Refused)
        }
        Verdict::Malformed => Err(Failure::Refused),
    }
}

/// What answering an incoming session came to.
pub enum Answered {
    /// Both sides proved themselves: hold the session.
    Established(Established),
    /// A member this device's member removed while apart was told its
    /// removal; `accepted` when it said it took it.
    Told { accepted: bool },
}

/// The answering side, on an incoming session, with no removal notices:
/// see [`respond`].
pub async fn answer<R: FactRepository>(
    auth: &Auth<R>,
    signer: &dyn ProofSigner,
    places: &Semaphore,
    config: Config,
    transport: Box<dyn Transport>,
) -> Result<Established, Failure> {
    match respond(auth, signer, places, config, transport, None).await? {
        Answered::Established(established) => Ok(established),
        Answered::Told { .. } => Err(Failure::NoStanding),
    }
}

/// The answering side, on an incoming session. Before anything costs a
/// signature, its Begin must name exactly a current member of a workspace
/// this device is a member of, at the endpoint the transport authenticated;
/// or, with `notices`, a member this device's member removed and tells
/// ([`super::notice`]), which is answered with its removal in Ready's place.
pub async fn respond<R: FactRepository>(
    auth: &Auth<R>,
    signer: &dyn ProofSigner,
    places: &Semaphore,
    config: Config,
    mut transport: Box<dyn Transport>,
    notices: Option<&Notices>,
) -> Result<Answered, Failure> {
    if !config.internal {
        return Err(Failure::Refused);
    }
    let until = Instant::now() + DEADLINE;
    let Frame::Begin {
        workspace,
        genesis,
        generation,
        reference,
        nonce: opener_nonce,
    } = receive(transport.as_mut(), until).await?
    else {
        return Err(Failure::Refused);
    };
    let (own, view) = own(auth, workspace).ok_or(Failure::NoStanding)?;
    let peer_endpoint = transport.remote_endpoint();
    if own.genesis.id().ok() != Some(genesis)
        || reference.actor().endpoint != peer_endpoint
        || peer_endpoint == own.endpoint
    {
        return Err(Failure::Refused);
    }
    let current = member_of(&view, reference.profile())
        .filter(|peer| peer.reference == reference && peer.generation == generation);
    let (peer, removed) = match current {
        Some(peer) => (peer, None),
        None => {
            // Not a member now: a removal this side tells, or nothing.
            let notices = notices.ok_or(Failure::NoStanding)?;
            let loss = notice::removal(auth, &view, &own.member, generation, &reference)
                .ok_or(Failure::NoStanding)?;
            let key = (workspace, reference.profile(), generation);
            let place = notices.place(key).ok_or(Failure::NoStanding)?;
            let actor = actor_of(&reference).map_err(|_| Failure::Refused)?;
            let removed = Member {
                actor,
                generation,
                reference: reference.clone(),
            };
            (removed, Some((loss, key, place)))
        }
    };
    let provider = Context {
        workspace,
        genesis,
        actor: own.member.actor.clone(),
        generation: own.member.generation,
        claimant_endpoint: own.endpoint,
        provider_endpoint: peer_endpoint,
        scope: Scope::Membership,
        nonce: opener_nonce,
    };
    let initiator = Context {
        workspace,
        genesis,
        actor: peer.actor.clone(),
        generation: peer.generation,
        claimant_endpoint: peer_endpoint,
        provider_endpoint: own.endpoint,
        scope: Scope::Membership,
        nonce: nonce()?,
    };
    let signature = tokio::time::timeout_at(until, sign(signer, places, &provider))
        .await
        .map_err(|_| Failure::Closed)??;
    send(
        transport.sender(),
        Frame::Challenge {
            initiator: initiator.clone(),
            provider,
            reference: own.member.reference.clone(),
            signature,
        },
    )
    .await?;
    let proof_until = until.min(Instant::now() + PROOF_WAIT);
    let Frame::Proof(proof) = receive(transport.as_mut(), proof_until).await? else {
        return Err(Failure::Refused);
    };
    check_proof(&initiator, &peer.reference, &proof).map_err(|_| Failure::Refused)?;
    if !transport.admit().await {
        return Err(Failure::Closed);
    }
    if let Some((loss, key, _place)) = removed {
        let accepted = tell(&view, transport, until, loss, key).await?;
        if accepted && let Some(notices) = notices {
            notices.accepted(key);
        }
        return Ok(Answered::Told { accepted });
    }
    send(transport.sender(), Frame::Ready).await?;
    Ok(Answered::Established(Established {
        workspace,
        genesis,
        own: own.member,
        own_endpoint: own.endpoint,
        peer,
        opener: false,
        transport,
    }))
}

/// The remover's side of a notice, after both proofs: the notice in Ready's
/// place, the removal right behind it, and the removed side's answer.
async fn tell(
    view: &View,
    mut transport: Box<dyn Transport>,
    until: Instant,
    loss: FactId,
    (_, profile, generation): notice::Key,
) -> Result<bool, Failure> {
    let material = exchange::loss_closure(view, loss).ok_or(Failure::Refused)?;
    let (transfer, frames) = exchange::frames(
        &material,
        Some(Terminal {
            mode: TerminalMode::RecipientRemoved,
            profile,
            generation,
            loss,
        }),
    )
    .ok_or(Failure::Refused)?;
    send(
        transport.sender(),
        Frame::Unavailable {
            reason: Reason::AuthorityChanged,
            transfer: None,
        },
    )
    .await?;
    let sender = transport.sender();
    for frame in frames {
        if !sender.send(frame).await {
            return Err(Failure::Closed);
        }
    }
    let answer_until = until.min(Instant::now() + notice::ANSWER_WAIT);
    let accepted = match receive(transport.as_mut(), answer_until).await? {
        Frame::Accepted { transfer: answered } => answered == transfer,
        _ => false,
    };
    transport.finish();
    Ok(accepted)
}

#[cfg(test)]
mod tests;
