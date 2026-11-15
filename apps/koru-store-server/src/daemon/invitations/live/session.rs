// SPDX-License-Identifier: MPL-2.0

//! An authenticated Live session between two members' devices, up to Ready
//! and nothing after it.
//!
//! Both sides prove, with a signature their device key makes through the
//! existing signer, that they are the pinned device of a current member of
//! one captured governance cut. Each signature covers the member read proof
//! context (purpose 4, scope 2 = Live): the workspace, its genesis, the
//! signer's Actor and membership generation, the signer's own endpoint
//! (`claimant_endpoint`), the other side's endpoint (`provider_endpoint`) and
//! the nonce the *other* side drew fresh for this session. A proof therefore
//! cannot be used in another session (another nonce), in the other direction
//! (the endpoints swap and the Agent signs only its own endpoint as
//! claimant), or by another device (its key, its endpoint, its pin).
//!
//! | Kind | Direction | Frame |
//! | --- | --- | --- |
//! | 1 Begin | opener to answerer | workspace, genesis, opener's generation and pinned reference, opener's nonce |
//! | 2 Challenge | answerer to opener | the context the opener must sign, the answerer's pinned reference, the answerer's context and its signature |
//! | 3 Proof | opener to answerer | the opener's signature over the context it was given |
//! | 4 Ready | answerer to opener | empty |
//!
//! The remote endpoint id is only ever the channel's authenticated one, and it
//! must be the endpoint the member's pinned reference names. One absolute
//! deadline runs from the session's start through both proofs to Ready;
//! frames, whole or partial, never extend it. Nothing but these four frames is
//! read or sent before Ready, and after Ready nothing at all yet: the next
//! package adds governance and content. The answerer admits the session to
//! the channel only once the opener is authenticated as a current member.
//!
//! **Internal builds only** (Q46, Q49): every entry point here refuses in a
//! published build through `require_internal_foreign_governance`, which reads
//! the release channel stamped at build time. There is no runtime switch.
//!
//! A foreign peer acts only through [`PeerAuthority`], an exact-peer
//! capability: it vouches for that one proved Actor on that one transport and
//! nothing else, never for the local Actor. The local authority stays the
//! only authority for the local Actor; every frame this side sends passes the
//! original placed local reader's fence as well.
//!
//! No Store mutex, local authority fence or session barrier is held across an
//! await: signing, reserving a frame slot and admitting wait with nothing held,
//! and each publication is one synchronous turn on a blocking task.
use super::super::*;
use super::protocol::{FAMILY, Frame, VERSION};
use koru_device::collaboration::member_read_proof::{Context, Scope};
use koru_network_edge::collaborator::{CollaboratorAddress, CollaboratorSession};
use koru_store_core::profile_units::binding::BindingReference;
use koru_store_core::service::{CollaboratorIdentity, CollaboratorMember, CollaboratorRead};
use rand_core::RngCore;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::time::Instant;

/// Common version 1, the Live family, Live version 1, kind Begin. A session
/// whose first frame starts with exactly these bytes is a Live session; the
/// channel dispatch matches them before any other decoder runs.
pub(in crate::daemon) const BEGIN: [u8; 4] = [super::super::protocol::VERSION, FAMILY, VERSION, 1];

/// The whole handshake, first byte to Ready, on either side. The answerer
/// measures it from the listener's accept, which marks the session taken,
/// so it ends inside the channel's 30-second admission deadline.
pub(in crate::daemon) const DEADLINE: std::time::Duration = super::super::protocol::DEADLINE;

/// Outgoing attempts for one request, and the wait before each. Only a dial
/// that fails before the other side answered is tried again; a refusal is
/// final.
const ATTEMPTS: [u64; 3] = [0, 1000, 3000];

/// One session per pair: the workspace and the other member's Profile.
pub(in crate::daemon) type Key = (WorkspaceId, ProfileId);

fn refused() -> Error {
    Error::bare(Code::Forbidden)
}

