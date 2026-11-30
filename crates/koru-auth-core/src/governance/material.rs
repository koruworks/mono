// SPDX-License-Identifier: MPL-2.0

//! A governance as canonical material: the bytes two members' devices
//! exchange to compare and carry membership, and the digests named over
//! them. Canonical immutable material, **not** a verified foreign-authority
//! token: decoding checks shape, order and bounds, never signatures, pins or
//! who may have sent it.
//!
//! [`GovernanceCut`] names a holder's complete held material; it is only
//! ever computed from everything a holder holds, never from a selected delta
//! or a terminal closure, so two holders with equal cuts hold the same set.
//! [`TransferId`] names one transfer's payload.
//!
//! These lived in the Store (`collaborator_live`) while only the Store's Live
//! sessions carried membership. They are here so auth can carry it too
//! without a Store; the Store re-exports them at their old paths.

use super::history::{MAX_DEPENDENCIES, MAX_FACTS, MAX_MEMBER_PROFILES, MAX_UNIT_BYTES};
use super::{FactId, GovernanceError, SignedFact, SignedGenesis};
use crate::binding::{BindingReference, MAX_ENCODED_BYTES};

type Result<T> = std::result::Result<T, GovernanceError>;

const CUT_DOMAIN: &[u8] = b"koru:live-governance-cut:v1";
const TRANSFER_DOMAIN: &[u8] = b"koru:live-transfer:v1";

fn invalid() -> GovernanceError {
    GovernanceError::Invalid
}

fn oversized() -> GovernanceError {
    GovernanceError::TooLarge
}

fn digest(domain: &[u8], bytes: &[u8]) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(domain);
    hash.update(&[0]);
    hash.update(bytes);
    *hash.finalize().as_bytes()
}

/// The digest of a holder's complete held material.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GovernanceCut([u8; 32]);

/// The digest of one transfer's payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct TransferId([u8; 32]);

macro_rules! wire_digest {
    ($ty:ident) => {
        impl $ty {
            /// A digest read off the wire. All zeroes is never one.
            pub fn from_bytes(bytes: [u8; 32]) -> Result<Self> {
                if bytes == [0; 32] {
                    return Err(invalid());
                }
                Ok(Self(bytes))
            }
            pub fn bytes(self) -> [u8; 32] {
                self.0
            }
        }
    };
}
wire_digest!(GovernanceCut);
wire_digest!(TransferId);

impl TransferId {
    pub fn of_payload(bytes: &[u8]) -> Self {
        Self(digest(TRANSFER_DOMAIN, bytes))
    }
}

impl GovernanceCut {
    /// The cut of `material`, which must be a holder's COMPLETE held
    /// governance. This cannot turn untrusted material into an admission:
    /// consumers still compare their own trusted full cut.
    pub fn of_material(material: &Material) -> Result<Self> {
        Ok(Self(digest(CUT_DOMAIN, &material.encode()?)))
    }
}

/// A genesis with references and facts, in any order; encoded canonically
/// (references then facts, each in id order). No `Debug`: members' names
/// are in the facts.
#[derive(Clone, PartialEq, Eq)]
pub struct Material {
    pub genesis: SignedGenesis,
    pub references: Vec<BindingReference>,
    pub facts: Vec<SignedFact>,
}

