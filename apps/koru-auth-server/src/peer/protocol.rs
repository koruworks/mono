// SPDX-License-Identifier: MPL-2.0

//! The membership session's frames: common version 1, family 20, membership
//! version 1, then a kind. Parsing confers no authority and no persistence:
//! a frame is only what it says until the session has checked who sent it.
//!
//! | Kind | Direction | Frame |
//! | --- | --- | --- |
//! | 1 Begin | opener to answerer | workspace, genesis, opener's generation and pinned reference, opener's nonce |
//! | 2 Challenge | answerer to opener | the context the opener must sign, the answerer's pinned reference, the answerer's context and its signature |
//! | 3 Proof | opener to answerer | the opener's signature over the context it was given |
//! | 4 Ready | answerer to opener | empty |
//! | 5 Have | either way, after Ready | the sender's cut and every fact id it holds |
//! | 6 Header | either way, after Ready | a transfer's id, size, counts and, for a terminal, its loss |
//! | 7 Chunk | either way, after a Header | a transfer's bytes at an offset |
//! | 8 Accepted | either way | the receiver took a transfer |
//! | 9 Unavailable | either way | the receiver did not, and why; with no transfer, the membership is over |
//!
//! The family byte keeps it apart from the Store's sessions on the same
//! channel (invitations use kinds 1 to 9 at that byte, bootstrap 10, Live 18,
//! attachments 19), which is how a host routes a session's first frame
//! ([`super::is_begin`]). The Live session's frames are the model; the
//! content frames are not here.

use koru_auth_core::binding::{BindingReference, MAX_ENCODED_BYTES};
use koru_auth_core::governance::history::{MAX_FACTS, MAX_MEMBER_PROFILES, MAX_UNIT_BYTES};
use koru_auth_core::governance::material::{GovernanceCut, TransferId};
use koru_auth_core::governance::{FactId, Generation};
use koru_auth_core::member_proof::{Context, MESSAGE_LEN, Scope};
use koru_auth_core::{ProfileId, WorkspaceId};

/// The common frame version every session on the channel starts with.
pub const COMMON_VERSION: u8 = 1;
/// The membership session's family byte. The channel's families so far:
/// invitation messages below 10, bootstrap 10, Live 18, attachments 19, this
/// session 20, and **21 reserved for Chat's session**, which brings it with
/// its route on the gateway's router when the Chat branch merges.
pub const FAMILY: u8 = 20;
pub const VERSION: u8 = 1;
/// The channel's frame bound.
pub const MAX_FRAME: usize = 64 * 1024;
/// A chunk's bytes: a frame less its header, transfer id and offset.
pub const CHUNK_BYTES: usize = MAX_FRAME - 40;
/// The most references a transfer may carry: one per Grant and the genesis
/// Owner's.
pub const MAX_REFERENCES: usize = MAX_FACTS + 1;
/// The most chunks one transfer may take.
pub const MAX_CHUNKS: usize = MAX_UNIT_BYTES.div_ceil(CHUNK_BYTES);

/// The first four bytes of every membership session.
pub const BEGIN: [u8; 4] = [COMMON_VERSION, FAMILY, VERSION, 1];

/// A frame that is not one this protocol sends. Nothing more is said about
/// it: an honest device never sends one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Malformed;

type Result<T> = std::result::Result<T, Malformed>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalMode {
    /// The sender removed the receiver.
    RecipientRemoved,
    /// The sender left.
    SenderLeaves,
}

/// A transfer that ends a membership: whose, at which generation, and the
/// loss fact that ends it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Terminal {
    pub mode: TerminalMode,
    pub profile: ProfileId,
    pub generation: Generation,
    pub loss: FactId,
}