fn nonce() -> Result<[u8; 32]> {
    let mut bytes = [0; 32];
    rand_core::OsRng
        .try_fill_bytes(&mut bytes)
        .map_err(|_| Error::bare(Code::StorageFailed))?;
    if bytes == [0; 32] {
        return Err(Error::bare(Code::StorageFailed));
    }
    Ok(bytes)
}

fn signing(error: koru_store_api::signer::SigningError) -> Error {
    match error {
        koru_store_api::signer::SigningError::Store(error) => error,
        _ => refused(),
    }
}

fn signature(bytes: Vec<u8>) -> Result<[u8; 64]> {
    bytes.try_into().map_err(|_| refused())
}

/// The Actor a pinned reference names. Its device and binding come from the
/// reference itself, never from a frame field.
fn actor_of(reference: &BindingReference) -> Result<Actor> {
    let actor = Actor {
        profile: reference.profile(),
        device: reference.actor().device,
        binding: reference.id()?,
    };
    check_actor_reference(reference, &actor).map_err(|_| refused())?;
    Ok(actor)
}

/// The first frame of a Live session: exactly a Begin, in an internal build.
pub(in crate::daemon) fn begin(bytes: &[u8]) -> Result<Frame> {
    join::require_internal_foreign_governance()?;
    if bytes.get(..BEGIN.len()) != Some(&BEGIN[..]) {
        return Err(refused());
    }
    match Frame::decode(bytes)? {
        frame @ Frame::Begin { .. } => Ok(frame),
        _ => Err(refused()),
    }
}

async fn receive(transport: &mut CollaboratorSession) -> Result<Frame> {
    let bytes = transport
        .recv_frame()
        .await
        .map_err(|_| refused())?
        .ok_or_else(refused)?;
    Frame::decode(&bytes)
}

/// The exact-peer authority capability. Constructed only here, after the
/// peer's signature over this session's context verified; it answers for that
/// one Actor in that one workspace while this session's lifetime and its
/// transport are current, and for nobody else. It never activates, never
/// vouches for history, and never stands in for the local Actor. Membership,
/// generation and pin are not its to say: the read helper checks them against
/// the governance cut the local reader captured.
pub(in crate::daemon) struct PeerAuthority {
    workspace: WorkspaceId,
    actor: Actor,
    lifetime: Arc<authority::Lifetime>,
    control: koru_network_edge::SessionControl,
}

impl Authority for PeerAuthority {
    fn verify_history(&self, _: WorkspaceId, _: &Actor, _: &[u8], _: &[u8]) -> Result<()> {
        // Format 3 verifies from the unit alone and never asks; a peer vouches
        // for no history in the earlier formats.
        Err(refused())
    }
    fn check_current(&self, workspace: WorkspaceId, actor: &Actor) -> Result<()> {
        if workspace != self.workspace || *actor != self.actor {
            return Err(refused());
        }
        self.lifetime.check()?;
        self.control.check_current().map_err(|_| refused())
    }
    fn check_activation(&self, _: &ActivationBasis) -> Result<()> {
        Err(refused())
    }
    fn check_sealed_activation(&self, _: &ActivationBasis, _: &ActivationEvidence) -> Result<()> {
        Err(refused())
    }
    fn with_current(
        &self,
        workspace: WorkspaceId,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        self.lifetime.with_current(&mut || {
            self.check_current(workspace, actor)?;
            effect()
        })
    }
}

/// An authenticated session at Ready, handed to the session owner.
pub(in crate::daemon) struct Ready {
    workspace: WorkspaceId,
    peer: Actor,
    initiator: [u8; 32],
    local_endpoint: [u8; 32],
    peer_endpoint: [u8; 32],
    transport: CollaboratorSession,
    lifetime: Arc<authority::Lifetime>,
    authority: Arc<PeerAuthority>,
    read: Arc<CollaboratorRead>,
}

