// SPDX-License-Identifier: MPL-2.0

//! The signer family (kinds 16 and 17): the Store obtains a signature made
//! with this device's identity key, which only the Agent holds, over a
//! membership record — a governance genesis, a governance fact, or a
//! workspace claim proof. Collaboration W2.
//!
//! **The Agent decides what it signs; it is not a signing oracle.** For each
//! purpose it accepts only input that is, structurally, that purpose's
//! canonical form, as the record's own encoder writes it: the bytes are
//! decoded and encoded again by `koru-store-core` (genesis, fact) or the
//! admission code (the claim's request), and anything that does not come back
//! byte for byte refuses ([`check_input`]). The acting identity must be this
//! device, speaking for a Profile it anchors now, with exactly the binding
//! evidence id it publishes for that Profile; a genesis must be for a
//! workspace this device's creation journal sealed ([`Anchors`]). Every
//! refusal is typed ([`Refusal`]) and is decided before the key is touched,
//! and the signature is made under the Agent's own guard on what it publishes
//! ([`Anchors::while_published`]), so a withdrawal that returned cannot be
//! followed by a signature.
//!
//! | Purpose | Input in the request | Signed bytes (domain) |
//! | --- | --- | --- |
//! | [`Purpose::Genesis`] | the signed bytes | `SignedGenesis::signing_bytes` (`koru:workspace-governance:genesis:v1\0`, `v2`, `v3`) |
//! | [`Purpose::Fact`] | the signed bytes | `SignedFact::signing_bytes` (`koru:workspace-governance:fact:v1\0`) |
//! | [`Purpose::ClaimProof`] | `Request::canonical` ‖ inviter endpoint id (32) ‖ session binding (32) | `claim_proof::message`, built by the Agent (`koru:workspace-claim-proof:v1\0`) |
//! | [`Purpose::MemberReadProof`] | full canonical member-read context | parsed/rebuilt `member_read_proof::Context::message` (`koru:workspace-member-read-proof:v1\0`),278 bytes |
//!
//! **Frames.** Request (16, gateway to Agent), the frame id being the request
//! id: one purpose byte (1 genesis, 2 fact, 3 claim proof, 4 member read), the acting
//! identity (Profile 16 bytes, device 16, binding evidence id 32), then the
//! input, 1 to [`MAX_MESSAGE`] bytes. Reply (17, Agent to gateway), same id:
//! `0` and the 64-byte signature, or `1` and one [`Refusal`] code byte.
//!
//! **Bounded and independent of creation.** The gateway keeps at most
//! [`CAPACITY`] requests in flight per Link, in its own table — never one of
//! creation's 32 slots — and a full table refuses at once
//! ([`SignError::Busy`]); nothing queues. Each request waits at most
//! [`DEADLINE`]. A caller that stops waiting (its deadline, a dropped future)
//! takes its entry with it, so its slot is free at once; a reply that arrives
//! for an entry that is gone is dropped — it never closes the Link and, ids
//! never being reused, never reaches a later request. A closed Link ends every
//! wait with [`SignError::Closed`]. On the Agent, at most [`CAPACITY`]
//! decisions run at a time across every Link of the process, each on a
//! blocking task; a request beyond that is refused ([`Refusal::Busy`]).
//! Replies are never dropped for a full lane, and each request holds one of
//! [`REPLY_PLACES`] per Link until its reply is in the lane: a peer that
//! sends requests and never reads its replies runs out and loses the Link,
//! instead of growing the Agent's tasks without bound.
//!
//! A cancelled request's slot is freed before the Agent answers, unlike
//! creation's: there is nothing durable to replay, the Agent's own bound
//! keeps its work finite, and a signature nobody waits for is discarded.
use super::*;
use koru_device::collaboration::claim_proof;
use koru_device::collaboration::member_read_proof;
use koru_store_core::admission::Target;
use koru_store_core::collaboration::{
    Actor, BindingEvidenceId, FactBody, GenesisBody, SignedFact, SignedGenesis,
};
use koru_store_core::profile_units::binding::DeviceIdentity;
use koru_store_core::{ProfileId, WorkspaceId};

/// Requests one Link may have in flight from the gateway, and decisions the
/// Agent runs at once. Signing is rare — one genesis per first share, one
/// fact per membership change, one proof per join — and each takes
/// milliseconds; more than four at once means a stuck Agent or a runaway
/// caller, and the answer to either is a refusal, not a queue.
pub const CAPACITY: usize = 4;

