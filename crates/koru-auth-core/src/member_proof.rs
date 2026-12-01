// SPDX-License-Identifier: MPL-2.0

//! The member read possession proof: what a member's device signs to prove,
//! to another member's device, that it is the pinned device of a current
//! member, for one session. Closed and fixed-width, with a distinct scope per
//! use, so a proof made for one kind of session never passes for another.
//! The Agent parses the complete context and builds these bytes; an
//! arbitrary digest or fabricated admission Request is never a signing input.
//!
//! This lived with the device keys while only the Store's sessions used it;
//! it is here so auth's membership session can use it with no Store. The
//! device crate re-exports it at its old path.

use crate::governance::{Actor, FactId, Generation, GovernanceError};
use crate::{BindingEvidenceId, ProfileId, WorkspaceId};

type Result<T> = std::result::Result<T, GovernanceError>;

pub const DOMAIN: &[u8] = b"koru:workspace-member-read-proof:v1\0";
pub const CONTEXT_LEN: usize = 242;
pub const MESSAGE_LEN: usize = DOMAIN.len() + CONTEXT_LEN;

/// Which session a proof is for. Each is its own byte in the signed message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scope {
    /// A joiner's bootstrap from a member's device.
    Bootstrap,
    /// A Live session between members' devices (page content).
    Live,
    /// Auth's membership session between members' devices.
    Membership,
    // 4 is reserved for Chat's session, which adds the scope (and the
    // Agent signer's support for it) when the Chat branch merges, so a
    // Membership or Live proof never admits a Chat session.
}

impl Scope {
    fn byte(self) -> u8 {
        match self {
            Self::Bootstrap => 1,
            Self::Live => 2,
            Self::Membership => 3,
        }
    }

    fn of(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::Bootstrap),
            2 => Some(Self::Live),
            3 => Some(Self::Membership),
            _ => None,
        }
    }
}

#[derive(Clone, Eq, PartialEq)]
pub struct Context {
    pub workspace: WorkspaceId,
    pub genesis: FactId,
    pub actor: Actor,
    pub generation: Generation,
    pub claimant_endpoint: [u8; 32],
    pub provider_endpoint: [u8; 32],
    pub scope: Scope,
    pub nonce: [u8; 32],
}

fn invalid() -> GovernanceError {
    GovernanceError::Invalid
}

impl Context {
    /// Exact purpose input and signed message. No variable-width fields.
    pub fn message(&self) -> Result<Vec<u8>> {
        if self.workspace.as_uuid().is_nil()
            || self.actor.profile.as_uuid().is_nil()
            || self.genesis.0 == [0; 32]
            || self.nonce == [0; 32]
            || self.claimant_endpoint == [0; 32]
            || self.provider_endpoint == [0; 32]
        {
            return Err(invalid());
        }
        let mut bytes = Vec::with_capacity(MESSAGE_LEN);
        bytes.extend_from_slice(DOMAIN);
        bytes.extend_from_slice(self.workspace.as_uuid().as_bytes());
        bytes.extend_from_slice(&self.genesis.0);
        bytes.extend_from_slice(self.actor.profile.as_uuid().as_bytes());
        bytes.extend_from_slice(&self.actor.device);
        bytes.extend_from_slice(&self.actor.binding.0);
        match self.generation {
            Generation::Initial => {
                bytes.push(0);
                bytes.extend_from_slice(&[0; 32]);
            }
            Generation::Granted(id) if id.0 != [0; 32] => {
                bytes.push(1);
                bytes.extend_from_slice(&id.0);
            }
            Generation::Granted(_) => return Err(invalid()),
        }
        bytes.extend_from_slice(&self.claimant_endpoint);
        bytes.extend_from_slice(&self.provider_endpoint);
        bytes.push(self.scope.byte());
        bytes.extend_from_slice(&self.nonce);
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != MESSAGE_LEN {
            return Err(invalid());
        }
        let mut read = Reader(bytes.strip_prefix(DOMAIN).ok_or_else(invalid)?);
        let workspace = WorkspaceId::from_uuid(uuid::Uuid::from_bytes(read.array()?));
        let genesis = FactId(read.array()?);
        let actor = Actor {
            profile: ProfileId::from_uuid(uuid::Uuid::from_bytes(read.array()?)),
            device: read.array()?,
            binding: BindingEvidenceId(read.array()?),
        };
        let tag = read.array::<1>()?[0];
        let payload = FactId(read.array()?);
        let generation = match (tag, payload.0 == [0; 32]) {
            (0, true) => Generation::Initial,
            (1, false) => Generation::Granted(payload),
            _ => return Err(invalid()),
        };
        let claimant_endpoint = read.array()?;
        let provider_endpoint = read.array()?;
        let scope = Scope::of(read.array::<1>()?[0]).ok_or_else(invalid)?;
        let context = Self {
            workspace,
            genesis,
            actor,
            generation,
            claimant_endpoint,
            provider_endpoint,
            scope,
            nonce: read.array()?,
        };
        if !read.0.is_empty() || context.message()? != bytes {
            return Err(invalid());
        }
        Ok(context)
    }

    /// Whether `signature` is the device key `public_key`'s signature over
    /// exactly this context. Anything else is [`GovernanceError::Refused`].
    pub fn verify(&self, public_key: &[u8; 32], signature: &[u8]) -> Result<()> {
        use ed25519_dalek::Verifier as _;
        let refused = || GovernanceError::Refused;
        let signature: [u8; 64] = signature.try_into().map_err(|_| refused())?;
        let bytes = self.message().map_err(|_| refused())?;
        ed25519_dalek::VerifyingKey::from_bytes(public_key)
            .and_then(|key| key.verify(&bytes, &ed25519_dalek::Signature::from_bytes(&signature)))
            .map_err(|_| refused())
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        if self.0.len() < N {
            return Err(invalid());
        }
        let (value, remaining) = self.0.split_at(N);
        self.0 = remaining;
        value.try_into().map_err(|_| invalid())
    }
}

#[cfg(test)]
mod tests;