impl Ready {
    fn key(&self) -> Key {
        (self.workspace, self.peer.profile)
    }
    /// Close without handing over: nothing was published after Ready.
    fn close(self) {
        self.lifetime.cancel();
        self.transport.cancel();
    }
}

/// What this side holds before any frame: its own captured identity and the
/// reference its membership is pinned to.
struct Own {
    identity: Arc<CollaboratorIdentity>,
    reference: BindingReference,
}

/// One Store turn: the placed local reader's identity and cut, then the
/// other member as that cut states it. The local reference is read from the
/// local authority after the Store mutex is released.
async fn capture(
    state: &Arc<AppState>,
    local: &Arc<LocalAuthority>,
    workspace: WorkspaceId,
    peer: ProfileId,
) -> Result<(Own, CollaboratorMember)> {
    let state = state.clone();
    let local = local.clone();
    tokio::task::spawn_blocking(move || {
        let authority = state.collaboration_authority().ok_or_else(refused)?;
        let identity = state
            .store
            .lock()
            .map_err(|_| refused())?
            .prepare_collaborator_identity(workspace)?;
        let member = identity.member(peer, authority.as_ref())?;
        let reference = local.member_reference(identity.actor.profile)?;
        check_actor_reference(&reference, &identity.actor).map_err(|_| refused())?;
        local.check_current(workspace, &identity.actor)?;
        Ok((
            Own {
                identity: Arc::new(identity),
                reference,
            },
            member,
        ))
    })
    .await
    .map_err(|_| refused())?
}

/// A handshake frame from this side: reserve the slot with nothing held,
/// then publish in one turn under the original placed local reader's fence
/// and this session's lifetime.
async fn publish_identity(
    state: &Arc<AppState>,
    identity: &Arc<CollaboratorIdentity>,
    transport: &CollaboratorSession,
    lifetime: &Arc<authority::Lifetime>,
    frame: Frame,
) -> Result<()> {
    let reserved = transport
        .reserve_frame(&frame.encode()?)
        .await
        .map_err(|_| refused())?;
    let state = state.clone();
    let identity = identity.clone();
    let lifetime = lifetime.clone();
    let control = transport.control();
    tokio::task::spawn_blocking(move || {
        let mut store = state.store.lock().map_err(|_| refused())?;
        let mut reserved = Some(reserved);
        lifetime.with_current(&mut || {
            store.publish_collaborator_identity(&identity, &mut || {
                lifetime.check()?;
                control.check_current().map_err(|_| refused())?;
                reserved
                    .take()
                    .ok_or_else(refused)?
                    .publish()
                    .map_err(|_| refused())
            })
        })
    })
    .await
    .map_err(|_| refused())?
}

/// A frame after the peer is authenticated: both the placed local reader and
/// the exact peer must still stand at the captured cut. `None` checks that
/// without sending anything.
async fn publish_read(
    state: &Arc<AppState>,
    read: &Arc<CollaboratorRead>,
    authority: &Arc<PeerAuthority>,
    transport: &CollaboratorSession,
    frame: Option<Frame>,
) -> Result<()> {
    let reserved = match frame {
        Some(frame) => Some(
            transport
                .reserve_frame(&frame.encode()?)
                .await
                .map_err(|_| refused())?,
        ),
        None => None,
    };
    let state = state.clone();
    let read = read.clone();
    let authority = authority.clone();
    let control = transport.control();
    tokio::task::spawn_blocking(move || {
        let mut store = state.store.lock().map_err(|_| refused())?;
        let mut reserved = reserved;
        store.publish_collaborator_read(&read, authority.as_ref(), &mut || {
            control.check_current().map_err(|_| refused())?;
            match reserved.take() {
                Some(reserved) => reserved.publish().map_err(|_| refused()),
                None => Ok(()),
            }
        })
    })
    .await
    .map_err(|_| refused())?
}