/// How long the gateway waits for one answer. The work is a trust-view read,
/// a journal lookup and one Ed25519 signature. Ten seconds keeps a signing
/// step well inside the 30-second deadline the desktop client puts on a Store
/// request, with room for the preparation and commit around it (Q39's
/// reasoning for creation).
pub const DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// The largest input accepted. Below the control frame's 64 KiB so the
/// request header fits and the Agent's own bound is real; a genesis or fact
/// with two 4 KiB appearance tokens in their worst JSON escaping fits.
pub const MAX_MESSAGE: usize = 60 * 1024;

const HEADER: usize = 1 + 16 + 16 + 32;
const SIGNED: u8 = 0;
const REFUSED: u8 = 1;
/// A claim's input after the canonical request: inviter endpoint id, session
/// binding.
const EXCHANGE: usize = 32 + 32;

/// What a signature is for. Each has exactly one canonical signing input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Genesis,
    Fact,
    ClaimProof,
    MemberReadProof,
}

impl Purpose {
    pub const ALL: [Self; 4] = [
        Self::Genesis,
        Self::Fact,
        Self::ClaimProof,
        Self::MemberReadProof,
    ];

    fn code(self) -> u8 {
        match self {
            Self::Genesis => 1,
            Self::Fact => 2,
            Self::ClaimProof => 3,
            Self::MemberReadProof => 4,
        }
    }

    fn parse(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Genesis),
            2 => Some(Self::Fact),
            3 => Some(Self::ClaimProof),
            4 => Some(Self::MemberReadProof),
            _ => None,
        }
    }
}

/// Why the Agent did not sign. Closed tokens only: nothing about the request
/// or the device crosses back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// No signer here, its identity cannot be read, or its key is not the
    /// identity's.
    Unavailable,
    /// The Agent is already deciding [`CAPACITY`] requests.
    Busy,
    /// The input is longer than [`MAX_MESSAGE`].
    TooLarge,
    /// A purpose code this build does not know.
    UnknownPurpose,
    /// Not the purpose's canonical input, nor any other purpose's.
    Malformed,
    /// The canonical input of another purpose.
    WrongPurpose,
    /// The acting identity in the request is not the one the bytes name (for
    /// a claim proof: its Profile is not the claimant).
    ActorMismatch,
    /// The actor names another device.
    NotThisDevice,
    /// This device does not anchor the Profile now: never did, or its binding
    /// was withdrawn.
    NotAnchored,
    /// The Profile is anchored, with another binding evidence id.
    BindingMismatch,
    /// A genesis for a workspace this device's creation journal never sealed
    /// under its current identity.
    NotSealedHere,
}

impl Refusal {
    const ALL: [Self; 11] = [
        Self::Unavailable,
        Self::Busy,
        Self::TooLarge,
        Self::UnknownPurpose,
        Self::Malformed,
        Self::WrongPurpose,
        Self::ActorMismatch,
        Self::NotThisDevice,
        Self::NotAnchored,
        Self::BindingMismatch,
        Self::NotSealedHere,
    ];

    fn code(self) -> u8 {
        match self {
            Self::Unavailable => 1,
            Self::Busy => 2,
            Self::TooLarge => 3,
            Self::UnknownPurpose => 4,
            Self::Malformed => 5,
            Self::WrongPurpose => 6,
            Self::ActorMismatch => 7,
            Self::NotThisDevice => 8,
            Self::NotAnchored => 9,
            Self::BindingMismatch => 10,
            Self::NotSealedHere => 11,
        }
    }

    fn parse(code: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|refusal| refusal.code() == code)
    }
}

/// How a signing request ended on the gateway side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignError {
    /// The Agent decided not to sign, or the request was refused before it
    /// was sent ([`Refusal::TooLarge`]).
    Refused(Refusal),
    /// This Link already has [`CAPACITY`] requests in flight.
    Busy,
    /// No answer within [`DEADLINE`].
    TimedOut,
    /// The Link is closed, or closed while the request waited.
    Closed,
    /// Not a gateway Link, the control lane refused the request, or the
    /// answer was not a well-formed reply.
    Unavailable,
}

