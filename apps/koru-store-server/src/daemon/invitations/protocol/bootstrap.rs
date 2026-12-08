// SPDX-License-Identifier: MPL-2.0

//! Closed bootstrap allocation. Direction and authenticated exchange phase are
//! checked by the consumer, in addition to this strict bounded codec.
use super::*;
use koru_device::collaboration::member_read_proof::Context;
use koru_store_core::bootstrap::{Entry, ResourceHeader};
use koru_store_core::collaboration::{Action, Generation, SignedFact};

pub const CHUNK_BYTES: usize = MAX_FRAME - 2 - 32 - 8 - 8;
/// The bootstrap frames' own version byte, in the place every frame on
/// `koru/collab/1` keeps one. **2 since the Join stopped carrying blob
/// entries** (Q68, phase 2): an index from a build at 1 may list pictures and
/// files as blob entries, and a build at 1 requires them. Either side refuses
/// the other's first frame, so a copy on an older build fails to join at
/// once, before any proof, capture or stage, instead of after receiving
/// everything. Invitation messages and Live sessions keep [`VERSION`].
pub const BOOTSTRAP_VERSION: u8 = 2;
/// Tag of [`Frame::Begin`], the first frame a joiner sends to open a bootstrap
/// session.
pub const BEGIN_TAG: u8 = 10;
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Direction {
    ToProvider,
    ToJoiner,
}
pub enum Frame {
    Begin {
        workspace: WorkspaceId,
        genesis: FactId,
        generation: Generation,
        reference: BindingReference,
    },
    Challenge(Context),
    Proof([u8; 64]),
    IndexPage {
        cut: Digest,
        manifest: koru_store_core::DocumentId,
        governance: koru_store_core::DocumentId,
        offset: u64,
        total: u64,
        entries: Vec<Entry>,
    },
    Header(ResourceHeader),
    Chunk {
        cut: Digest,
        ordinal: u64,
        offset: u64,
        bytes: Vec<u8>,
    },
    Complete {
        cut: Digest,
        resources: u64,
    },
    NameSubmit(SignedFact),
    NameCommitted {
        workspace: WorkspaceId,
        genesis: FactId,
        fact: FactId,
    },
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
fn read_generation(read: &mut Reader<'_>) -> Result<Generation> {
    let tag = read.array::<1>()?[0];
    let bytes = read.array()?;
    match (tag, bytes == [0; 32]) {
        (0, true) => Ok(Generation::Initial),
        (1, false) => Ok(Generation::Granted(FactId(bytes))),
        _ => Err(invalid()),
    }
}
impl Frame {
    pub fn decode_for(bytes: &[u8], direction: Direction) -> Result<Self> {
        let frame = Self::decode(bytes)?;
        let actual = match &frame {
            Self::Begin { .. } | Self::Proof(_) | Self::NameSubmit(_) => Direction::ToProvider,
            _ => Direction::ToJoiner,
        };
        if actual != direction {
            return Err(invalid());
        }
        Ok(frame)
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = vec![BOOTSTRAP_VERSION];
        match self {
            Self::Begin {
                workspace,
                genesis,
                generation: member_generation,
                reference,
            } => {
                if workspace.as_uuid().is_nil() || genesis.0 == [0; 32] {
                    return Err(invalid());
                }
                out.push(BEGIN_TAG);
                out.extend_from_slice(workspace.as_uuid().as_bytes());
                out.extend_from_slice(&genesis.0);
                generation(&mut out, *member_generation)?;
                let reference = reference.encode().map_err(|_| invalid())?;
                if reference.len() > MAX_ENCODED_BYTES {
                    return Err(invalid());
                }
                out.extend_from_slice(
                    &u16::try_from(reference.len())
                        .map_err(|_| invalid())?
                        .to_be_bytes(),
                );
                out.extend(reference);
            }
            Self::Challenge(context) => {
                out.push(11);
                out.extend(context.message()?);
            }
            Self::Proof(signature) => {
                out.push(12);
                out.extend_from_slice(signature);
            }
            Self::IndexPage {
                cut,
                manifest,
                governance,
                offset,
                total,
                entries,
            } => {
                if cut.0 == [0; 32]
                    || manifest == governance
                    || entries.is_empty()
                    || *total == 0
                    || offset
                        .checked_add(u64::try_from(entries.len()).map_err(|_| invalid())?)
                        .is_none_or(|end| end > *total)
                {
                    return Err(invalid());
                }
                out.push(13);
                out.extend_from_slice(&cut.0);
                out.extend_from_slice(manifest.as_uuid().as_bytes());
                out.extend_from_slice(governance.as_uuid().as_bytes());
                out.extend_from_slice(&offset.to_be_bytes());
                out.extend_from_slice(&total.to_be_bytes());
                out.extend(serde_json::to_vec(entries).map_err(|_| invalid())?);
            }
            Self::Header(header) => {
                if header.cut.0 == [0; 32] || header.digest.0 == [0; 32] {
                    return Err(invalid());
                }
                out.push(14);
                out.extend_from_slice(&header.cut.0);
                out.extend_from_slice(&header.ordinal.to_be_bytes());
                out.extend_from_slice(&header.length.to_be_bytes());
                out.extend_from_slice(&header.digest.0);
            }
            Self::Chunk {
                cut,
                ordinal,
                offset,
                bytes,
            } => {
                if cut.0 == [0; 32] || bytes.is_empty() || bytes.len() > CHUNK_BYTES {
                    return Err(invalid());
                }
                out.push(15);
                out.extend_from_slice(&cut.0);
                out.extend_from_slice(&ordinal.to_be_bytes());
                out.extend_from_slice(&offset.to_be_bytes());
                out.extend_from_slice(bytes);
            }
            Self::Complete { cut, resources } => {
                if cut.0 == [0; 32] || *resources == 0 {
                    return Err(invalid());
                }
                out.push(16);
                out.extend_from_slice(&cut.0);
                out.extend_from_slice(&resources.to_be_bytes());
            }
            Self::NameSubmit(fact) => {
                let Action::SetMemberProfile(profile) = &fact.body.action else {
                    return Err(invalid());
                };
                profile.validate()?;
                if fact.signature.len() != 64 {
                    return Err(invalid());
                }
                let bytes = serde_json::to_vec(fact).map_err(|_| invalid())?;
                out.extend_from_slice(&[17, 1]);
                out.extend_from_slice(
                    &u32::try_from(bytes.len())
                        .map_err(|_| invalid())?
                        .to_be_bytes(),
                );
                out.extend(bytes);
            }
            Self::NameCommitted {
                workspace,
                genesis,
                fact,
            } => {
                if workspace.as_uuid().is_nil() || genesis.0 == [0; 32] || fact.0 == [0; 32] {
                    return Err(invalid());
                }
                out.extend_from_slice(&[17, 2]);
                out.extend_from_slice(workspace.as_uuid().as_bytes());
                out.extend_from_slice(&genesis.0);
                out.extend_from_slice(&fact.0);
            }
        }
        if out.len() > MAX_FRAME {
            return Err(invalid());
        }
        Ok(out)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < 2 || bytes.len() > MAX_FRAME || bytes[0] != BOOTSTRAP_VERSION {
            return Err(invalid());
        }
        let mut r = Reader(&bytes[2..]);
        let frame = match bytes[1] {
            BEGIN_TAG => {
                let workspace = WorkspaceId::from_uuid(uuid::Uuid::from_bytes(r.array()?));
                let genesis = FactId(r.array()?);
                let generation = read_generation(&mut r)?;
                let len = u16::from_be_bytes(r.array()?) as usize;
                if len > MAX_ENCODED_BYTES {
                    return Err(invalid());
                }
                Self::Begin {
                    workspace,
                    genesis,
                    generation,
                    reference: BindingReference::decode(r.take(len)?).map_err(|_| invalid())?,
                }
            }
            11 => {
                let context = Context::decode(r.0)?;
                r.0 = &[];
                Self::Challenge(context)
            }
            12 => Self::Proof(r.array()?),
            13 => {
                let cut = Digest(r.array()?);
                let manifest =
                    koru_store_core::DocumentId::from_uuid(uuid::Uuid::from_bytes(r.array()?));
                let governance =
                    koru_store_core::DocumentId::from_uuid(uuid::Uuid::from_bytes(r.array()?));
                let offset = u64::from_be_bytes(r.array()?);
                let total = u64::from_be_bytes(r.array()?);
                let entries = serde_json::from_slice(r.0).map_err(|_| invalid())?;
                r.0 = &[];
                Self::IndexPage {
                    cut,
                    manifest,
                    governance,
                    offset,
                    total,
                    entries,
                }
            }
            14 => Self::Header(ResourceHeader {
                cut: Digest(r.array()?),
                ordinal: u64::from_be_bytes(r.array()?),
                length: u64::from_be_bytes(r.array()?),
                digest: Digest(r.array()?),
            }),
            15 => {
                let cut = Digest(r.array()?);
                let ordinal = u64::from_be_bytes(r.array()?);
                let offset = u64::from_be_bytes(r.array()?);
                let bytes = r.0.to_vec();
                r.0 = &[];
                Self::Chunk {
                    cut,
                    ordinal,
                    offset,
                    bytes,
                }
            }
            16 => Self::Complete {
                cut: Digest(r.array()?),
                resources: u64::from_be_bytes(r.array()?),
            },
            17 => match r.array::<1>()?[0] {
                1 => {
                    let len = u32::from_be_bytes(r.array()?) as usize;
                    if len > MAX_FRAME - 7 {
                        return Err(invalid());
                    }
                    Self::NameSubmit(serde_json::from_slice(r.take(len)?).map_err(|_| invalid())?)
                }
                2 => Self::NameCommitted {
                    workspace: WorkspaceId::from_uuid(uuid::Uuid::from_bytes(r.array()?)),
                    genesis: FactId(r.array()?),
                    fact: FactId(r.array()?),
                },
                _ => return Err(invalid()),
            },
            _ => return Err(invalid()),
        };
        if !r.0.is_empty() || frame.encode()? != bytes {
            return Err(invalid());
        }
        Ok(frame)
    }
}

#[cfg(test)]
mod tests;