async fn prepare_read(
    state: &Arc<AppState>,
    identity: &Arc<CollaboratorIdentity>,
    peer: &Actor,
    generation: Generation,
    authority: &Arc<PeerAuthority>,
) -> Result<Arc<CollaboratorRead>> {
    let state = state.clone();
    let identity = identity.clone();
    let peer = peer.clone();
    let authority = authority.clone();
    tokio::task::spawn_blocking(move || {
        Ok(Arc::new(
            state
                .store
                .lock()
                .map_err(|_| refused())?
                .prepare_collaborator_read(identity, peer, generation, authority.as_ref())?,
        ))
    })
    .await
    .map_err(|_| refused())?
}

/// What one side expects of a Challenge it receives as the opener.
pub(super) struct Opened<'a> {
    pub(super) workspace: WorkspaceId,
    pub(super) genesis: FactId,
    pub(super) own: &'a Actor,
    pub(super) own_generation: Generation,
    pub(super) own_endpoint: [u8; 32],
    pub(super) peer: &'a CollaboratorMember,
    pub(super) peer_endpoint: [u8; 32],
    pub(super) nonce: [u8; 32],
}

/// The opener's whole check of a Challenge, pure: the answerer is exactly the
/// pinned member that was dialed, at the endpoint the channel authenticated,
/// and it signed this session's context with this side's fresh nonce. Returns
/// the context this side is to sign, rebuilt here; only the answerer's nonce
/// is taken from the frame.
pub(super) fn check_challenge(
    expected: &Opened<'_>,
    initiator: &Context,
    provider: &Context,
    reference: &BindingReference,
    signature: &[u8; 64],
) -> Result<Context> {
    let peer = actor_of(reference)?;
    if *reference != expected.peer.reference {
        return Err(refused());
    }
    koru_store_core::service::check_claimant_endpoint(reference, &expected.peer_endpoint)?;
    let theirs = Context {
        workspace: expected.workspace,
        genesis: expected.genesis,
        actor: peer,
        generation: expected.peer.generation,
        claimant_endpoint: expected.peer_endpoint,
        provider_endpoint: expected.own_endpoint,
        scope: Scope::Live,
        nonce: expected.nonce,
    };
    if *provider != theirs {
        return Err(refused());
    }
    theirs.verify(
        &koru_device::DevicePublicKey::from_bytes(reference.actor().public_key),
        signature,
    )?;
    let ours = Context {
        workspace: expected.workspace,
        genesis: expected.genesis,
        actor: expected.own.clone(),
        generation: expected.own_generation,
        claimant_endpoint: expected.own_endpoint,
        provider_endpoint: expected.peer_endpoint,
        scope: Scope::Live,
        nonce: initiator.nonce,
    };
    if *initiator != ours || ours.nonce == [0; 32] || ours.nonce == expected.nonce {
        return Err(refused());
    }
    Ok(ours)
}

/// The answerer's check of a Proof, pure: the opener's pinned key signed
/// exactly the context this side sent.
pub(super) fn check_proof(
    sent: &Context,
    reference: &BindingReference,
    signature: &[u8; 64],
) -> Result<()> {
    if sent.actor != actor_of(reference)? || sent.claimant_endpoint != reference.actor().endpoint {
        return Err(refused());
    }
    sent.verify(
        &koru_device::DevicePublicKey::from_bytes(reference.actor().public_key),
        signature,
    )
}

