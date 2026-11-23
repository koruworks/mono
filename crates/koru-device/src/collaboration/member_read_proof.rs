// SPDX-License-Identifier: MPL-2.0

//! Closed member read possession proof, with distinct bootstrap/live scopes.
//! The Agent parses the complete context and builds these bytes; an arbitrary
//! digest or fabricated admission Request is never a signing input.
use crate::{DevicePublicKey, SignatureBytes};
use koru_auth_core::governance::{Actor, FactId, Generation};
use koru_auth_core::{BindingEvidenceId, ProfileId, WorkspaceId};
use koru_store_core::{Code, Error, Result};

pub const DOMAIN: &[u8] = b"koru:workspace-member-read-proof:v1\0";
pub const CONTEXT_LEN: usize = 242;
pub const MESSAGE_LEN: usize = DOMAIN.len() + CONTEXT_LEN;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Scope {
    Bootstrap,
    Live,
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
fn invalid() -> Error {
    Error::bare(Code::InvalidRequest)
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
        bytes.push(match self.scope {
            Scope::Bootstrap => 1,
            Scope::Live => 2,
        });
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
        let scope = match read.array::<1>()?[0] {
            1 => Scope::Bootstrap,
            2 => Scope::Live,
            _ => return Err(invalid()),
        };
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
    pub fn verify(&self, key: &DevicePublicKey, signature: &[u8]) -> Result<()> {
        let refused = || Error::bare(Code::Forbidden);
        let signature: [u8; 64] = signature.try_into().map_err(|_| refused())?;
        let bytes = self.message().map_err(|_| refused())?;
        if key.verify_message(&bytes, SignatureBytes::from_bytes(signature)) {
            Ok(())
        } else {
            Err(refused())
        }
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
