// SPDX-License-Identifier: MPL-2.0

//! Closed outer Live1 allocation: common version1, family18, Live version1.
//! These parsed frames are untrusted and confer no authority or persistence.
//!
//! Live carries page content only. Membership travels on auth's own session
//! (`koru_auth_server::peer`); the only membership Live states is its cut,
//! so content made at a cut the receiver has not reached yet waits for it.
//!
//! | Kind | Frame |
//! | --- | --- |
//! | 1 | Begin |
//! | 2 | Challenge |
//! | 3 | Proof |
//! | 4 | Ready |
//! | 5 | GovernanceHave: the sender's cut |
//! | 6 | Chunk |
//! | 7 | ResourceHave |
//! | 8 | ResourceHeader |
//! | 9 | Accepted |
//! | 10 | Unavailable |
//! | 11 | presence (`koru_store_core::presence::envelope::LiveObservation`) |

use koru_device::collaboration::member_read_proof::{Context, MESSAGE_LEN, Scope};
use koru_store_core::collaboration::{FactId, Generation};
use koru_store_core::collaborator_live::{GovernanceCut, TransferId, version};
use koru_store_core::profile_units::binding::{BindingReference, MAX_ENCODED_BYTES};
use koru_store_core::scoped_content::{MAX_BATCH_BYTES, MAX_BATCH_FRAMES};
use koru_store_core::{Code, DocumentId, Error, Result, WorkspaceId};

pub const FAMILY: u8 = 18;
pub const VERSION: u8 = 1;
pub const MAX_FRAME: usize = koru_network_edge::collaborator::MAX_FRAME_BYTES;
pub const CHUNK_BYTES: usize = MAX_FRAME - 40;

/// What a `ResourceHeader` announces. Kind 2, the managed Manifest and
/// new-resource bundle, is decoded (and, structurally, encoded) so a session
/// can answer it unsupported before assembling anything; no session builds
/// one to send until its payload and transaction are reviewed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceHeaderKind {
    Content,
    ManagedManifest,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnavailableReason {
    Unsupported,
    GovernancePending,
    MissingAncestors,
    ResourceUnavailable,
    PayloadRefused,
}

pub enum Frame {
    Begin {
        workspace: WorkspaceId,
        genesis: FactId,
        generation: Generation,
        reference: BindingReference,
        nonce: [u8; 32],
    },
    Challenge {
        initiator: Context,
        provider: Context,
        reference: BindingReference,
        signature: [u8; 64],
    },
    Proof([u8; 64]),
    Ready,
    /// The sender's governance cut: a heartbeat, and what content made at
    /// another cut is checked against.
    GovernanceHave {
        cut: GovernanceCut,
    },
    Chunk {
        transfer: TransferId,
        offset: u32,
        bytes: Vec<u8>,
    },
    /// None requests a full snapshot, never a fabricated empty clock.
    ResourceHave {
        document: DocumentId,
        version: Option<loro::VersionVector>,
    },
    ResourceHeader {
        kind: ResourceHeaderKind,
        transfer: TransferId,
        cut: GovernanceCut,
        document: DocumentId,
        total: u32,
        frames: u16,
    },
    Accepted {
        transfer: TransferId,
    },
    Unavailable {
        reason: UnavailableReason,
        transfer: TransferId,
    },
}

fn invalid() -> Error {
    Error::bare(Code::InvalidRequest)
}

fn oversized() -> Error {
    Error::bare(Code::PayloadTooLarge)
}

struct Reader<'a>(&'a [u8]);
impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let result = self.0.get(..len).ok_or_else(invalid)?;
        self.0 = &self.0[len..];
        Ok(result)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| invalid())
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_be_bytes(self.array()?))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(self.array()?))
    }
    fn reference(&mut self) -> Result<BindingReference> {
        let len = usize::from(self.u16()?);
        if len == 0 || len > MAX_ENCODED_BYTES {
            return Err(oversized());
        }
        let bytes = self.take(len)?;
        let reference = BindingReference::decode(bytes).map_err(|_| invalid())?;
        if reference.encode().map_err(|_| invalid())?.as_slice() != bytes {
            return Err(invalid());
        }
        Ok(reference)
    }
    fn generation(&mut self) -> Result<Generation> {
        let tag = self.byte()?;
        let fact = self.array()?;
        match (tag, fact) {
            (0, id) if id == [0; 32] => Ok(Generation::Initial),
            (1, id) if id != [0; 32] => Ok(Generation::Granted(FactId(id))),
            _ => Err(invalid()),
        }
    }
    fn transfer(&mut self) -> Result<TransferId> {
        Ok(TransferId::from_bytes(self.array()?)?)
    }
    fn cut(&mut self) -> Result<GovernanceCut> {
        Ok(GovernanceCut::from_bytes(self.array()?)?)
    }
}

