// SPDX-License-Identifier: MPL-2.0

//! The signer family (kinds 16 and 17): the Store obtains a signature made
//! with this device's identity key, which only the Agent holds, over a
//! membership record — a governance genesis, a governance fact, or an
//! admission claim proof. Collaboration W2.
//!
//! **The Agent decides what it signs; it is not a signing oracle.** For each
//! purpose it accepts only bytes that are, structurally, that purpose's
//! canonical signing input, as the record's own encoder writes it: the bytes
//! are decoded and encoded again by `koru-store-core` (genesis, fact) or the
//! admission code (claim proof), and anything that does not come back byte
//! for byte refuses ([`check_input`]). The acting identity must be this
//! device, speaking for a Profile it anchors now, with exactly the binding
//! evidence id it publishes for that Profile ([`Anchors`]). Every refusal is
//! typed ([`Refusal`]) and is decided before the key is touched.
//!
//! | Purpose | Signed bytes (domain) |
//! | --- | --- |
//! | [`Purpose::Genesis`] | `SignedGenesis::signing_bytes` (`koru:workspace-governance:genesis:v1\0`, `v2`, `v3`) |
//! | [`Purpose::Fact`] | `SignedFact::signing_bytes` (`koru:workspace-governance:fact:v1\0`) |
//! | [`Purpose::ClaimProof`] | `admission::Request::canonical` (`koru:admission-request:v1\0`), Workspace targets only |
//!
//! **Frames.** Request (16, gateway to Agent), the frame id being the request
//! id: one purpose byte (1 genesis, 2 fact, 3 claim proof), the acting
//! identity (Profile 16 bytes, device 16, binding evidence id 32), then the
//! message, 1 to [`MAX_MESSAGE`] bytes. Reply (17, Agent to gateway), same id:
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
//! blocking task; a request beyond that is refused ([`Refusal::Busy`]), and
//! replies are sent reliably (never dropped for a full lane).
//!
//! A cancelled request's slot is freed before the Agent answers, unlike
//! creation's: there is nothing durable to replay, the Agent's own bound
//! keeps its work finite, and a signature nobody waits for is discarded.
use super::*;
use koru_device::collaboration::claim_proof;
use koru_store_core::ProfileId;
use koru_store_core::admission::Target;
use koru_store_core::collaboration::{
    Actor, BindingEvidenceId, FactBody, GenesisBody, SignedFact, SignedGenesis,
};
use koru_store_core::profile_units::binding::DeviceIdentity;

/// Requests one Link may have in flight from the gateway, and decisions the
/// Agent runs at once. Signing is rare — one genesis per first share, one
/// fact per membership change, one proof per join — and each takes
/// milliseconds; more than four at once means a stuck Agent or a runaway
/// caller, and the answer to either is a refusal, not a queue.
pub const CAPACITY: usize = 4;

/// How long the gateway waits for one answer. The work is a trust-view read
/// and one Ed25519 signature. Ten seconds keeps a signing step well inside the
/// 30-second deadline the desktop client puts on a Store request, with room
/// for the preparation and commit around it (Q39's reasoning for creation).
pub const DEADLINE: std::time::Duration = std::time::Duration::from_secs(10);

/// The largest message accepted for signing. Below the control frame's 64 KiB
/// so the request header fits and the Agent's own bound is real; a genesis or
/// fact with two 4 KiB appearance tokens in their worst JSON escaping fits.
pub const MAX_MESSAGE: usize = 60 * 1024;

const HEADER: usize = 1 + 16 + 16 + 32;
const SIGNED: u8 = 0;
const REFUSED: u8 = 1;

/// What a signature is for. Each has exactly one canonical signing input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Genesis,
    Fact,
    ClaimProof,
}

impl Purpose {
    pub const ALL: [Self; 3] = [Self::Genesis, Self::Fact, Self::ClaimProof];

    fn code(self) -> u8 {
        match self {
            Self::Genesis => 1,
            Self::Fact => 2,
            Self::ClaimProof => 3,
        }
    }

    fn parse(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Genesis),
            2 => Some(Self::Fact),
            3 => Some(Self::ClaimProof),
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
    /// The message is longer than [`MAX_MESSAGE`].
    TooLarge,
    /// A purpose code this build does not know.
    UnknownPurpose,
    /// Not the purpose's canonical signing input, nor any other purpose's.
    Malformed,
    /// The canonical signing input of another purpose.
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
}