/// Why a receiver did not take a transfer, or, with no transfer, why the
/// session's membership is over.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reason {
    Unsupported,
    /// A fact not authored by the peer at its generation.
    NoCurrentWitness,
    /// The receiver could not decide now; it may later.
    GovernancePending,
    /// A dependency neither held nor sent.
    MissingAncestors,
    /// The membership this session proved is over.
    AuthorityChanged,
    /// Not permitted, or past a bound.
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
    Have {
        cut: GovernanceCut,
        facts: Vec<FactId>,
    },
    Header {
        transfer: TransferId,
        total: u32,
        facts: u16,
        references: u16,
        terminal: Option<Terminal>,
    },
    Chunk {
        transfer: TransferId,
        offset: u32,
        bytes: Vec<u8>,
    },
    Accepted {
        transfer: TransferId,
    },
    Unavailable {
        reason: Reason,
        transfer: Option<TransferId>,
    },
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let result = self.0.get(..len).ok_or(Malformed)?;
        self.0 = &self.0[len..];
        Ok(result)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        self.take(N)?.try_into().map_err(|_| Malformed)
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
            return Err(Malformed);
        }
        let bytes = self.take(len)?;
        let reference = BindingReference::decode(bytes).map_err(|_| Malformed)?;
        if reference.encode().map_err(|_| Malformed)?.as_slice() != bytes {
            return Err(Malformed);
        }
        Ok(reference)
    }
    fn generation(&mut self) -> Result<Generation> {
        let tag = self.byte()?;
        let fact = self.array()?;
        match (tag, fact) {
            (0, id) if id == [0; 32] => Ok(Generation::Initial),
            (1, id) if id != [0; 32] => Ok(Generation::Granted(FactId(id))),
            _ => Err(Malformed),
        }
    }
    fn transfer(&mut self) -> Result<TransferId> {
        TransferId::from_bytes(self.array()?).map_err(|_| Malformed)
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
        _ => return Err(Malformed),
    }
    Ok(())
}

fn reference(out: &mut Vec<u8>, value: &BindingReference) -> Result<()> {
    let bytes = value.encode().map_err(|_| Malformed)?;
    if bytes.is_empty() || bytes.len() > MAX_ENCODED_BYTES {
        return Err(Malformed);
    }
    out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
    out.extend_from_slice(&bytes);
    Ok(())
}

/// A proof context, only ever of the membership scope.
fn context(value: &Context) -> Result<Vec<u8>> {
    if value.scope != Scope::Membership {
        return Err(Malformed);
    }
    value.message().map_err(|_| Malformed)
}

fn reason_byte(reason: Reason) -> u8 {
    match reason {
        Reason::Unsupported => 1,
        Reason::NoCurrentWitness => 2,
        Reason::GovernancePending => 3,
        Reason::MissingAncestors => 4,
        Reason::AuthorityChanged => 5,
        Reason::PayloadRefused => 6,
    }
}

fn reason_of(byte: u8) -> Result<Reason> {
    Ok(match byte {
        1 => Reason::Unsupported,
        2 => Reason::NoCurrentWitness,
        3 => Reason::GovernancePending,
        4 => Reason::MissingAncestors,
        5 => Reason::AuthorityChanged,
        6 => Reason::PayloadRefused,
        _ => return Err(Malformed),
    })
}

