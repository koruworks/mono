// SPDX-License-Identifier: MPL-2.0

//! Invitation application allocation on `koru/collab/1`. One version byte,
//! one closed tag, then the tag's canonical body. Tags1..9 belong to W8;
//! later governance/content protocols must allocate other tags.
//!
//! 1 PreviewRequest; 2 PreviewSummary; 3 BeginClaim; 4 Challenge;
//! 5 ClaimProof; 6 Refusal; 7 AdmittedHeader; 8 ResultChunk;
//! 9 ClosedResult header (u16 canonical Outcome length/body, u32 total/chunks,
//! digest32), followed by tag8 chunks containing only exact WorkspaceResult.
//! No governance/member list/reference map is sent before explicit Accept.
//! Bootstrap uses10 Begin,11 Challenge,12 Proof,13 IndexPage,14 ResourceHeader,
//! 15 ResourceChunk,16 Complete;17 is closed own-name Submit1/Committed2, under
//! its own version byte (`bootstrap::BOOTSTRAP_VERSION`, 2).
use koru_store_core::admission::code::InvitationSecret;
use koru_store_core::admission::{Digest, Outcome, Request};
use koru_store_core::collaboration::{Disclosure, FactId, Role};
use koru_store_core::ids::AdmissionInvitationId;
use koru_store_core::profile_units::binding::{BindingReference, MAX_ENCODED_BYTES};
use koru_store_core::{Code, Error, ProfileId, Result, WorkspaceId};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;
pub(in crate::daemon) mod admitted;
pub(in crate::daemon) mod bootstrap;

pub const VERSION: u8 = 1;
pub const MAX_FRAME: usize = koru_network_edge::collaborator::MAX_FRAME_BYTES;
pub const MAX_RESULT: usize = koru_store_core::collaboration::MAX_UNIT_BYTES;
pub const CHUNK_BYTES: usize = MAX_FRAME - 6;
pub const MAX_CHUNKS: usize = MAX_RESULT.div_ceil(CHUNK_BYTES);
pub const DEADLINE: std::time::Duration = std::time::Duration::from_secs(25);
const SUMMARY_MAX: usize = 16 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Summary {
    pub workspace: WorkspaceId,
    pub instance: AdmissionInvitationId,
    pub workspace_name: String,
    pub inviter: ProfileId,
    pub inviter_name: Option<String>,
    pub inviter_color: Option<String>,
    pub role: Role,
    pub mode: koru_store_core::admission::Mode,
    pub disclosure: Disclosure,
    pub expires_at_ms: i64,
    pub policy: FactId,
    pub policy_digest: Digest,
    /// Comparison on the later admitted package, not an independent pin in
    /// codev1: preview is authenticated by the code's endpoint only.
    pub genesis: FactId,
}
impl Summary {
    pub(in crate::daemon) fn consent(&self) -> Result<koru_store_core::adoption::Consent> {
        self.validate()?;
        let consent = koru_store_core::adoption::Consent {
            workspace: self.workspace,
            genesis: self.genesis,
            instance: self.instance,
            policy: self.policy,
            policy_digest: self.policy_digest,
            inviter: self.inviter,
            role: self.role,
            mode: self.mode,
            disclosure: self.disclosure,
            expires_at_ms: self.expires_at_ms,
        };
        consent.validate()?;
        Ok(consent)
    }
    fn validate(&self) -> Result<()> {
        koru_store_core::collaboration::Appearance {
            name: self.workspace_name.clone(),
            icon: None,
            color: None,
        }
        .validate()?;
        if let Some(name) = &self.inviter_name {
            koru_store_core::collaboration::MemberProfile {
                icon: None,
                name: name.clone(),
                color: self.inviter_color.clone(),
            }
            .validate()?;
        }
        if self
            .inviter_color
            .as_ref()
            .is_some_and(|color| color.len() > 4096)
            || self.expires_at_ms <= 0
        {
            return Err(invalid());
        }
        Ok(())
    }
}
impl std::fmt::Debug for Summary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InvitationSummary(<redacted display data>)")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    Invalid,
    Cancelled,
    Expired,
    Consumed,
    Unavailable,
    Pending,
    Unsupported,
}
impl Refusal {
    fn code(self) -> u8 {
        match self {
            Self::Invalid => 1,
            Self::Cancelled => 2,
            Self::Expired => 3,
            Self::Consumed => 4,
            Self::Unavailable => 5,
            Self::Pending => 6,
            Self::Unsupported => 7,
        }
    }
    fn parse(code: u8) -> Result<Self> {
        match code {
            1 => Ok(Self::Invalid),
            2 => Ok(Self::Cancelled),
            3 => Ok(Self::Expired),
            4 => Ok(Self::Consumed),
            5 => Ok(Self::Unavailable),
            6 => Ok(Self::Pending),
            7 => Ok(Self::Unsupported),
            _ => Err(invalid()),
        }
    }
}

