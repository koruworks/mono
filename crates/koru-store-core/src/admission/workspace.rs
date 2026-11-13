// SPDX-License-Identifier: MPL-2.0

//! Workspace-owned half of the shared admission contract. One workspace
//! transaction commits the signed membership fact, the exact retained result
//! and its coordinator outbox together. Governance stays membership truth: no
//! membership table exists here. No public route or production authority is
//! installed, and nothing calls the invitation code codec (`super::code`) yet;
//! an absent authority refuses.

use super::*;
use crate::collaboration::{
    Actor, Designation, FactId, Generation, InvitationPolicy, SignedFact, canonical,
};
use crate::ids::AdmissionTransferId;

/// The workspace resource authority fence. Same value shape and transition
/// rules as the coordinator, but a separate durable record in `workspace.db`,
/// bound to the exact governance genesis. Initialization grants nothing.
pub type ResourceFence = Coordinator;

/// Terminal resource-owned reasons. Temporary unavailability, stale policy,
/// issuer standing and conflicting definitions are never closures: they stay
/// Pending and an Owner can cancel.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Closure {
    Expired,
    Cancelled,
    /// Q24: the exact claimant was already active when the reserved slot was
    /// decided. No Grant, regrant or role change; the slot is consumed.
    AlreadyMember,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Decision {
    /// The exact signed membership fact and the generation it created.
    Admitted {
        fact: SignedFact,
        generation: Generation,
    },
    /// `membership` pins the active generation observed for AlreadyMember.
    Closed {
        reason: Closure,
        membership: Option<Generation>,
    },
}

/// Immutable retained result or closure for one logical slot. Its canonical
/// bytes are hashed into the result digest; nothing here is a bearer grant.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceResult {
    pub request: Request,
    pub decision: Decision,
    /// The signed Issue fact this slot redeems.
    pub policy: FactId,
    /// Encoded governance version the decision was made against.
    pub basis: Vec<u8>,
    pub resource_generation: i64,
    pub resource_transfer: AdmissionTransferId,
    pub decided_at_ms: i64,
}

const RESULT_DOMAIN: &[u8] = b"koru:workspace-admission-result:v1\0";

impl WorkspaceResult {
    pub fn terminal(&self) -> Terminal {
        match self.decision {
            Decision::Admitted { .. } => Terminal::Completed,
            Decision::Closed { .. } => Terminal::Closed,
        }
    }
    pub fn canonical(&self) -> Result<Vec<u8>> {
        canonical(RESULT_DOMAIN, self)
    }
    pub fn digest(&self) -> Result<Digest> {
        Ok(Digest(*blake3::hash(&self.canonical()?).as_bytes()))
    }
    /// Logical-slot identity: target namespace, invitation and slot. Another
    /// request ID, device or redeemer generation names the same result.
    pub fn result_id(request: &Request) -> Digest {
        let key = request.key();
        let mut bytes = b"koru:workspace-admission-result-id:v1\0".to_vec();
        key.target.encode(&mut bytes);
        bytes.extend_from_slice(key.invitation.as_uuid().as_bytes());
        match key.slot {
            Slot::OneOff => bytes.push(0),
            Slot::Open(profile) => {
                bytes.push(1);
                bytes.extend_from_slice(profile.as_uuid().as_bytes());
            }
        }
        Digest(*blake3::hash(&bytes).as_bytes())
    }
    pub fn validate(&self) -> Result<()> {
        let Target::Workspace(workspace) = self.request.invitation.target else {
            return Err(refused());
        };
        if self.resource_generation <= 0 {
            return Err(invalid());
        }
        if let Decision::Admitted { fact, generation } = &self.decision {
            let crate::collaboration::Action::Grant { target, .. } = &fact.body.action else {
                return Err(invalid());
            };
            if self.decided_at_ms >= self.request.invitation.expires_at_ms
                || *generation != Generation::Granted(fact.id()?)
                || *target != self.request.claimant
                || fact.body.workspace != workspace
            {
                return Err(invalid());
            }
        }
        Ok(())
    }
    /// The common envelope the coordinator records. Every field derives from
    /// this immutable payload, including the authority generation and time.
    pub fn outcome(&self) -> Result<Outcome> {
        self.validate()?;
        let outcome = Outcome {
            request: self.request.clone(),
            terminal: self.terminal(),
            authority_generation: self.resource_generation,
            decided_at_ms: self.decided_at_ms,
            result_id: Self::result_id(&self.request),
            result_digest: self.digest()?,
        };
        outcome.validate()?;
        Ok(outcome)
    }
    /// Strict decode of retained bytes: the domain, exact re-encoding and
    /// structural validation must all hold, or the row is corrupt.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let body = bytes
            .strip_prefix(RESULT_DOMAIN)
            .ok_or_else(|| Error::bare(Code::CorruptState))?;
        let result: Self =
            serde_json::from_slice(body).map_err(|_| Error::bare(Code::CorruptState))?;
        if result.canonical()? != bytes {
            return Err(Error::bare(Code::CorruptState));
        }
        result
            .validate()
            .map_err(|_| Error::bare(Code::CorruptState))?;
        Ok(result)
    }
}