/// Agent-owned facts the decision needs. Called only on a blocking task.
pub trait Anchors: Send + Sync {
    /// This device's current identity: device id, signing key, endpoint.
    fn identity(&self) -> std::result::Result<DeviceIdentity, Refusal>;
    /// The binding evidence id this device publishes now for `profile`, if
    /// it anchors that Profile now; `None` otherwise. May read slowly.
    fn published(
        &self,
        profile: ProfileId,
    ) -> std::result::Result<Option<BindingEvidenceId>, Refusal>;
    /// Whether this device's creation journal holds a creation seal its
    /// current identity issued for `workspace`.
    fn sealed(&self, workspace: WorkspaceId) -> std::result::Result<bool, Refusal>;
    /// Run `sign` only if `profile` is still published with exactly
    /// `evidence`, holding the guard every withdrawal takes exclusively, so
    /// a withdrawal that has returned is never followed by a signature. Fast:
    /// no read that can be slow happens under the guard.
    fn while_published(
        &self,
        profile: ProfileId,
        evidence: BindingEvidenceId,
        sign: &mut dyn FnMut() -> [u8; 64],
    ) -> std::result::Result<[u8; 64], Refusal>;
}

/// The identity key. A trait so a test can see whether it was used.
pub trait RecordKey: Send + Sync {
    fn public_key(&self) -> [u8; 32];
    fn sign(&self, message: &[u8]) -> [u8; 64];
}

impl RecordKey for koru_device::DeviceSigningKey {
    fn public_key(&self) -> [u8; 32] {
        *koru_device::DeviceSigningKey::public_key(self).as_bytes()
    }
    fn sign(&self, message: &[u8]) -> [u8; 64] {
        *self.sign_message(message).as_bytes()
    }
}

/// Construct once for the Agent's loaded identity and share across every
/// Link: the decision bound is process-wide, so a replaced Link cannot add
/// work beside the old one's.
pub struct SignerHandle {
    anchors: Arc<dyn Anchors>,
    key: Arc<dyn RecordKey>,
    available: Arc<tokio::sync::Semaphore>,
}

impl SignerHandle {
    pub fn new(anchors: Arc<dyn Anchors>, key: Arc<dyn RecordKey>) -> Self {
        Self {
            anchors,
            key,
            available: Arc::new(tokio::sync::Semaphore::new(CAPACITY)),
        }
    }

    /// The whole decision, then the signature. Synchronous; the bridge runs
    /// it only on a blocking task. The key is used last, only when every
    /// check passed, and under the Agent's publication guard.
    pub fn decide(
        &self,
        purpose: Purpose,
        actor: &Actor,
        input: &[u8],
    ) -> std::result::Result<[u8; 64], Refusal> {
        let checked = check_input(purpose, actor, input)?;
        let identity = self.anchors.identity()?;
        if identity.public_key != self.key.public_key() {
            return Err(Refusal::Unavailable);
        }
        if actor.device != identity.device {
            return Err(Refusal::NotThisDevice);
        }
        if checked
            .claimant_endpoint
            .is_some_and(|endpoint| endpoint != identity.endpoint)
        {
            return Err(Refusal::NotThisDevice);
        }
        let evidence = match self.anchors.published(actor.profile)? {
            None => return Err(Refusal::NotAnchored),
            Some(evidence) if evidence != actor.binding => return Err(Refusal::BindingMismatch),
            Some(evidence) => evidence,
        };
        if let Some(workspace) = checked.genesis_workspace
            && !self.anchors.sealed(workspace)?
        {
            return Err(Refusal::NotSealedHere);
        }
        let key = &self.key;
        let message = checked.message;
        self.anchors
            .while_published(actor.profile, evidence, &mut || key.sign(&message))
    }
}

/// What [`check_input`] found: the exact bytes to sign and, for a genesis,
/// the workspace it activates.
#[derive(Debug, PartialEq, Eq)]
pub struct Checked {
    pub message: Vec<u8>,
    pub genesis_workspace: Option<WorkspaceId>,
    pub claimant_endpoint: Option<[u8; 32]>,
}

