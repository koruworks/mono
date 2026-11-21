// SPDX-License-Identifier: MPL-2.0

//! Closed presence framing. Decoding supplies no authority, admission, read
//! permit or source lifetime; the carrier owns all of those checks.
use super::{InvalidPresence, MAX_PAYLOAD_BYTES, Presence, PresenceId, VERSION};
use crate::collaboration::{Actor, BindingEvidenceId, FactId, Generation, MemberProfile};
use crate::{DocumentId, ProfileId, WorkspaceId};

#[cfg(test)]
mod tests;

pub const MAX_METADATA_BYTES: usize = 5079 + 2 + 4096;
pub const MAX_ALLOCATION_BYTES: usize = 5112 + 2 + 4096;
pub const MAX_OBSERVATION_BYTES: usize = 52 + MAX_PAYLOAD_BYTES;
pub const MAX_OWN_REQUEST_BYTES: usize = 36 + MAX_PAYLOAD_BYTES;
pub const MAX_LIVE_BYTES: usize = 71 + MAX_PAYLOAD_BYTES;
pub const LIVE_PREFIX: [u8; 4] = [1, 18, 1, 12];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceMeta {
    pub workspace: WorkspaceId,
    pub document: DocumentId,
    pub window: PresenceId,
    pub actor: Actor,
    pub generation: Generation,
    pub endpoint: [u8; 32],
    pub member: Option<MemberProfile>,
}

/// A window's presence join: `version | window:16`. Version 1 is the first
/// rung; version 2 (`views`) also says the window reads the payload's
/// version 2 (where a window looks, its pointer, whom it follows), and is
/// the only kind of window a Store sends one to. A Store before W16 refuses
/// a version-2 join (an invalid request), so a newer app on it has no
/// presence rather than a connection ended over and over.
///
/// Version 3 (`canvas`, W17) says the window also reads the payload's
/// version 3 (a canvas's camera and a pointer in canvas coordinates); a
/// window that joined with 2 is sent a member on a canvas as "away". A
/// Store before W17 refuses a version-3 join the same way, so a newer app
/// on it has no presence. `canvas` without `views` is not a join.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JoinAuth {
    pub window: PresenceId,
    pub views: bool,
    pub canvas: bool,
}

