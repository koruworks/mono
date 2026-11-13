// SPDX-License-Identifier: MPL-2.0

//! Internal resource-neutral admission journal contract. A Pending claim is
//! not membership. A terminal reference is not current content authority.
//! No resource adapter or production authority is installed. The pasted
//! invitation code's text format is [`code`]; nothing issues or redeems one yet.

use crate::ids::{AdmissionInvitationId, AdmissionTransferId, ConversationId};
use crate::{Code, Error, ProfileId, Result, WorkspaceId, collaboration::Actor};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub enum Target {
    Workspace(WorkspaceId),
    Conversation(ConversationId),
}

impl Target {
    pub fn kind(self) -> &'static str {
        match self {
            Self::Workspace(_) => "workspace",
            Self::Conversation(_) => "conversation",
        }
    }
    pub fn uuid(self) -> uuid::Uuid {
        match self {
            Self::Workspace(id) => id.as_uuid(),
            Self::Conversation(id) => id.as_uuid(),
        }
    }
    fn encode(self, out: &mut Vec<u8>) {
        out.push(match self {
            Self::Workspace(_) => 0,
            Self::Conversation(_) => 1,
        });
        out.extend_from_slice(self.uuid().as_bytes());
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct Digest(pub [u8; 32]);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Mode {
    OneOff,
    Open,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Slot {
    OneOff,
    Open(ProfileId),
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimKey {
    pub target: Target,
    pub invitation: AdmissionInvitationId,
    pub slot: Slot,
}

/// Authenticated claims resolved by the host from a signed invitation. This
/// value contains no bearer secret and confers nothing without Authority.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invitation {
    pub target: Target,
    pub instance: AdmissionInvitationId,
    pub mode: Mode,
    pub policy: Digest,
    pub digest: Digest,
    pub expires_at_ms: i64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub invitation: Invitation,
    pub claimant: ProfileId,
    /// Resource-defined requested rights and explicit history disclosure.
    /// Its exact meaning is authenticated by the owning resource adapter.
    pub effect: Digest,
}

impl Request {
    pub fn key(&self) -> ClaimKey {
        ClaimKey {
            target: self.invitation.target,
            invitation: self.invitation.instance,
            slot: match self.invitation.mode {
                Mode::OneOff => Slot::OneOff,
                Mode::Open => Slot::Open(self.claimant),
            },
        }
    }
    /// Fixed v1 bytes, independent of serde field/enum spelling. Device, proof
    /// locator, transport request and redeemer generation are intentionally
    /// absent: another currently authenticated device can recover this claim.
    pub fn canonical(&self) -> Vec<u8> {
        let mut out = b"koru:admission-request:v1\0".to_vec();
        self.invitation.target.encode(&mut out);
        out.extend_from_slice(self.invitation.instance.as_uuid().as_bytes());
        out.push(match self.invitation.mode {
            Mode::OneOff => 0,
            Mode::Open => 1,
        });
        out.extend_from_slice(self.claimant.as_uuid().as_bytes());
        out.extend_from_slice(&self.invitation.policy.0);
        out.extend_from_slice(&self.invitation.digest.0);
        out.extend_from_slice(&self.invitation.expires_at_ms.to_be_bytes());
        out.extend_from_slice(&self.effect.0);
        out
    }
    pub fn digest(&self) -> Digest {
        Digest(*blake3::hash(&self.canonical()).as_bytes())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Status {
    Inactive,
    Active,
    Fenced,
}

/// Local durable coordinator fence, distinct from participant/member generation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Coordinator {
    pub target: Target,
    pub generation: i64,
    pub revision: i64,
    pub status: Status,
    pub transfer: Option<AdmissionTransferId>,
}
impl Coordinator {
    pub fn inactive(target: Target) -> Self {
        Self {
            target,
            generation: 0,
            revision: 0,
            status: Status::Inactive,
            transfer: None,
        }
    }
    pub fn validate(&self) -> Result<()> {
        if self.generation < 0
            || self.revision < 0
            || (self.status == Status::Active && self.generation == 0)
            || (self.status == Status::Fenced && self.transfer.is_none())
        {
            return Err(invalid());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Change {
    Fence {
        expected: Coordinator,
        transfer: AdmissionTransferId,
    },
    /// Requires a trusted host decision over both installed cuts. This port
    /// does not implement cross-resource cut transfer or bootstrap discovery.
    Activate {
        expected: Coordinator,
        generation: i64,
        transfer: AdmissionTransferId,
    },
}
/// Which durable fence record a [`Change`] is for. Each has its own canonical
/// domain, so a transition verified for the catalog coordinator can never be
/// replayed against a workspace resource fence, or the reverse.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FenceRecord {
    Coordinator,
    Resource,
}

impl Change {
    /// The coordinator record's bytes, unchanged since catalog 14.
    pub fn canonical(&self) -> Vec<u8> {
        self.canonical_for(FenceRecord::Coordinator)
    }
    pub fn canonical_for(&self, record: FenceRecord) -> Vec<u8> {
        let expected = self.expected();
        let mut out = match record {
            FenceRecord::Coordinator => b"koru:admission-transition:v1\0".to_vec(),
            FenceRecord::Resource => b"koru:admission-resource-transition:v1\0".to_vec(),
        };
        expected.target.encode(&mut out);
        out.extend(expected.generation.to_be_bytes());
        out.extend(expected.revision.to_be_bytes());
        out.push(match expected.status {
            Status::Inactive => 0,
            Status::Active => 1,
            Status::Fenced => 2,
        });
        match expected.transfer {
            None => out.push(0),
            Some(id) => {
                out.push(1);
                out.extend(id.as_uuid().as_bytes());
            }
        }
        match self {
            Self::Fence { transfer, .. } => {
                out.push(0);
                out.extend(transfer.as_uuid().as_bytes());
            }
            Self::Activate {
                generation,
                transfer,
                ..
            } => {
                out.push(1);
                out.extend(generation.to_be_bytes());
                out.extend(transfer.as_uuid().as_bytes());
            }
        }
        out
    }
    pub fn expected(&self) -> &Coordinator {
        match self {
            Self::Fence { expected, .. } | Self::Activate { expected, .. } => expected,
        }
    }
    pub fn next(&self) -> Result<Coordinator> {
        let mut next = self.expected().clone();
        next.validate()?;
        next.revision = next.revision.checked_add(1).ok_or_else(invalid)?;
        match self {
            Self::Fence { transfer, .. } => {
                if next.status != Status::Active {
                    return Err(invalid());
                }
                next.status = Status::Fenced;
                next.transfer = Some(*transfer);
            }
            Self::Activate {
                generation,
                transfer,
                ..
            } => {
                if next.status == Status::Active
                    || *generation <= next.generation
                    || (next.status == Status::Fenced && next.transfer != Some(*transfer))
                {
                    return Err(invalid());
                }
                next.generation = *generation;
                next.status = Status::Active;
                next.transfer = Some(*transfer);
            }
        }
        Ok(next)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Terminal {
    Completed,
    Closed,
}

/// Exact authenticated resource outcome reference. Resource-owned payload,
/// membership/seat and outbox are outside this journal; their digest is bound
/// here. A successful journal write alone cannot acknowledge end-user admission.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outcome {
    pub request: Request,
    pub terminal: Terminal,
    pub authority_generation: i64,
    pub decided_at_ms: i64,
    pub result_id: Digest,
    pub result_digest: Digest,
}
impl Outcome {
    pub fn validate(&self) -> Result<()> {
        if self.authority_generation <= 0
            || (self.terminal == Terminal::Completed
                && self.decided_at_ms >= self.request.invitation.expires_at_ms)
        {
            return Err(invalid());
        }
        Ok(())
    }
    pub fn canonical(&self) -> Vec<u8> {
        let mut out = b"koru:admission-outcome:v1\0".to_vec();
        out.extend(self.request.canonical());
        out.push(match self.terminal {
            Terminal::Completed => 0,
            Terminal::Closed => 1,
        });
        out.extend(self.authority_generation.to_be_bytes());
        out.extend(self.decided_at_ms.to_be_bytes());
        out.extend(self.result_id.0);
        out.extend(self.result_digest.0);
        out
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Claim {
    pub request: Request,
    pub origin: Actor,
    pub outcome: Option<Outcome>,
}

/// Current scoped claimant and coordinator authority. All methods are bounded
/// local checks over host-owned evidence: no Agent/network/signing wait here.
/// No caller-controlled verifying key or boolean can replace this port.
pub trait Authority {
    /// Authenticate the immutable historical invitation/body, not current
    /// expiry/cancellation eligibility. Exact recovery remains possible after
    /// expiry; a new admission's deadline belongs to the resource transaction.
    fn verify_request(&self, request: &Request) -> Result<()>;
    fn verify_outcome(&self, outcome: &Outcome) -> Result<()>;
    /// Bounded exact comparison with a local committed-read observation of
    /// the owning resource. Never a lookup, never `block_on` the Store worker.
    /// Absent support refuses.
    fn verify_observation(
        &self,
        _outcome: &Outcome,
        _observation: &workspace::Observation,
    ) -> Result<()> {
        Err(refused())
    }
    /// Authenticate designated coordinator custody and both installed cuts for
    /// this exact transition. Invitation possession cannot activate authority.
    /// Rechecked inside with_current; no signing or resource wait is allowed.
    fn verify_change(&self, change: &Change) -> Result<()>;
    /// The same decision for a workspace resource fence, over
    /// `change.canonical_for(FenceRecord::Resource)`. Absent support refuses.
    fn verify_resource_change(&self, _change: &Change) -> Result<()> {
        Err(refused())
    }
    /// Coordinator administration: initialization, custody changes, pending
    /// enumeration and historical recovery. Ordinary claimant access is not
    /// sufficient. Called inside the exact actor's current fence.
    fn verify_recovery(&self, _target: Target, _actor: &Actor) -> Result<()> {
        Err(refused())
    }
    fn with_current(
        &self,
        target: Target,
        actor: &Actor,
        effect: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()>;
}

pub const MAX_PENDING_PAGE: u16 = 128;

pub fn validate_page(target: Target, after: Option<&ClaimKey>, limit: u16) -> Result<()> {
    if limit == 0 || limit > MAX_PENDING_PAGE || after.is_some_and(|key| key.target != target) {
        return Err(invalid());
    }
    Ok(())
}

/// Missing host capability fails closed, including read/recovery operations.
pub struct Unavailable;
impl Authority for Unavailable {
    fn verify_request(&self, _: &Request) -> Result<()> {
        Err(refused())
    }
    fn verify_outcome(&self, _: &Outcome) -> Result<()> {
        Err(refused())
    }
    fn verify_change(&self, _: &Change) -> Result<()> {
        Err(refused())
    }
    fn with_current(&self, _: Target, _: &Actor, _: &mut dyn FnMut() -> Result<()>) -> Result<()> {
        Err(refused())
    }
}

pub(crate) fn invalid() -> Error {
    Error::bare(Code::InvalidRequest)
}
pub(crate) fn refused() -> Error {
    Error::bare(Code::Forbidden)
}

pub mod code;
pub mod workspace;

#[cfg(test)]
mod tests;