/// The structural half of the decision, pure: `input` is exactly `purpose`'s
/// canonical input, within [`MAX_MESSAGE`], and names `actor` as the acting
/// identity. Returns the bytes to sign: the input itself for a genesis or a
/// fact, the claim-proof message the Agent builds for a claim. Input that is
/// another purpose's refuses as [`Refusal::WrongPurpose`]; no input is
/// accepted under two purposes, because each parse is checked by encoding
/// again and the encoders' domains differ.
pub fn check_input(
    purpose: Purpose,
    actor: &Actor,
    input: &[u8],
) -> std::result::Result<Checked, Refusal> {
    if input.len() > MAX_MESSAGE {
        return Err(Refusal::TooLarge);
    }
    let Some(parsed) = parse(purpose, input) else {
        let other = Purpose::ALL
            .into_iter()
            .any(|other| other != purpose && parse(other, input).is_some());
        return Err(if other {
            Refusal::WrongPurpose
        } else {
            Refusal::Malformed
        });
    };
    match parsed {
        Parsed::Genesis(body) if body.basis.actor == *actor => Ok(Checked {
            message: input.to_vec(),
            genesis_workspace: Some(body.basis.workspace),
            claimant_endpoint: None,
        }),
        Parsed::Fact(body) if body.actor == *actor => Ok(Checked {
            message: input.to_vec(),
            genesis_workspace: None,
            claimant_endpoint: None,
        }),
        Parsed::Claim {
            request,
            inviter,
            session,
        } => {
            // Workspace admission is the only claim this device proves; a
            // Conversation claim has no adapter (workspace-admission brief).
            // An all-zero session binding is not a session.
            if !matches!(request.invitation.target, Target::Workspace(_)) || session == [0; 32] {
                return Err(Refusal::Malformed);
            }
            if request.claimant != actor.profile {
                return Err(Refusal::ActorMismatch);
            }
            let message = claim_proof::message(&request, actor, &inviter, &session)
                .map_err(|_| Refusal::Malformed)?;
            Ok(Checked {
                message,
                genesis_workspace: None,
                claimant_endpoint: None,
            })
        }
        Parsed::MemberRead(context) if context.actor == *actor => Ok(Checked {
            message: context.message().map_err(|_| Refusal::Malformed)?,
            genesis_workspace: None,
            claimant_endpoint: Some(context.claimant_endpoint),
        }),
        Parsed::MemberRead(_) => Err(Refusal::ActorMismatch),
        Parsed::Genesis(_) | Parsed::Fact(_) => Err(Refusal::ActorMismatch),
    }
}

enum Parsed {
    MemberRead(Box<member_read_proof::Context>),
    Genesis(Box<GenesisBody>),
    Fact(Box<FactBody>),
    Claim {
        request: Box<koru_store_core::admission::Request>,
        inviter: [u8; 32],
        session: [u8; 32],
    },
}

fn parse(purpose: Purpose, input: &[u8]) -> Option<Parsed> {
    match purpose {
        Purpose::MemberReadProof => member_read_proof::Context::decode(input)
            .ok()
            .map(|context| Parsed::MemberRead(Box::new(context))),
        Purpose::Genesis => {
            let body: GenesisBody = serde_json::from_slice(json_after_domain(input)?).ok()?;
            (SignedGenesis::signing_bytes(&body).ok()? == input)
                .then(|| Parsed::Genesis(Box::new(body)))
        }
        Purpose::Fact => {
            let body: FactBody = serde_json::from_slice(json_after_domain(input)?).ok()?;
            (SignedFact::signing_bytes(&body).ok()? == input).then(|| Parsed::Fact(Box::new(body)))
        }
        Purpose::ClaimProof => {
            let split = input.len().checked_sub(EXCHANGE)?;
            let (request, exchange) = input.split_at(split);
            let request = claim_proof::decode(request).ok()?;
            Some(Parsed::Claim {
                request: Box::new(request),
                inviter: exchange[..32].try_into().ok()?,
                session: exchange[32..].try_into().ok()?,
            })
        }
    }
}

/// Governance signing inputs are a NUL-terminated domain and then JSON, in
/// which a raw NUL cannot occur. Which domain is right is the encoder's to
/// say when the body is encoded again.
fn json_after_domain(message: &[u8]) -> Option<&[u8]> {
    let end = message.iter().position(|byte| *byte == 0)?;
    Some(&message[end + 1..])
}

type Answer = std::result::Result<[u8; 64], SignError>;

struct Waiting {
    next: u64,
    calls: HashMap<u64, oneshot::Sender<Answer>>,
}

pub(super) struct State {
    /// Gateway side: the requests in flight, at most [`CAPACITY`].
    waiting: Mutex<Waiting>,
    /// Agent side: the signer this Link answers with, if any.
    handle: Option<Arc<SignerHandle>>,
    /// Agent side: requests being answered ([`REPLY_PLACES`]).
    pub(super) places: collaborator::Places,
    /// Gateway side: replies that found nobody waiting, for the tests.
    #[cfg(test)]
    pub(super) dropped: std::sync::atomic::AtomicUsize,
}