/// What the final transaction may write, prepared outside every fence.
pub enum Plan {
    Admit {
        fact: SignedFact,
        batch: crate::ports::UpdateBatch,
    },
    Close(Closure, Option<Generation>),
}

/// The complete candidate for one logical slot. The repository rechecks the
/// slot, the fence against `designation` and the governance position against
/// `basis` inside its writer transaction, then samples authority time.
pub struct AdmissionCommit {
    pub request: Request,
    pub policy: FactId,
    pub designation: Designation,
    pub governance: crate::DocumentId,
    pub basis: loro::VersionVector,
    pub plan: Plan,
}

/// How the resource's own fence history sees an invitation's designation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DesignationStanding {
    /// The fence is active at exactly this generation and transfer.
    Current,
    /// A generation this fence itself activated and later transferred away
    /// from. Derived from the fence's retained history, never from a caller.
    Superseded,
    /// Neither: inactive, fenced, foreign or fabricated. Writes refuse.
    Unknown,
}

/// A typed, non-terminal reason to leave the coordinator claim Pending.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Deferral {
    /// The governance cut moved since preparation: prepare again.
    StaleCut,
    /// A new admission under a designation this resource transferred away
    /// from. No reviewed re-designation exists yet, so it waits; terminal
    /// closures (cancel, expiry, AlreadyMember) still write, and the slot
    /// closes at its finite expiry.
    SupersededDesignation,
}

pub enum Decided {
    Result(WorkspaceResult),
    Deferred(Deferral),
}

impl AdmissionCommit {
    /// The serialized decision after every wait. Cancellation wins first,
    /// then the strict deadline `now < expires_at` (equality refuses), then
    /// AlreadyMember or the signed admission. A closure prepared as Expired
    /// cannot admit if the clock now says otherwise: that retries. Under a
    /// superseded designation only terminal closures are written.
    pub fn decide(
        &self,
        now_ms: i64,
        fence: &ResourceFence,
        standing: DesignationStanding,
    ) -> Result<Decided> {
        if fence.status != Status::Active || standing == DesignationStanding::Unknown {
            return Err(refused());
        }
        let transfer = fence.transfer.ok_or_else(refused)?;
        let decision = match &self.plan {
            Plan::Close(Closure::Cancelled, _) => Decision::Closed {
                reason: Closure::Cancelled,
                membership: None,
            },
            _ if now_ms >= self.request.invitation.expires_at_ms => Decision::Closed {
                reason: Closure::Expired,
                membership: None,
            },
            Plan::Close(Closure::Expired, _) => return Ok(Decided::Deferred(Deferral::StaleCut)),
            Plan::Close(Closure::AlreadyMember, membership) => Decision::Closed {
                reason: Closure::AlreadyMember,
                membership: *membership,
            },
            Plan::Admit { .. } if standing == DesignationStanding::Superseded => {
                return Ok(Decided::Deferred(Deferral::SupersededDesignation));
            }
            Plan::Admit { fact, .. } => Decision::Admitted {
                fact: fact.clone(),
                generation: Generation::Granted(fact.id()?),
            },
        };
        let result = WorkspaceResult {
            request: self.request.clone(),
            decision,
            policy: self.policy,
            basis: self.basis.encode(),
            resource_generation: fence.generation,
            resource_transfer: transfer,
            decided_at_ms: now_ms,
        };
        result.validate()?;
        Ok(Decided::Result(result))
    }
    /// The governance append, only when the decision admitted.
    pub fn grant_batch(&self, result: &WorkspaceResult) -> Option<&crate::ports::UpdateBatch> {
        match (&self.plan, &result.decision) {
            (Plan::Admit { batch, .. }, Decision::Admitted { .. }) => Some(batch),
            _ => None,
        }
    }
}

