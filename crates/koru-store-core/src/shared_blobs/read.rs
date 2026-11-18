// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::BlobHash;
use crate::collaboration::ResourceDescriptor;
use crate::scoped_content::Context;
use std::collections::{BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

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
    pub reference_cut: StorageCut,
    pub manifest_cut: StorageCut,
    pub hash: BlobHash,
}

pub struct PreparedBlobRead {
    pub(crate) check: BlobCheck,
    pub(crate) context: Context,
    pub(crate) request: BlobRequest,
    pub(crate) verified_size: u64,
    pub(crate) references: ReferenceInput,
    pub(crate) cache: AttachmentReferenceCache,
    pub(crate) application_kind: String,
}
pub struct PreparedBlobPublication {
    pub(crate) check: BlobCheck,
    pub(crate) context: Context,
    pub(crate) value: Result<BlobValue>,
    pub(crate) verified_size: u64,
}
impl PreparedBlobPublication {
    /// Trusted carrier composition only. This can fill a transport reservation;
    /// publishing that reservation still requires the original Store fence.
    pub fn encode_attachment_frame<T>(
        &self,
        encode: impl FnOnce(u64, &BlobValue) -> Result<T>,
    ) -> Result<T> {
        encode(
            self.verified_size,
            self.value.as_ref().map_err(Clone::clone)?,
        )
    }
}

impl PreparedBlobRead {
    pub(crate) fn audit(
        references: ReferenceInput,
        cache: &AttachmentReferenceCache,
        check: &BlobCheck,
        kind: &str,
        extractor: &dyn ReferenceExtractor,
    ) -> Result<()> {
        let names = match references {
            ReferenceInput::Cached(names) => names,
            ReferenceInput::Capture(source) => {
                let (cut, document) = source.decode()?;
                if cut != check.reference_cut {
                    return Err(Error::bare(Code::IdempotencyConflict));
                }
                let names = Arc::new(extractor.extract(kind, document)?.into_iter().collect());
                cache.record(check, kind, Arc::clone(&names));
                names
            }
        };
        if !names.contains(check.hash.as_str()) {
            return Err(Error::bare(Code::Forbidden));
        }
        Ok(())
    }

    /// Owned work between worker turns. No handle to an unfenced stream or raw
    /// reply bytes escapes; only final current-fenced publication unwraps value.
    pub fn read(
        self,
        objects: &dyn ObjectReader,
        extractor: &dyn ReferenceExtractor,
    ) -> PreparedBlobPublication {
        // Object-dependent errors are observations too: retain them behind the
        // exact same final current-publication gate as bytes and presence.
        let value = (|| -> Result<BlobValue> {
            Self::audit(
                self.references,
                &self.cache,
                &self.check,
                &self.application_kind,
                extractor,
            )?;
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
            verified_size: self.verified_size,
        }
    }
}

type AttachmentHashes = Arc<BTreeSet<String>>;

pub(crate) enum ReferenceInput {
    Cached(AttachmentHashes),
    Capture(CapturedDocument),
}

struct ReferenceWitness {
    descriptor: ResourceDescriptor,
    cut: StorageCut,
    manifest_cut: StorageCut,
    kind: String,
    hashes: AttachmentHashes,
}

/// Resource proof only. Membership and session fences are checked separately
/// at each prepare/publication, even when this durable witness is reused.
#[derive(Clone, Default)]
pub(crate) struct AttachmentReferenceCache(Arc<Mutex<VecDeque<ReferenceWitness>>>);

impl AttachmentReferenceCache {
    pub(crate) fn lookup(&self, check: &BlobCheck, kind: &str) -> Option<AttachmentHashes> {
        let mut held = self.0.lock().ok()?;
        let index = held.iter().position(|item| {
            item.descriptor == check.descriptor
                && item.cut == check.reference_cut
                && item.manifest_cut == check.manifest_cut
                && item.kind == kind
        })?;
        let item = held.remove(index)?;
        let hashes = Arc::clone(&item.hashes);
        held.push_back(item);
        Some(hashes)
    }

    fn record(&self, check: &BlobCheck, kind: &str, hashes: AttachmentHashes) {
        let Ok(mut held) = self.0.lock() else {
            return;
        };
        held.retain(|item| item.descriptor != check.descriptor);
        if held.len() == 8 {
            held.pop_front();
        }
        held.push_back(ReferenceWitness {
            descriptor: check.descriptor.clone(),
            cut: check.reference_cut.clone(),
            manifest_cut: check.manifest_cut.clone(),
            kind: kind.to_owned(),
            hashes,
        });
    }
}
