// SPDX-License-Identifier: MPL-2.0

//! Reversible Live1 payload codecs. Parsing is not authority, adoption,
//! persistence, a local-pending acknowledgement, or permission to publish.
//! Foreign consumers must enforce the host's internal-build gate and their
//! separately authenticated current source AND local/remote reader audiences.

use crate::{Code, Error, Result};

pub mod content;
pub mod governance;
pub mod manifest;
mod reader;
pub mod version;

const CUT_DOMAIN: &[u8] = b"koru:live-governance-cut:v1";
const TRANSFER_DOMAIN: &[u8] = b"koru:live-transfer:v1";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GovernanceCut([u8; 32]);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub struct TransferId([u8; 32]);

pub(super) fn invalid() -> Error {
    Error::bare(Code::InvalidRequest)
}

pub(super) fn oversized() -> Error {
    Error::bare(Code::PayloadTooLarge)
}

fn digest(domain: &[u8], bytes: &[u8]) -> [u8; 32] {
    let mut hash = blake3::Hasher::new();
    hash.update(domain);
    hash.update(&[0]);
    hash.update(bytes);
    *hash.finalize().as_bytes()
}

macro_rules! wire_digest {
    ($ty:ident) => {
        impl $ty {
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
    /// Material must come from the COMPLETE held unit, never a selected delta
    /// or terminal closure. This helper cannot turn untrusted material into
    /// an admission: consumers still compare their trusted full cut.
    pub fn of_governance(unit: &crate::collaboration::Governance) -> Result<Self> {
        let material = governance::Material::from_governance(unit)?;
        Ok(Self(digest(CUT_DOMAIN, &material.encode()?)))
    }
}