// No Debug: request variants contain bearer credentials. Their backing frame
// and every encoded outgoing frame have zeroizing ownership.
pub enum Message {
    PreviewRequest {
        workspace: WorkspaceId,
        instance: AdmissionInvitationId,
        secret: InvitationSecret,
    },
    PreviewSummary(Summary),
    BeginClaim {
        request: Request,
        reference: BindingReference,
        secret: InvitationSecret,
    },
    Challenge {
        request: Digest,
        nonce: [u8; 32],
    },
    ClaimProof {
        request: Digest,
        signature: [u8; 64],
    },
    Refused(Refusal),
    AdmittedHeader {
        total: u32,
        chunks: u32,
        digest: [u8; 32],
    },
    AdmittedChunk {
        index: u32,
        bytes: Vec<u8>,
    },
    ClosedResult {
        outcome: Outcome,
        total: u32,
        chunks: u32,
        digest: [u8; 32],
    },
}
fn invalid() -> Error {
    Error::bare(Code::InvalidRequest)
}

impl Message {
    pub fn encode(&self) -> Result<Zeroizing<Vec<u8>>> {
        let mut out = Zeroizing::new(vec![VERSION]);
        match self {
            Self::PreviewRequest {
                workspace,
                instance,
                secret,
            } => {
                out.push(1);
                out.extend_from_slice(workspace.as_uuid().as_bytes());
                out.extend_from_slice(instance.as_uuid().as_bytes());
                out.extend_from_slice(secret.expose());
            }
            Self::PreviewSummary(summary) => {
                summary.validate()?;
                out.push(2);
                let bytes = serde_json::to_vec(summary).map_err(|_| invalid())?;
                if bytes.len() > SUMMARY_MAX {
                    return Err(invalid());
                }
                out.extend(bytes);
            }
            Self::BeginClaim {
                request,
                reference,
                secret,
            } => {
                out.push(3);
                out.extend(request.canonical());
                let reference = reference.encode().map_err(|_| invalid())?;
                if reference.len() > MAX_ENCODED_BYTES {
                    return Err(invalid());
                }
                out.extend_from_slice(&(reference.len() as u16).to_be_bytes());
                out.extend(reference);
                out.extend_from_slice(secret.expose());
            }
            Self::Challenge { request, nonce } => {
                if *nonce == [0; 32] {
                    return Err(invalid());
                }
                out.push(4);
                out.extend_from_slice(&request.0);
                out.extend_from_slice(nonce);
            }
            Self::ClaimProof { request, signature } => {
                out.push(5);
                out.extend_from_slice(&request.0);
                out.extend_from_slice(signature);
            }
            Self::Refused(reason) => {
                out.push(6);
                out.push(reason.code());
            }
            Self::AdmittedHeader {
                total,
                chunks,
                digest,
            } => {
                validate_header(*total, *chunks)?;
                out.push(7);
                out.extend_from_slice(&total.to_be_bytes());
                out.extend_from_slice(&chunks.to_be_bytes());
                out.extend_from_slice(digest);
            }
            Self::AdmittedChunk { index, bytes } => {
                if bytes.is_empty() || bytes.len() > CHUNK_BYTES || *index as usize >= MAX_CHUNKS {
                    return Err(invalid());
                }
                out.push(8);
                out.extend_from_slice(&index.to_be_bytes());
                out.extend(bytes);
            }
            Self::ClosedResult {
                outcome,
                total,
                chunks,
                digest,
            } => {
                outcome.validate()?;
                validate_header(*total, *chunks)?;
                if outcome.terminal != koru_store_core::admission::Terminal::Closed {
                    return Err(invalid());
                }
                out.push(9);
                let encoded = serde_json::to_vec(outcome).map_err(|_| invalid())?;
                let length = u16::try_from(encoded.len()).map_err(|_| invalid())?;
                out.extend_from_slice(&length.to_be_bytes());
                out.extend(encoded);
                out.extend_from_slice(&total.to_be_bytes());
                out.extend_from_slice(&chunks.to_be_bytes());
                out.extend_from_slice(digest);
            }
        }
        if out.len() > MAX_FRAME {
            return Err(invalid());
        }
        Ok(out)
    }