impl State {
    pub(super) fn new(handle: Option<Arc<SignerHandle>>) -> Self {
        Self {
            waiting: Mutex::new(Waiting {
                next: 1,
                calls: HashMap::new(),
            }),
            handle,
            places: collaborator::Places::new(REPLY_PLACES),
            #[cfg(test)]
            dropped: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Part of every close: every waiting caller gets [`SignError::Closed`].
    pub(super) fn close(&self) {
        let calls = std::mem::take(
            &mut self
                .waiting
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .calls,
        );
        for (_, caller) in calls {
            let _ = caller.send(Err(SignError::Closed));
        }
    }

    #[cfg(test)]
    pub(super) fn in_flight(&self) -> usize {
        self.waiting
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .calls
            .len()
    }
}

/// Removes its request's entry however the wait ends.
struct PendingSign<'a> {
    core: &'a Core,
    id: u64,
}

impl Drop for PendingSign<'_> {
    fn drop(&mut self) {
        self.core
            .signer
            .waiting
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .calls
            .remove(&self.id);
    }
}

impl Link {
    /// Ask the Agent to sign for `purpose`, acting as `actor`. `message` is
    /// the purpose's input (the module's table): the signed bytes for a
    /// genesis or a fact; for a claim proof the request's canonical bytes,
    /// the inviter's endpoint id and the session binding, from which the
    /// Agent builds what it signs. Gateway side only. The answer is the
    /// Agent's: a signature, or why not. The caller verifies the signature;
    /// the Link does not know the key.
    pub async fn sign_record(&self, purpose: Purpose, actor: &Actor, message: &[u8]) -> Answer {
        self.sign_within(purpose, actor, message, DEADLINE).await
    }

    /// [`Self::sign_record`] with its deadline named, so a test can watch a
    /// lost reply time out without waiting the production ten seconds.
    async fn sign_within(
        &self,
        purpose: Purpose,
        actor: &Actor,
        message: &[u8],
        deadline: std::time::Duration,
    ) -> Answer {
        let core = self.core.as_ref();
        if core.side != Side::Gateway {
            return Err(SignError::Unavailable);
        }
        if message.len() > MAX_MESSAGE {
            return Err(SignError::Refused(Refusal::TooLarge));
        }
        let mut body = Vec::with_capacity(HEADER + message.len());
        body.push(purpose.code());
        body.extend_from_slice(actor.profile.as_uuid().as_bytes());
        body.extend_from_slice(&actor.device);
        body.extend_from_slice(&actor.binding.0);
        body.extend_from_slice(message);
        let (answer, receiver) = oneshot::channel();
        let id = {
            let mut waiting = core
                .signer
                .waiting
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            // Under the lock `close` clears: a request either sees the close
            // or is cleared by it.
            if core.closed.load(Ordering::Acquire) {
                return Err(SignError::Closed);
            }
            if waiting.calls.len() >= CAPACITY {
                return Err(SignError::Busy);
            }
            let id = waiting.next;
            waiting.next = id.checked_add(1).ok_or(SignError::Unavailable)?;
            waiting.calls.insert(id, answer);
            id
        };
        let _pending = PendingSign { core, id };
        if core
            .control
            .try_send(WireFrame {
                kind: Kind::SignerRequest,
                session_id: id,
                body,
            })
            .is_err()
        {
            return Err(if core.closed.load(Ordering::Acquire) {
                SignError::Closed
            } else {
                SignError::Unavailable
            });
        }
        match tokio::time::timeout(deadline, receiver).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => Err(SignError::Closed),
            Err(_) => Err(SignError::TimedOut),
        }
    }
}

pub(super) fn dispatch(
    core: &Arc<Core>,
    frame: WireFrame,
) -> std::result::Result<(), &'static str> {
    match (core.side, frame.kind) {
        (Side::Agent, Kind::SignerRequest) => {
            request(core, frame);
            Ok(())
        }
        (Side::Gateway, Kind::SignerReply) => {
            reply(core, frame);
            Ok(())
        }
        _ => Err("wrong signer frame direction"),
    }
}

