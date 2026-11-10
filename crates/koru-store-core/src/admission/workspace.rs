// SPDX-License-Identifier: MPL-2.0

//! Workspace-owned half of the shared admission contract. One workspace
//! transaction commits the signed membership fact, the exact retained result
//! and its coordinator outbox together. Governance stays membership truth: no
//! membership table exists here. No public route, token codec or production
//! authority is installed; an absent authority refuses.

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

impl AdmissionCommit {
    /// The serialized decision after every wait. Cancellation wins first,
    /// then the strict deadline `now < expires_at` (equality refuses), then
    /// AlreadyMember or the signed admission. A closure prepared as Expired
    /// cannot admit if the clock now says otherwise: that retries.
    pub fn decide(&self, now_ms: i64, fence: &ResourceFence) -> Result<WorkspaceResult> {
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
            Plan::Close(Closure::Expired, _) => {
                return Err(Error::bare(Code::IdempotencyConflict));
            }
            Plan::Close(Closure::AlreadyMember, membership) => Decision::Closed {
                reason: Closure::AlreadyMember,
                membership: *membership,
            },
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
        Ok(result)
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
}

impl Committed {
    pub fn result(&self) -> &WorkspaceResult {
        match self {
            Self::New(result) | Self::Existing(result) => result,
        }
    }
}

/// Which standing each Actor in one batch fence holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Standing {
    Claimant,
    Signer,
    Issuer,
    Custodian,
}

/// Host-owned batch current-evidence fence and authority clock. Bounded
/// local checks over host evidence only: no Agent, proof, network or signing
/// wait. Production providers do not exist yet; absence refuses.
pub trait CurrentEvidence: Send + Sync {
    /// Take ONE authorization snapshot, compare every listed Actor's exact
    /// binding against it, and run the effect exactly once while holding that
    /// snapshot's shared guard. Revocation takes the exclusive guard, so it
    /// cannot complete while an old effect is still running. The effect must
    /// not call any nested `with_current` or re-locking verifier.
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

/// Raw committed-read access to one retained result, prepared by the actual
/// Backend for existing storage (no CREATE or migration). Backend
/// implementations construct it; callers can only run it once.
pub struct OutcomeProbe {
    workspace: crate::WorkspaceId,
    read: Box<dyn FnOnce(&ClaimKey) -> Result<Option<Vec<u8>>> + Send>,
}

/// A verified, one-operation local observation of a durable resource result.
/// Private constructor, not Clone or serializable: not caller proof, an allow
/// cache, a signature or a boolean.
#[derive(Debug)]
pub struct Observation {
    outcome: Outcome,
    payload: Digest,
}

impl Observation {
    pub fn outcome(&self) -> &Outcome {
        &self.outcome
    }
    /// Bounded exact comparison of every envelope field.
    pub fn matches(&self, outcome: &Outcome) -> bool {
        &self.outcome == outcome && self.payload == outcome.result_digest
    }
}

impl OutcomeProbe {
    /// For Backend implementations: `read` must use its own committed-isolation
    /// connection and fail busy rather than wait for or read an uncommitted row.
    pub fn new(
        workspace: crate::WorkspaceId,
        read: Box<dyn FnOnce(&ClaimKey) -> Result<Option<Vec<u8>>> + Send>,
    ) -> Self {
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
        })
    }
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
