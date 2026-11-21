// SPDX-License-Identifier: MPL-2.0

//! An authenticated Live session between two members' devices: the
//! handshake up to Ready, and the session's life after it, with nothing but
//! liveness on it yet.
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
//! | 5 GovernanceHave | either way, after Ready | the sender's cut and its fact ids: a heartbeat only, for now |
//! | 11 Unavailable (5, authority changed; no transfer) | either way, after Ready | this membership's session is over for good |
//!
//! The remote endpoint id is only ever the channel's authenticated one, and it
//! must be the endpoint the member's pinned reference names. One absolute
//! deadline runs from the session's start through both proofs to Ready;
//! frames, whole or partial, never extend it. Nothing but the four handshake
//! frames is read or sent before Ready.
//!
//! **Who is a member** comes from a [`Roster`] per shared workspace, captured
//! again whenever the stored governance position moves (the runtime's scan).
//! A Begin that the roster does not name exactly is refused with no Store
//! turn, projection or signature. At most [`INCOMING_HANDSHAKES`] incoming
//! handshakes run at once, and [`HANDSHAKES_PER_ENDPOINT`] per endpoint and
//! direction; the opener's Proof is due [`PROOF_WAIT`] after the Challenge.
//! Signing is bounded apart from all of that: at most [`SIGNING`] live
//! signatures are in flight, held only around the signer call, so live
//! sessions cannot take the signer from the Owner's own share, invitation or
//! Join, and a peer that is slow or silent holds no signer place.
//!
//! **After Ready** ([`hold`]) a side sends its cached `GovernanceHave` once it
//! has sent nothing for [`IDLE`], and ends the session when no complete, valid
//! frame arrived for [`SILENCE`]. Receiving a `GovernanceHave` renews that
//! deadline and does nothing else; anything else but the final notice ends
//! the session. Every accepted governance change makes the captured cut
//! stale: the session captures again at the new cut and rechecks the peer on
//! the same session, with no second handshake. A peer that is no longer the
//! member this session proved is sent the final notice on this session and
//! the session ends; one that receives it waits the longest back-off before
//! dialing that member again, and then dials only if its own roster still
//! names it.
//!
//! **A member this side removed while it was apart** is not refused at its
//! Begin but answered with its removal in Ready's place, then refused
//! ([`notice`]: the frames, who is answered and what it costs).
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
use super::content;
use super::exchange;
use super::protocol::{AcceptedKind, FAMILY, Frame, TerminalMode, UnavailableReason, VERSION};
use koru_device::collaboration::member_read_proof::{Context, Scope};
use koru_network_edge::SessionControl;
use koru_network_edge::collaborator::{
    CollaboratorAddress, CollaboratorSender, CollaboratorSession, MAX_KNOWN_ENDPOINTS,
};
use koru_store_core::collaborator_live::{GovernanceCut, TransferId};
use koru_store_core::profile_units::binding::BindingReference;
use koru_store_core::service::{CollaboratorIdentity, CollaboratorMember, CollaboratorRead};
use rand_core::RngCore;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::time::Instant;

/// Common version 1, the Live family, Live version 1, kind Begin. A session
/// whose first frame starts with exactly these bytes is a Live session; the
/// channel dispatch matches them before any other decoder runs.
pub(in crate::daemon) const BEGIN: [u8; 4] = [super::super::protocol::VERSION, FAMILY, VERSION, 1];

/// The whole handshake, first byte to Ready, on either side. The answerer
/// measures it from the listener's accept, which marks the session taken,
/// so it ends inside the channel's 30-second admission deadline.
pub(in crate::daemon) const DEADLINE: Duration = super::super::protocol::DEADLINE;

/// After Ready: a side that has sent nothing for this long sends its cached
/// `GovernanceHave`. Well inside the channel's 120-second idle limit, and the
/// reading side never pauses (the channel ends a reader paused for 30 s).
pub(in crate::daemon) const IDLE: Duration = Duration::from_secs(20);

/// After Ready: a session from which no complete, valid frame arrived for
/// this long ends. Three heartbeats; inside the channel's idle limit, so this
/// side notices before the channel does.
pub(in crate::daemon) const SILENCE: Duration = Duration::from_secs(60);

/// Live signatures in flight at once, both directions together. The signer
/// refuses a fifth request in flight: two leave at least two for the Owner's
/// own share, invitation or Join. A place is held only around the signer
/// call, never across an open or a wait for the peer.
pub(in crate::daemon) const SIGNING: usize = 2;

/// How long a handshake waits for a signing place before it gives up.
pub(in crate::daemon) const SIGNER_WAIT: Duration = Duration::from_secs(3);

/// Incoming live handshakes in progress at once, from Begin to Ready or
/// refusal. Half the invitation listener's eight handlers, so live Begins
/// leave room for invitations, previews, claims and Joins. Outgoing ones are
/// bounded by the runtime's dials in flight (eight).
pub(in crate::daemon) const INCOMING_HANDSHAKES: usize = 4;

/// Live handshakes in progress at once with one remote endpoint, per
/// direction: a simultaneous open still has one each way.
pub(in crate::daemon) const HANDSHAKES_PER_ENDPOINT: usize = 1;

/// How long the answerer waits for the opener's Proof once the Challenge is
/// published. An honest opener, however slow its signer, answers within its
/// own wait for a signing place ([`SIGNER_WAIT`], 3 s) plus the signer's own
/// deadline (10 s, the bridge's), plus two short Store turns and the
/// transport: 15 s covers that with 2 s to spare and stays inside the
/// handshake's 25 s deadline.
pub(in crate::daemon) const PROOF_WAIT: Duration = Duration::from_secs(15);

/// How long a roster is kept after reading its workspace started failing for
/// a reason that may pass (a storage error, a cut moving under the capture),
/// before its sessions end.
pub(in crate::daemon) const ROSTER_GRACE: Duration = Duration::from_secs(30);

/// How long whether a workspace is shared is trusted from its last look at
/// its file, when the Store does not hold it open.
const SHARED_FLAG_AGE: Duration = Duration::from_secs(600);

/// Between two Store turns one thread takes back to back: the standard
/// mutex wakes a waiter on release but does not hand it the lock, so a
/// thread that retakes it at once can keep everyone else out for the whole
/// loop. A millisecond lets the waiter in.
const TURN_GAP: Duration = Duration::from_millis(1);

/// How long a fresh session the peer opened waits beside the one this side
/// opened before it replaces it (see [`Shared::install`]).
pub(in crate::daemon) const CANDIDATE_GRACE: Duration = Duration::from_secs(3);

/// How long a side that sent the final notice, or received it, waits for the
/// other side's end before it lets go.
const NOTICE_WAIT: Duration = Duration::from_secs(3);

/// How long the side that sends a terminal (a removal, its own Leave) waits
/// for its answer: an honest receiver's judgement of it, which waits at
/// most `VERIFY_WAIT` (10 s) for membership's own place, then verifies and
/// commits a closure within governance's bounds; doubled for margin. A
/// terminal is never behind content: the receiver judges each kind in its
/// own slot and place.
const TERMINAL_WAIT: Duration = Duration::from_secs(20);

/// How many times a receiver judges a terminal again whose judgement could
/// not finish (the stored position moved under its commit, or the device's
/// membership place stayed busy), a moment ([`REPLY_RETRY`]) apart: about
/// as long as its sender waits ([`TERMINAL_WAIT`]).
const TERMINAL_TRIES: usize = 15;

/// A session's first terminal, as received: its id, its header (to judge it
/// again), its payload once complete, the judgements it has had, how many
/// times its header arrived, and whether it is settled: it had a final
/// answer, or forfeited its exemption (after which it is an ordinary
/// transfer).
struct TerminalIn {
    id: TransferId,
    header: Vec<u8>,
    payload: Option<Vec<u8>>,
    tries: usize,
    headers: usize,
    settled: bool,
}

/// How many headers of a session's first terminal are exempt from waiting
/// and from the flood limits: its first, and an honest remover's resends,
/// at most one a second ([`REPLY_RETRY`]) for its whole wait
/// ([`TERMINAL_WAIT`]).
const TERMINAL_HEADERS: usize = 1 + (TERMINAL_WAIT.as_millis() / REPLY_RETRY.as_millis()) as usize;

/// How long an opener waits for a free handshake place, within its deadline.
const HANDSHAKE_POLL: Duration = Duration::from_millis(50);

/// Outgoing attempts for one request, and the wait before each. Only a dial
/// that fails before the other side answered is tried again; a refusal is
/// final for this request.
const ATTEMPTS: [u64; 3] = [0, 1000, 3000];

/// One session per pair: the workspace and the other member's Profile.
pub(in crate::daemon) type Key = (WorkspaceId, ProfileId);

type Pending<T> = Pin<Box<dyn Future<Output = T> + Send>>;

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