pub enum Committed {
    New(WorkspaceResult),
    /// A lost reply: the original immutable result, even after expiry.
    Existing(WorkspaceResult),
    /// Nothing written; the claim stays Pending for this typed reason.
    Deferred(Deferral),
}

/// What one commit attempt answers to the adapter.
#[derive(Debug)]
pub enum CommitReply {
    Outcome(Outcome),
    Deferred(Deferral),
}

/// Which standing each Actor in one batch fence holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Standing {
    Claimant,
    Signer,
    Issuer,
    Custodian,
}

/// Host-owned batch current-evidence fence and authority clock. Production
/// providers do not exist yet; absence refuses. The trait cannot enforce its
/// own guarantee, so every provider MUST obey these rules and pass
/// [`conformance`]:
///
/// 1. `with_batch` takes ONE authorization snapshot, compares every listed
///    Actor's exact binding against it, and runs the effect exactly once
///    while STILL holding that snapshot's shared guard. Comparing, releasing
///    and then running the effect races revocation and is not conforming.
///    Revocation takes the exclusive guard, so it cannot complete while an
///    effect admitted under the old snapshot is still running.
/// 2. A revocation that holds the exclusive guard must never wait on a Store
///    command or the Store worker: the worker holds the Store mutex while it
///    waits for the shared guard, so that wait deadlocks.
/// 3. `now_ms` is called inside the guard and must not lock, block or wait.
///
/// The effect itself must not call any nested `with_current`, re-locking
/// verifier, Agent, proof, network or signing wait.
pub trait CurrentEvidence: Send + Sync {
    fn with_batch(
        &self,
        target: Target,
        actors: &[(Standing, &Actor)],
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()>;
    /// Designated authority time, sampled inside the final decision.
    fn now_ms(&self) -> Result<i64>;
}

impl CurrentEvidence for Unavailable {
    fn with_batch(
        &self,
        _: Target,
        _: &[(Standing, &Actor)],
        _: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        Err(refused())
    }
    fn now_ms(&self) -> Result<i64> {
        Err(refused())
    }
}

/// Reusable conformance check for a [`CurrentEvidence`] provider. `revoke`
/// must revoke `actor` through the provider's real revocation path. The check
/// blocks an effect, revokes from another thread, and fails if revocation
/// returns before the effect drains, if `now_ms` blocks or fails under the
/// guard, if either side never finishes, or if the revoked actor is still
/// admitted afterwards. Nothing here touches a Store.
///
/// Every wait is bounded and the effect and revocation run on DETACHED
/// threads, so a deadlocked provider makes the check return a failure rather
/// than hang. A thread stuck inside such a provider is deliberately leaked:
/// acceptable in a conformance check, never in production code.
pub fn conformance(
    provider: std::sync::Arc<dyn CurrentEvidence>,
    target: Target,
    actor: Actor,
    revoke: std::sync::Arc<dyn Fn() + Send + Sync>,
) -> std::result::Result<(), &'static str> {
    use std::sync::mpsc::channel;
    use std::time::Duration;
    const BOUND: Duration = Duration::from_secs(5);
    let (entered, entered_rx) = channel();
    let (release, release_rx) = channel::<()>();
    let (finished, finished_rx) = channel();
    {
        let provider = provider.clone();
        let actor = actor.clone();
        std::thread::spawn(move || {
            let result = provider.with_batch(target, &[(Standing::Claimant, &actor)], &mut || {
                let _ = entered.send(provider.now_ms().is_ok());
                let _ = release_rx.recv_timeout(Duration::from_secs(30));
                Ok(())
            });
            let _ = finished.send(result.is_ok());
        });
    }
    match entered_rx.recv_timeout(BOUND) {
        Ok(true) => {}
        Ok(false) => {
            let _ = release.send(());
            return Err("now_ms failed under the guard");
        }
        Err(_) => return Err("the effect never ran, or now_ms blocked under the guard"),
    }
    let (revoked, revoked_rx) = channel();
    std::thread::spawn(move || {
        revoke();
        let _ = revoked.send(());
    });
    // Revocation must still be waiting while the admitted effect runs.
    if revoked_rx.recv_timeout(Duration::from_millis(200)).is_ok() {
        let _ = release.send(());
        return Err("revocation returned while an admitted effect was running");
    }
    let _ = release.send(());
    match finished_rx.recv_timeout(BOUND) {
        Ok(true) => {}
        Ok(false) => return Err("the admitted effect did not complete"),
        Err(_) => return Err("the admitted effect never returned"),
    }
    if revoked_rx.recv_timeout(BOUND).is_err() {
        return Err("revocation never completed");
    }
    let (after, after_rx) = channel();
    std::thread::spawn(move || {
        let admitted = provider
            .with_batch(target, &[(Standing::Claimant, &actor)], &mut || Ok(()))
            .is_ok();
        let _ = after.send(admitted);
    });
    match after_rx.recv_timeout(BOUND) {
        Ok(false) => Ok(()),
        Ok(true) => Err("a revoked actor is still admitted"),
        Err(_) => Err("the provider blocked after revocation"),
    }
}

