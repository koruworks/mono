// SPDX-License-Identifier: MPL-2.0

//! Canonical immutable material, NOT a verified foreign-authority token.

use super::*;
use crate::collaboration as history;
use crate::collaboration::{Governance, SignedFact, SignedGenesis};
use crate::profile_units::binding::{BindingReference, MAX_ENCODED_BYTES};
use reader::{Reader, append, json};

#[derive(Clone)]
pub struct Material {
    pub genesis: SignedGenesis,
    pub references: Vec<BindingReference>,
    pub facts: Vec<SignedFact>,
}

impl Material {
    pub fn from_governance(unit: &Governance) -> Result<Self> {
        Ok(Self {
            genesis: unit.genesis()?,
            references: unit.references()?.into_values().collect(),
            facts: unit.facts()?.into_values().collect(),
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.genesis.signature.len() != 64
            || self.references.len() > history::MAX_FACTS + 1
            || self.facts.len() > history::MAX_FACTS + history::MAX_MEMBER_PROFILES
        {
            return Err(invalid());
        }
        let mut refs = self
            .references
            .iter()
            .map(|value| Ok((value.id()?, value)))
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
        if profiles > history::MAX_MEMBER_PROFILES
            || self.facts.len() - profiles > history::MAX_FACTS
        {
            return Err(oversized());
        }
        let mut out = Vec::new();
        let genesis = serde_json::to_vec(&self.genesis).map_err(|_| invalid())?;
        put_json(&mut out, &genesis)?;
        append(
            &mut out,
            &(refs.len() as u16).to_be_bytes(),
            history::MAX_UNIT_BYTES,
        )?;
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
                history::MAX_UNIT_BYTES,
            )?;
            append(&mut out, &bytes, history::MAX_UNIT_BYTES)?;
        }
        append(
            &mut out,
            &(facts.len() as u16).to_be_bytes(),
            history::MAX_UNIT_BYTES,
        )?;
        for (_, fact) in facts {
            put_json(&mut out, &serde_json::to_vec(fact).map_err(|_| invalid())?)?;
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > history::MAX_UNIT_BYTES {
            return Err(oversized());
        }
        let mut reader = Reader::new(bytes);
        let len = reader.u32()?;
        let genesis: SignedGenesis = json(reader.take(len)?)?;
        if genesis.signature.len() != 64 {
            return Err(invalid());
        }
        let count = reader.u16()?;
        if count > history::MAX_FACTS + 1 || count > reader.remaining() / 2 {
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
            let id = reference.id()?;
            if previous.is_some_and(|previous| previous >= id) {
                return Err(invalid());
            }
            previous = Some(id);
            references.push(reference);
        }
        let count = reader.u16()?;
        if count > history::MAX_FACTS + history::MAX_MEMBER_PROFILES
            || count > reader.remaining() / 4
        {
            return Err(invalid());
        }
        let mut facts = Vec::with_capacity(count);
        let mut previous = None;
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
            if profiles > history::MAX_MEMBER_PROFILES || membership > history::MAX_FACTS {
                return Err(oversized());
            }
            let id = fact.id()?;
            if previous.is_some_and(|previous| previous >= id) {
                return Err(invalid());
            }
            previous = Some(id);
            facts.push(fact);
        }
        reader.end()?;
        Ok(Self {
            genesis,
            references,
            facts,
        })
    }
}

fn put_json(out: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    append(
        out,
        &u32::try_from(bytes.len())
            .map_err(|_| oversized())?
            .to_be_bytes(),
        history::MAX_UNIT_BYTES,
    )?;
    append(out, bytes, history::MAX_UNIT_BYTES)
}

fn fact_shape(fact: &SignedFact) -> Result<()> {
    if fact.signature.len() != 64 {
        return Err(invalid());
    }
    // id/signing_bytes does not enforce this unit-level bound.
    if fact.body.dependencies.len() > history::MAX_DEPENDENCIES {
        return Err(oversized());
    }
    Ok(())
}

#[cfg(test)]
mod tests;