    pub fn decode(frame: &[u8]) -> Result<Self> {
        if frame.len() < 2 || frame.len() > MAX_FRAME || frame[0] != VERSION {
            return Err(invalid());
        }
        let mut r = Reader(&frame[2..]);
        let message = match frame[1] {
            1 => Self::PreviewRequest {
                workspace: WorkspaceId::from_uuid(uuid::Uuid::from_bytes(r.array()?)),
                instance: AdmissionInvitationId::from_uuid(uuid::Uuid::from_bytes(r.array()?)),
                secret: InvitationSecret::from_bytes(r.array()?).map_err(|_| invalid())?,
            },
            2 => {
                if r.0.len() > SUMMARY_MAX {
                    return Err(invalid());
                }
                let summary: Summary = serde_json::from_slice(r.0).map_err(|_| invalid())?;
                summary.validate()?;
                r.0 = &[];
                Self::PreviewSummary(summary)
            }
            3 => {
                let request = koru_device::collaboration::claim_proof::decode(
                    r.take(koru_device::collaboration::claim_proof::request_len())?,
                )?;
                let len = u16::from_be_bytes(r.array()?) as usize;
                if len > MAX_ENCODED_BYTES {
                    return Err(invalid());
                }
                let reference = BindingReference::decode(r.take(len)?).map_err(|_| invalid())?;
                Self::BeginClaim {
                    request,
                    reference,
                    secret: InvitationSecret::from_bytes(r.array()?).map_err(|_| invalid())?,
                }
            }
            4 => {
                let request = Digest(r.array()?);
                let nonce = r.array()?;
                if nonce == [0; 32] {
                    return Err(invalid());
                }
                Self::Challenge { request, nonce }
            }
            5 => Self::ClaimProof {
                request: Digest(r.array()?),
                signature: r.array()?,
            },
            6 => Self::Refused(Refusal::parse(r.array::<1>()?[0])?),
            7 => {
                let total = u32::from_be_bytes(r.array()?);
                let chunks = u32::from_be_bytes(r.array()?);
                validate_header(total, chunks)?;
                Self::AdmittedHeader {
                    total,
                    chunks,
                    digest: r.array()?,
                }
            }
            8 => {
                let index = u32::from_be_bytes(r.array()?);
                let bytes = r.0.to_vec();
                r.0 = &[];
                if index as usize >= MAX_CHUNKS || bytes.is_empty() || bytes.len() > CHUNK_BYTES {
                    return Err(invalid());
                }
                Self::AdmittedChunk { index, bytes }
            }
            9 => {
                let length = u16::from_be_bytes(r.array()?) as usize;
                let outcome: Outcome =
                    serde_json::from_slice(r.take(length)?).map_err(|_| invalid())?;
                outcome.validate()?;
                let total = u32::from_be_bytes(r.array()?);
                let chunks = u32::from_be_bytes(r.array()?);
                validate_header(total, chunks)?;
                Self::ClosedResult {
                    outcome,
                    total,
                    chunks,
                    digest: r.array()?,
                }
            }
            _ => return Err(invalid()),
        };
        if !r.0.is_empty() || message.encode()?.as_slice() != frame {
            return Err(invalid());
        }
        Ok(message)
    }
}
fn validate_header(total: u32, chunks: u32) -> Result<()> {
    if total == 0
        || total as usize > MAX_RESULT
        || chunks as usize != (total as usize).div_ceil(CHUNK_BYTES)
    {
        return Err(invalid());
    }
    Ok(())
}