/// The answering side, on an incoming session whose first frame was `begin`.
/// Every failure leaves nothing admitted: the transport is dropped (reset)
/// with this future, and the caller cancels and drains the lifetime.
pub(in crate::daemon) async fn respond(
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    owner: &Owner,
    mut transport: CollaboratorSession,
    begin: Frame,
    deadline: Instant,
    lifetime: Arc<authority::Lifetime>,
) -> Result<Ready> {
    join::require_internal_foreign_governance()?;
    let Frame::Begin {
        workspace,
        genesis,
        generation,
        reference,
        nonce: opener_nonce,
    } = begin
    else {
        return Err(refused());
    };
    #[cfg(not(test))]
    let _ = owner;
    tokio::time::timeout_at(deadline, async move {
        #[cfg(test)]
        owner.shared.hooks.answer().await;
        let remote = *transport.remote_endpoint().as_bytes();
        let peer = actor_of(&reference)?;
        koru_store_core::service::check_claimant_endpoint(&reference, &remote)?;
        let (own, member) = capture(&state, &local, workspace, peer.profile).await?;
        if own.identity.genesis != genesis
            || member.generation != generation
            || member.reference != reference
        {
            return Err(refused());
        }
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
        let proof = signature(
            state
                .sign_member_read_proof(&answerer)
                .await
                .map_err(signing)?,
        )?;
        publish_identity(
            &state,
            &own.identity,
            &transport,
            &lifetime,
            Frame::Challenge {
                initiator: opener.clone(),
                provider: answerer,
                reference: own.reference.clone(),
                signature: proof,
            },
        )
        .await?;
        let Frame::Proof(proof) = receive(&mut transport).await? else {
            return Err(refused());
        };
        check_proof(&opener, &reference, &proof)?;
        let authority = Arc::new(PeerAuthority {
            workspace,
            actor: peer.clone(),
            lifetime: lifetime.clone(),
            control: transport.control(),
        });
        #[cfg(test)]
        owner.shared.hooks.proved().await;
        let read = prepare_read(&state, &own.identity, &peer, generation, &authority).await?;
        transport.admit().await.map_err(|_| refused())?;
        #[cfg(test)]
        {
            owner.shared.hooks.admitted.fetch_add(1, Ordering::SeqCst);
            owner.shared.hooks.ready().await;
        }
        publish_read(&state, &read, &authority, &transport, Some(Frame::Ready)).await?;
        Ok(Ready {
            workspace,
            peer,
            initiator: remote,
            local_endpoint,
            peer_endpoint: remote,
            transport,
            lifetime,
            authority,
            read,
        })
    })
    .await
    .map_err(|_| refused())?
}

/// Why an outgoing attempt ended without Ready.
pub(in crate::daemon) enum Failure {
    /// The channel could not be opened; nothing was exchanged. May be tried
    /// again.
    Unreachable,
    /// Anything else, including any refusal by either side. Final.
    Refused,
}