impl Refusal {
    const ALL: [Self; 10] = [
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
    /// it anchors that Profile now; `None` otherwise.
    fn published(
        &self,
        profile: ProfileId,
    ) -> std::result::Result<Option<BindingEvidenceId>, Refusal>;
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
    /// it only on a blocking task. The key is used last, and only when every
    /// check passed.
    pub fn decide(
        &self,
        purpose: Purpose,
        actor: &Actor,
        message: &[u8],
    ) -> std::result::Result<[u8; 64], Refusal> {
        check_input(purpose, actor, message)?;
        let identity = self.anchors.identity()?;
        if identity.public_key != self.key.public_key() {
            return Err(Refusal::Unavailable);
        }
        if actor.device != identity.device {
            return Err(Refusal::NotThisDevice);
        }
        match self.anchors.published(actor.profile)? {
            None => return Err(Refusal::NotAnchored),
            Some(evidence) if evidence != actor.binding => return Err(Refusal::BindingMismatch),
            Some(_) => {}
        }
        Ok(self.key.sign(message))
    }
}

/// The structural half of the decision, pure: `message` is exactly
/// `purpose`'s canonical signing input, within [`MAX_MESSAGE`], and names
/// `actor` as the acting identity. Bytes that are another purpose's input
/// refuse as [`Refusal::WrongPurpose`]; no byte string is accepted under two
/// purposes, because each parse is checked by encoding again, and the
/// encoders' domains differ.
pub fn check_input(
    purpose: Purpose,
    actor: &Actor,
    message: &[u8],
) -> std::result::Result<(), Refusal> {
    if message.len() > MAX_MESSAGE {
        return Err(Refusal::TooLarge);
    }
    let Some(parsed) = parse(purpose, message) else {
        let other = Purpose::ALL
            .into_iter()
            .any(|other| other != purpose && parse(other, message).is_some());
        return Err(if other {
            Refusal::WrongPurpose
        } else {
            Refusal::Malformed
        });
    };
    let named = match parsed {
        Parsed::Genesis(body) => body.basis.actor == *actor,
        Parsed::Fact(body) => body.actor == *actor,
        Parsed::Claim(request) => {
            // Workspace admission is the only claim this device proves; a
            // Conversation claim has no adapter (workspace-admission brief).
            if !matches!(request.invitation.target, Target::Workspace(_)) {
                return Err(Refusal::Malformed);
            }
            request.claimant == actor.profile
        }
    };
    if named {
        Ok(())
    } else {
        Err(Refusal::ActorMismatch)
    }
}

enum Parsed {
    Genesis(Box<GenesisBody>),
    Fact(Box<FactBody>),
    Claim(Box<koru_store_core::admission::Request>),
}

fn parse(purpose: Purpose, message: &[u8]) -> Option<Parsed> {
    match purpose {
        Purpose::Genesis => {
            let body: GenesisBody = serde_json::from_slice(json_after_domain(message)?).ok()?;
            (SignedGenesis::signing_bytes(&body).ok()? == message)
                .then(|| Parsed::Genesis(Box::new(body)))
        }
        Purpose::Fact => {
            let body: FactBody = serde_json::from_slice(json_after_domain(message)?).ok()?;
            (SignedFact::signing_bytes(&body).ok()? == message)
                .then(|| Parsed::Fact(Box::new(body)))
        }
        Purpose::ClaimProof => claim_proof::decode(message)
            .ok()
            .map(|request| Parsed::Claim(Box::new(request))),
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
}

impl State {
    pub(super) fn new(handle: Option<Arc<SignerHandle>>) -> Self {
        Self {
            waiting: Mutex::new(Waiting {
                next: 1,
                calls: HashMap::new(),
            }),
            handle,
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
    /// Ask the Agent to sign `message` for `purpose`, acting as `actor`.
    /// Gateway side only. The answer is the Agent's: a signature, or why not.
    /// The caller verifies the signature; the Link does not know the key.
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

/// Agent side. Never waits: a refusal that needs no decision is answered at
/// once; a decision runs on a blocking task under the process-wide bound.
fn request(core: &Arc<Core>, frame: WireFrame) {
    let id = frame.session_id;
    let Some(handle) = core.signer.handle.clone() else {
        send_reply(core, id, Err(Refusal::Unavailable));
        return;
    };
    if frame.body.len() <= HEADER {
        send_reply(core, id, Err(Refusal::Malformed));
        return;
    }
    let Some(purpose) = Purpose::parse(frame.body[0]) else {
        send_reply(core, id, Err(Refusal::UnknownPurpose));
        return;
    };
    let field = |range: std::ops::Range<usize>| &frame.body[range];
    let actor = Actor {
        profile: ProfileId::from_uuid(uuid::Uuid::from_slice(field(1..17)).expect("sixteen bytes")),
        device: field(17..33).try_into().expect("sixteen bytes"),
        binding: BindingEvidenceId(field(33..65).try_into().expect("thirty-two bytes")),
    };
    let message = frame.body[HEADER..].to_vec();
    if message.len() > MAX_MESSAGE {
        send_reply(core, id, Err(Refusal::TooLarge));
        return;
    }
    let Ok(permit) = handle.available.clone().try_acquire_owned() else {
        send_reply(core, id, Err(Refusal::Busy));
        return;
    };
    let reply_core = Arc::clone(core);
    let task = core.runtime.spawn(async move {
        // The blocking closure owns the permit, so a close that aborts this
        // task still holds the bound until the decision returns.
        let answer = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            handle.decide(purpose, &actor, &message)
        })
        .await
        .unwrap_or(Err(Refusal::Unavailable));
        if !reply_core.closed.load(Ordering::Acquire) {
            send_reply(&reply_core, id, answer);
        }
    });
    register_task(core, task.abort_handle());
}

fn send_reply(core: &Arc<Core>, id: u64, answer: std::result::Result<[u8; 64], Refusal>) {
    let body = match answer {
        Ok(signature) => [&[SIGNED][..], &signature].concat(),
        Err(refusal) => vec![REFUSED, refusal.code()],
    };
    collaborator::send_reliably(
        core,
        WireFrame {
            kind: Kind::SignerReply,
            session_id: id,
            body,
        },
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