impl Material {
    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.genesis.signature.len() != 64
            || self.references.len() > MAX_FACTS + 1
            || self.facts.len() > MAX_FACTS + MAX_MEMBER_PROFILES
        {
            return Err(invalid());
        }
        let mut refs = self
            .references
            .iter()
            .map(|value| Ok((value.id().map_err(|_| invalid())?, value)))
            .collect::<Result<Vec<_>>>()?;
        refs.sort_by_key(|(id, _)| *id);
        if refs.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(invalid());
        }
        let mut facts = self
            .facts
            .iter()
            .map(|value| {
                fact_shape(value)?;
                Ok((value.id()?, value))
            })
            .collect::<Result<Vec<_>>>()?;
        facts.sort_by_key(|(id, _)| *id);
        if facts.windows(2).any(|pair| pair[0].0 == pair[1].0) {
            return Err(invalid());
        }
        let profiles = self
            .facts
            .iter()
            .filter(|value| value.body.action.is_member_profile())
            .count();
        if profiles > MAX_MEMBER_PROFILES || self.facts.len() - profiles > MAX_FACTS {
            return Err(oversized());
        }
        let mut out = Vec::new();
        let genesis = serde_json::to_vec(&self.genesis).map_err(|_| invalid())?;
        put_json(&mut out, &genesis)?;
        append(&mut out, &(refs.len() as u16).to_be_bytes())?;
        for (_, reference) in refs {
            let bytes = reference.encode().map_err(|_| invalid())?;
            if bytes.len() > MAX_ENCODED_BYTES {
                return Err(invalid());
            }
            append(
                &mut out,
                &u16::try_from(bytes.len())
                    .map_err(|_| oversized())?
                    .to_be_bytes(),
            )?;
            append(&mut out, &bytes)?;
        }
        append(&mut out, &(facts.len() as u16).to_be_bytes())?;
        for (_, fact) in facts {
            put_json(&mut out, &serde_json::to_vec(fact).map_err(|_| invalid())?)?;
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_UNIT_BYTES {
            return Err(oversized());
        }
        let mut reader = Reader(bytes);
        let len = reader.u32()?;
        let genesis: SignedGenesis = json(reader.take(len)?)?;
        if genesis.signature.len() != 64 {
            return Err(invalid());
        }
        let count = reader.u16()?;
        if count > MAX_FACTS + 1 || count > reader.remaining() / 2 {
            return Err(invalid());
        }
        let mut references = Vec::with_capacity(count);
        let mut previous = None;
        for _ in 0..count {
            let len = reader.u16()?;
            if len > MAX_ENCODED_BYTES {
                return Err(invalid());
            }
            let bytes = reader.take(len)?;
            let reference = BindingReference::decode(bytes).map_err(|_| invalid())?;
            if reference.encode().map_err(|_| invalid())? != bytes {
                return Err(invalid());
            }
            let id = reference.id().map_err(|_| invalid())?;
            if previous.is_some_and(|previous| previous >= id) {
                return Err(invalid());
            }
            previous = Some(id);
            references.push(reference);
        }
        let count = reader.u16()?;
        if count > MAX_FACTS + MAX_MEMBER_PROFILES || count > reader.remaining() / 4 {
            return Err(invalid());
        }
        let mut facts = Vec::with_capacity(count);
        let mut previous: Option<FactId> = None;
        let mut profiles = 0;
        let mut membership = 0;
        for _ in 0..count {
            let len = reader.u32()?;
            let fact: SignedFact = json(reader.take(len)?)?;
            fact_shape(&fact)?;
            if fact.body.action.is_member_profile() {
                profiles += 1;
            } else {
                membership += 1;
            }
            if profiles > MAX_MEMBER_PROFILES || membership > MAX_FACTS {
                return Err(oversized());
            }
            let id = fact.id()?;
            if previous.is_some_and(|previous| previous >= id) {
                return Err(invalid());
            }
            previous = Some(id);
            facts.push(fact);
        }
        if !reader.0.is_empty() {
            return Err(invalid());
        }
        Ok(Self {
            genesis,
            references,
            facts,
        })
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn remaining(&self) -> usize {
        self.0.len()
    }
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let bytes = self.0.get(..len).ok_or_else(invalid)?;
        self.0 = &self.0[len..];
        Ok(bytes)
    }
    fn u16(&mut self) -> Result<usize> {
        let bytes: [u8; 2] = self.take(2)?.try_into().map_err(|_| invalid())?;
        Ok(u16::from_be_bytes(bytes) as usize)
    }
    fn u32(&mut self) -> Result<usize> {
        let bytes: [u8; 4] = self.take(4)?.try_into().map_err(|_| invalid())?;
        Ok(u32::from_be_bytes(bytes) as usize)
    }
}

fn append(out: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    if out
        .len()
        .checked_add(bytes.len())
        .is_none_or(|len| len > MAX_UNIT_BYTES)
    {
        return Err(oversized());
    }
    out.extend_from_slice(bytes);
    Ok(())
}

fn put_json(out: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    append(
        out,
        &u32::try_from(bytes.len())
            .map_err(|_| oversized())?
            .to_be_bytes(),
    )?;
    append(out, bytes)
}

/// A value read back exactly as it encodes: anything else (spacing, key
/// order, trailing bytes) is not the canonical value.
fn json<T: serde::de::DeserializeOwned + serde::Serialize>(bytes: &[u8]) -> Result<T> {
    let value: T = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    if serde_json::to_vec(&value).map_err(|_| invalid())? != bytes {
        return Err(invalid());
    }
    Ok(value)
}

fn fact_shape(fact: &SignedFact) -> Result<()> {
    if fact.signature.len() != 64 {
        return Err(invalid());
    }
    // id/signing_bytes does not enforce this unit-level bound.
    if fact.body.dependencies.len() > MAX_DEPENDENCIES {
        return Err(oversized());
    }
    Ok(())
}

#[cfg(test)]
mod tests;