/// The opening side. `address` only routes the dial: the endpoint it names
/// must be the one the peer's pinned reference names, and the channel must
/// authenticate exactly that endpoint.
pub(in crate::daemon) async fn initiate(
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    work: &Initiate,
    deadline: Instant,
    lifetime: Arc<authority::Lifetime>,
) -> std::result::Result<Ready, Failure> {
    let refused = |_| Failure::Refused;
    join::require_internal_foreign_governance().map_err(refused)?;
    let workspace = work.workspace;
    tokio::time::timeout_at(deadline, async move {
        let (own, member) = capture(&state, &local, workspace, work.peer)
            .await
            .map_err(refused)?;
        let peer = actor_of(&member.reference).map_err(refused)?;
        let peer_endpoint = member.reference.actor().endpoint;
        let local_endpoint = own.reference.actor().endpoint;
        if work.address.endpoint_id.as_bytes() != &peer_endpoint || peer_endpoint == local_endpoint
        {
            return Err(Failure::Refused);
        }
        let port = state.collaborator_port().ok_or(Failure::Unreachable)?;
        let mut transport = port
            .open(work.address.clone())
            .await
            .map_err(|_| Failure::Unreachable)?;
        if !transport.is_outbound() || transport.remote_endpoint().as_bytes() != &peer_endpoint {
            transport.cancel();
            return Err(Failure::Refused);
        }
        lifetime
            .bind_control(transport.control())
            .map_err(refused)?;
        let opener_nonce = nonce().map_err(refused)?;
        publish_identity(
            &state,
            &own.identity,
            &transport,
            &lifetime,
            Frame::Begin {
                workspace,
                genesis: own.identity.genesis,
                generation: own.identity.generation,
                reference: own.reference.clone(),
                nonce: opener_nonce,
            },
        )
        .await
        .map_err(refused)?;
        let Frame::Challenge {
            initiator,
            provider,
            reference,
            signature: proof,
        } = receive(&mut transport).await.map_err(refused)?
        else {
            return Err(Failure::Refused);
        };
        let ours = check_challenge(
            &Opened {
                workspace,
                genesis: own.identity.genesis,
                own: &own.identity.actor,
                own_generation: own.identity.generation,
                own_endpoint: local_endpoint,
                peer: &member,
                peer_endpoint,
                nonce: opener_nonce,
            },
            &initiator,
            &provider,
            &reference,
            &proof,
        )
        .map_err(refused)?;
        let authority = Arc::new(PeerAuthority {
            workspace,
            actor: peer.clone(),
            lifetime: lifetime.clone(),
            control: transport.control(),
        });
        let read = prepare_read(&state, &own.identity, &peer, member.generation, &authority)
            .await
            .map_err(refused)?;
        let proof = signature(
            state
                .sign_member_read_proof(&ours)
                .await
                .map_err(signing)
                .map_err(refused)?,
        )
        .map_err(refused)?;
        publish_read(
            &state,
            &read,
            &authority,
            &transport,
            Some(Frame::Proof(proof)),
        )
        .await
        .map_err(refused)?;
        let Frame::Ready = receive(&mut transport).await.map_err(refused)? else {
            return Err(Failure::Refused);
        };
        publish_read(&state, &read, &authority, &transport, None)
            .await
            .map_err(refused)?;
        Ok(Ready {
            workspace,
            peer,
            initiator: local_endpoint,
            local_endpoint,
            peer_endpoint,
            transport,
            lifetime,
            authority,
            read,
        })
    })
    .await
    .map_err(|_| Failure::Refused)?
}

/// A request to open a session to `peer` in `workspace`.
#[derive(Clone)]
pub(in crate::daemon) struct Initiate {
    pub(in crate::daemon) workspace: WorkspaceId,
    pub(in crate::daemon) peer: ProfileId,
    pub(in crate::daemon) address: CollaboratorAddress,
}

impl Initiate {
    fn key(&self) -> Key {
        (self.workspace, self.peer)
    }
}

/// Requests for outgoing sessions, consumed only by the runtime.
pub(in crate::daemon) struct Queue {
    #[cfg_attr(not(test), allow(dead_code))]
    sender: tokio::sync::mpsc::Sender<Initiate>,
    receiver: Mutex<Option<tokio::sync::mpsc::Receiver<Initiate>>>,
}

impl Queue {
    pub(in crate::daemon) fn new() -> Self {
        let (sender, receiver) = tokio::sync::mpsc::channel(16);
        Self {
            sender,
            receiver: Mutex::new(Some(receiver)),
        }
    }
    pub(in crate::daemon) fn take(&self) -> Option<tokio::sync::mpsc::Receiver<Initiate>> {
        self.receiver.lock().ok()?.take()
    }
    /// Internal builds only. Nothing in production asks yet: discovering a
    /// member's routes is a later package.
    #[cfg(test)]
    pub(in crate::daemon) fn request(&self, work: Initiate) -> Result<()> {
        join::require_internal_foreign_governance()?;
        self.sender.try_send(work).map_err(|_| refused())
    }
}

struct Entry {
    serial: u64,
    initiator: [u8; 32],
    lifetime: Arc<authority::Lifetime>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    #[cfg(test)]
    role: Role,
    #[cfg(test)]
    connection: u64,
}

/// The session owner's state: at most one Ready session per pair.
#[derive(Default)]
pub(in crate::daemon) struct Shared {
    sessions: Mutex<BTreeMap<Key, Entry>>,
    serial: AtomicU64,
    #[cfg(test)]
    pub(in crate::daemon) hooks: Hooks,
}