impl JoinAuth {
    /// What the window reads, as the Store sends it.
    pub fn reads(self) -> super::Reads {
        match (self.views, self.canvas) {
            (true, true) => super::Reads::Canvas,
            (true, false) => super::Reads::Views,
            _ => super::Reads::FirstRung,
        }
    }
    pub fn encode(self) -> Result<Vec<u8>, InvalidPresence> {
        nonzero(self.window)?;
        let version = match (self.views, self.canvas) {
            (true, true) => super::CANVAS_VERSION,
            (true, false) => super::VIEW_VERSION,
            (false, false) => VERSION,
            (false, true) => return Err(InvalidPresence),
        };
        let mut out = vec![version];
        out.extend_from_slice(self.window.as_bytes());
        Ok(out)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self, InvalidPresence> {
        let mut read = Read::bounded(bytes, 17)?;
        let (views, canvas) = match read.byte()? {
            VERSION => (false, false),
            super::VIEW_VERSION => (true, false),
            super::CANVAS_VERSION => (true, true),
            _ => return Err(InvalidPresence),
        };
        let value = Self {
            window: read.id()?,
            views,
            canvas,
        };
        read.finish()?;
        Ok(value)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceAllocation {
    pub receive_owner: PresenceId,
    pub subscription: PresenceId,
    pub metadata: SourceMeta,
}

impl SourceAllocation {
    pub fn encode(&self) -> Result<Vec<u8>, InvalidPresence> {
        nonzero(self.receive_owner)?;
        nonzero(self.subscription)?;
        let mut out = vec![VERSION];
        out.extend_from_slice(self.receive_owner.as_bytes());
        out.extend_from_slice(self.subscription.as_bytes());
        self.metadata.write(&mut out)?;
        Ok(out)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self, InvalidPresence> {
        let mut read = Read::bounded(bytes, MAX_ALLOCATION_BYTES)?;
        read.version()?;
        let value = Self {
            receive_owner: read.id()?,
            subscription: read.id()?,
            metadata: SourceMeta::read(&mut read)?,
        };
        read.finish()?;
        Ok(value)
    }
}

impl SourceMeta {
    fn write(&self, out: &mut Vec<u8>) -> Result<(), InvalidPresence> {
        for id in [
            self.workspace.as_uuid(),
            self.document.as_uuid(),
            self.window,
            self.actor.profile.as_uuid(),
        ] {
            nonzero(id)?;
        }
        out.extend_from_slice(self.workspace.as_uuid().as_bytes());
        out.extend_from_slice(self.document.as_uuid().as_bytes());
        out.extend_from_slice(self.window.as_bytes());
        out.extend_from_slice(self.actor.profile.as_uuid().as_bytes());
        out.extend_from_slice(&self.actor.device);
        out.extend_from_slice(&self.actor.binding.0);
        match self.generation {
            Generation::Initial => {
                out.push(0);
                out.extend_from_slice(&[0; 32]);
            }
            Generation::Granted(id) if id.0 != [0; 32] => {
                out.push(1);
                out.extend_from_slice(&id.0);
            }
            _ => return Err(InvalidPresence),
        }
        out.extend_from_slice(&self.endpoint);
        out.push(match &self.member {
            None => 0,
            Some(member) if member.icon.is_some() => 2,
            Some(_) => 1,
        });
        if let Some(member) = &self.member {
            if member.name.len() > 800 || member.color.as_ref().is_some_and(|s| s.len() > 4096) {
                return Err(InvalidPresence);
            }
            member.validate().map_err(|_| InvalidPresence)?;
            string(out, &member.name);
            out.push(u8::from(member.color.is_some()));
            if let Some(color) = &member.color {
                string(out, color);
            }
            if let Some(icon) = &member.icon {
                string(out, icon);
            }
        }
        Ok(())
    }
    fn read(read: &mut Read<'_>) -> Result<Self, InvalidPresence> {
        let workspace = WorkspaceId::from_uuid(read.id()?);
        let document = DocumentId::from_uuid(read.id()?);
        let window = read.id()?;
        let actor = Actor {
            profile: ProfileId::from_uuid(read.id()?),
            device: read.array()?,
            binding: BindingEvidenceId(read.array()?),
        };
        let tag = read.byte()?;
        let fact = read.array()?;
        let generation = match (tag, fact) {
            (0, fact) if fact == [0; 32] => Generation::Initial,
            (1, fact) if fact != [0; 32] => Generation::Granted(FactId(fact)),
            _ => return Err(InvalidPresence),
        };
        let endpoint = read.array()?;
        let member = match read.byte()? {
            0 => None,
            tag @ (1 | 2) => {
                let name = read.string(800)?;
                let color = match read.byte()? {
                    0 => None,
                    1 => Some(read.string(4096)?),
                    _ => return Err(InvalidPresence),
                };
                let icon = if tag == 2 {
                    Some(read.string(4096)?)
                } else {
                    None
                };
                let member = MemberProfile { name, color, icon };
                member.validate().map_err(|_| InvalidPresence)?;
                Some(member)
            }
            _ => return Err(InvalidPresence),
        };
        Ok(Self {
            workspace,
            document,
            window,
            actor,
            generation,
            endpoint,
            member,
        })
    }
}

/// Sender operations cannot represent the Store-only terminal observation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OwnChange {
    Update {
        sequence: u64,
        privacy: u64,
        state: Presence,
    },
    Clear {
        sequence: u64,
        privacy: u64,
    },
    Retire {
        sequence: u64,
        privacy: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnRequest {
    pub subscription: PresenceId,
    pub change: OwnChange,
}

impl OwnRequest {
    pub fn encode(&self) -> Result<Vec<u8>, InvalidPresence> {
        nonzero(self.subscription)?;
        let (op, sequence, privacy, payload) = self.change.parts()?;
        let mut out = vec![VERSION, op];
        out.extend_from_slice(self.subscription.as_bytes());
        counters(&mut out, sequence, privacy, &payload);
        Ok(out)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self, InvalidPresence> {
        let mut read = Read::bounded(bytes, MAX_OWN_REQUEST_BYTES)?;
        read.version()?;
        let op = read.byte()?;
        let subscription = read.id()?;
        let change = OwnChange::read(op, &mut read)?;
        read.finish()?;
        Ok(Self {
            subscription,
            change,
        })
    }
}

impl OwnChange {
    fn parts(&self) -> Result<(u8, u64, u64, Vec<u8>), InvalidPresence> {
        let (op, sequence, privacy, payload) = match self {
            Self::Update {
                sequence,
                privacy,
                state,
            } => (2, *sequence, *privacy, state.encode()?),
            Self::Clear { sequence, privacy } if *privacy > 0 => (3, *sequence, *privacy, vec![]),
            Self::Retire { sequence, privacy } => (4, *sequence, *privacy, vec![]),
            _ => return Err(InvalidPresence),
        };
        if sequence == 0 {
            return Err(InvalidPresence);
        }
        Ok((op, sequence, privacy, payload))
    }
    fn read(op: u8, read: &mut Read<'_>) -> Result<Self, InvalidPresence> {
        let sequence = read.u64()?;
        let privacy = read.u64()?;
        let len = read.u16()? as usize;
        if sequence == 0 || len > MAX_PAYLOAD_BYTES {
            return Err(InvalidPresence);
        }
        let payload = read.take(len)?;
        match (op, len) {
            (2, _) => Ok(Self::Update {
                sequence,
                privacy,
                state: Presence::decode(payload)?,
            }),
            (3, 0) if privacy > 0 => Ok(Self::Clear { sequence, privacy }),
            (4, 0) => Ok(Self::Retire { sequence, privacy }),
            _ => Err(InvalidPresence),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveOperation {
    Admit,
    Change(OwnChange),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveObservation {
    pub document: DocumentId,
    pub window: PresenceId,
    pub subscription: PresenceId,
    pub operation: LiveOperation,
}
impl LiveObservation {
    pub fn encode(&self) -> Result<Vec<u8>, InvalidPresence> {
        for id in [self.document.as_uuid(), self.window, self.subscription] {
            nonzero(id)?;
        }
        let (op, seq, privacy, payload) = match &self.operation {
            LiveOperation::Admit => (1, 0, 0, vec![]),
            LiveOperation::Change(change) => change.parts()?,
        };
        let mut out = LIVE_PREFIX.to_vec();
        out.extend_from_slice(self.document.as_uuid().as_bytes());
        out.extend_from_slice(self.window.as_bytes());
        out.extend_from_slice(self.subscription.as_bytes());
        out.push(op);
        counters(&mut out, seq, privacy, &payload);
        Ok(out)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self, InvalidPresence> {
        let mut read = Read::bounded(bytes, MAX_LIVE_BYTES)?;
        if read.array::<4>()? != LIVE_PREFIX {
            return Err(InvalidPresence);
        }
        let document = DocumentId::from_uuid(read.id()?);
        let window = read.id()?;
        let subscription = read.id()?;
        let op = read.byte()?;
        let operation = if op == 1 {
            if read.u64()? != 0 || read.u64()? != 0 || read.u16()? != 0 {
                return Err(InvalidPresence);
            }
            LiveOperation::Admit
        } else {
            LiveOperation::Change(OwnChange::read(op, &mut read)?)
        };
        read.finish()?;
        Ok(Self {
            document,
            window,
            subscription,
            operation,
        })
    }
}

/// Retired has no sender counters or payload. Only the trusted Store owner
/// adapter may publish it, after retiring/purging the original source queue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerObservation {
    Admitted {
        owner: PresenceId,
        subscription: PresenceId,
        metadata: SourceMeta,
    },
    Update {
        owner: PresenceId,
        subscription: PresenceId,
        sequence: u64,
        privacy: u64,
        state: Presence,
    },
    Clear {
        owner: PresenceId,
        subscription: PresenceId,
        sequence: u64,
        privacy: u64,
    },
    Retired {
        owner: PresenceId,
        subscription: PresenceId,
    },
}

impl ServerObservation {
    pub fn encode(&self) -> Result<Vec<u8>, InvalidPresence> {
        let (op, owner, sub, seq, privacy, payload) = match self {
            Self::Admitted {
                owner,
                subscription,
                metadata,
            } => {
                let mut payload = vec![];
                metadata.write(&mut payload)?;
                (1, owner, subscription, 0, 0, payload)
            }
            Self::Update {
                owner,
                subscription,
                sequence,
                privacy,
                state,
            } => {
                if *sequence == 0 {
                    return Err(InvalidPresence);
                }
                (2, owner, subscription, *sequence, *privacy, state.encode()?)
            }
            Self::Clear {
                owner,
                subscription,
                sequence,
                privacy,
            } => {
                if *sequence == 0 || *privacy == 0 {
                    return Err(InvalidPresence);
                }
                (3, owner, subscription, *sequence, *privacy, vec![])
            }
            Self::Retired {
                owner,
                subscription,
            } => (4, owner, subscription, 0, 0, vec![]),
        };
        nonzero(*owner)?;
        nonzero(*sub)?;
        let mut out = vec![VERSION, op];
        out.extend_from_slice(owner.as_bytes());
        out.extend_from_slice(sub.as_bytes());
        counters(&mut out, seq, privacy, &payload);
        Ok(out)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self, InvalidPresence> {
        let mut read = Read::bounded(bytes, MAX_OBSERVATION_BYTES)?;
        read.version()?;
        let op = read.byte()?;
        let owner = read.id()?;
        let subscription = read.id()?;
        let sequence = read.u64()?;
        let privacy = read.u64()?;
        let len = read.u16()? as usize;
        if len > MAX_PAYLOAD_BYTES {
            return Err(InvalidPresence);
        }
        let payload = read.take(len)?;
        read.finish()?;
        match op {
            1 if sequence == 0 && privacy == 0 => {
                let mut meta = Read::bounded(payload, MAX_METADATA_BYTES)?;
                let metadata = SourceMeta::read(&mut meta)?;
                meta.finish()?;
                Ok(Self::Admitted {
                    owner,
                    subscription,
                    metadata,
                })
            }
            2 if sequence > 0 => Ok(Self::Update {
                owner,
                subscription,
                sequence,
                privacy,
                state: Presence::decode(payload)?,
            }),
            3 if sequence > 0 && privacy > 0 && len == 0 => Ok(Self::Clear {
                owner,
                subscription,
                sequence,
                privacy,
            }),
            4 if sequence == 0 && privacy == 0 && len == 0 => Ok(Self::Retired {
                owner,
                subscription,
            }),
            _ => Err(InvalidPresence),
        }
    }
}

fn counters(out: &mut Vec<u8>, sequence: u64, privacy: u64, payload: &[u8]) {
    out.extend_from_slice(&sequence.to_be_bytes());
    out.extend_from_slice(&privacy.to_be_bytes());
    out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    out.extend_from_slice(payload);
}

fn nonzero(id: PresenceId) -> Result<(), InvalidPresence> {
    if id.is_nil() {
        Err(InvalidPresence)
    } else {
        Ok(())
    }
}
fn string(out: &mut Vec<u8>, value: &str) {
    out.extend_from_slice(&(value.len() as u16).to_be_bytes());
    out.extend_from_slice(value.as_bytes());
}

struct Read<'a>(&'a [u8]);
impl<'a> Read<'a> {
    fn bounded(bytes: &'a [u8], max: usize) -> Result<Self, InvalidPresence> {
        if bytes.len() > max {
            return Err(InvalidPresence);
        }
        Ok(Self(bytes))
    }
    fn take(&mut self, len: usize) -> Result<&'a [u8], InvalidPresence> {
        let bytes = self.0.get(..len).ok_or(InvalidPresence)?;
        self.0 = &self.0[len..];
        Ok(bytes)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N], InvalidPresence> {
        self.take(N)?.try_into().map_err(|_| InvalidPresence)
    }
    fn byte(&mut self) -> Result<u8, InvalidPresence> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, InvalidPresence> {
        Ok(u16::from_be_bytes(self.array()?))
    }
    fn u64(&mut self) -> Result<u64, InvalidPresence> {
        Ok(u64::from_be_bytes(self.array()?))
    }
    fn id(&mut self) -> Result<PresenceId, InvalidPresence> {
        let id = PresenceId::from_bytes(self.array()?);
        nonzero(id)?;
        Ok(id)
    }
    fn version(&mut self) -> Result<(), InvalidPresence> {
        if self.byte()? != VERSION {
            return Err(InvalidPresence);
        }
        Ok(())
    }
    fn string(&mut self, max: usize) -> Result<String, InvalidPresence> {
        let len = self.u16()? as usize;
        if len > max {
            return Err(InvalidPresence);
        }
        std::str::from_utf8(self.take(len)?)
            .map(str::to_owned)
            .map_err(|_| InvalidPresence)
    }
    fn finish(&self) -> Result<(), InvalidPresence> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(InvalidPresence)
        }
    }
}