impl Frame {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_FRAME {
            return Err(Malformed);
        }
        let mut read = Reader(bytes);
        if read.array::<3>()? != [COMMON_VERSION, FAMILY, VERSION] {
            return Err(Malformed);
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
                let initiator = Context::decode(read.take(MESSAGE_LEN)?).map_err(|_| Malformed)?;
                let reference = read.reference()?;
                let provider = Context::decode(read.take(MESSAGE_LEN)?).map_err(|_| Malformed)?;
                Self::Challenge {
                    initiator,
                    provider,
                    reference,
                    signature: read.array()?,
                }
            }
            3 => Self::Proof(read.array()?),
            4 => Self::Ready,
            5 => {
                let cut = GovernanceCut::from_bytes(read.array()?).map_err(|_| Malformed)?;
                let count = usize::from(read.u16()?);
                if count > MAX_FACTS + MAX_MEMBER_PROFILES || count > read.0.len() / 32 {
                    return Err(Malformed);
                }
                let mut facts = Vec::with_capacity(count);
                for _ in 0..count {
                    facts.push(FactId(read.array()?));
                }
                Self::Have { cut, facts }
            }
            6 => {
                let purpose = read.byte()?;
                let transfer = read.transfer()?;
                let total = read.u32()?;
                let facts = read.u16()?;
                let references = read.u16()?;
                let terminal = match purpose {
                    1 => None,
                    2 => Some(Terminal {
                        mode: match read.byte()? {
                            1 => TerminalMode::RecipientRemoved,
                            2 => TerminalMode::SenderLeaves,
                            _ => return Err(Malformed),
                        },
                        profile: ProfileId::from_uuid(uuid::Uuid::from_bytes(read.array()?)),
                        generation: read.generation()?,
                        loss: FactId(read.array()?),
                    }),
                    _ => return Err(Malformed),
                };
                Self::Header {
                    transfer,
                    total,
                    facts,
                    references,
                    terminal,
                }
            }
            7 => {
                let transfer = read.transfer()?;
                let offset = read.u32()?;
                if read.0.is_empty() || read.0.len() > CHUNK_BYTES {
                    return Err(Malformed);
                }
                let bytes = read.take(read.0.len())?.to_vec();
                Self::Chunk {
                    transfer,
                    offset,
                    bytes,
                }
            }
            8 => Self::Accepted {
                transfer: read.transfer()?,
            },
            9 => {
                let reason = reason_of(read.byte()?)?;
                let transfer = read.array()?;
                Self::Unavailable {
                    reason,
                    transfer: if transfer == [0; 32] {
                        None
                    } else {
                        Some(TransferId::from_bytes(transfer).map_err(|_| Malformed)?)
                    },
                }
            }
            _ => return Err(Malformed),
        };
        if !read.0.is_empty() {
            return Err(Malformed);
        }
        // One canonical encoding: what decodes encodes back to exactly it.
        if frame.encode()? != bytes {
            return Err(Malformed);
        }
        Ok(frame)
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = vec![COMMON_VERSION, FAMILY, VERSION];
        match self {
            Self::Begin {
                workspace,
                genesis,
                generation: member,
                reference: binding,
                nonce,
            } => {
                if workspace.as_uuid().is_nil() || genesis.0 == [0; 32] || *nonce == [0; 32] {
                    return Err(Malformed);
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
            Self::Have { cut, facts } => {
                if facts.len() > MAX_FACTS + MAX_MEMBER_PROFILES
                    || facts.iter().any(|id| id.0 == [0; 32])
                    || facts.windows(2).any(|ids| ids[0] >= ids[1])
                {
                    return Err(Malformed);
                }
                out.push(5);
                out.extend_from_slice(&cut.bytes());
                out.extend_from_slice(&(facts.len() as u16).to_be_bytes());
                for fact in facts {
                    out.extend_from_slice(&fact.0);
                }
            }
            Self::Header {
                transfer,
                total,
                facts,
                references,
                terminal,
            } => {
                if *total == 0
                    || *total as usize > MAX_UNIT_BYTES
                    || usize::from(*facts) > MAX_FACTS + MAX_MEMBER_PROFILES
                    || *references == 0
                    || usize::from(*references) > MAX_REFERENCES
                {
                    return Err(Malformed);
                }
                out.push(6);
                out.push(if terminal.is_some() { 2 } else { 1 });
                out.extend_from_slice(&transfer.bytes());
                out.extend_from_slice(&total.to_be_bytes());
                out.extend_from_slice(&facts.to_be_bytes());
                out.extend_from_slice(&references.to_be_bytes());
                if let Some(terminal) = terminal {
                    if terminal.profile.as_uuid().is_nil() || terminal.loss.0 == [0; 32] {
                        return Err(Malformed);
                    }
                    out.push(match terminal.mode {
                        TerminalMode::RecipientRemoved => 1,
                        TerminalMode::SenderLeaves => 2,
                    });
                    out.extend_from_slice(terminal.profile.as_uuid().as_bytes());
                    generation(&mut out, terminal.generation)?;
                    out.extend_from_slice(&terminal.loss.0);
                }
            }
            Self::Chunk {
                transfer,
                offset,
                bytes,
            } => {
                if bytes.is_empty() || bytes.len() > CHUNK_BYTES {
                    return Err(Malformed);
                }
                out.push(7);
                out.extend_from_slice(&transfer.bytes());
                out.extend_from_slice(&offset.to_be_bytes());
                out.extend_from_slice(bytes);
            }
            Self::Accepted { transfer } => {
                out.push(8);
                out.extend_from_slice(&transfer.bytes());
            }
            Self::Unavailable { reason, transfer } => {
                out.push(9);
                out.push(reason_byte(*reason));
                out.extend_from_slice(&transfer.map(TransferId::bytes).unwrap_or([0; 32]));
            }
        }
        if out.len() > MAX_FRAME {
            return Err(Malformed);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