/// Handed to every handshake: where a Ready session goes.
#[derive(Clone)]
pub(in crate::daemon) struct Owner {
    ready: tokio::sync::mpsc::Sender<Ready>,
    #[cfg(test)]
    shared: Arc<Shared>,
}

impl Owner {
    pub(in crate::daemon) fn new(
        shared: Arc<Shared>,
    ) -> (Self, tokio::sync::mpsc::Receiver<Ready>) {
        #[cfg(not(test))]
        let _ = shared;
        let (ready, receiver) = tokio::sync::mpsc::channel(16);
        (
            Self {
                ready,
                #[cfg(test)]
                shared,
            },
            receiver,
        )
    }
    /// Give a Ready session to the owner; if the owner is gone or full, the
    /// session ends here.
    pub(in crate::daemon) fn deliver(&self, ready: Ready) {
        if let Err(error) = self.ready.try_send(ready) {
            match error {
                tokio::sync::mpsc::error::TrySendError::Full(ready)
                | tokio::sync::mpsc::error::TrySendError::Closed(ready) => ready.close(),
            }
        }
    }
}

/// Which of two Ready sessions for one pair stays: the one the endpoint with
/// the lower id opened, so both sides of a simultaneous open keep the same
/// one; between two the same side opened, the newer (a reconnect replaces a
/// session that has not noticed it is gone).
fn replaces(new: &Ready, old: &Entry) -> bool {
    let lower = new.local_endpoint.min(new.peer_endpoint);
    match (new.initiator == lower, old.initiator == lower) {
        (true, false) => true,
        (false, true) => false,
        _ => true,
    }
}

impl Shared {
    pub(in crate::daemon) fn is_ready(&self, key: &Key) -> bool {
        self.sessions
            .lock()
            .map(|sessions| sessions.contains_key(key))
            .unwrap_or(true)
    }

    /// Keep `ready` if it wins against the session already held for its pair,
    /// and start holding it; otherwise close it. Never awaits.
    pub(in crate::daemon) fn install(
        self: &Arc<Self>,
        ready: Ready,
        held: &mut tokio::task::JoinSet<(Key, u64)>,
    ) {
        let key = ready.key();
        let Ok(mut sessions) = self.sessions.lock() else {
            ready.close();
            return;
        };
        if let Some(old) = sessions.get(&key)
            && !replaces(&ready, old)
        {
            drop(sessions);
            ready.close();
            return;
        }
        let serial = self.serial.fetch_add(1, Ordering::Relaxed);
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let entry = Entry {
            serial,
            initiator: ready.initiator,
            lifetime: ready.lifetime.clone(),
            stop: Some(stop),
            #[cfg(test)]
            role: ready.read.role(),
            #[cfg(test)]
            connection: ready.transport.connection_id(),
        };
        if let Some(mut old) = sessions.insert(key, entry) {
            old.lifetime.cancel();
            old.stop.take();
        }
        drop(sessions);
        held.spawn(hold(ready, stopped, serial));
    }

    /// A held session ended; forget it unless a newer one replaced it.
    pub(in crate::daemon) fn ended(&self, key: Key, serial: u64) {
        if let Ok(mut sessions) = self.sessions.lock()
            && sessions
                .get(&key)
                .is_some_and(|entry| entry.serial == serial)
        {
            sessions.remove(&key);
        }
    }