/// The Backend's raw read of one retained result over its own
/// committed-isolation connection. It only becomes an [`OutcomeProbe`]
/// inside the Store that owns that Backend.
pub type AdmissionReader = Box<dyn FnOnce(&ClaimKey) -> Result<Option<Vec<u8>>> + Send>;

/// Committed-read access to one retained result, prepared by the Store's own
/// Backend for existing storage (no CREATE or migration). Sealed: only
/// `Store::prepare_admission_probe` constructs it, so no caller can wrap a
/// hand-made reader into a probe; it runs once.
pub struct OutcomeProbe {
    workspace: crate::WorkspaceId,
    read: AdmissionReader,
}

/// A verified, one-operation local observation of a durable resource result.
/// Private constructor, not Clone or serializable: not caller proof, an allow
/// cache, a signature or a boolean.
pub struct Observation {
    outcome: Outcome,
    payload: Digest,
    bytes: Vec<u8>,
}
impl std::fmt::Debug for Observation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Observation")
            .field("outcome", &self.outcome)
            .field("payload", &self.payload)
            .finish_non_exhaustive()
    }
}

impl Observation {
    /// Exact immutable bytes authenticated by this detached committed read.
    /// Observation remains sealed; this view cannot authorize a fabricated result.
    pub fn result_bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn outcome(&self) -> &Outcome {
        &self.outcome
    }
    /// Bounded exact comparison of every envelope field.
    pub fn matches(&self, outcome: &Outcome) -> bool {
        &self.outcome == outcome && self.payload == outcome.result_digest
    }
}

impl OutcomeProbe {
    pub(crate) fn new(workspace: crate::WorkspaceId, read: AdmissionReader) -> Self {
        Self { workspace, read }
    }
    /// Read the exact immutable result and compare the whole envelope. Missing,
    /// busy, corrupt or different refuses; never inferred from absence.
    pub fn observe(self, outcome: &Outcome) -> Result<Observation> {
        if outcome.request.invitation.target != Target::Workspace(self.workspace) {
            return Err(refused());
        }
        let bytes = (self.read)(&outcome.request.key())?.ok_or_else(refused)?;
        let result = WorkspaceResult::decode(&bytes)?;
        let observed = result.outcome()?;
        if observed != *outcome
            || Digest(*blake3::hash(&bytes).as_bytes()) != observed.result_digest
        {
            return Err(refused());
        }
        Ok(Observation {
            payload: observed.result_digest,
            outcome: observed,
            bytes,
        })
    }
}

/// Host-installed workspace admission authority: the batch evidence fence
/// and clock, and the coordinator custodian's own device binding. Callers
/// never supply either; absence refuses.
pub struct Host {
    pub evidence: std::sync::Arc<dyn CurrentEvidence>,
    pub custodian: std::sync::Arc<dyn crate::shared_local::LocalMember>,
}

/// Exact Request fields for one signed definition: policy reference, full
/// definition digest, mode, deadline and the explicitly accepted effect.
pub fn request_matches(
    request: &Request,
    workspace: crate::WorkspaceId,
    policy_fact: FactId,
    policy: &InvitationPolicy,
) -> Result<bool> {
    Ok(request.invitation.target == Target::Workspace(workspace)
        && request.invitation.instance == policy.instance
        && request.invitation.mode == policy.mode
        && request.invitation.policy == Digest(policy_fact.0)
        && request.invitation.digest == policy.digest()?
        && request.invitation.expires_at_ms == policy.expires_at_ms
        && request.effect == policy.effect()?)
}

#[cfg(test)]
mod tests;
