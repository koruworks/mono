// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::BlobHash;
use crate::collaboration::ResourceDescriptor;
use crate::scoped_content::Context;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BlobRequest {
    Presence,
    Range { offset: u64, length: usize },
}
impl BlobRequest {
    pub fn validate(self) -> Result<()> {
        if let Self::Range { offset, length } = self {
            if length > MAX_RANGE || offset.checked_add(length as u64).is_none() {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

/// No MIME, size, filename or private origin. Range bytes preserve the existing
/// unverified-range contract; a complete transfer needs separate integrity work.
#[derive(Debug, Eq, PartialEq)]
pub enum BlobValue {
    Presence {
        hash: BlobHash,
        available: bool,
    },
    Range {
        hash: BlobHash,
        offset: u64,
        bytes: Option<Vec<u8>>,
    },
}

/// Host-owned local object medium, never caller-installed authority or a public
/// wire provider. Methods run outside Store/current/SQL fences.
pub trait ObjectReader: Send + Sync {
    fn has(&self, hash: &BlobHash) -> Result<bool>;
    /// Must perform a bounded range read, never BlobStore's whole-file default.
    fn read_range(&self, hash: &BlobHash, offset: u64, length: usize) -> Result<Vec<u8>>;
}

/// Trusted repository publication check, not a caller DTO or access token.
pub struct BlobCheck {
    pub descriptor: ResourceDescriptor,
    pub governance: DocumentId,
    pub governance_version: VersionVector,
    pub seal: FactId,
    pub hash: BlobHash,
}

pub struct PreparedBlobRead {
    pub(crate) check: BlobCheck,
    pub(crate) context: Context,
    pub(crate) request: BlobRequest,
}
pub struct PreparedBlobPublication {
    pub(crate) check: BlobCheck,
    pub(crate) context: Context,
    pub(crate) value: Result<BlobValue>,
}
impl PreparedBlobRead {
    /// Owned work between worker turns. No handle to an unfenced stream or raw
    /// reply bytes escapes; only final current-fenced publication unwraps value.
    pub fn read(self, objects: &dyn ObjectReader) -> PreparedBlobPublication {
        // Object-dependent errors are observations too: retain them behind the
        // exact same final current-publication gate as bytes and presence.
        let value = (|| -> Result<BlobValue> {
            let available = objects.has(&self.check.hash)?;
            let value = match self.request {
                BlobRequest::Presence => BlobValue::Presence {
                    hash: self.check.hash.clone(),
                    available,
                },
                BlobRequest::Range { offset, length } => {
                    let bytes = if available {
                        match objects.read_range(&self.check.hash, offset, length) {
                            Ok(bytes) => Some(bytes),
                            Err(error) if error.code() == Code::BlobNotFound => None,
                            Err(error) => return Err(error),
                        }
                    } else {
                        None
                    };
                    if bytes.as_ref().is_some_and(|bytes| bytes.len() > length) {
                        return Err(Error::bare(Code::CorruptState));
                    }
                    BlobValue::Range {
                        hash: self.check.hash.clone(),
                        offset,
                        bytes,
                    }
                }
            };
            Ok(value)
        })();
        PreparedBlobPublication {
            check: self.check,
            context: self.context,
            value,
        }
    }
}