    /// An outgoing request ended, with Ready or for good. Counted for tests.
    pub(in crate::daemon) fn dialed(&self, _ready: bool) {
        #[cfg(test)]
        if _ready {
            self.hooks.dial_ready.fetch_add(1, Ordering::SeqCst);
        } else {
            self.hooks.dial_failed.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// End every held session: the registration is gone or the runtime stops.
    pub(in crate::daemon) fn cancel_all(&self) {
        let Ok(mut sessions) = self.sessions.lock() else {
            return;
        };
        for (_, mut entry) in std::mem::take(&mut *sessions) {
            entry.lifetime.cancel();
            entry.stop.take();
        }
    }

    #[cfg(test)]
    pub(in crate::daemon) fn snapshot(&self) -> Vec<Held> {
        self.sessions
            .lock()
            .unwrap()
            .iter()
            .map(|(key, entry)| Held {
                key: *key,
                initiator: entry.initiator,
                role: entry.role,
                connection: entry.connection,
            })
            .collect()
    }
}

/// Stop at Ready: the session is kept open and nothing is sent. Any frame from
/// the peer is not understood by this build yet and ends it, as do the
/// peer's end, the channel's idle limit, and the owner letting go.
async fn hold(
    ready: Ready,
    stopped: tokio::sync::oneshot::Receiver<()>,
    serial: u64,
) -> (Key, u64) {
    let key = ready.key();
    let Ready {
        mut transport,
        lifetime,
        authority,
        read,
        ..
    } = ready;
    tokio::select! {
        _ = stopped => {}
        _ = transport.recv_frame() => {}
    }
    lifetime.cancel();
    transport.cancel();
    drop(read);
    drop(authority);
    let drained = lifetime.clone();
    let _ = tokio::task::spawn_blocking(move || drained.drain()).await;
    (key, serial)
}

/// One outgoing attempt, after its wait. The runtime owns the lifetime and
/// cancels it on stop.
pub(in crate::daemon) async fn attempt(
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    work: Initiate,
    attempt: usize,
    lifetime: Arc<authority::Lifetime>,
) -> (Initiate, usize, std::result::Result<Ready, Failure>) {
    let wait = ATTEMPTS.get(attempt).copied().unwrap_or(0);
    if wait != 0 {
        tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
    }
    if lifetime.check().is_err() {
        return (work, attempt, Err(Failure::Refused));
    }
    let deadline = Instant::now() + DEADLINE;
    let result = initiate(state, local, &work, deadline, lifetime.clone()).await;
    if result.is_err() {
        lifetime.cancel();
        let drained = lifetime.clone();
        let _ = tokio::task::spawn_blocking(move || drained.drain()).await;
    }
    (work, attempt, result)
}

/// Whether a failed attempt is tried again.
pub(in crate::daemon) fn retry(failure: &Failure, attempt: usize) -> bool {
    matches!(failure, Failure::Unreachable) && attempt + 1 < ATTEMPTS.len()
}

pub(in crate::daemon) fn key_of(work: &Initiate) -> Key {
    work.key()
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::daemon) struct Held {
    pub(in crate::daemon) key: Key,
    pub(in crate::daemon) initiator: [u8; 32],
    pub(in crate::daemon) role: Role,
    pub(in crate::daemon) connection: u64,
}

/// Test-only ways to make the answering side misbehave or pause, and to count
/// what it admitted to the channel.
#[cfg(test)]
#[derive(Default)]
pub(in crate::daemon) struct Hooks {
    pub(in crate::daemon) admitted: std::sync::atomic::AtomicUsize,
    /// Outgoing requests that reached Ready, and that ended without it.
    pub(in crate::daemon) dial_ready: std::sync::atomic::AtomicUsize,
    pub(in crate::daemon) dial_failed: std::sync::atomic::AtomicUsize,
    /// Never answer a Begin.
    pub(in crate::daemon) silent: std::sync::atomic::AtomicBool,
    /// Never send Ready after the opener's proof.
    pub(in crate::daemon) withhold_ready: std::sync::atomic::AtomicBool,
    /// Report and wait after the opener's proof verified, before the cut is
    /// checked again.
    pub(in crate::daemon) pause: Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
}

#[cfg(test)]
impl Hooks {
    async fn answer(&self) {
        if self.silent.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
    }
    async fn proved(&self) {
        let pause = self.pause.lock().unwrap().take();
        if let Some((reached, resume)) = pause {
            let _ = reached.send(());
            let _ = resume.await;
        }
    }
    async fn ready(&self) {
        if self.withhold_ready.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
    }
}

#[cfg(test)]
mod tests;