fn generation(out: &mut Vec<u8>, value: Generation) -> Result<()> {
    match value {
        Generation::Initial => {
            out.push(0);
            out.extend_from_slice(&[0; 32]);
        }
        Generation::Granted(id) if id.0 != [0; 32] => {
            out.push(1);
            out.extend_from_slice(&id.0);
        }
        _ => return Err(invalid()),
    }
    Ok(())
}

fn reference(out: &mut Vec<u8>, value: &BindingReference) -> Result<()> {
    let bytes = value.encode().map_err(|_| invalid())?;
    if bytes.is_empty() || bytes.len() > MAX_ENCODED_BYTES {
        return Err(oversized());
    }
    out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    out.extend_from_slice(&bytes);
    Ok(())
}

fn context(value: &Context) -> Result<Vec<u8>> {
    if value.scope != Scope::Live {
        return Err(invalid());
    }
    Ok(value.message()?)
}

fn target(document: DocumentId) -> Result<()> {
    if document.as_uuid().is_nil() {
        return Err(invalid());
    }
    Ok(())
}

// Encoding and decoding are implemented together below; their semantic
// relation to an authenticated session belongs to the future consumer.
impl Frame {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_FRAME {
            return Err(oversized());
        }
        let mut read = Reader(bytes);
        if read.array::<3>()? != [super::super::protocol::VERSION, FAMILY, VERSION] {
            return Err(invalid());
        }
        let frame = match read.byte()? {
            1 => Self::Begin {
                workspace: WorkspaceId::from_uuid(uuid::Uuid::from_bytes(read.array()?)),
                genesis: FactId(read.array()?),
                generation: read.generation()?,
                reference: read.reference()?,
                nonce: read.array()?,
            },
            2 => {
                let initiator = Context::decode(read.take(MESSAGE_LEN)?)?;
                let reference = read.reference()?;
                let provider = Context::decode(read.take(MESSAGE_LEN)?)?;
                Self::Challenge {
                    initiator,
                    provider,
                    reference,
                    signature: read.array()?,
                }
            }
            3 => Self::Proof(read.array()?),
            4 => Self::Ready,
            5 => Self::GovernanceHave { cut: read.cut()? },
            6 => {
                let transfer = read.transfer()?;
                let offset = read.u32()?;
                if read.0.is_empty() || read.0.len() > CHUNK_BYTES {
                    return Err(oversized());
                }
                let bytes = read.take(read.0.len())?.to_vec();
                Self::Chunk {
                    transfer,
                    offset,
                    bytes,
                }
            }
            7 => {
                let document = DocumentId::from_uuid(uuid::Uuid::from_bytes(read.array()?));
                let mode = read.byte()?;
                let len = usize::from(read.u16()?);
                let source = read.take(len)?;
                let version = match mode {
                    1 => Some(version::decode(source)?),
                    2 if len == 0 => None,
                    _ => return Err(invalid()),
                };
                Self::ResourceHave { document, version }
            }
            8 => {
                let kind = match read.byte()? {
                    1 => ResourceHeaderKind::Content,
                    2 => ResourceHeaderKind::ManagedManifest,
                    _ => return Err(invalid()),
                };
                Self::ResourceHeader {
                    kind,
                    transfer: read.transfer()?,
                    cut: read.cut()?,
                    document: DocumentId::from_uuid(uuid::Uuid::from_bytes(read.array()?)),
                    total: read.u32()?,
                    frames: read.u16()?,
                }
            }
            9 => Self::Accepted {
                transfer: read.transfer()?,
            },
            10 => {
                let reason = match read.byte()? {
                    1 => UnavailableReason::Unsupported,
                    2 => UnavailableReason::GovernancePending,
                    3 => UnavailableReason::MissingAncestors,
                    4 => UnavailableReason::ResourceUnavailable,
                    5 => UnavailableReason::PayloadRefused,
                    _ => return Err(invalid()),
                };
                Self::Unavailable {
                    reason,
                    transfer: read.transfer()?,
                }
            }
            _ => return Err(invalid()),
        };
        if !read.0.is_empty() {
            return Err(invalid());
        }
        // Validation is shared with the encoder. VV map order is semantic,
        // not a canonical byte constraint, so do not compare encoded bytes.
        frame.encode()?;
        Ok(frame)
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = vec![super::super::protocol::VERSION, FAMILY, VERSION];
        match self {
            Self::Begin {
                workspace,
                genesis,
                generation: member,
                reference: binding,
                nonce,
            } => {
                if workspace.as_uuid().is_nil() || genesis.0 == [0; 32] || *nonce == [0; 32] {
                    return Err(invalid());
                }
                out.push(1);
                out.extend_from_slice(workspace.as_uuid().as_bytes());
                out.extend_from_slice(&genesis.0);
                generation(&mut out, *member)?;
                reference(&mut out, binding)?;
                out.extend_from_slice(nonce);
            }
            Self::Challenge {
                initiator,
                provider,
                reference: binding,
                signature,
            } => {
                out.push(2);
                out.extend_from_slice(&context(initiator)?);
                reference(&mut out, binding)?;
                out.extend_from_slice(&context(provider)?);
                out.extend_from_slice(signature);
            }
            Self::Proof(signature) => {
                out.push(3);
                out.extend_from_slice(signature);
            }
            Self::Ready => out.push(4),
            Self::GovernanceHave { cut } => {
                out.push(5);
                out.extend_from_slice(&cut.bytes());
            }
            Self::Chunk {
                transfer,
                offset,
                bytes,
            } => {
                if bytes.is_empty() || bytes.len() > CHUNK_BYTES {
                    return Err(oversized());
                }
                out.push(6);
                out.extend_from_slice(&transfer.bytes());
                out.extend_from_slice(&offset.to_be_bytes());
                out.extend_from_slice(bytes);
            }
            Self::ResourceHave {
                document,
                version: source,
            } => {
                target(*document)?;
                out.push(7);
                out.extend_from_slice(document.as_uuid().as_bytes());
                match source {
                    Some(source) => {
                        let source = version::encode(source)?;
                        if source.len() > MAX_FRAME - 23 {
                            return Err(oversized());
                        }
                        out.push(1);
                        out.extend_from_slice(&(source.len() as u16).to_be_bytes());
                        out.extend_from_slice(&source);
                    }
                    None => {
                        out.push(2);
                        out.extend_from_slice(&0u16.to_be_bytes());
                    }
                }
            }
            Self::ResourceHeader {
                kind,
                transfer,
                cut,
                document,
                total,
                frames,
            } => {
                target(*document)?;
                if *total == 0
                    || *total as usize > MAX_BATCH_BYTES
                    || *frames == 0
                    || usize::from(*frames) > MAX_BATCH_FRAMES
                {
                    return Err(oversized());
                }
                out.extend_from_slice(&[
                    8,
                    match kind {
                        ResourceHeaderKind::Content => 1,
                        ResourceHeaderKind::ManagedManifest => 2,
                    },
                ]);
                out.extend_from_slice(&transfer.bytes());
                out.extend_from_slice(&cut.bytes());
                out.extend_from_slice(document.as_uuid().as_bytes());
                out.extend_from_slice(&total.to_be_bytes());
                out.extend_from_slice(&frames.to_be_bytes());
            }
            Self::Accepted { transfer } => {
                out.push(9);
                out.extend_from_slice(&transfer.bytes());
            }
            Self::Unavailable { reason, transfer } => {
                out.push(10);
                out.push(match reason {
                    UnavailableReason::Unsupported => 1,
                    UnavailableReason::GovernancePending => 2,
                    UnavailableReason::MissingAncestors => 3,
                    UnavailableReason::ResourceUnavailable => 4,
                    UnavailableReason::PayloadRefused => 5,
                });
                out.extend_from_slice(&transfer.bytes());
            }
        }
        if out.len() > MAX_FRAME {
            return Err(oversized());
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