/// Requests one Link may have being answered by the Agent, from arrival
/// until the reply is in the control lane. The gateway keeps at most
/// [`CAPACITY`] in flight, so an honest gateway never needs more than that;
/// twice it leaves room for a caller that gave up and asked again.
pub const REPLY_PLACES: usize = 2 * CAPACITY;

/// Agent side. Never waits: a refusal that needs no decision is answered at
/// once; a decision runs on a blocking task under the process-wide bound.
/// Every request holds one of [`REPLY_PLACES`] until its reply is in the
/// lane; a peer that has taken them all is not reading its replies, and the
/// Link closes rather than the Agent growing a task per request.
fn request(core: &Arc<Core>, frame: WireFrame) {
    let id = frame.session_id;
    let Some(place) = core.signer.places.take() else {
        tracing::warn!("bridge signer: replies are not being read; closing the Link");
        close(core);
        return;
    };
    let Some(handle) = core.signer.handle.clone() else {
        tracing::warn!("bridge signer: this Agent has no signer; refused as unavailable");
        send_reply(core, id, Err(Refusal::Unavailable), place);
        return;
    };
    if frame.body.len() <= HEADER {
        send_reply(core, id, Err(Refusal::Malformed), place);
        return;
    }
    let Some(purpose) = Purpose::parse(frame.body[0]) else {
        send_reply(core, id, Err(Refusal::UnknownPurpose), place);
        return;
    };
    let field = |range: std::ops::Range<usize>| &frame.body[range];
    let actor = Actor {
        profile: ProfileId::from_uuid(uuid::Uuid::from_slice(field(1..17)).expect("sixteen bytes")),
        device: field(17..33).try_into().expect("sixteen bytes"),
        binding: BindingEvidenceId(field(33..65).try_into().expect("thirty-two bytes")),
    };
    let input = frame.body[HEADER..].to_vec();
    if input.len() > MAX_MESSAGE {
        send_reply(core, id, Err(Refusal::TooLarge), place);
        return;
    }
    let Ok(permit) = handle.available.clone().try_acquire_owned() else {
        send_reply(core, id, Err(Refusal::Busy), place);
        return;
    };
    let reply_core = Arc::clone(core);
    let task = core.runtime.spawn(async move {
        // The blocking closure owns the permit, so a close that aborts this
        // task still holds the bound until the decision returns.
        let answer = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            handle.decide(purpose, &actor, &input)
        })
        .await
        .unwrap_or(Err(Refusal::Unavailable));
        // The Agent's own log says why it did not sign. The Store only learns
        // the closed token, and a person only that it failed; without this
        // line a refusal that repeats for ever leaves nothing to read. No
        // request bytes and no identity: the purpose and the token only.
        if let Err(refusal) = answer {
            tracing::warn!(?purpose, ?refusal, "bridge signer: the Agent did not sign");
        }
        if !reply_core.closed.load(Ordering::Acquire) {
            send_reply(&reply_core, id, answer, place);
        }
    });
    register_task(core, task.abort_handle());
}

fn send_reply(
    core: &Arc<Core>,
    id: u64,
    answer: std::result::Result<[u8; 64], Refusal>,
    place: collaborator::Place,
) {
    let body = match answer {
        Ok(signature) => [&[SIGNED][..], &signature].concat(),
        Err(refusal) => vec![REFUSED, refusal.code()],
    };
    collaborator::send_holding(
        core,
        WireFrame {
            kind: Kind::SignerReply,
            session_id: id,
            body,
        },
        place,
    );
}

/// Gateway side. A reply nobody waits for (its caller timed out or was
/// cancelled) is dropped: never a protocol error, never a later caller's.
fn reply(core: &Arc<Core>, frame: WireFrame) {
    let Some(caller) = core
        .signer
        .waiting
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .calls
        .remove(&frame.session_id)
    else {
        tracing::debug!(
            id = frame.session_id,
            "bridge signer: a reply arrived for a request nobody waits for"
        );
        #[cfg(test)]
        core.signer.dropped.fetch_add(1, Ordering::SeqCst);
        return;
    };
    let answer = match frame.body.as_slice() {
        [SIGNED, signature @ ..] => signature.try_into().map_err(|_| SignError::Unavailable),
        [REFUSED, code] => Err(Refusal::parse(*code)
            .map(SignError::Refused)
            .unwrap_or(SignError::Unavailable)),
        _ => Err(SignError::Unavailable),
    };
    let _ = caller.send(answer);
}

#[cfg(test)]
mod tests;