/// Terminal labels are insufficient evidence for releasing an uncertain local
/// operation. Only the exact canonical resource result for its retained Request
/// may close it. The caller separately authenticates the provider connection.
pub(in crate::daemon) fn verify_closed_bytes(
    request: &Request,
    bytes: &[u8],
) -> Result<koru_store_core::admission::workspace::WorkspaceResult> {
    if bytes.len() > MAX_RESULT {
        return Err(invalid());
    }
    let result = koru_store_core::admission::workspace::WorkspaceResult::decode(bytes)?;
    if result.request != *request
        || result.terminal() != koru_store_core::admission::Terminal::Closed
        || Digest(result.policy.0) != request.invitation.policy
    {
        return Err(invalid());
    }
    use koru_store_core::admission::workspace::{Closure, Decision};
    match result.decision {
        Decision::Closed {
            reason: Closure::Expired,
            membership: None,
        } if result.decided_at_ms >= request.invitation.expires_at_ms => {}
        Decision::Closed {
            reason: Closure::Cancelled,
            membership: None,
        } => {}
        Decision::Closed {
            reason: Closure::AlreadyMember,
            membership: Some(_),
        } if result.decided_at_ms < request.invitation.expires_at_ms => {}
        _ => return Err(invalid()),
    }
    Ok(result)
}

pub(in crate::daemon) fn verify_closed(
    request: &Request,
    outcome: &Outcome,
    bytes: &[u8],
) -> Result<koru_store_core::admission::workspace::WorkspaceResult> {
    let result = verify_closed_bytes(request, bytes)?;
    if result.outcome()? != *outcome {
        return Err(invalid());
    }
    Ok(result)
}

/// Receiver for one authenticated provider's terminal response. Its header must
/// bind the locally retained Request before any chunk is accepted. No caller
/// receives closure evidence until the complete canonical payload agrees.
pub(in crate::daemon) struct ClosedBuffer {
    request: Request,
    outcome: Outcome,
    transfer: ResultBuffer,
}
impl ClosedBuffer {
    pub(in crate::daemon) fn new(request: &Request, header: Message) -> Result<Self> {
        let Message::ClosedResult {
            outcome,
            total,
            chunks,
            digest,
        } = header
        else {
            return Err(invalid());
        };
        if outcome.request != *request
            || outcome.terminal != koru_store_core::admission::Terminal::Closed
            || outcome.result_digest.0 != digest
        {
            return Err(invalid());
        }
        Ok(Self {
            request: request.clone(),
            outcome,
            transfer: ResultBuffer::new(total, chunks, digest)?,
        })
    }
    pub(in crate::daemon) fn push(&mut self, message: Message) -> Result<()> {
        let Message::AdmittedChunk { index, bytes } = message else {
            return Err(invalid());
        };
        self.transfer.push(index, &bytes)
    }
    pub(in crate::daemon) fn finish(self) -> Result<Vec<u8>> {
        let bytes = self.transfer.finish()?;
        verify_closed(&self.request, &self.outcome, &bytes)?;
        Ok(bytes)
    }
}

/// No partial result escapes: strictly ordered, exact lengths, one bounded
/// complete package, digest checked before the caller verifies its contents.
pub struct ResultBuffer {
    total: usize,
    chunks: u32,
    next: u32,
    digest: [u8; 32],
    bytes: Vec<u8>,
}
impl ResultBuffer {
    pub fn new(total: u32, chunks: u32, digest: [u8; 32]) -> Result<Self> {
        validate_header(total, chunks)?;
        Ok(Self {
            total: total as usize,
            chunks,
            next: 0,
            digest,
            bytes: Vec::with_capacity(total as usize),
        })
    }
    pub fn push(&mut self, index: u32, bytes: &[u8]) -> Result<()> {
        let required = CHUNK_BYTES.min(self.total.saturating_sub(self.bytes.len()));
        if index != self.next
            || self.next >= self.chunks
            || bytes.len() != required
            || required == 0
        {
            return Err(invalid());
        }
        self.bytes.extend_from_slice(bytes);
        self.next += 1;
        Ok(())
    }
    pub fn finish(self) -> Result<Vec<u8>> {
        if self.next != self.chunks
            || self.bytes.len() != self.total
            || blake3::hash(&self.bytes).as_bytes() != &self.digest
        {
            return Err(invalid());
        }
        Ok(self.bytes)
    }
}
struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8]> {
        if self.0.len() < count {
            return Err(invalid());
        }
        let (part, rest) = self.0.split_at(count);
        self.0 = rest;
        Ok(part)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| invalid())
    }
}

#[cfg(test)]
mod tests;