/// One live signature: wait (bounded) for a signing place, hold it only
/// around the signer call.
async fn sign(state: &AppState, shared: &Shared, context: &Context) -> Result<[u8; 64]> {
    let place = tokio::time::timeout(SIGNER_WAIT, shared.signing.clone().acquire_owned())
        .await
        .map_err(|_| refused())?
        .map_err(|_| refused())?;
    #[cfg(test)]
    shared.hooks.most_signing.fetch_max(
        SIGNING - shared.signing.available_permits(),
        Ordering::SeqCst,
    );
    let signed = state.sign_member_read_proof(context).await;
    drop(place);
    signature(signed.map_err(signing)?)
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
    control: SessionControl,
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

/// What this side holds before any frame: its own captured identity, the
/// reference its membership is pinned to, and its heartbeat, all of one cut.
#[derive(Clone)]
pub(in crate::daemon) struct Own {
    identity: Arc<CollaboratorIdentity>,
    reference: BindingReference,
    /// This cut's encoded `GovernanceHave`: computed once per capture, off
    /// the Store mutex, never by a timer.
    have: Arc<Vec<u8>>,
    /// This cut, and the id of every fact it holds.
    cut: GovernanceCut,
    ids: Arc<BTreeSet<FactId>>,
    /// Whether this side's own member may write at this cut. A move that
    /// gains it looks again at what the peer lacks ([`run`]).
    writes: bool,
}

/// One shared workspace as this side's last capture states it: its own
/// identity at that cut and every other active member, each with the
/// reference its membership is pinned to (and so the endpoint to dial).
pub(in crate::daemon) struct Roster {
    own: Own,
    members: BTreeMap<ProfileId, CollaboratorMember>,
    /// This side's own role at the cut: a Room subscription's read permit
    /// depends on it.
    own_role: Option<Role>,
    /// The members this side's own Actor removed, as the cut states them:
    /// a Begin of theirs is answered with its removal ([`notice`]).
    removed: BTreeMap<ProfileId, notice::Removed>,
}

impl Roster {
    fn version(&self) -> loro::VersionVector {
        self.own.identity.version()
    }
    fn own_endpoint(&self) -> [u8; 32] {
        self.own.reference.actor().endpoint
    }
}

/// One Store turn, then one projection and the heartbeat outside the Store
/// mutex: the placed local reader's identity and cut, every other member as
/// that cut states it, and the local reference from the local authority.
async fn capture(
    state: &Arc<AppState>,
    local: &Arc<LocalAuthority>,
    shared: &Arc<Shared>,
    workspace: WorkspaceId,
) -> Result<Roster> {
    #[cfg(test)]
    shared.hooks.captures.fetch_add(1, Ordering::SeqCst);
    #[cfg(not(test))]
    let _ = shared;
    let state = Arc::downgrade(state);
    let local = local.clone();
    tokio::task::spawn_blocking(move || {
        let state = Turn::take(&state).ok_or_else(refused)?;
        let authority = state.collaboration_authority().ok_or_else(refused)?;
        let identity = state
            .store
            .lock()
            .map_err(|_| refused())?
            .prepare_collaborator_identity(workspace)?;
        let members = identity.members(authority.as_ref())?.clone();
        // One projection serves this side's role and the members it removed.
        let projection = identity.governance().project(authority.as_ref()).ok();
        let own_role = projection
            .as_ref()
            .and_then(|projection| projection.active_role(identity.actor.profile));
        let removed = notice::removals(&identity, projection.as_ref(), |target, generation| {
            state
                .store
                .lock()
                .is_ok_and(|store| store.removal_untold(workspace, target, generation))
        });
        let reference = local.member_reference(identity.actor.profile)?;
        check_actor_reference(&reference, &identity.actor).map_err(|_| refused())?;
        local.check_current(workspace, &identity.actor)?;
        let (cut, facts) = identity.have()?;
        let ids = Arc::new(facts.iter().copied().collect::<BTreeSet<_>>());
        let have = Frame::GovernanceHave { cut, facts }.encode()?;
        Ok(Roster {
            own_role,
            removed,
            own: Own {
                identity: Arc::new(identity),
                reference,
                have: Arc::new(have),
                cut,
                ids,
                writes: own_role.is_some_and(koru_store_core::collaboration::can_write_content),
            },
            members,
        })
    })
    .await
    .map_err(|_| refused())?
}

/// `reference` must be exactly the pinned member `roster` holds, at
/// `generation`, in this genesis. Answers this side's own capture there.
fn admit_in(
    roster: &Roster,
    genesis: FactId,
    generation: Generation,
    reference: &BindingReference,
) -> Result<Own> {
    let member = roster
        .members
        .get(&reference.profile())
        .ok_or_else(refused)?;
    if roster.own.identity.genesis != genesis
        || member.generation != generation
        || member.reference != *reference
    {
        return Err(refused());
    }
    Ok(roster.own.clone())
}

/// The workspace's roster, current: one cheap Store turn reads the stored
/// governance position and refreshes the roster's original read basis; a
/// capture runs only when either moved, and the new roster is installed for
/// every session of the workspace to recheck at. Only ever reached for a
/// member's Begin or an opener's own dial, never for a stranger's.
async fn current_roster(
    state: &Arc<AppState>,
    local: &Arc<LocalAuthority>,
    shared: &Arc<Shared>,
    workspace: WorkspaceId,
) -> Result<Arc<Roster>> {
    let current = shared.roster(workspace);
    let look_state = Arc::downgrade(state);
    let look_roster = current.clone();
    let (version, fresh) = tokio::task::spawn_blocking(move || {
        let look_state = Turn::take(&look_state).ok_or_else(refused)?;
        let mut store = look_state.store.lock().map_err(|_| refused())?;
        let version = store.collaborator_version(workspace)?;
        let fresh = look_roster.is_some_and(|roster| {
            store
                .refresh_collaborator_identity(&roster.own.identity)
                .is_ok()
        });
        Ok::<_, Error>((version, fresh))
    })
    .await
    .map_err(|_| refused())??;
    if let Some(roster) = &current
        && fresh
        && roster.version() == version
    {
        return Ok(roster.clone());
    }
    let roster = Arc::new(capture(state, local, shared, workspace).await?);
    shared.apply(&Scan {
        listed: None,
        changes: vec![Change {
            workspace,
            seen: current,
            roster: Some(roster.clone()),
            leaving: None,
        }],
    });
    for moved in shared.take_reauthorize() {
        state.reauthorize_workspace_rooms(moved);
    }
    Ok(shared.roster(workspace).unwrap_or(roster))
}

/// A handshake or control frame from this side: reserve the slot with
/// nothing held, then publish in one turn under the original placed local
/// reader's fence and this session's lifetime.
async fn publish_identity(
    state: &Arc<AppState>,
    identity: &Arc<CollaboratorIdentity>,
    sender: &CollaboratorSender,
    control: &SessionControl,
    lifetime: &Arc<authority::Lifetime>,
    frame: &[u8],
) -> Result<()> {
    let reserved = sender.reserve_frame(frame).await.map_err(|_| refused())?;
    let state = Arc::downgrade(state);
    let identity = identity.clone();
    let lifetime = lifetime.clone();
    let control = control.clone();
    tokio::task::spawn_blocking(move || {
        control.check_current().map_err(|_| refused())?;
        let state = Turn::take(&state).ok_or_else(refused)?;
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
    sender: &CollaboratorSender,
    control: &SessionControl,
    frame: Option<&[u8]>,
) -> Result<()> {
    let reserved = match frame {
        Some(frame) => Some(sender.reserve_frame(frame).await.map_err(|_| refused())?),
        None => None,
    };
    let state = Arc::downgrade(state);
    let read = read.clone();
    let authority = authority.clone();
    let control = control.clone();
    tokio::task::spawn_blocking(move || {
        control.check_current().map_err(|_| refused())?;
        let state = Turn::take(&state).ok_or_else(refused)?;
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

/// The peer read at `identity`'s cut. The identity's members were projected
/// when it was captured, outside the Store mutex; this turn only looks the
/// peer up and checks the local reader's fence.
async fn prepare_read(
    state: &Arc<AppState>,
    identity: &Arc<CollaboratorIdentity>,
    peer: &Actor,
    generation: Generation,
    authority: &Arc<PeerAuthority>,
) -> Result<Arc<CollaboratorRead>> {
    let state = Arc::downgrade(state);
    let identity = identity.clone();
    let peer = peer.clone();
    let authority = authority.clone();
    tokio::task::spawn_blocking(move || {
        let state = Turn::take(&state).ok_or_else(refused)?;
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
///
/// Before anything costs a Store turn, a projection or a signature, the
/// Begin must name exactly a member the workspace's roster holds, and a
/// handshake place must be free; otherwise it is refused at once.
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
    let shared = &owner.shared;
    let remote = *transport.remote_endpoint().as_bytes();
    let early = || {
        let peer = actor_of(&reference)?;
        // A member whose session misbehaved is refused for a while.
        if shared.barred(&(workspace, peer.profile)) {
            return Err(refused());
        }
        koru_store_core::service::check_claimant_endpoint(&reference, &remote)?;
        // A member this side removed, still in memory only, is answered with
        // its removal instead, at most once a while ([`notice`]).
        let removal = match shared.admissible(workspace, genesis, generation, &reference) {
            Ok(_) => None,
            Err(error) => Some(
                notice::removal(shared, workspace, genesis, generation, &reference).ok_or(error)?,
            ),
        };
        let place = shared
            .handshake(remote, Direction::Incoming)
            .ok_or_else(refused)?;
        // One answer at a time on this device, and once a while per member.
        let removal = match removal {
            Some(removal) => Some((
                removal,
                shared
                    .notices
                    .reserve(&(workspace, peer.profile), generation)
                    .ok_or_else(refused)?,
            )),
            None => None,
        };
        Ok::<_, Error>((peer, place, removal))
    };
    let (peer, _place, removal) = early().inspect_err(|_| {
        #[cfg(test)]
        shared.hooks.refused_early.fetch_add(1, Ordering::SeqCst);
    })?;
    if let Some((_, answering)) = removal {
        let begun = notice::Begun {
            workspace,
            genesis,
            generation,
            reference,
            nonce: opener_nonce,
            peer,
            remote,
        };
        return Err(notice::answer(
            &state, &local, shared, transport, begun, answering, deadline, &lifetime,
        )
        .await);
    }
    tokio::time::timeout_at(deadline, async move {
        #[cfg(test)]
        shared.hooks.answer().await;
        // A member's Begin: the roster it matched must be the current one.
        let roster = current_roster(&state, &local, shared, workspace).await?;
        let own = admit_in(&roster, genesis, generation, &reference)?;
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
        let proof = sign(&state, shared, &answerer).await?;
        let sender = transport.frame_sender();
        let control = transport.control();
        publish_identity(
            &state,
            &own.identity,
            &sender,
            &control,
            &lifetime,
            &Frame::Challenge {
                initiator: opener.clone(),
                provider: answerer,
                reference: own.reference.clone(),
                signature: proof,
            }
            .encode()?,
        )
        .await?;
        let Frame::Proof(proof) = tokio::time::timeout(PROOF_WAIT, receive(&mut transport))
            .await
            .map_err(|_| refused())??
        else {
            return Err(refused());
        };
        check_proof(&opener, &reference, &proof)?;
        let authority = Arc::new(PeerAuthority {
            workspace,
            actor: peer.clone(),
            lifetime: lifetime.clone(),
            control: control.clone(),
        });
        #[cfg(test)]
        shared.hooks.proved().await;
        let read = prepare_read(&state, &own.identity, &peer, generation, &authority).await?;
        transport.admit().await.map_err(|_| refused())?;
        #[cfg(test)]
        {
            shared.hooks.admitted.fetch_add(1, Ordering::SeqCst);
            shared.hooks.ready().await;
        }
        publish_read(
            &state,
            &read,
            &authority,
            &sender,
            &control,
            Some(&Frame::Ready.encode()?),
        )
        .await?;
        Ok(Ready {
            workspace,
            peer,
            generation,
            role: read.role(),
            initiator: remote,
            local_endpoint,
            peer_endpoint: remote,
            transport,
            lifetime,
            authority,
            read,
            own,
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
    /// Anything else, including any refusal by either side, the deadline and
    /// the owner letting go. Final for this attempt.
    Refused,
}

/// The opening side. `address` only routes the dial: the endpoint it names
/// must be the one the peer's pinned reference names, and the channel must
/// authenticate exactly that endpoint.
pub(in crate::daemon) async fn initiate(
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    shared: &Arc<Shared>,
    work: &Initiate,
    deadline: Instant,
    lifetime: Arc<authority::Lifetime>,
) -> std::result::Result<Ready, Failure> {
    initiate_in(state, local, shared, work, deadline, lifetime, None).await
}

pub(in crate::daemon) async fn initiate_attachment(
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    shared: &Arc<Shared>,
    work: &Initiate,
    deadline: Instant,
    lifetime: Arc<authority::Lifetime>,
    marker: [u8; 4],
) -> std::result::Result<AttachmentReady, Failure> {
    initiate_in(state, local, shared, work, deadline, lifetime, Some(marker))
        .await
        .map(Ready::into_attachment)
}

async fn initiate_in(
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    shared: &Arc<Shared>,
    work: &Initiate,
    deadline: Instant,
    lifetime: Arc<authority::Lifetime>,
    marker: Option<[u8; 4]>,
) -> std::result::Result<Ready, Failure> {
    let refused = |_| Failure::Refused;
    join::require_internal_foreign_governance().map_err(refused)?;
    let workspace = work.workspace;
    tokio::time::timeout_at(deadline, async move {
        let roster = current_roster(&state, &local, shared, workspace)
            .await
            .map_err(refused)?;
        let own = roster.own.clone();
        let member = roster
            .members
            .get(&work.peer)
            .cloned()
            .ok_or(Failure::Refused)?;
        let peer = actor_of(&member.reference).map_err(refused)?;
        let peer_endpoint = member.reference.actor().endpoint;
        let local_endpoint = own.reference.actor().endpoint;
        if work.address.endpoint_id.as_bytes() != &peer_endpoint || peer_endpoint == local_endpoint
        {
            return Err(Failure::Refused);
        }
        let _place = loop {
            if let Some(place) = shared.handshake(peer_endpoint, Direction::Outgoing) {
                break place;
            }
            tokio::time::sleep(HANDSHAKE_POLL).await;
        };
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
        let sender = transport.frame_sender();
        let control = transport.control();
        let opener_nonce = nonce().map_err(refused)?;
        let mut start = Frame::Begin {
            workspace,
            genesis: own.identity.genesis,
            generation: own.identity.generation,
            reference: own.reference.clone(),
            nonce: opener_nonce,
        }
        .encode()
        .map_err(refused)?;
        if let Some(marker) = marker {
            start[..BEGIN.len()].copy_from_slice(&marker);
        }
        publish_identity(&state, &own.identity, &sender, &control, &lifetime, &start)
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
            control: control.clone(),
        });
        let read = prepare_read(&state, &own.identity, &peer, member.generation, &authority)
            .await
            .map_err(refused)?;
        let proof = sign(&state, shared, &ours).await.map_err(refused)?;
        publish_read(
            &state,
            &read,
            &authority,
            &sender,
            &control,
            Some(&Frame::Proof(proof).encode().map_err(refused)?),
        )
        .await
        .map_err(refused)?;
        let answer = receive(&mut transport).await.map_err(refused)?;
        // In Ready's place, the answer to a member the answerer removed
        // ([`notice`]): its removal is taken and judged, and the dial ends.
        if notice::is_removal_answer(&answer) {
            let opener = notice::Opener {
                workspace,
                read: &read,
                authority: &authority,
                own: &own,
                peer: &peer,
                peer_generation: member.generation,
            };
            notice::take(&state, &local, shared, &mut transport, opener, &lifetime).await;
            return Err(Failure::Refused);
        }
        let Frame::Ready = answer else {
            return Err(Failure::Refused);
        };
        publish_read(&state, &read, &authority, &sender, &control, None)
            .await
            .map_err(refused)?;
        Ok(Ready {
            workspace,
            peer,
            generation: member.generation,
            role: read.role(),
            initiator: local_endpoint,
            local_endpoint,
            peer_endpoint,
            transport,
            lifetime,
            authority,
            read,
            own,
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

/// Requests for outgoing sessions made by hand, consumed only by the
/// runtime. Production asks through the runtime's own scan instead.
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
    /// Internal builds only; tests drive sessions by hand through it.
    #[cfg(test)]
    pub(in crate::daemon) fn request(&self, work: Initiate) -> Result<()> {
        join::require_internal_foreign_governance()?;
        self.sender.try_send(work).map_err(|_| refused())
    }
}

/// An authenticated session at Ready, handed to the session owner. It keeps
/// what Ready established, the peer's role included, in every build.
pub(in crate::daemon) struct Ready {
    workspace: WorkspaceId,
    peer: Actor,
    /// The peer's membership generation the proofs covered.
    generation: Generation,
    /// The peer's role at the cut Ready was reached at.
    role: Role,
    initiator: [u8; 32],
    local_endpoint: [u8; 32],
    peer_endpoint: [u8; 32],
    transport: CollaboratorSession,
    lifetime: Arc<authority::Lifetime>,
    authority: Arc<PeerAuthority>,
    read: Arc<CollaboratorRead>,
    own: Own,
}

impl Ready {
    fn key(&self) -> Key {
        (self.workspace, self.peer.profile)
    }

    pub(in crate::daemon) fn into_attachment(self) -> AttachmentReady {
        AttachmentReady {
            workspace: self.workspace,
            genesis: self.own.identity.genesis,
            peer_endpoint: self.peer_endpoint,
            transport: self.transport,
            lifetime: self.lifetime,
            authority: self.authority,
            read: self.read,
        }
    }
    /// Close without handing over: nothing was published after Ready.
    fn close(self) {
        self.lifetime.cancel();
        self.transport.cancel();
    }
}

/// Scope-2 authentication and original permit, without a second Live loop.
pub(in crate::daemon) struct AttachmentReady {
    pub(in crate::daemon) workspace: WorkspaceId,
    pub(in crate::daemon) genesis: FactId,
    pub(in crate::daemon) peer_endpoint: [u8; 32],
    pub(in crate::daemon) transport: CollaboratorSession,
    pub(in crate::daemon) lifetime: Arc<authority::Lifetime>,
    pub(in crate::daemon) authority: Arc<PeerAuthority>,
    pub(in crate::daemon) read: Arc<CollaboratorRead>,
}

impl AttachmentReady {
    pub(in crate::daemon) async fn send_attachment_control(
        &self,
        state: &Arc<AppState>,
        bytes: &[u8],
    ) -> Result<()> {
        publish_read(
            state,
            &self.read,
            &self.authority,
            &self.transport.frame_sender(),
            &self.transport.control(),
            Some(bytes),
        )
        .await
    }
}

/// Which way a handshake runs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::daemon) enum Direction {
    Incoming,
    Outgoing,
}

#[derive(Default)]
struct Handshakes {
    /// Incoming handshakes in progress.
    total: usize,
    incoming: HashMap<[u8; 32], usize>,
    outgoing: HashMap<[u8; 32], usize>,
}

/// A handshake place, given back when dropped.
pub(in crate::daemon) struct Place {
    shared: Arc<Shared>,
    endpoint: [u8; 32],
    direction: Direction,
}

impl Drop for Place {
    fn drop(&mut self) {
        let Ok(mut handshakes) = self.shared.handshakes.lock() else {
            return;
        };
        if self.direction == Direction::Incoming {
            handshakes.total = handshakes.total.saturating_sub(1);
        }
        let per = match self.direction {
            Direction::Incoming => &mut handshakes.incoming,
            Direction::Outgoing => &mut handshakes.outgoing,
        };
        if let Some(count) = per.get_mut(&self.endpoint) {
            *count -= 1;
            if *count == 0 {
                per.remove(&self.endpoint);
            }
        }
    }
}

/// This side's own Leave, found when its membership ended: the unit that
/// holds it, for the terminal transfer each session sends before it ends.
pub(in crate::daemon) struct Leaving {
    governance: Governance,
    loss: FactId,
}

/// What a held session is handed: the newest roster of its workspace, or
/// this side's own Leave.
#[derive(Clone)]
pub(in crate::daemon) enum Update {
    Roster(Arc<Roster>),
    Leaving(Arc<Leaving>),
}

/// One held session in the owner's record.
struct Slot {
    serial: u64,
    initiator: [u8; 32],
    lifetime: Arc<authority::Lifetime>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    /// The newest roster of the workspace, for the session to recheck at.
    recheck: tokio::sync::watch::Sender<Option<Update>>,
    /// The peer's role at the cut last checked (at Ready, then each recheck).
    role: Role,
    attachment_capable: bool,
    #[cfg(test)]
    connection: u64,
}

impl Slot {
    fn end(mut self) {
        self.lifetime.cancel();
        self.stop.take();
    }
}

/// A pair's record: the session in use, and a fresh one the peer opened
/// that waits to replace it (see [`Shared::install`]).
struct Entry {
    main: Slot,
    candidate: Option<Slot>,
}

impl Entry {
    fn end(self) {
        self.main.end();
        if let Some(candidate) = self.candidate {
            candidate.end();
        }
    }
}

/// What the runtime should dial: a member of a shared workspace with no
/// session, routed by its pinned endpoint.
pub(in crate::daemon) struct Want {
    pub(in crate::daemon) key: Key,
    pub(in crate::daemon) address: CollaboratorAddress,
    /// Whether this side has the lower endpoint of the pair: it dials first.
    pub(in crate::daemon) lower: bool,
}

/// A scan's result: the workspaces it listed, if it listed them, and every
/// roster that changed (`None`: no longer shared here, or this side no longer
/// a current member).
#[derive(Default)]
pub(in crate::daemon) struct Scan {
    pub(in crate::daemon) listed: Option<Vec<WorkspaceId>>,
    changes: Vec<Change>,
}

/// One roster change: the workspace, the roster the change was decided
/// against, and the new one (`None`: no longer shared here, or this side no
/// longer a current member).
struct Change {
    workspace: WorkspaceId,
    seen: Option<Arc<Roster>>,
    roster: Option<Arc<Roster>>,
    /// This side's own Leave, when that is why its roster goes.
    leaving: Option<Arc<Leaving>>,
}

impl Scan {
    /// Whether this scan ends `key` as a membership here: its workspace is
    /// gone, or its new roster no longer names the peer.
    pub(in crate::daemon) fn ends(&self, key: &Key) -> bool {
        self.changes.iter().any(|change| {
            change.workspace == key.0
                && change
                    .roster
                    .as_ref()
                    .is_none_or(|roster| !roster.members.contains_key(&key.1))
        })
    }
}

// W14, working offline (the hand test's switch). Kept apart from the
// session's own rules: it only edits a scan's result before it is applied.
impl Scan {
    /// Hold `offline` workspaces out of this scan: no new roster for them,
    /// and the one this side holds, if any, removed, as for a workspace no
    /// longer shared here. Every session of theirs then ends, nobody is
    /// dialed and a member's Begin is refused before any Store turn, until
    /// the workspace is let go and the next scan captures it again. A
    /// removal this side decided for itself (its own Leave) is kept as it is.
    pub(in crate::daemon) fn hold_offline(
        &mut self,
        offline: &BTreeSet<WorkspaceId>,
        shared: &Shared,
    ) {
        if offline.is_empty() {
            return;
        }
        self.changes
            .retain(|change| change.roster.is_none() || !offline.contains(&change.workspace));
        for workspace in offline {
            if self
                .changes
                .iter()
                .any(|change| change.workspace == *workspace)
            {
                continue;
            }
            if let Some(seen) = shared.roster(*workspace) {
                self.changes.push(Change {
                    workspace: *workspace,
                    seen: Some(seen),
                    roster: None,
                    leaving: None,
                });
            }
        }
    }
}

/// The session owner's state: at most one session in use per pair, the
/// rosters, the handshake and signing places.
pub(in crate::daemon) struct Shared {
    sessions: Mutex<BTreeMap<Key, Entry>>,
    pub(in crate::daemon::invitations) attachment_jobs: super::super::attachments::Jobs,
    pub(in crate::daemon::invitations) offline: super::super::Offline,
    rosters: Mutex<HashMap<WorkspaceId, Arc<Roster>>>,
    handshakes: Mutex<Handshakes>,
    signing: Arc<tokio::sync::Semaphore>,
    /// One incoming transfer judged at a time on this device.
    verifying: Arc<tokio::sync::Semaphore>,
    /// Wakes the runtime's scan after an accepted change, so the known
    /// endpoints follow at once.
    pub(in crate::daemon) wake: tokio::sync::Notify,
    /// Workspaces whose roster could not be read again for a reason that may
    /// pass, since when: their roster is kept for [`ROSTER_GRACE`].
    failing: Mutex<HashMap<WorkspaceId, Instant>>,
    /// Whether each workspace not held open by the Store is shared, from the
    /// last look at its file, and when.
    shared_flags: Mutex<HashMap<WorkspaceId, (bool, Instant)>>,
    /// The last hint that a workspace may have become shared (a local
    /// authority change, a finished Join): the next listing looks again at
    /// every workspace it has not looked at since.
    hinted: Mutex<Option<Instant>>,
    serial: AtomicU64,
    idle_ms: AtomicU64,
    silence_ms: AtomicU64,
    /// Each pair's judgement back-off and bar ([`Strike`]).
    strikes: Mutex<HashMap<Key, Strike>>,
    /// Each pair's content judgement back-off ([`ContentStrike`]), apart from
    /// membership's; survives reconnects.
    content_strikes: Mutex<HashMap<Key, ContentStrike>>,
    /// Each pair's content budget ([`Budget`]); survives reconnects.
    budgets: Mutex<HashMap<Key, Budget>>,
    /// When each pair's role refusals began to be answered as a wait (its
    /// Have named facts this side lacked), until a transfer of its is
    /// accepted ([`ROLE_WAIT`]); survives reconnects, so a reconnect does
    /// not buy another window.
    role_waits: Mutex<HashMap<Key, Instant>>,
    /// When each pair last had a whole snapshot judged; survives reconnects.
    snapshots: Mutex<HashMap<Key, Instant>>,
    /// Content's own judging place: a membership transfer never waits
    /// behind a content judgement.
    content_verifying: Arc<tokio::sync::Semaphore>,
    /// Documents not syncing with a peer, and why, on either side.
    content_status: Mutex<HashMap<(Key, koru_store_core::DocumentId), &'static str>>,
    /// Workspaces whose access (a member's role, generation or pin, or this
    /// side's own standing) moved: their Room subscriptions are
    /// re-authorized.
    reauthorize: Mutex<Vec<WorkspaceId>>,
    /// Removed members answered with their removal ([`notice`]).
    pub(in crate::daemon) notices: notice::Notices,
    #[cfg(test)]
    pub(in crate::daemon) hooks: Hooks,
}

/// Tests' routes, by endpoint: their endpoints have no address lookup, so
/// each node names its own address here once it listens.
#[cfg(test)]
static TEST_ROUTES: std::sync::LazyLock<Mutex<HashMap<[u8; 32], CollaboratorAddress>>> =
    std::sync::LazyLock::new(Mutex::default);

impl Default for Shared {
    fn default() -> Self {
        Self {
            sessions: Mutex::default(),
            attachment_jobs: Default::default(),
            offline: Default::default(),
            rosters: Mutex::default(),
            handshakes: Mutex::default(),
            signing: Arc::new(tokio::sync::Semaphore::new(SIGNING)),
            verifying: Arc::new(tokio::sync::Semaphore::new(1)),
            wake: tokio::sync::Notify::new(),
            failing: Mutex::default(),
            shared_flags: Mutex::default(),
            hinted: Mutex::default(),
            serial: AtomicU64::new(0),
            idle_ms: AtomicU64::new(IDLE.as_millis() as u64),
            silence_ms: AtomicU64::new(SILENCE.as_millis() as u64),
            strikes: Mutex::default(),
            content_verifying: Arc::new(tokio::sync::Semaphore::new(1)),
            budgets: Mutex::default(),
            content_strikes: Mutex::default(),
            role_waits: Mutex::default(),
            snapshots: Mutex::default(),
            content_status: Mutex::default(),
            reauthorize: Mutex::default(),
            notices: notice::Notices::default(),
            #[cfg(test)]
            hooks: Hooks::default(),
        }
    }
}

/// Handed to every handshake: where a Ready session goes.
#[derive(Clone)]
pub(in crate::daemon) struct Owner {
    ready: tokio::sync::mpsc::Sender<Ready>,
    shared: Arc<Shared>,
}

impl Owner {
    pub(in crate::daemon::invitations) fn try_serve_attachment(
        &self,
        workspace: WorkspaceId,
    ) -> Option<tokio::sync::OwnedSemaphorePermit> {
        if self.shared.working_offline(workspace) {
            return None;
        }
        self.shared.attachment_jobs.try_serve()
    }

    pub(in crate::daemon::invitations) async fn attachment_went_offline(
        &self,
        workspace: WorkspaceId,
    ) {
        self.shared
            .attachment_jobs
            .until_offline(&self.shared, workspace)
            .await;
    }

    pub(in crate::daemon) fn new(
        shared: Arc<Shared>,
    ) -> (Self, tokio::sync::mpsc::Receiver<Ready>) {
        let (ready, receiver) = tokio::sync::mpsc::channel(16);
        (Self { ready, shared }, receiver)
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

/// Whether a roster change decided against what was then current takes
/// effect over what is current now (`same`: the same roster). A capture
/// replaces the roster it was decided against, or a roster no newer than
/// itself; it never replaces a newer one, and never brings back a roster
/// removed meanwhile. A removal removes only the roster it was decided
/// against. Governance positions only grow, so a later capture is never
/// older than an earlier one.
fn takes(
    same: bool,
    current: Option<&loro::VersionVector>,
    new: Option<&loro::VersionVector>,
) -> bool {
    match (new, current) {
        (Some(_), _) if same => true,
        (Some(new), Some(current)) => current.partial_cmp(new) != Some(std::cmp::Ordering::Greater),
        (Some(_), None) => false,
        (None, current) => same && current.is_some(),
    }
}

/// Whether `new` takes over from the session in use, by the tie-break both
/// sides apply alike: the one the lower endpoint opened stays; between two
/// the same side opened, the newer (a reconnect replaces a session that has
/// not noticed it is gone).
fn replaces(new: &Ready, old: &Slot) -> bool {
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

    /// Whether `key` has a session in use, for what a person is told. A
    /// table that cannot be read answers no: unlike
    /// [`is_ready`](Self::is_ready), whose yes keeps the dialer from dialing
    /// a pair twice, this answer is a statement that work is reaching a
    /// member.
    pub(in crate::daemon) fn is_connected(&self, key: &Key) -> bool {
        self.sessions
            .lock()
            .is_ok_and(|sessions| sessions.contains_key(key))
    }

    /// Whether the session with `serial` is the one in use for `key`, not a
    /// candidate waiting beside it: only that one starts an exchange.
    fn is_main(&self, key: &Key, serial: u64) -> bool {
        self.sessions.lock().is_ok_and(|sessions| {
            sessions
                .get(key)
                .is_some_and(|entry| entry.main.serial == serial)
        })
    }

    /// `key`'s session sent something an honest device never sends: its
    /// Begins are refused for [`MISBEHAVED_WAIT`].
    fn misbehaved(&self, key: &Key) {
        let wait = MISBEHAVED_WAIT;
        #[cfg(test)]
        let wait = self.hooks.longest_backoff.lock().unwrap().unwrap_or(wait);
        if let Ok(mut strikes) = self.strikes.lock() {
            strikes.entry(*key).or_default().barred_until = Some(Instant::now() + wait);
        }
    }

    /// A content judgement of `key`'s refused (`role`: for its role, or told
    /// to wait for it): the next waits longer, and headers inside the wait
    /// are refused for role when it followed a role refusal, else told to
    /// wait.
    fn content_back_off(&self, key: &Key, role: bool) {
        if let Ok(mut strikes) = self.content_strikes.lock() {
            let strike = strikes.entry(*key).or_insert(ContentStrike {
                delay: Duration::ZERO,
                until: Instant::now(),
                role,
            });
            strike.delay = grown(strike.delay, JUDGE_BACKOFF);
            strike.until = Instant::now() + strike.delay;
            strike.role = role;
        }
        #[cfg(test)]
        self.hooks.content_backoffs.fetch_add(1, Ordering::SeqCst);
    }

    /// Whether `key` is inside content's back-off now, and if so whether it
    /// followed a role refusal.
    fn content_backing_off(&self, key: &Key) -> Option<bool> {
        self.content_strikes.lock().ok().and_then(|strikes| {
            strikes
                .get(key)
                .filter(|strike| Instant::now() < strike.until)
                .map(|strike| strike.role)
        })
    }

    /// A content transfer of `key`'s accepted or already held: no back-off.
    fn content_judged_well(&self, key: &Key) {
        if let Ok(mut strikes) = self.content_strikes.lock() {
            strikes.remove(key);
        }
    }

    /// The content budget's size and the time it takes to refill from empty
    /// ([`CONTENT_BUDGET`] a minute; tests shorten both).
    fn budget_rate(&self) -> (u64, Duration) {
        #[cfg(test)]
        if let Some(rate) = *self.hooks.content_budget.lock().unwrap() {
            return rate;
        }
        (CONTENT_BUDGET, CONTENT_BUDGET_REFILL)
    }

    /// `key`'s budget, refilled to now, under the table's lock.
    fn with_budget<T>(&self, key: &Key, effect: impl FnOnce(&mut Budget, u64) -> T) -> Option<T> {
        let (size, refill) = self.budget_rate();
        let mut budgets = self.budgets.lock().ok()?;
        let now = Instant::now();
        let budget = budgets.entry(*key).or_insert(Budget {
            tokens: size as f64,
            at: now,
            waiting_for: 0,
        });
        let gained = now.duration_since(budget.at).as_secs_f64() / refill.as_secs_f64().max(0.001)
            * size as f64;
        budget.tokens = (budget.tokens + gained).min(size as f64);
        budget.at = now;
        Some(effect(budget, size))
    }

    /// How many operations `key`'s change judged now may import: what is
    /// left of its budget.
    fn content_allowance(&self, key: &Key) -> u64 {
        self.with_budget(key, |budget, _| budget.tokens.max(0.0) as u64)
            .unwrap_or(0)
    }

    /// The most operations one change may import from a full budget: a
    /// change larger than this never fits, so it is refused as past the
    /// bounds rather than told to wait for ever.
    fn content_budget_size(&self) -> u64 {
        self.budget_rate().0
    }

    /// Whether `key` has a change waiting for more budget than it has now:
    /// its next header is answered pending without judging anything, so a
    /// change over budget costs one judgement while it waits, not one per
    /// retry.
    fn budget_waiting(&self, key: &Key) -> bool {
        self.with_budget(key, |budget, size| {
            budget.waiting_for > 0 && budget.tokens < budget.waiting_for.min(size) as f64
        })
        .unwrap_or(true)
    }

    /// A change of `key`'s whose frames declare `ops` operations waits for
    /// that much budget (or a full one).
    fn content_over_budget(&self, key: &Key, ops: u64) {
        self.with_budget(key, |budget, _| budget.waiting_for = ops);
    }

    /// Charge `key` for the operations the gate imported for it, whatever
    /// came of them. The budget may go below zero (a change larger than what
    /// was left, admitted from a full budget): later changes then wait until
    /// it is paid back. Nothing refills it but time.
    fn charge_content(&self, key: &Key, ops: u64) {
        self.with_budget(key, |budget, _| budget.tokens -= ops as f64);
    }

    /// `key`'s change that waited for budget was judged and admitted: nothing
    /// of its waits any more.
    fn budget_admitted(&self, key: &Key) {
        self.with_budget(key, |budget, _| budget.waiting_for = 0);
    }

    /// Whether `key`'s next role refusal may still be answered as a wait:
    /// none was yet, or the first was less than [`ROLE_WAIT`] ago.
    fn role_wait_left(&self, key: &Key) -> bool {
        let wait = ROLE_WAIT;
        #[cfg(test)]
        let wait = self.hooks.role_wait.lock().unwrap().unwrap_or(wait);
        self.role_waits
            .lock()
            .is_ok_and(|waits| waits.get(key).is_none_or(|since| since.elapsed() < wait))
    }

    /// `key`'s role refusal was answered as a wait: its window starts now,
    /// unless it already has.
    fn spend_role_wait(&self, key: &Key) {
        if let Ok(mut waits) = self.role_waits.lock() {
            waits.entry(*key).or_insert_with(Instant::now);
        }
    }

    /// A transfer of `key`'s accepted: its next role refusal may wait again.
    fn reset_role_wait(&self, key: &Key) {
        if let Ok(mut waits) = self.role_waits.lock() {
            waits.remove(key);
        }
    }

    /// The budget `key` has now (test only).
    #[cfg(test)]
    pub(in crate::daemon) fn budget_left(&self, key: &Key) -> f64 {
        self.with_budget(key, |budget, _| budget.tokens)
            .unwrap_or(0.0)
    }

    /// Whether `key` may have a whole snapshot judged now (at most once a
    /// minute per pair), recording it if so.
    fn snapshot_due(&self, key: &Key) -> bool {
        let Ok(mut snapshots) = self.snapshots.lock() else {
            return false;
        };
        let now = Instant::now();
        if snapshots
            .get(key)
            .is_some_and(|at| now.duration_since(*at) < SNAPSHOT_EVERY)
        {
            return false;
        }
        snapshots.insert(*key, now);
        #[cfg(test)]
        self.hooks.snapshots_judged.fetch_add(1, Ordering::SeqCst);
        true
    }

    /// Workspaces whose access moved since the last call.
    pub(in crate::daemon) fn take_reauthorize(&self) -> Vec<WorkspaceId> {
        self.reauthorize
            .lock()
            .map(|mut pending| std::mem::take(&mut *pending))
            .unwrap_or_default()
    }

    /// Record (or clear) that `document` is not syncing with `key`'s peer.
    fn content_status(
        &self,
        key: &Key,
        document: koru_store_core::DocumentId,
        why: Option<&'static str>,
    ) {
        if let Ok(mut status) = self.content_status.lock() {
            match why {
                Some(why) => {
                    status.insert((*key, document), why);
                }
                None => {
                    status.remove(&(*key, document));
                }
            }
        }
    }

    /// Why `document` is not syncing with `key`'s peer, if it is not: what
    /// a status screen reads per document and peer.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(in crate::daemon) fn not_syncing(
        &self,
        key: &Key,
        document: koru_store_core::DocumentId,
    ) -> Option<&'static str> {
        self.content_status
            .lock()
            .ok()
            .and_then(|status| status.get(&(*key, document)).copied())
    }

    /// Every document recorded as not syncing in `workspace`, with the
    /// member and why: what the delivery read lists, read once rather than
    /// asked per document and member. A table that cannot be read answers
    /// none.
    pub(in crate::daemon) fn not_syncing_in(
        &self,
        workspace: WorkspaceId,
    ) -> Vec<(ProfileId, koru_store_core::DocumentId, &'static str)> {
        self.content_status
            .lock()
            .map(|status| {
                status
                    .iter()
                    .filter(|(((at, _), _), _)| *at == workspace)
                    .map(|(((_, member), document), why)| (*member, *document, *why))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// This pair's judgement back-off grown as after `times` refusals.
    #[cfg(test)]
    pub(in crate::daemon) fn refused_for_test(&self, key: &Key, times: usize) {
        for _ in 0..times {
            self.judge_refused(key);
        }
    }

    /// Pairs the strikes table holds.
    #[cfg(test)]
    pub(in crate::daemon) fn strikes_held(&self) -> usize {
        self.strikes.lock().map_or(0, |strikes| strikes.len())
    }

    /// Whether `key` is barred for misbehaving.
    fn barred(&self, key: &Key) -> bool {
        self.strikes.lock().map_or(true, |strikes| {
            strikes
                .get(key)
                .and_then(|strike| strike.barred_until)
                .is_some_and(|until| Instant::now() < until)
        })
    }

    /// A judgement of `key`'s transfer refused: the next waits longer.
    fn judge_refused(&self, key: &Key) {
        if let Ok(mut strikes) = self.strikes.lock() {
            let strike = strikes.entry(*key).or_default();
            strike.delay = grown(strike.delay, JUDGE_BACKOFF);
            strike.judge_after = Some(Instant::now() + strike.delay);
        }
    }

    /// A transfer of `key`'s accepted or already held: no back-off.
    fn judge_accepted(&self, key: &Key) {
        if let Ok(mut strikes) = self.strikes.lock() {
            let now = Instant::now();
            if strikes
                .get(key)
                .is_some_and(|strike| strike.barred_until.is_none_or(|until| until <= now))
            {
                strikes.remove(key);
            } else if let Some(strike) = strikes.get_mut(key) {
                strike.delay = Duration::ZERO;
                strike.judge_after = None;
            }
        }
    }

    /// Whether `key`'s next transfer must wait before it is judged.
    fn judge_waiting(&self, key: &Key) -> bool {
        self.strikes.lock().map_or(true, |strikes| {
            strikes
                .get(key)
                .and_then(|strike| strike.judge_after)
                .is_some_and(|after| Instant::now() < after)
        })
    }

    /// (idle, silence) after Ready.
    fn liveness(&self) -> (Duration, Duration) {
        (
            Duration::from_millis(self.idle_ms.load(Ordering::Relaxed)),
            Duration::from_millis(self.silence_ms.load(Ordering::Relaxed)),
        )
    }

    /// A handshake place with `endpoint` in `direction`, if one is free.
    pub(in crate::daemon) fn handshake(
        self: &Arc<Self>,
        endpoint: [u8; 32],
        direction: Direction,
    ) -> Option<Place> {
        let mut handshakes = self.handshakes.lock().ok()?;
        let incoming = direction == Direction::Incoming;
        if incoming && handshakes.total >= INCOMING_HANDSHAKES {
            return None;
        }
        let per = match direction {
            Direction::Incoming => &mut handshakes.incoming,
            Direction::Outgoing => &mut handshakes.outgoing,
        };
        let count = per.entry(endpoint).or_default();
        if *count >= HANDSHAKES_PER_ENDPOINT {
            return None;
        }
        *count += 1;
        if incoming {
            handshakes.total += 1;
        }
        #[cfg(test)]
        self.hooks
            .most_handshakes
            .fetch_max(handshakes.total, Ordering::SeqCst);
        Some(Place {
            shared: self.clone(),
            endpoint,
            direction,
        })
    }

    fn roster(&self, workspace: WorkspaceId) -> Option<Arc<Roster>> {
        self.rosters.lock().ok()?.get(&workspace).cloned()
    }

    fn roster_workspaces(&self) -> Vec<WorkspaceId> {
        self.rosters
            .lock()
            .map(|rosters| rosters.keys().copied().collect())
            .unwrap_or_default()
    }

    /// The answerer's first check, in memory only: `reference` must be
    /// exactly the pinned member the workspace's roster holds, at
    /// `generation`, in this genesis. Answers this side's own capture.
    fn admissible(
        &self,
        workspace: WorkspaceId,
        genesis: FactId,
        generation: Generation,
        reference: &BindingReference,
    ) -> Result<Own> {
        admit_in(
            self.roster(workspace).ok_or_else(refused)?.as_ref(),
            genesis,
            generation,
            reference,
        )
    }

    /// Hold `ready` for its pair, or close it. Never awaits.
    ///
    /// The rule: the session the lower endpoint opened stays (both sides
    /// apply it alike, so a simultaneous open settles on one); between two
    /// the same side opened, the newer. One exception, for a side that lost
    /// its session without the other noticing: a fresh session the *peer*
    /// opened, which loses that tie-break to the one *this side* opened, is
    /// not closed. It waits [`CANDIDATE_GRACE`] beside the old one, and
    /// replaces it then unless the peer closed it first. The peer closes its
    /// own fresh session exactly when it still holds the old one (by the same
    /// tie-break), so the peer's behaviour is the probe: a live old session
    /// survives, a dead one is replaced within the grace. If the old one ends
    /// first, the candidate replaces it at once.
    pub(in crate::daemon) fn install(
        self: &Arc<Self>,
        ready: Ready,
        state: &Weak<AppState>,
        local: &Arc<LocalAuthority>,
        held: &mut tokio::task::JoinSet<(Key, u64, bool)>,
        promotions: &mut tokio::task::JoinSet<(Key, u64)>,
    ) {
        let key = ready.key();
        let Ok(mut sessions) = self.sessions.lock() else {
            ready.close();
            return;
        };
        let roster = self.roster(key.0);
        if !roster
            .as_ref()
            .is_some_and(|roster| roster.members.contains_key(&key.1))
        {
            // Removed while the handshake ran: nothing would recheck it.
            drop(sessions);
            ready.close();
            return;
        }
        let serial = self.serial.fetch_add(1, Ordering::Relaxed);
        let (stop, stopped) = tokio::sync::oneshot::channel();
        // A session whose cut is older than the newest roster rechecks at once.
        let newer = roster.filter(|roster| !Arc::ptr_eq(&roster.own.identity, &ready.own.identity));
        let (recheck, rechecks) = tokio::sync::watch::channel(None);
        if let Some(roster) = newer {
            recheck.send_replace(Some(Update::Roster(roster)));
        }
        let slot = Slot {
            serial,
            initiator: ready.initiator,
            lifetime: ready.lifetime.clone(),
            stop: Some(stop),
            recheck,
            role: ready.role,
            attachment_capable: false,
            #[cfg(test)]
            connection: ready.transport.connection_id(),
        };
        match sessions.get_mut(&key) {
            None => {
                sessions.insert(
                    key,
                    Entry {
                        main: slot,
                        candidate: None,
                    },
                );
            }
            Some(entry) if replaces(&ready, &entry.main) => {
                std::mem::replace(&mut entry.main, slot).end();
                if let Some(candidate) = entry.candidate.take() {
                    candidate.end();
                }
            }
            Some(entry)
                if ready.initiator == ready.peer_endpoint
                    && entry.main.initiator == ready.local_endpoint =>
            {
                if let Some(previous) = entry.candidate.replace(slot) {
                    previous.end();
                }
                let grace = self.candidate_grace();
                promotions.spawn(async move {
                    tokio::time::sleep(grace).await;
                    (key, serial)
                });
            }
            Some(_) => {
                drop(sessions);
                ready.close();
                return;
            }
        }
        drop(sessions);
        held.spawn(hold(
            ready,
            state.clone(),
            local.clone(),
            self.clone(),
            stopped,
            rechecks,
            serial,
        ));
    }

    fn candidate_grace(&self) -> Duration {
        #[cfg(test)]
        if let Some(grace) = *self.hooks.grace.lock().unwrap() {
            return grace;
        }
        CANDIDATE_GRACE
    }

    /// A candidate's grace is over: if the peer kept it, it replaces the
    /// session in use.
    pub(in crate::daemon) fn promote(&self, key: Key, serial: u64) {
        let Ok(mut sessions) = self.sessions.lock() else {
            return;
        };
        if let Some(entry) = sessions.get_mut(&key)
            && entry
                .candidate
                .as_ref()
                .is_some_and(|candidate| candidate.serial == serial)
            && let Some(candidate) = entry.candidate.take()
        {
            std::mem::replace(&mut entry.main, candidate).end();
        }
    }

    /// A held session ended; forget it unless a newer one replaced it. A
    /// waiting candidate takes over from a session in use that ended.
    pub(in crate::daemon) fn ended(&self, key: Key, serial: u64) {
        let Ok(mut sessions) = self.sessions.lock() else {
            return;
        };
        let Some(entry) = sessions.get_mut(&key) else {
            return;
        };
        if entry.main.serial == serial {
            match entry.candidate.take() {
                Some(candidate) => entry.main = candidate,
                None => {
                    sessions.remove(&key);
                }
            }
        } else if entry
            .candidate
            .as_ref()
            .is_some_and(|candidate| candidate.serial == serial)
        {
            entry.candidate = None;
        }
    }

    fn set_role(&self, key: &Key, serial: u64, role: Role) {
        if let Ok(mut sessions) = self.sessions.lock()
            && let Some(entry) = sessions.get_mut(key)
        {
            for slot in std::iter::once(&mut entry.main).chain(entry.candidate.as_mut()) {
                if slot.serial == serial {
                    slot.role = role;
                }
            }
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
        for (_, entry) in std::mem::take(&mut *sessions) {
            entry.end();
        }
    }

    /// Take a scan's result: replace changed rosters, end every session of a
    /// workspace that is no longer shared here or where this side is no
    /// longer a current member, and hand every other session of a changed
    /// workspace its new roster to recheck at. Answers whether anything
    /// changed. Never awaits; never holds two of these locks at once.
    pub(in crate::daemon) fn apply(&self, scan: &Scan) -> bool {
        if scan.changes.is_empty() {
            return false;
        }
        // What actually changed: a capture never replaces a newer roster,
        // and a removal only removes the roster it was decided against.
        let mut taken = Vec::new();
        if let Ok(mut rosters) = self.rosters.lock() {
            for change in &scan.changes {
                let current = rosters.get(&change.workspace).cloned();
                let same = match (current.as_ref(), &change.seen) {
                    (None, None) => true,
                    (Some(current), Some(seen)) => Arc::ptr_eq(current, seen),
                    _ => false,
                };
                let new = change.roster.as_ref().map(|roster| roster.version());
                let now = current.as_ref().map(|current| current.version());
                if !takes(same, now.as_ref(), new.as_ref()) {
                    continue;
                }
                // Access moved: a member's role, generation or pin, this
                // side's own standing, or the roster gone. A name or the
                // workspace's appearance does not move it.
                let access = |roster: &Roster| {
                    (
                        roster.own.identity.actor.clone(),
                        roster.own.identity.generation,
                        roster.own_role,
                        roster
                            .members
                            .iter()
                            .map(|(profile, member)| {
                                (
                                    *profile,
                                    member.generation,
                                    member.role,
                                    member.reference.id().ok(),
                                )
                            })
                            .collect::<Vec<_>>(),
                    )
                };
                let moved = match (&current, &change.roster) {
                    (Some(current), Some(roster)) => access(current) != access(roster),
                    (Some(_), None) => true,
                    (None, _) => false,
                };
                if moved && let Ok(mut pending) = self.reauthorize.lock() {
                    pending.push(change.workspace);
                }
                match &change.roster {
                    Some(roster) => {
                        rosters.insert(change.workspace, roster.clone());
                    }
                    None => {
                        rosters.remove(&change.workspace);
                    }
                }
                taken.push((
                    change.workspace,
                    change.roster.clone(),
                    change.leaving.clone(),
                ));
            }
        }
        if taken.is_empty() {
            return false;
        }
        // A pair that left the roster (or whose workspace did) leaves the
        // strikes table with it.
        if let Ok(mut strikes) = self.strikes.lock() {
            for (workspace, roster, _) in &taken {
                strikes.retain(|key, _| {
                    key.0 != *workspace
                        || roster
                            .as_ref()
                            .is_some_and(|roster| roster.members.contains_key(&key.1))
                });
            }
        }
        let mut ending = Vec::new();
        if let Ok(mut sessions) = self.sessions.lock() {
            for (workspace, roster, leaving) in &taken {
                match roster {
                    None if leaving.is_some() => {
                        // Each session sends this side's Leave, then ends.
                        for (_, entry) in sessions.iter().filter(|(key, _)| key.0 == *workspace) {
                            let update = Some(Update::Leaving(leaving.clone().expect("guarded")));
                            entry.main.recheck.send_replace(update.clone());
                            if let Some(candidate) = &entry.candidate {
                                candidate.recheck.send_replace(update);
                            }
                        }
                    }
                    None => {
                        let keys: Vec<Key> = sessions
                            .keys()
                            .filter(|key| key.0 == *workspace)
                            .copied()
                            .collect();
                        for key in keys {
                            if let Some(entry) = sessions.remove(&key) {
                                ending.push(entry);
                            }
                        }
                    }
                    Some(roster) => {
                        for (_, entry) in sessions.iter().filter(|(key, _)| key.0 == *workspace) {
                            entry
                                .main
                                .recheck
                                .send_replace(Some(Update::Roster(roster.clone())));
                            if let Some(candidate) = &entry.candidate {
                                candidate
                                    .recheck
                                    .send_replace(Some(Update::Roster(roster.clone())));
                            }
                        }
                    }
                }
            }
        }
        for entry in ending {
            entry.end();
        }
        true
    }

    /// The endpoints of every other current member of every shared
    /// workspace held here, for the channel's known pool: sorted, without
    /// duplicates, and at most the channel's bound.
    pub(in crate::daemon) fn known(&self) -> Vec<koru_device::ReplicationEndpointId> {
        let rosters: Vec<Arc<Roster>> = self
            .rosters
            .lock()
            .map(|rosters| rosters.values().cloned().collect())
            .unwrap_or_default();
        let mut endpoints: Vec<[u8; 32]> = rosters
            .iter()
            .flat_map(|roster| {
                let own = roster.own_endpoint();
                roster
                    .members
                    .values()
                    .map(|member| member.reference.actor().endpoint)
                    .filter(move |endpoint| *endpoint != own)
            })
            .collect();
        endpoints.sort();
        endpoints.dedup();
        endpoints.truncate(MAX_KNOWN_ENDPOINTS);
        endpoints
            .into_iter()
            .map(koru_device::ReplicationEndpointId::from_bytes)
            .collect()
    }

    /// Every member of every roster with no session, and not this device
    /// itself. The runtime's back-off decides when.
    pub(in crate::daemon) fn wanted(&self) -> Vec<Want> {
        let rosters: Vec<(WorkspaceId, Arc<Roster>)> = self
            .rosters
            .lock()
            .map(|rosters| {
                rosters
                    .iter()
                    .map(|(workspace, roster)| (*workspace, roster.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let held: Vec<Key> = self
            .sessions
            .lock()
            .map(|sessions| sessions.keys().copied().collect())
            .unwrap_or_default();
        let mut wanted = Vec::new();
        for (workspace, roster) in rosters {
            let own = roster.own_endpoint();
            for (profile, member) in &roster.members {
                let key = (workspace, *profile);
                let endpoint = member.reference.actor().endpoint;
                if endpoint == own || held.contains(&key) {
                    continue;
                }
                wanted.push(Want {
                    key,
                    address: self.address_of(endpoint),
                    lower: own < endpoint,
                });
            }
        }
        wanted
    }

    pub(in crate::daemon::invitations) fn working_offline(&self, workspace: WorkspaceId) -> bool {
        self.offline
            .lock()
            .map_or(true, |held| held.contains(&workspace))
    }

    pub(in crate::daemon::invitations) fn attachment_holders(
        &self,
        workspace: WorkspaceId,
    ) -> Vec<Initiate> {
        if self.working_offline(workspace) {
            return Vec::new();
        }
        let Some(roster) = self.roster(workspace) else {
            return Vec::new();
        };
        let Ok(sessions) = self.sessions.lock() else {
            return Vec::new();
        };
        sessions
            .iter()
            .filter_map(|((id, peer), entry)| {
                if *id != workspace
                    || !entry.main.attachment_capable
                    || entry.main.lifetime.check().is_err()
                {
                    return None;
                }
                let endpoint = roster.members.get(peer)?.reference.actor().endpoint;
                Some(Initiate {
                    workspace,
                    peer: *peer,
                    address: self.address_of(endpoint),
                })
            })
            .collect()
    }

    fn attach_capable(&self, key: Key, serial: u64) -> bool {
        let Ok(mut sessions) = self.sessions.lock() else {
            return false;
        };
        let Some(entry) = sessions.get_mut(&key) else {
            return false;
        };
        if entry.main.serial != serial || entry.main.attachment_capable {
            return false;
        }
        entry.main.attachment_capable = true;
        true
    }

    /// The route to a member's device: its pinned endpoint id alone, which
    /// the transport owner's address lookup resolves. Tests, whose
    /// endpoints have no lookup, name their routes.
    fn address_of(&self, endpoint: [u8; 32]) -> CollaboratorAddress {
        #[cfg(test)]
        if let Some(address) = TEST_ROUTES.lock().unwrap().get(&endpoint) {
            return address.clone();
        }
        CollaboratorAddress::new(koru_device::ReplicationEndpointId::from_bytes(endpoint))
    }

    /// A workspace may have become shared: the next listing looks at every
    /// file again that it has not looked at since now.
    pub(in crate::daemon) fn hint(&self) {
        if let Ok(mut hinted) = self.hinted.lock() {
            *hinted = Some(Instant::now());
        }
    }

    /// Reading `workspace`'s roster works again.
    fn recovered(&self, workspace: WorkspaceId) {
        if let Ok(mut failing) = self.failing.lock() {
            failing.remove(&workspace);
        }
    }

    /// Reading `workspace`'s roster failed for a reason that may pass:
    /// whether that has gone on for longer than [`ROSTER_GRACE`].
    fn failing_past_grace(&self, workspace: WorkspaceId) -> bool {
        let Ok(mut failing) = self.failing.lock() else {
            return true;
        };
        let since = *failing.entry(workspace).or_insert_with(Instant::now);
        since.elapsed() >= ROSTER_GRACE
    }

    /// Whether `key` is a membership any roster here names: what the
    /// runtime keeps back-offs for.
    pub(in crate::daemon) fn names(&self, key: &Key) -> bool {
        self.roster(key.0)
            .is_some_and(|roster| roster.members.contains_key(&key.1))
    }

    #[cfg(test)]
    pub(in crate::daemon) fn snapshot(&self) -> Vec<Held> {
        self.sessions
            .lock()
            .unwrap()
            .iter()
            .map(|(key, entry)| Held {
                key: *key,
                initiator: entry.main.initiator,
                role: entry.main.role,
                connection: entry.main.connection,
            })
            .collect()
    }

    #[cfg(test)]
    pub(in crate::daemon) fn set_route(endpoint: [u8; 32], address: CollaboratorAddress) {
        TEST_ROUTES.lock().unwrap().insert(endpoint, address);
    }

    #[cfg(test)]
    pub(in crate::daemon) fn set_liveness(&self, idle: Duration, silence: Duration) {
        self.idle_ms
            .store(idle.as_millis() as u64, Ordering::Relaxed);
        self.silence_ms
            .store(silence.as_millis() as u64, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(in crate::daemon) fn has_roster(&self, workspace: WorkspaceId, peer: ProfileId) -> bool {
        self.roster(workspace)
            .is_some_and(|roster| roster.members.contains_key(&peer))
    }

    #[cfg(test)]
    pub(in crate::daemon) fn told_final(&self) -> usize {
        self.hooks.finals.load(Ordering::SeqCst)
    }
}

/// This side's own Leave at the generation `roster` captured, in the
/// workspace's stored unit (read once, after the membership ended).
async fn own_leave(
    state: &Arc<AppState>,
    roster: &Arc<Roster>,
    workspace: WorkspaceId,
) -> Option<Arc<Leaving>> {
    let state = state.clone();
    let actor = roster.own.identity.actor.clone();
    let generation = roster.own.identity.generation;
    tokio::task::spawn_blocking(move || {
        let authority = state.collaboration_authority()?;
        let (_, governance) = state
            .store
            .lock()
            .ok()?
            .read_shared_governance_unit(workspace, authority.as_ref())
            .ok()?;
        let loss = exchange::loss(
            &governance,
            TerminalMode::SenderLeaves,
            &actor,
            actor.profile,
            generation,
        )
        .ok()??;
        Some(Arc::new(Leaving { governance, loss }))
    })
    .await
    .ok()?
}

/// Whether a failure to read a workspace's roster says this side is no
/// longer a current member there (or the workspace is gone), rather than
/// something that may pass, such as a storage error or a cut moving.
fn definitive(error: &Error) -> bool {
    matches!(error.code(), Code::Forbidden | Code::WorkspaceNotFound) || error.standing().is_some()
}

/// Look again at every shared workspace: list them when `list` (else take
/// `known`), read each one's stored governance position (one Store turn per
/// workspace, no projection unless the position moved since the last local
/// admission), and capture again where it differs from the roster.
///
/// Listing never opens a workspace's file inside a Store turn: one turn
/// lists the catalog, asks the Store about the workspaces it holds open and
/// names the files of the others; each of those is looked at after it,
/// outside the Store, and the answer kept for [`SHARED_FLAG_AGE`]. The
/// per-workspace position turns that follow leave [`TURN_GAP`] between them.
///
/// A roster whose workspace starts failing for a reason that may pass is
/// kept for [`ROSTER_GRACE`]; one whose failure is definitive goes now.
pub(in crate::daemon) async fn scan(
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    shared: Arc<Shared>,
    known: Vec<WorkspaceId>,
    list: bool,
) -> Scan {
    if join::require_internal_foreign_governance().is_err() {
        return Scan::default();
    }
    let read_state = state.clone();
    let rostered: HashMap<WorkspaceId, Arc<Roster>> = shared
        .rosters
        .lock()
        .map(|rosters| rosters.clone())
        .unwrap_or_default();
    let flags: HashMap<WorkspaceId, (bool, Instant)> = shared
        .shared_flags
        .lock()
        .map(|flags| flags.clone())
        .unwrap_or_default();
    let hinted = shared.hinted.lock().ok().and_then(|hinted| *hinted);
    let live_before = local.is_live();
    let look_shared = shared.clone();
    let looked = tokio::task::spawn_blocking(move || {
        #[cfg(not(test))]
        let _ = &look_shared;
        let turn = |started: std::time::Instant, _what: &'static str| {
            let _ = started;
            #[cfg(test)]
            {
                let took = started.elapsed();
                if _what == "file" {
                    look_shared.hooks.file_turns.fetch_add(1, Ordering::SeqCst);
                }
                let mut longest = look_shared.hooks.longest_turn.lock().unwrap();
                if took > *longest {
                    *longest = took;
                    *look_shared.hooks.longest_turn_kind.lock().unwrap() = _what;
                }
            }
        };
        let mut looked_at = Vec::new();
        let workspaces = if list {
            // One turn lists the catalog, answers from the Store's own open
            // state or the cache, and names the files still to look at; the
            // looks themselves run after it, outside the Store.
            enum Answer {
                Known(bool, bool),
                Look(Result<koru_store_core::service::PreparedAuthorityLook>),
            }
            let now = Instant::now();
            let catalog: Vec<(WorkspaceId, Answer)> = {
                let store = read_state.store.lock().map_err(|_| refused())?;
                let started = std::time::Instant::now();
                let catalog = store
                    .workspaces()?
                    .into_iter()
                    .map(|workspace| {
                        let id = workspace.id;
                        // (answer, whether it is a fresh look, which renews
                        // the cache)
                        let answer = match store.shared_if_open(id) {
                            Some(is_shared) => Answer::Known(is_shared, true),
                            None => match flags.get(&id) {
                                Some((is_shared, at))
                                    if now.duration_since(*at) < SHARED_FLAG_AGE
                                        && hinted.is_none_or(|hinted| *at >= hinted) =>
                                {
                                    Answer::Known(*is_shared, false)
                                }
                                _ => Answer::Look(store.prepare_shared_authority_look(id)),
                            },
                        };
                        (id, answer)
                    })
                    .collect();
                turn(started, "catalog");
                catalog
            };
            let mut shared_ones = Vec::new();
            for (workspace, answer) in catalog {
                let (is_shared, fresh_look) = match answer {
                    Answer::Known(is_shared, fresh) => (is_shared, fresh),
                    Answer::Look(look) => {
                        let started = std::time::Instant::now();
                        let inspected = look.and_then(|look| look());
                        turn(started, "file");
                        match inspected {
                            Ok(is_shared) => (is_shared, true),
                            // A failed look keeps what was known.
                            Err(_) => (
                                flags
                                    .get(&workspace)
                                    .map(|(is_shared, _)| *is_shared)
                                    .unwrap_or_else(|| rostered.contains_key(&workspace)),
                                false,
                            ),
                        }
                    }
                };
                looked_at.push((workspace, is_shared, fresh_look));
                if is_shared {
                    shared_ones.push(workspace);
                }
            }
            shared_ones
        } else {
            known
        };
        let mut versions = Vec::with_capacity(workspaces.len());
        for (index, workspace) in workspaces.iter().enumerate() {
            if index > 0 {
                // The standard mutex does not hand the lock to a waiter (on
                // Windows a thread that releases and retakes it at once keeps
                // it): leave a moment between turns so anyone waiting gets in.
                std::thread::sleep(TURN_GAP);
            }
            let mut store = read_state.store.lock().map_err(|_| refused())?;
            let started = std::time::Instant::now();
            let version = store.collaborator_version(*workspace);
            // The roster's capture must still publish: its original local
            // read basis refreshed over unrelated catalog writes.
            let fresh = rostered.get(workspace).is_some_and(|roster| {
                store
                    .refresh_collaborator_identity(&roster.own.identity)
                    .is_ok()
            });
            drop(store);
            turn(started, "position");
            versions.push((*workspace, version, fresh));
        }
        Ok::<_, Error>((workspaces, versions, looked_at))
    })
    .await;
    let Ok(Ok((workspaces, versions, looked_at))) = looked else {
        return Scan::default();
    };
    if list && let Ok(mut flags) = shared.shared_flags.lock() {
        let now = Instant::now();
        let listed: Vec<WorkspaceId> = looked_at
            .iter()
            .map(|(workspace, _, _)| *workspace)
            .collect();
        flags.retain(|workspace, _| listed.contains(workspace));
        // Every answer looked at again now is kept from now; one taken from
        // the cache keeps its time.
        for (workspace, is_shared, fresh_look) in looked_at {
            if fresh_look {
                flags.insert(workspace, (is_shared, now));
            }
        }
    }
    let mut changes = Vec::new();
    for (workspace, version, fresh) in versions {
        let current = shared.roster(workspace);
        let failure = match version {
            Err(error) => Some(error),
            Ok(version) => {
                if fresh
                    && current
                        .as_ref()
                        .is_some_and(|roster| roster.version() == version)
                {
                    shared.recovered(workspace);
                    continue;
                }
                match capture(&state, &local, &shared, workspace).await {
                    Ok(roster) => {
                        shared.recovered(workspace);
                        changes.push(Change {
                            workspace,
                            seen: current.clone(),
                            roster: Some(Arc::new(roster)),
                            leaving: None,
                        });
                        continue;
                    }
                    Err(error) => Some(error),
                }
            }
        };
        let live = live_before && local.is_live();
        if let Some(error) = failure
            && let Some(roster) = &current
            && ((live && definitive(&error)) || shared.failing_past_grace(workspace))
        {
            // No longer a member: if by this side's own Leave, its sessions
            // send it before they end.
            let leaving = if live && error.standing().is_some() {
                own_leave(&state, roster, workspace).await
            } else {
                None
            };
            changes.push(Change {
                workspace,
                seen: current.clone(),
                roster: None,
                leaving,
            });
        }
    }
    if list {
        for workspace in shared.roster_workspaces() {
            if !workspaces.contains(&workspace) {
                changes.push(Change {
                    workspace,
                    seen: shared.roster(workspace),
                    roster: None,
                    leaving: None,
                });
            }
        }
    }
    Scan {
        listed: list.then_some(workspaces),
        changes,
    }
}

/// How a held session ended.
enum End {
    /// The owner let go, or the runtime stops.
    Stopped,
    /// The peer ended or reset it.
    Gone,
    /// Nothing complete and valid arrived within the silence deadline.
    Silent,
    /// The peer sent something an honest device never sends after Ready (or
    /// the build gate is closed): it is refused a Begin, and not dialed, for
    /// the longest back-off.
    Refused,
    /// A fence refused: this side or the session is no longer current.
    Fenced,
    /// Captured again at a new cut, the peer is no longer the member this
    /// session proved: tell it, under this side's capture at that cut.
    Removed(Own),
    /// The peer told this side the membership is over.
    Final,
    /// A terminal transfer was accepted and acknowledged.
    Terminal,
    /// This side left: send the Leave, then end.
    Leaving(Arc<Leaving>),
}

impl End {
    /// The code's own word for why, for the log line a session's end writes.
    fn keyword(&self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Gone => "peer_ended",
            Self::Silent => "silent",
            Self::Refused => "refused",
            Self::Fenced => "fenced",
            Self::Removed(_) => "peer_removed",
            Self::Final => "told_over",
            Self::Terminal => "terminal",
            Self::Leaving(_) => "leaving",
        }
    }
}

/// Whether a log line of `kind` may be written now: once a minute per kind,
/// so a dial that fails every few seconds for an hour says so sixty times,
/// not a thousand.
pub(in crate::daemon) fn once_a_minute(kind: &'static str) -> bool {
    static LAST: std::sync::Mutex<Option<std::collections::HashMap<&'static str, Instant>>> =
        std::sync::Mutex::new(None);
    let Ok(mut last) = LAST.lock() else {
        return false;
    };
    let last = last.get_or_insert_with(Default::default);
    let now = Instant::now();
    if last
        .get(kind)
        .is_some_and(|at| now.duration_since(*at) < Duration::from_secs(60))
    {
        return false;
    }
    last.insert(kind, now);
    true
}

/// What a recheck at a new cut found.
enum Recheck {
    /// The same member, at the same generation and pin; its read at the new
    /// cut, and this side's capture there.
    Keep(Arc<CollaboratorRead>, Own),
    /// No longer that member: removed, its generation or its pin changed.
    Removed(Own),
    /// The cut moved again under the recheck: the next roster decides.
    Stale,
    /// A fence refused for another reason.
    Lost,
}

/// Capture again at `roster`'s cut and recheck the peer there, on the same
/// session: the same Profile, generation and pin the proofs covered.
async fn recheck(
    state: Weak<AppState>,
    roster: Arc<Roster>,
    peer: Actor,
    generation: Generation,
    authority: Arc<PeerAuthority>,
) -> Recheck {
    let Some(state) = state.upgrade() else {
        return Recheck::Lost;
    };
    let same = roster.members.get(&peer.profile).is_some_and(|member| {
        member.generation == generation && actor_of(&member.reference).is_ok_and(|a| a == peer)
    });
    if !same {
        return Recheck::Removed(roster.own.clone());
    }
    match prepare_read(&state, &roster.own.identity, &peer, generation, &authority).await {
        Ok(read) => Recheck::Keep(read, roster.own.clone()),
        Err(error) if error.code() == Code::IdempotencyConflict => Recheck::Stale,
        Err(_) => Recheck::Lost,
    }
}

/// Live-session Store turns holding the state right now, on this process.
static TURNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The Store's state for one blocking turn of the live session, taken from
/// its weak reference when the turn runs and counted while held, so that
/// stopping waits for the turns in flight ([`turns_ended`]) instead of
/// leaving one to keep the state a moment past the stop. A turn that starts
/// once the state is gone gets nothing.
pub(super) struct Turn(Arc<AppState>);

impl Turn {
    pub(super) fn take(state: &Weak<AppState>) -> Option<Self> {
        // Counted before the upgrade, so a stop that sees no turn knows none
        // is about to take the state.
        TURNS.fetch_add(1, Ordering::SeqCst);
        match state.upgrade() {
            Some(state) => Some(Self(state)),
            None => {
                TURNS.fetch_sub(1, Ordering::SeqCst);
                None
            }
        }
    }
}

impl std::ops::Deref for Turn {
    type Target = AppState;
    fn deref(&self) -> &AppState {
        &self.0
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        TURNS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Wait, for at most `wait`, until no live-session Store turn holds the
/// state. A stopping runtime calls this after every session has ended: a
/// turn already running (one short Store turn, milliseconds) finishes before
/// the stop is done. Process-wide: with two Stores in one process (tests),
/// one may wait a moment for the other's turns.
pub(in crate::daemon) async fn turns_ended(wait: Duration) {
    let until = Instant::now() + wait;
    while TURNS.load(Ordering::SeqCst) > 0 && Instant::now() < until {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

/// Whether a Have's fact ids are well formed: nonzero, strictly increasing.
/// The codec takes any order; liveness and the exchange do not.
fn well_formed_have(facts: &[FactId]) -> bool {
    facts.iter().all(|fact| fact.0 != [0; 32]) && facts.windows(2).all(|pair| pair[0] < pair[1])
}

/// A frame a held session takes after Ready: a well-formed Have, a
/// governance header or chunk, an answer to a transfer, or a session-level
/// Unavailable. `None` for anything else (a handshake frame, bytes that do
/// not decode exactly, trailing bytes included, a Have whose ids are not
/// nonzero and strictly increasing): the session ends.
fn after_ready(bytes: &[u8]) -> Option<Frame> {
    match Frame::decode(bytes).ok()? {
        Frame::GovernanceHave { ref facts, .. } if !well_formed_have(facts) => None,
        frame @ (Frame::GovernanceHave { .. }
        | Frame::GovernanceHeader { .. }
        | Frame::ResourceHave { .. }
        | Frame::ResourceHeader { .. }
        | Frame::Chunk { .. }
        | Frame::Accepted { .. }
        | Frame::Unavailable { .. }) => Some(frame),
        _ => None,
    }
}

/// Finish this side and wait, bounded, for the other side's end, so the
/// last frame is not overtaken by a reset; then let go.
async fn linger(transport: &mut CollaboratorSession, lifetime: &authority::Lifetime) {
    transport.finish();
    let ended = tokio::time::timeout(NOTICE_WAIT, async {
        loop {
            match transport.recv_frame().await {
                Ok(Some(_)) => {}
                Ok(None) => return true,
                Err(_) => return false,
            }
        }
    })
    .await;
    if matches!(ended, Ok(true)) {
        lifetime.close();
    } else {
        lifetime.cancel();
        transport.cancel();
    }
}

/// What a judged incoming transfer came to, for the session to answer.
enum Judged {
    /// Already held: acknowledge.
    Held(TransferId, AcceptedKind),
    /// Not accepted: say why, no acknowledgement.
    Refused(TransferId, UnavailableReason),
    /// Something an honest device never sends: the session ends.
    Malformed,
    /// Persisted. A normal transfer comes with this side's read and capture
    /// at the new cut, to acknowledge under and carry on with.
    Committed(TransferId, Option<(Arc<CollaboratorRead>, Own)>),
    /// A terminal persisted: this side's membership, or the peer's, ended.
    Ended(TransferId),
    /// An incoming content transfer for a document, judged.
    Content(TransferId, koru_store_core::DocumentId, content::Verdict),
}

/// Judge and persist a complete incoming content transfer, or a change to
/// the shared Manifest (`manifest`), outside every fence and the Store mutex
/// (the update gate runs on its own thread), on this device's one content
/// place, under the same budget and role wait.
///
/// The place is held by the blocking work itself, not by this future: when
/// the session ends and drops the future, a staging already running keeps
/// the place until its thread returns, so content is judged one at a time on
/// this device even across sessions that end (a peer that reconnects cannot
/// stack judgements). The work holds the state only weakly (see
/// [`content::judge`]) and stops before its next phase once `over` is set.
/// The budget is read and charged, and the role wait spent, inside the same
/// place, so two sessions of one pair never spend the same budget twice.
#[allow(clippy::too_many_arguments)]
fn judging_content(
    state: &Weak<AppState>,
    shared: &Arc<Shared>,
    peer: &content::Peer,
    authority: &Arc<content::ContentAuthority>,
    control: &SessionControl,
    over: &Arc<std::sync::atomic::AtomicBool>,
    transfer: TransferId,
    document: koru_store_core::DocumentId,
    cut: GovernanceCut,
    claims_more: bool,
    whole: bool,
    manifest: bool,
    payload: Vec<u8>,
) -> Pending<Judged> {
    let (state, shared, peer, authority, control, over) = (
        state.clone(),
        shared.clone(),
        peer.clone(),
        authority.clone(),
        control.clone(),
        over.clone(),
    );
    Box::pin(async move {
        let refused =
            |reason| Judged::Content(transfer, document, content::Verdict::Refused(reason));
        let Ok(Ok(place)) = tokio::time::timeout(
            VERIFY_WAIT,
            shared.content_verifying.clone().acquire_owned(),
        )
        .await
        else {
            return refused(UnavailableReason::GovernancePending);
        };
        let verdict = tokio::task::spawn_blocking(move || {
            let _place = place;
            let key = (peer.workspace, peer.actor.profile);
            #[cfg(test)]
            let _judging = Judging::start(&shared);
            let peer_ahead = claims_more && shared.role_wait_left(&key);
            // What the gate imported is charged whatever follows: committed,
            // abandoned by a session that ended, lost its compare-and-swap,
            // refused for a bound. Over budget, nothing was imported.
            let mut staged = 0;
            // A whole document is judged at most once a minute per pair and
            // within the Join's whole-document bounds; one larger than the
            // budget is admitted from a full budget (and owed), or a long
            // document could never be received whole. Edits never are.
            let allowance = match shared.content_allowance(&key) {
                full if whole && full >= shared.content_budget_size() => u64::MAX,
                left => left,
            };
            let judge = if manifest {
                super::manifest::judge
            } else {
                content::judge
            };
            let verdict = judge(
                &state,
                &peer,
                authority.as_ref(),
                &control,
                &over,
                document,
                cut,
                peer_ahead,
                allowance,
                &mut staged,
                &payload,
            );
            shared.charge_content(&key, staged);
            // Larger than a whole budget: it would wait for ever. Refused as a
            // change past the bounds, and recorded as not syncing.
            let verdict = match verdict {
                content::Verdict::OverBudget(ops)
                    if !whole && ops > shared.content_budget_size() =>
                {
                    content::Verdict::RefusedBound
                }
                verdict => verdict,
            };
            match &verdict {
                content::Verdict::Committed(..)
                | content::Verdict::ManifestCommitted(..)
                | content::Verdict::Held(_) => {
                    shared.reset_role_wait(&key);
                    shared.budget_admitted(&key);
                }
                content::Verdict::OverBudget(ops) => shared.content_over_budget(&key, *ops),
                content::Verdict::PendingForRole => shared.spend_role_wait(&key),
                _ => {}
            }
            verdict
        })
        .await
        .unwrap_or(content::Verdict::Refused(UnavailableReason::PayloadRefused));
        Judged::Content(transfer, document, verdict)
    })
}

/// Counts a content judgement's blocking work while it runs (test only).
#[cfg(test)]
struct Judging(Arc<Shared>);

#[cfg(test)]
impl Judging {
    fn start(shared: &Arc<Shared>) -> Self {
        shared
            .hooks
            .content_judgements
            .fetch_add(1, Ordering::SeqCst);
        shared.hooks.content_judging.fetch_add(1, Ordering::SeqCst);
        Self(shared.clone())
    }
}

#[cfg(test)]
impl Drop for Judging {
    fn drop(&mut self) {
        self.0.hooks.content_judging.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How long a transfer waits for this device's one verification place.
const VERIFY_WAIT: Duration = Duration::from_secs(10);

/// How long one outgoing transfer may take to publish, frame by frame.
const SEND_WAIT: Duration = Duration::from_secs(60);

/// Small control frames waiting to go out at once. An honest peer has one
/// transfer outstanding, so beyond this the oldest answers are for
/// transfers it already gave up on, and are let go.
const OUTBOX: usize = 8;

/// One incoming transfer being assembled: membership facts, or edits to a
/// document both sides hold, or a change to the shared Manifest
/// (`manifest`, assembled and judged as content is). One at a time per
/// session, any kind.
enum Incoming {
    Governance(exchange::Inbound),
    Content {
        id: TransferId,
        document: koru_store_core::DocumentId,
        cut: GovernanceCut,
        assembly: super::transfer::Transfer,
        manifest: bool,
    },
}

impl Incoming {
    fn id(&self) -> TransferId {
        match self {
            Self::Governance(inbound) => inbound.id,
            Self::Content { id, .. } => *id,
        }
    }
    fn push(&mut self, frame: Frame) -> Result<Option<Vec<u8>>> {
        match self {
            Self::Governance(inbound) => inbound.assembly.push(frame),
            Self::Content { assembly, .. } => assembly.push(frame),
        }
    }
}

/// Transfers whose chunks are passed over: answered at their header (busy,
/// or the judgement back-off), given up at their deadline, or replaced by a
/// newer header. Each keeps the bytes its header still allows. An honest
/// device's chunks follow their own header on the ordered stream, so the
/// newest few are plenty.
#[derive(Default)]
struct Skipping(std::collections::VecDeque<(TransferId, usize)>);

/// How many passed-over transfers a session remembers.
const SKIPPED: usize = 4;

/// Answers to content headers that are not assembled (unsupported kind,
/// unknown document, a busy receiver), per session: at most this many in
/// the window; the rest are passed over unanswered, the sender's own answer
/// wait then gives the transfer up.
const CONTENT_ANSWERS: usize = 8;
const CONTENT_ANSWER_WINDOW: Duration = Duration::from_secs(10);

/// Each pair's content budget, per workspace and delivering peer: the
/// operations its changes make this device import, refilling evenly over
/// [`CONTENT_BUDGET_REFILL`]. Operations are what the receiver actually
/// imports, every container and every delete counted (never a net length, a
/// most per container, or what was committed): decided from the frames'
/// headers before anything is imported, and charged for every staging
/// whatever follows (committed, abandoned by a session that ended, a lost
/// compare-and-swap, refused for a bound).
///
/// The number: an honest 1 MB paste is about a million operations (a
/// thousand paragraphs of a kilobyte, about 1.03 million), so 1,100,000 a
/// minute lets one through at once. What a minute of it costs a receiver
/// depends on the shape: as many paragraphs, a fraction of a second of
/// judging and about 40 ms of its Store lock; as one paragraph, the worst
/// shape, 16 s of judging on the gate thread and 6.2 s of the lock
/// (measured at 1,090,000 operations). The cost grows faster than the size,
/// which is why no change larger than the budget is admitted: one paragraph
/// near the change bound of 2,000,000 took 41 s and held the lock 26 s.
///
/// Over what is left, a transfer waits: it is answered pending, never
/// refused and never malformed, it costs no back-off and does not count
/// toward the flood limit, and it lands within a minute. A change larger
/// than the whole budget never fits: it is refused as past the bounds and
/// recorded as not syncing, as a change past the change bound is. An
/// acceptance never refills the budget and a reconnect does not reset it.
const CONTENT_BUDGET: u64 = 1_100_000;
const CONTENT_BUDGET_REFILL: Duration = Duration::from_secs(60);

/// How long, from a pair's first, its role refusals are answered as a wait
/// while its Have names facts this side lacks. Under Q49 a fact reaches this
/// device only from its own author: a member promoted by the Owner is known
/// to be a writer here only once the Owner's own session delivers the
/// promotion, which can come seconds after the member's first edit. Each
/// wait costs the sender a refusal's back-off (1 s, doubling), so a peer
/// that may not write gets a handful of cheap judgements (each refused at
/// the prepare, one short Store turn) in this time, then refusals; and the
/// headers inside each back-off are refused, not told to wait. An
/// acceptance of the pair's opens a new window; a reconnect does not.
const ROLE_WAIT: Duration = Duration::from_secs(30);

/// One pair's content judgement back-off: its last step, until when it
/// runs, and whether it followed a role refusal (headers inside it are then
/// refused the same way, not told to wait: an honest sender never sends
/// inside it, its own back-off grown by the same answer being at least as
/// long).
struct ContentStrike {
    delay: Duration,
    until: Instant,
    role: bool,
}

/// One pair's content budget, in operations: what is left (below zero while
/// more was imported than its headers declared is paid back), when that was
/// worked out, and how much a change over budget waits for (zero when none
/// waits).
struct Budget {
    tokens: f64,
    at: Instant,
    waiting_for: u64,
}

/// A whole-snapshot frame costs the Join's full gate: judged at most once
/// in this long per pair, across reconnects; others wait. A sender's
/// whole-document retry after a refusal is so limited too, so a reconnect
/// does not earn a new one.
const SNAPSHOT_EVERY: Duration = Duration::from_secs(60);

/// Why a document is not syncing with a peer, as a status screen reads it.
pub(in crate::daemon) const NOT_SENDING: &str =
    "this device stopped sending this document: the peer refused it, even as a whole document";
pub(in crate::daemon) const NOT_RECEIVING: &str =
    "this device refused an edit to this document: a change past its bounds";
/// Why the workspace's document list (its shared Manifest) is not syncing
/// with a peer, recorded under the Manifest's own id (the id
/// `Store::collaborator_manifest_resource` answers) in the same record
/// `Shared::not_syncing` reads per peer and document. A refused Manifest
/// change is carried again by every later change from that side (changes are
/// causal), so until the session changes nothing more of the list crosses in
/// that direction: what the delivery-state screen shows as "the document list
/// is not syncing". Cleared when a Manifest change is next accepted or held.
pub(in crate::daemon) const LIST_NOT_SENDING: &str =
    "this device stopped sending changes to the document list: the peer refused one";
pub(in crate::daemon) const LIST_NOT_RECEIVING: &str = "this device refused a change to the document list: later changes from this peer carry it and are refused too";

/// Headers that replace an incomplete assembly, with no completed transfer
/// between them, before the session ends as misbehaving. An honest sender
/// replaces only when its own cut moved mid-send, then waits at least its
/// one-second back-off; each replacement also grows this pair's judgement
/// back-off, so the next headers are answered pending.
const MAX_REPLACED: usize = 3;

/// Headers that never complete (replacing, or answered pending at the
/// header), with no completed transfer between them, before the session ends
/// as misbehaving. An honest sender's back-off (1 s doubling) meets the
/// receiver's judgement back-off (at most 30 s) after at most six pending
/// answers, and its next transfer completes.
const MAX_UNPRODUCTIVE: usize = 8;

impl Skipping {
    fn add(&mut self, id: TransferId, left: usize) {
        self.forget(id);
        if self.0.len() == SKIPPED {
            self.0.pop_front();
        }
        self.0.push_back((id, left));
    }

    /// A transfer that is being assembled again is no longer passed over.
    fn forget(&mut self, id: TransferId) {
        self.0.retain(|(skipped, _)| *skipped != id);
    }

    /// Whether a chunk of `len` bytes for `id` is passed over, within what
    /// its header allowed.
    fn pass(&mut self, id: TransferId, len: usize) -> bool {
        match self.0.iter_mut().find(|(skipped, _)| *skipped == id) {
            Some((_, left)) if len <= *left => {
                *left -= len;
                true
            }
            _ => false,
        }
    }
}

/// How long an outgoing transfer waits for its answer once its last frame
/// went out. The receiver's wait for its one verification place
/// ([`VERIFY_WAIT`]), the judgement and the answer's publication fit well
/// inside it. Past it the transfer is given up, as if refused.
const ANSWER_WAIT: Duration = Duration::from_secs(30);

/// The send back-off, per session and kind (membership's and content's are
/// kept apart, so content's answers never delay a membership transfer): after
/// a `GovernancePending`, a refusal, a lost answer or a transfer that did not
/// go out, the next transfer of that kind waits the first step, then twice
/// the last, up to the most. Only an `Accepted` resets it; a new cut from the
/// peer does not.
const SEND_BACKOFF: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(30));

/// The receiver's back-off, per pair and across sessions: after a judgement
/// that refused (a role, the reserve, a name budget, no witness, a missing
/// ancestor, an assembly past its deadline), this pair's next transfer is
/// judged only after the first step, then twice the last, up to the most;
/// until then its header is answered `GovernancePending` and nothing is
/// assembled. An accepted (or already held) transfer resets it.
const JUDGE_BACKOFF: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(30));

/// How long a member whose session sent something an honest device never
/// sends (a frame that does not decode, a malformed header, payload or
/// assembly, a structural, pin or signature failure) is refused a Begin by
/// this side. The runtime waits the longest back-off (also 60 s) before
/// dialing it again, so the pair is apart that long both ways.
const MISBEHAVED_WAIT: Duration = Duration::from_secs(60);

/// How long a reply the fences refused for a reason that passes (the cut
/// moved, the local authority between control sessions) waits before it is
/// tried again, unless the read is replaced sooner. It is never dropped.
const REPLY_RETRY: Duration = Duration::from_secs(1);

/// The next step of a back-off of `(first, most)` after `current`.
fn grown(current: Duration, (first, most): (Duration, Duration)) -> Duration {
    if current.is_zero() {
        first
    } else {
        (current * 2).min(most)
    }
}

/// A pair's standing with this side's receiver: its judgement back-off and
/// whether it is barred for misbehaving.
#[derive(Default)]
struct Strike {
    delay: Duration,
    judge_after: Option<Instant>,
    barred_until: Option<Instant>,
}

/// Judge a complete incoming transfer outside every fence and the Store
/// mutex, then persist it in one fenced turn with a compare-and-swap on the
/// stored position. One verification at a time on this device.
#[allow(clippy::too_many_arguments)]
fn judging(
    state: &Weak<AppState>,
    local: &Arc<LocalAuthority>,
    shared: &Arc<Shared>,
    read: &Arc<CollaboratorRead>,
    authority: &Arc<PeerAuthority>,
    inbound: exchange::Inbound,
    payload: Vec<u8>,
    parties: exchange::Parties,
    workspace: WorkspaceId,
) -> Pending<Judged> {
    let (state, local, shared, read, authority) = (
        state.clone(),
        local.clone(),
        shared.clone(),
        read.clone(),
        authority.clone(),
    );
    Box::pin(async move {
        let key = (workspace, parties.peer.profile);
        let transfer = inbound.id;
        let kind = exchange::accepted_kind(&inbound.terminal);
        let terminal = inbound.terminal.is_some();
        // The state is taken only for each step that needs it, never across
        // the wait for the device's place or the judgement.
        let Ok(Ok(_place)) =
            tokio::time::timeout(VERIFY_WAIT, shared.verifying.clone().acquire_owned()).await
        else {
            return Judged::Refused(transfer, UnavailableReason::GovernancePending);
        };
        let Some(model) = state
            .upgrade()
            .and_then(|state| state.collaboration_authority())
        else {
            return Judged::Refused(transfer, UnavailableReason::Unsupported);
        };
        let judged_read = read.clone();
        let peer = parties.peer.clone();
        let generation = parties.peer_generation;
        let verdict = tokio::task::spawn_blocking(move || {
            exchange::judge(&judged_read, &payload, &inbound, &parties, model.as_ref())
        })
        .await;
        let candidate = match verdict {
            Ok(exchange::Verdict::Held) => {
                shared.judge_accepted(&key);
                return Judged::Held(transfer, kind);
            }
            Ok(exchange::Verdict::Refused(reason)) => {
                #[cfg(test)]
                shared
                    .hooks
                    .transfers_refused
                    .fetch_add(1, Ordering::SeqCst);
                shared.judge_refused(&key);
                return Judged::Refused(transfer, reason);
            }
            Ok(exchange::Verdict::Malformed) => {
                #[cfg(test)]
                shared
                    .hooks
                    .transfers_refused
                    .fetch_add(1, Ordering::SeqCst);
                return Judged::Malformed;
            }
            Ok(exchange::Verdict::Candidate(candidate)) => candidate,
            Err(_) => return Judged::Refused(transfer, UnavailableReason::PayloadRefused),
        };
        // Test only: a terminal's commit losing its compare-and-swap.
        #[cfg(test)]
        if terminal && shared.hooks.terminal_conflicts.load(Ordering::SeqCst) > 0 {
            shared
                .hooks
                .terminal_conflicts
                .fetch_sub(1, Ordering::SeqCst);
            return Judged::Refused(transfer, UnavailableReason::GovernancePending);
        }
        // The commit job takes the state only when it runs, and not at all
        // once the session is over: a job left behind by a session that
        // ended keeps nothing alive.
        let commit_state = state.clone();
        let commit_read = read.clone();
        let commit_authority = authority.clone();
        let commit_peer = peer.clone();
        let committed = tokio::task::spawn_blocking(move || {
            commit_authority.check_current(workspace, &commit_peer)?;
            Turn::take(&commit_state)
                .ok_or_else(refused)?
                .store
                .lock()
                .map_err(|_| refused())?
                .commit_collaborator_governance(
                    &commit_read,
                    &candidate,
                    commit_authority.as_ref(),
                    Timestamp::now(),
                )
        })
        .await
        .map_err(|_| refused())
        .and_then(|committed| committed);
        match committed {
            Ok(()) => {}
            Err(error) if error.code() == Code::IdempotencyConflict => {
                return Judged::Refused(transfer, UnavailableReason::GovernancePending);
            }
            Err(_) => return Judged::Refused(transfer, UnavailableReason::PayloadRefused),
        }
        #[cfg(test)]
        shared
            .hooks
            .transfers_accepted
            .fetch_add(1, Ordering::SeqCst);
        shared.judge_accepted(&key);
        // Everything that follows the cut follows now: the catalog's watchers
        // (the appearance was reconciled with the commit), the roster (and
        // with it every session's recheck and role), then the known
        // endpoints.
        if let Some(state) = state.upgrade() {
            state.notify_catalog_change();
        }
        shared.wake.notify_one();
        if terminal {
            return Judged::Ended(transfer);
        }
        let Some(state) = state.upgrade() else {
            return Judged::Committed(transfer, None);
        };
        let fresh = match current_roster(&state, &local, &shared, workspace).await {
            Ok(roster) => prepare_read(&state, &roster.own.identity, &peer, generation, &authority)
                .await
                .ok()
                .map(|read| (read, roster.own.clone())),
            Err(_) => None,
        };
        Judged::Committed(transfer, fresh)
    })
}

/// A frame where this side has no read at the current cut (its own
/// membership just ended, by its Leave or by a removal it accepted): only
/// the session's lifetime and transport and the local authority's verdict on
/// this side's own Actor (its binding), nothing about membership. The
/// terminal exception of the approved shape, and nothing else uses it.
async fn publish_control(
    local: &Arc<LocalAuthority>,
    workspace: WorkspaceId,
    own: &Actor,
    sender: &CollaboratorSender,
    control: &SessionControl,
    lifetime: &Arc<authority::Lifetime>,
    frame: &[u8],
) -> Result<()> {
    let reserved = sender.reserve_frame(frame).await.map_err(|_| refused())?;
    let mut reserved = Some(reserved);
    lifetime.with_current(&mut || {
        control.check_current().map_err(|_| refused())?;
        local.check_current(workspace, own)?;
        reserved
            .take()
            .ok_or_else(refused)?
            .publish()
            .map_err(|_| refused())
    })
}

/// After a terminal went out, wait for the peer's answer to it, for at most
/// [`TERMINAL_WAIT`] in all. Told to wait (`GovernancePending`: a receiver
/// whose judgement of it could not finish, or one of an earlier build that
/// answers a busy slot so), it sends the terminal again a moment later
/// (`publish`, the same frames) and keeps waiting: only an acceptance, a real
/// refusal, the session's end or the wait running out ends it.
async fn answered(
    transport: &mut CollaboratorSession,
    transfer: TransferId,
    frames: &[Vec<u8>],
    publisher: &TerminalPublisher<'_>,
) -> bool {
    let deadline = Instant::now() + TERMINAL_WAIT;
    loop {
        let answer = tokio::time::timeout_at(deadline, async {
            loop {
                match transport.recv_frame().await {
                    Ok(Some(bytes)) => match Frame::decode(&bytes) {
                        Ok(Frame::Accepted { transfer: id, .. }) if id == transfer => {
                            return Some(true);
                        }
                        Ok(Frame::Unavailable {
                            reason: UnavailableReason::GovernancePending,
                            transfer: Some(id),
                        }) if id == transfer => return None,
                        Ok(Frame::Unavailable {
                            transfer: Some(id), ..
                        }) if id == transfer => return Some(false),
                        _ => {}
                    },
                    _ => return Some(false),
                }
            }
        })
        .await;
        match answer {
            Err(_) => return false,
            Ok(Some(final_answer)) => return final_answer,
            Ok(None) => {
                tokio::time::sleep_until(deadline.min(Instant::now() + REPLY_RETRY)).await;
                if Instant::now() >= deadline {
                    return false;
                }
                for frame in frames {
                    if publisher.publish(frame).await.is_err() {
                        return false;
                    }
                }
            }
        }
    }
}

/// How a terminal's frames go out: a removal under this side's fresh
/// capture (the state taken for each frame's turn only), or this side's own
/// Leave under the local authority's verdict on its binding.
enum TerminalPublisher<'a> {
    Identity {
        state: &'a Weak<AppState>,
        identity: &'a Arc<CollaboratorIdentity>,
        sender: &'a CollaboratorSender,
        control: &'a SessionControl,
        lifetime: &'a Arc<authority::Lifetime>,
    },
    Control {
        local: &'a Arc<LocalAuthority>,
        workspace: WorkspaceId,
        own: &'a Actor,
        sender: &'a CollaboratorSender,
        control: &'a SessionControl,
        lifetime: &'a Arc<authority::Lifetime>,
    },
}

impl TerminalPublisher<'_> {
    async fn publish(&self, frame: &[u8]) -> Result<()> {
        match self {
            Self::Identity {
                state,
                identity,
                sender,
                control,
                lifetime,
            } => {
                let state = state.upgrade().ok_or_else(refused)?;
                publish_identity(&state, identity, sender, control, lifetime, frame).await
            }
            Self::Control {
                local,
                workspace,
                own,
                sender,
                control,
                lifetime,
            } => publish_control(local, *workspace, own, sender, control, lifetime, frame).await,
        }
    }
}

/// A held session after Ready.
///
/// - **Liveness.** When this side has sent nothing for the idle time, it
///   sends its cached `GovernanceHave`, through the same fences as any frame
///   (original session, peer and local reader at the current cut). At most
///   one is in flight, bounded by the idle time, so a stalled sender builds
///   no backlog. The session ends when no complete, valid frame arrived for
///   the silence time; partial frames never reach this loop and so never
///   renew it, and the read is never paused. Nothing here walks history,
///   exports or projects: the heartbeat was encoded at the capture. A Have
///   also goes out at once after Ready and after every new cut.
/// - **Membership facts** (`exchange`). A peer Have whose cut differs makes
///   this side send what the peer lacks and can accept from it, once per pair
///   of cuts, and only on the session in use (never on a candidate). An
///   incoming transfer is assembled (one at a time, within governance's
///   bounds), judged outside every fence, persisted under them, and answered:
///   `Accepted` only once persisted or already held, `Unavailable` otherwise.
///   The build gate is checked before any frame after Ready is decoded.
/// - **Bounds on what a peer can make this side do.** Sends are spaced by
///   [`SEND_BACKOFF`], which only an `Accepted` resets; an answer not back
///   within [`ANSWER_WAIT`] gives the transfer up. An incoming transfer has
///   one deadline from its header (the silence time), and its chunks renew
///   nothing until it is complete. A refused judgement delays this pair's
///   next one ([`JUDGE_BACKOFF`], across sessions); anything an honest
///   device never sends ends the session and bars the pair
///   ([`MISBEHAVED_WAIT`]). An answer is never dropped: one the fences refuse
///   for a reason that passes waits for the next read.
/// - **Governance.** Each new roster of the workspace is a new cut: this side
///   captured again there; the peer must still be the member the proofs
///   covered (Profile, generation, pin). Then the session reads at the new
///   cut, with the peer's role there; otherwise the peer is sent its removal
///   as a terminal transfer, and the session ends. If this side's own Actor
///   or generation changed, the session ends; if this side left, the peer is
///   sent the Leave as a terminal transfer first.
/// - **`Unavailable(authority changed)` with no transfer**: the session is
///   over; the runtime waits the longest back-off before dialing that member
///   again, and then the roster decides.
#[allow(clippy::too_many_arguments)]
async fn hold(
    ready: Ready,
    state: Weak<AppState>,
    local: Arc<LocalAuthority>,
    shared: Arc<Shared>,
    mut stopped: tokio::sync::oneshot::Receiver<()>,
    mut rechecks: tokio::sync::watch::Receiver<Option<Update>>,
    serial: u64,
) -> (Key, u64, bool) {
    let key = ready.key();
    let Ready {
        workspace,
        peer,
        generation,
        peer_endpoint,
        mut transport,
        lifetime,
        authority,
        read,
        own,
        ..
    } = ready;
    let original = (own.identity.actor.clone(), own.identity.generation);
    // One line per session, and one when it ends (below): with no Internet
    // a live session is the only way two copies reach each other, and its
    // start and end were read from nothing at all. Ids only, no names.
    let began = Instant::now();
    tracing::info!(target: "koru::collaboration", %workspace, serial, "live session with a member began");
    let sender = transport.frame_sender();
    let control = transport.control();
    let (idle, silence) = shared.liveness();
    let mut read = read;
    let mut own = own;
    let mut quiet_until = Instant::now() + silence;
    // The first Have goes out at once: a change made while apart is then
    // exchanged as soon as the session is Ready.
    let mut beat_at = Instant::now();
    let mut beating: Option<Pending<Result<()>>> = None;
    let mut checking: Option<Pending<Recheck>> = None;
    let mut outbox: std::collections::VecDeque<Vec<u8>> = std::collections::VecDeque::new();
    let attachment_capability =
        koru_store_core::DocumentId::from_uuid(uuid::Uuid::from_u128(0x0d01));
    let attachment_pulse = koru_store_core::DocumentId::from_uuid(uuid::Uuid::from_u128(0x0d02));
    let mut attachment_pulses = shared.attachment_jobs.pulses();
    let mut outgoing_pulse = super::super::attachments::Pulse::default();
    let mut incoming_pulse = super::super::attachments::Pulse::default();
    let mut peer_attachment_capable = false;
    if let Ok(statement) = (Frame::ResourceHave {
        document: attachment_capability,
        version: None,
    })
    .encode()
    {
        outbox.push_back(statement);
    }
    let mut replying: Option<Pending<Result<()>>> = None;
    // The reply in flight, kept so a refusal that passes holds it, and when
    // held replies are tried again.
    let mut in_reply: Option<Vec<u8>> = None;
    let mut replies_after: Option<Instant> = None;
    let mut peer_have: Option<(GovernanceCut, BTreeSet<FactId>)> = None;
    let mut attempted: Option<(GovernanceCut, GovernanceCut)> = None;
    let mut sending: Option<Pending<Result<()>>> = None;
    let mut outbound: Option<TransferId> = None;
    let mut outbound_until = Instant::now();
    let mut send_delay = Duration::ZERO;
    let mut send_after = Instant::now();
    // The facts of the transfer in flight, and of the last one the peer
    // accepted until its next new cut shows it holds them: only then is the
    // back-off reset. A peer that accepts and then claims to lack them again
    // grows it instead.
    let mut sent_ids: BTreeSet<FactId> = BTreeSet::new();
    let mut unconfirmed: Option<(GovernanceCut, BTreeSet<FactId>)> = None;
    let mut inbound: Option<Incoming> = None;
    // One deadline per incoming transfer, from its header, and the bytes its
    // header still allows; and the transfers whose chunks are passed over.
    let mut inbound_until = Instant::now();
    let mut inbound_left = 0usize;
    let mut skipping = Skipping::default();
    // Headers since the last completed transfer that replaced an incomplete
    // assembly, and that were answered pending at the header.
    let mut replaced = 0usize;
    let mut unproductive = 0usize;
    // Membership's judging slot, and content's own: a membership transfer is
    // assembled, judged and answered whatever content judgement runs.
    let mut judged: Option<Pending<Judged>> = None;
    let mut content_judged: Option<Pending<Judged>> = None;
    // This session's first terminal ([`TerminalIn`]); whether, complete, it
    // waits for membership's slot; and when it is judged again after its own
    // judgement could not finish (the stored position moved under its commit,
    // or the device's membership place stayed busy).
    let mut terminal_in: Option<TerminalIn> = None;
    let mut terminal_queued = false;
    let mut terminal_again: Option<Instant> = None;
    // Set when this session ends: a content judgement still running for it
    // starts no further phase (see `content::judge`).
    let session_over = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let parties = |own: &Own| exchange::Parties {
        own: own.identity.actor.clone(),
        own_generation: own.identity.generation,
        peer: peer.clone(),
        peer_generation: generation,
    };
    // Edits to documents both sides hold (`content`): who the peer is for the
    // Store's scoped phases, and the two audiences' authority.
    let content_peer = content::Peer {
        workspace,
        genesis: own.identity.genesis,
        actor: peer.clone(),
        generation,
        endpoint: peer_endpoint,
        fence: koru_store_core::scoped_content::AccessFence::default(),
    };
    let content_authority = Arc::new(content::ContentAuthority {
        peer: authority.clone(),
        peer_actor: peer.clone(),
        local: local.clone(),
        local_actor: own.identity.actor.clone(),
    });
    // Woken by every accepted change to a document on this device, and to
    // this workspace's Manifest.
    let mut changes = state
        .upgrade()
        .map(|state| state.subscribe_document_changes());
    let mut manifest_changes = state
        .upgrade()
        .map(|state| state.subscribe_manifest_changes());
    // The content resources this side holds, and the shared Manifest: a
    // peer's Have is kept only for one of them, so what a peer can make this
    // side remember is bounded by what it holds. One Store turn, before the
    // loop; grown with every listing of this side's Haves and with every
    // document a Manifest change brings (a shared workspace's resources are
    // never removed: descriptors are append-only and nothing is purged).
    let (listed_first, manifest_id): (
        Vec<koru_store_core::DocumentId>,
        Option<koru_store_core::DocumentId>,
    ) = match state.upgrade() {
        Some(state) => tokio::task::spawn_blocking(move || {
            let Ok(mut store) = state.store.lock() else {
                return (Vec::new(), None);
            };
            let manifest = store.collaborator_manifest_resource(workspace).ok();
            let documents = store
                .collaborator_content_resources(workspace)
                .unwrap_or_default();
            (manifest.into_iter().chain(documents).collect(), manifest)
        })
        .await
        .unwrap_or_default(),
        None => (Vec::new(), None),
    };
    let mut ours: BTreeSet<koru_store_core::DocumentId> = listed_first.into_iter().collect();
    // Documents to state a Have for on their own, between whole listings:
    // the ones a Manifest change just brought, here or to the peer.
    let mut have_targets: BTreeSet<koru_store_core::DocumentId> = BTreeSet::new();
    // The answers to content headers not assembled in the last ten seconds,
    // and documents this side stopped sending (refused for a bound by the
    // peer even as a whole snapshot) until the session changes. Content's own
    // receiver back-off (never membership's) is kept per pair in `Shared`, so
    // a reconnect does not reset it.
    let mut content_answered: std::collections::VecDeque<Instant> =
        std::collections::VecDeque::new();
    let mut stuck: BTreeSet<koru_store_core::DocumentId> = BTreeSet::new();
    // What the peer holds of each document, as far as this side knows: its
    // last ResourceHave, merged with what it acknowledged (`None`: it asked
    // for a whole snapshot). Documents to look at, and this side's Haves.
    let mut documents: BTreeMap<koru_store_core::DocumentId, Option<loro::VersionVector>> =
        BTreeMap::new();
    let mut dirty: BTreeSet<koru_store_core::DocumentId> = BTreeSet::new();
    // Documents to look at again because this side just gained the right to
    // write (a Viewer promoted, a member who rejoined, Q66): what the peer
    // lacks of each is looked at once, one at a time, [`TURN_GAP`] apart, as
    // the scan spaces its Store turns. Nothing else fills it.
    let mut relook: std::collections::VecDeque<koru_store_core::DocumentId> =
        std::collections::VecDeque::new();
    let mut relook_after = Instant::now();
    // Content's fairness (W18): when each document last went out. Of the
    // changed documents the one sent longest ago (never, first) goes next,
    // and the shared Manifest before any document: typing in one document
    // never holds back another, or the document list.
    let mut content_sent_at: HashMap<koru_store_core::DocumentId, Instant> = HashMap::new();
    let mut haves_due = true;
    let mut listing: Option<Pending<Vec<(koru_store_core::DocumentId, Vec<u8>)>>> = None;
    let mut have_queue: std::collections::VecDeque<Vec<u8>> = std::collections::VecDeque::new();
    let mut preparing: Option<
        Pending<(
            koru_store_core::DocumentId,
            Result<Option<content::Outgoing>>,
        )>,
    > = None;
    // Content's own outgoing slot, beside membership's: a membership transfer
    // never waits for a content transfer's answer, nor for content's send
    // back-off. Frames still go out one transfer at a time (the receiver
    // assembles one at a time), so a content transfer being published gives
    // way to membership between two frames (`content_yield`) and is sent
    // again afterwards. A prepared transfer waits in `content_ready` while
    // membership's frames go out. The transfer in flight is its id, document,
    // declared source and whether it is a whole snapshot; the last one
    // acknowledged waits for the peer's next Have for it to show it.
    let mut content_ready: Option<(koru_store_core::DocumentId, content::Outgoing)> = None;
    // Membership's next transfer, worked out and waiting for a content
    // transfer to give way: the cut it was worked out at, its id, its frames
    // and the facts it carries.
    let mut membership_ready: Option<(GovernanceCut, TransferId, Vec<Vec<u8>>, BTreeSet<FactId>)> =
        None;
    let mut content_sending: Option<Pending<Result<bool>>> = None;
    let mut content_yield = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut content_outbound: Option<(
        TransferId,
        koru_store_core::DocumentId,
        loro::VersionVector,
        bool,
    )> = None;
    let mut content_outbound_until = Instant::now();
    // The content resources the outgoing Manifest change was prepared
    // beside: the peer holds them once it accepts it.
    let mut content_outbound_resources: Vec<koru_store_core::DocumentId> = Vec::new();
    let mut content_send_delay = Duration::ZERO;
    let mut content_send_after = Instant::now();
    // A content transfer that gave way to membership: the receiver answers
    // the part it saw as pending, and that answer may reach this side after
    // the same transfer (same id) went out again. It is not the answer to the
    // one sent again, and is ignored once.
    let mut content_gave_way: Option<TransferId> = None;
    let mut content_unconfirmed: Option<(koru_store_core::DocumentId, loro::VersionVector)> = None;
    // Presence (W12, `super::presence`): this device's windows' carets to
    // the peer and the peer's to this device's windows, in a slot of its own,
    // never membership's or content's. The publisher is kept apart so the
    // loop can await it while the rest is read.
    let (mut presence, mut presence_publisher) = super::presence::Session::start(
        &state,
        workspace,
        &peer,
        generation,
        peer_endpoint,
        own.identity.clone(),
    )
    .await;
    let mut presence_sending: Option<Pending<Result<()>>> = None;
    let end = loop {
        // Presence: the next frame, through the same read fence as every
        // frame after Ready, once its pacing allows.
        if presence_sending.is_none()
            && let Some(frame) = presence.due()
            && let Some(state) = state.upgrade()
        {
            let (read, authority, sender, control) = (
                read.clone(),
                authority.clone(),
                sender.clone(),
                control.clone(),
            );
            presence_sending = Some(Box::pin(async move {
                tokio::time::timeout(
                    idle,
                    publish_read(&state, &read, &authority, &sender, &control, Some(&frame)),
                )
                .await
                .map_err(|_| refused())?
            }));
        }
        // Send what the peer lacks, once per pair of cuts, on the session in
        // use only, spaced by membership's own send back-off. Its frames are
        // worked out first: only when there is something to send does a
        // content transfer being published give way (at its next frame), and
        // the frames wait in `membership_ready` until it has; a Have naming a
        // new cut with nothing for this side to send (honest or made up)
        // costs content nothing.
        let membership_due = sending.is_none()
            && outbound.is_none()
            && membership_ready.is_none()
            && Instant::now() >= send_after
            && peer_have.as_ref().is_some_and(|(peer_cut, _)| {
                *peer_cut != own.cut && attempted != Some((own.cut, *peer_cut))
            })
            && shared.is_main(&key, serial);
        if membership_due && let Some((peer_cut, peer_ids)) = &peer_have {
            attempted = Some((own.cut, *peer_cut));
            if own.ids.as_ref() == peer_ids {
                // Equal fact ids, different cuts: nothing either can send.
                if let Ok(frame) = (Frame::Unavailable {
                    reason: UnavailableReason::NoCurrentWitness,
                    transfer: None,
                })
                .encode()
                {
                    outbox.push_back(frame);
                }
            } else if let Ok(Some(material)) = exchange::outgoing(
                own.identity.governance(),
                &own.identity.actor,
                own.identity.generation,
                peer_ids,
            ) && let Ok(payload) = exchange::normal_payload(&material)
                && let Ok((transfer, frames)) = exchange::frames(&payload, &material, None)
            {
                let ids = material
                    .facts
                    .iter()
                    .filter_map(|fact| fact.id().ok())
                    .collect();
                membership_ready = Some((own.cut, transfer, frames, ids));
            }
        }
        // Frames to send: a content transfer being published gives way first.
        if membership_ready.is_some() && content_sending.is_some() {
            content_yield.store(true, Ordering::SeqCst);
        }
        if content_sending.is_none()
            && sending.is_none()
            && let Some((cut, transfer, frames, ids)) = membership_ready.take()
            // Worked out at a cut this side no longer stands at: worked out
            // again (the attempt is for the old pair of cuts).
            && cut == own.cut
            && let Some(state) = state.upgrade()
        {
            outbound = Some(transfer);
            sent_ids = ids;
            #[cfg(test)]
            shared.hooks.transfers_sent.fetch_add(1, Ordering::SeqCst);
            let (read, authority, sender, control) = (
                read.clone(),
                authority.clone(),
                sender.clone(),
                control.clone(),
            );
            sending = Some(Box::pin(async move {
                tokio::time::timeout(SEND_WAIT, async {
                    for frame in frames {
                        publish_read(&state, &read, &authority, &sender, &control, Some(&frame))
                            .await?;
                    }
                    Ok(())
                })
                .await
                .map_err(|_| refused())?
            }));
        }
        // A complete terminal waiting for membership's slot goes first once
        // the slot is free, judged at this side's read as it stands then.
        if terminal_queued
            && judged.is_none()
            && terminal_again.is_none()
            && let Some(first) = terminal_in.as_ref()
            && let Some(payload) = first.payload.clone()
        {
            terminal_queued = false;
            let Ok(started) = Frame::decode(&first.header)
                .map_err(|_| refused())
                .and_then(|header| exchange::inbound(&header))
            else {
                break End::Refused;
            };
            judged = Some(judging(
                &state,
                &local,
                &shared,
                &read,
                &authority,
                started,
                payload,
                parties(&own),
                workspace,
            ));
        }
        // A prepared content transfer goes out when membership's frames are
        // not going out and none are waiting to.
        if membership_ready.is_none()
            && sending.is_none()
            && content_sending.is_none()
            && content_outbound.is_none()
            && let Some((document, out)) = content_ready.take()
            && let Some(state) = state.upgrade()
        {
            let whole = documents
                .get(&document)
                .is_some_and(|known| known.is_none());
            content_outbound = Some((out.transfer, document, out.source.clone(), whole));
            content_outbound_resources = out.resources.clone();
            #[cfg(test)]
            shared.hooks.content_sent.fetch_add(1, Ordering::SeqCst);
            content_yield = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let (authority, sender, control, give_way) = (
                content_authority.clone(),
                sender.clone(),
                control.clone(),
                content_yield.clone(),
            );
            #[cfg(test)]
            let pause_between = *shared.hooks.content_frame_pause.lock().unwrap();
            content_sending = Some(Box::pin(async move {
                tokio::time::timeout(SEND_WAIT, async {
                    for frame in &out.frames {
                        if give_way.load(Ordering::SeqCst) {
                            return Ok(false);
                        }
                        #[cfg(test)]
                        if let Some(pause) = pause_between {
                            tokio::time::sleep(pause).await;
                        }
                        content::publish(
                            &state,
                            &out.prepared,
                            &authority,
                            &sender,
                            &control,
                            frame,
                        )
                        .await?;
                    }
                    Ok(true)
                })
                .await
                .map_err(|_| refused())?
            }));
        }
        // This side's ResourceHave for every document (the Manifest's first),
        // after Ready and after every new cut, or for the documents a Manifest
        // change just brought; one Store turn per document on a blocking
        // thread.
        if (haves_due || !have_targets.is_empty()) && listing.is_none() && state.strong_count() > 0
        {
            let only = if haves_due {
                haves_due = false;
                have_targets.clear();
                None
            } else {
                Some(std::mem::take(&mut have_targets).into_iter().collect())
            };
            let (peer_info, authority, state) = (
                content_peer.clone(),
                content_authority.clone(),
                state.clone(),
            );
            listing = Some(Box::pin(async move {
                tokio::task::spawn_blocking(move || {
                    content::haves(&state, &peer_info, authority.as_ref(), manifest_id, only)
                })
                .await
                .unwrap_or_default()
            }));
        }
        // Content: what the peer lacks of a document it stated a Have for and
        // this side changed or was asked about, one transfer at a time, in
        // content's own outgoing slot and spaced by content's own back-off.
        if dirty.is_empty()
            && preparing.is_none()
            && Instant::now() >= relook_after
            && let Some(document) = relook.pop_front()
        {
            #[cfg(test)]
            shared.hooks.relooks.fetch_add(1, Ordering::SeqCst);
            dirty.insert(document);
            relook_after = Instant::now() + TURN_GAP;
        }
        if preparing.is_none()
            && content_ready.is_none()
            && content_sending.is_none()
            && content_outbound.is_none()
            && Instant::now() >= content_send_after
            && shared.is_main(&key, serial)
            && let Some(document) = dirty
                .iter()
                .copied()
                .filter(|document| {
                    // The Manifest only to a peer that stated its clock (a
                    // whole Manifest is never sent).
                    documents
                        .get(document)
                        .is_some_and(|known| known.is_some() || Some(*document) != manifest_id)
                        && !stuck.contains(document)
                })
                .min_by_key(|document| {
                    (
                        Some(*document) != manifest_id,
                        content_sent_at.get(document).copied(),
                    )
                })
            && state.strong_count() > 0
        {
            dirty.remove(&document);
            content_sent_at.insert(document, Instant::now());
            let known = documents.get(&document).cloned().flatten();
            let (peer_info, authority, cut, state) = (
                content_peer.clone(),
                content_authority.clone(),
                own.cut,
                state.clone(),
            );
            let is_manifest = Some(document) == manifest_id;
            preparing = Some(Box::pin(async move {
                let outgoing = tokio::task::spawn_blocking(move || match (is_manifest, known) {
                    (true, Some(known)) => super::manifest::outgoing(
                        &state,
                        &peer_info,
                        authority.as_ref(),
                        document,
                        cut,
                        &known,
                    ),
                    (true, None) => Ok(None),
                    (false, known) => content::outgoing(
                        &state,
                        &peer_info,
                        authority.as_ref(),
                        document,
                        cut,
                        known.as_ref(),
                    ),
                })
                .await
                .unwrap_or_else(|_| Err(refused()));
                (document, outgoing)
            }));
        }
        if peer_attachment_capable
            && incoming_pulse.take_due(Instant::now())
            && let Some(state) = state.upgrade()
        {
            shared.attachment_jobs.retry_missing(workspace);
            shared
                .attachment_jobs
                .pump(state, local.clone(), shared.clone());
        }
        if peer_attachment_capable
            && outgoing_pulse.take_due(Instant::now())
            && let Ok(statement) = (Frame::ResourceHave {
                document: attachment_pulse,
                version: None,
            })
            .encode()
            && !outbox.contains(&statement)
        {
            outbox.push_back(statement);
        }
        if replying.is_none()
            && replies_after.is_none_or(|after| Instant::now() >= after)
            && let Some(state) = state.upgrade()
            && let Some(frame) = outbox.pop_front().or_else(|| have_queue.pop_front())
        {
            replies_after = None;
            in_reply = Some(frame.clone());
            let (read, authority, sender, control) = (
                read.clone(),
                authority.clone(),
                sender.clone(),
                control.clone(),
            );
            replying = Some(Box::pin(async move {
                tokio::time::timeout(
                    idle,
                    publish_read(&state, &read, &authority, &sender, &control, Some(&frame)),
                )
                .await
                .map_err(|_| refused())?
            }));
        }
        tokio::select! {
            _ = &mut stopped => break End::Stopped,
            pulse = attachment_pulses.recv() => {
                outgoing_pulse.local_notice(workspace, pulse);
            },
            _ = async { tokio::time::sleep_until(outgoing_pulse.deadline().expect("guarded")).await },
                if peer_attachment_capable && outgoing_pulse.deadline().is_some() => {},
            _ = async { tokio::time::sleep_until(incoming_pulse.deadline().expect("guarded")).await },
                if peer_attachment_capable && incoming_pulse.deadline().is_some() => {},
            frame = tokio::time::timeout_at(quiet_until, transport.recv_frame()) => match frame {
                Err(_) => break End::Silent,
                Ok(Ok(Some(bytes))) => {
                    // No foreign byte is decoded in a published build.
                    if join::require_internal_foreign_governance().is_err() {
                        break End::Refused;
                    }
                    #[cfg(test)]
                    shared.hooks.decoded.fetch_add(1, Ordering::SeqCst);
                    // Presence: kind 12 and the peer's capability statement,
                    // taken or refused here; a refused one never ends the
                    // session and costs no Store turn.
                    if let Some(taken) = presence.incoming(
                        &bytes,
                        presence_publisher.as_mut(),
                        || authority.check_current(workspace, &peer).is_ok(),
                        |document| ours.contains(&document) || Some(document) == manifest_id,
                    ) {
                        if taken {
                            quiet_until = Instant::now() + silence;
                        }
                        continue;
                    }
                    let Some(frame) = after_ready(&bytes) else {
                        break End::Refused;
                    };
                    match frame {
                        Frame::GovernanceHave { cut, facts } => {
                            quiet_until = Instant::now() + silence;
                            let held: BTreeSet<FactId> = facts.into_iter().collect();
                            // The first new cut after an Accepted settles it.
                            if let Some((before, accepted)) = unconfirmed.take() {
                                if cut == before {
                                    unconfirmed = Some((before, accepted));
                                } else if accepted.is_subset(&held) {
                                    send_delay = Duration::ZERO;
                                } else {
                                    send_delay = grown(send_delay, SEND_BACKOFF);
                                    send_after = Instant::now() + send_delay;
                                }
                            }
                            // The peer's membership moved, and to facts this
                            // side has accepted itself (checked against its own
                            // copy, not taken on the peer's word: a made-up cut
                            // or made-up ids move nothing): what the peer
                            // refused before may be judged differently now (a
                            // writer's promotion reaching it from its author),
                            // so the documents this side stopped sending are
                            // tried again when the peer next states what it
                            // holds. Bounded by how often membership moves; a
                            // whole document is still judged at most once a
                            // minute.
                            if peer_have.as_ref().is_some_and(|(_, before)| *before != held)
                                && held.is_subset(own.ids.as_ref())
                            {
                                stuck.clear();
                            }
                            peer_have = Some((cut, held));
                        }
                        Frame::GovernanceHeader { transfer, total, .. } => {
                            quiet_until = Instant::now() + silence;
                            // A terminal (a removal, the peer's Leave) is never
                            // told to wait: it is assembled whatever membership
                            // judgement runs and whatever this pair's back-off,
                            // and once complete it waits behind that judgement
                            // and goes first (queued, not displacing it: a
                            // judgement already committing cannot be called
                            // back). Only this session's first terminal, and
                            // the same one sent again until it has a final
                            // answer, is so treated: a peer cannot buy
                            // judgements with terminal headers. And only while
                            // it makes progress: an honest remover sends it
                            // again only after a pending answer to it sent
                            // whole, about once a second for at most its wait,
                            // so its header arriving again while its own last
                            // assembly is unfinished made none. That forfeits
                            // the exemption for good, and from then on it is
                            // counted as any never-completing transfer is (the
                            // flood limit ends the session in a few more). At
                            // most `TERMINAL_HEADERS` headers of it are exempt.
                            let first_terminal = matches!(frame, Frame::GovernanceHeader { terminal: Some(_), .. })
                                && terminal_in
                                    .as_ref()
                                    .is_none_or(|first| first.id == transfer && !first.settled);
                            let no_progress = matches!(&inbound, Some(Incoming::Governance(current)) if current.id == transfer);
                            if first_terminal
                                && let Some(first) = terminal_in.as_mut()
                                && (no_progress || first.headers >= TERMINAL_HEADERS)
                            {
                                first.settled = true;
                            }
                            let terminal = first_terminal
                                && terminal_in.as_ref().is_none_or(|first| !first.settled);
                            // Decided before any replacement below, so a
                            // replacing header itself is still judged.
                            let waiting = !terminal && (judged.is_some() || shared.judge_waiting(&key));
                            // A newer header replaces an incomplete assembly:
                            // an honest sender whose cut moved mid-transfer
                            // stopped there and sends afresh. Refused, never
                            // malformed; what is left of it is passed over.
                            // It counts as a refusal for this pair's back-off,
                            // so later headers wait without being assembled.
                            if let Some(abandoned) = inbound.take() {
                                if abandoned.id() != transfer {
                                    skipping.add(abandoned.id(), inbound_left);
                                }
                                match abandoned {
                                    // Membership goes first: a content
                                    // assembly gives way, answered pending.
                                    Incoming::Content { id, .. } => {
                                        outbox.push_back(unavailable(UnavailableReason::GovernancePending, id));
                                    }
                                    // A terminal that replaces is the sender's
                                    // last transfer: it does not count toward
                                    // the flood limit that would end the session
                                    // before it is judged.
                                    Incoming::Governance(abandoned) => {
                                        shared.judge_refused(&key);
                                        if !terminal {
                                            replaced += 1;
                                        }
                                        outbox.push_back(unavailable(UnavailableReason::PayloadRefused, abandoned.id));
                                    }
                                }
                            }
                            if waiting {
                                // Busy, or this pair's judgement back-off:
                                // nothing is assembled, its chunks are
                                // passed over.
                                skipping.add(transfer, total as usize);
                                unproductive += 1;
                                outbox.push_back(unavailable(UnavailableReason::GovernancePending, transfer));
                            }
                            // An honest sender replaces at most once per
                            // back-off period and is answered pending a few
                            // times at most before a transfer of its
                            // completes: a burst of headers that never
                            // complete is not an honest device's.
                            if replaced > MAX_REPLACED || replaced + unproductive > MAX_UNPRODUCTIVE {
                                break End::Refused;
                            }
                            if !waiting {
                                // A header past governance's bounds is not
                                // something an honest device sends.
                                let Ok(started) = exchange::inbound(&frame) else {
                                    break End::Refused;
                                };
                                skipping.forget(transfer);
                                inbound = Some(Incoming::Governance(started));
                                inbound_until = Instant::now() + silence;
                                inbound_left = total as usize;
                                if terminal {
                                    match terminal_in.as_mut() {
                                        // The same terminal again: counted, its
                                        // judgements so far kept.
                                        Some(first) => {
                                            first.headers += 1;
                                            first.payload = None;
                                        }
                                        None => {
                                            terminal_in = Some(TerminalIn {
                                                id: transfer,
                                                header: bytes.clone(),
                                                payload: None,
                                                tries: 0,
                                                headers: 1,
                                                settled: false,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                        // A peer's clock for a document: what to send it.
                        Frame::ResourceHave { document, version } => {
                            quiet_until = Instant::now() + silence;
                            if document == attachment_capability && version.is_none() {
                                peer_attachment_capable = true;
                                if shared.attach_capable(key, serial) && let Some(state) = state.upgrade() {
                                    shared.attachment_jobs.retry_missing(workspace);
                                    shared.attachment_jobs.pump(state.clone(), local.clone(), shared.clone());
                                    shared.attachment_jobs.scan_current(state, local.clone(), shared.clone(), workspace, None);
                                }
                                continue;
                            }
                            if document == attachment_pulse && version.is_none() {
                                if peer_attachment_capable { incoming_pulse.notice(); }
                                continue;
                            }
                            // The first Have after an acknowledged transfer
                            // settles it, as for governance.
                            if let Some((acknowledged, source)) = content_unconfirmed.take() {
                                if acknowledged != document {
                                    content_unconfirmed = Some((acknowledged, source));
                                } else if version.as_ref().is_some_and(|version| version.includes_vv(&source)) {
                                    content_send_delay = Duration::ZERO;
                                } else {
                                    content_send_delay = grown(content_send_delay, SEND_BACKOFF);
                                    content_send_after = Instant::now() + content_send_delay;
                                }
                            }
                            // Only a document this side holds; a clock already
                            // known changes nothing. Nothing else is kept or
                            // costs a Store turn: a Have for a document this
                            // side lacks is honest (it may be one created
                            // since the Join), so it is not misbehaviour.
                            if ours.contains(&document) && documents.get(&document) != Some(&version) {
                                documents.insert(document, version);
                                dirty.insert(document);
                            }
                        }
                        // Edits to a document (kind 1), or a change to the
                        // shared Manifest (kind 2, payload 04). A kind that
                        // does not match its document, or a document this
                        // side does not hold, is answered before anything is
                        // assembled.
                        Frame::ResourceHeader { kind, transfer, cut, document, total, .. } => {
                            quiet_until = Instant::now() + silence;
                            // Content's own wait, never membership's. The
                            // declared cut is information, not a gate: each
                            // side judges by the governance it holds.
                            let _ = cut;
                            // Inside content's back-off for this pair, and
                            // whether it follows a role refusal.
                            let backing = shared.content_backing_off(&key);
                            let backing_off = backing.is_some();
                            // A membership assembly in progress is never
                            // displaced by content: the content header waits
                            // (answered pending) and membership's chunks go on.
                            // An honest sender never interleaves them; this
                            // only keeps a stray content header from costing
                            // a membership transfer, a removal notice above all.
                            let membership_assembling = matches!(inbound, Some(Incoming::Governance(_)));
                            let waiting = content_judged.is_some()
                                || backing_off
                                || membership_assembling
                                || shared.budget_waiting(&key);
                            // The same transfer again from its header, while
                            // its assembly is unfinished: a sender that gave
                            // way to membership (or lost its place) starting
                            // over. A restart, without penalty: the old
                            // assembly is dropped, nothing is answered for it,
                            // nothing counts toward any limit.
                            if inbound.as_ref().is_some_and(|current| {
                                matches!(current, Incoming::Content { .. }) && current.id() == transfer
                            }) {
                                inbound = None;
                            }
                            if !membership_assembling && let Some(abandoned) = inbound.take() {
                                if abandoned.id() != transfer {
                                    skipping.add(abandoned.id(), inbound_left);
                                }
                                shared.content_back_off(&key, false);
                                replaced += 1;
                                outbox.push_back(unavailable(UnavailableReason::PayloadRefused, abandoned.id()));
                            }
                            let is_manifest = kind == super::protocol::ResourceHeaderKind::ManagedManifest;
                            let refusal = if is_manifest != (Some(document) == manifest_id) {
                                // A Manifest change named for a document, or
                                // content named for the Manifest.
                                #[cfg(test)]
                                shared.hooks.unsupported.fetch_add(1, Ordering::SeqCst);
                                Some(UnavailableReason::ResourceUnavailable)
                            } else if !ours.contains(&document) {
                                Some(UnavailableReason::ResourceUnavailable)
                            } else if backing == Some(true) {
                                // Inside the back-off of a role refusal: the
                                // same answer, not a wait.
                                Some(UnavailableReason::PayloadRefused)
                            } else if waiting {
                                Some(UnavailableReason::GovernancePending)
                            } else {
                                None
                            };
                            if let Some(reason) = refusal {
                                // Answered, but never counted toward the flood
                                // limit (a later build sending kind 2, a
                                // document created since the Join, a busy
                                // receiver are honest); at most eight answers
                                // in ten seconds, the rest passed over unanswered.
                                skipping.add(transfer, total as usize);
                                let now = Instant::now();
                                while content_answered
                                    .front()
                                    .is_some_and(|at| now.duration_since(*at) > CONTENT_ANSWER_WINDOW)
                                {
                                    content_answered.pop_front();
                                }
                                if content_answered.len() < CONTENT_ANSWERS {
                                    content_answered.push_back(now);
                                    outbox.push_back(unavailable(reason, transfer));
                                }
                            }
                            if replaced > MAX_REPLACED || replaced + unproductive > MAX_UNPRODUCTIVE {
                                break End::Refused;
                            }
                            if refusal.is_none() {
                                let Ok(assembly) = super::transfer::Transfer::from_header(&frame) else {
                                    break End::Refused;
                                };
                                skipping.forget(transfer);
                                inbound = Some(Incoming::Content { id: transfer, document, cut, assembly, manifest: is_manifest });
                                inbound_until = Instant::now() + silence;
                                inbound_left = total as usize;
                            }
                        }
                        // Chunks renew nothing until their transfer is
                        // complete: a peer cannot keep a half-sent transfer
                        // (or the session) alive with them. A chunk goes to
                        // the assembly of its own transfer, or is passed
                        // over for one answered at its header, given up or
                        // replaced; any other is not an honest device's.
                        frame @ Frame::Chunk { transfer: id, .. } => {
                            let len = match &frame {
                                Frame::Chunk { bytes, .. } => bytes.len(),
                                _ => 0,
                            };
                            let mut current = match inbound.take() {
                                Some(current) if current.id() == id => current,
                                other => {
                                    inbound = other;
                                    if skipping.pass(id, len) {
                                        continue;
                                    }
                                    break End::Refused;
                                }
                            };
                            match current.push(frame) {
                                Ok(None) => {
                                    inbound_left = inbound_left.saturating_sub(len);
                                    inbound = Some(current);
                                }
                                Ok(Some(payload)) => {
                                    quiet_until = Instant::now() + silence;
                                    // A transfer completed: the count of
                                    // headers that never did starts again.
                                    replaced = 0;
                                    unproductive = 0;
                                    let is_content = matches!(current, Incoming::Content { .. });
                                    if let Incoming::Governance(current) = &current
                                        && let Some(first) = terminal_in.as_mut()
                                        && first.id == current.id
                                    {
                                        first.payload = Some(payload.clone());
                                        // Membership's slot is busy (only a
                                        // terminal is assembled then): it is
                                        // judged as soon as that judgement ends.
                                        if judged.is_some() {
                                            terminal_queued = true;
                                            continue;
                                        }
                                    }
                                    let pending = Some(match current {
                                        Incoming::Governance(current) => judging(
                                            &state,
                                            &local,
                                            &shared,
                                            &read,
                                            &authority,
                                            current,
                                            payload,
                                            parties(&own),
                                            workspace,
                                        ),
                                        Incoming::Content { id, document, cut, manifest, .. } => {
                                            // A whole snapshot costs the Join's
                                            // full gate: at most one a minute.
                                            // (A Manifest change is never one.)
                                            if !manifest && payload.get(1) == Some(&2) && !shared.snapshot_due(&key) {
                                                outbox.push_back(unavailable(UnavailableReason::GovernancePending, id));
                                                continue;
                                            }
                                            // The peer's Have names facts this
                                            // side lacks: its role refusals
                                            // wait for them instead, for a
                                            // while per pair (`ROLE_WAIT`).
                                            let claims_more = peer_have
                                                .as_ref()
                                                .is_some_and(|(_, ids)| !ids.is_subset(own.ids.as_ref()));
                                            judging_content(
                                                &state,
                                                &shared,
                                                &content_peer,
                                                &content_authority,
                                                &control,
                                                &session_over,
                                                id,
                                                document,
                                                cut,
                                                claims_more,
                                                !manifest && payload.get(1) == Some(&2),
                                                manifest,
                                                payload,
                                            )
                                        }
                                    });
                                    if is_content {
                                        content_judged = pending;
                                    } else {
                                        judged = pending;
                                    }
                                }
                                // An assembly an honest device never makes.
                                Err(_) => break End::Refused,
                            }
                        }
                        Frame::Accepted { transfer, .. } => {
                            quiet_until = Instant::now() + silence;
                            if outbound == Some(transfer) {
                                outbound = None;
                                send_after = Instant::now();
                                if let Some((cut, _)) = &peer_have {
                                    unconfirmed = Some((*cut, std::mem::take(&mut sent_ids)));
                                }
                            } else if let Some((_, document, source, _)) =
                                content_outbound.take_if(|(id, ..)| *id == transfer)
                            {
                                content_send_after = Instant::now();
                                shared.content_status(&key, document, None);
                                // The peer now holds every document this
                                // side held when the change was prepared: its
                                // Haves for the new ones are kept, and this
                                // side states its own for them.
                                if Some(document) == manifest_id {
                                    for resource in std::mem::take(&mut content_outbound_resources) {
                                        if ours.insert(resource) {
                                            have_targets.insert(resource);
                                        }
                                    }
                                }
                                // The peer holds what it acknowledged.
                                let entry = documents.entry(document).or_insert(None);
                                let mut held = entry.take().unwrap_or_default();
                                held.merge(&source);
                                *entry = Some(held);
                                content_unconfirmed = Some((document, source));
                            }
                        }
                        Frame::Unavailable { reason, transfer: Some(transfer) } => {
                            quiet_until = Instant::now() + silence;
                            if outbound == Some(transfer) {
                                outbound = None;
                                send_delay = grown(send_delay, SEND_BACKOFF);
                                send_after = Instant::now() + send_delay;
                                // Busy is not a refusal: try again once the
                                // back-off has passed.
                                if reason == UnavailableReason::GovernancePending {
                                    attempted = None;
                                }
                            } else if reason == UnavailableReason::GovernancePending
                                && content_gave_way.take_if(|id| *id == transfer).is_some()
                            {
                                // The answer to the part that gave way, not to
                                // the transfer sent again: ignored.
                            } else if let Some((_, document, _, whole)) =
                                content_outbound.take_if(|(id, ..)| *id == transfer)
                            {
                                content_send_delay = grown(content_send_delay, SEND_BACKOFF);
                                content_send_after = Instant::now() + content_send_delay;
                                // A document: again after the back-off when
                                // the peer may take it later; not until the
                                // next change when it refused it.
                                match reason {
                                    UnavailableReason::GovernancePending | UnavailableReason::MissingAncestors => {
                                        dirty.insert(document);
                                    }
                                    // The Manifest is never sent whole: refused,
                                    // it stops here as a document does after its
                                    // whole retry, and says so.
                                    UnavailableReason::PayloadRefused | UnavailableReason::Unsupported
                                        if Some(document) == manifest_id =>
                                    {
                                        stuck.insert(document);
                                        shared.content_status(&key, document, Some(LIST_NOT_SENDING));
                                    }
                                    // Refused: once more as a whole snapshot
                                    // (the peer's whole-document bounds may
                                    // take what its change bounds did not);
                                    // refused again, this document stops here
                                    // until the session changes or the peer's
                                    // membership moves, and says so.
                                    UnavailableReason::PayloadRefused if !whole => {
                                        documents.insert(document, None);
                                        dirty.insert(document);
                                    }
                                    UnavailableReason::PayloadRefused => {
                                        stuck.insert(document);
                                        shared.content_status(&key, document, Some(NOT_SENDING));
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Frame::Unavailable { reason: UnavailableReason::AuthorityChanged, transfer: None } => break End::Final,
                        Frame::Unavailable { transfer: None, .. } => quiet_until = Instant::now() + silence,
                        _ => break End::Refused,
                    }
                    // More answers waiting than a peer with one transfer
                    // outstanding can still be waiting for: the oldest are
                    // for transfers it gave up on (it sent newer ones).
                    while outbox.len() > OUTBOX {
                        outbox.pop_front();
                    }
                }
                Ok(_) => break End::Gone,
            },
            () = tokio::time::sleep_until(beat_at), if beating.is_none() => {
                let Some(state) = state.upgrade() else {
                    break End::Stopped;
                };
                let read = read.clone();
                let authority = authority.clone();
                let sender = sender.clone();
                let control = control.clone();
                let have = own.have.clone();
                beating = Some(Box::pin(async move {
                    tokio::time::timeout(
                        idle,
                        publish_read(&state, &read, &authority, &sender, &control, Some(&have)),
                    )
                    .await
                    .map_err(|_| refused())?
                }));
            }
            sent = async { beating.as_mut().expect("guarded").await }, if beating.is_some() => {
                beating = None;
                beat_at = Instant::now() + idle;
                #[cfg(test)]
                if sent.is_ok() {
                    shared.hooks.beats.fetch_add(1, Ordering::SeqCst);
                }
                // A cut that moved refuses until the recheck replaces the
                // read, and a local authority between control sessions until
                // it is back; anything else is a fence that will not return.
                if let Err(error) = sent
                    && !passing(&error, &local)
                {
                    break End::Fenced;
                }
            }
            replied = async { replying.as_mut().expect("guarded").await }, if replying.is_some() => {
                replying = None;
                let frame = in_reply.take();
                #[cfg(test)]
                if replied.is_ok() {
                    shared.hooks.replies.fetch_add(1, Ordering::SeqCst);
                }
                if let Err(error) = replied {
                    if !passing(&error, &local) {
                        break End::Fenced;
                    }
                    // Never dropped: an answer the peer waits for is held
                    // until the read is replaced (the next roster) or the
                    // local authority is back, and tried again meanwhile.
                    if let Some(frame) = frame {
                        outbox.push_front(frame);
                    }
                    replies_after = Some(Instant::now() + REPLY_RETRY);
                }
            }
            () = tokio::time::sleep_until(replies_after.unwrap_or(quiet_until)), if replying.is_none() && replies_after.is_some() && !outbox.is_empty() => {
                replies_after = None;
            }
            sent = async { sending.as_mut().expect("guarded").await }, if sending.is_some() => {
                sending = None;
                if sent.is_err() {
                    // Not all of it went out: nothing to wait for; try again
                    // after the back-off, at the next cut (a stale read) or
                    // not at all.
                    outbound = None;
                    attempted = None;
                    send_delay = grown(send_delay, SEND_BACKOFF);
                    send_after = Instant::now() + send_delay;
                } else {
                    outbound_until = Instant::now() + ANSWER_WAIT;
                }
            }
            sent = async { content_sending.as_mut().expect("guarded").await }, if content_sending.is_some() => {
                content_sending = None;
                match sent {
                    Ok(true) => content_outbound_until = Instant::now() + ANSWER_WAIT,
                    // Gave way to membership between two frames: this side's
                    // own choice, so no back-off; sent again afterwards (the
                    // peer answers the part it saw as pending, which is
                    // ignored, the transfer being no longer outstanding).
                    Ok(false) => {
                        if let Some((transfer, document, _, _)) = content_outbound.take() {
                            content_gave_way = Some(transfer);
                            dirty.insert(document);
                        }
                        #[cfg(test)]
                        shared.hooks.content_gave_way.fetch_add(1, Ordering::SeqCst);
                    }
                    Err(_) => {
                        if let Some((_, document, _, _)) = content_outbound.take() {
                            dirty.insert(document);
                        }
                        content_send_delay = grown(content_send_delay, SEND_BACKOFF);
                        content_send_after = Instant::now() + content_send_delay;
                    }
                }
            }
            // No answer in time: given up, as a refusal would be.
            () = tokio::time::sleep_until(outbound_until), if outbound.is_some() && sending.is_none() => {
                outbound = None;
                attempted = None;
                send_delay = grown(send_delay, SEND_BACKOFF);
                send_after = Instant::now() + send_delay;
            }
            () = tokio::time::sleep_until(content_outbound_until), if content_outbound.is_some() && content_sending.is_none() => {
                if let Some((_, document, _, _)) = content_outbound.take() {
                    dirty.insert(document);
                }
                content_send_delay = grown(content_send_delay, SEND_BACKOFF);
                content_send_after = Instant::now() + content_send_delay;
            }
            // A terminal to judge again: its moment has come.
            () = tokio::time::sleep_until(terminal_again.unwrap_or(quiet_until)), if terminal_again.is_some() => {
                terminal_again = None;
            }
            // Wake the loop when a send back-off has passed.
            () = tokio::time::sleep_until(send_after), if sending.is_none() && outbound.is_none() && peer_have.is_some() && send_after > Instant::now() => {}
            () = tokio::time::sleep_until(content_send_after), if content_sending.is_none() && content_outbound.is_none() && !dirty.is_empty() && content_send_after > Instant::now() => {}
            () = tokio::time::sleep_until(relook_after), if !relook.is_empty() && relook_after > Instant::now() => {}
            // This side's Haves, listed: they go out behind the answers.
            listed = async { listing.as_mut().expect("guarded").await }, if listing.is_some() => {
                listing = None;
                // Grown, never replaced: a document a Manifest change brought
                // while a whole listing ran stays held.
                ours.extend(listed.iter().map(|(document, _)| *document));
                have_queue.extend(listed.into_iter().map(|(_, frame)| frame));
            }
            // A content transfer prepared: it goes out from the top of the
            // loop, frame by frame through the egress audiences (local
            // writer, remote reader), once membership's frames are not going
            // out.
            prepared = async { preparing.as_mut().expect("guarded").await }, if preparing.is_some() => {
                preparing = None;
                if let (document, Ok(Some(out))) = prepared {
                    content_ready = Some((document, out));
                }
            }
            // An accepted change on this device: the documents to look at.
            changed = async { changes.as_mut().expect("guarded").recv().await }, if changes.is_some() => {
                match changed {
                    Ok(document) => {
                        dirty.insert(document);
                        if peer_attachment_capable && documents.contains_key(&document)
                            && let Some(state) = state.upgrade()
                        {
                            shared.attachment_jobs.scan_current(state, local.clone(), shared.clone(), workspace, Some(document));
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        dirty.extend(documents.keys().copied());
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => changes = None,
                }
            }
            // This workspace's Manifest changed on this device: what the peer
            // lacks of it, from the top of the loop.
            changed = async { manifest_changes.as_mut().expect("guarded").recv().await }, if manifest_changes.is_some() => {
                match changed {
                    Ok(changed) if changed != workspace => {}
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        dirty.extend(manifest_id);
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => manifest_changes = None,
                }
            }
            // A transfer not complete one silence time after its header is
            // dropped and refused; what is left of it is passed over.
            () = tokio::time::sleep_until(inbound_until), if inbound.is_some() => {
                if let Some(current) = inbound.take() {
                    skipping.add(current.id(), inbound_left);
                    shared.judge_refused(&key);
                    outbox.push_back(unavailable(UnavailableReason::PayloadRefused, current.id()));
                }
            }
            outcome = async { content_judged.as_mut().expect("guarded").await }, if content_judged.is_some() => {
                content_judged = None;
                let Judged::Content(transfer, document, verdict) = outcome else {
                    continue;
                };
                let held = |documents: &mut BTreeMap<_, Option<loro::VersionVector>>, source: &loro::VersionVector| {
                    let entry = documents.entry(document).or_insert(None);
                    let mut held = entry.take().unwrap_or_default();
                    held.merge(source);
                    *entry = Some(held);
                };
                // Content's own back-off; this side's own lag is not the
                // peer's fault. `role` says whether headers inside it are
                // refused for role rather than told to wait.
                let back_off = |role: bool| shared.content_back_off(&key, role);
                match verdict {
                    content::Verdict::Malformed => break End::Refused,
                    content::Verdict::Refused(reason) => {
                        #[cfg(test)]
                        shared.hooks.content_refused.fetch_add(1, Ordering::SeqCst);
                        if reason != UnavailableReason::GovernancePending {
                            back_off(false);
                        }
                        // A Manifest change this device refused (for a reason
                        // of its own, or the peer's): every later one from the
                        // peer carries it. Recorded, so it is not silent.
                        if Some(document) == manifest_id
                            && reason == UnavailableReason::PayloadRefused
                        {
                            shared.content_status(&key, document, Some(LIST_NOT_RECEIVING));
                        }
                        outbox.push_back(unavailable(reason, transfer));
                    }
                    content::Verdict::RefusedForRole => {
                        #[cfg(test)]
                        shared.hooks.content_refused.fetch_add(1, Ordering::SeqCst);
                        back_off(true);
                        outbox.push_back(unavailable(UnavailableReason::PayloadRefused, transfer));
                    }
                    // A role refusal told to wait (for a while per pair,
                    // `ROLE_WAIT`): the peer's facts may be about to arrive.
                    // It costs the sender the same back-off as a refusal,
                    // and what follows inside it is refused.
                    content::Verdict::PendingForRole => {
                        back_off(true);
                        outbox.push_back(unavailable(UnavailableReason::GovernancePending, transfer));
                    }
                    // Over the peer's budget: it waits, at no cost to the
                    // peer's standing.
                    content::Verdict::OverBudget(_) => {
                        outbox.push_back(unavailable(UnavailableReason::GovernancePending, transfer));
                    }
                    content::Verdict::RefusedBound => {
                        #[cfg(test)]
                        shared.hooks.content_refused.fetch_add(1, Ordering::SeqCst);
                        shared.content_status(
                            &key,
                            document,
                            Some(if Some(document) == manifest_id {
                                LIST_NOT_RECEIVING
                            } else {
                                NOT_RECEIVING
                            }),
                        );
                        back_off(false);
                        outbox.push_back(unavailable(UnavailableReason::PayloadRefused, transfer));
                    }
                    content::Verdict::Held(source) => {
                        shared.content_judged_well(&key);
                        shared.content_status(&key, document, None);
                        held(&mut documents, &source);
                        outbox.push_back(accepted(AcceptedKind::Resource, transfer));
                    }
                    content::Verdict::Committed(source, updates) => {
                        shared.content_judged_well(&key);
                        shared.content_status(&key, document, None);
                        // What the peer holds first, so the wake this
                        // change gives every session sends it back to
                        // no one who has it.
                        held(&mut documents, &source);
                        outbox.push_back(accepted(AcceptedKind::Resource, transfer));
                        #[cfg(test)]
                        shared.hooks.content_accepted.fetch_add(1, Ordering::SeqCst);
                        if let Some(state) = state.upgrade() {
                            for update in updates {
                                state.broadcast_document(document, update);
                            }
                        }
                    }
                    content::Verdict::ManifestCommitted(source, updates, added) => {
                        shared.content_judged_well(&key);
                        shared.content_status(&key, document, None);
                        held(&mut documents, &source);
                        outbox.push_back(accepted(AcceptedKind::Resource, transfer));
                        #[cfg(test)]
                        shared.hooks.content_accepted.fetch_add(1, Ordering::SeqCst);
                        // The new documents are held here now, empty: their
                        // content is taken from the peer, and this side
                        // states an empty clock for each so it is sent.
                        for resource in added {
                            if ours.insert(resource) {
                                have_targets.insert(resource);
                            }
                        }
                        // This device's Manifest Rooms, and (through the
                        // Manifest's wake) the other sessions.
                        if let Some(state) = state.upgrade() {
                            for update in updates {
                                state.broadcast_manifest(workspace, update);
                            }
                        }
                    }
                    // Only once this session is over, which this loop is not.
                    content::Verdict::Abandoned => {}
                }
            }
            outcome = async { judged.as_mut().expect("guarded").await }, if judged.is_some() => {
                judged = None;
                match outcome {
                    Judged::Held(transfer, kind) => outbox.push_back(accepted(kind, transfer)),
                    // A terminal whose judgement could not finish is not told
                    // to wait (its sender would take that as final): it is
                    // judged again a moment later, at the read the next
                    // roster brings, for as long as its sender waits.
                    Judged::Refused(transfer, UnavailableReason::GovernancePending)
                        if terminal_in.as_ref().is_some_and(|first| {
                            first.id == transfer && !first.settled && first.tries < TERMINAL_TRIES
                        }) =>
                    {
                        if let Some(first) = terminal_in.as_mut() {
                            first.tries += 1;
                        }
                        terminal_queued = true;
                        terminal_again = Some(Instant::now() + REPLY_RETRY);
                    }
                    Judged::Refused(transfer, reason) => {
                        if let Some(first) = terminal_in.as_mut()
                            && first.id == transfer
                        {
                            first.settled = true;
                        }
                        outbox.push_back(unavailable(reason, transfer));
                    }
                    Judged::Malformed => break End::Refused,
                    Judged::Committed(transfer, Some((fresh, fresh_own))) => {
                        shared.set_role(&key, serial, fresh.role());
                        haves_due = true;
                        // This side gained the right to write (promoted, or
                        // rejoined, Q66): what it held and could not send
                        // goes now. Only then; a name or a third member's
                        // change costs nothing here.
                        if !own.writes && fresh_own.writes {
                            relook = documents.keys().copied().collect();
                        }
                        read = fresh;
                        own = fresh_own;
                        replies_after = None;
                        outbox.push_back(accepted(AcceptedKind::Governance, transfer));
                        beat_at = Instant::now();
                        // Presence (W18): the peer's name may have come with it.
                        presence.refresh(&state, own.identity.clone()).await;
                    }
                    // Persisted, but this side cannot read at the new cut: a
                    // blip waits for the next roster, the answer held until
                    // then; anything else ends.
                    Judged::Committed(_, None) if local.is_live() => break End::Fenced,
                    Judged::Committed(transfer, None) => {
                        outbox.push_back(accepted(AcceptedKind::Governance, transfer));
                    }
                    // Content is judged in its own slot, never in this one.
                    Judged::Content(..) => {}
                    Judged::Ended(transfer) => {
                        let _ = publish_control(
                            &local,
                            workspace,
                            &own.identity.actor,
                            &sender,
                            &control,
                            &lifetime,
                            &accepted(AcceptedKind::Terminal, transfer),
                        )
                        .await;
                        break End::Terminal;
                    }
                }
            }
            changed = rechecks.changed(), if checking.is_none() => {
                if changed.is_err() {
                    break End::Stopped;
                }
                let update = rechecks.borrow_and_update().clone();
                match update {
                    None => {}
                    Some(Update::Leaving(leaving)) => break End::Leaving(leaving),
                    Some(Update::Roster(roster)) => {
                        if (roster.own.identity.actor.clone(), roster.own.identity.generation) != original {
                            break End::Fenced;
                        }
                        checking = Some(Box::pin(recheck(
                            state.clone(),
                            roster,
                            peer.clone(),
                            generation,
                            authority.clone(),
                        )));
                    }
                }
            }
            outcome = async { checking.as_mut().expect("guarded").await }, if checking.is_some() => {
                checking = None;
                match outcome {
                    Recheck::Keep(fresh, fresh_own) => {
                        shared.set_role(&key, serial, fresh.role());
                        let moved = fresh_own.cut != own.cut;
                        if moved {
                            beat_at = Instant::now();
                            haves_due = true;
                            // As above: only a move that gains the right to
                            // write looks again at what the peer lacks.
                            if !own.writes && fresh_own.writes {
                                relook = documents.keys().copied().collect();
                            }
                        }
                        replies_after = None;
                        read = fresh;
                        own = fresh_own;
                        // Presence (W18): the peer's name as the new cut states it.
                        if moved {
                            presence.refresh(&state, own.identity.clone()).await;
                        }
                    }
                    Recheck::Removed(fresh_own) => break End::Removed(fresh_own),
                    Recheck::Stale => {}
                    Recheck::Lost => break End::Fenced,
                }
            }
            // Presence: this device's own sources changed; the frames for the
            // peer join presence's queue (sent only once it understands).
            frames = async {
                match presence_publisher.as_mut() {
                    Some(publisher) => publisher.next().await,
                    None => std::future::pending().await,
                }
            } => {
                if let Some(publisher) = presence_publisher.as_mut() {
                    presence.queue(frames, publisher);
                }
            }
            // Presence: a frame went out, or its fence refused it. A refused
            // statement is sent again, other presence resynced, once the fence
            // may pass and a bounded number of times (W18); a fence that will
            // not return ends the session through the other slots.
            sent = async { presence_sending.as_mut().expect("guarded").await }, if presence_sending.is_some() => {
                presence_sending = None;
                presence.sent(sent.is_ok(), presence_publisher.as_mut());
            }
            // Presence: the next frame's pacing has passed.
            () = tokio::time::sleep_until(presence.send_at()), if presence_sending.is_none() && presence.waiting() => {}
        }
    };
    // Presence: the peer's carets go from this device's windows now, not
    // after the end's notices; nothing more of this side's goes out.
    drop(presence_sending);
    drop(presence_publisher);
    drop(presence);
    // A content judgement still running for this session starts nothing
    // more, and its answer is dropped with its future.
    session_over.store(true, Ordering::SeqCst);
    drop(beating);
    drop(checking);
    drop(replying);
    drop(sending);
    drop(judged);
    drop(content_judged);
    drop(preparing);
    drop(content_ready);
    // A content transfer being published stops at its next frame, so a
    // terminal that follows never has a content frame in flight beside it:
    // frames go out one transfer at a time here too. One frame is one short
    // Store turn; bounded all the same.
    if let Some(publishing) = content_sending.take() {
        content_yield.store(true, Ordering::SeqCst);
        if matches!(end, End::Removed(_) | End::Leaving(_)) {
            let _ = tokio::time::timeout(NOTICE_WAIT, publishing).await;
        }
    }
    let _ = content_peer.fence.invalidate();
    tracing::info!(
        target: "koru::collaboration",
        %workspace,
        serial,
        why = end.keyword(),
        lived_ms = began.elapsed().as_millis() as u64,
        "live session with a member ended"
    );
    // The peer said the membership is over, or misbehaved: the runtime waits
    // the longest back-off before dialing it again; a misbehaving one is
    // also refused a Begin that long.
    let told = matches!(end, End::Final | End::Refused);
    if matches!(end, End::Refused) {
        shared.misbehaved(&key);
    }
    match end {
        // The remover chose not to tell this member ([`notice`]): the
        // session ends and nothing goes out, not even the bare notice.
        End::Removed(_) if notice::untold(&shared, workspace, peer.profile) => {
            lifetime.cancel();
            transport.cancel();
        }
        End::Removed(fresh_own) => {
            // Captured again at the new cut, the placed local reader is still
            // current there and the session is still the original one. The
            // peer is sent its removal as a terminal transfer, under exactly
            // those two fences, and the session ends after its answer. A
            // peer that left needs nothing; a removal this side did not make
            // goes as the bare notice.
            let governance = fresh_own.identity.governance();
            let removal = exchange::loss(
                governance,
                TerminalMode::RecipientRemoved,
                &fresh_own.identity.actor,
                peer.profile,
                generation,
            )
            .ok()
            .flatten();
            let left = exchange::loss(
                governance,
                TerminalMode::SenderLeaves,
                &peer,
                peer.profile,
                generation,
            )
            .ok()
            .flatten()
            .is_some();
            let mut sent = false;
            // Each frame takes the state for its own turn only: the wait for
            // the answer (up to `TERMINAL_WAIT`) holds nothing of the Store.
            let publisher = TerminalPublisher::Identity {
                state: &state,
                identity: &fresh_own.identity,
                sender: &sender,
                control: &control,
                lifetime: &lifetime,
            };
            if let Some(loss) = removal
                && let Ok((transfer, frames)) = exchange::terminal_frames(
                    governance,
                    TerminalMode::RecipientRemoved,
                    peer.profile,
                    generation,
                    loss,
                )
            {
                let mut published = true;
                for frame in &frames {
                    if publisher.publish(frame).await.is_err() {
                        published = false;
                        break;
                    }
                }
                if published {
                    sent = true;
                    let _answered = answered(&mut transport, transfer, &frames, &publisher).await;
                    #[cfg(test)]
                    if _answered {
                        shared
                            .hooks
                            .terminals_accepted
                            .fetch_add(1, Ordering::SeqCst);
                    }
                }
            } else if !left
                && let Ok(notice) = (Frame::Unavailable {
                    reason: UnavailableReason::AuthorityChanged,
                    transfer: None,
                })
                .encode()
            {
                sent = publisher.publish(&notice).await.is_ok();
            }
            #[cfg(test)]
            if sent {
                shared.hooks.notices.fetch_add(1, Ordering::SeqCst);
            }
            if sent || left {
                linger(&mut transport, &lifetime).await;
            } else {
                lifetime.cancel();
                transport.cancel();
            }
        }
        End::Leaving(leaving) => {
            // This side's own Leave: the peer is sent it as a terminal
            // transfer, under the session and the local authority's verdict
            // on this side's binding, then the session ends.
            if let Ok((transfer, frames)) = exchange::terminal_frames(
                &leaving.governance,
                TerminalMode::SenderLeaves,
                original.0.profile,
                original.1,
                leaving.loss,
            ) {
                let publisher = TerminalPublisher::Control {
                    local: &local,
                    workspace,
                    own: &original.0,
                    sender: &sender,
                    control: &control,
                    lifetime: &lifetime,
                };
                let mut published = true;
                for frame in &frames {
                    if publisher.publish(frame).await.is_err() {
                        published = false;
                        break;
                    }
                }
                if published {
                    let _answered = answered(&mut transport, transfer, &frames, &publisher).await;
                    #[cfg(test)]
                    if _answered {
                        shared
                            .hooks
                            .terminals_accepted
                            .fetch_add(1, Ordering::SeqCst);
                    }
                }
            }
            linger(&mut transport, &lifetime).await;
        }
        End::Terminal => linger(&mut transport, &lifetime).await,
        End::Final => {
            #[cfg(test)]
            shared.hooks.finals.fetch_add(1, Ordering::SeqCst);
            linger(&mut transport, &lifetime).await;
        }
        _ => {
            #[cfg(test)]
            if matches!(end, End::Silent) {
                shared.hooks.silenced.fetch_add(1, Ordering::SeqCst);
            }
            lifetime.cancel();
            transport.cancel();
        }
    }
    drop(read);
    drop(authority);
    let drained = lifetime.clone();
    let _ = tokio::task::spawn_blocking(move || drained.drain()).await;
    (key, serial, told)
}

/// Whether a fence's refusal may pass: the cut moved (the next roster
/// replaces the read), or the local authority is between control sessions.
fn passing(error: &Error, local: &LocalAuthority) -> bool {
    error.code() == Code::IdempotencyConflict || !local.is_live()
}

fn unavailable(reason: UnavailableReason, transfer: TransferId) -> Vec<u8> {
    Frame::Unavailable {
        reason,
        transfer: Some(transfer),
    }
    .encode()
    .unwrap_or_default()
}

fn accepted(kind: AcceptedKind, transfer: TransferId) -> Vec<u8> {
    Frame::Accepted { kind, transfer }
        .encode()
        .unwrap_or_default()
}

/// One outgoing attempt, after its wait. The runtime owns the lifetime and
/// `cancel`: when it lets go (stop, a removed member, a lost registration)
/// the attempt ends at once, its dial and signer wait included.
pub(in crate::daemon) async fn attempt(
    state: Arc<AppState>,
    local: Arc<LocalAuthority>,
    shared: Arc<Shared>,
    work: Initiate,
    attempt: usize,
    lifetime: Arc<authority::Lifetime>,
    mut cancel: tokio::sync::watch::Receiver<bool>,
) -> (Initiate, usize, std::result::Result<Ready, Failure>) {
    let wait = ATTEMPTS.get(attempt).copied().unwrap_or(0);
    let result = {
        let run = async {
            if wait != 0 {
                tokio::time::sleep(Duration::from_millis(wait)).await;
            }
            if lifetime.check().is_err() {
                return Err(Failure::Refused);
            }
            let deadline = Instant::now() + DEADLINE;
            initiate(state, local, &shared, &work, deadline, lifetime.clone()).await
        };
        tokio::select! {
            result = run => result,
            _ = cancel.wait_for(|cancelled| *cancelled) => Err(Failure::Refused),
        }
    };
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

/// Test-only ways to make a side misbehave, pause or stay manual, and to
/// count what it did.
#[cfg(test)]
#[derive(Default)]
pub(in crate::daemon) struct Hooks {
    pub(in crate::daemon) admitted: std::sync::atomic::AtomicUsize,
    /// Outgoing requests that reached Ready, and that ended without it.
    pub(in crate::daemon) dial_ready: std::sync::atomic::AtomicUsize,
    pub(in crate::daemon) dial_failed: std::sync::atomic::AtomicUsize,
    /// Captures (each one Store turn and one projection), and scans taken.
    pub(in crate::daemon) captures: std::sync::atomic::AtomicUsize,
    pub(in crate::daemon) scans: std::sync::atomic::AtomicUsize,
    /// The most live handshakes ever in progress at once, and Begins refused
    /// before any Store turn (not a member, or no place free).
    pub(in crate::daemon) most_handshakes: std::sync::atomic::AtomicUsize,
    /// The most live signatures ever in flight at once, and final notices
    /// received.
    pub(in crate::daemon) most_signing: std::sync::atomic::AtomicUsize,
    pub(in crate::daemon) finals: std::sync::atomic::AtomicUsize,
    /// Frames decoded after Ready; transfers sent, accepted (persisted),
    /// refused; terminals this side sent that the peer accepted.
    pub(in crate::daemon) decoded: std::sync::atomic::AtomicUsize,
    pub(in crate::daemon) transfers_sent: std::sync::atomic::AtomicUsize,
    pub(in crate::daemon) transfers_accepted: std::sync::atomic::AtomicUsize,
    pub(in crate::daemon) transfers_refused: std::sync::atomic::AtomicUsize,
    pub(in crate::daemon) terminals_accepted: std::sync::atomic::AtomicUsize,
    /// The longest back-off, shortened.
    pub(in crate::daemon) longest_backoff: Mutex<Option<Duration>>,
    /// The longest single Store turn a scan took, and the turns it took.
    pub(in crate::daemon) longest_turn: Mutex<Duration>,
    pub(in crate::daemon) longest_turn_kind: Mutex<&'static str>,
    /// Store turns that looked at one workspace's file.
    pub(in crate::daemon) file_turns: std::sync::atomic::AtomicUsize,
    pub(in crate::daemon) refused_early: std::sync::atomic::AtomicUsize,
    /// Heartbeats sent, final notices sent, sessions ended for silence.
    pub(in crate::daemon) beats: std::sync::atomic::AtomicUsize,
    pub(in crate::daemon) notices: std::sync::atomic::AtomicUsize,
    /// Answers published after Ready (each one Store turn).
    pub(in crate::daemon) replies: std::sync::atomic::AtomicUsize,
    /// Content transfers sent, accepted (committed), refused; kind 2
    /// headers answered unsupported.
    pub(in crate::daemon) content_sent: std::sync::atomic::AtomicUsize,
    /// Documents looked at again because this side gained the right to
    /// write.
    pub(in crate::daemon) relooks: std::sync::atomic::AtomicUsize,
    pub(in crate::daemon) content_accepted: std::sync::atomic::AtomicUsize,
    pub(in crate::daemon) content_refused: std::sync::atomic::AtomicUsize,
    pub(in crate::daemon) unsupported: std::sync::atomic::AtomicUsize,
    pub(in crate::daemon) silenced: std::sync::atomic::AtomicUsize,
    /// Content judgements started, and running now (their blocking work).
    pub(in crate::daemon) content_judgements: std::sync::atomic::AtomicUsize,
    pub(in crate::daemon) content_judging: std::sync::atomic::AtomicUsize,
    /// Times content's receiver back-off grew; whole snapshots judged.
    pub(in crate::daemon) content_backoffs: std::sync::atomic::AtomicUsize,
    pub(in crate::daemon) snapshots_judged: std::sync::atomic::AtomicUsize,
    /// A smaller content budget: its size and its time to refill from empty.
    pub(in crate::daemon) content_budget: Mutex<Option<(u64, Duration)>>,
    /// A shorter role wait.
    pub(in crate::daemon) role_wait: Mutex<Option<Duration>>,
    /// Content transfers that gave way to membership between two frames.
    pub(in crate::daemon) content_gave_way: std::sync::atomic::AtomicUsize,
    /// A pause before each frame of an outgoing content transfer.
    pub(in crate::daemon) content_frame_pause: Mutex<Option<Duration>>,
    /// Terminal commits to fail as if the stored position had moved.
    pub(in crate::daemon) terminal_conflicts: std::sync::atomic::AtomicUsize,
    /// The last known-endpoint set supplied to the channel.
    pub(in crate::daemon) known: Mutex<Option<Vec<koru_device::ReplicationEndpointId>>>,
    /// Never dial on this side's own: only requests by hand.
    pub(in crate::daemon) manual: std::sync::atomic::AtomicBool,
    /// A shorter candidate grace.
    pub(in crate::daemon) grace: Mutex<Option<Duration>>,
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

pub(in crate::daemon) mod notice;

#[cfg(test)]
mod tests;
